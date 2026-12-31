//! Sales procedures: `sales.list`, `sales.summary`, `sales.findByReceipt`,
//! `sales.getById`, `sales.create`, and `sales.void` (retail POS fast paths).

use pv_db::idempotency::{TxIdempotencyGuard, update_operation_summary};
use pv_db::now_iso_utc;
use pv_db::promotion_quote::{
    PromotionQuoteError, QuoteDraftArgs, QuoteFreshArgs, QuoteFreshItemInput,
    quote_draft_sale_promotions, quote_fresh_sale_promotions,
};
use pv_db::sales::{
    ListSalesInput, UpdateSaleError, UpdateSaleInput, find_sale_by_receipt, get_sales_summary,
    is_electronic_invoice_fast_unavailable, list_sale_drafts, list_sales, update_sale_tx,
};
use pv_db::sales_create::{
    CreateSaleError, CreateSaleInput, create_retail_sale_tx, is_retail_fast_path_eligible,
    is_retail_fast_path_input,
};
use pv_db::sales_read::{
    DraftAccessError, GetSaleRecordOutcome, check_can_view_sale_draft, get_sale_record,
    resolve_sale_result_ref, site_of_sale,
};
use pv_db::sales_void::{
    VoidSaleError, VoidSaleInput, is_void_fast_path_eligible, void_retail_sale_tx,
};
use pv_db::{DbPool, ensure_tenant_site};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, abort_critical_command_for_fallback,
    begin_critical_command, finish_critical_command_err, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::sales_drafts::settle_failed_sale_command;
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListSalesInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    customer_id: Option<String>,
    status: Option<String>,
    payment_status: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFindByReceiptInput {
    code: String,
}

pub async fn summary(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.summary", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "admin" | "manager" | "viewer") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators, managers, and viewers can view dashboard summaries",
        )));
    }

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out =
            db.with_conn(|conn| get_sales_summary(conn, &tenant_id, paired_site_id.as_deref()))?;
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

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListSalesInput = match raw_input {
        None | Some(Value::Null) => RawListSalesInput {
            page: 1,
            per_page: 50,
            customer_id: None,
            status: None,
            payment_status: None,
            from_date: None,
            to_date: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sales list input: {err}"),
                )));
            }
        },
    };
    if parsed.page < 1 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "page must be at least 1",
        )
        .with_zod_field_error("page", "page must be at least 1")));
    }
    if !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "perPage must be between 1 and 200",
        )
        .with_zod_field_error("perPage", "perPage must be between 1 and 200")));
    }
    if let Some(ref s) = parsed.status
        && !matches!(s.as_str(), "draft" | "completed" | "cancelled" | "voided")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid sale status",
        )
        .with_zod_field_error("status", "Invalid sale status")));
    }
    if let Some(ref ps) = parsed.payment_status
        && !matches!(
            ps.as_str(),
            "pending" | "paid" | "partial" | "partially_refunded" | "refunded"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid payment status",
        )
        .with_zod_field_error("paymentStatus", "Invalid payment status")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListSalesInput {
        page: parsed.page,
        per_page: parsed.per_page,
        customer_id: parsed.customer_id,
        status: parsed.status,
        payment_status: parsed.payment_status,
        from_date: parsed.from_date,
        to_date: parsed.to_date,
    };
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_sales(
                conn,
                &tenant_id,
                &user.id,
                &user.role,
                paired_site_id.as_deref(),
                &input,
            )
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

pub async fn find_by_receipt(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawFindByReceiptInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid receipt code input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "code is required",
            )
            .with_zod_field_error("code", "code is required")));
        }
    };
    let code = parsed.code.trim().to_string();
    let len = code.chars().count();
    if !(1..=512).contains(&len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "code must be between 1 and 512 characters",
        )
        .with_zod_field_error("code", "code must be between 1 and 512 characters")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.findByReceipt", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let found = db.with_conn(|conn| find_sale_by_receipt(conn, &tenant_id, &code))?;
        let Some(row) = found else {
            return Ok(ProcedureOutput::ok(Value::Null));
        };
        if let Some(ref paired) = paired_site_id
            && row.site_id.as_deref() != Some(paired.as_str())
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "This paired terminal is confined to its assigned site",
            )
            .with_error_code("DEVICE_SITE_CONFINEMENT"));
        }
        let val = serde_json::to_value(row)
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGetSaleInput {
    id: String,
}

