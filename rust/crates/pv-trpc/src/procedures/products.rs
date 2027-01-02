//! Product procedures: `products.search`, `products.list`,
//! `products.getById`, `products.lookupByBarcode`, `products.create`,
//! `products.update`, and `products.delete`.

use std::collections::HashSet;

use pv_db::companies::is_url_scheme_blocked;
use pv_db::ensure_tenant_site;
use pv_db::js_string_len;
use pv_db::pharmacy::is_valid_calendar_day;
use pv_db::product_variants::{
    BundleComponentEntry, ProductVariantAxis, ProductVariantError, create_variant_matrix_tx,
    get_bundle_components, get_variant_matrix, set_bundle_components_tx,
};
use pv_db::products::{
    BarcodeLookupError, ProductListInput, ProductSearchInput, get_product_by_id, list_products,
    lookup_product_by_barcode, search_products,
};
use pv_db::products_write::{
    CreateProductInput, PharmacyProductProfileInput, ProductMutationMeta,
    ProductProviderAssignmentInput, ProductTaxComponentInput, ProductUnitAssignmentInput,
    ProductWriteError, UpdateProductInput, create_product_tx, delete_product_tx, update_product_tx,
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

fn map_product_write_error(err: ProductWriteError) -> ProcedureOutcome {
    let trpc = match err {
        ProductWriteError::NotFound => TrpcError::new(TrpcCode::NotFound, "Product not found"),
        ProductWriteError::StaleVersion { expected } => TrpcError::new(
            TrpcCode::Conflict,
            "This product was modified by another user. Reload and try again.",
        )
        .with_error_code("STALE_VERSION")
        .with_details(json!({ "entity": "product", "expectedVersion": expected })),
        ProductWriteError::SkuConflict => {
            TrpcError::new(TrpcCode::Conflict, "A product with this SKU already exists")
        }
        ProductWriteError::BarcodeCheckDigitInvalid => {
            TrpcError::new(TrpcCode::BadRequest, "The barcode check digit is invalid")
                .with_error_code("PRODUCT_BARCODE_CHECK_DIGIT_INVALID")
        }
        ProductWriteError::BarcodeConflict { barcode } => TrpcError::new(
            TrpcCode::Conflict,
            "Another active product already uses this barcode",
        )
        .with_error_code("PRODUCT_BARCODE_CONFLICT")
        .with_details(json!({ "barcode": barcode })),
        ProductWriteError::ServiceRequiresZeroStock => {
            TrpcError::new(TrpcCode::BadRequest, "A service item cannot carry stock")
                .with_error_code("PRODUCT_SERVICE_REQUIRES_ZERO_STOCK")
        }
        ProductWriteError::VatRateNotFound => {
            TrpcError::new(TrpcCode::BadRequest, "Selected VAT rate was not found")
        }
        ProductWriteError::CategoryNotFound => {
            TrpcError::new(TrpcCode::BadRequest, "Selected category was not found")
        }
        ProductWriteError::LocationNotFound => TrpcError::new(
            TrpcCode::BadRequest,
            "Selected location was not found or is inactive",
        ),
        ProductWriteError::SiteNotFound => TrpcError::new(TrpcCode::NotFound, "Site not found"),
        ProductWriteError::SiteInactive => TrpcError::new(
            TrpcCode::BadRequest,
            "Selected opening stock site is inactive",
        ),
        ProductWriteError::OpeningStockSiteRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "An active site is required to record opening stock",
        ),
        ProductWriteError::FractionStepRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "Fraction step must be greater than zero when fractional sales are enabled",
        )
        .with_error_code("PRODUCT_FRACTION_STEP_REQUIRED"),
        ProductWriteError::FractionMinimumRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "Fraction minimum must be greater than zero when fractional sales are enabled",
        )
        .with_error_code("PRODUCT_FRACTION_MINIMUM_REQUIRED"),
        ProductWriteError::FractionMinimumBelowStep {
            fraction_step,
            fraction_minimum,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "Fraction minimum must be greater than or equal to the fraction step",
        )
        .with_error_code("PRODUCT_FRACTION_MINIMUM_BELOW_STEP")
        .with_details(json!({
            "fractionStep": fraction_step,
            "fractionMinimum": fraction_minimum,
        })),
        ProductWriteError::FractionMinimumNotAligned {
            fraction_step,
            fraction_minimum,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "Fraction minimum must align with the configured fraction step",
        )
        .with_error_code("PRODUCT_FRACTION_MINIMUM_NOT_ALIGNED")
        .with_details(json!({
            "fractionStep": fraction_step,
            "fractionMinimum": fraction_minimum,
        })),
        ProductWriteError::InventoryValueChanged => TrpcError::new(
            TrpcCode::Conflict,
            "The catalog cost basis changed while this edit was being prepared",
        )
        .with_error_code("INVENTORY_VALUE_CHANGED"),
        ProductWriteError::BadRequest {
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
        ProductWriteError::Conflict {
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
        ProductWriteError::Db(e) => TrpcError::from(e),
    };
    ProcedureOutcome::Handled(Err(trpc))
}

