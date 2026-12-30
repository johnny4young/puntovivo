//! Inventory lots, expiry radar, untouched-lot cost adjustments, and discount suggestions
//! (`inventoryLots.{receive,adjustUntouchedUnitCost,list,expiring,suggestDiscount,dismissSuggestion,activeSuggestions}`).

use pv_db::inventory_lots::{
    AdjustUntouchedUnitCostInput, InventoryLotsError, LotCommandMeta, ReceiveLotCommandInput,
    ReceiveLotCommandOutcome, adjust_untouched_lot_unit_cost, create_expiry_suggestion,
    dismiss_suggestion, ensure_tenant_site_exists, is_valid_iso_date_field,
    list_active_suggestions, list_expiring_lots, list_lots_for_product, needs_fne_fastify_fallback,
    receive_lot_command,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, abort_critical_command_for_fallback,
    begin_critical_command_async, finish_critical_command_err, finish_critical_command_err_async,
    finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

fn map_err(err: InventoryLotsError) -> TrpcError {
    match err {
        InventoryLotsError::NotFound {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        InventoryLotsError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        InventoryLotsError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        InventoryLotsError::Conflict {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        InventoryLotsError::PreconditionFailed {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code),
        InventoryLotsError::Db(e) => TrpcError::from(e),
    }
}

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

pub(super) fn ensure_site_sync(
    conn: &pv_db::Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), TrpcError> {
    if !ensure_tenant_site_exists(conn, tenant_id, site_id)? {
        return Err(
            TrpcError::new(TrpcCode::NotFound, "Site not found").with_error_code("SITE_NOT_FOUND")
        );
    }
    Ok(())
}

// ============================================================================
// Input schemas
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReceiveInput {
    site_id: String,
    product_id: String,
    lot_number: String,
    #[serde(default)]
    expires_at: Option<String>,
    quantity: f64,
    unit_cost: f64,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdjustUntouchedInput {
    lot_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    new_unit_cost: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    new_total_value: Option<f64>,
    expected_version: i64,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListLotsInput {
    site_id: String,
    product_id: String,
    #[serde(default)]
    active_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExpiringLotsInput {
    #[serde(default = "default_within_days")]
    within_days: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
}

fn default_within_days() -> i64 {
    30
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SuggestDiscountInput {
    lot_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DismissSuggestionInput {
    suggestion_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActiveSuggestionsInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
}

// ============================================================================
// Handlers
// ============================================================================

pub async fn receive(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed_preview: Option<ReceiveInput> = raw_input
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok());
    let req_site = parsed_preview.as_ref().map(|p| p.site_id.as_str());
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventoryLots.receive", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    // Check FNE controlled-medicine fallback before reserving idempotency key.
    if let Some(ref preview) = parsed_preview
        && !preview.site_id.is_empty()
        && !preview.product_id.is_empty()
    {
        let db = state.db.clone();
        let tid = tenant_id.clone();
        let sid = preview.site_id.clone();
        let pid = preview.product_id.clone();
        let fallback_check = tokio::task::spawn_blocking(move || {
            db.with_conn(|conn| needs_fne_fastify_fallback(conn, &tid, &sid, &pid).map_err(map_err))
        })
        .await;
        match fallback_check {
            Ok(Ok(true)) => return ProcedureOutcome::FallbackToFastify,
            Ok(Ok(false)) => {}
            Ok(Err(err)) => return ProcedureOutcome::Handled(Err(err)),
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    format!("task join: {e}"),
                )));
            }
        }
    }

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventoryLots.receive",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: ReceiveInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                let err = TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryLots.receive input: {e}"),
                );
                finish_critical_command_err_async(
                    &state.db,
                    &tenant_id,
                    "inventoryLots.receive",
                    cmd,
                    &err,
                )
                .await;
                return ProcedureOutcome::Handled(Err(err));
            }
        },
        None => {
            let err = TrpcError::new(TrpcCode::BadRequest, "Input is required");
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventoryLots.receive",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let lot_number = parsed.lot_number.trim().to_string();
    let expires_at = parsed.expires_at.map(|e| e.trim().to_string());
    let notes = parsed.notes.map(|n| n.trim().to_string());
    let validation_err: Option<TrpcError> = if parsed.site_id.is_empty() {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Site is required")
                .with_zod_field_error("siteId", "Site is required"),
        )
    } else if parsed.product_id.is_empty() {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Product is required")
                .with_zod_field_error("productId", "Product is required"),
        )
    } else if lot_number.is_empty() || lot_number.chars().count() > 120 {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Lot number is required")
                .with_zod_field_error("lotNumber", "Lot number is required"),
        )
    } else if !parsed.quantity.is_finite() || parsed.quantity <= 0.0 {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Quantity must be greater than zero")
                .with_zod_field_error("quantity", "Quantity must be greater than zero"),
        )
    } else if !parsed.unit_cost.is_finite() || parsed.unit_cost < 0.0 {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Unit cost cannot be negative")
                .with_zod_field_error("unitCost", "Unit cost cannot be negative"),
        )
    } else if notes.as_ref().is_some_and(|n| n.chars().count() > 500) {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Notes too long")
                .with_zod_field_error("notes", "Notes must be 500 characters or less"),
        )
    } else if expires_at
        .as_deref()
        .is_some_and(|e| !is_valid_iso_date_field(e))
    {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Invalid expiry date")
                .with_zod_field_error("expiresAt", "Invalid ISO date"),
        )
    } else {
        None
    };

    if let Some(err) = validation_err {
        finish_critical_command_err_async(
            &state.db,
            &tenant_id,
            "inventoryLots.receive",
            cmd,
            &err,
        )
        .await;
        return ProcedureOutcome::Handled(Err(err));
    }

    let cmd_input = ReceiveLotCommandInput {
        site_id: parsed.site_id,
        product_id: parsed.product_id,
        lot_number,
        expires_at,
        quantity: parsed.quantity,
        unit_cost: parsed.unit_cost,
        notes,
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let exec = db.with_conn(|conn| -> Result<ReceiveLotCommandOutcome, TrpcError> {
            ensure_site_sync(conn, &tenant_id, &cmd_input.site_id)?;
            let meta = LotCommandMeta {
                lookup: cmd.lookup(&tenant_id, "inventoryLots.receive"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            receive_lot_command(
                conn,
                &tenant_id,
                &user.id,
                &cmd.device_id,
                &meta,
                anchor.as_ref(),
                &cmd_input,
            )
            .map_err(map_err)
        });
        match exec {
            Ok(ReceiveLotCommandOutcome::Executed(lot)) => {
                let val = match serde_json::to_value(&lot) {
                    Ok(v) => v,
                    Err(e) => {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::InternalServerError,
                            e.to_string(),
                        )));
                    }
                };
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "inventoryLots.receive",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "inventory_lot.receive",
                        resource_type: "inventory_lot",
                        resource_id: lot.lot_id,
                        effect_data: None,
                    }],
                );
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Ok(ReceiveLotCommandOutcome::FallbackToFastify) => {
                abort_critical_command_for_fallback(&db, &tenant_id, "inventoryLots.receive", &cmd);
                ProcedureOutcome::FallbackToFastify
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "inventoryLots.receive", &cmd, &err);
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

