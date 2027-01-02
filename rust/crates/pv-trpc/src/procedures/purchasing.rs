//! Purchasing and order procedures:
//! - `purchases.{list,getById,create,createFromOrder,returnPurchase,void}`
//! - `orders.{list,getById,create,submitDraft,void}`

use pv_db::idempotency::mark_operation_completed;
use pv_db::inventory_lots::is_valid_iso_date_field;
use pv_db::js_string_len;
use pv_db::purchase_documents::{
    PURCHASE_DOCUMENT_MAX_BYTES, PurchaseDocumentError, attach_purchase_document_tx,
    decode_and_verify_purchase_document, get_purchase_document, set_purchase_document_tx,
};
use pv_db::purchasing::{
    ListOrdersInput, ListPurchasesInput, get_order_record, get_purchase_record, list_orders,
    list_purchases,
};
use pv_db::purchasing_write::{
    CreateOrderArgs, CreateOrderItemInput, CreatePurchaseArgs, CreatePurchaseFromOrderArgs,
    CreatePurchaseItemInput, OrderTransitionArgs, PurchaseLotReceiptInput, PurchasingWriteError,
    ReceiveOrderLineInput, ReturnPurchaseArgs, ReturnPurchaseLineInput,
    ReturnPurchaseLotAllocationInput, VoidPurchaseArgs, create_order_tx,
    create_purchase_from_order_tx, create_purchase_tx, return_purchase_tx, submit_order_draft_tx,
    void_order_tx, void_purchase_tx,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{CriticalCommandGate, begin_critical_command, finish_critical_command_err};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

fn map_purchasing_write_err(err: PurchasingWriteError) -> TrpcError {
    match err {
        PurchasingWriteError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        PurchasingWriteError::NotFoundWithCode {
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
        PurchasingWriteError::BadRequest {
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
        PurchasingWriteError::Forbidden {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::Forbidden, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        PurchasingWriteError::Conflict {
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
        PurchasingWriteError::PreconditionFailed {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code),
        PurchasingWriteError::Db(e) => TrpcError::from(e),
    }
}

fn validate_optional_purchase_doc(
    document_type: Option<&str>,
    document_number: Option<String>,
) -> Result<(Option<String>, Option<String>), TrpcError> {
    let doc_type = match document_type {
        None => None,
        Some(dt) if matches!(dt, "invoice" | "remision" | "other") => Some(dt.to_string()),
        Some(_) => {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid purchase document type")
                    .with_zod_field_error("documentType", "Invalid purchase document type"),
            );
        }
    };
    let doc_number = match document_number {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Document number cannot be empty when provided",
                )
                .with_zod_field_error(
                    "documentNumber",
                    "Document number cannot be empty when provided",
                ));
            }
            if trimmed.chars().count() > 120 {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Document number must be at most 120 characters",
                )
                .with_zod_field_error(
                    "documentNumber",
                    "Document number must be at most 120 characters",
                ));
            }
            Some(trimmed)
        }
    };
    Ok((doc_type, doc_number))
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
struct RawIdInput {
    id: String,
}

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

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

// ============================================================================
// purchases.{list,getById}
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListPurchasesInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    provider_id: Option<String>,
    status: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
}

