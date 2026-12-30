//! Sales return preview and execution tRPC handlers:
//! - `sales.previewReturn`
//! - `sales.returnSale` (retail fast path; vertical/complex flows delegate to Fastify)

use std::collections::HashSet;

use pv_db::DbPool;
use pv_db::idempotency::{TxIdempotencyGuard, update_operation_summary};
use pv_db::js_string_len;
use pv_db::now_iso_utc;
use pv_db::sales_read::resolve_sale_result_ref;
use pv_db::sales_returns::{
    ExpectedReturnSettlement, ReturnExternalReference, ReturnLineSelection, ReturnPlanRequest,
    ReturnSaleRequest, SaleReturnError, is_preview_return_fast_path_eligible,
    is_return_sale_fast_path_eligible, preview_retail_sale_return, return_retail_sale_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, abort_critical_command_for_fallback,
    begin_critical_command, finish_critical_command_err, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::sales_drafts::{
    require_site_for_complete_draft, settle_failed_sale_command,
};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn map_sale_return_err(err: SaleReturnError) -> TrpcError {
    match err {
        SaleReturnError::SiteRequiredForPreview => TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before preparing a return",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED"),
        SaleReturnError::SaleNotFound => {
            TrpcError::new(TrpcCode::NotFound, "Sale not found").with_error_code("SALE_NOT_FOUND")
        }
        SaleReturnError::VoidedForbidden => {
            TrpcError::new(TrpcCode::BadRequest, "Voided sales cannot be refunded")
                .with_error_code("SALE_RETURN_VOIDED_FORBIDDEN")
        }
        SaleReturnError::NotCompleted => {
            TrpcError::new(TrpcCode::BadRequest, "Only completed sales can be refunded")
                .with_error_code("SALE_RETURN_NOT_COMPLETED")
        }
        SaleReturnError::AlreadyRefunded => {
            TrpcError::new(TrpcCode::BadRequest, "Sale is already fully refunded")
                .with_error_code("SALE_RETURN_ALREADY_REFUNDED")
        }
        SaleReturnError::CustomerRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "Store credit requires a customer on the original sale",
        )
        .with_error_code("SALE_RETURN_CUSTOMER_REQUIRED"),
        SaleReturnError::SiteMismatch => TrpcError::new(
            TrpcCode::Conflict,
            "Returns must be processed at the original sale site",
        )
        .with_error_code("SALE_RETURN_SITE_MISMATCH"),
        SaleReturnError::OriginalSiteRequired => TrpcError::new(
            TrpcCode::Conflict,
            "The original inventory site is unavailable; stock was not changed",
        )
        .with_error_code("SALE_RETURN_SITE_REQUIRED"),
        SaleReturnError::SaleWithoutItems => TrpcError::new(
            TrpcCode::BadRequest,
            "Cannot refund a sale without line items",
        )
        .with_error_code("SALE_WITHOUT_ITEMS"),
        SaleReturnError::LineDuplicate => TrpcError::new(
            TrpcCode::BadRequest,
            "A sale line can be selected only once per return",
        )
        .with_error_code("SALE_RETURN_LINE_DUPLICATE"),
        SaleReturnError::LineNotFound { sale_item_id } => TrpcError::new(
            TrpcCode::BadRequest,
            "A selected line does not belong to this sale",
        )
        .with_error_code("SALE_RETURN_LINE_NOT_FOUND")
        .with_details(json!({ "saleItemId": sale_item_id })),
        SaleReturnError::QuantityExceedsAvailable {
            sale_item_id,
            remaining,
            requested,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "The return quantity exceeds the remaining sale quantity",
        )
        .with_error_code("SALE_RETURN_QUANTITY_EXCEEDS_AVAILABLE")
        .with_details(json!({
            "saleItemId": sale_item_id,
            "remaining": remaining,
            "requested": requested,
        })),
        SaleReturnError::TaxComponentMismatch { message, details } => {
            TrpcError::new(TrpcCode::BadRequest, message)
                .with_error_code("SALE_RETURN_TAX_COMPONENT_MISMATCH")
                .with_details(details)
        }
        SaleReturnError::LotCostInvalid => TrpcError::new(
            TrpcCode::BadRequest,
            "Frozen return value does not reconcile with prior returns",
        )
        .with_error_code("LOT_COST_INVALID"),
        SaleReturnError::NothingAvailable { message } => {
            TrpcError::new(TrpcCode::BadRequest, message)
                .with_error_code("SALE_RETURN_NOTHING_AVAILABLE")
        }
        SaleReturnError::PaymentAllocationMismatch { message, details } => {
            let err = TrpcError::new(TrpcCode::BadRequest, message)
                .with_error_code("SALE_RETURN_PAYMENT_ALLOCATION_MISMATCH");
            match details {
                Some(d) => err.with_details(d),
                None => err,
            }
        }
        SaleReturnError::ExternalReferenceRequired {
            sale_payment_id,
            method,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "An external refund reference is required for card, transfer and other tenders",
        )
        .with_error_code("SALE_RETURN_EXTERNAL_REFERENCE_REQUIRED")
        .with_details(json!({
            "salePaymentId": sale_payment_id,
            "method": method,
        })),
        SaleReturnError::CorrectionConceptInvalid { message } => {
            TrpcError::new(TrpcCode::BadRequest, message)
                .with_error_code("FISCAL_CORRECTION_CONCEPT_INVALID")
        }
        SaleReturnError::CashSessionRequired { conflict } => TrpcError::new(
            if conflict {
                TrpcCode::Conflict
            } else {
                TrpcCode::BadRequest
            },
            "An open cash session is required for a cash refund",
        )
        .with_error_code("CASH_SESSION_REQUIRED"),
        SaleReturnError::TenantTimezoneInvalid => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Tenant business timezone is unsupported",
        )
        .with_error_code("TENANT_TIMEZONE_INVALID"),
        SaleReturnError::ReturnChanged { message } => {
            TrpcError::new(TrpcCode::Conflict, message).with_error_code("SALE_RETURN_CHANGED")
        }
        SaleReturnError::ReversalProductMissing { product_id } => TrpcError::new(
            TrpcCode::NotFound,
            format!("Product {product_id} was not found while refunding the sale"),
        )
        .with_error_code("SALE_REVERSAL_PRODUCT_MISSING")
        .with_details(json!({ "productId": product_id, "operation": "refund" })),
        SaleReturnError::VariantParentNotSellable => TrpcError::new(
            TrpcCode::BadRequest,
            "A variant matrix parent cannot hold stock",
        )
        .with_error_code("PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
        SaleReturnError::InventoryValueChanged => TrpcError::new(
            TrpcCode::Conflict,
            "Inventory valuation changed concurrently; retry the return",
        )
        .with_error_code("INVENTORY_VALUE_CHANGED"),
        SaleReturnError::FallbackRequired => {
            TrpcError::new(TrpcCode::InternalServerError, "Fastify fallback required")
        }
        SaleReturnError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawReturnLineInput {
    sale_item_id: String,
    quantity: f64,
    #[serde(default)]
    lot_allocations: Option<Vec<Value>>,
    #[serde(default)]
    serial_ids: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPreviewReturnInput {
    id: String,
    #[serde(default)]
    items: Option<Vec<RawReturnLineInput>>,
    #[serde(default)]
    destination: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawExternalReferenceInput {
    sale_payment_id: Option<String>,
    reference: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawExpectedSettlementInput {
    customer_ledger_receivable_amount: f64,
    store_credit_issue_amount: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawReturnSaleInput {
    id: String,
    #[serde(default)]
    items: Option<Vec<RawReturnLineInput>>,
    #[serde(default)]
    destination: Option<String>,
    #[serde(default)]
    external_references: Option<Vec<RawExternalReferenceInput>>,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    correction_concept_code: Option<String>,
    #[serde(default)]
    approval_request_id: Option<String>,
    #[serde(default)]
    expected_settlement: Option<RawExpectedSettlementInput>,
}

fn parse_return_lines(
    raw: Option<Vec<RawReturnLineInput>>,
) -> Result<Option<Vec<ReturnLineSelection>>, TrpcError> {
    let Some(items) = raw else {
        return Ok(None);
    };
    if items.is_empty() || items.len() > 200 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "items must contain between 1 and 200 lines",
        )
        .with_zod_field_error("items", "items must contain between 1 and 200 lines"));
    }
    let mut seen = HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for line in items {
        if line.sale_item_id.is_empty() || !line.quantity.is_finite() || line.quantity <= 0.0 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Each return line requires a valid saleItemId and positive quantity",
            ));
        }
        if !seen.insert(line.sale_item_id.clone()) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Return lines must be unique")
                    .with_zod_field_error("items", "Return lines must be unique"),
            );
        }
        let has_lot_allocations = line.lot_allocations.as_ref().is_some_and(|v| !v.is_empty());
        let has_serial_ids = line.serial_ids.as_ref().is_some_and(|v| !v.is_empty());
        out.push(ReturnLineSelection {
            sale_item_id: line.sale_item_id,
            quantity: line.quantity,
            has_lot_allocations,
            has_serial_ids,
        });
    }
    Ok(Some(out))
}

