//! Pre-sale quotation procedures (`quotations.*`), gated behind the `quotations` module:
//! - `create`, `list`, `getById`, `updateStatus`, `delete`

use std::collections::HashSet;

use chrono::DateTime;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::quotations::{
    CreateQuotationArgs, CreateQuotationItemInput, QuotationError, create_quotation_tx,
    delete_quotation_tx, get_quotation_by_id, list_quotations, update_quotation_status_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_quotations_manager_or_admin(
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
    let active = state
        .db
        .with_conn(|conn| is_module_active_for_tenant(conn, tenant_id, "quotations"))?;
    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'quotations' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "quotations" })));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_quotation_err(err: QuotationError) -> TrpcError {
    match err {
        QuotationError::NotFound {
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
        QuotationError::BadRequest {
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
        QuotationError::Conflict {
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
        QuotationError::Db(e) => TrpcError::from(e),
    }
}

// ============================================================================
// quotations.create
// ============================================================================

fn default_price_tier() -> i64 {
    1
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawTaxComponentInput {
    vat_rate_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawQuotationItemInput {
    product_id: String,
    quantity: f64,
    unit_price: f64,
    #[serde(default)]
    discount: f64,
    #[serde(default)]
    tax_rate: f64,
    tax_components: Option<Vec<RawTaxComponentInput>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateQuotationInput {
    customer_id: Option<String>,
    #[serde(default = "default_price_tier")]
    price_tier: i64,
    items: Vec<RawQuotationItemInput>,
    valid_until: Option<String>,
    notes: Option<String>,
    site_id: Option<String>,
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawCreateQuotationInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid quotations.create input: {err}"),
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

    if let Some(ref cid) = parsed.customer_id
        && cid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "customerId cannot be empty",
        )
        .with_zod_field_error("customerId", "customerId cannot be empty")));
    }
    if !matches!(parsed.price_tier, 1..=3) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "priceTier must be 1, 2, or 3",
        )
        .with_zod_field_error("priceTier", "priceTier must be 1, 2, or 3")));
    }
    if parsed.items.is_empty() || parsed.items.len() > 200 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A quotation must include at least one product line",
        )
        .with_zod_field_error(
            "items",
            "A quotation must include between 1 and 200 product lines",
        )));
    }
    if let Some(ref vu) = parsed.valid_until
        && DateTime::parse_from_rfc3339(vu).is_err()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "validUntil must be an ISO datetime with offset",
        )
        .with_zod_field_error(
            "validUntil",
            "validUntil must be an ISO datetime with offset",
        )));
    }
    let notes = parsed.notes.map(|s| s.trim().to_string());
    if let Some(ref n) = notes
        && n.chars().count() > 1000
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Notes must be at most 1000 characters",
        )
        .with_zod_field_error("notes", "Notes must be at most 1000 characters")));
    }
    if let Some(ref sid) = parsed.site_id
        && sid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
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
        if !item.unit_price.is_finite() || item.unit_price < 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Unit price cannot be negative",
            )
            .with_zod_field_error("unitPrice", "Unit price cannot be negative")));
        }
        if !item.discount.is_finite() || !(0.0..=100.0).contains(&item.discount) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Discount must be between 0 and 100",
            )
            .with_zod_field_error("discount", "Discount must be between 0 and 100")));
        }
        if !item.tax_rate.is_finite() || item.tax_rate < 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Tax rate cannot be negative",
            )
            .with_zod_field_error("taxRate", "Tax rate cannot be negative")));
        }
        let tax_component_ids = match item.tax_components {
            None => None,
            Some(comps) => {
                if comps.is_empty() || comps.len() > 4 {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Tax components must contain between 1 and 4 items",
                    )
                    .with_zod_field_error(
                        "taxComponents",
                        "Tax components must contain between 1 and 4 items",
                    )));
                }
                let mut seen = HashSet::new();
                let mut ids = Vec::with_capacity(comps.len());
                for c in comps {
                    if c.vat_rate_id.is_empty() || !seen.insert(c.vat_rate_id.clone()) {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::BadRequest,
                            "Tax components must be unique",
                        )
                        .with_zod_field_error("taxComponents", "Tax components must be unique")));
                    }
                    ids.push(c.vat_rate_id);
                }
                Some(ids)
            }
        };
        items.push(CreateQuotationItemInput {
            product_id: item.product_id,
            quantity: item.quantity,
            unit_price: item.unit_price,
            discount: item.discount,
            tax_rate: item.tax_rate,
            tax_component_vat_rate_ids: tax_component_ids,
        });
    }

    let (user, tenant_id) =
        match require_quotations_manager_or_admin(state, ctx, "quotations.create") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let site_id = match parsed.site_id.or_else(|| ctx.site_id.clone()) {
        Some(sid) => sid,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "A site is required to create a quotation",
            )));
        }
    };

    let db = state.db.clone();
    let customer_id = parsed.customer_id;
    let price_tier = parsed.price_tier;
    let valid_until = parsed.valid_until;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let created = db
            .with_conn(|conn| {
                create_quotation_tx(
                    conn,
                    &CreateQuotationArgs {
                        tenant_id: &tenant_id,
                        site_id: &site_id,
                        user_id: &user.id,
                        customer_id: customer_id.as_deref(),
                        price_tier,
                        items: &items,
                        valid_until: valid_until.as_deref(),
                        notes: notes.as_deref(),
                    },
                )
            })
            .map_err(map_quotation_err)?;
        let val = serde_json::to_value(created)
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
// quotations.list
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListQuotationsInput {
    limit: Option<i64>,
    status: Option<String>,
    customer_id: Option<String>,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListQuotationsInput = match raw_input {
        None | Some(Value::Null) => RawListQuotationsInput {
            limit: None,
            status: None,
            customer_id: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid quotations.list input: {err}"),
                )));
            }
        },
    };
    if let Some(l) = parsed.limit
        && !(1..=200).contains(&l)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 200")));
    }
    if let Some(ref st) = parsed.status
        && !matches!(
            st.as_str(),
            "draft" | "sent" | "accepted" | "rejected" | "expired" | "converted"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid quotation status",
        )
        .with_zod_field_error("status", "Invalid quotation status")));
    }
    if let Some(ref cid) = parsed.customer_id
        && cid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "customerId cannot be empty",
        )
        .with_zod_field_error("customerId", "customerId cannot be empty")));
    }

    let (_, tenant_id) = match require_quotations_manager_or_admin(state, ctx, "quotations.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| {
            list_quotations(
                conn,
                &tenant_id,
                parsed.limit,
                parsed.status.as_deref(),
                parsed.customer_id.as_deref(),
            )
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
// quotations.getById
// ============================================================================

#[derive(Debug, Deserialize)]
struct RawIdInput {
    id: String,
}

pub async fn get_by_id(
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
                    format!("Invalid quotations.getById input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Quotation ID is required",
            )
            .with_zod_field_error("id", "Quotation ID is required")));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Quotation ID is required",
        )
        .with_zod_field_error("id", "Quotation ID is required")));
    }

    let (_, tenant_id) = match require_quotations_manager_or_admin(state, ctx, "quotations.getById")
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let detail = db
            .with_conn(|conn| get_quotation_by_id(conn, &tenant_id, &id))?
            .ok_or_else(|| {
                TrpcError::new(TrpcCode::NotFound, "Quotation not found")
                    .with_error_code("QUOTATION_NOT_FOUND")
                    .with_details(json!({ "quotationId": id }))
            })?;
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
// quotations.updateStatus
// ============================================================================

