//! Workforce employee picker and employment contracts repository
//! (`workforce.assignments`, `workforce.contracts.*`), matching:
//! - `packages/server/src/services/labor/workforce-employees.ts`
//! - `packages/server/src/services/labor/employment-reads.ts`
//! - `packages/server/src/application/workforce/contracts.ts`

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::employee_shifts::EmployeeShiftCommandMeta;
use crate::idempotency::complete_command_in_tx;
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
    resolve_tenant_locale,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

fn escape_literal_like(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

// ============================================================================
// SHARED WORKFORCE EMPLOYEE PICKER
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkforceEmployeeItem {
    pub id: String,
    pub name: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkforceEmployeesPage {
    pub items: Vec<WorkforceEmployeeItem>,
    pub next_cursor: Option<String>,
}

pub fn list_workforce_employees(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    search: &str,
    cursor: Option<&str>,
    limit: i64,
) -> Result<WorkforceEmployeesPage, DbError> {
    let mut sql = String::from(
        "SELECT id, name, role
         FROM users
         WHERE tenant_id = ?1 AND is_active = 1",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];

    if actor_role != "admin" {
        sql.push_str(" AND role != 'admin'");
    }
    if !search.is_empty() {
        let pattern = format!("%{}%", escape_literal_like(search));
        bind_values.push(pattern.into());
        sql.push_str(&format!(
            " AND name LIKE ?{} ESCAPE '\\'",
            bind_values.len()
        ));
    }
    if let Some(c) = cursor {
        bind_values.push(c.to_string().into());
        sql.push_str(&format!(" AND id > ?{}", bind_values.len()));
    }
    bind_values.push((limit + 1).into());
    sql.push_str(&format!(" ORDER BY id ASC LIMIT ?{}", bind_values.len()));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |r| {
            Ok(WorkforceEmployeeItem {
                id: r.get(0)?,
                name: r.get(1)?,
                role: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > limit;
    let items: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|i| i.id.clone())
    } else {
        None
    };
    Ok(WorkforceEmployeesPage { items, next_cursor })
}

// ============================================================================
// EMPLOYMENT CONTRACTS TYPES & ERRORS
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmploymentContractReason {
    Forbidden,
    NotFound,
    Currency,
    Overlap,
    Version,
    State,
}

#[derive(Debug)]
pub enum EmploymentContractError {
    Domain(EmploymentContractReason),
    Clock(BusinessClockError),
    Db(DbError),
}

impl From<DbError> for EmploymentContractError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for EmploymentContractError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for EmploymentContractError {
    fn from(value: BusinessClockError) -> Self {
        Self::Clock(value)
    }
}

#[derive(Debug, Clone)]
pub enum EmploymentPayTerms {
    Hourly {
        amount: f64,
    },
    Monthly {
        amount: f64,
        costing_hourly_rate: Option<f64>,
    },
}

#[derive(Debug, Clone)]
pub struct EmploymentContractTermsInput {
    pub user_id: String,
    pub site_id: String,
    pub position: String,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub currency_code: String,
    pub pay: EmploymentPayTerms,
}

#[derive(Debug, Clone)]
pub struct EmploymentContractTargetInput {
    pub id: String,
    pub site_id: String,
    pub expected_version: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentContextResponse {
    pub currency_code: String,
    pub time_zone: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentContractCursor {
    pub effective_from: String,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct ListEmploymentInput {
    pub site_id: Option<String>,
    pub user_id: Option<String>,
    pub on_date: Option<String>,
    pub cursor: Option<(String, String)>,
    pub limit: i64,
    pub include_voided: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentAssignmentItem {
    pub id: String,
    pub user_id: String,
    pub user_name: String,
    pub user_active: bool,
    pub site_id: String,
    pub site_name: String,
    pub site_active: bool,
    pub position: String,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub time_zone: String,
    pub version: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentContractListItem {
    #[serde(flatten)]
    pub assignment: EmploymentAssignmentItem,
    pub currency_code: String,
    pub pay_basis: String,
    pub pay_amount: f64,
    pub costing_hourly_rate: Option<f64>,
    pub predecessor_id: Option<String>,
    pub voided_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentContractFullRow {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub site_id: String,
    pub position: String,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub time_zone: String,
    pub currency_code: String,
    pub pay_basis: String,
    pub pay_amount: f64,
    pub costing_hourly_rate: Option<f64>,
    pub predecessor_id: Option<String>,
    pub version: i64,
    pub voided_at: Option<String>,
    pub created_by_user_id: String,
    pub updated_by_user_id: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentContractEventRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub contract_id: String,
    pub version: i64,
    pub kind: String,
    pub actor_id: String,
    pub operation_id: String,
    pub reason: String,
    pub before: Option<Value>,
    pub after: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentAssignmentsPage {
    pub items: Vec<EmploymentAssignmentItem>,
    pub next_cursor: Option<EmploymentContractCursor>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentContractsPage {
    pub items: Vec<EmploymentContractListItem>,
    pub next_cursor: Option<EmploymentContractCursor>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentContractEventsPage {
    pub items: Vec<EmploymentContractEventRow>,
    pub next_before_version: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmploymentContractMutationResult {
    pub id: String,
    pub site_id: String,
    pub version: i64,
}

// ============================================================================
// READS
// ============================================================================

pub fn get_employment_context(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Option<EmploymentContextResponse>, EmploymentContractError> {
    let currency_code: Option<String> = conn
        .query_row(
            "SELECT default_currency_code FROM tenants WHERE id = ?1 AND is_active = 1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(currency_code) = currency_code else {
        return Ok(None);
    };
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    Ok(Some(EmploymentContextResponse {
        currency_code,
        time_zone: locale.timezone,
    }))
}

fn append_contract_filters(
    sql: &mut String,
    bind_values: &mut Vec<rusqlite::types::Value>,
    input: &ListEmploymentInput,
) {
    if !input.include_voided {
        sql.push_str(" AND ec.voided_at IS NULL");
    }
    if let Some(ref site_id) = input.site_id {
        bind_values.push(site_id.clone().into());
        sql.push_str(&format!(" AND ec.site_id = ?{}", bind_values.len()));
    }
    if let Some(ref user_id) = input.user_id {
        bind_values.push(user_id.clone().into());
        sql.push_str(&format!(" AND ec.user_id = ?{}", bind_values.len()));
    }
    if let Some(ref on_date) = input.on_date {
        bind_values.push(on_date.clone().into());
        let idx = bind_values.len();
        sql.push_str(&format!(
            " AND ec.effective_from <= ?{idx} AND (ec.effective_until IS NULL OR ec.effective_until > ?{idx})"
        ));
    }
    if let Some((ref c_from, ref c_id)) = input.cursor {
        bind_values.push(c_from.clone().into());
        let i_from = bind_values.len();
        bind_values.push(c_id.clone().into());
        let i_id = bind_values.len();
        sql.push_str(&format!(
            " AND (ec.effective_from < ?{i_from} OR (ec.effective_from = ?{i_from} AND ec.id < ?{i_id}))"
        ));
    }
}

pub fn list_employment_assignments(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    input: &ListEmploymentInput,
) -> Result<EmploymentAssignmentsPage, DbError> {
    let mut sql = String::from(
        "SELECT ec.id, ec.user_id, u.name, u.is_active, ec.site_id, s.name, s.is_active,
                ec.position, ec.effective_from, ec.effective_until, ec.time_zone, ec.version
         FROM employment_contracts ec
         INNER JOIN users u ON u.id = ec.user_id AND u.tenant_id = ?1
         INNER JOIN sites s ON s.id = ec.site_id AND s.tenant_id = ?1
         WHERE ec.tenant_id = ?1",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
    let mut effective_input = input.clone();
    effective_input.include_voided = false;
    append_contract_filters(&mut sql, &mut bind_values, &effective_input);
    if actor_role != "admin" {
        sql.push_str(" AND u.role != 'admin'");
    }
    bind_values.push((input.limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY ec.effective_from DESC, ec.id DESC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |r| {
            Ok(EmploymentAssignmentItem {
                id: r.get(0)?,
                user_id: r.get(1)?,
                user_name: r.get(2)?,
                user_active: r.get::<_, i64>(3)? != 0,
                site_id: r.get(4)?,
                site_name: r.get(5)?,
                site_active: r.get::<_, i64>(6)? != 0,
                position: r.get(7)?,
                effective_from: r.get(8)?,
                effective_until: r.get(9)?,
                time_zone: r.get(10)?,
                version: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > input.limit;
    let items: Vec<_> = rows.into_iter().take(input.limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| EmploymentContractCursor {
            effective_from: last.effective_from.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(EmploymentAssignmentsPage { items, next_cursor })
}

pub fn list_employment_contracts(
    conn: &Connection,
    tenant_id: &str,
    input: &ListEmploymentInput,
) -> Result<EmploymentContractsPage, DbError> {
    let mut sql = String::from(
        "SELECT ec.id, ec.user_id, u.name, u.is_active, ec.site_id, s.name, s.is_active,
                ec.position, ec.effective_from, ec.effective_until, ec.time_zone, ec.version,
                ec.currency_code, ec.pay_basis, ec.pay_amount, ec.costing_hourly_rate,
                ec.predecessor_id, ec.voided_at
         FROM employment_contracts ec
         INNER JOIN users u ON u.id = ec.user_id AND u.tenant_id = ?1
         INNER JOIN sites s ON s.id = ec.site_id AND s.tenant_id = ?1
         WHERE ec.tenant_id = ?1",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
    append_contract_filters(&mut sql, &mut bind_values, input);
    bind_values.push((input.limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY ec.effective_from DESC, ec.id DESC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |r| {
            Ok(EmploymentContractListItem {
                assignment: EmploymentAssignmentItem {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    user_name: r.get(2)?,
                    user_active: r.get::<_, i64>(3)? != 0,
                    site_id: r.get(4)?,
                    site_name: r.get(5)?,
                    site_active: r.get::<_, i64>(6)? != 0,
                    position: r.get(7)?,
                    effective_from: r.get(8)?,
                    effective_until: r.get(9)?,
                    time_zone: r.get(10)?,
                    version: r.get(11)?,
                },
                currency_code: r.get(12)?,
                pay_basis: r.get(13)?,
                pay_amount: r.get(14)?,
                costing_hourly_rate: r.get(15)?,
                predecessor_id: r.get(16)?,
                voided_at: r.get(17)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > input.limit;
    let items: Vec<_> = rows.into_iter().take(input.limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| EmploymentContractCursor {
            effective_from: last.assignment.effective_from.clone(),
            id: last.assignment.id.clone(),
        })
    } else {
        None
    };
    Ok(EmploymentContractsPage { items, next_cursor })
}

fn map_full_contract_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EmploymentContractFullRow> {
    Ok(EmploymentContractFullRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        user_id: r.get(2)?,
        site_id: r.get(3)?,
        position: r.get(4)?,
        effective_from: r.get(5)?,
        effective_until: r.get(6)?,
        time_zone: r.get(7)?,
        currency_code: r.get(8)?,
        pay_basis: r.get(9)?,
        pay_amount: r.get(10)?,
        costing_hourly_rate: r.get(11)?,
        predecessor_id: r.get(12)?,
        version: r.get(13)?,
        voided_at: r.get(14)?,
        created_by_user_id: r.get(15)?,
        updated_by_user_id: r.get(16)?,
        created_at: r.get(17)?,
        updated_at: r.get(18)?,
    })
}

const SELECT_CONTRACT_FULL_SQL: &str =
    "SELECT id, tenant_id, user_id, site_id, position, effective_from, effective_until,
            time_zone, currency_code, pay_basis, pay_amount, costing_hourly_rate,
            predecessor_id, version, voided_at, created_by_user_id, updated_by_user_id,
            created_at, updated_at
     FROM employment_contracts
     WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
     LIMIT 1";

pub fn get_employment_contract(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<Option<EmploymentContractFullRow>, DbError> {
    Ok(conn
        .query_row(
            SELECT_CONTRACT_FULL_SQL,
            params![tenant_id, site_id, id],
            map_full_contract_row,
        )
        .optional()?)
}

pub fn list_employment_contract_events(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    contract_id: &str,
    before_version: Option<i64>,
    limit: i64,
) -> Result<EmploymentContractEventsPage, EmploymentContractError> {
    if get_employment_contract(conn, tenant_id, site_id, contract_id)?.is_none() {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::NotFound,
        ));
    }

    let mut sql = String::from(
        "SELECT id, tenant_id, site_id, contract_id, version, kind, actor_id,
                operation_id, reason, before_json, after_json, created_at
         FROM employment_contract_events
         WHERE tenant_id = ?1 AND site_id = ?2 AND contract_id = ?3",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        site_id.to_string().into(),
        contract_id.to_string().into(),
    ];
    if let Some(before) = before_version {
        bind_values.push(before.into());
        sql.push_str(&format!(" AND version < ?{}", bind_values.len()));
    }
    bind_values.push((limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY version DESC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |r| {
            let before_raw: Option<String> = r.get(9)?;
            let after_raw: String = r.get(10)?;
            let before = before_raw
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        9,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
            let after = serde_json::from_str(&after_raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    10,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            Ok(EmploymentContractEventRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                contract_id: r.get(3)?,
                version: r.get(4)?,
                kind: r.get(5)?,
                actor_id: r.get(6)?,
                operation_id: r.get(7)?,
                reason: r.get(8)?,
                before,
                after,
                created_at: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > limit;
    let items: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let next_before_version = if has_more {
        items.last().map(|last| last.version)
    } else {
        None
    };
    Ok(EmploymentContractEventsPage {
        items,
        next_before_version,
    })
}

// ============================================================================
// WRITES (IMMEDIATE TRANSACTIONS)
// ============================================================================

fn json_money(v: f64) -> Value {
    if v.fract() == 0.0 && v.is_finite() && v >= (i64::MIN as f64) && v <= (i64::MAX as f64) {
        Value::from(v as i64)
    } else {
        json!(v)
    }
}

fn contract_snapshot(row: &EmploymentContractFullRow) -> Value {
    let pay = if row.pay_basis == "hourly" {
        json!({
            "basis": "hourly",
            "amount": json_money(row.pay_amount),
        })
    } else {
        json!({
            "basis": "monthly",
            "amount": json_money(row.pay_amount),
            "costingHourlyRate": row.costing_hourly_rate.map(json_money),
        })
    };
    json!({
        "terms": {
            "userId": row.user_id,
            "siteId": row.site_id,
            "position": row.position,
            "effectiveFrom": row.effective_from,
            "effectiveUntil": row.effective_until,
            "currencyCode": row.currency_code,
            "pay": pay,
        },
        "timeZone": row.time_zone,
        "version": row.version,
        "voidedAt": row.voided_at,
    })
}

fn with_contract_tx<T, F>(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    action: F,
) -> Result<T, EmploymentContractError>
where
    F: FnOnce(&Transaction<'_>, &str) -> Result<T, EmploymentContractError>,
{
    if actor_role != "admin" {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::Forbidden,
        ));
    }
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let live_role: Option<String> = tx
        .query_row(
            "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, actor_id],
            |r| r.get(0),
        )
        .optional()?;
    if live_role.as_deref() != Some("admin") {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::Forbidden,
        ));
    }
    let tenant_active: Option<String> = tx
        .query_row(
            "SELECT id FROM tenants WHERE id = ?1 AND is_active = 1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if tenant_active.is_none() {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::NotFound,
        ));
    }
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;
    let out = action(&tx, &clock.timezone)?;
    tx.commit()?;
    Ok(out)
}

fn assert_site_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    active_only: bool,
) -> Result<(), EmploymentContractError> {
    let sql = if active_only {
        "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1"
    } else {
        "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1"
    };
    let found: Option<String> = tx
        .query_row(sql, params![tenant_id, site_id], |r| r.get(0))
        .optional()?;
    if found.is_none() {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::NotFound,
        ));
    }
    Ok(())
}

fn assert_terms_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    terms: &EmploymentContractTermsInput,
    excluding_id: Option<&str>,
) -> Result<(), EmploymentContractError> {
    assert_site_in_tx(tx, tenant_id, &terms.site_id, true)?;
    let user_found: Option<String> = tx
        .query_row(
            "SELECT id FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, terms.user_id],
            |r| r.get(0),
        )
        .optional()?;
    if user_found.is_none() {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::NotFound,
        ));
    }
    let tenant_currency: Option<String> = tx
        .query_row(
            "SELECT default_currency_code FROM tenants WHERE id = ?1 AND is_active = 1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(tenant_currency) = tenant_currency else {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::NotFound,
        ));
    };
    if tenant_currency != terms.currency_code {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::Currency,
        ));
    }

    let mut sql = String::from(
        "SELECT id FROM employment_contracts
         WHERE tenant_id = ?1 AND user_id = ?2 AND voided_at IS NULL
           AND (effective_until IS NULL OR effective_until > ?3)",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        terms.user_id.clone().into(),
        terms.effective_from.clone().into(),
    ];
    if let Some(ref until) = terms.effective_until {
        bind_values.push(until.clone().into());
        sql.push_str(&format!(" AND effective_from < ?{}", bind_values.len()));
    }
    if let Some(excl) = excluding_id {
        bind_values.push(excl.to_string().into());
        sql.push_str(&format!(" AND id != ?{}", bind_values.len()));
    }
    sql.push_str(" LIMIT 1");
    let overlap: Option<String> = tx
        .query_row(&sql, rusqlite::params_from_iter(bind_values), |r| r.get(0))
        .optional()?;
    if overlap.is_some() {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::Overlap,
        ));
    }
    Ok(())
}

fn require_contract_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    target: &EmploymentContractTargetInput,
) -> Result<EmploymentContractFullRow, EmploymentContractError> {
    assert_site_in_tx(tx, tenant_id, &target.site_id, false)?;
    let Some(row) = tx
        .query_row(
            SELECT_CONTRACT_FULL_SQL,
            params![tenant_id, target.site_id, target.id],
            map_full_contract_row,
        )
        .optional()?
    else {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::NotFound,
        ));
    };
    if row.version != target.expected_version {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::Version,
        ));
    }
    if row.voided_at.is_some() {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::State,
        ));
    }
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
fn record_contract_event_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &EmploymentContractFullRow,
    before: Option<&EmploymentContractFullRow>,
    kind: &str,
    reason: &str,
) -> Result<(), EmploymentContractError> {
    let before_json = before
        .map(|b| serde_json::to_string(&contract_snapshot(b)).unwrap_or_else(|_| "{}".to_string()));
    let after_json =
        serde_json::to_string(&contract_snapshot(row)).unwrap_or_else(|_| "{}".to_string());
    tx.execute(
        "INSERT INTO employment_contract_events (
            id, tenant_id, site_id, contract_id, version, kind, actor_id,
            operation_id, reason, before_json, after_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            nanoid_21(),
            tenant_id,
            row.site_id,
            row.id,
            row.version,
            kind,
            actor_id,
            meta.operation_id,
            reason,
            before_json,
            after_json,
            row.updated_at,
        ],
    )?;

    let audit_before = before.map(|b| json!({ "version": b.version }));
    let audit_after = json!({
        "version": row.version,
        "kind": kind,
        "siteId": row.site_id,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "employment_contract.changed",
            resource_type: "employment_contract",
            resource_id: &row.id,
            before: audit_before.as_ref(),
            after: Some(&audit_after),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": row.id,
        "siteId": row.site_id,
        "version": row.version,
        "kind": kind,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "employment_contracts",
            entity_id: &row.id,
            operation: if before.is_some() { "update" } else { "create" },
            data: &sync_data,
            device_id: Some(meta.lookup.device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
        },
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_terms_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    terms: &EmploymentContractTermsInput,
    time_zone: &str,
    reason: &str,
    predecessor_id: Option<&str>,
) -> Result<EmploymentContractFullRow, EmploymentContractError> {
    let id = nanoid_21();
    let now = now_iso_utc();
    let (pay_basis, pay_amount, costing_hourly_rate) = match &terms.pay {
        EmploymentPayTerms::Hourly { amount } => ("hourly", *amount, None),
        EmploymentPayTerms::Monthly {
            amount,
            costing_hourly_rate,
        } => ("monthly", *amount, *costing_hourly_rate),
    };
    tx.execute(
        "INSERT INTO employment_contracts (
            id, tenant_id, user_id, site_id, position, effective_from, effective_until,
            currency_code, pay_basis, pay_amount, costing_hourly_rate, time_zone,
            predecessor_id, version, voided_at, created_by_user_id, updated_by_user_id,
            created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, 1, NULL, ?14, ?14, ?15, ?15
         )",
        params![
            id,
            tenant_id,
            terms.user_id,
            terms.site_id,
            terms.position,
            terms.effective_from,
            terms.effective_until,
            terms.currency_code,
            pay_basis,
            pay_amount,
            costing_hourly_rate,
            time_zone,
            predecessor_id,
            actor_id,
            now,
        ],
    )?;
    let row = tx.query_row(
        SELECT_CONTRACT_FULL_SQL,
        params![tenant_id, terms.site_id, id],
        map_full_contract_row,
    )?;
    record_contract_event_in_tx(
        tx, anchor_key, tenant_id, actor_id, meta, &row, None, "created", reason,
    )?;
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
fn change_contract_window_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    before: &EmploymentContractFullRow,
    effective_until: Option<&str>,
    voided_at: Option<&str>,
    kind: &str,
    reason: &str,
) -> Result<EmploymentContractFullRow, EmploymentContractError> {
    let now = now_iso_utc();
    let next_version = before.version + 1;
    let changed = if let Some(until) = effective_until {
        tx.execute(
            "UPDATE employment_contracts
             SET effective_until = ?1, version = ?2, updated_by_user_id = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND id = ?6 AND version = ?7 AND voided_at IS NULL",
            params![
                until,
                next_version,
                actor_id,
                now,
                tenant_id,
                before.id,
                before.version,
            ],
        )?
    } else if let Some(voided) = voided_at {
        tx.execute(
            "UPDATE employment_contracts
             SET voided_at = ?1, version = ?2, updated_by_user_id = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND id = ?6 AND version = ?7 AND voided_at IS NULL",
            params![
                voided,
                next_version,
                actor_id,
                now,
                tenant_id,
                before.id,
                before.version,
            ],
        )?
    } else {
        0
    };
    if changed == 0 {
        return Err(EmploymentContractError::Domain(
            EmploymentContractReason::Version,
        ));
    }
    let row = tx.query_row(
        SELECT_CONTRACT_FULL_SQL,
        params![tenant_id, before.site_id, before.id],
        map_full_contract_row,
    )?;
    record_contract_event_in_tx(
        tx,
        anchor_key,
        tenant_id,
        actor_id,
        meta,
        &row,
        Some(before),
        kind,
        reason,
    )?;
    Ok(row)
}

fn finish_contract_in_tx(
    tx: &Transaction<'_>,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &EmploymentContractFullRow,
) -> Result<EmploymentContractMutationResult, EmploymentContractError> {
    let result = EmploymentContractMutationResult {
        id: row.id.clone(),
        site_id: row.site_id.clone(),
        version: row.version,
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_val,
    )?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn create_employment_contract_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    terms: &EmploymentContractTermsInput,
    reason: &str,
) -> Result<EmploymentContractMutationResult, EmploymentContractError> {
    with_contract_tx(conn, tenant_id, actor_id, actor_role, |tx, tz| {
        assert_terms_in_tx(tx, tenant_id, terms, None)?;
        let row = insert_terms_in_tx(
            tx, anchor_key, tenant_id, actor_id, meta, terms, tz, reason, None,
        )?;
        finish_contract_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn end_employment_contract_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    target: &EmploymentContractTargetInput,
    effective_until: &str,
) -> Result<EmploymentContractMutationResult, EmploymentContractError> {
    with_contract_tx(conn, tenant_id, actor_id, actor_role, |tx, _| {
        let before = require_contract_in_tx(tx, tenant_id, target)?;
        if effective_until <= before.effective_from.as_str()
            || before
                .effective_until
                .as_deref()
                .is_some_and(|cur| effective_until >= cur)
        {
            return Err(EmploymentContractError::Domain(
                EmploymentContractReason::State,
            ));
        }
        let row = change_contract_window_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &before,
            Some(effective_until),
            None,
            "ended",
            &target.reason,
        )?;
        finish_contract_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn void_employment_contract_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    target: &EmploymentContractTargetInput,
) -> Result<EmploymentContractMutationResult, EmploymentContractError> {
    with_contract_tx(conn, tenant_id, actor_id, actor_role, |tx, _| {
        let before = require_contract_in_tx(tx, tenant_id, target)?;
        let now = now_iso_utc();
        let row = change_contract_window_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &before,
            None,
            Some(&now),
            "voided",
            &target.reason,
        )?;
        finish_contract_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn replace_employment_contract_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    target: &EmploymentContractTargetInput,
    terms: &EmploymentContractTermsInput,
) -> Result<EmploymentContractMutationResult, EmploymentContractError> {
    with_contract_tx(conn, tenant_id, actor_id, actor_role, |tx, _| {
        let before = require_contract_in_tx(tx, tenant_id, target)?;
        if terms.user_id != before.user_id
            || terms.effective_from <= before.effective_from
            || before
                .effective_until
                .as_deref()
                .is_some_and(|cur| terms.effective_from.as_str() >= cur)
            || terms.effective_until != before.effective_until
        {
            return Err(EmploymentContractError::Domain(
                EmploymentContractReason::State,
            ));
        }
        assert_terms_in_tx(tx, tenant_id, terms, Some(&before.id))?;
        change_contract_window_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &before,
            Some(&terms.effective_from),
            None,
            "replaced",
            &target.reason,
        )?;
        let row = insert_terms_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            terms,
            &before.time_zone,
            &target.reason,
            Some(&before.id),
        )?;
        finish_contract_in_tx(tx, meta, &row)
    })
}