pub async fn get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawGetSaleInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sale id input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )
            .with_zod_field_error("id", "ID is required")));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let sale_id = parsed.id;
    let paired_site_id = ctx.paired_site_id.clone();
    let active_site_id = ctx.site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let outcome = db.with_conn(|conn| -> Result<Option<ProcedureOutput>, TrpcError> {
            if let Some(ref paired) = paired_site_id
                && let Some(record_site) = site_of_sale(conn, &tenant_id, &sale_id)?
                && record_site != *paired
            {
                return Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "This paired terminal is confined to its assigned site",
                )
                .with_error_code("DEVICE_SITE_CONFINEMENT"));
            }

            match get_sale_record(conn, &tenant_id, &sale_id)? {
                GetSaleRecordOutcome::NotFound => {
                    Err(TrpcError::new(TrpcCode::NotFound, "Sale not found")
                        .with_error_code("SALE_NOT_FOUND"))
                }
                GetSaleRecordOutcome::FallbackToFastify => Ok(None),
                GetSaleRecordOutcome::Found(sale) => {
                    if let Err(err) = check_can_view_sale_draft(
                        conn,
                        &tenant_id,
                        active_site_id.as_deref(),
                        &user.id,
                        &user.role,
                        &sale,
                    ) {
                        let msg = match err {
                            DraftAccessError::ViewerForbidden => {
                                "Only cashiers, managers, and administrators can view sale drafts"
                            }
                            DraftAccessError::CashierNotOwner => {
                                "You do not have permission to view this sale draft"
                            }
                        };
                        return Err(TrpcError::new(TrpcCode::Forbidden, msg));
                    }
                    let val = serde_json::to_value(*sale).map_err(|e| {
                        TrpcError::new(TrpcCode::InternalServerError, e.to_string())
                    })?;
                    Ok(Some(ProcedureOutput::ok(val)))
                }
            }
        });

        match outcome {
            Ok(Some(out)) => ProcedureOutcome::Handled(Ok(out)),
            Ok(None) => ProcedureOutcome::FallbackToFastify,
            Err(err) => ProcedureOutcome::Handled(Err(err)),
        }
    })
    .await;

    match res {
        Ok(inner) => inner,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

fn replay_sale_command(db: &DbPool, tenant_id: &str, cached: Value) -> ProcedureOutcome {
    match db.with_conn(|conn| resolve_sale_result_ref(conn, tenant_id, cached)) {
        Ok(Some(sale)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(sale))),
        Ok(None) => ProcedureOutcome::FallbackToFastify,
        Err(err) => ProcedureOutcome::Handled(Err(err.into())),
    }
}