pub async fn purchases_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListPurchasesInput = match raw_input {
        None | Some(Value::Null) => RawListPurchasesInput {
            page: 1,
            per_page: 50,
            provider_id: None,
            status: None,
            from_date: None,
            to_date: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid purchases.list input: {err}"),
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
    if let Some(ref st) = parsed.status
        && !matches!(
            st.as_str(),
            "draft" | "completed" | "partial_returned" | "returned" | "voided"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid purchase status",
        )
        .with_zod_field_error("status", "Invalid purchase status")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListPurchasesInput {
        page: parsed.page,
        per_page: parsed.per_page,
        provider_id: parsed.provider_id,
        status: parsed.status,
        from_date: parsed.from_date,
        to_date: parsed.to_date,
    };
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_purchases(conn, &tenant_id, paired_site_id.as_deref(), &input)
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

pub async fn purchases_get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid purchases.getById input: {err}"),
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

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.getById") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let record = db
            .with_conn(|conn| get_purchase_record(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Purchase not found"))?;
        if let Some(ref psid) = paired_site_id
            && record.site_id != *psid
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "This terminal is paired to a different site and cannot operate on the requested site",
            )
            .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
        }
        let val = serde_json::to_value(record)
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
// orders.{list,getById}
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListOrdersInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    provider_id: Option<String>,
    status: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
}

pub async fn orders_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListOrdersInput = match raw_input {
        None | Some(Value::Null) => RawListOrdersInput {
            page: 1,
            per_page: 50,
            provider_id: None,
            status: None,
            from_date: None,
            to_date: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid orders.list input: {err}"),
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
    if let Some(ref st) = parsed.status
        && !matches!(
            st.as_str(),
            "draft" | "submitted" | "partial_received" | "received" | "voided"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid order status",
        )
        .with_zod_field_error("status", "Invalid order status")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "orders.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListOrdersInput {
        page: parsed.page,
        per_page: parsed.per_page,
        provider_id: parsed.provider_id,
        status: parsed.status,
        from_date: parsed.from_date,
        to_date: parsed.to_date,
    };
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out =
            db.with_conn(|conn| list_orders(conn, &tenant_id, paired_site_id.as_deref(), &input))?;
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

pub async fn orders_get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid orders.getById input: {err}"),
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

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "orders.getById") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let record = db
            .with_conn(|conn| get_order_record(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Order not found"))?;
        if let Some(ref psid) = paired_site_id
            && record.site_id != *psid
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "This terminal is paired to a different site and cannot operate on the requested site",
            )
            .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
        }
        let val = serde_json::to_value(record)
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
// orders.create (critical command)
// ============================================================================

fn default_order_status() -> String {
    "submitted".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawOrderItemInput {
    product_id: String,
    unit_id: String,
    quantity: f64,
    cost_per_unit: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateOrderInput {
    provider_id: String,
    items: Vec<RawOrderItemInput>,
    notes: Option<String>,
    #[serde(default = "default_order_status")]
    status: String,
}

pub async fn orders_create(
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
    let parsed: RawCreateOrderInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid orders.create input: {err}"),
            )));
        }
    };
    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Provider is required",
        )
        .with_zod_field_error("providerId", "Provider is required")));
    }
    if parsed.items.is_empty() || parsed.items.len() > 1000 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At least one item is required",
        )
        .with_zod_field_error("items", "At least one item is required")));
    }
    if !matches!(parsed.status.as_str(), "draft" | "submitted") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid order status",
        )
        .with_zod_field_error("status", "Invalid order status")));
    }
    if let Some(ref notes) = parsed.notes
        && notes.chars().count() > 2000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Notes must be at most 2000 characters",
        )
        .with_zod_field_error("notes", "Notes must be at most 2000 characters")));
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
        if item.unit_id.is_empty() {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Unit ID is required",
            )
            .with_zod_field_error("unitId", "Unit ID is required")));
        }
        if !item.quantity.is_finite() || item.quantity <= 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Quantity must be greater than zero",
            )
            .with_zod_field_error("quantity", "Quantity must be greater than zero")));
        }
        if !item.cost_per_unit.is_finite() || item.cost_per_unit < 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Cost per unit must be non-negative",
            )
            .with_zod_field_error("costPerUnit", "Cost per unit must be non-negative")));
        }
        items.push(CreateOrderItemInput {
            product_id: item.product_id,
            unit_id: item.unit_id,
            quantity: item.quantity,
            cost_per_unit: item.cost_per_unit,
        });
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "orders.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let provider_id = parsed.provider_id;
    let status = parsed.status;
    let notes = parsed.notes;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "orders.create",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                create_order_tx(
                    conn,
                    &CreateOrderArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        request_site_id: ctx_clone.site_id.as_deref(),
                        paired_site_id: ctx_clone.paired_site_id.as_deref(),
                        provider_id: &provider_id,
                        status: &status,
                        notes: notes.as_deref(),
                        items: &items,
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_purchasing_write_err);

        match tx_res {
            Ok(created) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                let val = serde_json::to_value(created)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "orders.create", &cmd, &err);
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