fn replay_sale_return(db: &DbPool, tenant_id: &str, cached: Value) -> ProcedureOutcome {
    match db.with_conn(|conn| resolve_sale_result_ref(conn, tenant_id, cached)) {
        Ok(Some(resolved)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(resolved))),
        Ok(None) => ProcedureOutcome::FallbackToFastify,
        Err(err) => ProcedureOutcome::Handled(Err(TrpcError::from(err))),
    }
}

// ============================================================================
// sales.previewReturn
// ============================================================================

pub async fn preview_return(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.previewReturn", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let Some(raw) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    };
    let parsed: RawPreviewReturnInput = match serde_json::from_value(raw) {
        Ok(i) => i,
        Err(_) => return ProcedureOutcome::FallbackToFastify,
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }
    let destination = match parsed.destination.as_deref() {
        None | Some("original") => "original".to_string(),
        Some("store_credit") => "store_credit".to_string(),
        Some(_) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid return destination",
            )
            .with_zod_field_error("destination", "Invalid return destination")));
        }
    };
    let items = match parse_return_lines(parsed.items) {
        Ok(i) => i,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let req = ReturnPlanRequest {
        sale_id: parsed.id,
        items,
        destination,
        external_references: Vec::new(),
        require_external_references: false,
    };

    let db = state.db.clone();
    let site_id = ctx.site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let eligible =
            db.with_conn(|conn| is_preview_return_fast_path_eligible(conn, &tenant_id, &req));
        match eligible {
            Ok(false) => return ProcedureOutcome::FallbackToFastify,
            Err(err) => return ProcedureOutcome::Handled(Err(TrpcError::from(err))),
            Ok(true) => {}
        }

        let res = db.with_conn(|conn| {
            preview_retail_sale_return(
                conn,
                &tenant_id,
                site_id.as_deref(),
                &user.id,
                &user.role,
                &req,
            )
        });
        match res {
            Ok(dto) => match serde_json::to_value(dto) {
                Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
                Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    e.to_string(),
                ))),
            },
            Err(SaleReturnError::FallbackRequired) => ProcedureOutcome::FallbackToFastify,
            Err(err) => ProcedureOutcome::Handled(Err(map_sale_return_err(err))),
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
// sales.returnSale
// ============================================================================

