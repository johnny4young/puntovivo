//! Product read procedures: `products.search`, `products.list`,
//! `products.getById`, and `products.lookupByBarcode`.

use pv_db::ensure_tenant_site;
use pv_db::products::{
    BarcodeLookupError, ProductListInput, ProductSearchInput, get_product_by_id, list_products,
    lookup_product_by_barcode, search_products,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSearchInput {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
    category_id: Option<String>,
    provider_id: Option<String>,
    is_active: Option<bool>,
    tracks_stock: Option<bool>,
    pharmacy_only: Option<bool>,
    site_id: Option<String>,
    #[serde(default)]
    include_next_lot: bool,
}

fn default_search_limit() -> i64 {
    20
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListProductsInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    category_id: Option<String>,
    is_active: Option<bool>,
    #[serde(default)]
    include_variant_parents: bool,
    pharmacy_only: Option<bool>,
    site_id: Option<String>,
    low_stock: Option<bool>,
    max_margin_percent: Option<f64>,
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGetProductInput {
    id: String,
    site_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawLookupByBarcodeInput {
    barcode: String,
    #[serde(default = "default_parse_policy")]
    parse_policy: String,
    site_id: Option<String>,
}

fn default_parse_policy() -> String {
    "strict".to_string()
}

pub async fn search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSearchInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid search input: {err}"),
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

    let q = parsed.q.trim().to_string();
    if q.is_empty() || q.chars().count() > 120 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Search query is required",
        )
        .with_zod_field_error("q", "Search query must be between 1 and 120 characters")));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 50")));
    }
    if parsed.site_id.as_deref() == Some("") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
    }

    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "products.search", parsed.site_id.as_deref()) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let search_input = ProductSearchInput {
        q,
        limit: parsed.limit,
        category_id: parsed.category_id,
        provider_id: parsed.provider_id,
        is_active: parsed.is_active,
        tracks_stock: parsed.tracks_stock,
        pharmacy_only: parsed.pharmacy_only,
        site_id: parsed.site_id,
        include_next_lot: parsed.include_next_lot,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(
            |conn| -> Result<Vec<pv_db::products::SearchProductItem>, TrpcError> {
                if let Some(ref site_id) = search_input.site_id
                    && !ensure_tenant_site(conn, &tenant_id, site_id)?
                {
                    return Err(
                        TrpcError::new(TrpcCode::Forbidden, "Site not found or inactive")
                            .with_error_code("SITE_INVALID"),
                    );
                }
                Ok(search_products(
                    conn,
                    &tenant_id,
                    Some(user.role.as_str()),
                    &search_input,
                )?)
            },
        )?;

        let items_json = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": items_json })))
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
    let parsed: RawListProductsInput = match raw_input {
        None | Some(Value::Null) => RawListProductsInput {
            page: 1,
            per_page: 50,
            search: None,
            category_id: None,
            is_active: None,
            include_variant_parents: false,
            pharmacy_only: None,
            site_id: None,
            low_stock: None,
            max_margin_percent: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid products list input: {err}"),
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
    let search = parsed.search.map(|s| s.trim().to_string());
    if search.as_deref().is_some_and(|s| s.chars().count() > 120) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "search must be at most 120 characters",
        )
        .with_zod_field_error("search", "search must be at most 120 characters")));
    }
    if parsed.site_id.as_deref() == Some("") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
    }
    if let Some(m) = parsed.max_margin_percent
        && (!m.is_finite() || !(0.0..=100.0).contains(&m))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "maxMarginPercent must be between 0 and 100",
        )
        .with_zod_field_error(
            "maxMarginPercent",
            "maxMarginPercent must be between 0 and 100",
        )));
    }

    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "products.list", parsed.site_id.as_deref()) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let list_input = ProductListInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search,
        category_id: parsed.category_id,
        is_active: parsed.is_active,
        include_variant_parents: parsed.include_variant_parents,
        pharmacy_only: parsed.pharmacy_only,
        site_id: parsed.site_id,
        low_stock: parsed.low_stock,
        max_margin_percent: parsed.max_margin_percent,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(
            |conn| -> Result<pv_db::products::ProductListResult, TrpcError> {
                if let Some(ref site_id) = list_input.site_id
                    && !ensure_tenant_site(conn, &tenant_id, site_id)?
                {
                    return Err(
                        TrpcError::new(TrpcCode::Forbidden, "Site not found or inactive")
                            .with_error_code("SITE_INVALID"),
                    );
                }
                Ok(list_products(
                    conn,
                    &tenant_id,
                    Some(user.role.as_str()),
                    &list_input,
                )?)
            },
        )?;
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

