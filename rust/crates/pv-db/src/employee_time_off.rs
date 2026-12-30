//! Employee time-off repository (`workforce.timeOff.*`), matching:
//! - `packages/server/src/services/labor/time-off-reads.ts`
//! - `packages/server/src/services/labor/time-off-conflicts.ts`
//! - `packages/server/src/application/workforce/time-off.ts`

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::employee_shifts::EmployeeShiftCommandMeta;
use crate::idempotency::complete_command_in_tx;
use crate::labor_policy::{manager_can_target, resolve_time_off_window_instants};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug)]
pub enum TimeOffError {
    BadRequest {
        error_code: &'static str,
        message: String,
    },
    Forbidden {
        error_code: &'static str,
        message: String,
    },
    NotFound {
        error_code: &'static str,
        message: String,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Clock(BusinessClockError),
    Db(DbError),
}

impl From<DbError> for TimeOffError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for TimeOffError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for TimeOffError {
    fn from(value: BusinessClockError) -> Self {
        Self::Clock(value)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeOffCursor {
    pub created_at: String,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct ListTimeOffInput {
    pub site_id: Option<String>,
    pub user_id: Option<String>,
    pub status: Option<String>,
    pub from_date: Option<String>,
    pub until_date: Option<String>,
    pub cursor: Option<(String, String)>,
    pub limit: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeOffProjection {
    pub id: String,
    pub user_id: String,
    pub user_name: String,
    pub user_active: bool,
    pub site_id: String,
    pub site_name: String,
    pub site_active: bool,
    pub kind: String,
    pub status: String,
    pub from_date: String,
    pub until_date: String,
    pub time_zone: String,
    pub version: i64,
    pub created_at: String,
    pub approved_at: Option<String>,
    pub approved_by_user_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeOffListPage {
    pub items: Vec<TimeOffProjection>,
    pub next_cursor: Option<TimeOffCursor>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeOffEventRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub request_id: String,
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
pub struct TimeOffEventsPage {
    pub items: Vec<TimeOffEventRow>,
    pub next_before_version: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimeOffMutationResult {
    pub id: String,
    pub site_id: String,
    pub version: i64,
    pub status: String,
}

#[derive(Debug, Clone)]
struct TimeOffRawRow {
    id: String,
    user_id: String,
    site_id: String,
    kind: String,
    status: String,
    from_date: String,
    until_date: String,
    starts_at: String,
    ends_at: String,
    time_zone: String,
    version: i64,
    approved_by_user_id: Option<String>,
    approved_at: Option<String>,
    updated_at: String,
}

fn map_time_off_projection(r: &rusqlite::Row<'_>) -> rusqlite::Result<TimeOffProjection> {
    Ok(TimeOffProjection {
        id: r.get(0)?,
        user_id: r.get(1)?,
        user_name: r.get(2)?,
        user_active: r.get::<_, i64>(3)? != 0,
        site_id: r.get(4)?,
        site_name: r.get(5)?,
        site_active: r.get::<_, i64>(6)? != 0,
        kind: r.get(7)?,
        status: r.get(8)?,
        from_date: r.get(9)?,
        until_date: r.get(10)?,
        time_zone: r.get(11)?,
        version: r.get(12)?,
        created_at: r.get(13)?,
        approved_at: r.get(14)?,
        approved_by_user_id: r.get(15)?,
    })
}

fn map_time_off_raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<TimeOffRawRow> {
    Ok(TimeOffRawRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        site_id: r.get(2)?,
        kind: r.get(3)?,
        status: r.get(4)?,
        from_date: r.get(5)?,
        until_date: r.get(6)?,
        starts_at: r.get(7)?,
        ends_at: r.get(8)?,
        time_zone: r.get(9)?,
        version: r.get(10)?,
        approved_by_user_id: r.get(11)?,
        approved_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

fn time_off_snapshot(row: &TimeOffRawRow) -> Value {
    json!({
        "userId": row.user_id,
        "siteId": row.site_id,
        "kind": row.kind,
        "status": row.status,
        "fromDate": row.from_date,
        "untilDate": row.until_date,
        "startsAt": row.starts_at,
        "endsAt": row.ends_at,
        "timeZone": row.time_zone,
        "version": row.version,
        "approvedByUserId": row.approved_by_user_id,
        "approvedAt": row.approved_at,
    })
}

fn not_found_read() -> TimeOffError {
    TimeOffError::NotFound {
        error_code: "TIME_OFF_NOT_FOUND",
        message: "The time-off request is not available".to_string(),
    }
}

fn not_found_write() -> TimeOffError {
    TimeOffError::NotFound {
        error_code: "TIME_OFF_NOT_FOUND",
        message: "The time-off request, employee or site is not available".to_string(),
    }
}

// ============================================================================
// READS
// ============================================================================

pub fn get_time_off(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    site_id: &str,
    id: &str,
) -> Result<TimeOffProjection, TimeOffError> {
    let mut sql = String::from(
        "SELECT t.id, t.user_id, u.name, u.is_active, t.site_id, s.name, s.is_active,
                t.kind, t.status, t.from_date, t.until_date, t.time_zone, t.version,
                t.created_at, t.approved_at, t.approved_by_user_id
         FROM employee_time_off t
         INNER JOIN users u ON u.id = t.user_id AND u.tenant_id = ?1
         INNER JOIN sites s ON s.id = t.site_id AND s.tenant_id = ?1
         WHERE t.tenant_id = ?1 AND t.id = ?2 AND t.site_id = ?3",
    );
    if actor_role != "admin" {
        sql.push_str(" AND u.role != 'admin'");
    }
    sql.push_str(" LIMIT 1");
    conn.query_row(
        &sql,
        params![tenant_id, id, site_id],
        map_time_off_projection,
    )
    .optional()?
    .ok_or_else(not_found_read)
}

pub fn list_time_off(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    input: &ListTimeOffInput,
) -> Result<TimeOffListPage, TimeOffError> {
    let mut sql = String::from(
        "SELECT t.id, t.user_id, u.name, u.is_active, t.site_id, s.name, s.is_active,
                t.kind, t.status, t.from_date, t.until_date, t.time_zone, t.version,
                t.created_at, t.approved_at, t.approved_by_user_id
         FROM employee_time_off t
         INNER JOIN users u ON u.id = t.user_id AND u.tenant_id = ?1
         INNER JOIN sites s ON s.id = t.site_id AND s.tenant_id = ?1
         WHERE t.tenant_id = ?1",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
    if actor_role != "admin" {
        sql.push_str(" AND u.role != 'admin'");
    }
    if let Some(ref site_id) = input.site_id {
        bind_values.push(site_id.clone().into());
        sql.push_str(&format!(" AND t.site_id = ?{}", bind_values.len()));
    }
    if let Some(ref user_id) = input.user_id {
        bind_values.push(user_id.clone().into());
        sql.push_str(&format!(" AND t.user_id = ?{}", bind_values.len()));
    }
    if let Some(ref status) = input.status {
        bind_values.push(status.clone().into());
        sql.push_str(&format!(" AND t.status = ?{}", bind_values.len()));
    }
    if let Some(ref from_date) = input.from_date {
        bind_values.push(from_date.clone().into());
        sql.push_str(&format!(" AND t.until_date > ?{}", bind_values.len()));
    }
    if let Some(ref until_date) = input.until_date {
        bind_values.push(until_date.clone().into());
        sql.push_str(&format!(" AND t.from_date < ?{}", bind_values.len()));
    }
    if let Some((ref c_at, ref c_id)) = input.cursor {
        bind_values.push(c_at.clone().into());
        let i_at = bind_values.len();
        bind_values.push(c_id.clone().into());
        let i_id = bind_values.len();
        sql.push_str(&format!(
            " AND (t.created_at < ?{i_at} OR (t.created_at = ?{i_at} AND t.id < ?{i_id}))"
        ));
    }
    bind_values.push((input.limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY t.created_at DESC, t.id DESC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            rusqlite::params_from_iter(bind_values),
            map_time_off_projection,
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > input.limit;
    let items: Vec<_> = rows.into_iter().take(input.limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| TimeOffCursor {
            created_at: last.created_at.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(TimeOffListPage { items, next_cursor })
}

pub fn list_time_off_events(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    site_id: &str,
    id: &str,
    before_version: Option<i64>,
    limit: i64,
) -> Result<TimeOffEventsPage, TimeOffError> {
    let _ = get_time_off(conn, tenant_id, actor_role, site_id, id)?;
    let mut sql = String::from(
        "SELECT id, tenant_id, site_id, request_id, version, kind, actor_id,
                operation_id, reason, before_json, after_json, created_at
         FROM employee_time_off_events
         WHERE tenant_id = ?1 AND site_id = ?2 AND request_id = ?3",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        site_id.to_string().into(),
        id.to_string().into(),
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
            Ok(TimeOffEventRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                request_id: r.get(3)?,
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
    Ok(TimeOffEventsPage {
        items,
        next_before_version,
    })
}

// ============================================================================
// WRITES
// ============================================================================

fn with_workforce_writer_tx<T, F>(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    action: F,
) -> Result<T, TimeOffError>
where
    F: FnOnce(&Transaction<'_>, &str) -> Result<T, TimeOffError>,
{
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let live_role: Option<String> = tx
        .query_row(
            "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, actor_id],
            |r| r.get(0),
        )
        .optional()?;
    let tenant_active: Option<String> = tx
        .query_row(
            "SELECT id FROM tenants WHERE id = ?1 AND is_active = 1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let role_ok =
        live_role.as_deref() == Some(actor_role) && matches!(actor_role, "admin" | "manager");
    if tenant_active.is_none() || !role_ok {
        return Err(TimeOffError::Forbidden {
            error_code: "AUTH_IDENTITY_CHANGED",
            message: "Workforce authority changed; sign in again".to_string(),
        });
    }
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;
    let out = action(&tx, &clock.timezone)?;
    tx.commit()?;
    Ok(out)
}

fn assert_target_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_role: &str,
    user_id: &str,
    site_id: &str,
    active_only: bool,
) -> Result<(), TimeOffError> {
    let user_sql = if active_only {
        "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1"
    } else {
        "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 LIMIT 1"
    };
    let site_sql = if active_only {
        "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1"
    } else {
        "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1"
    };
    let target_role: Option<String> = tx
        .query_row(user_sql, params![tenant_id, user_id], |r| r.get(0))
        .optional()?;
    let site_found: Option<String> = tx
        .query_row(site_sql, params![tenant_id, site_id], |r| r.get(0))
        .optional()?;
    let Some(target_role) = target_role else {
        return Err(not_found_write());
    };
    if site_found.is_none() || !manager_can_target(actor_role, &target_role) {
        return Err(not_found_write());
    }
    Ok(())
}

fn assert_no_active_time_off_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    user_id: &str,
    starts_at: &str,
    ends_at: &str,
    exclude_id: Option<&str>,
) -> Result<(), TimeOffError> {
    let found: Option<String> = if let Some(excl) = exclude_id {
        tx.query_row(
            "SELECT id FROM employee_time_off
             WHERE tenant_id = ?1 AND user_id = ?2
               AND status IN ('pending', 'approved')
               AND starts_at < ?3 AND ends_at > ?4
               AND id != ?5
             LIMIT 1",
            params![tenant_id, user_id, ends_at, starts_at, excl],
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT id FROM employee_time_off
             WHERE tenant_id = ?1 AND user_id = ?2
               AND status IN ('pending', 'approved')
               AND starts_at < ?3 AND ends_at > ?4
             LIMIT 1",
            params![tenant_id, user_id, ends_at, starts_at],
            |r| r.get(0),
        )
        .optional()?
    };
    if found.is_some() {
        return Err(TimeOffError::Conflict {
            error_code: "TIME_OFF_OVERLAP",
            message: "Another active time-off request overlaps this interval".to_string(),
            details: None,
        });
    }
    Ok(())
}

fn assert_no_scheduled_shift_during_time_off_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    user_id: &str,
    starts_at: &str,
    ends_at: &str,
) -> Result<(), TimeOffError> {
    let found: Option<String> = tx
        .query_row(
            "SELECT id FROM scheduled_shifts
             WHERE tenant_id = ?1 AND user_id = ?2
               AND status = 'scheduled'
               AND starts_at < ?3 AND ends_at > ?4
             LIMIT 1",
            params![tenant_id, user_id, ends_at, starts_at],
            |r| r.get(0),
        )
        .optional()?;
    if found.is_some() {
        return Err(TimeOffError::Conflict {
            error_code: "TIME_OFF_SCHEDULE_CONFLICT",
            message: "Resolve scheduled shifts in this period before approving time off"
                .to_string(),
            details: None,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn finish_time_off_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    id: &str,
    before: Option<&TimeOffRawRow>,
    kind: &str,
    reason: &str,
) -> Result<TimeOffMutationResult, TimeOffError> {
    let Some(row) = tx
        .query_row(
            "SELECT id, user_id, site_id, kind, status, from_date, until_date,
                    starts_at, ends_at, time_zone, version, approved_by_user_id,
                    approved_at, updated_at
             FROM employee_time_off
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, id],
            map_time_off_raw,
        )
        .optional()?
    else {
        return Err(not_found_write());
    };

    let before_json = before
        .map(|b| serde_json::to_string(&time_off_snapshot(b)).unwrap_or_else(|_| "{}".to_string()));
    let after_json =
        serde_json::to_string(&time_off_snapshot(&row)).unwrap_or_else(|_| "{}".to_string());

    tx.execute(
        "INSERT INTO employee_time_off_events (
            id, tenant_id, site_id, request_id, version, kind, actor_id,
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
        "siteId": row.site_id,
        "status": row.status,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "time_off.changed",
            resource_type: "time_off",
            resource_id: &row.id,
            before: audit_before.as_ref(),
            after: Some(&audit_after),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result = TimeOffMutationResult {
        id: row.id.clone(),
        site_id: row.site_id.clone(),
        version: row.version,
        status: row.status.clone(),
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "employee_time_off",
            entity_id: &row.id,
            operation: if before.is_some() { "update" } else { "create" },
            data: &result_val,
            device_id: Some(meta.lookup.device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
        },
    )?;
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

#[derive(Debug, Clone)]
pub struct CreateTimeOffInput {
    pub user_id: String,
    pub site_id: String,
    pub kind: String,
    pub from_date: String,
    pub until_date: String,
    pub reason: String,
}

#[allow(clippy::too_many_arguments)]
pub fn create_time_off_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    input: &CreateTimeOffInput,
) -> Result<TimeOffMutationResult, TimeOffError> {
    with_workforce_writer_tx(conn, tenant_id, actor_id, actor_role, |tx, tz| {
        assert_target_in_tx(
            tx,
            tenant_id,
            actor_role,
            &input.user_id,
            &input.site_id,
            true,
        )?;
        let Some((starts_at, ends_at)) =
            resolve_time_off_window_instants(&input.from_date, &input.until_date, tz)
        else {
            return Err(TimeOffError::BadRequest {
                error_code: "TIME_OFF_WINDOW_INVALID",
                message: "The time-off dates are not valid in the business timezone".to_string(),
            });
        };
        assert_no_active_time_off_in_tx(tx, tenant_id, &input.user_id, &starts_at, &ends_at, None)?;
        let id = nanoid_21();
        let now = now_iso_utc();
        tx.execute(
            "INSERT INTO employee_time_off (
                id, tenant_id, user_id, site_id, kind, status, from_date, until_date,
                starts_at, ends_at, time_zone, version, approved_by_user_id, approved_at,
                created_by_user_id, updated_by_user_id, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, 'pending', ?6, ?7, ?8, ?9, ?10, 1, NULL, NULL, ?11, ?11, ?12, ?12
             )",
            params![
                id,
                tenant_id,
                input.user_id,
                input.site_id,
                input.kind,
                input.from_date,
                input.until_date,
                starts_at,
                ends_at,
                tz,
                actor_id,
                now,
            ],
        )?;
        finish_time_off_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &id,
            None,
            "requested",
            &input.reason,
        )
    })
}

#[derive(Debug, Clone)]
pub struct AdvanceTimeOffInput {
    pub id: String,
    pub site_id: String,
    pub expected_version: i64,
    pub status: String,
    pub reason: String,
}

#[allow(clippy::too_many_arguments)]
pub fn advance_time_off_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    input: &AdvanceTimeOffInput,
) -> Result<TimeOffMutationResult, TimeOffError> {
    with_workforce_writer_tx(conn, tenant_id, actor_id, actor_role, |tx, _| {
        let Some(row) = tx
            .query_row(
                "SELECT id, user_id, site_id, kind, status, from_date, until_date,
                        starts_at, ends_at, time_zone, version, approved_by_user_id,
                        approved_at, updated_at
                 FROM employee_time_off
                 WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
                 LIMIT 1",
                params![tenant_id, input.site_id, input.id],
                map_time_off_raw,
            )
            .optional()?
        else {
            return Err(not_found_write());
        };
        assert_target_in_tx(
            tx,
            tenant_id,
            actor_role,
            &row.user_id,
            &row.site_id,
            input.status == "approved",
        )?;
        if row.version != input.expected_version {
            return Err(TimeOffError::Conflict {
                error_code: "STALE_VERSION",
                message: format!(
                    "Stale timeOff version: no row matched version {}",
                    input.expected_version
                ),
                details: Some(json!({
                    "entity": "timeOff",
                    "suppliedVersion": input.expected_version,
                })),
            });
        }
        let can_advance =
            row.status == "pending" || (row.status == "approved" && input.status == "cancelled");
        if !can_advance {
            return Err(TimeOffError::Conflict {
                error_code: "TIME_OFF_STATE_INVALID",
                message: "This time-off transition is not valid for the current request"
                    .to_string(),
                details: None,
            });
        }
        if input.status == "approved" {
            if row.user_id == actor_id {
                return Err(TimeOffError::Forbidden {
                    error_code: "TIME_OFF_SELF_APPROVAL",
                    message: "Another authorized person must approve your time off".to_string(),
                });
            }
            assert_no_active_time_off_in_tx(
                tx,
                tenant_id,
                &row.user_id,
                &row.starts_at,
                &row.ends_at,
                Some(&row.id),
            )?;
            assert_no_scheduled_shift_during_time_off_in_tx(
                tx,
                tenant_id,
                &row.user_id,
                &row.starts_at,
                &row.ends_at,
            )?;
        }

        let now = now_iso_utc();
        let next_version = input.expected_version + 1;
        let changed = if input.status == "approved" {
            tx.execute(
                "UPDATE employee_time_off
                 SET status = ?1, version = ?2, updated_at = ?3, updated_by_user_id = ?4,
                     approved_at = ?3, approved_by_user_id = ?4
                 WHERE tenant_id = ?5 AND id = ?6 AND version = ?7 AND status = ?8",
                params![
                    input.status,
                    next_version,
                    now,
                    actor_id,
                    tenant_id,
                    row.id,
                    input.expected_version,
                    row.status,
                ],
            )?
        } else {
            tx.execute(
                "UPDATE employee_time_off
                 SET status = ?1, version = ?2, updated_at = ?3, updated_by_user_id = ?4
                 WHERE tenant_id = ?5 AND id = ?6 AND version = ?7 AND status = ?8",
                params![
                    input.status,
                    next_version,
                    now,
                    actor_id,
                    tenant_id,
                    row.id,
                    input.expected_version,
                    row.status,
                ],
            )?
        };
        if changed == 0 {
            return Err(TimeOffError::Conflict {
                error_code: "STALE_VERSION",
                message: format!(
                    "Stale timeOff version: no row matched version {}",
                    input.expected_version
                ),
                details: Some(json!({
                    "entity": "timeOff",
                    "suppliedVersion": input.expected_version,
                })),
            });
        }
        finish_time_off_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &row.id,
            Some(&row),
            &input.status,
            &input.reason,
        )
    })
}
