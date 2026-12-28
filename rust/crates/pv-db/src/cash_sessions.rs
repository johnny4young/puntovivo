//! Cash sessions and cash movements repository mirroring
//! `packages/server/src/trpc/routers/cashSessions.ts` and
//! `packages/server/src/services/cash-session/*`.

use std::collections::HashSet;

use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params,
    types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::money::{cash_movement_signed_amount, round_money, round_payable};
use crate::{DbError, nanoid_21, now_iso_utc};

const CASH_SESSION_REVIEW_EPSILON: f64 = 0.009;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashSessionRecord {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub site_name: String,
    pub cashier_id: String,
    pub cashier_name: String,
    pub employee_shift_id: Option<String>,
    pub register_name: String,
    pub opening_float: f64,
    pub opening_count_denominations: Value,
    pub expected_balance: Option<f64>,
    pub actual_count: Option<f64>,
    pub actual_count_denominations: Option<Value>,
    pub over_short: Option<f64>,
    pub status: String,
    pub difference_reason: Option<String>,
    pub difference_note: Option<String>,
    pub difference_explained_at: Option<String>,
    pub opened_at: String,
    pub closed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentCashSessionRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub site_name: String,
    pub cashier_id: String,
    pub cashier_name: String,
    pub register_name: String,
    pub opening_float: f64,
    pub expected_balance: f64,
    pub status: String,
    pub opened_at: String,
    pub closed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashSessionReportSummary {
    pub active_session_count: usize,
    pub active_register_count: usize,
    pub recent_closure_count: usize,
    pub review_count: usize,
    pub net_over_short: f64,
    pub largest_discrepancy: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashSessionReport {
    pub summary: CashSessionReportSummary,
    pub active_sessions: Vec<CashSessionRecord>,
    pub recent_closures: Vec<CashSessionRecord>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashMovementRow {
    pub id: String,
    pub tenant_id: String,
    pub session_id: String,
    pub r#type: String,
    pub amount: f64,
    pub reference_id: Option<String>,
    pub note: Option<String>,
    pub created_by: String,
    pub created_by_name: String,
    pub created_at: String,
    pub signed_amount: f64,
}

#[derive(Debug, Clone)]
pub struct CashSessionAccess {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub cashier_id: String,
    pub status: String,
}

pub fn is_privileged_cash_role(role: Option<&str>) -> bool {
    matches!(role, Some("admin" | "manager"))
}

/// Reads `tenants.settings.cashClose.blindClose` (defaults to `true`).
pub fn resolve_blind_close(conn: &Connection, tenant_id: &str) -> Result<bool, DbError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let blind = raw
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.get("cashClose")?.get("blindClose")?.as_bool())
        .unwrap_or(true);
    Ok(blind)
}

pub fn hides_open_cash_session_target(
    conn: &Connection,
    tenant_id: &str,
    role: Option<&str>,
) -> Result<bool, DbError> {
    if is_privileged_cash_role(role) {
        return Ok(false);
    }
    resolve_blind_close(conn, tenant_id)
}

fn map_cash_session_record(
    r: &rusqlite::Row<'_>,
    hide_open_target: bool,
) -> rusqlite::Result<CashSessionRecord> {
    let opening_denoms_raw: String = r.get(9)?;
    let expected_raw: f64 = r.get(10)?;
    let actual_denoms_raw: Option<String> = r.get(12)?;
    let status: String = r.get(14)?;
    let expected_balance = if status == "open" && hide_open_target {
        None
    } else {
        Some(expected_raw)
    };
    Ok(CashSessionRecord {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        site_name: r.get(3)?,
        cashier_id: r.get(4)?,
        cashier_name: r.get(5)?,
        employee_shift_id: r.get(6)?,
        register_name: r.get(7)?,
        opening_float: r.get(8)?,
        opening_count_denominations: serde_json::from_str(&opening_denoms_raw)
            .unwrap_or_else(|_| Value::Array(Vec::new())),
        expected_balance,
        actual_count: r.get(11)?,
        actual_count_denominations: actual_denoms_raw.and_then(|s| serde_json::from_str(&s).ok()),
        over_short: r.get(13)?,
        status,
        difference_reason: r.get(15)?,
        difference_note: r.get(16)?,
        difference_explained_at: r.get(17)?,
        opened_at: r.get(18)?,
        closed_at: r.get(19)?,
        created_at: r.get(20)?,
        updated_at: r.get(21)?,
    })
}

const SESSION_RECORD_SELECT: &str = "
    SELECT cs.id, cs.tenant_id, cs.site_id, s.name, cs.cashier_id, u.name,
           cs.employee_shift_id, cs.register_name, cs.opening_float,
           cs.opening_count_denominations, cs.expected_balance, cs.actual_count,
           cs.actual_count_denominations, cs.over_short, cs.status,
           cs.difference_reason, cs.difference_note, cs.difference_explained_at,
           cs.opened_at, cs.closed_at, cs.created_at, cs.updated_at
    FROM cash_sessions cs
    INNER JOIN sites s ON cs.site_id = s.id
    INNER JOIN users u ON cs.cashier_id = u.id
";

pub fn get_active_cash_session_id(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
) -> Result<Option<String>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
             ORDER BY opened_at DESC
             LIMIT 1",
            params![tenant_id, site_id, cashier_id],
            |r| r.get(0),
        )
        .optional()?)
}