const NULLABLE_PRODUCT_FIELDS: &[&str] = &[
    "description",
    "categoryId",
    "vatRateId",
    "providerId",
    "locationId",
    "fractionStep",
    "fractionMinimum",
    "barcode",
    "imageUrl",
    "pharmacy",
];

fn bad_field(field: &str, msg: &str) -> TrpcError {
    TrpcError::new(TrpcCode::BadRequest, msg).with_zod_field_error(field, msg)
}

fn check_non_nullable_raw_product_fields(raw: &Value) -> Result<(), TrpcError> {
    let Some(obj) = raw.as_object() else {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product input must be an object",
        ));
    };
    for (key, val) in obj {
        if val.is_null() && !NULLABLE_PRODUCT_FIELDS.contains(&key.as_str()) {
            return Err(bad_field(key, &format!("{key} cannot be null")));
        }
    }
    if let Some(Value::Object(pharm)) = obj.get("pharmacy") {
        for key in ["classification", "requiresColdChain"] {
            if pharm.get(key).is_some_and(Value::is_null) {
                return Err(bad_field("pharmacy", &format!("{key} cannot be null")));
            }
        }
    }
    if let Some(Value::Array(units)) = obj.get("unitAssignments") {
        for u in units {
            if let Some(uobj) = u.as_object() {
                for key in [
                    "unitId",
                    "equivalence",
                    "price",
                    "price2",
                    "price3",
                    "isBase",
                ] {
                    if uobj.get(key).is_some_and(Value::is_null) {
                        return Err(bad_field(
                            "unitAssignments",
                            &format!("{key} cannot be null"),
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn check_non_negative(field: &str, val: f64, msg: &str) -> Result<(), TrpcError> {
    if !val.is_finite() || val < 0.0 {
        return Err(bad_field(field, msg));
    }
    Ok(())
}

fn validate_tax_components(comps: &[ProductTaxComponentInput]) -> Result<(), TrpcError> {
    if comps.is_empty() {
        return Err(bad_field(
            "taxComponents",
            "At least one tax component is required",
        ));
    }
    if comps.len() > 4 {
        return Err(bad_field(
            "taxComponents",
            "At most four tax components are allowed",
        ));
    }
    let mut seen = HashSet::with_capacity(comps.len());
    for c in comps {
        if c.vat_rate_id.is_empty() {
            return Err(bad_field("taxComponents", "Tax rate is required"));
        }
        if !seen.insert(c.vat_rate_id.as_str()) {
            return Err(bad_field("taxComponents", "Tax components must be unique"));
        }
    }
    Ok(())
}

fn validate_unit_assignments_input(
    units: &mut [ProductUnitAssignmentInput],
) -> Result<(), TrpcError> {
    if units.is_empty() {
        return Err(bad_field(
            "unitAssignments",
            "At least one unit assignment is required",
        ));
    }
    for u in units.iter_mut() {
        if u.unit_id.is_empty() {
            return Err(bad_field("unitAssignments", "Unit is required"));
        }
        if !u.equivalence.is_finite() || u.equivalence <= 0.0 {
            return Err(bad_field(
                "unitAssignments",
                "Equivalence must be greater than zero",
            ));
        }
        if !u.price.is_finite() || u.price < 0.0 {
            return Err(bad_field(
                "unitAssignments",
                "Unit price must be non-negative",
            ));
        }
        if !u.price2.is_finite() || u.price2 < 0.0 {
            return Err(bad_field(
                "unitAssignments",
                "Unit price 2 must be non-negative",
            ));
        }
        if !u.price3.is_finite() || u.price3 < 0.0 {
            return Err(bad_field(
                "unitAssignments",
                "Unit price 3 must be non-negative",
            ));
        }
        if let Some(ref mut bc) = u.barcode {
            let trimmed = bc.trim();
            let len = js_string_len(trimmed);
            if !(1..=64).contains(&len) {
                return Err(bad_field(
                    "unitAssignments",
                    "Packaging barcode must be between 1 and 64 characters",
                ));
            }
            *bc = trimmed.to_string();
        }
    }
    Ok(())
}

fn validate_provider_assignments_input(
    provs: &[ProductProviderAssignmentInput],
) -> Result<(), TrpcError> {
    if provs.len() > 100 {
        return Err(bad_field(
            "providerAssignments",
            "At most 100 provider assignments are allowed",
        ));
    }
    let mut seen = HashSet::with_capacity(provs.len());
    for p in provs {
        if p.provider_id.is_empty() {
            return Err(bad_field("providerAssignments", "Provider is required"));
        }
        if !seen.insert(p.provider_id.as_str()) {
            return Err(bad_field(
                "providerAssignments",
                "Each provider can only be assigned once per product",
            ));
        }
    }
    Ok(())
}

fn validate_optional_pharmacy_text(
    val: &mut Option<String>,
    field_name: &str,
    max_len: usize,
) -> Result<(), TrpcError> {
    if let Some(ref mut s) = *val {
        let trimmed = s.trim();
        let len = js_string_len(trimmed);
        if !(1..=max_len).contains(&len) {
            return Err(bad_field(
                "pharmacy",
                &format!("{field_name} must be between 1 and {max_len} characters"),
            ));
        }
        *s = trimmed.to_string();
    }
    Ok(())
}

fn validate_pharmacy_profile_input(
    profile: &mut PharmacyProductProfileInput,
) -> Result<(), TrpcError> {
    validate_optional_pharmacy_text(&mut profile.active_ingredient, "activeIngredient", 255)?;
    validate_optional_pharmacy_text(&mut profile.generic_name, "genericName", 255)?;
    validate_optional_pharmacy_text(&mut profile.concentration, "concentration", 120)?;
    validate_optional_pharmacy_text(&mut profile.dosage_form, "dosageForm", 120)?;
    validate_optional_pharmacy_text(
        &mut profile.administration_route,
        "administrationRoute",
        120,
    )?;
    validate_optional_pharmacy_text(&mut profile.presentation, "presentation", 255)?;
    if let Some(doses) = profile.doses_per_pack
        && !(1..=10_000).contains(&doses)
    {
        return Err(bad_field(
            "pharmacy",
            "dosesPerPack must be an integer between 1 and 10000",
        ));
    }
    validate_optional_pharmacy_text(&mut profile.cum_code, "cumCode", 80)?;
    validate_optional_pharmacy_text(&mut profile.manufacturer, "manufacturer", 255)?;
    validate_optional_pharmacy_text(
        &mut profile.authorization_holder,
        "authorizationHolder",
        255,
    )?;
    validate_optional_pharmacy_text(
        &mut profile.sanitary_registration,
        "sanitaryRegistration",
        160,
    )?;
    if let Some(ref date_str) = profile.registration_expires_at
        && !is_valid_calendar_day(date_str)
    {
        return Err(bad_field(
            "pharmacy",
            "registrationExpiresAt must be a valid YYYY-MM-DD date",
        ));
    }
    if !matches!(
        profile.classification.as_str(),
        "otc" | "prescription" | "controlled"
    ) {
        return Err(bad_field(
            "pharmacy",
            "classification must be otc, prescription, or controlled",
        ));
    }
    validate_optional_pharmacy_text(&mut profile.storage_conditions, "storageConditions", 500)?;
    Ok(())
}

fn validate_create_product_input(input: &mut CreateProductInput) -> Result<(), TrpcError> {
    let name_len = js_string_len(&input.name);
    if name_len == 0 {
        return Err(bad_field("name", "Name is required"));
    }
    if name_len > 255 {
        return Err(bad_field("name", "Name must be at most 255 characters"));
    }
    let sku_len = js_string_len(&input.sku);
    if sku_len == 0 {
        return Err(bad_field("sku", "SKU is required"));
    }
    if sku_len > 100 {
        return Err(bad_field("sku", "SKU must be at most 100 characters"));
    }
    check_non_negative("price", input.price, "Price must be non-negative")?;
    check_non_negative("price2", input.price2, "Price 2 must be non-negative")?;
    check_non_negative("price3", input.price3, "Price 3 must be non-negative")?;
    check_non_negative("cost", input.cost, "Cost must be non-negative")?;
    check_non_negative(
        "marginPercent1",
        input.margin_percent1,
        "marginPercent1 must be non-negative",
    )?;
    check_non_negative(
        "marginPercent2",
        input.margin_percent2,
        "marginPercent2 must be non-negative",
    )?;
    check_non_negative(
        "marginPercent3",
        input.margin_percent3,
        "marginPercent3 must be non-negative",
    )?;
    check_non_negative(
        "marginAmount1",
        input.margin_amount1,
        "marginAmount1 must be non-negative",
    )?;
    check_non_negative(
        "marginAmount2",
        input.margin_amount2,
        "marginAmount2 must be non-negative",
    )?;
    check_non_negative(
        "marginAmount3",
        input.margin_amount3,
        "marginAmount3 must be non-negative",
    )?;
    if !input.tax_rate.is_finite() || !(0.0..=100.0).contains(&input.tax_rate) {
        return Err(bad_field("taxRate", "taxRate must be between 0 and 100"));
    }
    check_non_negative(
        "initialCost",
        input.initial_cost,
        "Initial cost must be non-negative",
    )?;
    check_non_negative("stock", input.stock, "stock must be non-negative")?;
    if input.site_id.as_deref() == Some("") {
        return Err(bad_field("siteId", "siteId cannot be empty"));
    }
    check_non_negative("minStock", input.min_stock, "minStock must be non-negative")?;
    if let Some(step) = input.fraction_step
        && (!step.is_finite() || step <= 0.0)
    {
        return Err(bad_field(
            "fractionStep",
            "Fraction step must be greater than zero",
        ));
    }
    if let Some(min) = input.fraction_minimum
        && (!min.is_finite() || min <= 0.0)
    {
        return Err(bad_field(
            "fractionMinimum",
            "Fraction minimum must be greater than zero",
        ));
    }
    check_non_negative(
        "returnableDepositAmount",
        input.returnable_deposit_amount,
        "Returnable deposit must be non-negative",
    )?;
    if input
        .image_url
        .as_deref()
        .is_some_and(is_url_scheme_blocked)
    {
        return Err(bad_field("imageUrl", "URL scheme not permitted"));
    }
    if let Some(ref comps) = input.tax_components {
        validate_tax_components(comps)?;
    }
    if let Some(ref mut units) = input.unit_assignments {
        validate_unit_assignments_input(units)?;
    }
    if let Some(ref provs) = input.provider_assignments {
        validate_provider_assignments_input(provs)?;
    }
    if let Some(ref mut pharm) = input.pharmacy {
        validate_pharmacy_profile_input(pharm)?;
    }
    if !input.tracks_stock && (input.tracks_lots || input.tracks_serials) {
        return Err(bad_field(
            "tracksStock",
            "A service item cannot track lots or serial numbers",
        ));
    }
    if !input.tracks_stock && input.stock > 0.0 {
        return Err(bad_field(
            "stock",
            "A service item cannot carry an opening stock quantity",
        ));
    }
    Ok(())
}

fn validate_update_product_input(input: &mut UpdateProductInput) -> Result<(), TrpcError> {
    if input.id.is_empty() {
        return Err(bad_field("id", "ID is required"));
    }
    if input.version < 0 {
        return Err(bad_field("version", "Version must be non-negative"));
    }
    if let Some(ref name) = input.name {
        let len = js_string_len(name);
        if len == 0 || len > 255 {
            return Err(bad_field(
                "name",
                "Name must be between 1 and 255 characters",
            ));
        }
    }
    if let Some(ref sku) = input.sku {
        let len = js_string_len(sku);
        if len == 0 || len > 100 {
            return Err(bad_field("sku", "SKU must be between 1 and 100 characters"));
        }
    }
    if let Some(v) = input.price {
        check_non_negative("price", v, "Price must be non-negative")?;
    }
    if let Some(v) = input.price2 {
        check_non_negative("price2", v, "Price 2 must be non-negative")?;
    }
    if let Some(v) = input.price3 {
        check_non_negative("price3", v, "Price 3 must be non-negative")?;
    }
    if let Some(v) = input.cost {
        check_non_negative("cost", v, "Cost must be non-negative")?;
    }
    if let Some(v) = input.margin_percent1 {
        check_non_negative("marginPercent1", v, "marginPercent1 must be non-negative")?;
    }
    if let Some(v) = input.margin_percent2 {
        check_non_negative("marginPercent2", v, "marginPercent2 must be non-negative")?;
    }
    if let Some(v) = input.margin_percent3 {
        check_non_negative("marginPercent3", v, "marginPercent3 must be non-negative")?;
    }
    if let Some(v) = input.margin_amount1 {
        check_non_negative("marginAmount1", v, "marginAmount1 must be non-negative")?;
    }
    if let Some(v) = input.margin_amount2 {
        check_non_negative("marginAmount2", v, "marginAmount2 must be non-negative")?;
    }
    if let Some(v) = input.margin_amount3 {
        check_non_negative("marginAmount3", v, "marginAmount3 must be non-negative")?;
    }
    if let Some(v) = input.tax_rate
        && (!v.is_finite() || !(0.0..=100.0).contains(&v))
    {
        return Err(bad_field("taxRate", "taxRate must be between 0 and 100"));
    }
    if let Some(v) = input.initial_cost {
        check_non_negative("initialCost", v, "Initial cost must be non-negative")?;
    }
    if let Some(v) = input.stock {
        check_non_negative("stock", v, "stock must be non-negative")?;
    }
    if let Some(v) = input.min_stock {
        check_non_negative("minStock", v, "minStock must be non-negative")?;
    }
    if let Some(Some(step)) = input.fraction_step
        && (!step.is_finite() || step <= 0.0)
    {
        return Err(bad_field(
            "fractionStep",
            "Fraction step must be greater than zero",
        ));
    }
    if let Some(Some(min)) = input.fraction_minimum
        && (!min.is_finite() || min <= 0.0)
    {
        return Err(bad_field(
            "fractionMinimum",
            "Fraction minimum must be greater than zero",
        ));
    }
    if let Some(v) = input.returnable_deposit_amount {
        check_non_negative(
            "returnableDepositAmount",
            v,
            "Returnable deposit must be non-negative",
        )?;
    }
    if input
        .image_url
        .as_ref()
        .and_then(|opt| opt.as_deref())
        .is_some_and(is_url_scheme_blocked)
    {
        return Err(bad_field("imageUrl", "URL scheme not permitted"));
    }
    if let Some(ref comps) = input.tax_components {
        validate_tax_components(comps)?;
    }
    if let Some(ref mut units) = input.unit_assignments {
        validate_unit_assignments_input(units)?;
    }
    if let Some(ref provs) = input.provider_assignments {
        validate_provider_assignments_input(provs)?;
    }
    if let Some(Some(ref mut pharm)) = input.pharmacy {
        validate_pharmacy_profile_input(pharm)?;
    }
    Ok(())
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "products.create", None) {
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
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product input is required",
        )));
    };
    if let Err(err) = check_non_nullable_raw_product_fields(&raw_val) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let mut parsed: CreateProductInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid product create input: {err}"),
            )));
        }
    };
    if let Err(err) = validate_create_product_input(&mut parsed) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_site_id = ctx.site_id.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone());
    let opt_env = ctx
        .command_envelope_header
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::envelope::CommandEnvelope>(s).ok());

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let meta = ProductMutationMeta {
            device_id: device_id.as_deref(),
            operation_id: opt_env.as_ref().map(|e| e.operation_id.as_str()),
            idempotency_key: opt_env.as_ref().map(|e| e.idempotency_key.as_str()),
        };
        let out = db.with_conn(|conn| {
            create_product_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                ctx_site_id.as_deref(),
                &meta,
                &parsed,
                &raw_val,
            )
        });
        match out {
            Ok(created) => match serde_json::to_value(created) {
                Ok(v) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v))),
                Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    e.to_string(),
                ))),
            },
            Err(err) => map_product_write_error(err),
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

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "products.update", None) {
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
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product update input is required",
        )));
    };
    if let Err(err) = check_non_nullable_raw_product_fields(&raw_val) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let mut parsed: UpdateProductInput = match serde_json::from_value(raw_val) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid product update input: {err}"),
            )));
        }
    };
    if let Err(err) = validate_update_product_input(&mut parsed) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone());
    let opt_env = ctx
        .command_envelope_header
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::envelope::CommandEnvelope>(s).ok());

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let meta = ProductMutationMeta {
            device_id: device_id.as_deref(),
            operation_id: opt_env.as_ref().map(|e| e.operation_id.as_str()),
            idempotency_key: opt_env.as_ref().map(|e| e.idempotency_key.as_str()),
        };
        let out = db.with_conn(|conn| {
            update_product_tx(conn, anchor.as_ref(), &tenant_id, &user.id, &meta, &parsed)
        });
        match out {
            Ok(updated) => match serde_json::to_value(updated) {
                Ok(v) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v))),
                Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::InternalServerError,
                    e.to_string(),
                ))),
            },
            Err(err) => map_product_write_error(err),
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

