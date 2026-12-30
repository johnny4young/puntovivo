//! Self-scoped employee shift breaks (`employeeShifts.breaks.{current,start,end}`),
//! matching `packages/server/src/services/labor/employee-breaks.ts`.

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::json;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::employee_shifts::{EmployeeShiftCommandMeta, get_open_employee_shift};
use crate::idempotency::complete_command_in_tx;
use crate::labor_policy::parse_iso_ms;
use crate::{DbError, epoch_ms_to_iso_utc, nanoid_21, now_epoch_ms, now_iso_utc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmployeeBreakRow {
    pub id: String,
    pub tenant_id: String,
    pub employee_shift_id: String,
    pub user_id: String,
    pub started_at: String,
    pub ended_at: Option<String>,
    pub started_by_user_id: String,
    pub ended_by_user_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug)]
pub enum EmployeeBreakError {
    NotClockedIn,
    AlreadyActive {
        break_id: String,
        shift_id: String,
        started_at: String,
    },
    NotActive,
    PersistFailed {
        break_id: String,
        operation: &'static str,
    },
    Db(DbError),
}

impl From<DbError> for EmployeeBreakError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for EmployeeBreakError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

fn map_break_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EmployeeBreakRow> {
    Ok(EmployeeBreakRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        employee_shift_id: r.get(2)?,
        user_id: r.get(3)?,
        started_at: r.get(4)?,
        ended_at: r.get(5)?,
        started_by_user_id: r.get(6)?,
        ended_by_user_id: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

pub fn get_open_employee_break(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<Option<EmployeeBreakRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, employee_shift_id, user_id, started_at, ended_at,
                    started_by_user_id, ended_by_user_id, created_at, updated_at
             FROM employee_shift_breaks
             WHERE tenant_id = ?1 AND user_id = ?2 AND ended_at IS NULL
             ORDER BY started_at DESC
             LIMIT 1",
            params![tenant_id, user_id],
            map_break_row,
        )
        .optional()?)
}

fn reload_break(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    id: &str,
) -> Result<Option<EmployeeBreakRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, employee_shift_id, user_id, started_at, ended_at,
                    started_by_user_id, ended_by_user_id, created_at, updated_at
             FROM employee_shift_breaks
             WHERE id = ?1 AND tenant_id = ?2 AND user_id = ?3
             LIMIT 1",
            params![id, tenant_id, user_id],
            map_break_row,
        )
        .optional()?)
}

pub fn start_employee_break_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
) -> Result<EmployeeBreakRow, EmployeeBreakError> {
    let Some(shift) = get_open_employee_shift(tx, tenant_id, actor_id)? else {
        return Err(EmployeeBreakError::NotClockedIn);
    };
    if let Some(active) = get_open_employee_break(tx, tenant_id, actor_id)? {
        return Err(EmployeeBreakError::AlreadyActive {
            break_id: active.id,
            shift_id: active.employee_shift_id,
            started_at: active.started_at,
        });
    }

    let id = nanoid_21();
    let started_at = now_iso_utc();
    let ins = tx.execute(
        "INSERT INTO employee_shift_breaks (
            id, tenant_id, employee_shift_id, user_id, started_at, ended_at,
            started_by_user_id, ended_by_user_id, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?4, NULL, ?5, ?5)",
        params![id, tenant_id, shift.id, actor_id, started_at],
    );
    if let Err(err) = ins {
        let msg = err.to_string();
        if (msg.contains("idx_employee_shift_breaks_tenant_user_open")
            || msg.contains("employee_shift_breaks.tenant_id, employee_shift_breaks.user_id"))
            && let Some(active) = get_open_employee_break(tx, tenant_id, actor_id)?
        {
            return Err(EmployeeBreakError::AlreadyActive {
                break_id: active.id,
                shift_id: active.employee_shift_id,
                started_at: active.started_at,
            });
        }
        if msg.contains("EMPLOYEE_SHIFT_BREAK_OUTSIDE_SHIFT") {
            return Err(EmployeeBreakError::NotClockedIn);
        }
        return Err(EmployeeBreakError::from(err));
    }

    let after = json!({
        "employeeShiftId": shift.id,
        "userId": actor_id,
        "startedAt": started_at,
        "endedAt": serde_json::Value::Null,
    });
    let metadata = json!({
        "siteId": shift.site_id,
        "siteName": shift.site_name,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "employee_shift_break.start",
            resource_type: "employee_shift_break",
            resource_id: &id,
            before: None,
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let Some(created) = reload_break(tx, tenant_id, actor_id, &id)? else {
        return Err(EmployeeBreakError::PersistFailed {
            break_id: id,
            operation: "start",
        });
    };
    let val = serde_json::to_value(&created).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        tx,
        &cmd.lookup,
        &cmd.identity,
        cmd.reservation_id,
        cmd.request_hash,
        &val,
    )?;
    Ok(created)
}

pub fn end_employee_break_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
) -> Result<EmployeeBreakRow, EmployeeBreakError> {
    let Some(shift) = get_open_employee_shift(tx, tenant_id, actor_id)? else {
        return Err(EmployeeBreakError::NotClockedIn);
    };
    let Some(active) = get_open_employee_break(tx, tenant_id, actor_id)? else {
        return Err(EmployeeBreakError::NotActive);
    };
    if active.employee_shift_id != shift.id {
        return Err(EmployeeBreakError::NotActive);
    }

    let started_ms = parse_iso_ms(&active.started_at).unwrap_or(0);
    let ended_at = epoch_ms_to_iso_utc(now_epoch_ms().max(started_ms + 1));

    let changed = tx.execute(
        "UPDATE employee_shift_breaks
         SET ended_at = ?1, ended_by_user_id = ?2, updated_at = ?1
         WHERE id = ?3 AND tenant_id = ?4 AND user_id = ?2 AND ended_at IS NULL",
        params![ended_at, actor_id, active.id, tenant_id],
    )?;
    if changed != 1 {
        return Err(EmployeeBreakError::NotActive);
    }

    let before = json!({
        "employeeShiftId": shift.id,
        "userId": actor_id,
        "startedAt": active.started_at,
        "endedAt": serde_json::Value::Null,
    });
    let after = json!({
        "employeeShiftId": shift.id,
        "userId": actor_id,
        "startedAt": active.started_at,
        "endedAt": ended_at,
    });
    let metadata = json!({
        "siteId": shift.site_id,
        "siteName": shift.site_name,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "employee_shift_break.end",
            resource_type: "employee_shift_break",
            resource_id: &active.id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let ended = reload_break(tx, tenant_id, actor_id, &active.id)?;
    let Some(ended) = ended.filter(|row| row.ended_at.is_some()) else {
        return Err(EmployeeBreakError::PersistFailed {
            break_id: active.id,
            operation: "end",
        });
    };
    let val = serde_json::to_value(&ended).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        tx,
        &cmd.lookup,
        &cmd.identity,
        cmd.reservation_id,
        cmd.request_hash,
        &val,
    )?;
    Ok(ended)
}