// ============================================================================
// orders.submitDraft (critical command)
// ============================================================================

pub async fn orders_submit_draft(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )
            .with_zod_field_error("id", "ID is required")));
        }
    };
    let parsed: RawIdInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid orders.submitDraft input: {err}"),
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "orders.submitDraft") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let order_id = parsed.id;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "orders.submitDraft",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                submit_order_draft_tx(
                    conn,
                    &OrderTransitionArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        user_role: &user.role,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        paired_site_id: ctx_clone.paired_site_id.as_deref(),
                        order_id: &order_id,
                        reason: None,
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_purchasing_write_err);

        match tx_res {
            Ok(updated) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                let val = serde_json::to_value(updated)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "orders.submitDraft", &cmd, &err);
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

// ============================================================================
// orders.void (critical command)
// ============================================================================

#[derive(Debug, Deserialize)]
struct RawVoidOrderInput {
    id: String,
    reason: Option<String>,
}

pub async fn orders_void(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )
            .with_zod_field_error("id", "ID is required")));
        }
    };
    let parsed: RawVoidOrderInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid orders.void input: {err}"),
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }
    if let Some(ref reason) = parsed.reason
        && reason.chars().count() > 2000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Reason must be at most 2000 characters",
        )
        .with_zod_field_error("reason", "Reason must be at most 2000 characters")));
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "orders.void") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let order_id = parsed.id;
    let reason = parsed.reason;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "orders.void",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                void_order_tx(
                    conn,
                    &OrderTransitionArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        user_role: &user.role,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        paired_site_id: ctx_clone.paired_site_id.as_deref(),
                        order_id: &order_id,
                        reason: reason.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_purchasing_write_err);

        match tx_res {
            Ok(updated) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                let val = serde_json::to_value(updated)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "orders.void", &cmd, &err);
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

// ============================================================================
// Shared lot/serial input parsing for purchases
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPurchaseLotReceiptInput {
    lot_number: String,
    expires_at: Option<String>,
    base_quantity: f64,
    notes: Option<String>,
}

fn validate_lot_receipts_input(
    raw: Option<Vec<RawPurchaseLotReceiptInput>>,
) -> Result<Vec<PurchaseLotReceiptInput>, TrpcError> {
    let Some(list) = raw else {
        return Ok(Vec::new());
    };
    if list.is_empty() || list.len() > 50 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "lotReceipts must contain between 1 and 50 entries",
        )
        .with_zod_field_error(
            "lotReceipts",
            "lotReceipts must contain between 1 and 50 entries",
        ));
    }
    let mut out = Vec::with_capacity(list.len());
    for entry in list {
        let lot_number = entry.lot_number.trim().to_string();
        if lot_number.is_empty() {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Lot number is required")
                    .with_zod_field_error("lotNumber", "Lot number is required"),
            );
        }
        if js_string_len(&lot_number) > 120 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Lot number must be at most 120 characters",
            )
            .with_zod_field_error("lotNumber", "Lot number must be at most 120 characters"));
        }
        let expires_at = match entry.expires_at {
            None => None,
            Some(raw_exp) => {
                let trimmed = raw_exp.trim().to_string();
                if trimmed.is_empty() || !is_valid_iso_date_field(&trimmed) {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Expiry must be a valid date",
                    )
                    .with_zod_field_error("expiresAt", "Expiry must be a valid date"));
                }
                Some(trimmed)
            }
        };
        if !entry.base_quantity.is_finite() || entry.base_quantity <= 0.0 {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Lot quantity must be greater than zero",
            )
            .with_zod_field_error("baseQuantity", "Lot quantity must be greater than zero"));
        }
        let notes = match entry.notes {
            None => None,
            Some(raw_n) => {
                let trimmed = raw_n.trim().to_string();
                if js_string_len(&trimmed) > 500 {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Notes must be at most 500 characters",
                    )
                    .with_zod_field_error("notes", "Notes must be at most 500 characters"));
                }
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed)
                }
            }
        };
        out.push(PurchaseLotReceiptInput {
            lot_number,
            expires_at,
            base_quantity: entry.base_quantity,
            notes,
        });
    }
    Ok(out)
}