struct ReturnBroadcastPayload {
    sale_id: String,
    sale_number: String,
    site_id: String,
}

pub async fn return_sale(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.returnSale", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }
    let site_id = match require_site_for_complete_draft(ctx) {
        Ok(id) => id,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::FallbackToFastify;
    };
    let parsed: RawReturnSaleInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(_) => return ProcedureOutcome::FallbackToFastify,
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::FallbackToFastify;
    }
    let destination = match parsed.destination.as_deref() {
        None | Some("original") => "original".to_string(),
        Some("store_credit") => "store_credit".to_string(),
        Some(_) => return ProcedureOutcome::FallbackToFastify,
    };
    let Ok(items) = parse_return_lines(parsed.items) else {
        return ProcedureOutcome::FallbackToFastify;
    };
    if let Some(ref code) = parsed.correction_concept_code
        && !matches!(code.as_str(), "1" | "2" | "3" | "4" | "5" | "6")
    {
        return ProcedureOutcome::FallbackToFastify;
    }
    let reason = match parsed.reason {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if js_string_len(&trimmed) > 500 {
                return ProcedureOutcome::FallbackToFastify;
            }
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
        None => None,
    };
    let mut external_references = Vec::new();
    if let Some(refs) = parsed.external_references {
        if refs.len() > 20 {
            return ProcedureOutcome::FallbackToFastify;
        }
        let mut seen_keys = HashSet::with_capacity(refs.len());
        for entry in refs {
            let trimmed = entry.reference.trim().to_string();
            let len = js_string_len(&trimmed);
            if !(1..=120).contains(&len) {
                return ProcedureOutcome::FallbackToFastify;
            }
            if entry.sale_payment_id.as_deref().is_some_and(str::is_empty) {
                return ProcedureOutcome::FallbackToFastify;
            }
            let key = entry
                .sale_payment_id
                .clone()
                .unwrap_or_else(|| "__legacy__".to_string());
            if !seen_keys.insert(key) {
                return ProcedureOutcome::FallbackToFastify;
            }
            external_references.push(ReturnExternalReference {
                sale_payment_id: entry.sale_payment_id,
                reference: trimmed,
            });
        }
    }
    let expected_settlement = match parsed.expected_settlement {
        Some(es) => {
            if !es.customer_ledger_receivable_amount.is_finite()
                || es.customer_ledger_receivable_amount < 0.0
                || !es.store_credit_issue_amount.is_finite()
                || es.store_credit_issue_amount < 0.0
            {
                return ProcedureOutcome::FallbackToFastify;
            }
            Some(ExpectedReturnSettlement {
                customer_ledger_receivable_amount: es.customer_ledger_receivable_amount,
                store_credit_issue_amount: es.store_credit_issue_amount,
            })
        }
        None => None,
    };

    let req = ReturnSaleRequest {
        plan: ReturnPlanRequest {
            sale_id: parsed.id,
            items,
            destination,
            external_references,
            require_external_references: true,
        },
        reason,
        correction_concept_code: parsed.correction_concept_code,
        approval_request_id: parsed.approval_request_id,
        expected_settlement,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();
    let tenant_for_sse = tenant_id.clone();

    let res = tokio::task::spawn_blocking(
        move || -> (ProcedureOutcome, Option<ReturnBroadcastPayload>) {
            let eligible = db.with_conn(|conn| {
                is_return_sale_fast_path_eligible(conn, &tenant_id, &user.role, &req)
            });
            match eligible {
                Ok(false) => return (ProcedureOutcome::FallbackToFastify, None),
                Err(err) => return (ProcedureOutcome::Handled(Err(TrpcError::from(err))), None),
                Ok(true) => {}
            }

            let cmd = match begin_critical_command(
                &db,
                &ctx_clone,
                &user,
                &tenant_id,
                "sales.returnSale",
                &raw_for_hash,
            ) {
                Ok(CriticalCommandGate::Cached(cached)) => {
                    return (replay_sale_return(&db, &tenant_id, cached), None);
                }
                Ok(CriticalCommandGate::Proceed(c)) => c,
                Err(err) => return (ProcedureOutcome::Handled(Err(err)), None),
            };

            let idem_guard = TxIdempotencyGuard {
                device_id: &cmd.device_id,
                identity: cmd.identity(),
                idempotency_key: &cmd.envelope.idempotency_key,
                operation_kind: "sales.returnSale",
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
            };
            let tx_res = db.with_conn(|conn| {
                return_retail_sale_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &site_id,
                    &user.id,
                    &user.role,
                    &cmd.envelope.operation_id,
                    &idem_guard,
                    &req,
                )
            });

            match tx_res {
                Ok(outcome) => {
                    let record = *outcome.record;
                    let response_val = match serde_json::to_value(&record) {
                        Ok(v) => v,
                        Err(e) => {
                            let err = TrpcError::new(TrpcCode::InternalServerError, e.to_string());
                            finish_critical_command_err(
                                &db,
                                &tenant_id,
                                "sales.returnSale",
                                &cmd,
                                &err,
                            );
                            return (ProcedureOutcome::Handled(Err(err)), None);
                        }
                    };

                    let _ = db.with_conn(|conn| {
                        update_operation_summary(
                            conn,
                            &cmd.operation_event_id,
                            &json!({
                                "saleReturnId": outcome.sale_return_id,
                                "originalSaleId": record.id,
                                "siteId": outcome.sale_site_id,
                                "cashSessionId": outcome.cash_session_id,
                                "refundedAmount": outcome.refunded_amount,
                                "currencyCode": outcome.currency_code,
                                "reasonCode": req.reason,
                                "fullyReturned": outcome.fully_returned,
                            }),
                        )
                    });

                    let mut effects = Vec::new();
                    effects.push(JournalEffect {
                        kind: "sale_row",
                        resource_type: "sales",
                        resource_id: record.id.clone(),
                        effect_data: Some(json!({
                            "returnState": outcome.next_return_state,
                            "returnId": outcome.sale_return_id,
                        })),
                    });
                    effects.push(JournalEffect {
                        kind: "sale_return_row",
                        resource_type: "sale_returns",
                        resource_id: outcome.sale_return_id.clone(),
                        effect_data: Some(json!({
                            "refundAmount": outcome.refunded_amount,
                            "destination": outcome.destination,
                        })),
                    });
                    for mv_id in &outcome.inventory_movement_ids {
                        effects.push(JournalEffect {
                            kind: "inventory_movement",
                            resource_type: "inventory_movements",
                            resource_id: mv_id.clone(),
                            effect_data: None,
                        });
                    }
                    for outbox_id in &outcome.sync_outbox_ids {
                        effects.push(JournalEffect {
                            kind: "outbox_enqueue:sync",
                            resource_type: "sync_outbox",
                            resource_id: outbox_id.clone(),
                            effect_data: None,
                        });
                    }
                    if let Some(ref cm_id) = outcome.cash_movement_id {
                        effects.push(JournalEffect {
                            kind: "cash_movement",
                            resource_type: "cash_movements",
                            resource_id: cm_id.clone(),
                            effect_data: Some(json!({
                                "sessionId": outcome.cash_session_id,
                                "amount": outcome.cash_amount,
                            })),
                        });
                    }
                    if let Some(ref aid) = outcome.audit_log_id {
                        effects.push(JournalEffect {
                            kind: "audit_log",
                            resource_type: "audit_logs",
                            resource_id: aid.clone(),
                            effect_data: Some(json!({ "action": "sale.return" })),
                        });
                    }

                    finish_critical_command_ok(
                        &db,
                        &tenant_id,
                        "sales.returnSale",
                        &cmd,
                        &response_val,
                        &effects,
                    );

                    let broadcast = if outcome.fully_returned {
                        Some(ReturnBroadcastPayload {
                            sale_id: record.id,
                            sale_number: record.sale_number,
                            site_id: outcome.sale_site_id,
                        })
                    } else {
                        None
                    };
                    (
                        ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(response_val))),
                        broadcast,
                    )
                }
                Err(SaleReturnError::FallbackRequired) => {
                    abort_critical_command_for_fallback(&db, &tenant_id, "sales.returnSale", &cmd);
                    (ProcedureOutcome::FallbackToFastify, None)
                }
                Err(err) => {
                    let trpc_err = map_sale_return_err(err);
                    let settled = settle_failed_sale_command(
                        &db,
                        &tenant_id,
                        "sales.returnSale",
                        &cmd,
                        trpc_err,
                    );
                    (settled, None)
                }
            }
        },
    )
    .await;

    match res {
        Ok((outcome, broadcast)) => {
            if let Some(ev) = broadcast {
                let retracted_at = now_iso_utc();
                state.sse.broadcast(
                    "sales.retracted",
                    &json!({
                        "saleId": ev.sale_id,
                        "saleNumber": ev.sale_number,
                        "reason": "returned",
                        "retractedAt": retracted_at,
                    }),
                    &tenant_for_sse,
                    Some(&ev.site_id),
                );
                state.sse.broadcast(
                    "companion.invalidated",
                    &json!({
                        "scope": "sales",
                        "changedAt": retracted_at,
                    }),
                    &tenant_for_sse,
                    None,
                );
            }
            outcome
        }
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