#[derive(Debug, Deserialize)]
struct RawDeleteProductInput {
    id: String,
}

pub async fn delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "products.delete", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Admin permissions required",
        )));
    }
    let parsed: RawDeleteProductInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid product delete input: {err}"),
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

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let id = parsed.id;
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let out = db
            .with_conn(|conn| delete_product_tx(conn, anchor.as_ref(), &tenant_id, &user.id, &id));
        match out {
            Ok(()) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                "success": true,
                "id": id,
            })))),
            Err(err) => map_product_write_error(err),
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

fn map_product_variant_err(err: ProductVariantError) -> TrpcError {
    match err {
        ProductVariantError::NotFound {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        ProductVariantError::BadRequest {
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
        ProductVariantError::Conflict {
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
        ProductVariantError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetVariantMatrixInput {
    parent_product_id: String,
}

pub async fn get_variant_matrix_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "products.getVariantMatrix", None)
    {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: GetVariantMatrixInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid getVariantMatrix input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Parent product is required",
            )
            .with_zod_field_error("parentProductId", "Parent product is required")));
        }
    };
    if parsed.parent_product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Parent product is required",
        )
        .with_zod_field_error("parentProductId", "Parent product is required")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let matrix = db
            .with_conn(|conn| {
                get_variant_matrix(
                    conn,
                    &tenant_id,
                    Some(&user.role),
                    &parsed.parent_product_id,
                )
            })
            .map_err(map_product_variant_err)?;
        let mut val = serde_json::to_value(matrix)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        if let Some(parent_obj) = val.get_mut("parent").and_then(Value::as_object_mut) {
            parent_obj.remove("siteStock");
        }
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
struct CreateVariantMatrixInput {
    parent_product_id: String,
    axes: Vec<ProductVariantAxis>,
}