fn validate_serial_numbers_input(raw: Option<Vec<String>>) -> Result<Vec<String>, TrpcError> {
    let Some(list) = raw else {
        return Ok(Vec::new());
    };
    if list.len() > 500 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At most 500 serial numbers can be supplied per line",
        )
        .with_zod_field_error(
            "serialNumbers",
            "At most 500 serial numbers can be supplied per line",
        ));
    }
    let mut out = Vec::with_capacity(list.len());
    for s in list {
        let trimmed = s.trim().to_string();
        if trimmed.is_empty() {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Serial number cannot be empty")
                    .with_zod_field_error("serialNumbers", "Serial number cannot be empty"),
            );
        }
        out.push(trimmed);
    }
    Ok(out)
}

// ============================================================================
// purchases.create (critical command)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreatePurchaseItemInput {
    product_id: String,
    unit_id: String,
    quantity: f64,
    cost_per_unit: f64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    serial_numbers: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lot_receipts: Option<Vec<RawPurchaseLotReceiptInput>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreatePurchaseInput {
    provider_id: String,
    items: Vec<RawCreatePurchaseItemInput>,
    notes: Option<String>,
    document_type: Option<String>,
    document_number: Option<String>,
}

pub async fn purchases_create(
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
    let parsed: RawCreatePurchaseInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid purchases.create input: {err}"),
            )));
        }
    };

    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Provider is required",
        )
        .with_zod_field_error("providerId", "Provider is required")));
    }
    if parsed.items.is_empty() || parsed.items.len() > 1000 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At least one item is required",
        )
        .with_zod_field_error("items", "At least one item is required")));
    }
    if let Some(ref notes) = parsed.notes
        && notes.chars().count() > 2000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Notes must be at most 2000 characters",
        )
        .with_zod_field_error("notes", "Notes must be at most 2000 characters")));
    }
    let (doc_type, doc_number) = match validate_optional_purchase_doc(
        parsed.document_type.as_deref(),
        parsed.document_number,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let mut items = Vec::with_capacity(parsed.items.len());
    for item in parsed.items {
        if item.product_id.is_empty() {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Product ID is required",
            )
            .with_zod_field_error("productId", "Product ID is required")));
        }
        if item.unit_id.is_empty() {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Unit ID is required",
            )
            .with_zod_field_error("unitId", "Unit ID is required")));
        }
        if !item.quantity.is_finite() || item.quantity <= 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Quantity must be greater than zero",
            )
            .with_zod_field_error("quantity", "Quantity must be greater than zero")));
        }
        if !item.cost_per_unit.is_finite() || item.cost_per_unit < 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Cost per unit must be non-negative",
            )
            .with_zod_field_error("costPerUnit", "Cost per unit must be non-negative")));
        }
        let serial_numbers = match validate_serial_numbers_input(item.serial_numbers) {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
        let lot_receipts = match validate_lot_receipts_input(item.lot_receipts) {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
        items.push(CreatePurchaseItemInput {
            product_id: item.product_id,
            unit_id: item.unit_id,
            quantity: item.quantity,
            cost_per_unit: item.cost_per_unit,
            serial_numbers,
            lot_receipts,
        });
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let provider_id = parsed.provider_id;
    let notes = parsed.notes;

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "purchases.create",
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
                create_purchase_tx(
                    conn,
                    &CreatePurchaseArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        request_site_id: ctx_clone.site_id.as_deref(),
                        paired_site_id: ctx_clone.paired_site_id.as_deref(),
                        provider_id: &provider_id,
                        notes: notes.as_deref(),
                        document_type: doc_type.as_deref(),
                        document_number: doc_number.as_deref(),
                        items: &items,
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_purchasing_write_err);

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
                finish_critical_command_err(&db, &tenant_id, "purchases.create", &cmd, &err);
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
// purchases.createFromOrder (critical command)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReceiveOrderItemInput {
    order_item_id: String,
    quantity: f64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    serial_numbers: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lot_receipts: Option<Vec<RawPurchaseLotReceiptInput>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreatePurchaseFromOrderInput {
    order_id: String,
    items: Option<Vec<RawReceiveOrderItemInput>>,
    notes: Option<String>,
    document_type: Option<String>,
    document_number: Option<String>,
}

pub async fn purchases_create_from_order(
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
    let parsed: RawCreatePurchaseFromOrderInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid purchases.createFromOrder input: {err}"),
            )));
        }
    };

    if parsed.order_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Order is required",
        )
        .with_zod_field_error("orderId", "Order is required")));
    }
    if let Some(ref notes) = parsed.notes
        && notes.chars().count() > 2000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Notes must be at most 2000 characters",
        )
        .with_zod_field_error("notes", "Notes must be at most 2000 characters")));
    }
    let (doc_type, doc_number) = match validate_optional_purchase_doc(
        parsed.document_type.as_deref(),
        parsed.document_number,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let items: Option<Vec<ReceiveOrderLineInput>> = match parsed.items {
        None => None,
        Some(raw_items) => {
            if raw_items.is_empty() || raw_items.len() > 1000 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "At least one received item is required",
                )
                .with_zod_field_error("items", "At least one received item is required")));
            }
            let mut mapped = Vec::with_capacity(raw_items.len());
            for item in raw_items {
                if item.order_item_id.is_empty() {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Order item ID is required",
                    )
                    .with_zod_field_error("orderItemId", "Order item ID is required")));
                }
                if !item.quantity.is_finite() || item.quantity <= 0.0 {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Quantity must be greater than zero",
                    )
                    .with_zod_field_error("quantity", "Quantity must be greater than zero")));
                }
                let serial_numbers = match validate_serial_numbers_input(item.serial_numbers) {
                    Ok(v) => v,
                    Err(err) => return ProcedureOutcome::Handled(Err(err)),
                };
                let lot_receipts = match validate_lot_receipts_input(item.lot_receipts) {
                    Ok(v) => v,
                    Err(err) => return ProcedureOutcome::Handled(Err(err)),
                };
                mapped.push(ReceiveOrderLineInput {
                    order_item_id: item.order_item_id,
                    quantity: item.quantity,
                    serial_numbers,
                    lot_receipts,
                });
            }
            Some(mapped)
        }
    };

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.createFromOrder")
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let order_id = parsed.order_id;
    let notes = parsed.notes;

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "purchases.createFromOrder",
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
                create_purchase_from_order_tx(
                    conn,
                    &CreatePurchaseFromOrderArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        paired_site_id: ctx_clone.paired_site_id.as_deref(),
                        order_id: &order_id,
                        items: items.as_deref(),
                        notes: notes.as_deref(),
                        document_type: doc_type.as_deref(),
                        document_number: doc_number.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_purchasing_write_err);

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
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "purchases.createFromOrder",
                    &cmd,
                    &err,
                );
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
// purchases.returnPurchase (critical command)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReturnPurchaseLotAllocationInput {
    purchase_item_lot_id: String,
    base_quantity: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReturnPurchaseItemInput {
    purchase_item_id: String,
    quantity: f64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    serial_ids: Option<Vec<String>>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lot_allocations: Option<Vec<RawReturnPurchaseLotAllocationInput>>,
}