pub async fn get_by_id(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawGetProductInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid product id input: {err}"),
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
    if parsed.site_id.as_deref() == Some("") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
    }

    let (user, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "products.getById",
        parsed.site_id.as_deref(),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let site_id = parsed.site_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let product = db.with_conn(
            |conn| -> Result<pv_db::products::ProductDetail, TrpcError> {
                if let Some(ref sid) = site_id
                    && !ensure_tenant_site(conn, &tenant_id, sid)?
                {
                    return Err(
                        TrpcError::new(TrpcCode::Forbidden, "Site not found or inactive")
                            .with_error_code("SITE_INVALID"),
                    );
                }
                get_product_by_id(
                    conn,
                    &tenant_id,
                    Some(user.role.as_str()),
                    &id,
                    site_id.as_deref(),
                )?
                .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Product not found"))
            },
        )?;
        let val = serde_json::to_value(product)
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

pub async fn lookup_by_barcode(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawLookupByBarcodeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid barcode lookup input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "barcode is required",
            )
            .with_zod_field_error("barcode", "barcode is required")));
        }
    };
    let len = parsed.barcode.chars().count();
    if !(1..=64).contains(&len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "barcode must be between 1 and 64 characters",
        )
        .with_zod_field_error("barcode", "barcode must be between 1 and 64 characters")));
    }
    if !matches!(parsed.parse_policy.as_str(), "strict" | "permissive") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "parsePolicy must be strict or permissive",
        )
        .with_zod_field_error("parsePolicy", "parsePolicy must be strict or permissive")));
    }
    if parsed.site_id.as_deref() == Some("") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
    }

    let (user, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "products.lookupByBarcode",
        parsed.site_id.as_deref(),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let barcode = parsed.barcode;
    let parse_policy = parsed.parse_policy;
    let explicit_site_id = parsed.site_id;
    let context_site_id = ctx.site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(
            |conn| -> Result<Option<pv_db::products::BarcodeLookupResult>, TrpcError> {
                if let Some(ref sid) = explicit_site_id
                    && !ensure_tenant_site(conn, &tenant_id, sid)?
                {
                    return Err(
                        TrpcError::new(TrpcCode::Forbidden, "Site not found or inactive")
                            .with_error_code("SITE_INVALID"),
                    );
                }
                lookup_product_by_barcode(
                    conn,
                    &tenant_id,
                    Some(user.role.as_str()),
                    &barcode,
                    &parse_policy,
                    explicit_site_id.as_deref(),
                    context_site_id.as_deref(),
                )
                .map_err(|err| match err {
                    BarcodeLookupError::CheckDigitInvalid => TrpcError::new(
                        TrpcCode::BadRequest,
                        "The scanned code failed its check digit; scan it again",
                    )
                    .with_error_code("GS1_CHECK_DIGIT_INVALID"),
                    BarcodeLookupError::PriceFractionalUnsupported { product } => TrpcError::new(
                        TrpcCode::BadRequest,
                        "Price-encoded labels require a whole-package product",
                    )
                    .with_error_code("GS1_PRICE_FRACTIONAL_PRODUCT_UNSUPPORTED")
                    .with_details(json!({ "product": product })),
                    BarcodeLookupError::WeightUnitUnsupported { product } => TrpcError::new(
                        TrpcCode::BadRequest,
                        "Weight-encoded labels require a base mass unit",
                    )
                    .with_error_code("GS1_WEIGHT_UNIT_UNSUPPORTED")
                    .with_details(json!({ "product": product })),
                    BarcodeLookupError::QuantityInvalid { product, quantity } => TrpcError::new(
                        TrpcCode::BadRequest,
                        "Quantity must be greater than zero",
                    )
                    .with_error_code("SALE_QUANTITY_INVALID")
                    .with_details(json!({ "product": product, "quantity": quantity })),
                    BarcodeLookupError::QuantityNotWhole { product, quantity } => TrpcError::new(
                        TrpcCode::BadRequest,
                        format!("Product \"{product}\" must be sold in whole units"),
                    )
                    .with_error_code("SALE_QUANTITY_NOT_WHOLE")
                    .with_details(json!({ "product": product, "quantity": quantity })),
                    BarcodeLookupError::FractionPolicyMissing { product } => TrpcError::new(
                        TrpcCode::BadRequest,
                        format!("Product \"{product}\" is missing its fraction policy configuration"),
                    )
                    .with_error_code("SALE_FRACTION_POLICY_MISSING")
                    .with_details(json!({ "product": product })),
                    BarcodeLookupError::QuantityBelowMinimum {
                        product,
                        fraction_minimum,
                        quantity,
                    } => TrpcError::new(
                        TrpcCode::BadRequest,
                        format!(
                            "Product \"{product}\" must be sold with a minimum quantity of {fraction_minimum}"
                        ),
                    )
                    .with_error_code("SALE_QUANTITY_BELOW_MINIMUM")
                    .with_details(json!({
                        "product": product,
                        "fractionMinimum": fraction_minimum,
                        "quantity": quantity,
                    })),
                    BarcodeLookupError::QuantityNotAligned {
                        product,
                        fraction_step,
                        quantity,
                    } => TrpcError::new(
                        TrpcCode::BadRequest,
                        format!("Product \"{product}\" must use increments of {fraction_step}"),
                    )
                    .with_error_code("SALE_QUANTITY_NOT_ALIGNED")
                    .with_details(json!({
                        "product": product,
                        "fractionStep": fraction_step,
                        "quantity": quantity,
                    })),
                    BarcodeLookupError::Db(db_err) => TrpcError::from(db_err),
                })
            },
        )?;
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
