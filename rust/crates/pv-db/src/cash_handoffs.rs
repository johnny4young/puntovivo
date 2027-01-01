//! Mid-day cash-session handoffs, difference explanations, and cashier closing
//! notes mirroring:
//! - `packages/server/src/application/cash-sessions/handoffs.ts`
//! - `packages/server/src/application/cash-sessions/explainDifference.ts`
//! - `packages/server/src/application/cash-sessions/submitCashierClosingNote.ts`
//! - `packages/server/src/security/staffPinCheck.ts`

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::cash_session_reports::{
    CashierClosingNoteEligibility, ClosingNoteSessionRef, DAY_CLOSE_BALANCED_EPSILON,
    evaluate_cashier_closing_note_eligibility,
};
use crate::cash_sessions::{
    CashSessionDenomination, CashSessionRecord, CloseCashSessionError, CloseCashSessionOutcome,
    OpenCashSessionError, close_cash_session_with_hook_tx, get_denomination_total,
    open_cash_session_with_hook_tx, serialize_denominations_json,
};
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_epoch_ms, now_iso_utc};

const CASH_SESSION_EPSILON: f64 = 1e-6;
const SALES_ROLES: &[&str] = &["admin", "manager", "cashier"];

pub const CASH_DIFFERENCE_REASONS: &[&str] = &["wrong_change", "unrecorded_withdrawal", "other"];
pub const CASH_HANDOFF_RECEIVE_MODES: &[&str] = &["counted_drawer", "new_drawer"];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftPreview {
    pub id: String,
    pub sale_number: String,
    pub label: Option<String>,
    pub total: f64,
    pub suspended_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CashHandoffView {
    pub id: String,
    pub site_id: String,
    pub register_name: String,
    pub status: String,
    pub from_session_id: String,
    pub from_cashier_id: String,
    pub from_cashier_name: String,
    pub to_cashier_id: Option<String>,
    pub to_cashier_name: Option<String>,
    pub to_session_id: Option<String>,
    pub outgoing_count: f64,
    pub outgoing_denominations: Vec<CashSessionDenomination>,
    pub note: Option<String>,
    pub from_signature: String,
    pub handed_over_at: String,
    pub receive_mode: Option<String>,
    pub received_count: Option<f64>,
    pub received_denominations: Option<Vec<CashSessionDenomination>>,
    pub to_signature: Option<String>,
    pub reassigned_draft_count: i64,
    pub received_at: Option<String>,
    pub count_difference: Option<f64>,
    pub drafts: Vec<DraftPreview>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpenedSessionView {
    #[serde(flatten)]
    pub record: CashSessionRecord,
    pub attendance_shift_started: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiveHandoffResult {
    pub handoff: CashHandoffView,
    pub session: OpenedSessionView,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExplainDifferenceResult {
    pub session_id: String,
    pub over_short: Option<f64>,
    pub difference_reason: String,
    pub difference_note: Option<String>,
    pub difference_explained_by: String,
    pub difference_explained_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubmitCashierClosingNoteResult {
    pub session_id: String,
    pub cashier_closing_note: String,
    pub cashier_closing_note_at: String,
}

#[derive(Debug)]
pub enum CashHandoffError {
    BadRequest {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    Forbidden {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    NotFound {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    Internal {
        error_code: &'static str,
        message: &'static str,
    },
    Open(OpenCashSessionError),
    Close(CloseCashSessionError),
    Db(DbError),
}

impl From<OpenCashSessionError> for CashHandoffError {
    fn from(err: OpenCashSessionError) -> Self {
        Self::Open(err)
    }
}

impl From<CloseCashSessionError> for CashHandoffError {
    fn from(err: CloseCashSessionError) -> Self {
        Self::Close(err)
    }
}

impl From<DbError> for CashHandoffError {
    fn from(err: DbError) -> Self {
        Self::Db(err)
    }
}

impl From<rusqlite::Error> for CashHandoffError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Db(DbError::from(err))
    }
}

/// Reads the user's enrolled staff PIN hash (or `None` when unenrolled).
pub fn read_staff_pin_hash(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
) -> Result<Option<String>, DbError> {
    let row: Option<Option<String>> = conn
        .query_row(
            "SELECT staff_pin_hash FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![user_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row.flatten())
}

fn parse_denoms_vec(raw: &str) -> Vec<CashSessionDenomination> {
    serde_json::from_str::<Vec<CashSessionDenomination>>(raw).unwrap_or_default()
}

fn load_parked_drafts_for_handoff(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    cashier_id: &str,
    handed_over_at: &str,
) -> Result<Vec<DraftPreview>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, sale_number, suspended_label, total, suspended_at
         FROM sales
         WHERE tenant_id = ?1
           AND suspended_at <= ?2
           AND status = 'draft'
           AND suspended_at IS NOT NULL
           AND table_id IS NULL
           AND (suspended_by = ?3 OR (suspended_by IS NULL AND created_by = ?3))
           AND cash_session_id IN (
               SELECT id FROM cash_sessions WHERE tenant_id = ?1 AND site_id = ?4
           )
         ORDER BY suspended_at ASC",
    )?;
    let rows = stmt
        .query_map(
            params![tenant_id, handed_over_at, cashier_id, site_id],
            |r| {
                Ok(DraftPreview {
                    id: r.get(0)?,
                    sale_number: r.get(1)?,
                    label: r.get(2)?,
                    total: r.get(3)?,
                    suspended_at: r.get(4)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn parse_handoff_view_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CashHandoffView> {
    let outgoing_count: f64 = r.get(10)?;
    let outgoing_raw: String = r.get(11)?;
    let received_count: Option<f64> = r.get(16)?;
    let received_raw: Option<String> = r.get(17)?;
    let count_difference = received_count.map(|rc| round_money(rc - outgoing_count));
    Ok(CashHandoffView {
        id: r.get(0)?,
        site_id: r.get(1)?,
        register_name: r.get(2)?,
        status: r.get(3)?,
        from_session_id: r.get(4)?,
        from_cashier_id: r.get(5)?,
        from_cashier_name: r.get(6)?,
        to_cashier_id: r.get(7)?,
        to_cashier_name: r.get(8)?,
        to_session_id: r.get(9)?,
        outgoing_count,
        outgoing_denominations: parse_denoms_vec(&outgoing_raw),
        note: r.get(12)?,
        from_signature: r.get(13)?,
        handed_over_at: r.get(14)?,
        receive_mode: r.get(15)?,
        received_count,
        received_denominations: received_raw.as_deref().map(parse_denoms_vec),
        to_signature: r.get(18)?,
        reassigned_draft_count: r.get(19)?,
        received_at: r.get(20)?,
        count_difference,
        drafts: Vec::new(),
    })
}

fn hydrate_handoff_drafts(
    conn: &Connection,
    tenant_id: &str,
    mut views: Vec<CashHandoffView>,
) -> Result<Vec<CashHandoffView>, DbError> {
    let mut cache = HashMap::<(String, String, String), Vec<DraftPreview>>::new();
    for view in &mut views {
        if view.status == "pending" {
            let key = (
                view.site_id.clone(),
                view.from_cashier_id.clone(),
                view.handed_over_at.clone(),
            );
            let drafts = match cache.get(&key) {
                Some(d) => d.clone(),
                None => {
                    let loaded = load_parked_drafts_for_handoff(
                        conn,
                        tenant_id,
                        &view.site_id,
                        &view.from_cashier_id,
                        &view.handed_over_at,
                    )?;
                    cache.insert(key, loaded.clone());
                    loaded
                }
            };
            view.drafts = drafts;
        }
    }
    Ok(views)
}

/// Lists pending handoffs at `site_id`, mirroring `cashSessions.pendingHandoffs`.
pub fn list_pending_cash_handoffs(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<CashHandoffView>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT h.id, h.site_id, h.register_name, h.status, h.from_session_id,
                h.from_cashier_id, fc.name, h.to_cashier_id, tc.name, h.to_session_id,
                h.outgoing_count, h.outgoing_denominations, h.note, h.from_signature,
                h.handed_over_at, h.receive_mode, h.received_count, h.received_denominations,
                h.to_signature, h.reassigned_draft_count, h.received_at
         FROM cash_session_handoffs h
         INNER JOIN users fc ON fc.id = h.from_cashier_id
         LEFT JOIN users tc ON tc.id = h.to_cashier_id
         WHERE h.tenant_id = ?1 AND h.site_id = ?2 AND h.status = 'pending'
         ORDER BY h.handed_over_at ASC",
    )?;
    let views = stmt
        .query_map(params![tenant_id, site_id], parse_handoff_view_row)?
        .collect::<Result<Vec<_>, _>>()?;
    hydrate_handoff_drafts(conn, tenant_id, views)
}

fn load_handoff_view_by_id(
    conn: &Connection,
    tenant_id: &str,
    handoff_id: &str,
) -> Result<Option<CashHandoffView>, DbError> {
    let row = conn
        .query_row(
            "SELECT h.id, h.site_id, h.register_name, h.status, h.from_session_id,
                    h.from_cashier_id, fc.name, h.to_cashier_id, tc.name, h.to_session_id,
                    h.outgoing_count, h.outgoing_denominations, h.note, h.from_signature,
                    h.handed_over_at, h.receive_mode, h.received_count, h.received_denominations,
                    h.to_signature, h.reassigned_draft_count, h.received_at
             FROM cash_session_handoffs h
             INNER JOIN users fc ON fc.id = h.from_cashier_id
             LEFT JOIN users tc ON tc.id = h.to_cashier_id
             WHERE h.tenant_id = ?1 AND h.id = ?2
             LIMIT 1",
            params![tenant_id, handoff_id],
            parse_handoff_view_row,
        )
        .optional()?;
    match row {
        Some(view) => Ok(hydrate_handoff_drafts(conn, tenant_id, vec![view])?
            .into_iter()
            .next()),
        None => Ok(None),
    }
}

/// Validates optional `to_cashier_id` recipient before PIN verification on `startHandoff`.
pub fn validate_handoff_recipient(
    conn: &Connection,
    tenant_id: &str,
    actor_id: &str,
    to_cashier_id: &str,
) -> Result<(), CashHandoffError> {
    let row: Option<(String, String, bool)> = conn
        .query_row(
            "SELECT id, role, COALESCE(is_active, 1)
             FROM users
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![to_cashier_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? != 0)),
        )
        .optional()?;
    let valid = row.is_some_and(|(id, role, active)| {
        active && id != actor_id && SALES_ROLES.contains(&role.as_str())
    });
    if !valid {
        return Err(CashHandoffError::BadRequest {
            error_code: "CASH_HANDOFF_RECIPIENT_INVALID",
            message: "Hand the register to another active cashier, manager or administrator",
            details: Some(json!({ "toCashierId": to_cashier_id })),
        });
    }
    Ok(())
}

pub struct StartHandoffTxArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub actor_role: Option<&'a str>,
    pub actual_count: f64,
    pub denominations: &'a [CashSessionDenomination],
    pub note: Option<&'a str>,
    pub to_cashier_id: Option<&'a str>,
    pub from_signature: &'a str,
    pub operation_id: Option<&'a str>,
    pub operation_event_id: Option<&'a str>,
}

pub struct StartHandoffOutcome {
    pub handoff: CashHandoffView,
    pub close_outcome: CloseCashSessionOutcome,
    pub handoff_audit_id: String,
}

/// Closes the caller's open cash session and inserts the pending handoff row atomically.
pub fn start_cash_handoff_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    args: StartHandoffTxArgs<'_>,
) -> Result<StartHandoffOutcome, CashHandoffError> {
    let handoff_id = nanoid_21();
    let denoms_json = serialize_denominations_json(args.denominations);
    let note = args.note.map(str::trim).filter(|s| !s.is_empty());
    let mut handoff_audit_id = String::new();

    let close_outcome = close_cash_session_with_hook_tx(
        conn,
        anchor_key,
        args.tenant_id,
        args.site_id,
        args.actor_id,
        args.actor_role,
        args.actual_count,
        args.denominations,
        args.operation_id,
        args.operation_event_id,
        |tx, closed_session_id, closed_site_id, register_name, actual_count, closed_at| {
            tx.execute(
                "INSERT INTO cash_session_handoffs (
                    id, tenant_id, site_id, register_name, from_session_id,
                    from_cashier_id, to_cashier_id, status, outgoing_count,
                    outgoing_denominations, note, from_signature, handed_over_at,
                    reassigned_draft_count, created_at, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    ?6, ?7, 'pending', ?8,
                    ?9, ?10, ?11, ?12,
                    0, ?12, ?12
                 )",
                params![
                    handoff_id,
                    args.tenant_id,
                    closed_site_id,
                    register_name,
                    closed_session_id,
                    args.actor_id,
                    args.to_cashier_id,
                    actual_count,
                    denoms_json,
                    note,
                    args.from_signature,
                    closed_at,
                ],
            )?;
            handoff_audit_id = write_audit_log_in_tx(
                tx,
                anchor_key,
                &WriteAuditLogArgs {
                    tenant_id: args.tenant_id,
                    actor_id: args.actor_id,
                    action: "cash_session.handoff",
                    resource_type: "cash_session_handoff",
                    resource_id: &handoff_id,
                    before: None,
                    after: Some(&json!({
                        "status": "pending",
                        "outgoingCount": actual_count,
                        "toCashierId": args.to_cashier_id,
                        "hasNote": note.is_some(),
                        "signature": args.from_signature,
                    })),
                    metadata: Some(&json!({
                        "siteId": closed_site_id,
                        "registerName": register_name,
                        "fromSessionId": closed_session_id,
                    })),
                    operation_id: args.operation_id,
                    id: None,
                    created_at: None,
                },
            )?;
            Ok::<(), CashHandoffError>(())
        },
    )?;

    let handoff = load_handoff_view_by_id(conn, args.tenant_id, &handoff_id)?.ok_or(
        CashHandoffError::Internal {
            error_code: "CASH_HANDOFF_NOT_FOUND",
            message: "Failed to load the register handoff",
        },
    )?;
    Ok(StartHandoffOutcome {
        handoff,
        close_outcome,
        handoff_audit_id,
    })
}

pub struct PendingHandoffTarget {
    pub id: String,
    pub register_name: String,
    pub status: String,
    pub from_cashier_id: String,
    pub to_cashier_id: Option<String>,
    pub outgoing_count: f64,
    pub handed_over_at: String,
}

fn select_handoff_row(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    handoff_id: &str,
) -> Result<Option<PendingHandoffTarget>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, register_name, status, from_cashier_id, to_cashier_id, outgoing_count, handed_over_at
             FROM cash_session_handoffs
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3
             LIMIT 1",
            params![handoff_id, tenant_id, site_id],
            |r| {
                Ok(PendingHandoffTarget {
                    id: r.get(0)?,
                    register_name: r.get(1)?,
                    status: r.get(2)?,
                    from_cashier_id: r.get(3)?,
                    to_cashier_id: r.get(4)?,
                    outgoing_count: r.get(5)?,
                    handed_over_at: r.get(6)?,
                })
            },
        )
        .optional()?)
}

fn assert_receivable(
    handoff: Option<PendingHandoffTarget>,
    actor_id: &str,
) -> Result<PendingHandoffTarget, CashHandoffError> {
    let Some(h) = handoff else {
        return Err(CashHandoffError::NotFound {
            error_code: "CASH_HANDOFF_NOT_FOUND",
            message: "That register handoff does not exist at this site",
            details: None,
        });
    };
    if h.status != "pending" {
        return Err(CashHandoffError::Conflict {
            error_code: "CASH_HANDOFF_NOT_PENDING",
            message: "That register handoff was already received or replaced",
            details: Some(json!({ "status": h.status })),
        });
    }
    if h.from_cashier_id == actor_id {
        return Err(CashHandoffError::BadRequest {
            error_code: "CASH_HANDOFF_SAME_CASHIER",
            message: "Another cashier has to receive the register you handed over",
            details: None,
        });
    }
    if let Some(ref target) = h.to_cashier_id
        && target != actor_id
    {
        return Err(CashHandoffError::Forbidden {
            error_code: "CASH_HANDOFF_RECIPIENT_MISMATCH",
            message: "This register was handed to another cashier",
            details: None,
        });
    }
    Ok(h)
}

/// Phase 1 pre-check for `receiveHandoff` (before PIN verification): validates handoff
/// receivability and denomination count total.
pub fn precheck_receive_handoff(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    handoff_id: &str,
    raw_count: f64,
    denominations: &[CashSessionDenomination],
) -> Result<(PendingHandoffTarget, f64), CashHandoffError> {
    let target = assert_receivable(
        select_handoff_row(conn, tenant_id, site_id, handoff_id)?,
        actor_id,
    )?;
    if !raw_count.is_finite() || raw_count < 0.0 {
        return Err(CashHandoffError::BadRequest {
            error_code: "CASH_SESSION_COUNT_INVALID",
            message: "Closing count must be zero or greater",
            details: Some(json!({ "actualCount": raw_count })),
        });
    }
    let counted_total = get_denomination_total(denominations);
    if (counted_total - raw_count).abs() >= CASH_SESSION_EPSILON {
        return Err(CashHandoffError::BadRequest {
            error_code: "CASH_SESSION_COUNT_MISMATCH",
            message: "Closing count must match the denomination count total",
            details: Some(json!({
                "actualCount": raw_count,
                "countedTotal": counted_total,
            })),
        });
    }
    Ok((target, counted_total))
}

pub struct ReceiveHandoffTxArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub actor_role: Option<&'a str>,
    pub handoff_id: &'a str,
    pub register_name: &'a str,
    pub mode: &'a str,
    pub count: f64,
    pub denominations: &'a [CashSessionDenomination],
    pub to_signature: &'a str,
    pub device_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub operation_id: Option<&'a str>,
}

pub struct ReceiveHandoffOutcome {
    pub result: ReceiveHandoffResult,
    pub register_name: String,
    pub opening_float: f64,
    pub employee_shift_id: String,
    pub open_audit_log_id: String,
    pub employee_shift_audit_log_id: Option<String>,
    pub superseded_audit_log_ids: Vec<String>,
    pub receive_audit_log_id: String,
}

/// Atomically opens the receiver's session, reassigns the outgoing cashier's parked retail
/// drafts, and marks the handoff as received inside `open_cash_session_with_hook_tx`.
pub fn receive_cash_handoff_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    args: ReceiveHandoffTxArgs<'_>,
) -> Result<ReceiveHandoffOutcome, CashHandoffError> {
    let kept = args.mode == "counted_drawer";
    let denoms_json = kept.then(|| serialize_denominations_json(args.denominations));
    let mut receive_audit_log_id = String::new();

    let opened = open_cash_session_with_hook_tx(
        conn,
        anchor_key,
        args.tenant_id,
        args.site_id,
        args.actor_id,
        args.actor_role,
        args.register_name,
        args.count,
        args.denominations,
        args.operation_id,
        |tx, opened_session_id, opened_at| {
            let current = assert_receivable(
                select_handoff_row(tx, args.tenant_id, args.site_id, args.handoff_id)?,
                args.actor_id,
            )?;

            let mut moved_stmt = tx.prepare(
                "UPDATE sales
                 SET suspended_by = ?1,
                     sync_status = 'pending',
                     sync_version = COALESCE(sync_version, 0) + 1,
                     updated_at = ?2
                 WHERE tenant_id = ?3
                   AND suspended_at <= ?4
                   AND status = 'draft'
                   AND suspended_at IS NOT NULL
                   AND table_id IS NULL
                   AND (suspended_by = ?5 OR (suspended_by IS NULL AND created_by = ?5))
                   AND cash_session_id IN (
                       SELECT id FROM cash_sessions WHERE tenant_id = ?3 AND site_id = ?6
                   )
                 RETURNING id, sync_version",
            )?;
            let moved: Vec<(String, i64)> = moved_stmt
                .query_map(
                    params![
                        args.actor_id,
                        opened_at,
                        args.tenant_id,
                        current.handed_over_at,
                        current.from_cashier_id,
                        args.site_id,
                    ],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )?
                .collect::<Result<Vec<_>, _>>()?;
            drop(moved_stmt);

            for (draft_id, sync_version) in &moved {
                enqueue_sync_in_tx(
                    tx,
                    &EnqueueSyncArgs {
                        tenant_id: args.tenant_id,
                        entity_type: "sales",
                        entity_id: draft_id,
                        operation: "update",
                        data: &json!({
                            "id": draft_id,
                            "suspendedBy": args.actor_id,
                            "syncVersion": sync_version,
                        }),
                        device_id: args.device_id,
                        idempotency_key: args.idempotency_key,
                        operation_id: args.operation_id,
                    },
                )?;
            }

            let count_difference = kept.then(|| round_money(args.count - current.outgoing_count));
            let received_count = kept.then_some(args.count);

            tx.execute(
                "UPDATE cash_session_handoffs
                 SET status = 'received',
                     to_cashier_id = ?1,
                     to_session_id = ?2,
                     receive_mode = ?3,
                     received_count = ?4,
                     received_denominations = ?5,
                     to_signature = ?6,
                     reassigned_draft_count = ?7,
                     received_at = ?8,
                     updated_at = ?8
                 WHERE id = ?9 AND tenant_id = ?10 AND status = 'pending'",
                params![
                    args.actor_id,
                    opened_session_id,
                    args.mode,
                    received_count,
                    denoms_json,
                    args.to_signature,
                    moved.len() as i64,
                    opened_at,
                    current.id,
                    args.tenant_id,
                ],
            )?;

            let moved_ids: Vec<&str> = moved.iter().map(|(id, _)| id.as_str()).collect();
            receive_audit_log_id = write_audit_log_in_tx(
                tx,
                anchor_key,
                &WriteAuditLogArgs {
                    tenant_id: args.tenant_id,
                    actor_id: args.actor_id,
                    action: "cash_session.handoff_receive",
                    resource_type: "cash_session_handoff",
                    resource_id: &current.id,
                    before: Some(&json!({
                        "status": "pending",
                        "toCashierId": current.to_cashier_id,
                    })),
                    after: Some(&json!({
                        "status": "received",
                        "receiveMode": args.mode,
                        "receivedCount": received_count,
                        "openingFloat": args.count,
                        "countDifference": count_difference,
                        "signature": args.to_signature,
                    })),
                    metadata: Some(&json!({
                        "siteId": args.site_id,
                        "registerName": current.register_name,
                        "fromCashierId": current.from_cashier_id,
                        "toSessionId": opened_session_id,
                        "reassignedSaleIds": moved_ids,
                    })),
                    operation_id: args.operation_id,
                    id: None,
                    created_at: None,
                },
            )?;
            Ok::<(), CashHandoffError>(())
        },
    )?;

    let handoff = load_handoff_view_by_id(conn, args.tenant_id, args.handoff_id)?.ok_or(
        CashHandoffError::Internal {
            error_code: "CASH_HANDOFF_NOT_FOUND",
            message: "Failed to load the register handoff",
        },
    )?;

    Ok(ReceiveHandoffOutcome {
        result: ReceiveHandoffResult {
            handoff,
            session: OpenedSessionView {
                record: opened.record,
                attendance_shift_started: opened.attendance_shift_started,
            },
        },
        register_name: opened.register_name,
        opening_float: opened.opening_float,
        employee_shift_id: opened.employee_shift_id,
        open_audit_log_id: opened.audit_log_id,
        employee_shift_audit_log_id: opened.employee_shift_audit_log_id,
        superseded_audit_log_ids: opened.superseded_audit_log_ids,
        receive_audit_log_id,
    })
}