#[derive(Debug, Deserialize)]
struct RawReturnPurchaseInput {
    id: String,
    items: Vec<RawReturnPurchaseItemInput>,
    reason: Option<String>,
}

pub async fn purchases_return_purchase(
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
    let parsed: RawReturnPurchaseInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid purchases.returnPurchase input: {err}"),
            )));
        }
    };

    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }
    if parsed.items.is_empty() || parsed.items.len() > 1000 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At least one return item is required",
        )
        .with_zod_field_error("items", "At least one return item is required")));
    }
    if let Some(ref reason) = parsed.reason
        && reason.chars().count() > 2000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Reason must be at most 2000 characters",
        )
        .with_zod_field_error("reason", "Reason must be at most 2000 characters")));
    }
    let mut items = Vec::with_capacity(parsed.items.len());
    for item in parsed.items {
        if item.purchase_item_id.is_empty() {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Purchase item ID is required",
            )
            .with_zod_field_error("purchaseItemId", "Purchase item ID is required")));
        }
        if !item.quantity.is_finite() || item.quantity <= 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Return quantity must be greater than zero",
            )
            .with_zod_field_error("quantity", "Return quantity must be greater than zero")));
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
                if list.is_empty() || list.len() > 50 {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "lotAllocations must contain between 1 and 50 entries",
                    )
                    .with_zod_field_error(
                        "lotAllocations",
                        "lotAllocations must contain between 1 and 50 entries",
                    )));
                }
                let mut allocs = Vec::with_capacity(list.len());
                for a in list {
                    if a.purchase_item_lot_id.is_empty() {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Purchase item lot ID is required",
                        )
                        .with_zod_field_error(
                            "purchaseItemLotId",
                            "Purchase item lot ID is required",
                        )));
                    }
                    if !a.base_quantity.is_finite() || a.base_quantity <= 0.0 {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Base quantity must be greater than zero",
                        )
                        .with_zod_field_error(
                            "baseQuantity",
                            "Base quantity must be greater than zero",
                        )));
                    }
                    allocs.push(ReturnPurchaseLotAllocationInput {
                        purchase_item_lot_id: a.purchase_item_lot_id,
                        base_quantity: a.base_quantity,
                    });
                }
                allocs
            }
        };
        items.push(ReturnPurchaseLineInput {
            purchase_item_id: item.purchase_item_id,
            quantity: item.quantity,
            serial_ids,
            lot_allocations,
        });
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.returnPurchase") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let purchase_id = parsed.id;
    let reason = parsed.reason;

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "purchases.returnPurchase",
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
                return_purchase_tx(
                    conn,
                    &ReturnPurchaseArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        purchase_id: &purchase_id,
                        items: &items,
                        reason: reason.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_purchasing_write_err);

        match tx_res {
            Ok(updated) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                match serde_json::to_value(updated) {
                    Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
                    Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::InternalServerError,
                        e.to_string(),
                    ))),
                }
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "purchases.returnPurchase",
                    &cmd,
                    &err,
                );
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
// purchases.void (admin critical command)
// ============================================================================