pub(super) fn map_create_sale_error(err: CreateSaleError) -> TrpcError {
    match err {
        CreateSaleError::PaymentStatusReturnManaged => TrpcError::new(
            TrpcCode::BadRequest,
            "Refund payment status is managed automatically through returns",
        )
        .with_error_code("SALE_PAYMENT_STATUS_RETURN_MANAGED"),
        CreateSaleError::SiteRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before creating a sale",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED"),
        CreateSaleError::CashSessionRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "An open cash session is required before completing sales",
        )
        .with_error_code("CASH_SESSION_REQUIRED"),
        CreateSaleError::CustomerInvalid => TrpcError::new(
            TrpcCode::BadRequest,
            "Customer does not exist or is inactive",
        )
        .with_error_code("SALE_CUSTOMER_INVALID"),
        CreateSaleError::SequentialMissing { site_id } => TrpcError::new(
            TrpcCode::BadRequest,
            "No active sale sequential is configured for the selected site",
        )
        .with_error_code("SALE_SEQUENTIAL_MISSING")
        .with_details(json!({ "siteId": site_id })),
        CreateSaleError::ProductInvalid {
            product_id,
            product_name,
        } => TrpcError::new(
            TrpcCode::NotFound,
            "Product does not exist or is inactive",
        )
        .with_error_code("SALE_PRODUCT_INVALID")
        .with_details(json!({ "productId": product_id, "productName": product_name })),
        CreateSaleError::UnitInvalid {
            product_id,
            product_name,
            unit_id,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "Selected unit is not assigned to this product or is inactive",
        )
        .with_error_code("SALE_UNIT_INVALID")
        .with_details(json!({
            "productId": product_id,
            "productName": product_name,
            "unitId": unit_id,
        })),
        CreateSaleError::QuantityInvalid { product, quantity } => TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid quantity for product \"{product}\""),
        )
        .with_error_code("SALE_QUANTITY_INVALID")
        .with_details(json!({ "product": product, "quantity": quantity })),
        CreateSaleError::QuantityNotWhole { product, quantity } => TrpcError::new(
            TrpcCode::BadRequest,
            format!("Product \"{product}\" must be sold in whole units"),
        )
        .with_error_code("SALE_QUANTITY_NOT_WHOLE")
        .with_details(json!({ "product": product, "quantity": quantity })),
        CreateSaleError::FractionPolicyMissing { product } => TrpcError::new(
            TrpcCode::BadRequest,
            format!("Fractional product \"{product}\" is missing its fraction policy"),
        )
        .with_error_code("SALE_FRACTION_POLICY_MISSING")
        .with_details(json!({ "product": product })),
        CreateSaleError::QuantityBelowMinimum {
            product,
            fraction_minimum,
            quantity,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            format!("Quantity for \"{product}\" is below the minimum of {fraction_minimum}"),
        )
        .with_error_code("SALE_QUANTITY_BELOW_MINIMUM")
        .with_details(json!({
            "product": product,
            "fractionMinimum": fraction_minimum,
            "quantity": quantity,
        })),
        CreateSaleError::QuantityNotAligned {
            product,
            fraction_step,
            quantity,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            format!("Quantity for \"{product}\" must be a multiple of {fraction_step}"),
        )
        .with_error_code("SALE_QUANTITY_NOT_ALIGNED")
        .with_details(json!({
            "product": product,
            "fractionStep": fraction_step,
            "quantity": quantity,
        })),
        CreateSaleError::QuantityNonPositive => TrpcError::new(
            TrpcCode::BadRequest,
            "Normalized sale quantity must be positive",
        )
        .with_error_code("SALE_QUANTITY_NONPOSITIVE"),
        CreateSaleError::InsufficientStock {
            product_name,
            available,
            requested,
        } => TrpcError::new(
            TrpcCode::Conflict,
            format!(
                "Insufficient stock for product \"{product_name}\" at the active site. Available: {available}, requested: {requested}"
            ),
        )
        .with_error_code("SALE_INSUFFICIENT_STOCK")
        .with_details(json!({
            "productName": product_name,
            "available": available,
            "requested": requested,
        })),
        CreateSaleError::PaymentsSumMismatch { sum, total } => TrpcError::new(
            TrpcCode::BadRequest,
            format!("Payments sum ({sum}) does not match sale total ({total})"),
        )
        .with_error_code("SALE_PAYMENTS_SUM_MISMATCH")
        .with_details(json!({ "sum": sum, "total": total })),
        CreateSaleError::AmountReceivedBelowTotal => TrpcError::new(
            TrpcCode::BadRequest,
            "Amount received cannot be less than the sale total for a paid sale",
        )
        .with_error_code("SALE_AMOUNT_RECEIVED_BELOW_TOTAL"),
        CreateSaleError::TenderNotPayableUnit { currency_code } => TrpcError::new(
            TrpcCode::BadRequest,
            "Payment amounts must use the currency payable unit",
        )
        .with_error_code("SALE_TENDER_NOT_PAYABLE_UNIT")
        .with_details(json!({ "currencyCode": currency_code })),
        CreateSaleError::SequentialChanged { sequential_id } => TrpcError::new(
            TrpcCode::Conflict,
            "The document sequential changed while its number was being allocated",
        )
        .with_error_code("DOCUMENT_SEQUENTIAL_CHANGED")
        .with_details(json!({ "sequentialId": sequential_id })),
        CreateSaleError::SaleNumberCollision => TrpcError::new(
            TrpcCode::Conflict,
            "The next sale number is already used; review the sale sequential",
        )
        .with_error_code("SALE_NUMBER_COLLISION"),
        CreateSaleError::InventoryValueChanged => TrpcError::new(
            TrpcCode::Conflict,
            "Inventory valuation changed concurrently; retry the sale",
        )
        .with_error_code("INVENTORY_VALUE_CHANGED"),
        CreateSaleError::InvalidInput(msg) => TrpcError::new(TrpcCode::BadRequest, msg),
        CreateSaleError::FallbackRequired => {
            TrpcError::new(TrpcCode::InternalServerError, "Fastify fallback required")
        }
        CreateSaleError::Db(err) => TrpcError::from(err),
    }
}