pub fn get_cash_session_record(
    conn: &Connection,
    tenant_id: &str,
    session_id: &str,
    hide_open_target: bool,
) -> Result<Option<CashSessionRecord>, DbError> {
    let sql = format!("{SESSION_RECORD_SELECT} WHERE cs.id = ?1 AND cs.tenant_id = ?2 LIMIT 1");
    Ok(conn
        .query_row(&sql, params![session_id, tenant_id], |r| {
            map_cash_session_record(r, hide_open_target)
        })
        .optional()?)
}

pub fn get_cash_session_access(
    conn: &Connection,
    tenant_id: &str,
    session_id: &str,
) -> Result<Option<CashSessionAccess>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, site_id, cashier_id, status
             FROM cash_sessions
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![session_id, tenant_id],
            |r| {
                Ok(CashSessionAccess {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    site_id: r.get(2)?,
                    cashier_id: r.get(3)?,
                    status: r.get(4)?,
                })
            },
        )
        .optional()?)
}

pub fn get_active_cash_session(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
    role: Option<&str>,
) -> Result<Option<CashSessionRecord>, DbError> {
    let Some(id) = get_active_cash_session_id(conn, tenant_id, site_id, cashier_id)? else {
        return Ok(None);
    };
    let hide = hides_open_cash_session_target(conn, tenant_id, role)?;
    get_cash_session_record(conn, tenant_id, &id, hide)
}

