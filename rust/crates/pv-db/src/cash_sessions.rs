//! Cash sessions and cash movements repository mirroring
//! `packages/server/src/trpc/routers/cashSessions.ts` and
//! `packages/server/src/services/cash-session/*`.

use std::collections::{HashMap, HashSet};

use chrono::DateTime;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params,
    types::Value as SqlValue,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, normalize_js_json, write_audit_log_in_tx};
use crate::events::{PublishPublicEventArgs, publish_public_event_in_tx};
use crate::locale::resolve_tenant_locale;
use crate::money::{cash_movement_signed_amount, round_money, round_payable};
use crate::{DbError, nanoid_21, now_iso_utc};

const CASH_SESSION_REVIEW_EPSILON: f64 = 0.009;
const CASH_SESSION_EPSILON: f64 = 1e-6;
const DEFAULT_REGISTER_NAME: &str = "Main register";
const DEFAULT_REGISTER_NAME_ES: &str = "Caja principal";
const REGISTER_ASSIGNMENT_BACKFILL_LIMIT: i64 = 100;
const PENDING_SAMPLE_LIMIT: usize = 5;
const MIN_RATE_WINDOW_MS: f64 = 60_000.0;
const MS_PER_MINUTE: f64 = 60_000.0;
const DEFAULT_DENOMINATION_VALUES: &[i64] = &[
    100000, 50000, 20000, 10000, 5000, 2000, 1000, 500, 200, 100, 50,
];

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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CashSessionDenomination {
    pub value: f64,
    pub count: i64,
}

pub fn normalize_register_name(register_name: &str) -> String {
    let trimmed = register_name.trim();
    if trimmed.is_empty() {
        DEFAULT_REGISTER_NAME.to_string()
    } else {
        trimmed.to_string()
    }
}

pub fn get_denomination_total(denominations: &[CashSessionDenomination]) -> f64 {
    denominations.iter().fold(0.0, |total, denom| {
        round_money(total + round_money(denom.value * (denom.count as f64)))
    })
}

pub fn get_cash_session_over_short(expected_balance: f64, actual_count: f64) -> f64 {
    round_money(actual_count - expected_balance)
}

pub fn calculate_cashier_items_per_minute(item_count: f64, duration_ms: f64) -> Option<f64> {
    if !item_count.is_finite() || item_count < 0.0 || !duration_ms.is_finite() || duration_ms <= 0.0
    {
        return None;
    }
    let effective_minutes = duration_ms.max(MIN_RATE_WINDOW_MS) / MS_PER_MINUTE;
    Some(((item_count / effective_minutes) * 100.0).round() / 100.0)
}

