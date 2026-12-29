//! Inter-site inventory transfer procedures (`transfers.*`):
//! - `destinations`, `list`, `getById`
//! - `create`, `receive`, `void` (aggregate fast path + pre-reservation fallback for lot/serial)

use pv_db::idempotency::mark_operation_completed;
use pv_db::purchasing_write::are_products_aggregate_only;
use pv_db::transfers::{
    CreateTransferArgs, CreateTransferItemInput, ReceiveTransferArgs, ReceiveTransferLineInput,
    TransferError, VoidTransferArgs, create_aggregate_transfer_tx, get_inventory_transfer_by_id,
    get_transfer_endpoint_site_id, is_transfer_aggregate_only, list_recent_transfers,
    list_transfer_destinations, receive_aggregate_transfer_tx, void_aggregate_transfer_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{CriticalCommandGate, begin_critical_command, finish_critical_command_err};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn paired_site_mismatch_err() -> TrpcError {
    TrpcError::new(
        TrpcCode::Forbidden,
        "This terminal is paired to a different site and cannot operate on the requested site",
    )
    .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")
}

fn map_transfer_err(err: TransferError) -> TrpcError {
    match err {
        TransferError::NotFound {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        TransferError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        TransferError::Conflict {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        TransferError::PreconditionFailed {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code),
        TransferError::Db(e) => TrpcError::from(e),
    }
}

// ============================================================================
// transfers.destinations
// ============================================================================

pub async fn destinations(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "transfers.destinations") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| list_transfer_destinations(conn, &tenant_id))?;
        let val = serde_json::to_value(rows)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// transfers.list
// ============================================================================

#[derive(Debug, Deserialize)]
struct RawListTransfersInput {
    limit: Option<i64>,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let limit: Option<i64> = match raw_input {
        None | Some(Value::Null) => None,
        Some(v) => match serde_json::from_value::<RawListTransfersInput>(v) {
            Ok(i) => i.limit,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid transfers.list input: {err}"),
                )));
            }
        },
    };
    if let Some(l) = limit
        && !(1..=200).contains(&l)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 200")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "transfers.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| {
            list_recent_transfers(conn, &tenant_id, limit, paired_site_id.as_deref())
        })?;
        Ok(ProcedureOutput::ok(json!({ "items": items })))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// transfers.getById
// ============================================================================

#[derive(Debug, Deserialize)]
struct RawGetTransferInput {
    id: String,
}