#[derive(Debug, Deserialize)]
struct RawVoidPurchaseInput {
    id: String,
    reason: Option<String>,
}

pub async fn purchases_void(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )
            .with_zod_field_error("id", "ID is required")));
        }
    };
    let parsed: RawVoidPurchaseInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid purchases.void input: {err}"),
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }
    if let Some(ref reason) = parsed.reason
        && reason.chars().count() > 2000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Reason must be at most 2000 characters",
        )
        .with_zod_field_error("reason", "Reason must be at most 2000 characters")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "purchases.void") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let purchase_id = parsed.id;
    let reason = parsed.reason;

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "purchases.void",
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
                void_purchase_tx(
                    conn,
                    &VoidPurchaseArgs {
                        tenant_id: &tenant_id,
                        user_id: &user.id,
                        device_id: &cmd.device_id,
                        operation_id: &cmd.envelope.operation_id,
                        idempotency_key: &cmd.envelope.idempotency_key,
                        reservation_id: &cmd.reservation_id,
                        request_hash: &cmd.request_hash,
                        identity: cmd.identity(),
                        purchase_id: &purchase_id,
                        reason: reason.as_deref(),
                    },
                    anchor.as_ref(),
                )
            })
            .map_err(map_purchasing_write_err);

        match tx_res {
            Ok(updated) => {
                let _ = db.with_conn(|conn| {
                    mark_operation_completed(conn, &cmd.operation_event_id, "succeeded")
                });
                match serde_json::to_value(updated) {
                    Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
                    Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::InternalServerError,
                        e.to_string(),
                    ))),
                }
            }
            Err(err) => {
                finish_critical_command_err(&db, &tenant_id, "purchases.void", &cmd, &err);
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

fn map_purchase_doc_err(err: PurchaseDocumentError) -> TrpcError {
    match err {
        PurchaseDocumentError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        PurchaseDocumentError::BadRequest(msg) => TrpcError::new(TrpcCode::BadRequest, msg),
        PurchaseDocumentError::Conflict(msg) => TrpcError::new(TrpcCode::Conflict, msg),
        PurchaseDocumentError::IntegrityFailed(msg) => {
            TrpcError::new(TrpcCode::InternalServerError, msg)
        }
        PurchaseDocumentError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetPurchaseDocumentInput {
    purchase_id: String,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    document_type: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    document_number: Option<String>,
}

pub async fn purchases_set_document(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.setDocument") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: SetPurchaseDocumentInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid setDocument input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Purchase ID is required",
            )
            .with_zod_field_error("purchaseId", "Purchase ID is required")));
        }
    };
    if parsed.purchase_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Purchase ID is required",
        )
        .with_zod_field_error("purchaseId", "Purchase ID is required")));
    }
    let (doc_type, doc_number) = match validate_optional_purchase_doc(
        parsed.document_type.as_deref(),
        parsed.document_number,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                set_purchase_document_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    &parsed.purchase_id,
                    doc_type.as_deref(),
                    doc_number.as_deref(),
                )
            })
            .map_err(map_purchase_doc_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttachPurchaseDocumentInput {
    purchase_id: String,
    #[serde(
        default,
        deserialize_with = "crate::procedures::deserialize_non_null_option"
    )]
    file_name: Option<String>,
    mime_type: String,
    document_base64: String,
}

