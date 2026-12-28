//! Wave 3 procedures:
//! - `companies.{getCurrent,getPricingSettings,acknowledgeSetup}`
//! - `discountSettings.get`
//! - `providers.{list,getById,search}`
//! - `sales.{listDrafts,electronicInvoiceAvailability,update}`

use pv_db::ensure_tenant_site;
use pv_db::wave3::{
    ListProvidersInput, UpdateSaleError, UpdateSaleInput, acknowledge_setup, get_current_company,
    get_discount_settings, get_pricing_settings, get_provider_by_id,
    is_electronic_invoice_fast_unavailable, list_providers, list_sale_drafts, search_providers,
    update_sale_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

fn default_search_limit() -> i64 {
    20
}

// ============================================================================
// companies.*
// ============================================================================

pub async fn companies_get_current(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "companies.getCurrent", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_current_company(conn, &tenant_id))?;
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

pub async fn companies_get_pricing_settings(
    state: &AppState,
    ctx: &RequestContext,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "companies.getPricingSettings", None)
    {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_pricing_settings(conn, &tenant_id))?;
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

pub async fn companies_acknowledge_setup(
    state: &AppState,
    ctx: &RequestContext,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "companies.acknowledgeSetup", None)
    {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Admin permissions required",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let acknowledged_at = db.with_conn(|conn| acknowledge_setup(conn, &tenant_id))?;
        Ok(ProcedureOutput::ok(
            json!({ "acknowledgedAt": acknowledged_at }),
        ))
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
// discountSettings.get
// ============================================================================

pub async fn discount_settings_get(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "discountSettings.get", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_discount_settings(conn, &tenant_id))?;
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

// ============================================================================
// providers.{list,getById,search}
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListProvidersInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct RawIdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSearchProvidersInput {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
}

pub async fn providers_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListProvidersInput = match raw_input {
        None | Some(Value::Null) => RawListProvidersInput {
            page: 1,
            per_page: 50,
            search: None,
            is_active: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid providers list input: {err}"),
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

    let (_, tenant_id) = match require_tenant(&state.db, ctx, "providers.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListProvidersInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: parsed.search,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_providers(conn, &tenant_id, &input))?;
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

pub async fn providers_get_by_id(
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
                    format!("Invalid provider id input: {err}"),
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

    let (_, tenant_id) = match require_tenant(&state.db, ctx, "providers.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let provider = db
            .with_conn(|conn| get_provider_by_id(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Provider not found"))?;
        let val = serde_json::to_value(provider)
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

pub async fn providers_search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSearchProvidersInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid provider search input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Search query is required",
            )
            .with_zod_field_error("q", "Search query is required")));
        }
    };
    if parsed.q.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query is required",
        )
        .with_zod_field_error("q", "Search query is required")));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 50")));
    }

    let (_, tenant_id) = match require_tenant(&state.db, ctx, "providers.search", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let q = parsed.q;
    let limit = parsed.limit;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| search_providers(conn, &tenant_id, &q, limit))?;
        let val = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": val })))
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
    let search = parsed.search;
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
