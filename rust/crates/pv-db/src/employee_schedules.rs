//! Manager/admin scheduled shifts repository (`employeeShifts.schedule.*`),
//! matching `packages/server/src/services/labor/scheduled-shifts.ts`.

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::employee_shifts::EmployeeShiftCommandMeta;
use crate::idempotency::complete_command_in_tx;
use crate::labor_policy::{
    BROAD_QUERY_MARGIN_MS, MAX_LIST_DAYS, MAX_SHIFT_DURATION_MS, add_calendar_days_strict,
    availability_policy_allows_shift, calendar_date_in_tz, manager_can_target, parse_iso_ms,
    visible_roles_for_actor, zoned_wall_time_to_iso,
};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
    resolve_tenant_locale,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_iso_utc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleEmployeeOption {
    pub id: String,
    pub name: String,
    pub role: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleSiteOption {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleContextResponse {
    pub employees: Vec<ScheduleEmployeeOption>,
    pub sites: Vec<ScheduleSiteOption>,
    pub locale: String,
    pub time_zone: String,
    pub first_day_of_week: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledShiftRow {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub user_name: String,
    pub user_role: String,
    pub site_id: String,
    pub site_name: String,
    pub starts_at: String,
    pub ends_at: String,
    pub time_zone: String,
    pub status: String,
    pub notes: Option<String>,
    pub version: i64,
    pub created_by_user_id: String,
    pub updated_by_user_id: String,
    pub cancelled_at: Option<String>,
    pub cancelled_by_user_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduledShiftListItem {
    #[serde(flatten)]
    pub row: ScheduledShiftRow,
    pub is_reconciled: bool,
}

#[derive(Debug, Clone)]
pub struct ListScheduledShiftsInput {
    pub from_date: String,
    pub to_date: String,
    pub site_id: Option<String>,
    pub include_cancelled: bool,
}

#[derive(Debug, Clone)]
pub struct CreateScheduledShiftInput {
    pub user_id: String,
    pub site_id: String,
    pub start_date: String,
    pub start_time: String,
    pub end_date: String,
    pub end_time: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone)]
pub struct UpdateScheduledShiftInput {
    pub id: String,
    pub version: i64,
    pub user_id: String,
    pub site_id: String,
    pub start_date: String,
    pub start_time: String,
    pub end_date: String,
    pub end_time: String,
    pub notes: Option<String>,
}

#[derive(Debug)]
pub enum ScheduleError {
    BadRequest {
        error_code: &'static str,
        message: String,
    },
    Forbidden {
        error_code: &'static str,
        message: &'static str,
    },
    NotFound {
        error_code: &'static str,
        message: &'static str,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Clock(BusinessClockError),
    Db(DbError),
}

impl From<DbError> for ScheduleError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for ScheduleError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

impl From<BusinessClockError> for ScheduleError {
    fn from(e: BusinessClockError) -> Self {
        Self::Clock(e)
    }
}

fn normalize_notes(notes: Option<&str>) -> Option<String> {
    notes
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn assert_calendar_range(from_date: &str, to_date: &str) -> Result<(), ScheduleError> {
    let valid_from = add_calendar_days_strict(from_date, 0).as_deref() == Some(from_date);
    let valid_to = add_calendar_days_strict(to_date, 0).as_deref() == Some(to_date);
    if !valid_from || !valid_to {
        return Err(ScheduleError::BadRequest {
            error_code: "SCHEDULE_DATE_RANGE_INVALID",
            message: "The schedule date range is invalid.".to_string(),
        });
    }
    let Some(max_to) = add_calendar_days_strict(from_date, MAX_LIST_DAYS) else {
        return Err(ScheduleError::BadRequest {
            error_code: "SCHEDULE_DATE_RANGE_INVALID",
            message: "The schedule date range is invalid.".to_string(),
        });
    };
    if to_date <= from_date || max_to.as_str() < to_date {
        return Err(ScheduleError::BadRequest {
            error_code: "SCHEDULE_DATE_RANGE_INVALID",
            message: format!("Schedule ranges must span 1 to {MAX_LIST_DAYS} days."),
        });
    }
    Ok(())
}

fn resolve_window(
    start_date: &str,
    start_time: &str,
    end_date: &str,
    end_time: &str,
    time_zone: &str,
) -> Result<(String, String), ScheduleError> {
    let invalid = || ScheduleError::BadRequest {
        error_code: "SCHEDULE_WINDOW_INVALID",
        message: "The scheduled shift must be a valid local-time interval of at most 24 hours."
            .to_string(),
    };
    let Some(starts_at) = zoned_wall_time_to_iso(start_date, start_time, time_zone) else {
        return Err(invalid());
    };
    let Some(ends_at) = zoned_wall_time_to_iso(end_date, end_time, time_zone) else {
        return Err(invalid());
    };
    let (Some(s_ms), Some(e_ms)) = (parse_iso_ms(&starts_at), parse_iso_ms(&ends_at)) else {
        return Err(invalid());
    };
    let duration = e_ms - s_ms;
    if duration <= 0 || duration > MAX_SHIFT_DURATION_MS {
        return Err(invalid());
    }
    Ok((starts_at, ends_at))
}

fn assert_schedule_authority_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
) -> Result<(), ScheduleError> {
    let actor_db_role: Option<String> = tx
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
    if tenant_active.is_none()
        || actor_db_role.as_deref() != Some(actor_role)
        || !matches!(actor_role, "admin" | "manager")
    {
        return Err(ScheduleError::Forbidden {
            error_code: "AUTH_IDENTITY_CHANGED",
            message: "Scheduling authority changed; sign in again",
        });
    }
    Ok(())
}

fn get_active_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(String, String), ScheduleError> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT id, name FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![site_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    row.ok_or(ScheduleError::NotFound {
        error_code: "SCHEDULE_SITE_NOT_FOUND",
        message: "The active schedule site was not found.",
    })
}

fn get_schedulable_employee(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    user_id: &str,
) -> Result<(String, String, String), ScheduleError> {
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT id, name, role FROM users
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![user_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    match row {
        Some((id, name, role)) if manager_can_target(actor_role, &role) => Ok((id, name, role)),
        _ => Err(ScheduleError::NotFound {
            error_code: "SCHEDULE_EMPLOYEE_NOT_FOUND",
            message: "The employee is not available for scheduling.",
        }),
    }
}

fn assert_no_approved_time_off(
    tx: &Transaction<'_>,
    tenant_id: &str,
    user_id: &str,
    starts_at: &str,
    ends_at: &str,
) -> Result<(), ScheduleError> {
    let conflict: Option<String> = tx
        .query_row(
            "SELECT id FROM employee_time_off
             WHERE tenant_id = ?1
               AND user_id = ?2
               AND status = 'approved'
               AND starts_at < ?3
               AND ends_at > ?4
             LIMIT 1",
            params![tenant_id, user_id, ends_at, starts_at],
            |r| r.get(0),
        )
        .optional()?;
    if conflict.is_some() {
        return Err(ScheduleError::Conflict {
            error_code: "SCHEDULE_TIME_OFF_CONFLICT",
            message: "The employee has approved time off in this interval".to_string(),
            details: None,
        });
    }
    Ok(())
}

fn assert_shift_availability(
    tx: &Transaction<'_>,
    tenant_id: &str,
    user_id: &str,
    starts_at: &str,
    ends_at: &str,
) -> Result<(), ScheduleError> {
    let mut stmt = tx.prepare(
        "SELECT starts_at, ends_at, time_zone, slots_json
         FROM employee_availability
         WHERE tenant_id = ?1
           AND user_id = ?2
           AND status = 'active'
           AND starts_at < ?3
           AND (ends_at IS NULL OR ends_at > ?4)
         LIMIT 101",
    )?;
    let policies: Vec<(String, Option<String>, String, String)> = stmt
        .query_map(params![tenant_id, user_id, ends_at, starts_at], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if policies.len() > 100
        || policies.iter().any(|(ps, pe, tz, slots)| {
            !availability_policy_allows_shift(ps, pe.as_deref(), tz, slots, starts_at, ends_at)
        })
    {
        return Err(ScheduleError::Conflict {
            error_code: "SCHEDULE_AVAILABILITY_CONFLICT",
            message: "The shift falls outside the employee availability".to_string(),
            details: None,
        });
    }
    Ok(())
}

fn assert_no_overlap(
    tx: &Transaction<'_>,
    tenant_id: &str,
    user_id: &str,
    starts_at: &str,
    ends_at: &str,
    exclude_id: Option<&str>,
) -> Result<(), ScheduleError> {
    assert_no_approved_time_off(tx, tenant_id, user_id, starts_at, ends_at)?;
    assert_shift_availability(tx, tenant_id, user_id, starts_at, ends_at)?;

    let conflict: Option<String> = if let Some(ex) = exclude_id {
        tx.query_row(
            "SELECT id FROM scheduled_shifts
             WHERE tenant_id = ?1
               AND user_id = ?2
               AND status = 'scheduled'
               AND starts_at < ?3
               AND ends_at > ?4
               AND id != ?5
             LIMIT 1",
            params![tenant_id, user_id, ends_at, starts_at, ex],
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT id FROM scheduled_shifts
             WHERE tenant_id = ?1
               AND user_id = ?2
               AND status = 'scheduled'
               AND starts_at < ?3
               AND ends_at > ?4
             LIMIT 1",
            params![tenant_id, user_id, ends_at, starts_at],
            |r| r.get(0),
        )
        .optional()?
    };
    if let Some(conflicting_id) = conflict {
        return Err(ScheduleError::Conflict {
            error_code: "SCHEDULE_SHIFT_OVERLAP",
            message: "The employee already has a scheduled shift in this time window.".to_string(),
            details: Some(json!({ "conflictingShiftId": conflicting_id })),
        });
    }
    Ok(())
}

fn assert_schedule_not_reconciled(
    tx: &Transaction<'_>,
    tenant_id: &str,
    scheduled_shift_id: &str,
) -> Result<(), ScheduleError> {
    let frozen: Option<String> = tx
        .query_row(
            "SELECT id FROM employee_shift_reconciliations
             WHERE tenant_id = ?1 AND scheduled_shift_id = ?2
             LIMIT 1",
            params![tenant_id, scheduled_shift_id],
            |r| r.get(0),
        )
        .optional()?;
    if frozen.is_some() {
        return Err(ScheduleError::Conflict {
            error_code: "SCHEDULE_SHIFT_RECONCILED",
            message: "A reconciled scheduled shift is frozen as historical labor evidence"
                .to_string(),
            details: None,
        });
    }
    Ok(())
}

fn map_schedule_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ScheduledShiftRow> {
    Ok(ScheduledShiftRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        user_id: r.get(2)?,
        user_name: r.get(3)?,
        user_role: r.get(4)?,
        site_id: r.get(5)?,
        site_name: r.get(6)?,
        starts_at: r.get(7)?,
        ends_at: r.get(8)?,
        time_zone: r.get(9)?,
        status: r.get(10)?,
        notes: r.get(11)?,
        version: r.get(12)?,
        created_by_user_id: r.get(13)?,
        updated_by_user_id: r.get(14)?,
        cancelled_at: r.get(15)?,
        cancelled_by_user_id: r.get(16)?,
        created_at: r.get(17)?,
        updated_at: r.get(18)?,
    })
}

fn reload_schedule(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<ScheduledShiftRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT ss.id, ss.tenant_id, ss.user_id, u.name, u.role, ss.site_id, s.name,
                    ss.starts_at, ss.ends_at, ss.time_zone, ss.status, ss.notes, ss.version,
                    ss.created_by_user_id, ss.updated_by_user_id, ss.cancelled_at,
                    ss.cancelled_by_user_id, ss.created_at, ss.updated_at
             FROM scheduled_shifts ss
             INNER JOIN users u ON ss.user_id = u.id AND u.tenant_id = ?1
             INNER JOIN sites s ON ss.site_id = s.id AND s.tenant_id = ?1
             WHERE ss.id = ?2 AND ss.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, id],
            map_schedule_row,
        )
        .optional()?)
}

fn get_manageable_schedule(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    id: &str,
) -> Result<ScheduledShiftRow, ScheduleError> {
    let row = reload_schedule(conn, tenant_id, id)?;
    match row {
        Some(r) if manager_can_target(actor_role, &r.user_role) => Ok(r),
        _ => Err(ScheduleError::NotFound {
            error_code: "SCHEDULE_SHIFT_NOT_FOUND",
            message: "The scheduled shift was not found.",
        }),
    }
}

fn finish_schedule_in_tx(
    tx: &Transaction<'_>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    id: &str,
    sync_op: Option<&str>,
) -> Result<ScheduledShiftRow, ScheduleError> {
    let Some(row) = reload_schedule(tx, tenant_id, id)? else {
        return Err(ScheduleError::NotFound {
            error_code: "SCHEDULE_SHIFT_NOT_FOUND",
            message: "The scheduled shift was not found.",
        });
    };
    if let Some(op) = sync_op {
        let sync_data = json!({
            "id": row.id,
            "siteId": row.site_id,
            "version": row.version,
            "status": row.status,
        });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "scheduled_shifts",
                entity_id: &row.id,
                operation: op,
                data: &sync_data,
                device_id: Some(cmd.lookup.device_id),
                operation_id: Some(cmd.operation_id),
                idempotency_key: Some(cmd.lookup.idempotency_key),
            },
        )?;
    }
    let val = serde_json::to_value(&row).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        tx,
        &cmd.lookup,
        &cmd.identity,
        cmd.reservation_id,
        cmd.request_hash,
        &val,
    )?;
    Ok(row)
}