pub async fn purchases_attach_document(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.attachDocument") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: AttachPurchaseDocumentInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid attachDocument input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "attachDocument input is required",
            )));
        }
    };
    if parsed.purchase_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Purchase ID is required",
        )
        .with_zod_field_error("purchaseId", "Purchase ID is required")));
    }
    let file_name = match parsed.file_name {
        None => None,
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            let len = js_string_len(&trimmed);
            if !(1..=240).contains(&len) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "fileName must be between 1 and 240 characters",
                )
                .with_zod_field_error(
                    "fileName",
                    "fileName must be between 1 and 240 characters",
                )));
            }
            Some(trimmed)
        }
    };
    if !matches!(
        parsed.mime_type.as_str(),
        "application/pdf" | "image/jpeg" | "image/png" | "image/webp"
    ) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Unsupported purchase document MIME type",
        )
        .with_zod_field_error("mimeType", "Unsupported purchase document MIME type")));
    }
    let max_b64_len = ((PURCHASE_DOCUMENT_MAX_BYTES as f64) * 1.4).ceil() as usize + 32 * 1024;
    if parsed.document_base64.is_empty() || js_string_len(&parsed.document_base64) > max_b64_len {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Document payload size is out of bounds",
        )
        .with_zod_field_error("documentBase64", "Document payload size is out of bounds")));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let (payload, payload_hash) =
            decode_and_verify_purchase_document(&parsed.document_base64, &parsed.mime_type)
                .map_err(map_purchase_doc_err)?;
        let out = db
            .with_conn(|conn| {
                attach_purchase_document_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    &parsed.purchase_id,
                    file_name.as_deref(),
                    &parsed.mime_type,
                    &payload,
                    &payload_hash,
                )
            })
            .map_err(map_purchase_doc_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetPurchaseDocumentInput {
    purchase_id: String,
}

pub async fn purchases_get_document(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_manager_or_admin(state, ctx, "purchases.getDocument") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: GetPurchaseDocumentInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid getDocument input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Purchase ID is required",
            )
            .with_zod_field_error("purchaseId", "Purchase ID is required")));
        }
    };
    if parsed.purchase_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Purchase ID is required",
        )
        .with_zod_field_error("purchaseId", "Purchase ID is required")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let doc = db
            .with_conn(|conn| get_purchase_document(conn, &tenant_id, &parsed.purchase_id))
            .map_err(map_purchase_doc_err)?;
        let val = serde_json::to_value(doc)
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