pub async fn create_variant_matrix_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "products.createVariantMatrix", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if !matches!(user.role.as_str(), "admin" | "manager") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        )));
    }
    let parsed: CreateVariantMatrixInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid createVariantMatrix input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "createVariantMatrix input is required",
            )));
        }
    };
    if parsed.parent_product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Parent product is required",
        )
        .with_zod_field_error("parentProductId", "Parent product is required")));
    }
    if parsed.axes.is_empty() || parsed.axes.len() > 3 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "axes must contain between 1 and 3 entries",
        )
        .with_zod_field_error("axes", "axes must contain between 1 and 3 entries")));
    }

    let mut seen_axes = std::collections::HashSet::new();
    let mut combo_count: usize = 1;
    let mut normalized_axes = Vec::with_capacity(parsed.axes.len());
    for axis in parsed.axes {
        let name = axis.name.trim().to_string();
        let name_len = js_string_len(&name);
        if !(1..=40).contains(&name_len) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Axis name must be between 1 and 40 characters",
            )
            .with_zod_field_error("axes", "Axis name must be between 1 and 40 characters")));
        }
        if !seen_axes.insert(name.to_lowercase()) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Variant axis names must be unique",
            )
            .with_zod_field_error("axes", "Variant axis names must be unique")));
        }
        if axis.values.is_empty() || axis.values.len() > 20 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Each axis needs between 1 and 20 options",
            )
            .with_zod_field_error("axes", "Each axis needs between 1 and 20 options")));
        }
        let mut seen_vals = std::collections::HashSet::new();
        let mut norm_vals = Vec::with_capacity(axis.values.len());
        for raw_val in axis.values {
            let v = raw_val.trim().to_string();
            let v_len = js_string_len(&v);
            if !(1..=40).contains(&v_len) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Option value must be between 1 and 40 characters",
                )));
            }
            if !seen_vals.insert(v.to_lowercase()) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Variant option values must be unique within an axis",
                )));
            }
            norm_vals.push(v);
        }
        combo_count = combo_count.saturating_mul(norm_vals.len());
        normalized_axes.push(ProductVariantAxis {
            name,
            values: norm_vals,
        });
    }
    if combo_count > 100 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A variant matrix can contain at most 100 combinations",
        )
        .with_zod_field_error(
            "axes",
            "A variant matrix can contain at most 100 combinations",
        )));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let created = db
            .with_conn(|conn| {
                create_variant_matrix_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    &parsed.parent_product_id,
                    &normalized_axes,
                )
            })
            .map_err(map_product_variant_err)?;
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetBundleComponentsInput {
    product_id: String,
}