pub fn get_schedule_context(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
) -> Result<ScheduleContextResponse, DbError> {
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let roles = visible_roles_for_actor(actor_role);
    let roles_json = serde_json::to_string(&roles).unwrap_or_else(|_| "[]".to_string());

    let employees: Vec<ScheduleEmployeeOption> = {
        let mut stmt = conn.prepare(
            "SELECT id, name, role
             FROM users
             WHERE tenant_id = ?1
               AND is_active = 1
               AND role IN (SELECT value FROM json_each(?2))
             ORDER BY name ASC, id ASC",
        )?;
        stmt.query_map(params![tenant_id, roles_json], |r| {
            Ok(ScheduleEmployeeOption {
                id: r.get(0)?,
                name: r.get(1)?,
                role: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let sites: Vec<ScheduleSiteOption> = {
        let mut stmt = conn.prepare(
            "SELECT id, name FROM sites
             WHERE tenant_id = ?1 AND is_active = 1
             ORDER BY name ASC, id ASC",
        )?;
        stmt.query_map(params![tenant_id], |r| {
            Ok(ScheduleSiteOption {
                id: r.get(0)?,
                name: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    Ok(ScheduleContextResponse {
        employees,
        sites,
        locale: locale.locale,
        time_zone: locale.timezone,
        first_day_of_week: locale.first_day_of_week,
    })
}

pub fn list_scheduled_shifts(
    conn: &Connection,
    tenant_id: &str,
    actor_role: &str,
    input: &ListScheduledShiftsInput,
) -> Result<Vec<ScheduledShiftListItem>, ScheduleError> {
    assert_calendar_range(&input.from_date, &input.to_date)?;
    if let Some(ref sid) = input.site_id {
        get_active_site(conn, tenant_id, sid)?;
    }

    let from_ms = parse_iso_ms(&format!("{}T00:00:00.000Z", input.from_date)).ok_or_else(|| {
        ScheduleError::BadRequest {
            error_code: "SCHEDULE_DATE_RANGE_INVALID",
            message: "The schedule date range is invalid.".to_string(),
        }
    })?;
    let to_ms = parse_iso_ms(&format!("{}T00:00:00.000Z", input.to_date)).ok_or_else(|| {
        ScheduleError::BadRequest {
            error_code: "SCHEDULE_DATE_RANGE_INVALID",
            message: "The schedule date range is invalid.".to_string(),
        }
    })?;
    let lower = epoch_ms_to_iso_utc(from_ms - BROAD_QUERY_MARGIN_MS);
    let upper = epoch_ms_to_iso_utc(to_ms + BROAD_QUERY_MARGIN_MS);

    let mut sql = String::from(
        "SELECT ss.id, ss.tenant_id, ss.user_id, u.name, u.role, ss.site_id, s.name,
                ss.starts_at, ss.ends_at, ss.time_zone, ss.status, ss.notes, ss.version,
                ss.created_by_user_id, ss.updated_by_user_id, ss.cancelled_at,
                ss.cancelled_by_user_id, ss.created_at, ss.updated_at, r.id
         FROM scheduled_shifts ss
         INNER JOIN users u ON ss.user_id = u.id AND u.tenant_id = ?1
         INNER JOIN sites s ON ss.site_id = s.id AND s.tenant_id = ?1
         LEFT JOIN employee_shift_reconciliations r
           ON r.tenant_id = ?1 AND r.scheduled_shift_id = ss.id
         WHERE ss.tenant_id = ?1
           AND ss.starts_at < ?2
           AND ss.ends_at > ?3",
    );
    let mut bind: Vec<rusqlite::types::Value> = vec![
        rusqlite::types::Value::Text(tenant_id.to_string()),
        rusqlite::types::Value::Text(upper),
        rusqlite::types::Value::Text(lower),
    ];
    if !input.include_cancelled {
        sql.push_str(" AND ss.status = 'scheduled'");
    }
    if let Some(ref sid) = input.site_id {
        bind.push(rusqlite::types::Value::Text(sid.clone()));
        sql.push_str(&format!(" AND ss.site_id = ?{}", bind.len()));
    }
    if actor_role == "manager" {
        sql.push_str(" AND u.role != 'admin'");
    }
    sql.push_str(" ORDER BY ss.starts_at ASC, u.name ASC, ss.id ASC");

    let mut stmt = conn.prepare(&sql)?;
    let rows: Vec<ScheduledShiftListItem> = stmt
        .query_map(rusqlite::params_from_iter(bind.iter()), |r| {
            let row = map_schedule_row(r)?;
            let rec_id: Option<String> = r.get(19)?;
            Ok(ScheduledShiftListItem {
                row,
                is_reconciled: rec_id.is_some(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(rows
        .into_iter()
        .filter(|item| {
            let Some(local_start) = calendar_date_in_tz(&item.row.starts_at, &item.row.time_zone)
            else {
                return false;
            };
            let Some(end_ms) = parse_iso_ms(&item.row.ends_at) else {
                return false;
            };
            let inclusive_end = epoch_ms_to_iso_utc(end_ms - 1);
            let Some(local_end) = calendar_date_in_tz(&inclusive_end, &item.row.time_zone) else {
                return false;
            };
            local_start.as_str() < input.to_date.as_str()
                && local_end.as_str() >= input.from_date.as_str()
        })
        .collect())
}

pub fn create_scheduled_shift_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    input: &CreateScheduledShiftInput,
) -> Result<ScheduledShiftRow, ScheduleError> {
    let now_utc = Utc::now();
    let clock = resolve_tenant_business_clock(conn, tenant_id, now_utc)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_schedule_authority_in_tx(&tx, tenant_id, actor_id, actor_role)?;
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;

    let (emp_id, emp_name, _) =
        get_schedulable_employee(&tx, tenant_id, actor_role, &input.user_id)?;
    let (site_id, site_name) = get_active_site(&tx, tenant_id, &input.site_id)?;
    let (starts_at, ends_at) = resolve_window(
        &input.start_date,
        &input.start_time,
        &input.end_date,
        &input.end_time,
        &clock.timezone,
    )?;
    assert_no_overlap(&tx, tenant_id, &emp_id, &starts_at, &ends_at, None)?;

    let id = nanoid_21();
    let now_iso = now_iso_utc();
    let notes = normalize_notes(input.notes.as_deref());
    let ins = tx.execute(
        "INSERT INTO scheduled_shifts (
            id, tenant_id, user_id, site_id, starts_at, ends_at, time_zone,
            status, notes, version, created_by_user_id, updated_by_user_id,
            created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'scheduled', ?8, 1, ?9, ?9, ?10, ?10)",
        params![
            id,
            tenant_id,
            emp_id,
            site_id,
            starts_at,
            ends_at,
            clock.timezone,
            notes,
            actor_id,
            now_iso,
        ],
    );
    if let Err(err) = ins {
        if err.to_string().contains("SCHEDULE_SHIFT_OVERLAP") {
            return Err(ScheduleError::Conflict {
                error_code: "SCHEDULE_SHIFT_OVERLAP",
                message: "The employee already has a scheduled shift in this time window."
                    .to_string(),
                details: None,
            });
        }
        return Err(ScheduleError::from(err));
    }

    let after = json!({
        "userId": emp_id,
        "siteId": site_id,
        "startsAt": starts_at,
        "endsAt": ends_at,
        "timeZone": clock.timezone,
        "notes": notes,
    });
    let metadata = json!({
        "employeeName": emp_name,
        "siteName": site_name,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "scheduled_shift.create",
            resource_type: "scheduled_shift",
            resource_id: &id,
            before: None,
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let out = finish_schedule_in_tx(&tx, cmd, tenant_id, &id, Some("create"))?;
    tx.commit()?;
    Ok(out)
}

pub fn update_scheduled_shift_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    input: &UpdateScheduledShiftInput,
) -> Result<ScheduledShiftRow, ScheduleError> {
    let now_utc = Utc::now();
    let clock = resolve_tenant_business_clock(conn, tenant_id, now_utc)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_schedule_authority_in_tx(&tx, tenant_id, actor_id, actor_role)?;
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;

    let existing = get_manageable_schedule(&tx, tenant_id, actor_role, &input.id)?;
    assert_schedule_not_reconciled(&tx, tenant_id, &existing.id)?;
    if existing.version != input.version {
        return Err(ScheduleError::Conflict {
            error_code: "STALE_VERSION",
            message: format!(
                "Stale scheduledShift version: no row matched version {}",
                input.version
            ),
            details: Some(json!({ "entity": "scheduledShift", "suppliedVersion": input.version })),
        });
    }
    if existing.status != "scheduled" {
        return Err(ScheduleError::Conflict {
            error_code: "SCHEDULE_SHIFT_CANCELLED",
            message: "A cancelled scheduled shift cannot be edited.".to_string(),
            details: None,
        });
    }

    let (emp_id, emp_name, _) =
        get_schedulable_employee(&tx, tenant_id, actor_role, &input.user_id)?;
    let (site_id, site_name) = get_active_site(&tx, tenant_id, &input.site_id)?;
    let (starts_at, ends_at) = resolve_window(
        &input.start_date,
        &input.start_time,
        &input.end_date,
        &input.end_time,
        &clock.timezone,
    )?;
    let notes = normalize_notes(input.notes.as_deref());
    assert_no_overlap(
        &tx,
        tenant_id,
        &emp_id,
        &starts_at,
        &ends_at,
        Some(&existing.id),
    )?;

    let now_iso = now_iso_utc();
    let next_version = input.version + 1;
    let upd = tx.execute(
        "UPDATE scheduled_shifts
         SET user_id = ?1,
             site_id = ?2,
             starts_at = ?3,
             ends_at = ?4,
             time_zone = ?5,
             notes = ?6,
             version = ?7,
             updated_by_user_id = ?8,
             updated_at = ?9
         WHERE id = ?10 AND tenant_id = ?11 AND status = 'scheduled' AND version = ?12",
        params![
            emp_id,
            site_id,
            starts_at,
            ends_at,
            clock.timezone,
            notes,
            next_version,
            actor_id,
            now_iso,
            existing.id,
            tenant_id,
            input.version,
        ],
    );
    let changed = match upd {
        Ok(n) => n,
        Err(err) => {
            if err.to_string().contains("SCHEDULE_SHIFT_OVERLAP") {
                return Err(ScheduleError::Conflict {
                    error_code: "SCHEDULE_SHIFT_OVERLAP",
                    message: "The employee already has a scheduled shift in this time window."
                        .to_string(),
                    details: None,
                });
            }
            return Err(ScheduleError::from(err));
        }
    };
    if changed != 1 {
        return Err(ScheduleError::Conflict {
            error_code: "STALE_VERSION",
            message: format!(
                "Stale scheduledShift version: no row matched version {}",
                input.version
            ),
            details: Some(json!({ "entity": "scheduledShift", "suppliedVersion": input.version })),
        });
    }

    let before = json!({
        "userId": existing.user_id,
        "siteId": existing.site_id,
        "startsAt": existing.starts_at,
        "endsAt": existing.ends_at,
        "timeZone": existing.time_zone,
        "notes": existing.notes,
        "version": existing.version,
    });
    let after = json!({
        "userId": emp_id,
        "siteId": site_id,
        "startsAt": starts_at,
        "endsAt": ends_at,
        "timeZone": clock.timezone,
        "notes": notes,
        "version": next_version,
    });
    let metadata = json!({
        "employeeName": emp_name,
        "siteName": site_name,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "scheduled_shift.update",
            resource_type: "scheduled_shift",
            resource_id: &existing.id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let out = finish_schedule_in_tx(&tx, cmd, tenant_id, &existing.id, Some("update"))?;
    tx.commit()?;
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
pub fn cancel_scheduled_shift_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    id: &str,
    version: i64,
) -> Result<ScheduledShiftRow, ScheduleError> {
    let now_utc = Utc::now();
    let clock = resolve_tenant_business_clock(conn, tenant_id, now_utc)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_schedule_authority_in_tx(&tx, tenant_id, actor_id, actor_role)?;
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;

    let existing = get_manageable_schedule(&tx, tenant_id, actor_role, id)?;
    assert_schedule_not_reconciled(&tx, tenant_id, &existing.id)?;
    if existing.version != version {
        return Err(ScheduleError::Conflict {
            error_code: "STALE_VERSION",
            message: format!("Stale scheduledShift version: no row matched version {version}"),
            details: Some(json!({ "entity": "scheduledShift", "suppliedVersion": version })),
        });
    }
    if existing.status == "cancelled" {
        let out = finish_schedule_in_tx(&tx, cmd, tenant_id, &existing.id, None)?;
        tx.commit()?;
        return Ok(out);
    }

    let now_iso = now_iso_utc();
    let next_version = version + 1;
    let changed = tx.execute(
        "UPDATE scheduled_shifts
         SET status = 'cancelled',
             cancelled_at = ?1,
             cancelled_by_user_id = ?2,
             version = ?3,
             updated_by_user_id = ?2,
             updated_at = ?1
         WHERE id = ?4 AND tenant_id = ?5 AND status = 'scheduled' AND version = ?6",
        params![
            now_iso,
            actor_id,
            next_version,
            existing.id,
            tenant_id,
            version
        ],
    )?;
    if changed != 1 {
        return Err(ScheduleError::Conflict {
            error_code: "STALE_VERSION",
            message: format!("Stale scheduledShift version: no row matched version {version}"),
            details: Some(json!({ "entity": "scheduledShift", "suppliedVersion": version })),
        });
    }

    let before = json!({
        "status": existing.status,
        "version": existing.version,
    });
    let after = json!({
        "status": "cancelled",
        "cancelledAt": now_iso,
        "version": next_version,
    });
    let metadata = json!({
        "employeeName": existing.user_name,
        "siteName": existing.site_name,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "scheduled_shift.cancel",
            resource_type: "scheduled_shift",
            resource_id: &existing.id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let out = finish_schedule_in_tx(&tx, cmd, tenant_id, &existing.id, Some("update"))?;
    tx.commit()?;
    Ok(out)
}
