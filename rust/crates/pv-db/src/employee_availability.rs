//! Employee availability repository (`workforce.availability.*`), matching:
//! - `packages/server/src/services/labor/availability-reads.ts`
//! - `packages/server/src/services/labor/availability-conflicts.ts`
//! - `packages/server/src/application/workforce/availability.ts`

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::employee_shifts::EmployeeShiftCommandMeta;
use crate::idempotency::complete_command_in_tx;
use crate::labor_policy::{
    AvailabilitySlot, availability_slots_allow_shift, manager_can_target,
    resolve_availability_window_instants, validate_and_sort_availability_slots,
};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug)]
pub enum AvailabilityError {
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

impl From<DbError> for AvailabilityError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for AvailabilityError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for AvailabilityError {
    fn from(value: BusinessClockError) -> Self {
        Self::Clock(value)
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailabilityCursor {
    pub created_at: String,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct ListAvailabilityInput {
    pub user_id: Option<String>,
    pub include_voided: bool,
    pub cursor: Option<(String, String)>,
    pub limit: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailabilityProjection {
    pub id: String,
    pub user_id: String,
    pub user_name: String,
    pub user_active: bool,
    pub status: String,
    pub from_date: String,
    pub until_date: Option<String>,
    pub time_zone: String,
    pub slots: Vec<AvailabilitySlot>,
    pub replaces_id: Option<String>,
    pub version: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailabilityListPage {
    pub items: Vec<AvailabilityProjection>,
    pub next_cursor: Option<AvailabilityCursor>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailabilityEventRow {
    pub id: String,
    pub tenant_id: String,
    pub availability_id: String,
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
pub struct AvailabilityEventsPage {
    pub items: Vec<AvailabilityEventRow>,
    pub next_before_version: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailabilityMutationResult {
    pub id: String,
    pub version: i64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailabilityReplaceResult {
    pub id: String,
    pub version: i64,
    pub status: String,
    pub previous: AvailabilityMutationResult,
}

#[derive(Debug, Clone)]
struct AvailabilityRawRow {
    id: String,
    user_id: String,
    status: String,
    from_date: String,
    until_date: Option<String>,
    starts_at: String,
    ends_at: Option<String>,
    time_zone: String,
    slots: Vec<AvailabilitySlot>,
    replaces_id: Option<String>,
    version: i64,
    updated_at: String,
}

fn parse_slots_col(raw: &str, col_idx: usize) -> rusqlite::Result<Vec<AvailabilitySlot>> {
    serde_json::from_str(raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(col_idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn map_availability_projection(r: &rusqlite::Row<'_>) -> rusqlite::Result<AvailabilityProjection> {
    let raw_slots: String = r.get(8)?;
    Ok(AvailabilityProjection {
        id: r.get(0)?,
        user_id: r.get(1)?,
        user_name: r.get(2)?,
        user_active: r.get::<_, i64>(3)? != 0,
        status: r.get(4)?,
        from_date: r.get(5)?,
        until_date: r.get(6)?,
        time_zone: r.get(7)?,
        slots: parse_slots_col(&raw_slots, 8)?,
        replaces_id: r.get(9)?,
        version: r.get(10)?,
        created_at: r.get(11)?,
    })
}

fn map_availability_raw(r: &rusqlite::Row<'_>) -> rusqlite::Result<AvailabilityRawRow> {
    let raw_slots: String = r.get(8)?;
    Ok(AvailabilityRawRow {
        id: r.get(0)?,
        user_id: r.get(1)?,
        status: r.get(2)?,
        from_date: r.get(3)?,
        until_date: r.get(4)?,
        starts_at: r.get(5)?,
        ends_at: r.get(6)?,
        time_zone: r.get(7)?,
        slots: parse_slots_col(&raw_slots, 8)?,
        replaces_id: r.get(9)?,
        version: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

fn availability_snapshot(row: &AvailabilityRawRow) -> Value {
    json!({
        "userId": row.user_id,
        "status": row.status,
        "version": row.version,
        "replacesId": row.replaces_id,
        "fromDate": row.from_date,
        "untilDate": row.until_date,
        "startsAt": row.starts_at,
        "endsAt": row.ends_at,
        "timeZone": row.time_zone,
        "slots": row.slots,
    })
}

fn not_found_read() -> AvailabilityError {
    AvailabilityError::NotFound {
        error_code: "AVAILABILITY_NOT_FOUND",
        message: "The availability policy is not available".to_string(),
    }
}

fn not_found_write() -> AvailabilityError {
    AvailabilityError::NotFound {
        error_code: "AVAILABILITY_NOT_FOUND",
        message: "The availability policy or employee is not available".to_string(),
    }
}

fn stale_version_err(expected_version: i64) -> AvailabilityError {
    AvailabilityError::Conflict {
        error_code: "STALE_VERSION",
        message: format!("Stale availability version: no row matched version {expected_version}"),
        details: Some(json!({
            "entity": "availability",
            "suppliedVersion": expected_version,
        })),
    }
}

// ============================================================================
// READS
// ============================================================================

pub fn get_availability(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    id: &str,
) -> Result<AvailabilityProjection, AvailabilityError> {
    let mut sql = String::from(
        "SELECT a.id, a.user_id, u.name, u.is_active, a.status, a.from_date, a.until_date,
                a.time_zone, a.slots_json, a.replaces_id, a.version, a.created_at
         FROM employee_availability a
         INNER JOIN users u ON u.id = a.user_id AND u.tenant_id = ?1
         WHERE a.tenant_id = ?1 AND a.id = ?2",
    );
    if actor_role != "admin" {
        sql.push_str(" AND u.role != 'admin'");
    }
    sql.push_str(" LIMIT 1");
    conn.query_row(&sql, params![tenant_id, id], map_availability_projection)
        .optional()?
        .ok_or_else(not_found_read)
}

pub fn list_availability(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    input: &ListAvailabilityInput,
) -> Result<AvailabilityListPage, AvailabilityError> {
    let mut sql = String::from(
        "SELECT a.id, a.user_id, u.name, u.is_active, a.status, a.from_date, a.until_date,
                a.time_zone, a.slots_json, a.replaces_id, a.version, a.created_at
         FROM employee_availability a
         INNER JOIN users u ON u.id = a.user_id AND u.tenant_id = ?1
         WHERE a.tenant_id = ?1",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
    if actor_role != "admin" {
        sql.push_str(" AND u.role != 'admin'");
    }
    if let Some(ref user_id) = input.user_id {
        bind_values.push(user_id.clone().into());
        sql.push_str(&format!(" AND a.user_id = ?{}", bind_values.len()));
    }
    if !input.include_voided {
        sql.push_str(" AND a.status = 'active'");
    }
    if let Some((ref c_at, ref c_id)) = input.cursor {
        bind_values.push(c_at.clone().into());
        let i_at = bind_values.len();
        bind_values.push(c_id.clone().into());
        let i_id = bind_values.len();
        sql.push_str(&format!(
            " AND (a.created_at < ?{i_at} OR (a.created_at = ?{i_at} AND a.id < ?{i_id}))"
        ));
    }
    bind_values.push((input.limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY a.created_at DESC, a.id DESC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(
            rusqlite::params_from_iter(bind_values),
            map_availability_projection,
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > input.limit;
    let items: Vec<_> = rows.into_iter().take(input.limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| AvailabilityCursor {
            created_at: last.created_at.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(AvailabilityListPage { items, next_cursor })
}

pub fn list_availability_events(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    id: &str,
    before_version: Option<i64>,
    limit: i64,
) -> Result<AvailabilityEventsPage, AvailabilityError> {
    let _ = get_availability(conn, tenant_id, actor_role, id)?;
    let mut sql = String::from(
        "SELECT id, tenant_id, availability_id, version, kind, actor_id,
                operation_id, reason, before_json, after_json, created_at
         FROM employee_availability_events
         WHERE tenant_id = ?1 AND availability_id = ?2",
    );
    let mut bind_values: Vec<rusqlite::types::Value> =
        vec![tenant_id.to_string().into(), id.to_string().into()];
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
            let before_raw: Option<String> = r.get(8)?;
            let after_raw: String = r.get(9)?;
            let before = before_raw
                .as_deref()
                .map(serde_json::from_str)
                .transpose()
                .map_err(|e| {
                    rusqlite::Error::FromSqlConversionFailure(
                        8,
                        rusqlite::types::Type::Text,
                        Box::new(e),
                    )
                })?;
            let after = serde_json::from_str(&after_raw).map_err(|e| {
                rusqlite::Error::FromSqlConversionFailure(
                    9,
                    rusqlite::types::Type::Text,
                    Box::new(e),
                )
            })?;
            Ok(AvailabilityEventRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                availability_id: r.get(2)?,
                version: r.get(3)?,
                kind: r.get(4)?,
                actor_id: r.get(5)?,
                operation_id: r.get(6)?,
                reason: r.get(7)?,
                before,
                after,
                created_at: r.get(10)?,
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
    Ok(AvailabilityEventsPage {
        items,
        next_before_version,
    })
}

// ============================================================================
// WRITES & PREFLIGHT HELPERS
// ============================================================================

fn assert_target_conn(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    user_id: &str,
    active_only: bool,
) -> Result<(), AvailabilityError> {
    let sql = if active_only {
        "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1"
    } else {
        "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 LIMIT 1"
    };
    let target_role: Option<String> = conn
        .query_row(sql, params![tenant_id, user_id], |r| r.get(0))
        .optional()?;
    let Some(target_role) = target_role else {
        return Err(not_found_write());
    };
    if !manager_can_target(actor_role, &target_role) {
        return Err(not_found_write());
    }
    Ok(())
}

fn require_availability_conn(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    id: &str,
    expected_version: i64,
    active_only: bool,
) -> Result<AvailabilityRawRow, AvailabilityError> {
    let Some(row) = conn
        .query_row(
            "SELECT id, user_id, status, from_date, until_date, starts_at, ends_at,
                    time_zone, slots_json, replaces_id, version, updated_at
             FROM employee_availability
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, id],
            map_availability_raw,
        )
        .optional()?
    else {
        return Err(not_found_write());
    };
    assert_target_conn(conn, tenant_id, actor_role, &row.user_id, active_only)?;
    if row.version != expected_version {
        return Err(stale_version_err(expected_version));
    }
    if row.status != "active" {
        return Err(AvailabilityError::Conflict {
            error_code: "AVAILABILITY_STATE_INVALID",
            message: "The availability policy is no longer active".to_string(),
            details: None,
        });
    }
    Ok(row)
}

fn assert_no_availability_overlap_conn(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    starts_at: &str,
    ends_at: Option<&str>,
    exclude_id: Option<&str>,
) -> Result<(), AvailabilityError> {
    let mut sql = String::from(
        "SELECT id FROM employee_availability
         WHERE tenant_id = ?1 AND user_id = ?2 AND status = 'active'
           AND (ends_at IS NULL OR ends_at > ?3)",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        user_id.to_string().into(),
        starts_at.to_string().into(),
    ];
    if let Some(end) = ends_at {
        bind_values.push(end.to_string().into());
        sql.push_str(&format!(" AND starts_at < ?{}", bind_values.len()));
    }
    if let Some(excl) = exclude_id {
        bind_values.push(excl.to_string().into());
        sql.push_str(&format!(" AND id != ?{}", bind_values.len()));
    }
    sql.push_str(" LIMIT 1");
    let found: Option<String> = conn
        .query_row(&sql, rusqlite::params_from_iter(bind_values), |r| r.get(0))
        .optional()?;
    if found.is_some() {
        return Err(AvailabilityError::Conflict {
            error_code: "AVAILABILITY_OVERLAP",
            message: "An effective availability policy already overlaps this period".to_string(),
            details: None,
        });
    }
    Ok(())
}

fn overlapping_scheduled_shifts_page(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    starts_at: &str,
    ends_at: Option<&str>,
    cursor: Option<&str>,
) -> Result<Vec<(String, String, String, i64)>, DbError> {
    let mut sql = String::from(
        "SELECT id, starts_at, ends_at, version
         FROM scheduled_shifts
         WHERE tenant_id = ?1 AND user_id = ?2 AND status = 'scheduled'
           AND ends_at > ?3",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        user_id.to_string().into(),
        starts_at.to_string().into(),
    ];
    if let Some(end) = ends_at {
        bind_values.push(end.to_string().into());
        sql.push_str(&format!(" AND starts_at < ?{}", bind_values.len()));
    }
    if let Some(c) = cursor {
        bind_values.push(c.to_string().into());
        sql.push_str(&format!(" AND id > ?{}", bind_values.len()));
    }
    sql.push_str(" ORDER BY id ASC LIMIT 50");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn preflight_availability_conn(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    starts_at: &str,
    ends_at: Option<&str>,
    time_zone: &str,
    slots: &[AvailabilitySlot],
) -> Result<String, AvailabilityError> {
    let mut hasher = Sha256::new();
    let mut cursor: Option<String> = None;
    loop {
        let rows = overlapping_scheduled_shifts_page(
            conn,
            tenant_id,
            user_id,
            starts_at,
            ends_at,
            cursor.as_deref(),
        )?;
        for (id, s_start, s_end, ver) in &rows {
            if !availability_slots_allow_shift(starts_at, ends_at, time_zone, slots, s_start, s_end)
            {
                return Err(AvailabilityError::Conflict {
                    error_code: "AVAILABILITY_SCHEDULE_CONFLICT",
                    message: "Resolve scheduled shifts outside this availability before saving"
                        .to_string(),
                    details: None,
                });
            }
            let line = json!({
                "id": id,
                "startsAt": s_start,
                "endsAt": s_end,
                "version": ver,
            })
            .to_string();
            hasher.update(line.as_bytes());
            hasher.update(b"\n");
        }
        if rows.len() < 50 {
            break;
        }
        cursor = rows.last().map(|r| r.0.clone());
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn assert_preflight_current_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    user_id: &str,
    starts_at: &str,
    ends_at: Option<&str>,
    expected: &str,
) -> Result<(), AvailabilityError> {
    let mut hasher = Sha256::new();
    let mut cursor: Option<String> = None;
    loop {
        let rows = overlapping_scheduled_shifts_page(
            tx,
            tenant_id,
            user_id,
            starts_at,
            ends_at,
            cursor.as_deref(),
        )?;
        for (id, s_start, s_end, ver) in &rows {
            let line = json!({
                "id": id,
                "startsAt": s_start,
                "endsAt": s_end,
                "version": ver,
            })
            .to_string();
            hasher.update(line.as_bytes());
            hasher.update(b"\n");
        }
        if rows.len() < 50 {
            break;
        }
        cursor = rows.last().map(|r| r.0.clone());
    }
    let digest = format!("{:x}", hasher.finalize());
    if digest != expected {
        return Err(AvailabilityError::Conflict {
            error_code: "AVAILABILITY_SCHEDULE_CHANGED",
            message: "Scheduled shifts changed during validation; refresh and retry".to_string(),
            details: None,
        });
    }
    Ok(())
}

fn assert_actor_and_clock_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    clock: &crate::locale::TenantBusinessClock,
) -> Result<(), AvailabilityError> {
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
        return Err(AvailabilityError::Forbidden {
            error_code: "AUTH_IDENTITY_CHANGED",
            message: "Workforce authority changed; sign in again".to_string(),
        });
    }
    assert_tenant_business_clock_current(tx, tenant_id, clock, Utc::now())?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn record_availability_event_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &AvailabilityRawRow,
    before: Option<&AvailabilityRawRow>,
    kind: &str,
    reason: &str,
) -> Result<AvailabilityMutationResult, AvailabilityError> {
    let before_json = before.map(|b| {
        serde_json::to_string(&availability_snapshot(b)).unwrap_or_else(|_| "{}".to_string())
    });
    let after_json =
        serde_json::to_string(&availability_snapshot(row)).unwrap_or_else(|_| "{}".to_string());
    tx.execute(
        "INSERT INTO employee_availability_events (
            id, tenant_id, availability_id, version, kind, actor_id,
            operation_id, reason, before_json, after_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            nanoid_21(),
            tenant_id,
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

    let result = AvailabilityMutationResult {
        id: row.id.clone(),
        version: row.version,
        status: row.status.clone(),
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    let audit_before = before.map(|b| json!({ "version": b.version }));
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "availability.changed",
            resource_type: "availability",
            resource_id: &row.id,
            before: audit_before.as_ref(),
            after: Some(&result_val),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "employee_availability",
            entity_id: &row.id,
            operation: if before.is_some() { "update" } else { "create" },
            data: &result_val,
            device_id: Some(meta.lookup.device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
        },
    )?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
fn insert_availability_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    user_id: &str,
    from_date: &str,
    until_date: Option<&str>,
    starts_at: &str,
    ends_at: Option<&str>,
    time_zone: &str,
    sorted_slots: &[AvailabilitySlot],
    replaces_id: Option<&str>,
) -> Result<AvailabilityRawRow, AvailabilityError> {
    let id = nanoid_21();
    let now = now_iso_utc();
    let slots_json = serde_json::to_string(sorted_slots).unwrap_or_else(|_| "[]".to_string());
    tx.execute(
        "INSERT INTO employee_availability (
            id, tenant_id, user_id, status, from_date, until_date, starts_at, ends_at,
            time_zone, slots_json, replaces_id, version, created_by_user_id,
            updated_by_user_id, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, 'active', ?4, ?5, ?6, ?7, ?8, ?9, ?10, 1, ?11, ?11, ?12, ?12
         )",
        params![
            id,
            tenant_id,
            user_id,
            from_date,
            until_date,
            starts_at,
            ends_at,
            time_zone,
            slots_json,
            replaces_id,
            actor_id,
            now,
        ],
    )?;
    let row = tx.query_row(
        "SELECT id, user_id, status, from_date, until_date, starts_at, ends_at,
                time_zone, slots_json, replaces_id, version, updated_at
         FROM employee_availability
         WHERE tenant_id = ?1 AND id = ?2
         LIMIT 1",
        params![tenant_id, id],
        map_availability_raw,
    )?;
    Ok(row)
}

#[derive(Debug, Clone)]
pub struct CreateAvailabilityInput {
    pub user_id: String,
    pub from_date: String,
    pub until_date: Option<String>,
    pub slots: Vec<AvailabilitySlot>,
    pub reason: String,
}

#[allow(clippy::too_many_arguments)]
pub fn create_availability_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    input: &CreateAvailabilityInput,
) -> Result<AvailabilityMutationResult, AvailabilityError> {
    let sorted_slots = validate_and_sort_availability_slots(&input.slots).map_err(|msg| {
        AvailabilityError::BadRequest {
            error_code: "AVAILABILITY_WINDOW_INVALID",
            message: msg.to_string(),
        }
    })?;
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    assert_target_conn(conn, tenant_id, actor_role, &input.user_id, true)?;
    let Some((starts_at, ends_at)) = resolve_availability_window_instants(
        &input.from_date,
        input.until_date.as_deref(),
        &clock.timezone,
    ) else {
        return Err(AvailabilityError::BadRequest {
            error_code: "AVAILABILITY_WINDOW_INVALID",
            message: "The availability dates do not form a valid business period".to_string(),
        });
    };
    assert_no_availability_overlap_conn(
        conn,
        tenant_id,
        &input.user_id,
        &starts_at,
        ends_at.as_deref(),
        None,
    )?;
    let fingerprint = preflight_availability_conn(
        conn,
        tenant_id,
        &input.user_id,
        &starts_at,
        ends_at.as_deref(),
        &clock.timezone,
        &sorted_slots,
    )?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_actor_and_clock_in_tx(&tx, tenant_id, actor_id, actor_role, &clock)?;
    assert_target_conn(&tx, tenant_id, actor_role, &input.user_id, true)?;
    assert_no_availability_overlap_conn(
        &tx,
        tenant_id,
        &input.user_id,
        &starts_at,
        ends_at.as_deref(),
        None,
    )?;
    assert_preflight_current_tx(
        &tx,
        tenant_id,
        &input.user_id,
        &starts_at,
        ends_at.as_deref(),
        &fingerprint,
    )?;
    let row = insert_availability_in_tx(
        &tx,
        tenant_id,
        actor_id,
        &input.user_id,
        &input.from_date,
        input.until_date.as_deref(),
        &starts_at,
        ends_at.as_deref(),
        &clock.timezone,
        &sorted_slots,
        None,
    )?;
    let result = record_availability_event_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        actor_id,
        meta,
        &row,
        None,
        "created",
        &input.reason,
    )?;
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_val,
    )?;
    tx.commit()?;
    Ok(result)
}

#[derive(Debug, Clone)]
pub struct ReplaceAvailabilityInput {
    pub id: String,
    pub expected_version: i64,
    pub from_date: String,
    pub slots: Vec<AvailabilitySlot>,
    pub reason: String,
}

#[allow(clippy::too_many_arguments)]
pub fn replace_availability_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    input: &ReplaceAvailabilityInput,
) -> Result<AvailabilityReplaceResult, AvailabilityError> {
    let sorted_slots = validate_and_sort_availability_slots(&input.slots).map_err(|msg| {
        AvailabilityError::BadRequest {
            error_code: "AVAILABILITY_WINDOW_INVALID",
            message: msg.to_string(),
        }
    })?;
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let original = require_availability_conn(
        conn,
        tenant_id,
        actor_role,
        &input.id,
        input.expected_version,
        true,
    )?;
    if input.from_date <= original.from_date
        || original
            .until_date
            .as_deref()
            .is_some_and(|until| input.from_date.as_str() >= until)
    {
        return Err(AvailabilityError::BadRequest {
            error_code: "AVAILABILITY_WINDOW_INVALID",
            message: "The successor must begin strictly inside the original policy period"
                .to_string(),
        });
    }
    let Some((starts_at, ends_at)) = resolve_availability_window_instants(
        &input.from_date,
        original.until_date.as_deref(),
        &original.time_zone,
    ) else {
        return Err(AvailabilityError::BadRequest {
            error_code: "AVAILABILITY_WINDOW_INVALID",
            message: "The availability dates do not form a valid business period".to_string(),
        });
    };
    let fingerprint = preflight_availability_conn(
        conn,
        tenant_id,
        &original.user_id,
        &starts_at,
        ends_at.as_deref(),
        &original.time_zone,
        &sorted_slots,
    )?;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_actor_and_clock_in_tx(&tx, tenant_id, actor_id, actor_role, &clock)?;
    let current = require_availability_conn(
        &tx,
        tenant_id,
        actor_role,
        &input.id,
        input.expected_version,
        true,
    )?;
    assert_no_availability_overlap_conn(
        &tx,
        tenant_id,
        &current.user_id,
        &starts_at,
        ends_at.as_deref(),
        Some(&current.id),
    )?;
    assert_preflight_current_tx(
        &tx,
        tenant_id,
        &current.user_id,
        &starts_at,
        ends_at.as_deref(),
        &fingerprint,
    )?;

    let now = now_iso_utc();
    let changed = tx.execute(
        "UPDATE employee_availability
         SET until_date = ?1, ends_at = ?2, version = ?3, updated_at = ?4, updated_by_user_id = ?5
         WHERE tenant_id = ?6 AND id = ?7 AND version = ?8 AND status = 'active'",
        params![
            input.from_date,
            starts_at,
            input.expected_version + 1,
            now,
            actor_id,
            tenant_id,
            current.id,
            input.expected_version,
        ],
    )?;
    if changed == 0 {
        return Err(stale_version_err(input.expected_version));
    }
    let ended = tx.query_row(
        "SELECT id, user_id, status, from_date, until_date, starts_at, ends_at,
                time_zone, slots_json, replaces_id, version, updated_at
         FROM employee_availability
         WHERE tenant_id = ?1 AND id = ?2
         LIMIT 1",
        params![tenant_id, current.id],
        map_availability_raw,
    )?;
    let previous = record_availability_event_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        actor_id,
        meta,
        &ended,
        Some(&current),
        "ended",
        &input.reason,
    )?;
    let successor = insert_availability_in_tx(
        &tx,
        tenant_id,
        actor_id,
        &current.user_id,
        &input.from_date,
        current.until_date.as_deref(),
        &starts_at,
        ends_at.as_deref(),
        &current.time_zone,
        &sorted_slots,
        Some(&current.id),
    )?;
    let created = record_availability_event_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        actor_id,
        meta,
        &successor,
        None,
        "created",
        &input.reason,
    )?;
    let result = AvailabilityReplaceResult {
        id: created.id,
        version: created.version,
        status: created.status,
        previous,
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_val,
    )?;
    tx.commit()?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn void_availability_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    id: &str,
    expected_version: i64,
    reason: &str,
) -> Result<AvailabilityMutationResult, AvailabilityError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_actor_and_clock_in_tx(&tx, tenant_id, actor_id, actor_role, &clock)?;
    let before =
        require_availability_conn(&tx, tenant_id, actor_role, id, expected_version, false)?;
    let now = now_iso_utc();
    let changed = tx.execute(
        "UPDATE employee_availability
         SET status = 'voided', version = ?1, updated_at = ?2, updated_by_user_id = ?3
         WHERE tenant_id = ?4 AND id = ?5 AND version = ?6 AND status = 'active'",
        params![
            expected_version + 1,
            now,
            actor_id,
            tenant_id,
            before.id,
            expected_version,
        ],
    )?;
    if changed == 0 {
        return Err(stale_version_err(expected_version));
    }
    let row = tx.query_row(
        "SELECT id, user_id, status, from_date, until_date, starts_at, ends_at,
                time_zone, slots_json, replaces_id, version, updated_at
         FROM employee_availability
         WHERE tenant_id = ?1 AND id = ?2
         LIMIT 1",
        params![tenant_id, before.id],
        map_availability_raw,
    )?;
    let result = record_availability_event_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        actor_id,
        meta,
        &row,
        Some(&before),
        "voided",
        reason,
    )?;
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &result_val,
    )?;
    tx.commit()?;
    Ok(result)
}