#[derive(Debug, Deserialize)]
struct RawUpdateStatusInput {
    id: String,
    status: String,
}

pub async fn update_status(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpdateStatusInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid quotations.updateStatus input: {err}"),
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
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Quotation ID is required",
        )
        .with_zod_field_error("id", "Quotation ID is required")));
    }
    if !matches!(
        parsed.status.as_str(),
        "sent" | "accepted" | "rejected" | "expired"
    ) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid target quotation status",
        )
        .with_zod_field_error("status", "Invalid target quotation status")));
    }

    let (user, tenant_id) =
        match require_quotations_manager_or_admin(state, ctx, "quotations.updateStatus") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let updated = db
            .with_conn(|conn| {
                update_quotation_status_tx(conn, &tenant_id, &parsed.id, &parsed.status, &user.id)
            })
            .map_err(map_quotation_err)?;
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
// quotations.delete
// ============================================================================

pub async fn delete(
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
                    format!("Invalid quotations.delete input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Quotation ID is required",
            )
            .with_zod_field_error("id", "Quotation ID is required")));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Quotation ID is required",
        )
        .with_zod_field_error("id", "Quotation ID is required")));
    }

    let (user, tenant_id) =
        match require_quotations_manager_or_admin(state, ctx, "quotations.delete") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let deleted_id = db
            .with_conn(|conn| {
                delete_quotation_tx(conn, &tenant_id, &parsed.id, &user.id, anchor.as_ref())
            })
            .map_err(map_quotation_err)?;
        Ok(ProcedureOutput::ok(json!({ "id": deleted_id })))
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