pub(crate) fn serialize_denominations_json(denominations: &[CashSessionDenomination]) -> String {
    let val = serde_json::to_value(denominations).unwrap_or_else(|_| Value::Array(Vec::new()));
    let norm = normalize_js_json(&val);
    serde_json::to_string(&norm).unwrap_or_else(|_| "[]".to_string())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingFiscalSample {
    pub sale_id: String,
    pub sale_number: String,
    pub fiscal_document_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fiscal_intent_id: Option<String>,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPaymentSample {
    pub sale_id: String,
    pub sale_number: String,
    pub payment_status: String,
}

#[derive(Debug, Clone, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PendingChecksResult {
    pub pending_fiscal_documents: usize,
    pub pending_payment_sales: usize,
    pub fiscal_samples: Vec<PendingFiscalSample>,
    pub payment_samples: Vec<PendingPaymentSample>,
}

pub fn get_pending_checks_for_session(
    conn: &Connection,
    tenant_id: &str,
    session_id: &str,
) -> Result<PendingChecksResult, DbError> {
    let mut doc_stmt = conn.prepare(
        "SELECT s.id, s.sale_number, fd.id, fd.status
         FROM fiscal_documents fd
         LEFT JOIN sale_returns sr
           ON fd.source = 'return'
          AND sr.id = fd.source_id
          AND sr.tenant_id = fd.tenant_id
         INNER JOIN sales s
           ON s.tenant_id = fd.tenant_id
          AND (s.id = fd.source_id OR s.id = sr.sale_id)
         WHERE fd.tenant_id = ?1
           AND s.tenant_id = ?1
           AND s.cash_session_id = ?2
           AND fd.status IN ('pending', 'sent', 'contingency')
           AND (
             fd.status <> 'sent'
             OR EXISTS (
               SELECT 1 FROM fiscal_outbox fo
               WHERE fo.tenant_id = ?1
                 AND fo.fiscal_document_id = fd.id
                 AND fo.status <> 'accepted'
             )
           )",
    )?;
    let doc_rows = doc_stmt
        .query_map(params![tenant_id, session_id], |r| {
            Ok(PendingFiscalSample {
                sale_id: r.get(0)?,
                sale_number: r.get(1)?,
                fiscal_document_id: Some(r.get(2)?),
                fiscal_intent_id: None,
                status: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut intent_stmt = conn.prepare(
        "SELECT s.id, s.sale_number, fi.id, fi.status
         FROM fiscal_emission_intents fi
         INNER JOIN sales s
           ON s.id = fi.sale_id
          AND s.tenant_id = fi.tenant_id
         WHERE fi.tenant_id = ?1
           AND s.tenant_id = ?1
           AND s.cash_session_id = ?2
           AND fi.status IN ('queued', 'materializing', 'blocked', 'retrying', 'dead_letter')",
    )?;
    let intent_rows = intent_stmt
        .query_map(params![tenant_id, session_id], |r| {
            Ok(PendingFiscalSample {
                sale_id: r.get(0)?,
                sale_number: r.get(1)?,
                fiscal_document_id: None,
                fiscal_intent_id: Some(r.get(2)?),
                status: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let pending_fiscal_documents = doc_rows.len() + intent_rows.len();
    let fiscal_samples = doc_rows
        .into_iter()
        .chain(intent_rows)
        .take(PENDING_SAMPLE_LIMIT)
        .collect();

    let mut pay_stmt = conn.prepare(
        "SELECT id, sale_number, payment_status
         FROM sales
         WHERE tenant_id = ?1
           AND cash_session_id = ?2
           AND status = 'completed'
           AND payment_status IN ('pending', 'partial')",
    )?;
    let pay_rows = pay_stmt
        .query_map(params![tenant_id, session_id], |r| {
            Ok(PendingPaymentSample {
                sale_id: r.get(0)?,
                sale_number: r.get(1)?,
                payment_status: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let pending_payment_sales = pay_rows.len();
    let payment_samples = pay_rows.into_iter().take(PENDING_SAMPLE_LIMIT).collect();

    Ok(PendingChecksResult {
        pending_fiscal_documents,
        pending_payment_sales,
        fiscal_samples,
        payment_samples,
    })
}

pub fn ensure_register_assignment_template(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    register_name: &str,
    opening_float: f64,
    denominations: &[CashSessionDenomination],
) -> Result<String, DbError> {
    let register_name = normalize_register_name(register_name);
    let existing: Option<String> = conn
        .query_row(
            "SELECT id FROM denomination_templates
             WHERE tenant_id = ?1 AND site_id = ?2 AND register_name = ?3
             LIMIT 1",
            params![tenant_id, site_id, register_name],
            |r| r.get(0),
        )
        .optional()?;

    let now = now_iso_utc();
    let rounded_float = round_money(opening_float);
    let denoms_json = serialize_denominations_json(denominations);

    if let Some(id) = existing {
        conn.execute(
            "UPDATE denomination_templates
             SET label = ?1, opening_float = ?2, denominations = ?3, is_active = 1, updated_at = ?4
             WHERE id = ?5 AND tenant_id = ?6",
            params![
                register_name,
                rounded_float,
                denoms_json,
                now,
                id,
                tenant_id
            ],
        )?;
        return Ok(id);
    }

    let max_sort: Option<i64> = conn
        .query_row(
            "SELECT MAX(sort_order) FROM denomination_templates WHERE site_id = ?1 AND tenant_id = ?2",
            params![site_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let sort_order = max_sort.unwrap_or(-1) + 1;
    let id = nanoid_21();
    conn.execute(
        "INSERT INTO denomination_templates (
            id, tenant_id, site_id, register_name, label, opening_float,
            denominations, sort_order, is_active, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?9)",
        params![
            id,
            tenant_id,
            site_id,
            register_name,
            register_name,
            rounded_float,
            denoms_json,
            sort_order,
            now
        ],
    )?;
    Ok(id)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterAssignmentItem {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub register_name: String,
    pub label: String,
    pub opening_float: f64,
    pub denominations: Value,
    pub sort_order: i64,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
    pub is_occupied: bool,
    pub active_session_id: Option<String>,
    pub active_cashier_id: Option<String>,
    pub active_cashier_name: Option<String>,
    pub opened_at: Option<String>,
}

pub fn list_register_assignments_for_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<RegisterAssignmentItem>, DbError> {
    let existing_count: i64 = conn.query_row(
        "SELECT COUNT(*) FROM denomination_templates WHERE tenant_id = ?1 AND site_id = ?2",
        params![tenant_id, site_id],
        |r| r.get(0),
    )?;

    if existing_count == 0 {
        let mut known = HashSet::new();
        let mut recent_stmt = conn.prepare(
            "SELECT register_name, opening_float, opening_count_denominations
             FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2
             ORDER BY opened_at DESC
             LIMIT ?3",
        )?;
        let recent = recent_stmt
            .query_map(
                params![tenant_id, site_id, REGISTER_ASSIGNMENT_BACKFILL_LIMIT],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, f64>(1)?,
                        r.get::<_, String>(2)?,
                    ))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?;
        for (raw_name, opening_float, denoms_raw) in recent {
            let name = normalize_register_name(&raw_name);
            if !known.insert(name.clone()) {
                continue;
            }
            let denoms: Vec<CashSessionDenomination> =
                serde_json::from_str(&denoms_raw).unwrap_or_default();
            ensure_register_assignment_template(
                conn,
                tenant_id,
                site_id,
                &name,
                opening_float,
                &denoms,
            )?;
        }

        if known.is_empty() {
            let locale = resolve_tenant_locale(conn, tenant_id)?;
            let default_name = if locale.language == "es" {
                DEFAULT_REGISTER_NAME_ES
            } else {
                DEFAULT_REGISTER_NAME
            };
            let default_denoms: Vec<CashSessionDenomination> = DEFAULT_DENOMINATION_VALUES
                .iter()
                .map(|&v| CashSessionDenomination {
                    value: v as f64,
                    count: 0,
                })
                .collect();
            ensure_register_assignment_template(
                conn,
                tenant_id,
                site_id,
                default_name,
                0.0,
                &default_denoms,
            )?;
        }
    }

    let mut open_stmt = conn.prepare(
        "SELECT cs.id, cs.register_name, cs.cashier_id, u.name, cs.opened_at
         FROM cash_sessions cs
         INNER JOIN users u ON cs.cashier_id = u.id
         WHERE cs.tenant_id = ?1 AND cs.site_id = ?2 AND cs.status = 'open'",
    )?;
    let open_rows = open_stmt
        .query_map(params![tenant_id, site_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut open_by_register: HashMap<String, (String, String, String, String)> = HashMap::new();
    for (id, reg, cashier_id, cashier_name, opened_at) in open_rows {
        open_by_register.insert(
            normalize_register_name(&reg),
            (id, cashier_id, cashier_name, opened_at),
        );
    }

    let mut tpl_stmt = conn.prepare(
        "SELECT id, tenant_id, site_id, register_name, label, opening_float,
                denominations, sort_order, is_active, created_at, updated_at
         FROM denomination_templates
         WHERE tenant_id = ?1 AND site_id = ?2 AND is_active = 1
         ORDER BY sort_order ASC, label ASC",
    )?;
    let items = tpl_stmt
        .query_map(params![tenant_id, site_id], |r| {
            let register_name: String = r.get(3)?;
            let denoms_raw: String = r.get(6)?;
            let open = open_by_register.get(&normalize_register_name(&register_name));
            Ok(RegisterAssignmentItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                register_name,
                label: r.get(4)?,
                opening_float: r.get(5)?,
                denominations: serde_json::from_str(&denoms_raw)
                    .unwrap_or_else(|_| Value::Array(Vec::new())),
                sort_order: r.get(7)?,
                is_active: r.get::<_, i64>(8)? != 0,
                created_at: r.get(9)?,
                updated_at: r.get(10)?,
                is_occupied: open.is_some(),
                active_session_id: open.map(|o| o.0.clone()),
                active_cashier_id: open.map(|o| o.1.clone()),
                active_cashier_name: open.map(|o| o.2.clone()),
                opened_at: open.map(|o| o.3.clone()),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(items)
}

#[derive(Debug)]
pub enum OpenCashSessionError {
    SiteRequired {
        site_id: Option<String>,
    },
    OpeningFloatInvalid {
        opening_float: f64,
    },
    OpeningFloatMismatch {
        opening_float: f64,
        counted_total: f64,
    },
    AlreadyOpenForCashier {
        register_name: String,
        opened_at: String,
    },
    AlreadyOpenForRegister {
        register_name: String,
        cashier_id: String,
        opened_at: String,
    },
    ShiftSiteMismatch {
        shift_id: String,
        shift_site_id: String,
        shift_site_name: String,
        requested_site_id: String,
        requested_site_name: String,
    },
    EmployeeBreakActive {
        break_id: String,
        shift_id: String,
        started_at: String,
    },
    LoadFailed {
        session_id: String,
    },
    Db(DbError),
}

impl From<DbError> for OpenCashSessionError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for OpenCashSessionError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

#[derive(Debug, Clone)]
pub struct OpenCashSessionOutcome {
    pub record: CashSessionRecord,
    pub attendance_shift_started: bool,
    pub employee_shift_id: String,
    pub register_name: String,
    pub opening_float: f64,
    pub audit_log_id: String,
    pub employee_shift_audit_log_id: Option<String>,
    pub superseded_audit_log_ids: Vec<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn open_cash_session_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
    role: Option<&str>,
    raw_register_name: &str,
    raw_opening_float: f64,
    denominations: &[CashSessionDenomination],
    operation_id: Option<&str>,
) -> Result<OpenCashSessionOutcome, OpenCashSessionError> {
    open_cash_session_with_hook_tx(
        conn,
        anchor_key,
        tenant_id,
        site_id,
        cashier_id,
        role,
        raw_register_name,
        raw_opening_float,
        denominations,
        operation_id,
        |_tx, _session_id, _opened_at| Ok::<(), OpenCashSessionError>(()),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn open_cash_session_with_hook_tx<E, F>(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
    role: Option<&str>,
    raw_register_name: &str,
    raw_opening_float: f64,
    denominations: &[CashSessionDenomination],
    operation_id: Option<&str>,
    within_tx: F,
) -> Result<OpenCashSessionOutcome, E>
where
    E: From<OpenCashSessionError> + From<DbError> + From<rusqlite::Error>,
    F: FnOnce(&rusqlite::Transaction<'_>, &str, &str) -> Result<(), E>,
{
    let register_name = normalize_register_name(raw_register_name);
    if !raw_opening_float.is_finite() || raw_opening_float < 0.0 {
        return Err(E::from(OpenCashSessionError::OpeningFloatInvalid {
            opening_float: raw_opening_float,
        }));
    }
    let counted_total = get_denomination_total(denominations);
    if (counted_total - raw_opening_float).abs() >= CASH_SESSION_EPSILON {
        return Err(E::from(OpenCashSessionError::OpeningFloatMismatch {
            opening_float: raw_opening_float,
            counted_total,
        }));
    }
    let opening_float = round_money(raw_opening_float);

    let site: Option<(String, String, bool)> = conn
        .query_row(
            "SELECT id, name, is_active FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)),
        )
        .optional()?;
    let Some((site_id_owned, site_name, true)) = site else {
        return Err(E::from(OpenCashSessionError::SiteRequired {
            site_id: Some(site_id.to_string()),
        }));
    };

    let now = now_iso_utc();
    let session_id = nanoid_21();
    let denoms_json = serialize_denominations_json(denominations);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if let Some((existing_reg, existing_opened)) = tx
        .query_row(
            "SELECT register_name, opened_at FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
             LIMIT 1",
            params![tenant_id, site_id_owned, cashier_id],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        return Err(E::from(OpenCashSessionError::AlreadyOpenForCashier {
            register_name: existing_reg,
            opened_at: existing_opened,
        }));
    }

    if let Some((existing_cashier, existing_opened)) = tx
        .query_row(
            "SELECT cashier_id, opened_at FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND register_name = ?3 AND status = 'open'
             LIMIT 1",
            params![tenant_id, site_id_owned, register_name],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
        )
        .optional()?
    {
        return Err(E::from(OpenCashSessionError::AlreadyOpenForRegister {
            register_name,
            cashier_id: existing_cashier,
            opened_at: existing_opened,
        }));
    }

    let open_shift: Option<(String, String, String)> = tx
        .query_row(
            "SELECT es.id, es.site_id, s.name
             FROM employee_shifts es
             INNER JOIN sites s ON es.site_id = s.id AND s.tenant_id = ?1
             WHERE es.tenant_id = ?1 AND es.user_id = ?2 AND es.clocked_out_at IS NULL
             ORDER BY es.clocked_in_at DESC
             LIMIT 1",
            params![tenant_id, cashier_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    if let Some((shift_id, shift_site_id, shift_site_name)) = &open_shift
        && shift_site_id != &site_id_owned
    {
        return Err(OpenCashSessionError::ShiftSiteMismatch {
            shift_id: shift_id.clone(),
            shift_site_id: shift_site_id.clone(),
            shift_site_name: shift_site_name.clone(),
            requested_site_id: site_id_owned,
            requested_site_name: site_name,
        }
        .into());
    }

    if let Some((break_id, shift_id, started_at)) = tx
        .query_row(
            "SELECT id, employee_shift_id, started_at
             FROM employee_shift_breaks
             WHERE tenant_id = ?1 AND user_id = ?2 AND ended_at IS NULL
             ORDER BY started_at DESC
             LIMIT 1",
            params![tenant_id, cashier_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?
    {
        return Err(OpenCashSessionError::EmployeeBreakActive {
            break_id,
            shift_id,
            started_at,
        }
        .into());
    }

    let (employee_shift_id, attendance_shift_started, employee_shift_audit_log_id) =
        if let Some((existing_shift_id, _, _)) = open_shift {
            (existing_shift_id, false, None)
        } else {
            let new_shift_id = nanoid_21();
            tx.execute(
                "INSERT INTO employee_shifts (
                    id, tenant_id, user_id, site_id, clocked_in_at, clocked_out_at,
                    created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?5, ?5)",
                params![new_shift_id, tenant_id, cashier_id, site_id_owned, now],
            )?;
            let shift_after = json!({
                "userId": cashier_id,
                "siteId": site_id_owned,
                "clockedInAt": now,
                "clockedOutAt": Value::Null,
            });
            let shift_meta = json!({
                "siteName": site_name,
                "source": "cash_session.open",
                "registerName": register_name,
            });
            let shift_audit_id = write_audit_log_in_tx(
                &tx,
                anchor_key,
                &WriteAuditLogArgs {
                    tenant_id,
                    actor_id: cashier_id,
                    action: "employee_shift.clock_in",
                    resource_type: "employee_shift",
                    resource_id: &new_shift_id,
                    before: None,
                    after: Some(&shift_after),
                    metadata: Some(&shift_meta),
                    operation_id,
                    id: None,
                    created_at: Some(&now),
                },
            )?;
            (new_shift_id, true, Some(shift_audit_id))
        };

    tx.execute(
        "INSERT INTO cash_sessions (
            id, tenant_id, site_id, cashier_id, employee_shift_id, register_name,
            opening_float, opening_count_denominations, expected_balance,
            actual_count, actual_count_denominations, over_short, status,
            opened_at, closed_at, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?7,
            NULL, NULL, NULL, 'open',
            ?9, NULL, ?9, ?9
         )",
        params![
            session_id,
            tenant_id,
            site_id_owned,
            cashier_id,
            employee_shift_id,
            register_name,
            opening_float,
            denoms_json,
            now
        ],
    )?;

    let open_after = json!({
        "status": "open",
        "registerName": register_name,
        "openingFloat": opening_float,
        "openedAt": now,
        "employeeShiftId": employee_shift_id,
    });
    let open_meta = json!({
        "siteId": site_id_owned,
        "registerName": register_name,
        "employeeShiftId": employee_shift_id,
        "attendanceShiftStarted": attendance_shift_started,
    });
    let audit_log_id = write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: cashier_id,
            action: "cash_session.open",
            resource_type: "cash_session",
            resource_id: &session_id,
            before: None,
            after: Some(&open_after),
            metadata: Some(&open_meta),
            operation_id,
            id: None,
            created_at: Some(&now),
        },
    )?;

    within_tx(&tx, &session_id, &now)?;

    let mut handoff_stmt = tx.prepare(
        "SELECT id, from_cashier_id, outgoing_count
         FROM cash_session_handoffs
         WHERE tenant_id = ?1 AND site_id = ?2 AND register_name = ?3 AND status = 'pending'",
    )?;
    let pending_handoffs = handoff_stmt
        .query_map(params![tenant_id, site_id_owned, register_name], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(handoff_stmt);

    let mut superseded_audit_log_ids = Vec::new();
    if !pending_handoffs.is_empty() {
        tx.execute(
            "UPDATE cash_session_handoffs
             SET status = 'superseded', updated_at = ?1
             WHERE tenant_id = ?2 AND site_id = ?3 AND register_name = ?4 AND status = 'pending'",
            params![now, tenant_id, site_id_owned, register_name],
        )?;
        for (handoff_id, from_cashier_id, outgoing_count) in pending_handoffs {
            let before = json!({ "status": "pending" });
            let after = json!({ "status": "superseded" });
            let meta = json!({
                "siteId": site_id_owned,
                "registerName": register_name,
                "fromCashierId": from_cashier_id,
                "outgoingCount": outgoing_count,
                "openedSessionId": session_id,
            });
            let sid = write_audit_log_in_tx(
                &tx,
                anchor_key,
                &WriteAuditLogArgs {
                    tenant_id,
                    actor_id: cashier_id,
                    action: "cash_session.handoff_superseded",
                    resource_type: "cash_session_handoff",
                    resource_id: &handoff_id,
                    before: Some(&before),
                    after: Some(&after),
                    metadata: Some(&meta),
                    operation_id,
                    id: None,
                    created_at: Some(&now),
                },
            )?;
            superseded_audit_log_ids.push(sid);
        }
    }

    tx.commit()?;

    // Post-commit register template upsert (preserving legacy ordering).
    let _ = ensure_register_assignment_template(
        conn,
        tenant_id,
        &site_id_owned,
        &register_name,
        opening_float,
        denominations,
    );

    let hide_target = hides_open_cash_session_target(conn, tenant_id, role)?;
    let record =
        get_cash_session_record(conn, tenant_id, &session_id, hide_target)?.ok_or_else(|| {
            OpenCashSessionError::LoadFailed {
                session_id: session_id.clone(),
            }
        })?;

    Ok(OpenCashSessionOutcome {
        record,
        attendance_shift_started,
        employee_shift_id,
        register_name,
        opening_float,
        audit_log_id,
        employee_shift_audit_log_id,
        superseded_audit_log_ids,
    })
}

#[derive(Debug)]
pub enum CloseCashSessionError {
    SessionRequired,
    SessionAlreadyClosed {
        session_id: String,
    },
    CountInvalid {
        actual_count: f64,
    },
    CountMismatch {
        actual_count: f64,
        counted_total: f64,
    },
    LoadFailed {
        session_id: String,
    },
    Db(DbError),
}

impl From<DbError> for CloseCashSessionError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for CloseCashSessionError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

#[derive(Debug, Clone)]
pub struct CloseCashSessionOutcome {
    pub record: CashSessionRecord,
    pub expected_balance_at_close: f64,
    pub actual_count: f64,
    pub over_short: f64,
    pub audit_log_id: String,
    pub pending: PendingChecksResult,
    pub currency_code: String,
}

#[allow(clippy::too_many_arguments)]
pub fn close_cash_session_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
    role: Option<&str>,
    raw_actual_count: f64,
    denominations: &[CashSessionDenomination],
    operation_id: Option<&str>,
    operation_event_id: Option<&str>,
) -> Result<CloseCashSessionOutcome, CloseCashSessionError> {
    close_cash_session_with_hook_tx(
        conn,
        anchor_key,
        tenant_id,
        site_id,
        cashier_id,
        role,
        raw_actual_count,
        denominations,
        operation_id,
        operation_event_id,
        |_tx, _session_id, _site_id, _reg, _actual, _closed_at| Ok::<(), CloseCashSessionError>(()),
    )
}

#[allow(clippy::too_many_arguments)]
pub fn close_cash_session_with_hook_tx<E, F>(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
    role: Option<&str>,
    raw_actual_count: f64,
    denominations: &[CashSessionDenomination],
    operation_id: Option<&str>,
    operation_event_id: Option<&str>,
    within_tx: F,
) -> Result<CloseCashSessionOutcome, E>
where
    E: From<CloseCashSessionError> + From<DbError> + From<rusqlite::Error>,
    F: FnOnce(&rusqlite::Transaction<'_>, &str, &str, &str, f64, &str) -> Result<(), E>,
{
    let active_id = get_active_cash_session_id(conn, tenant_id, site_id, cashier_id)?
        .ok_or_else(|| E::from(CloseCashSessionError::SessionRequired))?;

    if !raw_actual_count.is_finite() || raw_actual_count < 0.0 {
        return Err(E::from(CloseCashSessionError::CountInvalid {
            actual_count: raw_actual_count,
        }));
    }
    let counted_total = get_denomination_total(denominations);
    if (counted_total - raw_actual_count).abs() >= CASH_SESSION_EPSILON {
        return Err(E::from(CloseCashSessionError::CountMismatch {
            actual_count: raw_actual_count,
            counted_total,
        }));
    }
    let actual_count = counted_total;

    let pending = get_pending_checks_for_session(conn, tenant_id, &active_id)?;
    let closed_at = now_iso_utc();
    let denoms_json = serialize_denominations_json(denominations);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !assert_cash_session_still_open(&tx, tenant_id, &active_id)? {
        return Err(E::from(CloseCashSessionError::SessionAlreadyClosed {
            session_id: active_id,
        }));
    }

    let current: Option<(String, String, String, f64, f64, String)> = tx
        .query_row(
            "SELECT status, site_id, register_name, expected_balance, opening_float, opened_at
             FROM cash_sessions
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![active_id, tenant_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .optional()?;
    let Some((
        status,
        session_site_id,
        register_name,
        expected_balance_at_close,
        opening_float,
        opened_at,
    )) = current
    else {
        return Err(E::from(CloseCashSessionError::SessionAlreadyClosed {
            session_id: active_id,
        }));
    };
    if status != "open" {
        return Err(E::from(CloseCashSessionError::SessionAlreadyClosed {
            session_id: active_id,
        }));
    }

    let over_short = get_cash_session_over_short(expected_balance_at_close, actual_count);

    let item_count: f64 = tx
        .query_row(
            "SELECT ROUND(COALESCE(SUM(
                MAX(0, ROUND(
                    si.quantity - COALESCE((
                        SELECT SUM(sri.quantity) FROM sale_return_items sri
                        WHERE sri.tenant_id = ?1 AND sri.sale_item_id = si.id
                    ), 0),
                    3
                ))
             ), 0), 3)
             FROM sales s
             LEFT JOIN sale_items si ON si.sale_id = s.id
             WHERE s.tenant_id = ?1
               AND s.cash_session_id = ?2
               AND s.status = 'completed'
               AND (s.return_state IS NULL OR s.return_state != 'refunded')",
            params![tenant_id, active_id],
            |r| r.get(0),
        )
        .unwrap_or(0.0);

    let duration_ms = match (
        DateTime::parse_from_rfc3339(&closed_at),
        DateTime::parse_from_rfc3339(&opened_at),
    ) {
        (Ok(closed), Ok(opened)) => (closed.timestamp_millis() - opened.timestamp_millis()) as f64,
        _ => 0.0,
    };
    let pace_items_per_minute = calculate_cashier_items_per_minute(item_count, duration_ms);

    tx.execute(
        "UPDATE cash_sessions
         SET actual_count = ?1,
             actual_count_denominations = ?2,
             over_short = ?3,
             status = 'closed',
             closed_at = ?4,
             pace_items_per_minute = ?5,
             updated_at = ?4
         WHERE id = ?6 AND tenant_id = ?7",
        params![
            actual_count,
            denoms_json,
            over_short,
            closed_at,
            pace_items_per_minute,
            active_id,
            tenant_id
        ],
    )?;

    let before = json!({
        "status": status,
        "expectedBalance": expected_balance_at_close,
        "openingFloat": opening_float,
    });
    let after = json!({
        "status": "closed",
        "actualCount": actual_count,
        "overShort": over_short,
        "closedAt": closed_at,
        "paceItemsPerMinute": pace_items_per_minute,
    });
    let meta = json!({
        "siteId": session_site_id,
        "registerName": register_name,
        "pendingFiscalDocuments": pending.pending_fiscal_documents,
        "pendingPaymentSales": pending.pending_payment_sales,
    });
    let audit_log_id = write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: cashier_id,
            action: "cash_session.close",
            resource_type: "cash_session",
            resource_id: &active_id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&meta),
            operation_id,
            id: None,
            created_at: Some(&closed_at),
        },
    )?;

    within_tx(
        &tx,
        &active_id,
        &session_site_id,
        &register_name,
        actual_count,
        &closed_at,
    )?;

    let currency = resolve_tenant_locale(&tx, tenant_id).map(|locale| locale.currency);
    match &currency {
        Ok(currency_code) => {
            publish_public_event_in_tx(
                &tx,
                &PublishPublicEventArgs {
                    tenant_id,
                    event_type: "cash_session.closed",
                    operation_event_id,
                    payload: &json!({
                        "cashSessionId": active_id,
                        "siteId": session_site_id,
                        "cashierId": cashier_id,
                        "openedAt": opened_at,
                        "closedAt": closed_at,
                        "expectedCashBalance": expected_balance_at_close,
                        "countedCashBalance": actual_count,
                        "overShortAmount": over_short,
                        "currencyCode": currency_code,
                    }),
                    idempotency_key: operation_id,
                    now_iso: Some(&closed_at),
                },
            )?;
        }
        // A subscriber cannot tell a guessed currency from the real one.
        Err(error) => tracing::warn!(
            %error,
            tenant_id,
            "cash_session.closed not enqueued: the tenant currency is unreadable"
        ),
    }
    let currency_code = currency.unwrap_or_else(|_| "COP".to_string());

    tx.commit()?;

    let hide_target = hides_open_cash_session_target(conn, tenant_id, role)?;
    let record =
        get_cash_session_record(conn, tenant_id, &active_id, hide_target)?.ok_or_else(|| {
            E::from(CloseCashSessionError::LoadFailed {
                session_id: active_id.clone(),
            })
        })?;

    Ok(CloseCashSessionOutcome {
        record,
        expected_balance_at_close,
        actual_count,
        over_short,
        audit_log_id,
        pending,
        currency_code,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denomination_total_and_pace_match_ts() {
        let denoms = vec![
            CashSessionDenomination {
                value: 0.10,
                count: 3,
            },
            CashSessionDenomination {
                value: 0.20,
                count: 1,
            },
        ];
        assert_eq!(get_denomination_total(&denoms), 0.5);
        assert_eq!(get_cash_session_over_short(100.0, 99.5), -0.5);
        // Floor at 1 minute (60_000 ms)
        assert_eq!(
            calculate_cashier_items_per_minute(12.0, 5_000.0),
            Some(12.0)
        );
        assert_eq!(
            calculate_cashier_items_per_minute(15.0, 120_000.0),
            Some(7.5)
        );
        assert_eq!(calculate_cashier_items_per_minute(0.0, 0.0), None);
    }
}