pub async fn adjust_untouched_unit_cost(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventoryLots.adjustUntouchedUnitCost", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "inventoryLots.adjustUntouchedUnitCost",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: AdjustUntouchedInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                let err = TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryLots.adjustUntouchedUnitCost input: {e}"),
                );
                finish_critical_command_err_async(
                    &state.db,
                    &tenant_id,
                    "inventoryLots.adjustUntouchedUnitCost",
                    cmd,
                    &err,
                )
                .await;
                return ProcedureOutcome::Handled(Err(err));
            }
        },
        None => {
            let err = TrpcError::new(TrpcCode::BadRequest, "Input is required");
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "inventoryLots.adjustUntouchedUnitCost",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let reason = parsed.reason.trim().to_string();
    let validation_err: Option<TrpcError> = if parsed.lot_id.is_empty() {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Lot id is required")
                .with_zod_field_error("lotId", "Lot id is required"),
        )
    } else if parsed.new_unit_cost.is_some() == parsed.new_total_value.is_some() {
        Some(
            TrpcError::new(
                TrpcCode::BadRequest,
                "Provide either the unit cost or the lot value",
            )
            .with_zod_field_error(
                "newUnitCost",
                "Provide either the unit cost or the lot value",
            ),
        )
    } else if parsed
        .new_unit_cost
        .is_some_and(|v| !v.is_finite() || v < 0.0)
    {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Unit cost cannot be negative")
                .with_zod_field_error("newUnitCost", "Unit cost cannot be negative"),
        )
    } else if parsed
        .new_total_value
        .is_some_and(|v| !v.is_finite() || v < 0.0)
    {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "Lot value cannot be negative")
                .with_zod_field_error("newTotalValue", "Lot value cannot be negative"),
        )
    } else if parsed.expected_version < 0 {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "expectedVersion must be non-negative")
                .with_zod_field_error("expectedVersion", "expectedVersion must be non-negative"),
        )
    } else if reason.chars().count() < 5 || reason.chars().count() > 300 {
        Some(
            TrpcError::new(TrpcCode::BadRequest, "A reason is required")
                .with_zod_field_error("reason", "A reason is required"),
        )
    } else {
        None
    };

    if let Some(err) = validation_err {
        finish_critical_command_err_async(
            &state.db,
            &tenant_id,
            "inventoryLots.adjustUntouchedUnitCost",
            cmd,
            &err,
        )
        .await;
        return ProcedureOutcome::Handled(Err(err));
    }

    let cmd_input = AdjustUntouchedUnitCostInput {
        lot_id: parsed.lot_id,
        new_unit_cost: parsed.new_unit_cost,
        new_total_value: parsed.new_total_value,
        expected_version: parsed.expected_version,
        reason,
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = LotCommandMeta {
                lookup: cmd.lookup(&tenant_id, "inventoryLots.adjustUntouchedUnitCost"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            adjust_untouched_lot_unit_cost(
                conn,
                &tenant_id,
                &user.id,
                &cmd.device_id,
                &meta,
                anchor.as_ref(),
                &cmd_input,
            )
            .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "inventoryLots.adjustUntouchedUnitCost",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "inventory_lot.adjust_unit_cost",
                        resource_type: "inventory_lot",
                        resource_id: out.lot_id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "inventoryLots.adjustUntouchedUnitCost",
                    &cmd,
                    &err,
                );
                Err(err)
            }
        }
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

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = raw_input
        .as_ref()
        .and_then(|v| v.get("siteId"))
        .and_then(Value::as_str);
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "inventoryLots.list", req_site)
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListLotsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryLots.list input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    if parsed.site_id.is_empty() || parsed.product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site and product are required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| -> Result<_, TrpcError> {
            ensure_site_sync(conn, &tenant_id, &parsed.site_id)?;
            Ok(list_lots_for_product(
                conn,
                &tenant_id,
                &parsed.site_id,
                &parsed.product_id,
                parsed.active_only,
            )?)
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

pub async fn expiring(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = raw_input
        .as_ref()
        .and_then(|v| v.get("siteId"))
        .and_then(Value::as_str);
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventoryLots.expiring", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ExpiringLotsInput = match raw_input {
        Some(Value::Null) | None => ExpiringLotsInput {
            within_days: 30,
            site_id: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryLots.expiring input: {e}"),
                )));
            }
        },
    };
    if !(0..=3650).contains(&parsed.within_days) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "withinDays must be between 0 and 3650",
        )));
    }
    if parsed.site_id.as_deref().is_some_and(str::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = parsed.site_id {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            list_expiring_lots(
                conn,
                &tenant_id,
                parsed.within_days,
                parsed.site_id.as_deref(),
            )
            .map_err(map_err)
        })?;
        let val = serde_json::to_value(out)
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