/// Mirrors `explainCashDifference` in `application/cash-sessions/explainDifference.ts`.
#[allow(clippy::too_many_arguments)]
pub fn explain_cash_difference_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    session_id: &str,
    reason: &str,
    note: Option<&str>,
    operation_id: Option<&str>,
) -> Result<ExplainDifferenceResult, CashHandoffError> {
    let trimmed_note = note.map(str::trim).filter(|s| !s.is_empty());
    let explained_at = now_iso_utc();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    struct Row {
        id: String,
        site_id: String,
        register_name: String,
        status: String,
        over_short: Option<f64>,
        difference_reason: Option<String>,
        difference_note: Option<String>,
    }
    let session = tx
        .query_row(
            "SELECT id, site_id, register_name, status, over_short, difference_reason, difference_note
             FROM cash_sessions
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![session_id, tenant_id],
            |r| {
                Ok(Row {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    register_name: r.get(2)?,
                    status: r.get(3)?,
                    over_short: r.get(4)?,
                    difference_reason: r.get(5)?,
                    difference_note: r.get(6)?,
                })
            },
        )
        .optional()?;

    let Some(session) = session else {
        return Err(CashHandoffError::BadRequest {
            error_code: "CASH_DIFFERENCE_NOT_EXPLAINABLE",
            message: "Only a closed register with a difference can be explained",
            details: Some(json!({ "sessionId": session_id })),
        });
    };
    if session.status != "closed"
        || session.over_short.unwrap_or(0.0).abs() <= DAY_CLOSE_BALANCED_EPSILON
    {
        return Err(CashHandoffError::BadRequest {
            error_code: "CASH_DIFFERENCE_NOT_EXPLAINABLE",
            message: "Only a closed register with a difference can be explained",
            details: Some(json!({ "sessionId": session_id })),
        });
    }

    tx.execute(
        "UPDATE cash_sessions
         SET difference_reason = ?1,
             difference_note = ?2,
             difference_explained_by = ?3,
             difference_explained_at = ?4,
             updated_at = ?4
         WHERE id = ?5 AND tenant_id = ?6",
        params![
            reason,
            trimmed_note,
            actor_id,
            explained_at,
            session.id,
            tenant_id,
        ],
    )?;

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "cash_session.explain_difference",
            resource_type: "cash_session",
            resource_id: &session.id,
            before: Some(&json!({
                "differenceReason": session.difference_reason,
                "differenceNote": session.difference_note,
            })),
            after: Some(&json!({
                "differenceReason": reason,
                "differenceNote": trimmed_note,
            })),
            metadata: Some(&json!({
                "siteId": session.site_id,
                "registerName": session.register_name,
                "overShort": session.over_short,
            })),
            operation_id,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;

    Ok(ExplainDifferenceResult {
        session_id: session.id,
        over_short: session.over_short,
        difference_reason: reason.to_string(),
        difference_note: trimmed_note.map(ToString::to_string),
        difference_explained_by: actor_id.to_string(),
        difference_explained_at: explained_at,
    })
}

