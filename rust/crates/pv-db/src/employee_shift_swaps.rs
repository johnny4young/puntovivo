//! Employee shift-swap repository (`workforce.shiftSwaps.*`), matching:
//! - `packages/server/src/services/labor/shift-swap-policy.ts`
//! - `packages/server/src/services/labor/shift-swap-reads.ts`
//! - `packages/server/src/application/workforce/shift-swaps.ts`

use std::collections::{BTreeSet, HashMap};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::dashboard::parse_supported_timezone;
use crate::employee_shifts::EmployeeShiftCommandMeta;
use crate::idempotency::complete_command_in_tx;
use crate::labor_policy::{MAX_SHIFT_DURATION_MS, availability_policy_allows_shift, parse_iso_ms};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_iso_utc};

const SWAP_HORIZON_MS: i64 = 120 * 24 * 60 * 60 * 1_000;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

#[derive(Debug)]
pub enum ShiftSwapError {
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

impl From<DbError> for ShiftSwapError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for ShiftSwapError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for ShiftSwapError {
    fn from(value: BusinessClockError) -> Self {
        Self::Clock(value)
    }
}

fn swap_not_found() -> ShiftSwapError {
    ShiftSwapError::NotFound {
        error_code: "SHIFT_SWAP_NOT_FOUND",
        message: "The shift exchange is not available".to_string(),
    }
}

fn swap_changed() -> ShiftSwapError {
    ShiftSwapError::Conflict {
        error_code: "SHIFT_SWAP_CHANGED",
        message: "The shifts changed or started; cancel this request and create a new one"
            .to_string(),
        details: None,
    }
}

fn swap_state_invalid() -> ShiftSwapError {
    ShiftSwapError::Conflict {
        error_code: "SHIFT_SWAP_STATE_INVALID",
        message: "This shift exchange decision is not available".to_string(),
        details: None,
    }
}

fn stale_version(entity: &str, supplied_version: i64) -> ShiftSwapError {
    ShiftSwapError::Conflict {
        error_code: "STALE_VERSION",
        message: format!("Stale {entity} version: no row matched version {supplied_version}"),
        details: Some(json!({
            "entity": entity,
            "suppliedVersion": supplied_version,
        })),
    }
}

// ============================================================================
// WIRE TYPES
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SwapShiftIntent {
    pub id: String,
    pub user_id: String,
    pub site_id: String,
    pub starts_at: String,
    pub ends_at: String,
    pub time_zone: String,
    pub version: i64,
    pub fingerprint: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ShiftSwapIntent {
    pub offered: SwapShiftIntent,
    pub requested: SwapShiftIntent,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwappableShiftItem {
    pub id: String,
    pub user_id: String,
    pub user_name: String,
    pub site_id: String,
    pub site_name: String,
    pub starts_at: String,
    pub ends_at: String,
    pub time_zone: String,
    pub version: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftCursor {
    pub starts_at: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwappableShiftsPage {
    pub items: Vec<SwappableShiftItem>,
    pub next_cursor: Option<ShiftCursor>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestCursor {
    pub created_at: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapDisplayUser {
    pub id: String,
    pub name: String,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SwapDisplayShift {
    pub id: String,
    pub user_id: String,
    pub site_id: String,
    pub starts_at: String,
    pub ends_at: String,
    pub time_zone: String,
    pub version: i64,
    pub site_name: String,
    pub site_active: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftSwapRequestItem {
    pub id: String,
    pub status: String,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
    pub requester: SwapDisplayUser,
    pub recipient: SwapDisplayUser,
    pub offered: SwapDisplayShift,
    pub requested: SwapDisplayShift,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftSwapsPage {
    pub items: Vec<ShiftSwapRequestItem>,
    pub next_cursor: Option<RequestCursor>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftSwapEventItem {
    pub id: String,
    pub version: i64,
    pub status: String,
    pub actor_id: String,
    pub actor_name: String,
    pub reason: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftSwapEventsPage {
    pub items: Vec<ShiftSwapEventItem>,
    pub next_before_version: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftSwapMutationResult {
    pub id: String,
    pub version: i64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SwapFullRow {
    id: String,
    tenant_id: String,
    requester_id: String,
    recipient_id: String,
    offered_shift_id: String,
    requested_shift_id: String,
    intent: ShiftSwapIntent,
    status: String,
    version: i64,
    offered_replacement_id: Option<String>,
    requested_replacement_id: Option<String>,
    updated_by_user_id: String,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Clone)]
struct ShiftRawRow {
    id: String,
    user_id: String,
    site_id: String,
    starts_at: String,
    ends_at: String,
    time_zone: String,
    status: String,
    notes: Option<String>,
    version: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ShiftFingerprintPayload<'a> {
    id: &'a str,
    user_id: &'a str,
    site_id: &'a str,
    starts_at: &'a str,
    ends_at: &'a str,
    time_zone: &'a str,
    version: i64,
    notes: Option<&'a str>,
    status: &'a str,
}

fn compute_shift_intent(row: &ShiftRawRow) -> SwapShiftIntent {
    let payload = ShiftFingerprintPayload {
        id: &row.id,
        user_id: &row.user_id,
        site_id: &row.site_id,
        starts_at: &row.starts_at,
        ends_at: &row.ends_at,
        time_zone: &row.time_zone,
        version: row.version,
        notes: row.notes.as_deref(),
        status: &row.status,
    };
    let serialized = serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string());
    let mut hasher = Sha256::new();
    hasher.update(serialized.as_bytes());
    let fingerprint = format!("{:x}", hasher.finalize());
    SwapShiftIntent {
        id: row.id.clone(),
        user_id: row.user_id.clone(),
        site_id: row.site_id.clone(),
        starts_at: row.starts_at.clone(),
        ends_at: row.ends_at.clone(),
        time_zone: row.time_zone.clone(),
        version: row.version,
        fingerprint,
    }
}

fn map_swap_full(r: &rusqlite::Row<'_>) -> rusqlite::Result<SwapFullRow> {
    let intent_raw: String = r.get(6)?;
    let intent: ShiftSwapIntent = serde_json::from_str(&intent_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(SwapFullRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        requester_id: r.get(2)?,
        recipient_id: r.get(3)?,
        offered_shift_id: r.get(4)?,
        requested_shift_id: r.get(5)?,
        intent,
        status: r.get(7)?,
        version: r.get(8)?,
        offered_replacement_id: r.get(9)?,
        requested_replacement_id: r.get(10)?,
        updated_by_user_id: r.get(11)?,
        created_at: r.get(12)?,
        updated_at: r.get(13)?,
    })
}

fn get_swap_conn(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<SwapFullRow, ShiftSwapError> {
    conn.query_row(
        "SELECT id, tenant_id, requester_id, recipient_id, offered_shift_id, requested_shift_id,
                intent_json, status, version, offered_replacement_id, requested_replacement_id,
                updated_by_user_id, created_at, updated_at
         FROM employee_shift_swaps
         WHERE tenant_id = ?1 AND id = ?2
         LIMIT 1",
        params![tenant_id, id],
        map_swap_full,
    )
    .optional()?
    .ok_or_else(swap_not_found)
}

fn get_swap_employee_conn(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<(String, bool), ShiftSwapError> {
    conn.query_row(
        "SELECT role, is_active FROM users WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
        params![tenant_id, id],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0)),
    )
    .optional()?
    .ok_or_else(swap_not_found)
}

fn can_manage_swap_conn(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    row: &SwapFullRow,
) -> Result<bool, ShiftSwapError> {
    if actor_role == "admin" {
        return Ok(true);
    }
    if actor_role != "manager" {
        return Ok(false);
    }
    let (req_role, _) = get_swap_employee_conn(conn, tenant_id, &row.requester_id)?;
    let (rec_role, _) = get_swap_employee_conn(conn, tenant_id, &row.recipient_id)?;
    Ok(req_role != "admin" && rec_role != "admin")
}

fn get_swap_shift_conn(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<ShiftRawRow, ShiftSwapError> {
    conn.query_row(
        "SELECT id, user_id, site_id, starts_at, ends_at, time_zone, status, notes, version
         FROM scheduled_shifts
         WHERE tenant_id = ?1 AND id = ?2
         LIMIT 1",
        params![tenant_id, id],
        |r| {
            Ok(ShiftRawRow {
                id: r.get(0)?,
                user_id: r.get(1)?,
                site_id: r.get(2)?,
                starts_at: r.get(3)?,
                ends_at: r.get(4)?,
                time_zone: r.get(5)?,
                status: r.get(6)?,
                notes: r.get(7)?,
                version: r.get(8)?,
            })
        },
    )
    .optional()?
    .ok_or_else(swap_not_found)
}

fn assert_swappable_conn(
    conn: &Connection,
    tenant_id: &str,
    row: &ShiftRawRow,
    now_iso: &str,
) -> Result<(), ShiftSwapError> {
    let (Some(start_ms), Some(end_ms), Some(now_ms)) = (
        parse_iso_ms(&row.starts_at),
        parse_iso_ms(&row.ends_at),
        parse_iso_ms(now_iso),
    ) else {
        return Err(swap_changed());
    };
    if row.version < 1
        || row.version >= MAX_SAFE_INTEGER
        || row.status != "scheduled"
        || start_ms <= now_ms
        || end_ms <= start_ms
        || end_ms - start_ms > MAX_SHIFT_DURATION_MS
    {
        return Err(swap_changed());
    }
    if epoch_ms_to_iso_utc(start_ms) != row.starts_at || epoch_ms_to_iso_utc(end_ms) != row.ends_at
    {
        return Err(swap_changed());
    }
    if parse_supported_timezone(&row.time_zone).is_none() {
        return Err(swap_changed());
    }
    let site_active: Option<String> = conn
        .query_row(
            "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, row.site_id],
            |r| r.get(0),
        )
        .optional()?;
    let (_, emp_active) = get_swap_employee_conn(conn, tenant_id, &row.user_id)?;
    if site_active.is_none() || !emp_active {
        return Err(swap_changed());
    }
    Ok(())
}

fn current_swap_pair_conn(
    conn: &Connection,
    tenant_id: &str,
    swap: &SwapFullRow,
    now_iso: &str,
) -> Result<(ShiftRawRow, ShiftRawRow), ShiftSwapError> {
    let offered = get_swap_shift_conn(conn, tenant_id, &swap.offered_shift_id)?;
    let requested = get_swap_shift_conn(conn, tenant_id, &swap.requested_shift_id)?;
    for (row, intent) in [
        (&offered, &swap.intent.offered),
        (&requested, &swap.intent.requested),
    ] {
        assert_swappable_conn(conn, tenant_id, row, now_iso)?;
        if compute_shift_intent(row) != *intent {
            return Err(swap_changed());
        }
    }
    Ok((offered, requested))
}

fn assert_swap_assignment_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    user_id: &str,
    shift: &ShiftRawRow,
    excluded_ids: [&str; 2],
) -> Result<(), ShiftSwapError> {
    // 1. Approved time off conflict
    let time_off: Option<String> = tx
        .query_row(
            "SELECT id FROM employee_time_off
             WHERE tenant_id = ?1 AND user_id = ?2 AND status = 'approved'
               AND starts_at < ?3 AND ends_at > ?4
             LIMIT 1",
            params![tenant_id, user_id, shift.ends_at, shift.starts_at],
            |r| r.get(0),
        )
        .optional()?;
    if time_off.is_some() {
        return Err(ShiftSwapError::Conflict {
            error_code: "SCHEDULE_TIME_OFF_CONFLICT",
            message: "The employee has approved time off in this interval".to_string(),
            details: None,
        });
    }

    // 2. Active availability policy conflict
    let mut av_stmt = tx.prepare(
        "SELECT starts_at, ends_at, time_zone, slots_json
         FROM employee_availability
         WHERE tenant_id = ?1 AND user_id = ?2 AND status = 'active'
           AND starts_at < ?3 AND (ends_at IS NULL OR ends_at > ?4)
         LIMIT 101",
    )?;
    let policies: Vec<(String, Option<String>, String, String)> = av_stmt
        .query_map(
            params![tenant_id, user_id, shift.ends_at, shift.starts_at],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if policies.len() > 100
        || policies.iter().any(|(s, e, tz, slots)| {
            !availability_policy_allows_shift(
                s,
                e.as_deref(),
                tz,
                slots,
                &shift.starts_at,
                &shift.ends_at,
            )
        })
    {
        return Err(ShiftSwapError::Conflict {
            error_code: "SCHEDULE_AVAILABILITY_CONFLICT",
            message: "The shift falls outside the employee availability".to_string(),
            details: None,
        });
    }

    // 3. Scheduled shift overlap (excluding the two shifts being exchanged)
    let conflict: Option<String> = tx
        .query_row(
            "SELECT id FROM scheduled_shifts
             WHERE tenant_id = ?1 AND user_id = ?2 AND status = 'scheduled'
               AND starts_at < ?3 AND ends_at > ?4
               AND id NOT IN (?5, ?6)
             LIMIT 1",
            params![
                tenant_id,
                user_id,
                shift.ends_at,
                shift.starts_at,
                excluded_ids[0],
                excluded_ids[1],
            ],
            |r| r.get(0),
        )
        .optional()?;
    if conflict.is_some() {
        return Err(ShiftSwapError::Conflict {
            error_code: "SCHEDULE_SHIFT_OVERLAP",
            message: "The exchange conflicts with another scheduled shift".to_string(),
            details: None,
        });
    }
    Ok(())
}

// ============================================================================
// READS
// ============================================================================

fn future_window() -> (String, String) {
    let now_ms = Utc::now().timestamp_millis();
    (
        epoch_ms_to_iso_utc(now_ms),
        epoch_ms_to_iso_utc(now_ms + SWAP_HORIZON_MS),
    )
}

pub fn list_my_swappable_shifts(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    cursor: Option<(&str, &str)>,
    limit: i64,
) -> Result<SwappableShiftsPage, ShiftSwapError> {
    let (now, upper) = future_window();
    let mut sql = String::from(
        "SELECT ss.id, ss.user_id, u.name, ss.site_id, s.name,
                ss.starts_at, ss.ends_at, ss.time_zone, ss.version
         FROM scheduled_shifts ss
         INNER JOIN users u ON u.id = ss.user_id AND u.tenant_id = ?1 AND u.is_active = 1
         INNER JOIN sites s ON s.id = ss.site_id AND s.tenant_id = ?1 AND s.is_active = 1
         WHERE ss.tenant_id = ?1 AND ss.user_id = ?2 AND ss.status = 'scheduled'
           AND ss.starts_at > ?3 AND ss.starts_at < ?4
           AND NOT EXISTS (
               SELECT 1 FROM employee_shift_swap_claims c
               WHERE c.tenant_id = ?1 AND c.shift_id = ss.id
           )",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        user_id.to_string().into(),
        now.into(),
        upper.into(),
    ];
    if let Some((c_start, c_id)) = cursor {
        bind_values.push(c_start.to_string().into());
        let i_s = bind_values.len();
        bind_values.push(c_id.to_string().into());
        let i_id = bind_values.len();
        sql.push_str(&format!(
            " AND (ss.starts_at > ?{i_s} OR (ss.starts_at = ?{i_s} AND ss.id > ?{i_id}))"
        ));
    }
    bind_values.push((limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY ss.starts_at ASC, ss.id ASC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |r| {
            Ok(SwappableShiftItem {
                id: r.get(0)?,
                user_id: r.get(1)?,
                user_name: r.get(2)?,
                site_id: r.get(3)?,
                site_name: r.get(4)?,
                starts_at: r.get(5)?,
                ends_at: r.get(6)?,
                time_zone: r.get(7)?,
                version: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > limit;
    let items: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| ShiftCursor {
            starts_at: last.starts_at.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(SwappableShiftsPage { items, next_cursor })
}

#[allow(clippy::too_many_arguments)]
pub fn list_shift_swap_candidates(
    conn: &Connection,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    offered_shift_id: &str,
    offered_version: i64,
    cursor: Option<(&str, &str)>,
    limit: i64,
) -> Result<SwappableShiftsPage, ShiftSwapError> {
    let offered: Option<(String, i64, String, String)> = conn
        .query_row(
            "SELECT ss.id, ss.version, ss.status, ss.starts_at
             FROM scheduled_shifts ss
             INNER JOIN sites s ON s.id = ss.site_id AND s.tenant_id = ?1 AND s.is_active = 1
             WHERE ss.tenant_id = ?1 AND ss.id = ?2 AND ss.user_id = ?3
               AND NOT EXISTS (
                   SELECT 1 FROM employee_shift_swap_claims c
                   WHERE c.tenant_id = ?1 AND c.shift_id = ss.id
               )
             LIMIT 1",
            params![tenant_id, offered_shift_id, actor_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let (now, upper) = future_window();
    let Some((_, ver, status, starts_at)) = offered else {
        return Err(swap_not_found());
    };
    if ver != offered_version
        || status != "scheduled"
        || starts_at.as_str() <= now.as_str()
        || starts_at.as_str() >= upper.as_str()
    {
        return Err(swap_changed());
    }

    let mut sql = String::from(
        "SELECT ss.id, ss.user_id, u.name, ss.site_id, s.name,
                ss.starts_at, ss.ends_at, ss.time_zone, ss.version
         FROM scheduled_shifts ss
         INNER JOIN users u ON u.id = ss.user_id AND u.tenant_id = ?1 AND u.is_active = 1
         INNER JOIN sites s ON s.id = ss.site_id AND s.tenant_id = ?1 AND s.is_active = 1
         WHERE ss.tenant_id = ?1 AND ss.user_id != ?2 AND ss.status = 'scheduled'
           AND ss.starts_at > ?3 AND ss.starts_at < ?4
           AND NOT EXISTS (
               SELECT 1 FROM employee_shift_swap_claims c
               WHERE c.tenant_id = ?1 AND c.shift_id = ss.id
           )",
    );
    let mut bind_values: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        actor_id.to_string().into(),
        now.into(),
        upper.into(),
    ];
    if actor_role != "admin" {
        sql.push_str(" AND u.role != 'admin'");
    }
    if let Some((c_start, c_id)) = cursor {
        bind_values.push(c_start.to_string().into());
        let i_s = bind_values.len();
        bind_values.push(c_id.to_string().into());
        let i_id = bind_values.len();
        sql.push_str(&format!(
            " AND (ss.starts_at > ?{i_s} OR (ss.starts_at = ?{i_s} AND ss.id > ?{i_id}))"
        ));
    }
    bind_values.push((limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY ss.starts_at ASC, ss.id ASC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |r| {
            Ok(SwappableShiftItem {
                id: r.get(0)?,
                user_id: r.get(1)?,
                user_name: r.get(2)?,
                site_id: r.get(3)?,
                site_name: r.get(4)?,
                starts_at: r.get(5)?,
                ends_at: r.get(6)?,
                time_zone: r.get(7)?,
                version: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > limit;
    let items: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| ShiftCursor {
            starts_at: last.starts_at.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(SwappableShiftsPage { items, next_cursor })
}

struct RequestRowLite {
    id: String,
    requester_id: String,
    recipient_id: String,
    status: String,
    version: i64,
    intent: ShiftSwapIntent,
    created_at: String,
    updated_at: String,
}

fn enrich_request_page(
    conn: &Connection,
    tenant_id: &str,
    rows: Vec<RequestRowLite>,
    has_more: bool,
) -> Result<ShiftSwapsPage, ShiftSwapError> {
    let mut user_ids: BTreeSet<String> = BTreeSet::new();
    let mut site_ids: BTreeSet<String> = BTreeSet::new();
    for r in &rows {
        user_ids.insert(r.requester_id.clone());
        user_ids.insert(r.recipient_id.clone());
        site_ids.insert(r.intent.offered.site_id.clone());
        site_ids.insert(r.intent.requested.site_id.clone());
    }

    let mut user_map: HashMap<String, SwapDisplayUser> = HashMap::new();
    if !user_ids.is_empty() {
        let json_ids =
            serde_json::to_string(&user_ids.into_iter().collect::<Vec<_>>()).unwrap_or_default();
        let mut stmt = conn.prepare(
            "SELECT id, name, is_active FROM users
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, json_ids], |r| {
            Ok(SwapDisplayUser {
                id: r.get(0)?,
                name: r.get(1)?,
                is_active: r.get::<_, i64>(2)? != 0,
            })
        })? {
            let u = row?;
            user_map.insert(u.id.clone(), u);
        }
    }

    let mut site_map: HashMap<String, (String, bool)> = HashMap::new();
    if !site_ids.is_empty() {
        let json_ids =
            serde_json::to_string(&site_ids.into_iter().collect::<Vec<_>>()).unwrap_or_default();
        let mut stmt = conn.prepare(
            "SELECT id, name, is_active FROM sites
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, json_ids], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? != 0,
            ))
        })? {
            let (id, name, active) = row?;
            site_map.insert(id, (name, active));
        }
    }

    let mut items = Vec::with_capacity(rows.len());
    for r in rows {
        let requester = user_map
            .get(&r.requester_id)
            .cloned()
            .ok_or_else(swap_not_found)?;
        let recipient = user_map
            .get(&r.recipient_id)
            .cloned()
            .ok_or_else(swap_not_found)?;
        let (off_site_name, off_site_active) = site_map
            .get(&r.intent.offered.site_id)
            .cloned()
            .ok_or_else(swap_not_found)?;
        let (req_site_name, req_site_active) = site_map
            .get(&r.intent.requested.site_id)
            .cloned()
            .ok_or_else(swap_not_found)?;
        items.push(ShiftSwapRequestItem {
            id: r.id,
            status: r.status,
            version: r.version,
            created_at: r.created_at,
            updated_at: r.updated_at,
            requester,
            recipient,
            offered: SwapDisplayShift {
                id: r.intent.offered.id,
                user_id: r.intent.offered.user_id,
                site_id: r.intent.offered.site_id,
                starts_at: r.intent.offered.starts_at,
                ends_at: r.intent.offered.ends_at,
                time_zone: r.intent.offered.time_zone,
                version: r.intent.offered.version,
                site_name: off_site_name,
                site_active: off_site_active,
            },
            requested: SwapDisplayShift {
                id: r.intent.requested.id,
                user_id: r.intent.requested.user_id,
                site_id: r.intent.requested.site_id,
                starts_at: r.intent.requested.starts_at,
                ends_at: r.intent.requested.ends_at,
                time_zone: r.intent.requested.time_zone,
                version: r.intent.requested.version,
                site_name: req_site_name,
                site_active: req_site_active,
            },
        });
    }
    let next_cursor = if has_more {
        items.last().map(|last| RequestCursor {
            created_at: last.created_at.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(ShiftSwapsPage { items, next_cursor })
}

fn map_request_lite(r: &rusqlite::Row<'_>) -> rusqlite::Result<RequestRowLite> {
    let intent_raw: String = r.get(5)?;
    let intent: ShiftSwapIntent = serde_json::from_str(&intent_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(5, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(RequestRowLite {
        id: r.get(0)?,
        requester_id: r.get(1)?,
        recipient_id: r.get(2)?,
        status: r.get(3)?,
        version: r.get(4)?,
        intent,
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

pub fn list_my_shift_swaps(
    conn: &mut Connection,
    tenant_id: &str,
    user_id: &str,
    status: Option<&str>,
    cursor: Option<(&str, &str)>,
    limit: i64,
) -> Result<ShiftSwapsPage, ShiftSwapError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let mut sql = String::from(
        "SELECT id, requester_id, recipient_id, status, version, intent_json, created_at, updated_at
         FROM employee_shift_swaps
         WHERE tenant_id = ?1 AND (requester_id = ?2 OR recipient_id = ?2)",
    );
    let mut bind_values: Vec<rusqlite::types::Value> =
        vec![tenant_id.to_string().into(), user_id.to_string().into()];
    if let Some(st) = status {
        bind_values.push(st.to_string().into());
        sql.push_str(&format!(" AND status = ?{}", bind_values.len()));
    }
    if let Some((c_at, c_id)) = cursor {
        bind_values.push(c_at.to_string().into());
        let i_at = bind_values.len();
        bind_values.push(c_id.to_string().into());
        let i_id = bind_values.len();
        sql.push_str(&format!(
            " AND (created_at < ?{i_at} OR (created_at = ?{i_at} AND id < ?{i_id}))"
        ));
    }
    bind_values.push((limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY created_at DESC, id DESC LIMIT ?{}",
        bind_values.len()
    ));

    let rows: Vec<RequestRowLite> = {
        let mut stmt = tx.prepare(&sql)?;
        stmt.query_map(rusqlite::params_from_iter(bind_values), map_request_lite)?
            .collect::<Result<Vec<_>, _>>()?
    };
    let has_more = (rows.len() as i64) > limit;
    let slice: Vec<_> = rows.into_iter().take(limit as usize).collect();
    enrich_request_page(&tx, tenant_id, slice, has_more)
}

#[allow(clippy::too_many_arguments)]
pub fn list_manager_shift_swaps(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    status: Option<&str>,
    cursor: Option<(&str, &str)>,
    limit: i64,
) -> Result<ShiftSwapsPage, ShiftSwapError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let mut sql = String::from(
        "SELECT id, requester_id, recipient_id, status, version, intent_json, created_at, updated_at
         FROM employee_shift_swaps
         WHERE tenant_id = ?1 AND requester_id != ?2 AND recipient_id != ?2",
    );
    let mut bind_values: Vec<rusqlite::types::Value> =
        vec![tenant_id.to_string().into(), actor_id.to_string().into()];
    if let Some(st) = status {
        bind_values.push(st.to_string().into());
        sql.push_str(&format!(" AND status = ?{}", bind_values.len()));
    } else {
        sql.push_str(" AND status IN ('requested', 'accepted')");
    }
    if actor_role != "admin" {
        sql.push_str(
            " AND NOT EXISTS (
                 SELECT 1 FROM users u
                 WHERE u.tenant_id = ?1 AND u.role = 'admin'
                   AND (u.id = employee_shift_swaps.requester_id OR u.id = employee_shift_swaps.recipient_id)
             )",
        );
    }
    if let Some((c_at, c_id)) = cursor {
        bind_values.push(c_at.to_string().into());
        let i_at = bind_values.len();
        bind_values.push(c_id.to_string().into());
        let i_id = bind_values.len();
        sql.push_str(&format!(
            " AND (created_at < ?{i_at} OR (created_at = ?{i_at} AND id < ?{i_id}))"
        ));
    }
    bind_values.push((limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY created_at DESC, id DESC LIMIT ?{}",
        bind_values.len()
    ));

    let rows: Vec<RequestRowLite> = {
        let mut stmt = tx.prepare(&sql)?;
        stmt.query_map(rusqlite::params_from_iter(bind_values), map_request_lite)?
            .collect::<Result<Vec<_>, _>>()?
    };
    let has_more = (rows.len() as i64) > limit;
    let slice: Vec<_> = rows.into_iter().take(limit as usize).collect();
    enrich_request_page(&tx, tenant_id, slice, has_more)
}

#[allow(clippy::too_many_arguments)]
pub fn list_shift_swap_events(
    conn: &Connection,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    id: &str,
    before_version: Option<i64>,
    limit: i64,
) -> Result<ShiftSwapEventsPage, ShiftSwapError> {
    let row = get_swap_conn(conn, tenant_id, id)?;
    let is_participant = row.requester_id == actor_id || row.recipient_id == actor_id;
    if !is_participant && !can_manage_swap_conn(conn, tenant_id, actor_role, &row)? {
        return Err(swap_not_found());
    }

    let mut sql = String::from(
        "SELECT e.id, e.version, e.status, e.actor_id, u.name, e.reason, e.created_at
         FROM employee_shift_swap_events e
         INNER JOIN users u ON u.id = e.actor_id AND u.tenant_id = ?1
         WHERE e.tenant_id = ?1 AND e.request_id = ?2",
    );
    let mut bind_values: Vec<rusqlite::types::Value> =
        vec![tenant_id.to_string().into(), id.to_string().into()];
    if let Some(bv) = before_version {
        bind_values.push(bv.into());
        sql.push_str(&format!(" AND e.version < ?{}", bind_values.len()));
    }
    bind_values.push((limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY e.version DESC LIMIT ?{}",
        bind_values.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_values), |r| {
            Ok(ShiftSwapEventItem {
                id: r.get(0)?,
                version: r.get(1)?,
                status: r.get(2)?,
                actor_id: r.get(3)?,
                actor_name: r.get(4)?,
                reason: r.get(5)?,
                created_at: r.get(6)?,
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
    Ok(ShiftSwapEventsPage {
        items,
        next_before_version,
    })
}

// ============================================================================
// WRITES
// ============================================================================

fn with_employee_writer_tx<T, F>(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    action: F,
) -> Result<T, ShiftSwapError>
where
    F: FnOnce(&Transaction<'_>) -> Result<T, ShiftSwapError>,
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
    let valid_role = matches!(actor_role, "admin" | "manager" | "cashier" | "viewer");
    if tenant_active.is_none() || live_role.as_deref() != Some(actor_role) || !valid_role {
        return Err(ShiftSwapError::Forbidden {
            error_code: "AUTH_IDENTITY_CHANGED",
            message: "Workforce authority changed; sign in again".to_string(),
        });
    }
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;
    let out = action(&tx)?;
    tx.commit()?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn record_swap_event_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &SwapFullRow,
    reason: Option<&str>,
) -> Result<ShiftSwapMutationResult, ShiftSwapError> {
    let snapshot_json = serde_json::to_string(row).unwrap_or_else(|_| "{}".to_string());
    tx.execute(
        "INSERT INTO employee_shift_swap_events (
            id, tenant_id, request_id, version, status, actor_id, operation_id,
            reason, snapshot_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            nanoid_21(),
            tenant_id,
            row.id,
            row.version,
            row.status,
            actor_id,
            meta.operation_id,
            reason,
            snapshot_json,
            row.updated_at,
        ],
    )?;

    let result = ShiftSwapMutationResult {
        id: row.id.clone(),
        version: row.version,
        status: row.status.clone(),
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "shift_swap.changed",
            resource_type: "shift_swap",
            resource_id: &row.id,
            before: None,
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
            entity_type: "employee_shift_swaps",
            entity_id: &row.id,
            operation: if row.version == 1 { "create" } else { "update" },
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
pub struct CreateShiftSwapInput {
    pub offered_shift_id: String,
    pub requested_shift_id: String,
    pub offered_version: i64,
    pub requested_version: i64,
    pub reason: String,
}

#[allow(clippy::too_many_arguments)]
pub fn create_shift_swap_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    input: &CreateShiftSwapInput,
) -> Result<ShiftSwapMutationResult, ShiftSwapError> {
    with_employee_writer_tx(conn, tenant_id, actor_id, actor_role, |tx| {
        let now = now_iso_utc();
        let offered = get_swap_shift_conn(tx, tenant_id, &input.offered_shift_id)?;
        let requested = get_swap_shift_conn(tx, tenant_id, &input.requested_shift_id)?;
        if offered.user_id != actor_id || requested.user_id == actor_id {
            return Err(swap_not_found());
        }
        if actor_role != "admin" {
            let (req_role, _) = get_swap_employee_conn(tx, tenant_id, &requested.user_id)?;
            if req_role == "admin" {
                return Err(swap_not_found());
            }
        }
        assert_swappable_conn(tx, tenant_id, &offered, &now)?;
        assert_swappable_conn(tx, tenant_id, &requested, &now)?;
        if offered.version != input.offered_version || requested.version != input.requested_version
        {
            return Err(swap_changed());
        }

        let claimed: Option<String> = tx
            .query_row(
                "SELECT shift_id FROM employee_shift_swap_claims
                 WHERE tenant_id = ?1 AND shift_id IN (?2, ?3)
                 LIMIT 1",
                params![tenant_id, offered.id, requested.id],
                |r| r.get(0),
            )
            .optional()?;
        if claimed.is_some() {
            return Err(ShiftSwapError::Conflict {
                error_code: "SHIFT_SWAP_CLAIMED",
                message: "One of the shifts already has an active exchange request".to_string(),
                details: None,
            });
        }

        let id = nanoid_21();
        let intent = ShiftSwapIntent {
            offered: compute_shift_intent(&offered),
            requested: compute_shift_intent(&requested),
        };
        let intent_json = serde_json::to_string(&intent).unwrap_or_else(|_| "{}".to_string());
        tx.execute(
            "INSERT INTO employee_shift_swaps (
                id, tenant_id, requester_id, recipient_id, offered_shift_id, requested_shift_id,
                intent_json, status, version, offered_replacement_id, requested_replacement_id,
                updated_by_user_id, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7, 'requested', 1, NULL, NULL, ?8, ?9, ?9
             )",
            params![
                id,
                tenant_id,
                offered.user_id,
                requested.user_id,
                offered.id,
                requested.id,
                intent_json,
                actor_id,
                now,
            ],
        )?;
        for shift_id in [&offered.id, &requested.id] {
            tx.execute(
                "INSERT INTO employee_shift_swap_claims (tenant_id, shift_id, request_id)
                 VALUES (?1, ?2, ?3)",
                params![tenant_id, shift_id, id],
            )?;
        }
        let created = get_swap_conn(tx, tenant_id, &id)?;
        record_swap_event_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &created,
            Some(&input.reason),
        )
    })
}

fn assert_claims_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    row: &SwapFullRow,
) -> Result<(), ShiftSwapError> {
    let mut stmt = tx.prepare(
        "SELECT shift_id FROM employee_shift_swap_claims
         WHERE tenant_id = ?1 AND request_id = ?2",
    )?;
    let claims: Vec<String> = stmt
        .query_map(params![tenant_id, row.id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if claims.len() != 2
        || !claims.iter().any(|c| c == &row.offered_shift_id)
        || !claims.iter().any(|c| c == &row.requested_shift_id)
    {
        return Err(swap_changed());
    }
    Ok(())
}

fn replace_shift_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    original: &ShiftRawRow,
    new_user_id: &str,
    now_iso: &str,
) -> Result<String, ShiftSwapError> {
    let id = nanoid_21();
    tx.execute(
        "INSERT INTO scheduled_shifts (
            id, tenant_id, user_id, site_id, starts_at, ends_at, time_zone,
            status, notes, version, created_by_user_id, updated_by_user_id,
            created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'scheduled', ?8, 1, ?9, ?9, ?10, ?10)",
        params![
            id,
            tenant_id,
            new_user_id,
            original.site_id,
            original.starts_at,
            original.ends_at,
            original.time_zone,
            original.notes,
            actor_id,
            now_iso,
        ],
    )?;
    let sync_data = json!({
        "id": id,
        "siteId": original.site_id,
        "status": "scheduled",
        "version": 1,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "scheduled_shifts",
            entity_id: &id,
            operation: "create",
            data: &sync_data,
            device_id: Some(meta.lookup.device_id),
            operation_id: Some(meta.operation_id),
            idempotency_key: Some(meta.lookup.idempotency_key),
        },
    )?;
    Ok(id)
}

fn approve_swap_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &SwapFullRow,
    now_iso: &str,
) -> Result<(String, String), ShiftSwapError> {
    let (offered, requested) = current_swap_pair_conn(tx, tenant_id, row, now_iso)?;
    let excluded = [offered.id.as_str(), requested.id.as_str()];
    assert_swap_assignment_in_tx(tx, tenant_id, &requested.user_id, &offered, excluded)?;
    assert_swap_assignment_in_tx(tx, tenant_id, &offered.user_id, &requested, excluded)?;

    for shift in [&offered, &requested] {
        let next_ver = shift.version + 1;
        let changed = tx.execute(
            "UPDATE scheduled_shifts
             SET status = 'cancelled', cancelled_at = ?1, cancelled_by_user_id = ?2,
                 updated_by_user_id = ?2, updated_at = ?1, version = ?3
             WHERE tenant_id = ?4 AND id = ?5 AND version = ?6 AND status = 'scheduled'",
            params![
                now_iso,
                actor_id,
                next_ver,
                tenant_id,
                shift.id,
                shift.version,
            ],
        )?;
        if changed == 0 {
            return Err(stale_version("scheduledShift", shift.version));
        }
        let sync_data = json!({
            "id": shift.id,
            "siteId": shift.site_id,
            "status": "cancelled",
            "version": next_ver,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "scheduled_shifts",
                entity_id: &shift.id,
                operation: "update",
                data: &sync_data,
                device_id: Some(meta.lookup.device_id),
                operation_id: Some(meta.operation_id),
                idempotency_key: Some(meta.lookup.idempotency_key),
            },
        )?;
    }

    let offered_replacement_id = replace_shift_in_tx(
        tx,
        tenant_id,
        actor_id,
        meta,
        &offered,
        &requested.user_id,
        now_iso,
    )?;
    let requested_replacement_id = replace_shift_in_tx(
        tx,
        tenant_id,
        actor_id,
        meta,
        &requested,
        &offered.user_id,
        now_iso,
    )?;
    Ok((offered_replacement_id, requested_replacement_id))
}

#[derive(Debug, Clone)]
pub struct AdvanceShiftSwapInput {
    pub id: String,
    pub expected_version: i64,
    pub status: String,
    pub reason: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub fn advance_shift_swap_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    input: &AdvanceShiftSwapInput,
) -> Result<ShiftSwapMutationResult, ShiftSwapError> {
    with_employee_writer_tx(conn, tenant_id, actor_id, actor_role, |tx| {
        let row = get_swap_conn(tx, tenant_id, &input.id)?;
        let participant = row.requester_id == actor_id || row.recipient_id == actor_id;
        let manager = can_manage_swap_conn(tx, tenant_id, actor_role, &row)?;
        if !participant && !manager {
            return Err(swap_not_found());
        }
        if row.version != input.expected_version {
            return Err(stale_version("shift_swap", input.expected_version));
        }
        if !matches!(row.status.as_str(), "requested" | "accepted") {
            return Err(swap_state_invalid());
        }
        match input.status.as_str() {
            "accepted" => {
                if actor_id != row.recipient_id || row.status != "requested" {
                    return Err(swap_state_invalid());
                }
            }
            "cancelled" => {
                let allowed = actor_id == row.requester_id
                    || (actor_id == row.recipient_id && row.status == "accepted");
                if !allowed {
                    return Err(swap_state_invalid());
                }
            }
            "approved" => {
                if !manager || participant || row.status != "accepted" {
                    return Err(swap_state_invalid());
                }
            }
            "rejected" => {
                let allowed =
                    manager || (actor_id == row.recipient_id && row.status == "requested");
                if !allowed {
                    return Err(swap_state_invalid());
                }
            }
            _ => return Err(swap_state_invalid()),
        }

        let now = now_iso_utc();
        let mut replacements: Option<(String, String)> = None;
        if matches!(input.status.as_str(), "accepted" | "approved") {
            assert_claims_in_tx(tx, tenant_id, &row)?;
            if input.status == "accepted" {
                let _ = current_swap_pair_conn(tx, tenant_id, &row, &now)?;
            } else {
                replacements = Some(approve_swap_in_tx(
                    tx, tenant_id, actor_id, meta, &row, &now,
                )?);
            }
        }

        let next_version = input.expected_version + 1;
        let changed = if let Some((ref off_rep, ref req_rep)) = replacements {
            tx.execute(
                "UPDATE employee_shift_swaps
                 SET offered_replacement_id = ?1, requested_replacement_id = ?2,
                     status = ?3, version = ?4, updated_at = ?5, updated_by_user_id = ?6
                 WHERE tenant_id = ?7 AND id = ?8 AND version = ?9 AND status = ?10",
                params![
                    off_rep,
                    req_rep,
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
                "UPDATE employee_shift_swaps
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
            return Err(stale_version("shift_swap", input.expected_version));
        }

        if input.status != "accepted" {
            tx.execute(
                "DELETE FROM employee_shift_swap_claims
                 WHERE tenant_id = ?1 AND request_id = ?2",
                params![tenant_id, row.id],
            )?;
        }

        let updated = get_swap_conn(tx, tenant_id, &row.id)?;
        record_swap_event_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &updated,
            input.reason.as_deref(),
        )
    })
}
