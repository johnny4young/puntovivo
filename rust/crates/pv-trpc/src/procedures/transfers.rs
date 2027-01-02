//! Inter-site inventory transfer procedures (`transfers.*`):
//! - `destinations`, `list`, `getById`
//! - `create`, `receive`, `void` (aggregate, lot-tracked, and serialized)

use pv_db::idempotency::mark_operation_completed;
use pv_db::transfers::{
    CreateTransferArgs, CreateTransferItemInput, CreateTransferLotAllocationInput,
    ReceiveTransferArgs, ReceiveTransferLineInput, ReceiveTransferLotAllocationInput,
    TransferError, VoidTransferArgs, create_transfer_tx, get_inventory_transfer_by_id,
    get_transfer_endpoint_site_id, list_recent_transfers, list_transfer_destinations,
    receive_transfer_tx, void_transfer_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{CriticalCommandGate, begin_critical_command, finish_critical_command_err};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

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
// transfers.create (critical command)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTransferLotAllocationInput {
    lot_id: String,
    quantity: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTransferItemInput {
    product_id: String,
    quantity: f64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    serial_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lot_allocations: Option<Vec<RawTransferLotAllocationInput>>,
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
        let serial_ids = match item.serial_ids {
            None => Vec::new(),
            Some(list) => {
                if list.len() > 500 {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "At most 500 serial IDs can be supplied per line",
                    )
                    .with_zod_field_error(
                        "serialIds",
                        "At most 500 serial IDs can be supplied per line",
                    )));
                }
                if list.iter().any(String::is_empty) {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Serial ID cannot be empty",
                    )
                    .with_zod_field_error("serialIds", "Serial ID cannot be empty")));
                }
                list
            }
        };
        let lot_allocations = match item.lot_allocations {
            None => Vec::new(),
            Some(list) => {
                if list.is_empty() || list.len() > 100 {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "lotAllocations must contain between 1 and 100 entries",
                    )
                    .with_zod_field_error(
                        "lotAllocations",
                        "lotAllocations must contain between 1 and 100 entries",
                    )));
                }
                let mut allocs = Vec::with_capacity(list.len());
                for a in list {
                    if a.lot_id.is_empty() {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Lot ID is required",
                        )
                        .with_zod_field_error("lotId", "Lot ID is required")));
                    }
                    if !a.quantity.is_finite() || a.quantity <= 0.0 {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Lot quantity must be greater than zero",
                        )
                        .with_zod_field_error(
                            "quantity",
                            "Lot quantity must be greater than zero",
                        )));
                    }
                    allocs.push(CreateTransferLotAllocationInput {
                        lot_id: a.lot_id,
                        quantity: a.quantity,
                    });
                }
                allocs
            }
        };
        items.push(CreateTransferItemInput {
            product_id: item.product_id,
            quantity: item.quantity,
            serial_ids,
            lot_allocations,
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
                create_transfer_tx(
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
// transfers.receive (critical command)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReceiveTransferLotAllocationInput {
    transfer_item_lot_id: String,
    received_quantity: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReceiveTransferLineInput {
    item_id: String,
    received_quantity: f64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lot_allocations: Option<Vec<RawReceiveTransferLotAllocationInput>>,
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
                let lot_allocations = match l.lot_allocations {
                    None => None,
                    Some(list) => {
                        if list.is_empty() || list.len() > 100 {
                            return ProcedureOutcome::Handled(Err(TrpcError::new(
                                TrpcCode::BadRequest,
                                "lotAllocations must contain between 1 and 100 entries",
                            )
                            .with_zod_field_error(
                                "lotAllocations",
                                "lotAllocations must contain between 1 and 100 entries",
                            )));
                        }
                        let mut allocs = Vec::with_capacity(list.len());
                        for a in list {
                            if a.transfer_item_lot_id.is_empty() {
                                return ProcedureOutcome::Handled(Err(TrpcError::new(
                                    TrpcCode::BadRequest,
                                    "Transfer item lot ID is required",
                                )
                                .with_zod_field_error(
                                    "transferItemLotId",
                                    "Transfer item lot ID is required",
                                )));
                            }
                            if !a.received_quantity.is_finite() || a.received_quantity < 0.0 {
                                return ProcedureOutcome::Handled(Err(TrpcError::new(
                                    TrpcCode::BadRequest,
                                    "Received lot quantity cannot be negative",
                                )
                                .with_zod_field_error(
                                    "receivedQuantity",
                                    "Received lot quantity cannot be negative",
                                )));
                            }
                            allocs.push(ReceiveTransferLotAllocationInput {
                                transfer_item_lot_id: a.transfer_item_lot_id,
                                received_quantity: a.received_quantity,
                            });
                        }
                        Some(allocs)
                    }
                };
                out.push(ReceiveTransferLineInput {
                    item_id: l.item_id,
                    received_quantity: l.received_quantity,
                    lot_allocations,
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
                receive_transfer_tx(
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
// transfers.void (critical command)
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
                void_transfer_tx(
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