struct SaleBroadcastPayload {
    sale_id: String,
    sale_number: String,
    total: f64,
    site_id: String,
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.create", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }
    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before creating a sale",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED")));
    };

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::FallbackToFastify;
    };
    let parsed: CreateSaleInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(_) => return ProcedureOutcome::FallbackToFastify,
    };
    if !is_retail_fast_path_input(&parsed) {
        return ProcedureOutcome::FallbackToFastify;
    }

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let tenant_for_sse = tenant_id.clone();

    let res = tokio::task::spawn_blocking(
        move || -> (ProcedureOutcome, Option<SaleBroadcastPayload>) {
            // Decide eligibility BEFORE reserving the idempotency key so
            // Fastify fallback never collides with a processing reservation.
            let eligible =
                db.with_conn(|conn| is_retail_fast_path_eligible(conn, &tenant_id, &parsed));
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
                "sales.create",
                &raw_for_hash,
            ) {
                Ok(CriticalCommandGate::Cached(cached)) => {
                    return (replay_sale_command(&db, &tenant_id, cached), None);
                }
                Ok(CriticalCommandGate::Proceed(c)) => c,
                Err(err) => return (ProcedureOutcome::Handled(Err(err)), None),
            };

            let idem_guard = TxIdempotencyGuard {
                device_id: &cmd.device_id,
                identity: cmd.identity(),
                idempotency_key: &cmd.envelope.idempotency_key,
                operation_kind: "sales.create",
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
            };
            let sale_res = db.with_conn(|conn| {
                create_retail_sale_tx(
                    conn,
                    &tenant_id,
                    &site_id,
                    &user.id,
                    Some(&cmd.device_id),
                    Some(&cmd.envelope.operation_id),
                    Some(&idem_guard),
                    &parsed,
                )
            });

            match sale_res {
                Ok(outcome) => {
                    let record = outcome.record;
                    let mut response_val = match serde_json::to_value(&*record) {
                        Ok(v) => v,
                        Err(e) => {
                            let err = TrpcError::new(TrpcCode::InternalServerError, e.to_string());
                            // Sale & idempotency already committed atomically; never flip key to failed.
                            return (ProcedureOutcome::Handled(Err(err)), None);
                        }
                    };
                    if let Some(obj) = response_val.as_object_mut() {
                        obj.insert("change".to_string(), json!(outcome.change));
                        obj.insert("loyaltyPointsEarned".to_string(), json!(0));
                    }

                    // Best-effort operation summary update matching finalizeFreshSale.ts.
                    let summary_json = json!({
                        "saleId": record.id,
                        "saleNumber": record.sale_number,
                        "siteId": outcome.sale_site_id,
                        "cashSessionId": outcome.cash_session_id,
                        "customerId": record.customer_id,
                        "subtotal": record.subtotal,
                        "taxAmount": record.tax_amount,
                        "discountAmount": record.discount_amount,
                        "total": record.total,
                        "paymentMethod": record.payment_method,
                        "currencyCode": outcome.currency_code,
                    });
                    if let Err(err) = db.with_conn(|conn| {
                        update_operation_summary(conn, &cmd.operation_event_id, &summary_json)
                    }) {
                        tracing::warn!(
                            error = %err,
                            operation_event_id = %cmd.operation_event_id,
                            "operation summary update failed (non-blocking)"
                        );
                    }

                    let mut effects = Vec::with_capacity(
                        2 + outcome.payment_effects.len() + outcome.inventory_movement_ids.len(),
                    );
                    effects.push(JournalEffect {
                        kind: "sale_row",
                        resource_type: "sales",
                        resource_id: record.id.clone(),
                        effect_data: Some(json!({
                            "saleNumber": record.sale_number,
                            "total": record.total,
                            "paymentMethod": record.payment_method,
                            "paymentStatus": record.payment_status,
                            "status": record.status,
                        })),
                    });
                    for p in &outcome.payment_effects {
                        effects.push(JournalEffect {
                            kind: "payment_row",
                            resource_type: "sale_payments",
                            resource_id: p.id.clone(),
                            effect_data: Some(json!({
                                "method": p.method,
                                "amount": p.amount,
                            })),
                        });
                    }
                    for mv_id in &outcome.inventory_movement_ids {
                        effects.push(JournalEffect {
                            kind: "inventory_movement",
                            resource_type: "inventory_movements",
                            resource_id: mv_id.clone(),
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
                                "amount": outcome.cash_collected_amount,
                            })),
                        });
                    }
                    effects.push(JournalEffect {
                        kind: "outbox_enqueue:sync",
                        resource_type: "sync_outbox",
                        resource_id: outcome.sync_outbox_id.clone(),
                        effect_data: None,
                    });

                    finish_critical_command_ok(
                        &db,
                        &tenant_id,
                        "sales.create",
                        &cmd,
                        &response_val,
                        &effects,
                    );

                    let broadcast = SaleBroadcastPayload {
                        sale_id: record.id,
                        sale_number: record.sale_number,
                        total: record.total,
                        site_id: outcome.sale_site_id,
                    };
                    (
                        ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(response_val))),
                        Some(broadcast),
                    )
                }
                Err(CreateSaleError::FallbackRequired) => {
                    let fb_err = TrpcError::new(
                        TrpcCode::Conflict,
                        "Delegating to Fastify after concurrent setting change",
                    );
                    finish_critical_command_err(&db, &tenant_id, "sales.create", &cmd, &fb_err);
                    (ProcedureOutcome::FallbackToFastify, None)
                }
                Err(err) => {
                    let trpc_err = map_create_sale_error(err);
                    let settled =
                        settle_failed_sale_command(&db, &tenant_id, "sales.create", &cmd, trpc_err);
                    (settled, None)
                }
            }
        },
    )
    .await;

    match res {
        Ok((outcome, broadcast)) => {
            if let Some(ev) = broadcast {
                let completed_at = now_iso_utc();
                state.sse.broadcast(
                    "sales.completed",
                    &json!({
                        "saleId": ev.sale_id,
                        "saleNumber": ev.sale_number,
                        "total": ev.total,
                        "completedAt": completed_at,
                    }),
                    &tenant_for_sse,
                    Some(&ev.site_id),
                );
                state.sse.broadcast(
                    "companion.invalidated",
                    &json!({
                        "scope": "sales",
                        "changedAt": completed_at,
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

fn map_void_sale_error(err: VoidSaleError) -> TrpcError {
    match err {
        VoidSaleError::NotFound => {
            TrpcError::new(TrpcCode::NotFound, "Sale not found").with_error_code("SALE_NOT_FOUND")
        }
        VoidSaleError::AlreadyVoided => {
            TrpcError::new(TrpcCode::BadRequest, "Sale is already voided")
                .with_error_code("SALE_VOID_ALREADY_VOIDED")
        }
        VoidSaleError::RefundedForbidden => {
            TrpcError::new(TrpcCode::BadRequest, "Refunded sales cannot be voided")
                .with_error_code("SALE_VOID_REFUNDED_FORBIDDEN")
        }
        VoidSaleError::NotCompleted => {
            TrpcError::new(TrpcCode::BadRequest, "Only completed sales can be voided")
                .with_error_code("SALE_VOID_NOT_COMPLETED")
        }
        VoidSaleError::WithoutItems => TrpcError::new(
            TrpcCode::BadRequest,
            "Cannot void a sale without line items",
        )
        .with_error_code("SALE_WITHOUT_ITEMS"),
        VoidSaleError::SiteMismatch => TrpcError::new(
            TrpcCode::Conflict,
            "Cash voids for closed shifts must be processed at the original sale site",
        )
        .with_error_code("SALE_VOID_SITE_MISMATCH"),
        VoidSaleError::CashSessionRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "An open cash session is required for a cash refund",
        )
        .with_error_code("CASH_SESSION_REQUIRED"),
        VoidSaleError::CashSessionInsufficientBalance => TrpcError::new(
            TrpcCode::BadRequest,
            "Active cash session does not have enough cash balance for this refund",
        )
        .with_error_code("CASH_SESSION_INSUFFICIENT_BALANCE"),
        VoidSaleError::ReversalProductMissing { product_id } => TrpcError::new(
            TrpcCode::NotFound,
            format!("Product {product_id} was not found while voiding the sale"),
        )
        .with_error_code("SALE_REVERSAL_PRODUCT_MISSING")
        .with_details(json!({ "productId": product_id, "operation": "void" })),
        VoidSaleError::VariantParentNotSellable => TrpcError::new(
            TrpcCode::BadRequest,
            "A variant matrix parent cannot hold stock",
        )
        .with_error_code("PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
        VoidSaleError::InventoryValueChanged => TrpcError::new(
            TrpcCode::Conflict,
            "Inventory valuation changed concurrently; retry the void",
        )
        .with_error_code("INVENTORY_VALUE_CHANGED"),
        VoidSaleError::ConcurrentModification => TrpcError::new(
            TrpcCode::Conflict,
            "Sale was modified concurrently; retry the void",
        )
        .with_error_code("SALE_VOID_CONCURRENT_MODIFICATION"),
        VoidSaleError::FallbackRequired => {
            TrpcError::new(TrpcCode::InternalServerError, "Fastify fallback required")
        }
        VoidSaleError::Db(e) => TrpcError::from(e),
    }
}

struct VoidBroadcastPayload {
    sale_id: String,
    sale_number: String,
    site_id: Option<String>,
}

pub async fn void_sale(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.void", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }
    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before voiding a sale",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED")));
    };

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::FallbackToFastify;
    };
    let mut parsed: VoidSaleInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(_) => return ProcedureOutcome::FallbackToFastify,
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::FallbackToFastify;
    }
    if let Some(ref r) = parsed.reason {
        let trimmed = r.trim().to_string();
        if trimmed.chars().count() > 500 {
            return ProcedureOutcome::FallbackToFastify;
        }
        parsed.reason = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed)
        };
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();
    let tenant_for_sse = tenant_id.clone();

    let res = tokio::task::spawn_blocking(
        move || -> (ProcedureOutcome, Option<VoidBroadcastPayload>) {
            // Check fast-path eligibility BEFORE reserving the idempotency key.
            let eligible = db.with_conn(|conn| {
                is_void_fast_path_eligible(conn, &tenant_id, &user.role, &parsed)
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
                "sales.void",
                &raw_for_hash,
            ) {
                Ok(CriticalCommandGate::Cached(cached)) => {
                    return (replay_sale_command(&db, &tenant_id, cached), None);
                }
                Ok(CriticalCommandGate::Proceed(c)) => c,
                Err(err) => return (ProcedureOutcome::Handled(Err(err)), None),
            };

            let idem_guard = TxIdempotencyGuard {
                device_id: &cmd.device_id,
                identity: cmd.identity(),
                idempotency_key: &cmd.envelope.idempotency_key,
                operation_kind: "sales.void",
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
            };
            let void_res = db.with_conn(|conn| {
                void_retail_sale_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &site_id,
                    &user.id,
                    &user.role,
                    Some(&cmd.device_id),
                    Some(&cmd.envelope.operation_id),
                    Some(&idem_guard),
                    &parsed,
                )
            });

            match void_res {
                Ok(outcome) => {
                    let sale = outcome.sale;
                    let response_val = match serde_json::to_value(&*sale) {
                        Ok(v) => v,
                        Err(e) => {
                            let err = TrpcError::new(TrpcCode::InternalServerError, e.to_string());
                            // Void & idempotency already committed atomically; never flip key to failed.
                            return (ProcedureOutcome::Handled(Err(err)), None);
                        }
                    };

                    let mut effects = Vec::with_capacity(4 + outcome.inventory_movement_ids.len());
                    effects.push(JournalEffect {
                        kind: "sale_row",
                        resource_type: "sales",
                        resource_id: sale.id.clone(),
                        effect_data: Some(json!({
                            "saleNumber": sale.sale_number,
                            "status": "voided",
                            "reversedCashSessionId": outcome.reversed_cash_session_id,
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
                    if let Some(ref cm_id) = outcome.cash_movement_id {
                        effects.push(JournalEffect {
                            kind: "cash_movement",
                            resource_type: "cash_movements",
                            resource_id: cm_id.clone(),
                            effect_data: Some(json!({
                                "sessionId": outcome.reversed_cash_session_id,
                                "amount": outcome.refund_cash_amount,
                            })),
                        });
                    }
                    effects.push(JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: outcome.audit_log_id.clone(),
                        effect_data: Some(json!({ "action": "sale.void" })),
                    });
                    effects.push(JournalEffect {
                        kind: "outbox_enqueue:sync",
                        resource_type: "sync_outbox",
                        resource_id: outcome.sync_outbox_id.clone(),
                        effect_data: None,
                    });

                    finish_critical_command_ok(
                        &db,
                        &tenant_id,
                        "sales.void",
                        &cmd,
                        &response_val,
                        &effects,
                    );

                    let broadcast = VoidBroadcastPayload {
                        sale_id: sale.id,
                        sale_number: sale.sale_number,
                        site_id: outcome.sale_site_id,
                    };
                    (
                        ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(response_val))),
                        Some(broadcast),
                    )
                }
                Err(VoidSaleError::FallbackRequired) => {
                    abort_critical_command_for_fallback(&db, &tenant_id, "sales.void", &cmd);
                    (ProcedureOutcome::FallbackToFastify, None)
                }
                Err(err) => {
                    let trpc_err = map_void_sale_error(err);
                    let settled =
                        settle_failed_sale_command(&db, &tenant_id, "sales.void", &cmd, trpc_err);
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
                        "reason": "voided",
                        "retractedAt": retracted_at,
                    }),
                    &tenant_for_sse,
                    ev.site_id.as_deref(),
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

// ============================================================================
// sales.{listDrafts,electronicInvoiceAvailability,update}
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListDraftsInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    site_id: Option<String>,
    search: Option<String>,
}

pub async fn sales_list_drafts(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListDraftsInput = match raw_input {
        None | Some(Value::Null) => RawListDraftsInput {
            page: 1,
            per_page: 50,
            site_id: None,
            search: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sales.listDrafts input: {err}"),
                )));
            }
        },
    };
    if parsed.page < 1 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "page must be at least 1",
        )
        .with_zod_field_error("page", "page must be at least 1")));
    }
    if !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "perPage must be between 1 and 200",
        )
        .with_zod_field_error("perPage", "perPage must be between 1 and 200")));
    }

    let search = parsed
        .search
        .map(|raw| raw.trim().to_string())
        .filter(|text| !text.is_empty());
    if search
        .as_deref()
        .is_some_and(|text| text.encode_utf16().count() > 120)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "search must be at most 120 characters",
        )
        .with_zod_field_error("search", "search must be at most 120 characters")));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.listDrafts", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let site_filter = parsed.site_id;
    let page = parsed.page;
    let per_page = parsed.per_page;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sf) = site_filter
                && !ensure_tenant_site(conn, &tenant_id, sf)?
            {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(list_sale_drafts(
                conn,
                &tenant_id,
                &user.id,
                &user.role,
                paired_site_id.as_deref(),
                site_filter.as_deref(),
                search.as_deref(),
                page,
                per_page,
            )?)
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

pub async fn sales_electronic_invoice_availability(
    state: &AppState,
    ctx: &RequestContext,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "sales.electronicInvoiceAvailability", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }
    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "available": false,
            "identificationTypes": [],
        }))));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let out = db.with_conn(|conn| -> Result<bool, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(is_electronic_invoice_fast_unavailable(conn, &tenant_id)?)
        });
        match out {
            Ok(true) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                "available": false,
                "identificationTypes": [],
            })))),
            Ok(false) => ProcedureOutcome::FallbackToFastify,
            Err(err) => ProcedureOutcome::Handled(Err(err)),
        }
    })
    .await;

    match res {
        Ok(inner) => inner,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn sales_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.update", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let Some(raw_val) = raw_input else {
        return ProcedureOutcome::FallbackToFastify;
    };
    let parsed: UpdateSaleInput = match serde_json::from_value(raw_val) {
        Ok(i) => i,
        Err(_) => return ProcedureOutcome::FallbackToFastify,
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::FallbackToFastify;
    }
    if let Some(ref m) = parsed.payment_method
        && !matches!(
            m.as_str(),
            "cash" | "card" | "transfer" | "credit" | "loyalty" | "store_credit" | "other"
        )
    {
        return ProcedureOutcome::FallbackToFastify;
    }
    if let Some(ref ps) = parsed.payment_status
        && !matches!(ps.as_str(), "pending" | "paid" | "partial")
    {
        return ProcedureOutcome::FallbackToFastify;
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let updated = db
            .with_conn(|conn| update_sale_tx(conn, &tenant_id, &parsed))
            .map_err(|err| match err {
                UpdateSaleError::NotFound => TrpcError::new(TrpcCode::NotFound, "Sale not found")
                    .with_error_code("SALE_NOT_FOUND"),
                UpdateSaleError::VoidedForbidden => {
                    TrpcError::new(TrpcCode::BadRequest, "Cannot update a voided sale")
                        .with_error_code("SALE_UPDATE_VOIDED_FORBIDDEN")
                }
                UpdateSaleError::PaymentStatusReturnManaged => TrpcError::new(
                    TrpcCode::BadRequest,
                    "Refund payment status can only be derived from recorded returns",
                )
                .with_error_code("SALE_PAYMENT_STATUS_RETURN_MANAGED"),
                UpdateSaleError::Db(e) => TrpcError::from(e),
            })?;
        let val = serde_json::to_value(updated)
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
// sales.quotePromotions
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawQuoteTaxComponent {
    vat_rate_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawQuoteFreshItem {
    product_id: String,
    unit_id: String,
    quantity: f64,
    unit_price: f64,
    #[serde(default)]
    discount: f64,
    #[serde(default)]
    tax_rate: Option<f64>,
    #[serde(default)]
    tax_components: Option<Vec<RawQuoteTaxComponent>>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    serial_ids: Option<Vec<String>>,
    #[serde(default)]
    source_quotation_item_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawQuoteFreshInput {
    #[allow(dead_code)]
    mode: String,
    #[serde(default)]
    customer_id: Option<String>,
    #[serde(default)]
    price_tier: Option<i64>,
    items: Vec<RawQuoteFreshItem>,
    #[serde(default)]
    discount_amount: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawQuoteFromDraftInput {
    #[allow(dead_code)]
    mode: String,
    sale_id: String,
    #[serde(default, deserialize_with = "deserialize_tri_customer_id")]
    customer_id: Option<Option<String>>,
}

enum RawQuotePromotionsInput {
    Fresh(RawQuoteFreshInput),
    FromDraft(RawQuoteFromDraftInput),
}

fn deserialize_tri_customer_id<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn map_quote_err(err: PromotionQuoteError) -> TrpcError {
    match err {
        PromotionQuoteError::BadRequest {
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
        PromotionQuoteError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        PromotionQuoteError::Conflict {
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
        PromotionQuoteError::Cart(e) => map_create_sale_error(e),
        PromotionQuoteError::Db(e) => TrpcError::from(e),
    }
}

pub async fn quote_promotions(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.quotePromotions", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }
    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before quoting a sale",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED")));
    };
    let parsed: RawQuotePromotionsInput = match raw_input {
        Some(v) => match v.get("mode").and_then(Value::as_str) {
            Some("fresh") => match serde_json::from_value::<RawQuoteFreshInput>(v) {
                Ok(i) => RawQuotePromotionsInput::Fresh(i),
                Err(err) => {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        format!("Invalid sales.quotePromotions input: {err}"),
                    )));
                }
            },
            Some("fromDraft") => match serde_json::from_value::<RawQuoteFromDraftInput>(v) {
                Ok(i) => RawQuotePromotionsInput::FromDraft(i),
                Err(err) => {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        format!("Invalid sales.quotePromotions input: {err}"),
                    )));
                }
            },
            _ => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid sales.quotePromotions mode: expected \"fresh\" or \"fromDraft\"",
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

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let quote = match parsed {
            RawQuotePromotionsInput::Fresh(RawQuoteFreshInput {
                mode: _,
                customer_id,
                price_tier,
                items,
                discount_amount,
            }) => {
                if items.is_empty() || items.len() > 200 {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "items must contain between 1 and 200 entries",
                    ));
                }
                if let Some(ref cid) = customer_id
                    && cid.is_empty()
                {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "customerId must not be empty",
                    ));
                }
                if !discount_amount.is_finite() || discount_amount < 0.0 {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "discountAmount must be non-negative",
                    ));
                }
                if let Some(t) = price_tier
                    && !(1..=3).contains(&t)
                {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "priceTier must be 1, 2, or 3",
                    ));
                }
                let mut mapped_items = Vec::with_capacity(items.len());
                for it in items {
                    if it.product_id.is_empty() {
                        return Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Product ID is required",
                        ));
                    }
                    if it.unit_id.is_empty() {
                        return Err(TrpcError::new(TrpcCode::BadRequest, "Unit ID is required"));
                    }
                    if !it.quantity.is_finite() || it.quantity <= 0.0 {
                        return Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Quantity must be greater than zero",
                        ));
                    }
                    if !it.unit_price.is_finite() || it.unit_price < 0.0 {
                        return Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Unit price must be non-negative",
                        ));
                    }
                    if !it.discount.is_finite() || !(0.0..=100.0).contains(&it.discount) {
                        return Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "discount must be between 0 and 100",
                        ));
                    }
                    if let Some(rate) = it.tax_rate
                        && (!rate.is_finite() || !(0.0..=400.0).contains(&rate))
                    {
                        return Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "taxRate must be between 0 and 400",
                        ));
                    }
                    let tax_components = if let Some(tcs) = it.tax_components {
                        if tcs.is_empty() || tcs.len() > 4 {
                            return Err(TrpcError::new(
                                TrpcCode::BadRequest,
                                "taxComponents must contain between 1 and 4 entries",
                            ));
                        }
                        let mut seen = std::collections::HashSet::new();
                        let mut ids = Vec::with_capacity(tcs.len());
                        for tc in tcs {
                            if tc.vat_rate_id.is_empty() || !seen.insert(tc.vat_rate_id.clone()) {
                                return Err(TrpcError::new(
                                    TrpcCode::BadRequest,
                                    "Tax components must be unique and non-empty",
                                ));
                            }
                            ids.push(tc.vat_rate_id);
                        }
                        Some(ids)
                    } else {
                        None
                    };
                    if let Some(ref note) = it.notes
                        && note.trim().chars().count() > 280
                    {
                        return Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Line note must be at most 280 characters",
                        ));
                    }
                    if let Some(ref serials) = it.serial_ids
                        && (serials.len() > 100 || serials.iter().any(|s| s.is_empty()))
                    {
                        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid serialIds"));
                    }
                    if let Some(ref qid) = it.source_quotation_item_id
                        && qid.is_empty()
                    {
                        return Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "sourceQuotationItemId must not be empty",
                        ));
                    }
                    mapped_items.push(QuoteFreshItemInput {
                        product_id: it.product_id,
                        unit_id: it.unit_id,
                        quantity: it.quantity,
                        unit_price: it.unit_price,
                        discount: it.discount,
                        tax_rate: it.tax_rate,
                        tax_components,
                        serial_ids: it.serial_ids.unwrap_or_default(),
                    });
                }
                db.with_conn(|conn| {
                    quote_fresh_sale_promotions(
                        conn,
                        &QuoteFreshArgs {
                            tenant_id: &tenant_id,
                            site_id: &site_id,
                            customer_id: customer_id.as_deref(),
                            price_tier,
                            items: &mapped_items,
                            discount_amount,
                        },
                    )
                })
                .map_err(map_quote_err)?
            }
            RawQuotePromotionsInput::FromDraft(RawQuoteFromDraftInput {
                mode: _,
                sale_id,
                customer_id,
            }) => {
                if sale_id.is_empty() {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "saleId is required"));
                }
                if let Some(Some(ref cid)) = customer_id
                    && cid.is_empty()
                {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "customerId must not be empty",
                    ));
                }
                let cust_ref = customer_id.as_ref().map(|opt| opt.as_deref());
                db.with_conn(|conn| {
                    quote_draft_sale_promotions(
                        conn,
                        &QuoteDraftArgs {
                            tenant_id: &tenant_id,
                            site_id: &site_id,
                            sale_id: &sale_id,
                            customer_id: cust_ref,
                        },
                    )
                })
                .map_err(map_quote_err)?
            }
        };
        let val = serde_json::to_value(quote)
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