pub fn list_recent_cash_sessions(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
) -> Result<Vec<RecentCashSessionRow>, DbError> {
    let (sql, vals): (String, Vec<SqlValue>) = if let Some(paired) = paired_site_id {
        (
            "SELECT cs.id, cs.tenant_id, cs.site_id, s.name, cs.cashier_id, u.name,
                    cs.register_name, cs.opening_float, cs.expected_balance,
                    cs.status, cs.opened_at, cs.closed_at
             FROM cash_sessions cs
             INNER JOIN sites s ON cs.site_id = s.id
             INNER JOIN users u ON cs.cashier_id = u.id
             WHERE cs.tenant_id = ?1 AND cs.site_id = ?2
             ORDER BY cs.opened_at DESC
             LIMIT 20"
                .to_string(),
            vec![
                SqlValue::Text(tenant_id.to_string()),
                SqlValue::Text(paired.to_string()),
            ],
        )
    } else {
        (
            "SELECT cs.id, cs.tenant_id, cs.site_id, s.name, cs.cashier_id, u.name,
                    cs.register_name, cs.opening_float, cs.expected_balance,
                    cs.status, cs.opened_at, cs.closed_at
             FROM cash_sessions cs
             INNER JOIN sites s ON cs.site_id = s.id
             INNER JOIN users u ON cs.cashier_id = u.id
             WHERE cs.tenant_id = ?1
             ORDER BY cs.opened_at DESC
             LIMIT 20"
                .to_string(),
            vec![SqlValue::Text(tenant_id.to_string())],
        )
    };
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(vals), |r| {
            Ok(RecentCashSessionRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                site_name: r.get(3)?,
                cashier_id: r.get(4)?,
                cashier_name: r.get(5)?,
                register_name: r.get(6)?,
                opening_float: r.get(7)?,
                expected_balance: r.get(8)?,
                status: r.get(9)?,
                opened_at: r.get(10)?,
                closed_at: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn build_empty_cash_session_report() -> CashSessionReport {
    CashSessionReport {
        summary: CashSessionReportSummary {
            active_session_count: 0,
            active_register_count: 0,
            recent_closure_count: 0,
            review_count: 0,
            net_over_short: 0.0,
            largest_discrepancy: 0.0,
        },
        active_sessions: Vec::new(),
        recent_closures: Vec::new(),
    }
}

pub fn get_cash_session_report(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    role: Option<&str>,
    limit: i64,
) -> Result<CashSessionReport, DbError> {
    let privileged = is_privileged_cash_role(role);
    let hide = hides_open_cash_session_target(conn, tenant_id, role)?;

    let mut base_conds = vec!["cs.tenant_id = ?".to_string(), "cs.site_id = ?".to_string()];
    let mut base_vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(site_id.to_string()),
    ];
    if !privileged {
        base_conds.push("cs.cashier_id = ?".to_string());
        base_vals.push(SqlValue::Text(user_id.to_string()));
    }
    let base_where = base_conds.join(" AND ");

    let active_sql = format!(
        "{SESSION_RECORD_SELECT} WHERE {base_where} AND cs.status = 'open' ORDER BY cs.opened_at DESC"
    );
    let mut active_stmt = conn.prepare(&active_sql)?;
    let active_sessions: Vec<CashSessionRecord> = active_stmt
        .query_map(rusqlite::params_from_iter(base_vals.iter().cloned()), |r| {
            map_cash_session_record(r, hide)
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let closed_sql = format!(
        "{SESSION_RECORD_SELECT} WHERE {base_where} AND cs.status = 'closed' ORDER BY cs.closed_at DESC, cs.updated_at DESC LIMIT ?"
    );
    let mut closed_vals = base_vals;
    closed_vals.push(SqlValue::Integer(limit));
    let mut closed_stmt = conn.prepare(&closed_sql)?;
    let recent_closures: Vec<CashSessionRecord> = closed_stmt
        .query_map(rusqlite::params_from_iter(closed_vals), |r| {
            map_cash_session_record(r, hide)
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let active_registers: HashSet<&str> = active_sessions
        .iter()
        .map(|s| s.register_name.as_str())
        .collect();
    let mut review_count = 0usize;
    let mut net_over_short = 0.0_f64;
    let mut largest_discrepancy = 0.0_f64;
    for session in &recent_closures {
        let os = session.over_short.unwrap_or(0.0);
        net_over_short = round_money(net_over_short + os);
        let disc = os.abs();
        if disc > CASH_SESSION_REVIEW_EPSILON {
            review_count += 1;
            if disc > largest_discrepancy {
                largest_discrepancy = disc;
            }
        }
    }

    Ok(CashSessionReport {
        summary: CashSessionReportSummary {
            active_session_count: active_sessions.len(),
            active_register_count: active_registers.len(),
            recent_closure_count: recent_closures.len(),
            review_count,
            net_over_short,
            largest_discrepancy: round_money(largest_discrepancy),
        },
        active_sessions,
        recent_closures,
    })
}

pub fn list_cash_session_movements(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    role: Option<&str>,
    requested_session_id: Option<&str>,
    limit: i64,
) -> Result<Vec<CashMovementRow>, DbError> {
    let privileged = is_privileged_cash_role(role);
    let session_id = if let Some(sid) = requested_session_id {
        let Some(target) = get_cash_session_access(conn, tenant_id, sid)? else {
            return Ok(Vec::new());
        };
        if target.site_id != site_id || (!privileged && target.cashier_id != user_id) {
            return Ok(Vec::new());
        }
        sid.to_string()
    } else {
        match get_active_cash_session_id(conn, tenant_id, site_id, user_id)? {
            Some(id) => id,
            None => return Ok(Vec::new()),
        }
    };

    if let Some(session) = get_cash_session_access(conn, tenant_id, &session_id)?
        && session.status == "open"
        && hides_open_cash_session_target(conn, tenant_id, role)?
    {
        return Ok(Vec::new());
    }

    let mut stmt = conn.prepare(
        "SELECT cm.id, cm.tenant_id, cm.session_id, cm.type, cm.amount,
                cm.reference_id, cm.note, cm.created_by, u.name, cm.created_at
         FROM cash_movements cm
         INNER JOIN cash_sessions cs ON cm.session_id = cs.id
         INNER JOIN users u ON cm.created_by = u.id
         WHERE cm.tenant_id = ?1 AND cm.session_id = ?2 AND cs.tenant_id = ?1
         ORDER BY cm.created_at DESC
         LIMIT ?3",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, session_id, limit], |r| {
            let mv_type: String = r.get(3)?;
            let amount: f64 = r.get(4)?;
            let signed_amount = if amount == 0.0 {
                0.0
            } else {
                cash_movement_signed_amount(&mv_type, amount.abs()).unwrap_or(0.0)
            };
            Ok(CashMovementRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                session_id: r.get(2)?,
                r#type: mv_type,
                amount,
                reference_id: r.get(5)?,
                note: r.get(6)?,
                created_by: r.get(7)?,
                created_by_name: r.get(8)?,
                created_at: r.get(9)?,
                signed_amount,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// In-transaction TOCTOU re-check that the bound session is still open.
pub fn assert_cash_session_still_open(
    tx: &Transaction<'_>,
    tenant_id: &str,
    cash_session_id: &str,
) -> Result<bool, DbError> {
    let found: Option<String> = tx
        .query_row(
            "SELECT id FROM cash_sessions
             WHERE id = ?1 AND tenant_id = ?2 AND status = 'open'
             LIMIT 1",
            params![cash_session_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Inserts a `cash_movements` row and advances `cash_sessions.expected_balance`
/// in lockstep inside the caller's `BEGIN IMMEDIATE` transaction.
#[allow(clippy::too_many_arguments)]
pub fn insert_cash_movement_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    session_id: &str,
    movement_type: &str,
    raw_amount: f64,
    reference_id: Option<&str>,
    note: &str,
    created_by: &str,
    created_at: &str,
) -> Result<Option<String>, DbError> {
    let amount = round_money(raw_amount);
    if amount <= 0.0 {
        return Ok(None);
    }
    let Some(signed) = cash_movement_signed_amount(movement_type, amount) else {
        return Err(DbError::Sqlite(rusqlite::Error::ToSqlConversionFailure(
            format!("CASH_MOVEMENT_UNSUPPORTED_TYPE:{movement_type}").into(),
        )));
    };
    let id = nanoid_21();
    tx.execute(
        "INSERT INTO cash_movements (
            id, tenant_id, session_id, type, amount, reference_id, note, created_by, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            id,
            tenant_id,
            session_id,
            movement_type,
            amount,
            reference_id,
            note,
            created_by,
            created_at
        ],
    )?;
    tx.execute(
        "UPDATE cash_sessions
         SET expected_balance = round(expected_balance + ?1, 2),
             updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4",
        params![signed, created_at, session_id, tenant_id],
    )?;
    Ok(Some(id))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedCashMovement {
    pub id: String,
    pub tenant_id: String,
    pub session_id: String,
    pub r#type: String,
    pub amount: f64,
    pub reference_id: Option<String>,
    pub note: Option<String>,
    pub created_by: String,
    pub created_by_name: String,
    pub created_at: String,
}

#[derive(Debug)]
pub enum RecordCashMovementError {
    NotPayableUnit { currency_code: String },
    SessionRequired,
    PersistFailed,
    Db(DbError),
}

impl From<DbError> for RecordCashMovementError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for RecordCashMovementError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

/// Records a manual drawer cash movement (`paid_in`, `paid_out`, `skim`,
/// `replenishment`) atomically with `expected_balance` update and audit log.
#[allow(clippy::too_many_arguments)]
pub fn record_manual_cash_movement_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    movement_type: &str,
    amount: f64,
    note: &str,
    operation_id: Option<&str>,
) -> Result<(RecordedCashMovement, String), RecordCashMovementError> {
    let currency_code: String = conn
        .query_row(
            "SELECT default_currency_code FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| "COP".to_string());

    if round_payable(amount, Some(&currency_code), None) != round_money(amount) {
        return Err(RecordCashMovementError::NotPayableUnit { currency_code });
    }

    let active: Option<(String, String)> = conn
        .query_row(
            "SELECT id, register_name FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
             ORDER BY opened_at DESC
             LIMIT 1",
            params![tenant_id, site_id, actor_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((session_id, register_name)) = active else {
        return Err(RecordCashMovementError::SessionRequired);
    };

    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !assert_cash_session_still_open(&tx, tenant_id, &session_id)? {
        return Err(RecordCashMovementError::SessionRequired);
    }

    let Some(movement_id) = insert_cash_movement_in_tx(
        &tx,
        tenant_id,
        &session_id,
        movement_type,
        amount,
        None,
        note,
        actor_id,
        &now,
    )?
    else {
        return Err(RecordCashMovementError::PersistFailed);
    };

    let after = json!({
        "sessionId": session_id,
        "type": movement_type,
        "amount": amount,
    });
    let metadata = json!({
        "siteId": site_id,
        "registerName": register_name,
        "note": note,
    });
    let audit_log_id = write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "cash_session.movement",
            resource_type: "cash_movement",
            resource_id: &movement_id,
            before: None,
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id,
            id: None,
            created_at: Some(&now),
        },
    )?;

    let movement = tx
        .query_row(
            "SELECT cm.id, cm.tenant_id, cm.session_id, cm.type, cm.amount,
                    cm.reference_id, cm.note, cm.created_by, u.name, cm.created_at
             FROM cash_movements cm
             INNER JOIN users u ON cm.created_by = u.id
             WHERE cm.id = ?1 AND cm.tenant_id = ?2
             LIMIT 1",
            params![movement_id, tenant_id],
            |r| {
                Ok(RecordedCashMovement {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    session_id: r.get(2)?,
                    r#type: r.get(3)?,
                    amount: r.get(4)?,
                    reference_id: r.get(5)?,
                    note: r.get(6)?,
                    created_by: r.get(7)?,
                    created_by_name: r.get(8)?,
                    created_at: r.get(9)?,
                })
            },
        )
        .optional()?
        .ok_or(RecordCashMovementError::PersistFailed)?;

    tx.commit()?;
    Ok((movement, audit_log_id))
}