/// Mirrors `submitCashierClosingNote` in `application/cash-sessions/submitCashierClosingNote.ts`.
/// Commits the idempotency row atomically inside the same transaction.
#[allow(clippy::too_many_arguments)]
pub fn submit_cashier_closing_note_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    session_id: &str,
    raw_note: &str,
    operation_id: &str,
    lookup: &IdempotencyLookup<'_>,
    identity: &CommandIdentity<'_>,
    reservation_id: &str,
    request_hash: &str,
) -> Result<SubmitCashierClosingNoteResult, CashHandoffError> {
    let note = raw_note.trim();
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let now_ms = now_epoch_ms();
    let recorded_at = crate::epoch_ms_to_iso_utc(now_ms);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    struct Row {
        id: String,
        site_id: String,
        register_name: String,
        cashier_id: String,
        status: String,
        closed_at: Option<String>,
        over_short: Option<f64>,
        cashier_closing_note: Option<String>,
        difference_reason: Option<String>,
    }
    let session = tx
        .query_row(
            "SELECT id, site_id, register_name, cashier_id, status, closed_at,
                    over_short, cashier_closing_note, difference_reason
             FROM cash_sessions
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![session_id, tenant_id],
            |r| {
                Ok(Row {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    register_name: r.get(2)?,
                    cashier_id: r.get(3)?,
                    status: r.get(4)?,
                    closed_at: r.get(5)?,
                    over_short: r.get(6)?,
                    cashier_closing_note: r.get(7)?,
                    difference_reason: r.get(8)?,
                })
            },
        )
        .optional()?;

    let Some(session) = session else {
        return Err(CashHandoffError::NotFound {
            error_code: "CASH_SESSION_NOT_FOUND",
            message: "Cash session not found for this tenant",
            details: Some(json!({ "sessionId": session_id })),
        });
    };

    let eligibility = evaluate_cashier_closing_note_eligibility(
        &tx,
        tenant_id,
        &ClosingNoteSessionRef {
            id: &session.id,
            cashier_id: &session.cashier_id,
            status: &session.status,
            closed_at: session.closed_at.as_deref(),
            over_short: session.over_short,
            cashier_closing_note: session.cashier_closing_note.as_deref(),
            difference_reason: session.difference_reason.as_deref(),
        },
        actor_id,
        &locale.timezone,
        now_ms,
    )?;

    let business_date = match eligibility {
        CashierClosingNoteEligibility::Eligible { business_date } => business_date,
        CashierClosingNoteEligibility::Denied { reason_code } => {
            if reason_code == "CASHIER_CLOSING_NOTE_ALREADY_RECORDED" {
                return Err(CashHandoffError::Conflict {
                    error_code: reason_code,
                    message: "A cashier closing note was already recorded for this session",
                    details: Some(json!({ "sessionId": session.id })),
                });
            }
            if reason_code == "CASHIER_CLOSING_NOTE_WINDOW_EXPIRED" {
                return Err(CashHandoffError::Conflict {
                    error_code: reason_code,
                    message: "The window to add a cashier closing note for this session has closed",
                    details: Some(json!({ "sessionId": session.id })),
                });
            }
            if session.cashier_id != actor_id {
                return Err(CashHandoffError::Forbidden {
                    error_code: reason_code,
                    message: "A cashier closing note cannot be recorded for this session",
                    details: Some(json!({ "sessionId": session.id })),
                });
            }
            return Err(CashHandoffError::BadRequest {
                error_code: reason_code,
                message: "A cashier closing note cannot be recorded for this session",
                details: Some(json!({ "sessionId": session.id })),
            });
        }
    };

    let changed = tx.execute(
        "UPDATE cash_sessions
         SET cashier_closing_note = ?1,
             cashier_closing_note_at = ?2,
             updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND cashier_closing_note IS NULL",
        params![note, recorded_at, session.id, tenant_id],
    )?;
    if changed != 1 {
        return Err(CashHandoffError::Conflict {
            error_code: "CASHIER_CLOSING_NOTE_ALREADY_RECORDED",
            message: "A cashier closing note was already recorded for this session",
            details: Some(json!({ "sessionId": session.id })),
        });
    }

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "cash_session.cashier_closing_note",
            resource_type: "cash_session",
            resource_id: &session.id,
            before: Some(&json!({
                "cashierClosingNote": null,
                "cashierClosingNoteAt": null,
            })),
            after: Some(&json!({
                "cashierClosingNote": note,
                "cashierClosingNoteAt": recorded_at,
            })),
            metadata: Some(&json!({
                "siteId": session.site_id,
                "registerName": session.register_name,
                "overShort": session.over_short,
                "businessDate": business_date,
            })),
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result = SubmitCashierClosingNoteResult {
        session_id: session.id,
        cashier_closing_note: note.to_string(),
        cashier_closing_note_at: recorded_at,
    };
    let result_val = serde_json::to_value(&result).expect("closing note result serializes");
    complete_command_in_tx(
        &tx,
        lookup,
        identity,
        reservation_id,
        request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}