pub async fn get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawGetTransferInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid transfers.getById input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Transfer ID is required",
            )
            .with_zod_field_error("id", "Transfer ID is required")));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Transfer ID is required",
        )
        .with_zod_field_error("id", "Transfer ID is required")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "transfers.getById") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let detail = db
            .with_conn(|conn| get_inventory_transfer_by_id(conn, &tenant_id, &id))?
            .ok_or_else(|| {
                TrpcError::new(TrpcCode::NotFound, "Transfer not found")
                    .with_error_code("TRANSFER_NOT_FOUND")
                    .with_details(json!({ "transferId": id }))
            })?;
        if let Some(ref psid) = paired_site_id
            && detail.to_site_id != *psid
            && detail.from_site_id != *psid
        {
            return Err(paired_site_mismatch_err());
        }
        let val = serde_json::to_value(detail)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// transfers.create (critical command, aggregate fast path + fallback)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTransferItemInput {
    product_id: String,
    quantity: f64,
    serial_ids: Option<Vec<Value>>,
    lot_allocations: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateTransferInput {
    from_site_id: String,
    to_site_id: String,
    items: Vec<RawTransferItemInput>,
    notes: Option<String>,
    #[serde(default)]
    defer: bool,
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let parsed: RawCreateTransferInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid transfers.create input: {err}"),
            )));
        }
    };

    // Delegate lot-tracked or serialized transfers to Fastify before reserving idempotency.
    if parsed.items.iter().any(|item| {
        item.serial_ids
            .as_ref()
            .is_some_and(|list| !list.is_empty())
            || item.lot_allocations.is_some()
    }) {
        return ProcedureOutcome::FallbackToFastify;
    }

    if parsed.from_site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Origin site is required",
        )
        .with_zod_field_error("fromSiteId", "Origin site is required")));
    }
    if parsed.to_site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Destination site is required",
        )
        .with_zod_field_error("toSiteId", "Destination site is required")));
    }
    if parsed.from_site_id == parsed.to_site_id {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Origin and destination sites must be different",
        )
        .with_zod_field_error("toSiteId", "Origin and destination sites must be different")));
    }
    if parsed.items.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A transfer must include at least one product",
        )
        .with_zod_field_error("items", "A transfer must include at least one product")));
    }
    let notes = parsed.notes.map(|s| s.trim().to_string());
    if let Some(ref n) = notes
        && n.chars().count() > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Notes must be at most 500 characters",
        )
        .with_zod_field_error("notes", "Notes must be at most 500 characters")));
    }

    let mut items = Vec::with_capacity(parsed.items.len());
    let mut product_ids = Vec::with_capacity(parsed.items.len());
    for item in parsed.items {
        if item.product_id.is_empty() {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Product ID is required",
            )
            .with_zod_field_error("productId", "Product ID is required")));
        }
        if !item.quantity.is_finite() || item.quantity <= 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Quantity must be greater than zero",
            )
            .with_zod_field_error("quantity", "Quantity must be greater than zero")));
        }
        product_ids.push(item.product_id.clone());
        items.push(CreateTransferItemInput {
            product_id: item.product_id,
            quantity: item.quantity,
        });
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "transfers.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let from_site_id = parsed.from_site_id;
    let to_site_id = parsed.to_site_id;
    let defer = parsed.defer;

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let aggregate_only = match db
            .with_conn(|conn| are_products_aggregate_only(conn, &tenant_id, &product_ids))
        {
            Ok(flag) => flag,
            Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
        };
        if !aggregate_only {
            return ProcedureOutcome::FallbackToFastify;
        }

        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "transfers.create",
            &raw_val,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
            }
            Ok(CriticalCommandGate::Proceed(cmd)) => cmd,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let tx_res = db
            .with_conn(|conn| {
                create_aggregate_transfer_tx(
                    conn,
                    &CreateTransferArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        from_site_id: &from_site_id,
                        to_site_id: &to_site_id,
                        items: &items,
                        notes: notes.as_deref(),
                        defer,
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_transfer_err);

        match tx_res {
            Ok(created) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                match serde_json::to_value(created) {
                    Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
                    Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::InternalServerError,
                        e.to_string(),
                    ))),
                }
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "transfers.create", &cmd, &err);
                ProcedureOutcome::Handled(Err(err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// transfers.receive (critical command, aggregate fast path + fallback)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReceiveTransferLineInput {
    item_id: String,
    received_quantity: f64,
    lot_allocations: Option<Vec<Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReceiveTransferInput {
    transfer_id: String,
    lines: Option<Vec<RawReceiveTransferLineInput>>,
    discrepancy_notes: Option<String>,
}

pub async fn receive(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let parsed: RawReceiveTransferInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid transfers.receive input: {err}"),
            )));
        }
    };

    if parsed
        .lines
        .as_ref()
        .is_some_and(|list| list.iter().any(|l| l.lot_allocations.is_some()))
    {
        return ProcedureOutcome::FallbackToFastify;
    }

    if parsed.transfer_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Transfer ID is required",
        )
        .with_zod_field_error("transferId", "Transfer ID is required")));
    }
    let discrepancy_notes = parsed.discrepancy_notes.map(|s| s.trim().to_string());
    if let Some(ref n) = discrepancy_notes
        && n.chars().count() > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Discrepancy notes must be at most 500 characters",
        )
        .with_zod_field_error(
            "discrepancyNotes",
            "Discrepancy notes must be at most 500 characters",
        )));
    }
    let lines: Option<Vec<ReceiveTransferLineInput>> = match parsed.lines {
        None => None,
        Some(raw_lines) => {
            let mut out = Vec::with_capacity(raw_lines.len());
            for l in raw_lines {
                if l.item_id.is_empty() {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Item ID is required",
                    )
                    .with_zod_field_error("itemId", "Item ID is required")));
                }
                if !l.received_quantity.is_finite() || l.received_quantity < 0.0 {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Received quantity cannot be negative",
                    )
                    .with_zod_field_error(
                        "receivedQuantity",
                        "Received quantity cannot be negative",
                    )));
                }
                out.push(ReceiveTransferLineInput {
                    item_id: l.item_id,
                    received_quantity: l.received_quantity,
                });
            }
            Some(out)
        }
    };

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "transfers.receive") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let transfer_id = parsed.transfer_id;

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let aggregate_only =
            match db.with_conn(|conn| is_transfer_aggregate_only(conn, &tenant_id, &transfer_id)) {
                Ok(flag) => flag,
                Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
            };
        if !aggregate_only {
            return ProcedureOutcome::FallbackToFastify;
        }

        if let Some(ref psid) = ctx_clone.paired_site_id {
            match db.with_conn(|conn| {
                get_transfer_endpoint_site_id(conn, &tenant_id, &transfer_id, true)
            }) {
                Ok(Some(to_sid)) if to_sid != *psid => {
                    return ProcedureOutcome::Handled(Err(paired_site_mismatch_err()));
                }
                Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
                _ => {}
            }
        }

        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "transfers.receive",
            &raw_val,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
            }
            Ok(CriticalCommandGate::Proceed(cmd)) => cmd,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let tx_res = db
            .with_conn(|conn| {
                receive_aggregate_transfer_tx(
                    conn,
                    &ReceiveTransferArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        transfer_id: &transfer_id,
                        lines: lines.as_deref(),
                        discrepancy_notes: discrepancy_notes.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_transfer_err);

        match tx_res {
            Ok(received) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                match serde_json::to_value(received) {
                    Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
                    Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::InternalServerError,
                        e.to_string(),
                    ))),
                }
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "transfers.receive", &cmd, &err);
                ProcedureOutcome::Handled(Err(err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// transfers.void (critical command, aggregate fast path + fallback)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawVoidTransferInput {
    transfer_id: String,
    reason: Option<String>,
}

pub async fn void_transfer(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let parsed: RawVoidTransferInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid transfers.void input: {err}"),
            )));
        }
    };
    if parsed.transfer_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Transfer ID is required",
        )
        .with_zod_field_error("transferId", "Transfer ID is required")));
    }
    let reason = parsed.reason.map(|s| s.trim().to_string());
    if let Some(ref r) = reason
        && r.chars().count() > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Reason must be at most 500 characters",
        )
        .with_zod_field_error("reason", "Reason must be at most 500 characters")));
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "transfers.void") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let transfer_id = parsed.transfer_id;

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let aggregate_only =
            match db.with_conn(|conn| is_transfer_aggregate_only(conn, &tenant_id, &transfer_id)) {
                Ok(flag) => flag,
                Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
            };
        if !aggregate_only {
            return ProcedureOutcome::FallbackToFastify;
        }

        if let Some(ref psid) = ctx_clone.paired_site_id {
            match db.with_conn(|conn| {
                get_transfer_endpoint_site_id(conn, &tenant_id, &transfer_id, false)
            }) {
                Ok(Some(from_sid)) if from_sid != *psid => {
                    return ProcedureOutcome::Handled(Err(paired_site_mismatch_err()));
                }
                Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
                _ => {}
            }
        }

        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "transfers.void",
            &raw_val,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
            }
            Ok(CriticalCommandGate::Proceed(cmd)) => cmd,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let tx_res = db
            .with_conn(|conn| {
                void_aggregate_transfer_tx(
                    conn,
                    &VoidTransferArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        transfer_id: &transfer_id,
                        reason: reason.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_transfer_err);

        match tx_res {
            Ok(voided) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                match serde_json::to_value(voided) {
                    Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
                    Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::InternalServerError,
                        e.to_string(),
                    ))),
                }
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "transfers.void", &cmd, &err);
                ProcedureOutcome::Handled(Err(err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