pub async fn suggest_discount(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventoryLots.suggestDiscount", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: SuggestDiscountInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryLots.suggestDiscount input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Lot id is required",
            )));
        }
    };
    if parsed.lot_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Lot id is required",
        )
        .with_zod_field_error("lotId", "Lot id is required")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            create_expiry_suggestion(conn, &tenant_id, &user.id, &parsed.lot_id, anchor.as_ref())
                .map_err(map_err)
        })?;
        let val = serde_json::to_value(out)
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

pub async fn dismiss(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "inventoryLots.dismissSuggestion", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: DismissSuggestionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryLots.dismissSuggestion input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Suggestion id is required",
            )));
        }
    };
    if parsed.suggestion_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Suggestion id is required",
        )
        .with_zod_field_error("suggestionId", "Suggestion id is required")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            dismiss_suggestion(
                conn,
                &tenant_id,
                &user.id,
                &parsed.suggestion_id,
                anchor.as_ref(),
            )
            .map_err(map_err)
        })?;
        Ok(ProcedureOutput::ok(json!({ "dismissed": true })))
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

pub async fn active_suggestions(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: ActiveSuggestionsInput = match raw_input {
        Some(Value::Null) | None => ActiveSuggestionsInput { site_id: None },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid inventoryLots.activeSuggestions input: {e}"),
                )));
            }
        },
    };
    if parsed.site_id.as_deref().is_some_and(str::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )));
    }
    let (_, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "inventoryLots.activeSuggestions",
        parsed.site_id.as_deref(),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = parsed.site_id {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            list_active_suggestions(conn, &tenant_id, parsed.site_id.as_deref()).map_err(map_err)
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
