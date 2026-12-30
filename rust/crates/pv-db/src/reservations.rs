//! Site-scoped restaurant reservations queries and versioned commands mirroring
//! `packages/server/src/trpc/routers/reservations.ts` and
//! `packages/server/src/application/reservations/{commands,invariants,evidence}.ts`.

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde::Serialize;
use serde_json::json;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::modules::is_module_active_for_tenant;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, ensure_tenant_site, is_active_tenant_site, nanoid_21, now_iso_utc};

#[derive(Debug)]
pub enum ReservationError {
    NotFound {
        error_code: Option<&'static str>,
        message: String,
    },
    Forbidden {
        error_code: &'static str,
        message: String,
        details: Option<serde_json::Value>,
    },
    Conflict {
        error_code: &'static str,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for ReservationError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for ReservationError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

fn res_err(kind: &str) -> ReservationError {
    let msg = "Reservation is unavailable or has changed; refresh and review its state".to_string();
    match kind {
        "missing" => ReservationError::NotFound {
            error_code: Some("RESERVATION_NOT_FOUND"),
            message: msg,
        },
        "conflict" => ReservationError::Conflict {
            error_code: "RESERVATION_SLOT_CONFLICT",
            message: msg,
        },
        "state" => ReservationError::Conflict {
            error_code: "RESERVATION_STATE_INVALID",
            message: msg,
        },
        "capacity" => ReservationError::Conflict {
            error_code: "RESERVATION_CAPACITY_EXCEEDED",
            message: msg,
        },
        "held" => ReservationError::Conflict {
            error_code: "RESERVATION_TABLE_HELD",
            message: msg,
        },
        _ => ReservationError::Conflict {
            error_code: "STALE_VERSION",
            message: msg,
        },
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservationDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub table_id: Option<String>,
    pub service_id: Option<String>,
    pub guest_name: String,
    pub phone: Option<String>,
    pub party_size: i64,
    pub starts_at: String,
    pub ends_at: String,
    pub notes: Option<String>,
    pub status: String,
    pub reason: Option<String>,
    pub arrived_at: Option<String>,
    pub seated_at: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservationEventDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub reservation_id: String,
    pub version: i64,
    pub kind: String,
    pub from_status: Option<String>,
    pub to_status: String,
    pub table_id: Option<String>,
    pub service_id: Option<String>,
    pub actor_id: String,
    pub operation_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservationListResponse {
    pub rows: Vec<ReservationDto>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservationDetailDto {
    #[serde(flatten)]
    pub reservation: ReservationDto,
    pub events: Vec<ReservationEventDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservationCommandResultDto {
    pub id: String,
    pub status: String,
    pub version: i64,
}

const SELECT_RESERVATION_COLS: &str = "id, tenant_id, site_id, table_id, service_id, guest_name, phone, party_size, starts_at, ends_at, notes, status, reason, arrived_at, seated_at, version, created_at, updated_at";

fn map_reservation_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReservationDto> {
    Ok(ReservationDto {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        table_id: r.get(3)?,
        service_id: r.get(4)?,
        guest_name: r.get(5)?,
        phone: r.get(6)?,
        party_size: r.get(7)?,
        starts_at: r.get(8)?,
        ends_at: r.get(9)?,
        notes: r.get(10)?,
        status: r.get(11)?,
        reason: r.get(12)?,
        arrived_at: r.get(13)?,
        seated_at: r.get(14)?,
        version: r.get(15)?,
        created_at: r.get(16)?,
        updated_at: r.get(17)?,
    })
}

fn ensure_active_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), ReservationError> {
    if !ensure_tenant_site(conn, tenant_id, site_id)? {
        return Err(ReservationError::NotFound {
            error_code: None,
            message: "Site not found".to_string(),
        });
    }
    if !is_active_tenant_site(conn, tenant_id, site_id)? {
        return Err(res_err("missing"));
    }
    Ok(())
}

fn ensure_reservation_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), ReservationError> {
    ensure_active_site(tx, tenant_id, site_id)?;
    if !is_module_active_for_tenant(tx, tenant_id, "dine-in")? {
        return Err(ReservationError::Forbidden {
            error_code: "MODULE_NOT_ACTIVATED",
            message: "Dine-in is not active".to_string(),
            details: Some(json!({ "moduleId": "dine-in" })),
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn assert_reservation_slot(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    reservation_id: &str,
    table_id: Option<&str>,
    party_size: i64,
    starts_at: &str,
    ends_at: &str,
) -> Result<(), ReservationError> {
    let Some(tid) = table_id else {
        return Ok(());
    };
    let table_seat_count: Option<Option<i64>> = tx
        .query_row(
            "SELECT seat_count FROM restaurant_tables
             WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3 AND is_active = 1
             LIMIT 1",
            params![tenant_id, site_id, tid],
            |r| r.get(0),
        )
        .optional()?;
    let Some(seat_count) = table_seat_count else {
        return Err(res_err("missing"));
    };
    if let Some(cap) = seat_count
        && party_size > cap
    {
        return Err(res_err("capacity"));
    }

    let overlap: Option<String> = tx
        .query_row(
            "SELECT id FROM restaurant_reservations
             WHERE tenant_id = ?1
               AND table_id = ?2
               AND id != ?3
               AND status IN ('booked', 'arrived')
               AND starts_at < ?4
               AND ends_at > ?5
             LIMIT 1",
            params![tenant_id, tid, reservation_id, ends_at, starts_at],
            |r| r.get(0),
        )
        .optional()?;
    if overlap.is_some() {
        return Err(res_err("conflict"));
    }
    Ok(())
}

fn assert_table_empty(
    tx: &Transaction<'_>,
    tenant_id: &str,
    table_id: &str,
) -> Result<(), ReservationError> {
    let svc: Option<String> = tx
        .query_row(
            "SELECT id FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![tenant_id, table_id],
            |r| r.get(0),
        )
        .optional()?;
    let draft: Option<String> = tx
        .query_row(
            "SELECT id FROM sales
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'draft'
             LIMIT 1",
            params![tenant_id, table_id],
            |r| r.get(0),
        )
        .optional()?;
    if svc.is_some() || draft.is_some() {
        return Err(res_err("conflict"));
    }
    Ok(())
}

fn has_other_hold(
    tx: &Transaction<'_>,
    tenant_id: &str,
    table_id: &str,
    exclude_id: &str,
    now_iso: &str,
) -> Result<bool, DbError> {
    let mut stmt = tx.prepare_cached(
        "SELECT id FROM restaurant_reservations
         WHERE tenant_id = ?1
           AND table_id = ?2
           AND (status = 'arrived' OR (status = 'booked' AND starts_at <= ?3 AND ends_at > ?3))
         LIMIT 2",
    )?;
    let ids: Vec<String> = stmt
        .query_map(params![tenant_id, table_id, now_iso], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ids.iter().any(|id| id != exclude_id))
}

pub struct ReservationCommandMeta<'a> {
    pub lookup: IdempotencyLookup<'a>,
    pub identity: CommandIdentity<'a>,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub operation_id: &'a str,
}

#[allow(clippy::too_many_arguments)]
fn finish_reservation_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &ReservationCommandMeta<'_>,
    tenant_id: &str,
    actor_id: &str,
    row: &ReservationDto,
    before: Option<&ReservationDto>,
    kind: &str,
) -> Result<ReservationCommandResultDto, ReservationError> {
    tx.execute(
        "INSERT INTO reservation_events (
            id, tenant_id, site_id, reservation_id, version, kind,
            from_status, to_status, table_id, service_id, actor_id, operation_id, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
        params![
            nanoid_21(),
            tenant_id,
            row.site_id,
            row.id,
            row.version,
            kind,
            before.map(|b| b.status.as_str()),
            row.status,
            row.table_id,
            row.service_id,
            actor_id,
            cmd.operation_id,
            row.updated_at,
        ],
    )?;

    let facts = json!({
        "id": row.id,
        "siteId": row.site_id,
        "tableId": row.table_id,
        "serviceId": row.service_id,
        "status": row.status,
        "version": row.version,
        "partySize": row.party_size,
        "startsAt": row.starts_at,
        "endsAt": row.ends_at,
    });
    let mut after_audit = facts.clone();
    if let Some(obj) = after_audit.as_object_mut() {
        obj.insert("kind".to_string(), json!(kind));
    }
    let before_audit = before.map(|b| {
        json!({
            "status": b.status,
            "version": b.version,
            "tableId": b.table_id,
            "startsAt": b.starts_at,
            "endsAt": b.ends_at,
        })
    });

    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: if before.is_some() {
                "reservation.update"
            } else {
                "reservation.create"
            },
            resource_type: "restaurant_reservation",
            resource_id: &row.id,
            before: before_audit.as_ref(),
            after: Some(&after_audit),
            metadata: None,
            operation_id: Some(cmd.operation_id),
            id: None,
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "restaurant_reservations",
            entity_id: &row.id,
            operation: if before.is_some() { "update" } else { "create" },
            data: &facts,
            device_id: Some(cmd.lookup.device_id),
            idempotency_key: Some(cmd.lookup.idempotency_key),
            operation_id: Some(cmd.operation_id),
        },
    )?;

    let result = ReservationCommandResultDto {
        id: row.id.clone(),
        status: row.status.clone(),
        version: row.version,
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
    complete_command_in_tx(
        tx,
        &cmd.lookup,
        &cmd.identity,
        cmd.reservation_id,
        cmd.request_hash,
        &result_val,
    )?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn list_reservations(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    from: &str,
    to: &str,
    status: Option<&str>,
    cursor: Option<(&str, &str)>,
    limit: i64,
) -> Result<ReservationListResponse, ReservationError> {
    ensure_active_site(conn, tenant_id, site_id)?;
    let mut clauses = vec![
        "tenant_id = ?".to_string(),
        "site_id = ?".to_string(),
        "(status = 'arrived' OR (ends_at > ? AND starts_at < ?))".to_string(),
    ];
    let mut vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(site_id.to_string()),
        SqlValue::Text(from.to_string()),
        SqlValue::Text(to.to_string()),
    ];
    if let Some(st) = status {
        clauses.push("status = ?".to_string());
        vals.push(SqlValue::Text(st.to_string()));
    }
    if let Some((cs, cid)) = cursor {
        clauses.push("(starts_at > ? OR (starts_at = ? AND id > ?))".to_string());
        vals.push(SqlValue::Text(cs.to_string()));
        vals.push(SqlValue::Text(cs.to_string()));
        vals.push(SqlValue::Text(cid.to_string()));
    }
    vals.push(SqlValue::Integer(limit + 1));

    let mut stmt = conn.prepare(&format!(
        "SELECT {SELECT_RESERVATION_COLS}
         FROM restaurant_reservations
         WHERE {}
         ORDER BY starts_at ASC, id ASC
         LIMIT ?",
        clauses.join(" AND ")
    ))?;
    let mut rows = stmt
        .query_map(params_from_iter(vals.iter()), map_reservation_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    Ok(ReservationListResponse { rows, has_more })
}

pub fn get_reservation(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<ReservationDetailDto, ReservationError> {
    ensure_active_site(conn, tenant_id, site_id)?;
    let reservation = conn
        .query_row(
            &format!(
                "SELECT {SELECT_RESERVATION_COLS}
                 FROM restaurant_reservations
                 WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
                 LIMIT 1"
            ),
            params![tenant_id, site_id, id],
            map_reservation_row,
        )
        .optional()?
        .ok_or_else(|| res_err("missing"))?;

    let mut stmt = conn.prepare_cached(
        "SELECT id, tenant_id, site_id, reservation_id, version, kind, from_status, to_status,
                table_id, service_id, actor_id, operation_id, created_at
         FROM reservation_events
         WHERE tenant_id = ?1 AND site_id = ?2 AND reservation_id = ?3
         ORDER BY version DESC
         LIMIT 100",
    )?;
    let events = stmt
        .query_map(params![tenant_id, site_id, reservation.id], |r| {
            Ok(ReservationEventDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                reservation_id: r.get(3)?,
                version: r.get(4)?,
                kind: r.get(5)?,
                from_status: r.get(6)?,
                to_status: r.get(7)?,
                table_id: r.get(8)?,
                service_id: r.get(9)?,
                actor_id: r.get(10)?,
                operation_id: r.get(11)?,
                created_at: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ReservationDetailDto {
        reservation,
        events,
    })
}

pub struct CreateReservationArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub table_id: Option<&'a str>,
    pub guest_name: &'a str,
    pub phone: Option<&'a str>,
    pub party_size: i64,
    pub starts_at: &'a str,
    pub ends_at: &'a str,
    pub notes: Option<&'a str>,
}

pub fn create_reservation_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &ReservationCommandMeta<'_>,
    args: &CreateReservationArgs<'_>,
) -> Result<ReservationCommandResultDto, ReservationError> {
    ensure_reservation_in_tx(tx, args.tenant_id, args.site_id)?;
    let now = now_iso_utc();
    if args.ends_at <= now.as_str() {
        return Err(res_err("state"));
    }
    let id = nanoid_21();
    assert_reservation_slot(
        tx,
        args.tenant_id,
        args.site_id,
        &id,
        args.table_id,
        args.party_size,
        args.starts_at,
        args.ends_at,
    )?;

    tx.execute(
        "INSERT INTO restaurant_reservations (
            id, tenant_id, site_id, table_id, guest_name, phone, party_size,
            starts_at, ends_at, notes, status, version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'booked', 1, ?11, ?11)",
        params![
            id,
            args.tenant_id,
            args.site_id,
            args.table_id,
            args.guest_name,
            args.phone,
            args.party_size,
            args.starts_at,
            args.ends_at,
            args.notes,
            now,
        ],
    )?;

    let row = tx.query_row(
        &format!("SELECT {SELECT_RESERVATION_COLS} FROM restaurant_reservations WHERE id = ?1"),
        params![id],
        map_reservation_row,
    )?;
    finish_reservation_in_tx(
        tx,
        anchor_key,
        cmd,
        args.tenant_id,
        args.actor_id,
        &row,
        None,
        "created",
    )
}

pub struct UpdateReservationArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub id: &'a str,
    pub expected_version: i64,
    pub table_id: Option<&'a str>,
    pub guest_name: &'a str,
    pub phone: Option<&'a str>,
    pub party_size: i64,
    pub starts_at: &'a str,
    pub ends_at: &'a str,
    pub notes: Option<&'a str>,
}

pub fn update_reservation_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &ReservationCommandMeta<'_>,
    args: &UpdateReservationArgs<'_>,
) -> Result<ReservationCommandResultDto, ReservationError> {
    ensure_reservation_in_tx(tx, args.tenant_id, args.site_id)?;
    let before = tx
        .query_row(
            &format!(
                "SELECT {SELECT_RESERVATION_COLS}
                 FROM restaurant_reservations
                 WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
                 LIMIT 1"
            ),
            params![args.tenant_id, args.site_id, args.id],
            map_reservation_row,
        )
        .optional()?
        .ok_or_else(|| res_err("missing"))?;
    if before.version != args.expected_version {
        return Err(res_err("version"));
    }
    let now = now_iso_utc();
    if before.status != "booked" || args.ends_at <= now.as_str() {
        return Err(res_err("state"));
    }

    assert_reservation_slot(
        tx,
        args.tenant_id,
        args.site_id,
        args.id,
        args.table_id,
        args.party_size,
        args.starts_at,
        args.ends_at,
    )?;

    let changed = tx.execute(
        "UPDATE restaurant_reservations
         SET table_id = ?1, guest_name = ?2, party_size = ?3, starts_at = ?4,
             ends_at = ?5, phone = ?6, notes = ?7, version = ?8, updated_at = ?9
         WHERE tenant_id = ?10 AND site_id = ?11 AND id = ?12 AND version = ?13 AND status = ?14",
        params![
            args.table_id,
            args.guest_name,
            args.party_size,
            args.starts_at,
            args.ends_at,
            args.phone,
            args.notes,
            before.version + 1,
            now,
            args.tenant_id,
            args.site_id,
            args.id,
            before.version,
            before.status,
        ],
    )?;
    if changed != 1 {
        return Err(res_err("version"));
    }

    let row = tx.query_row(
        &format!("SELECT {SELECT_RESERVATION_COLS} FROM restaurant_reservations WHERE id = ?1"),
        params![args.id],
        map_reservation_row,
    )?;
    finish_reservation_in_tx(
        tx,
        anchor_key,
        cmd,
        args.tenant_id,
        args.actor_id,
        &row,
        Some(&before),
        "updated",
    )
}

pub struct AdvanceReservationArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub id: &'a str,
    pub expected_version: i64,
    pub to_status: &'a str,
    pub reason: Option<&'a str>,
}

pub fn advance_reservation_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    cmd: &ReservationCommandMeta<'_>,
    args: &AdvanceReservationArgs<'_>,
) -> Result<ReservationCommandResultDto, ReservationError> {
    ensure_reservation_in_tx(tx, args.tenant_id, args.site_id)?;
    let before = tx
        .query_row(
            &format!(
                "SELECT {SELECT_RESERVATION_COLS}
                 FROM restaurant_reservations
                 WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
                 LIMIT 1"
            ),
            params![args.tenant_id, args.site_id, args.id],
            map_reservation_row,
        )
        .optional()?
        .ok_or_else(|| res_err("missing"))?;
    if before.version != args.expected_version {
        return Err(res_err("version"));
    }

    let now = now_iso_utc();
    let valid =
        before.status == "booked" || (before.status == "arrived" && args.to_status == "cancelled");
    if !valid || (args.to_status == "no_show" && before.starts_at.as_str() > now.as_str()) {
        return Err(res_err("state"));
    }
    if args.to_status == "arrived" {
        let Some(ref table_id) = before.table_id else {
            return Err(res_err("state"));
        };
        if before.ends_at.as_str() <= now.as_str() {
            return Err(res_err("state"));
        }
        assert_reservation_slot(
            tx,
            args.tenant_id,
            args.site_id,
            &before.id,
            Some(table_id),
            before.party_size,
            &before.starts_at,
            &before.ends_at,
        )?;
        assert_table_empty(tx, args.tenant_id, table_id)?;
        if has_other_hold(tx, args.tenant_id, table_id, &before.id, &now)? {
            return Err(res_err("held"));
        }
    }

    let arrived_at = if args.to_status == "arrived" {
        Some(now.as_str())
    } else {
        before.arrived_at.as_deref()
    };
    let changed = tx.execute(
        "UPDATE restaurant_reservations
         SET status = ?1, reason = ?2, arrived_at = ?3, version = ?4, updated_at = ?5
         WHERE tenant_id = ?6 AND site_id = ?7 AND id = ?8 AND version = ?9 AND status = ?10",
        params![
            args.to_status,
            args.reason,
            arrived_at,
            before.version + 1,
            now,
            args.tenant_id,
            args.site_id,
            args.id,
            before.version,
            before.status,
        ],
    )?;
    if changed != 1 {
        return Err(res_err("version"));
    }

    let row = tx.query_row(
        &format!("SELECT {SELECT_RESERVATION_COLS} FROM restaurant_reservations WHERE id = ?1"),
        params![args.id],
        map_reservation_row,
    )?;
    finish_reservation_in_tx(
        tx,
        anchor_key,
        cmd,
        args.tenant_id,
        args.actor_id,
        &row,
        Some(&before),
        args.to_status,
    )
}
