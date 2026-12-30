//! Employee shift attendance state (`employeeShifts.{current,clockIn,clockOut}`).

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::json;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

pub struct EmployeeShiftCommandMeta<'a> {
    pub lookup: IdempotencyLookup<'a>,
    pub identity: CommandIdentity<'a>,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub operation_id: &'a str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmployeeShiftRow {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub site_id: String,
    pub site_name: String,
    pub clocked_in_at: String,
    pub clocked_out_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmployeeActiveCashSession {
    pub id: String,
    pub site_id: Option<String>,
    pub site_name: Option<String>,
    pub register_name: String,
    pub employee_shift_id: Option<String>,
    pub opened_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentEmployeeShiftResponse {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub site_id: String,
    pub site_name: String,
    pub clocked_in_at: String,
    pub clocked_out_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub active_cash_session: Option<EmployeeActiveCashSession>,
}

#[derive(Debug)]
pub enum EmployeeShiftError {
    SiteNotFound,
    SiteInactive {
        site_id: String,
    },
    AlreadyClockedIn {
        shift_id: String,
        site_id: String,
        clocked_in_at: String,
    },
    NotClockedIn,
    CashSessionOpen {
        cash_session_id: String,
        site_id: Option<String>,
        register_name: String,
        opened_at: String,
    },
    BreakActive,
    PersistFailed {
        shift_id: String,
        operation: &'static str,
    },
    Db(DbError),
}

impl From<DbError> for EmployeeShiftError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for EmployeeShiftError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

pub fn get_open_employee_shift(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<Option<EmployeeShiftRow>, DbError> {
    let row = conn
        .query_row(
            "SELECT es.id, es.tenant_id, es.user_id, es.site_id, s.name,
                    es.clocked_in_at, es.clocked_out_at, es.created_at, es.updated_at
             FROM employee_shifts es
             INNER JOIN sites s ON s.id = es.site_id AND s.tenant_id = ?1
             WHERE es.tenant_id = ?1 AND es.user_id = ?2 AND es.clocked_out_at IS NULL
             ORDER BY es.clocked_in_at DESC
             LIMIT 1",
            params![tenant_id, user_id],
            |r| {
                Ok(EmployeeShiftRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    user_id: r.get(2)?,
                    site_id: r.get(3)?,
                    site_name: r.get(4)?,
                    clocked_in_at: r.get(5)?,
                    clocked_out_at: r.get(6)?,
                    created_at: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

pub fn get_open_cash_session_for_employee(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<Option<EmployeeActiveCashSession>, DbError> {
    let row = conn
        .query_row(
            "SELECT cs.id, cs.site_id, s.name, cs.register_name, cs.employee_shift_id, cs.opened_at
             FROM cash_sessions cs
             LEFT JOIN sites s ON s.id = cs.site_id AND s.tenant_id = ?1
             WHERE cs.tenant_id = ?1 AND cs.cashier_id = ?2 AND cs.status = 'open'
             ORDER BY cs.opened_at DESC
             LIMIT 1",
            params![tenant_id, user_id],
            |r| {
                Ok(EmployeeActiveCashSession {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    site_name: r.get(2)?,
                    register_name: r.get(3)?,
                    employee_shift_id: r.get(4)?,
                    opened_at: r.get(5)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

fn has_open_employee_break(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<bool, DbError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM employee_shift_breaks
             WHERE tenant_id = ?1 AND user_id = ?2 AND ended_at IS NULL
             ORDER BY started_at DESC
             LIMIT 1",
            params![tenant_id, user_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

pub fn get_current_employee_shift(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<Option<CurrentEmployeeShiftResponse>, DbError> {
    let Some(shift) = get_open_employee_shift(conn, tenant_id, user_id)? else {
        return Ok(None);
    };
    let active_cash_session = get_open_cash_session_for_employee(conn, tenant_id, user_id)?;
    Ok(Some(CurrentEmployeeShiftResponse {
        id: shift.id,
        tenant_id: shift.tenant_id,
        user_id: shift.user_id,
        site_id: shift.site_id,
        site_name: shift.site_name,
        clocked_in_at: shift.clocked_in_at,
        clocked_out_at: shift.clocked_out_at,
        created_at: shift.created_at,
        updated_at: shift.updated_at,
        active_cash_session,
    }))
}

pub fn clock_in_employee_shift_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
    site_id: &str,
) -> Result<EmployeeShiftRow, EmployeeShiftError> {
    let site: Option<(String, String, bool)> = tx
        .query_row(
            "SELECT id, name, is_active FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![site_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)),
        )
        .optional()?;
    let Some((site_id_val, site_name, site_is_active)) = site else {
        return Err(EmployeeShiftError::SiteNotFound);
    };
    if !site_is_active {
        return Err(EmployeeShiftError::SiteInactive {
            site_id: site_id_val,
        });
    }

    if let Some(existing) = get_open_employee_shift(tx, tenant_id, actor_id)? {
        return Err(EmployeeShiftError::AlreadyClockedIn {
            shift_id: existing.id,
            site_id: existing.site_id,
            clocked_in_at: existing.clocked_in_at,
        });
    }

    let shift_id = nanoid_21();
    let now = now_iso_utc();
    let insert_res = tx.execute(
        "INSERT INTO employee_shifts (
            id, tenant_id, user_id, site_id, clocked_in_at, clocked_out_at, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, NULL, ?5, ?5)",
        params![shift_id, tenant_id, actor_id, site_id_val, now],
    );
    if let Err(err) = insert_res {
        let msg = err.to_string();
        if msg.contains(
            "UNIQUE constraint failed: employee_shifts.tenant_id, employee_shifts.user_id",
        ) && let Some(raced) = get_open_employee_shift(tx, tenant_id, actor_id)?
        {
            return Err(EmployeeShiftError::AlreadyClockedIn {
                shift_id: raced.id,
                site_id: raced.site_id,
                clocked_in_at: raced.clocked_in_at,
            });
        }
        return Err(EmployeeShiftError::from(err));
    }

    let after = json!({
        "userId": actor_id,
        "siteId": site_id_val,
        "clockedInAt": now,
        "clockedOutAt": serde_json::Value::Null,
    });
    let metadata = json!({ "siteName": site_name });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "employee_shift.clock_in",
            resource_type: "employee_shift",
            resource_id: &shift_id,
            before: None,
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let inserted = match get_open_employee_shift(tx, tenant_id, actor_id)? {
        Some(inserted) if inserted.id == shift_id => inserted,
        _ => {
            return Err(EmployeeShiftError::PersistFailed {
                shift_id,
                operation: "clock_in",
            });
        }
    };
    let val = serde_json::to_value(&inserted).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        tx,
        &cmd.lookup,
        &cmd.identity,
        cmd.reservation_id,
        cmd.request_hash,
        &val,
    )?;
    Ok(inserted)
}

pub fn clock_out_employee_shift_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &EmployeeShiftCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
) -> Result<EmployeeShiftRow, EmployeeShiftError> {
    let Some(current) = get_open_employee_shift(tx, tenant_id, actor_id)? else {
        return Err(EmployeeShiftError::NotClockedIn);
    };
    if let Some(session) = get_open_cash_session_for_employee(tx, tenant_id, actor_id)? {
        return Err(EmployeeShiftError::CashSessionOpen {
            cash_session_id: session.id,
            site_id: session.site_id,
            register_name: session.register_name,
            opened_at: session.opened_at,
        });
    }
    if has_open_employee_break(tx, tenant_id, actor_id)? {
        return Err(EmployeeShiftError::BreakActive);
    }

    let now = now_iso_utc();
    let changed = match tx.execute(
        "UPDATE employee_shifts
         SET clocked_out_at = ?1, updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3 AND user_id = ?4 AND clocked_out_at IS NULL",
        params![now, current.id, tenant_id, actor_id],
    ) {
        Ok(n) => n,
        Err(err) => {
            let msg = err.to_string();
            if msg.contains("EMPLOYEE_SHIFT_CASH_SESSION_OPEN")
                && let Some(active) = get_open_cash_session_for_employee(tx, tenant_id, actor_id)?
            {
                return Err(EmployeeShiftError::CashSessionOpen {
                    cash_session_id: active.id,
                    site_id: active.site_id,
                    register_name: active.register_name,
                    opened_at: active.opened_at,
                });
            }
            if msg.contains("EMPLOYEE_SHIFT_BREAK_ACTIVE") {
                return Err(EmployeeShiftError::BreakActive);
            }
            return Err(EmployeeShiftError::from(err));
        }
    };

    if changed != 1 {
        return Err(EmployeeShiftError::NotClockedIn);
    }

    let before = json!({
        "userId": actor_id,
        "siteId": current.site_id,
        "clockedInAt": current.clocked_in_at,
        "clockedOutAt": serde_json::Value::Null,
    });
    let after = json!({
        "userId": actor_id,
        "siteId": current.site_id,
        "clockedInAt": current.clocked_in_at,
        "clockedOutAt": now,
    });
    let metadata = json!({ "siteName": current.site_name });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "employee_shift.clock_out",
            resource_type: "employee_shift",
            resource_id: &current.id,
            before: Some(&before),
            after: Some(&after),
            metadata: Some(&metadata),
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let closed = tx
        .query_row(
            "SELECT es.id, es.tenant_id, es.user_id, es.site_id, s.name,
                    es.clocked_in_at, es.clocked_out_at, es.created_at, es.updated_at
             FROM employee_shifts es
             INNER JOIN sites s ON s.id = es.site_id AND s.tenant_id = ?2
             WHERE es.id = ?1 AND es.tenant_id = ?2 AND es.user_id = ?3
             LIMIT 1",
            params![current.id, tenant_id, actor_id],
            |r| {
                Ok(EmployeeShiftRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    user_id: r.get(2)?,
                    site_id: r.get(3)?,
                    site_name: r.get(4)?,
                    clocked_in_at: r.get(5)?,
                    clocked_out_at: r.get(6)?,
                    created_at: r.get(7)?,
                    updated_at: r.get(8)?,
                })
            },
        )
        .optional()?;

    let row = match closed {
        Some(row) if row.clocked_out_at.is_some() => row,
        _ => {
            return Err(EmployeeShiftError::PersistFailed {
                shift_id: current.id,
                operation: "clock_out",
            });
        }
    };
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