pub async fn get_bundle_components_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "products.getBundleComponents", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: GetBundleComponentsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid getBundleComponents input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Product ID is required",
            )
            .with_zod_field_error("productId", "Product ID is required")));
        }
    };
    if parsed.product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product ID is required",
        )
        .with_zod_field_error("productId", "Product ID is required")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let components = db.with_conn(|conn| {
            get_bundle_components(conn, &tenant_id, Some(&user.role), &parsed.product_id)
        })?;
        let val = serde_json::to_value(components)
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
struct BundleComponentInputItem {
    component_product_id: String,
    quantity: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetBundleComponentsInput {
    product_id: String,
    components: Vec<BundleComponentInputItem>,
}

pub async fn set_bundle_components_handler(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "products.setBundleComponents", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if !matches!(user.role.as_str(), "admin" | "manager") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        )));
    }
    let parsed: SetBundleComponentsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid setBundleComponents input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "setBundleComponents input is required",
            )));
        }
    };
    if parsed.product_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Product ID is required",
        )
        .with_zod_field_error("productId", "Product ID is required")));
    }
    if parsed.components.len() > 50 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A bundle can contain at most 50 components",
        )
        .with_zod_field_error("components", "A bundle can contain at most 50 components")));
    }
    let mut entries = Vec::with_capacity(parsed.components.len());
    for item in parsed.components {
        if item.component_product_id.is_empty() {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Component product is required",
            )));
        }
        if !item.quantity.is_finite() || (item.quantity * 1_000_000.0).round() <= 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Component quantity must be greater than zero",
            )));
        }
        entries.push(BundleComponentEntry {
            component_product_id: item.component_product_id,
            quantity: item.quantity,
        });
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let components = db
            .with_conn(|conn| {
                set_bundle_components_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    Some(&user.role),
                    &parsed.product_id,
                    &entries,
                )
            })
            .map_err(map_product_variant_err)?;
        let val = serde_json::to_value(components)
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
