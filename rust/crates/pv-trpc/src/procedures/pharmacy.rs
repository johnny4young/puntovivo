//! Native Rust tRPC procedures for the `pharmacy` router (31/31 procedures):
//! policy context, checkout requirements, generic alternatives, professional
//! authorizations, sealed prescription evidence, recalls & affected sales,
//! lot transitions/destruction, lot fractionation, Res. 1403 environmental
//! logbook/report, INVIMA/CUM catalog import/search, Res. 1478 FNE
//! authorizations & monthly report, and customer allergies.

use pv_db::pharmacy::{
    AddCustomerAllergyInput, CheckoutRequirementLineInput, CheckoutRequirementsInput,
    InvimaCatalogRowInput, PharmacyCommandMeta, PharmacyError, add_pharmacy_customer_allergy,
    get_pharmacy_checkout_requirements, get_pharmacy_context, import_pharmacy_invima_catalog,
    is_valid_calendar_day, list_pharmacy_customer_allergies, list_pharmacy_generic_alternatives,
    remove_pharmacy_customer_allergy, round_pharmacy_qty, search_pharmacy_invima_catalog,
};
use pv_db::pharmacy_compliance::{
    CreateFneAuthorizationInput, RecordEnvironmentalLogInput, create_pharmacy_fne_authorization,
    get_pharmacy_environmental_report, get_pharmacy_fne_monthly_report,
    list_pharmacy_environmental_logs, list_pharmacy_fne_authorizations,
    record_pharmacy_environmental_log, revoke_pharmacy_fne_authorization,
};
use pv_db::pharmacy_custody::{
    CreateAuthorizationInput, CreateRecallInput, FractionateLotInput, RecordEvidenceInput,
    approve_pharmacy_evidence, close_pharmacy_recall, create_pharmacy_authorization,
    create_pharmacy_recall, destroy_pharmacy_lot, fractionate_pharmacy_lot, get_pharmacy_recall,
    list_pharmacy_authorizations, list_pharmacy_evidence, list_pharmacy_fractionations,
    list_pharmacy_recalls, list_recall_affected_sales, record_pharmacy_evidence,
    revoke_pharmacy_authorization, revoke_pharmacy_evidence, transition_pharmacy_lot,
};
use pv_db::{ensure_tenant_site, js_string_len};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    ActiveCommand, CriticalCommandGate, JournalEffect, begin_critical_command_async,
    finish_critical_command_err, finish_critical_command_err_async, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

// ============================================================================
// Shared error mapping, role checks & validators
// ============================================================================

fn map_err(err: PharmacyError) -> TrpcError {
    match err {
        PharmacyError::BadRequest {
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
        PharmacyError::NotFound {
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
        PharmacyError::Forbidden {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        PharmacyError::Conflict {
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
        PharmacyError::PreconditionFailed {
            error_code,
            message,
            details,
        } => {
            let mut e =
                TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        PharmacyError::Db(e) => TrpcError::from(e),
    }
}

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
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

fn require_cashier_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn ensure_site_sync(
    conn: &pv_db::Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), TrpcError> {
    if !ensure_tenant_site(conn, tenant_id, site_id)? {
        return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
    }
    Ok(())
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

fn default_true() -> bool {
    true
}

fn default_tier() -> i64 {
    1
}

fn default_alt_limit() -> i64 {
    3
}

fn default_severity() -> String {
    "moderate".to_string()
}

fn validate_pagination(page: i64, per_page: i64) -> Result<(i64, i64), TrpcError> {
    if page < 1 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "page must be >= 1")
            .with_zod_field_error("page", "Number must be greater than or equal to 1"));
    }
    if !(1..=200).contains(&per_page) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "perPage must be between 1 and 200")
                .with_zod_field_error("perPage", "perPage must be between 1 and 200"),
        );
    }
    Ok((page, per_page))
}

fn validate_calendar_day(field: &str, value: &str) -> Result<(), TrpcError> {
    if !is_valid_calendar_day(value) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Expected a valid YYYY-MM-DD calendar day",
        )
        .with_zod_field_error(field, "Expected a valid YYYY-MM-DD calendar day"));
    }
    Ok(())
}

fn validate_year_month(value: &str) -> Result<(), TrpcError> {
    let bytes = value.as_bytes();
    let valid = bytes.len() == 7
        && bytes[0..4].iter().all(u8::is_ascii_digit)
        && bytes[4] == b'-'
        && bytes[5].is_ascii_digit()
        && bytes[6].is_ascii_digit()
        && matches!(
            &value[5..7],
            "01" | "02" | "03" | "04" | "05" | "06" | "07" | "08" | "09" | "10" | "11" | "12"
        );
    if !valid {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Expected YYYY-MM period")
                .with_zod_field_error("month", "Expected YYYY-MM period"),
        );
    }
    Ok(())
}

fn validate_country_code(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    if js_string_len(trimmed) != 2 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "countryCode must be 2 characters")
                .with_zod_field_error("countryCode", "String must contain exactly 2 character(s)"),
        );
    }
    Ok(trimmed.to_uppercase())
}

fn validate_bounded_reason(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if !(3..=500).contains(&len) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "reason must be 3 to 500 characters")
                .with_zod_field_error("reason", "Reason must be between 3 and 500 characters"),
        );
    }
    Ok(trimmed.to_string())
}

fn validate_positive_qty(field: &str, raw: f64) -> Result<f64, TrpcError> {
    if !raw.is_finite() || raw <= 0.0 || raw > 1_000_000_000.0 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid positive quantity")
                .with_zod_field_error(field, "Quantity must be positive and finite"),
        );
    }
    let rounded = round_pharmacy_qty(raw);
    if rounded <= 0.0 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Quantity is below the supported precision",
        )
        .with_zod_field_error(field, "Quantity is below the supported precision"));
    }
    Ok(rounded)
}

fn validate_trimmed_bounds(
    field: &str,
    raw: &str,
    min: usize,
    max: usize,
) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if len < min || len > max {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("{field} must be between {min} and {max} characters"),
        )
        .with_zod_field_error(
            field,
            &format!("Must be between {min} and {max} characters"),
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_non_empty_id(field: &str, raw: &str) -> Result<(), TrpcError> {
    if raw.is_empty() {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, format!("{field} is required"))
                .with_zod_field_error(field, "Required"),
        );
    }
    Ok(())
}

fn build_meta<'a>(
    tenant_id: &'a str,
    site_id: Option<&'a str>,
    user: &'a AuthUser,
    cmd: &'a ActiveCommand,
    operation_kind: &'a str,
) -> PharmacyCommandMeta<'a> {
    PharmacyCommandMeta {
        tenant_id,
        site_id,
        actor_id: &user.id,
        actor_role: &user.role,
        device_id: &cmd.device_id,
        operation_id: &cmd.envelope.operation_id,
        idempotency_key: &cmd.envelope.idempotency_key,
        operation_kind,
        reservation_id: &cmd.reservation_id,
        request_hash: &cmd.request_hash,
        identity: cmd.identity(),
    }
}

fn extract_str_field<'a>(raw: &'a Option<Value>, key: &str) -> Option<&'a str> {
    raw.as_ref()
        .and_then(|v| v.get(key))
        .and_then(Value::as_str)
}

fn parse_input<T: for<'de> Deserialize<'de>>(
    raw: Option<Value>,
    procedure: &str,
) -> Result<T, TrpcError> {
    let val = raw.ok_or_else(|| TrpcError::new(TrpcCode::BadRequest, "Input is required"))?;
    serde_json::from_value(val).map_err(|e| {
        TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid {procedure} input: {e}"),
        )
    })
}

fn parse_optional_input<T: for<'de> Deserialize<'de> + Default>(
    raw: Option<Value>,
    procedure: &str,
) -> Result<T, TrpcError> {
    match raw {
        None | Some(Value::Null) => Ok(T::default()),
        Some(v) => serde_json::from_value(v).map_err(|e| {
            TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid {procedure} input: {e}"),
            )
        }),
    }
}

// ============================================================================
// 1. pharmacy.context
// ============================================================================

pub async fn context(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "pharmacy.context", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let site_id = ctx.site_id.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            get_pharmacy_context(conn, &tenant_id, &user.id, site_id.as_deref()).map_err(map_err)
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

// ============================================================================
// 2. pharmacy.checkoutRequirements
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CheckoutItemRaw {
    product_id: String,
    quantity: f64,
    unit_equivalence: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CheckoutRequirementsRaw {
    #[serde(default)]
    customer_id: Option<String>,
    items: Vec<CheckoutItemRaw>,
}

pub async fn checkout_requirements(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_cashier_manager_or_admin(state, ctx, "pharmacy.checkoutRequirements", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: CheckoutRequirementsRaw =
        match parse_input(raw_input, "pharmacy.checkoutRequirements") {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if let Some(ref cid) = parsed.customer_id
        && cid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "customerId cannot be empty",
        )
        .with_zod_field_error("customerId", "String must contain at least 1 character(s)")));
    }
    if parsed.items.is_empty() || parsed.items.len() > 200 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "items must contain between 1 and 200 lines",
        )
        .with_zod_field_error("items", "Must contain between 1 and 200 items")));
    }
    let mut items = Vec::with_capacity(parsed.items.len());
    for item in parsed.items {
        if let Err(err) = validate_non_empty_id("productId", &item.product_id) {
            return ProcedureOutcome::Handled(Err(err));
        }
        let qty = match validate_positive_qty("quantity", item.quantity) {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
        let eqv = match validate_positive_qty("unitEquivalence", item.unit_equivalence) {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
        items.push(CheckoutRequirementLineInput {
            product_id: item.product_id,
            quantity: qty,
            unit_equivalence: eqv,
        });
    }

    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before checking pharmacy sale requirements",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED")));
    };

    let req_input = CheckoutRequirementsInput {
        customer_id: parsed.customer_id,
        items,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            get_pharmacy_checkout_requirements(conn, &tenant_id, &site_id, &user.id, &req_input)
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

// ============================================================================
// 3. pharmacy.genericAlternatives
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GenericAlternativesRaw {
    product_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default = "default_tier")]
    price_tier: i64,
    #[serde(default = "default_alt_limit")]
    limit: i64,
}

pub async fn generic_alternatives(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (_, tenant_id) = match require_cashier_manager_or_admin(
        state,
        ctx,
        "pharmacy.genericAlternatives",
        req_site,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: GenericAlternativesRaw =
        match parse_input(raw_input, "pharmacy.genericAlternatives") {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if let Err(err) = validate_non_empty_id("productId", &parsed.product_id) {
        return ProcedureOutcome::Handled(Err(err));
    }
    if parsed.site_id.as_deref().is_some_and(str::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "Required")));
    }
    if !matches!(parsed.price_tier, 1..=3) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "priceTier must be 1, 2, or 3",
        )
        .with_zod_field_error("priceTier", "Expected 1, 2, or 3")));
    }
    if !(1..=5).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 5",
        )
        .with_zod_field_error("limit", "Must be between 1 and 5")));
    }

    let explicit_site = parsed.site_id.clone();
    let Some(site_id) = parsed.site_id.or_else(|| ctx.site_id.clone()) else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before looking up generic alternatives",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED")));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = explicit_site {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            list_pharmacy_generic_alternatives(
                conn,
                &tenant_id,
                &site_id,
                &parsed.product_id,
                parsed.price_tier,
                parsed.limit as usize,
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

// ============================================================================
// 4-6. Professional Authorizations
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListAuthorizationsRaw {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    user_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default = "default_true")]
    active_only: bool,
}

impl Default for ListAuthorizationsRaw {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: 50,
            user_id: None,
            site_id: None,
            active_only: true,
        }
    }
}

pub async fn list_authorizations(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.listAuthorizations", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ListAuthorizationsRaw =
        match parse_optional_input(raw_input, "pharmacy.listAuthorizations") {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let (page, per_page) = match validate_pagination(parsed.page, parsed.per_page) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if parsed.user_id.as_deref().is_some_and(str::is_empty)
        || parsed.site_id.as_deref().is_some_and(str::is_empty)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Filter IDs cannot be empty",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = parsed.site_id {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            list_pharmacy_authorizations(
                conn,
                &tenant_id,
                parsed.user_id.as_deref(),
                parsed.site_id.as_deref(),
                parsed.active_only,
                page,
                per_page,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateAuthorizationRaw {
    user_id: String,
    #[serde(default)]
    site_id: Option<String>,
    country_code: String,
    credential_type: String,
    credential: String,
    valid_from: String,
    #[serde(default)]
    valid_until: Option<String>,
}

pub async fn create_authorization(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (user, tenant_id) =
        match require_admin(state, ctx, "pharmacy.createAuthorization", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.createAuthorization",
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

    let validated = (|| -> Result<CreateAuthorizationInput, TrpcError> {
        let parsed: CreateAuthorizationRaw =
            parse_input(raw_input, "pharmacy.createAuthorization")?;
        validate_non_empty_id("userId", &parsed.user_id)?;
        if parsed.site_id.as_deref().is_some_and(str::is_empty) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "siteId cannot be empty")
                    .with_zod_field_error("siteId", "Required"),
            );
        }
        let country_code = validate_country_code(&parsed.country_code)?;
        let credential_type =
            validate_trimmed_bounds("credentialType", &parsed.credential_type, 2, 80)?;
        let credential = validate_trimmed_bounds("credential", &parsed.credential, 3, 160)?;
        validate_calendar_day("validFrom", &parsed.valid_from)?;
        if let Some(ref vu) = parsed.valid_until {
            validate_calendar_day("validUntil", vu)?;
            if vu.as_str() < parsed.valid_from.as_str() {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Authorization end date cannot be before its start date",
                )
                .with_zod_field_error(
                    "validUntil",
                    "Authorization end date cannot be before its start date",
                ));
            }
        }
        Ok(CreateAuthorizationInput {
            user_id: parsed.user_id,
            site_id: parsed.site_id,
            country_code,
            credential_type,
            credential,
            valid_from: parsed.valid_from,
            valid_until: parsed.valid_until,
        })
    })();

    let cmd_input = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.createAuthorization",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = cmd_input.site_id {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.createAuthorization",
            );
            create_pharmacy_authorization(conn, &meta, anchor.as_ref(), &cmd_input).map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.createAuthorization",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.authorization.create",
                        resource_type: "pharmacy_authorization",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.createAuthorization",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IdReasonRaw {
    id: String,
    reason: String,
}

pub async fn revoke_authorization(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "pharmacy.revokeAuthorization", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.revokeAuthorization",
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

    let validated = (|| -> Result<(String, String), TrpcError> {
        let parsed: IdReasonRaw = parse_input(raw_input, "pharmacy.revokeAuthorization")?;
        validate_non_empty_id("id", &parsed.id)?;
        let reason = validate_bounded_reason(&parsed.reason)?;
        Ok((parsed.id, reason))
    })();
    let (id, reason) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.revokeAuthorization",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.revokeAuthorization",
            );
            revoke_pharmacy_authorization(conn, &meta, anchor.as_ref(), &id, &reason)
                .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.revokeAuthorization",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.authorization.revoke",
                        resource_type: "pharmacy_authorization",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.revokeAuthorization",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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
// 7-10. Prescription Evidence
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListEvidenceRaw {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    product_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    customer_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    status: Option<String>,
}

impl Default for ListEvidenceRaw {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: 50,
            product_id: None,
            customer_id: None,
            status: None,
        }
    }
}

pub async fn list_evidence(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "pharmacy.listEvidence", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListEvidenceRaw = match parse_optional_input(raw_input, "pharmacy.listEvidence") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (page, per_page) = match validate_pagination(parsed.page, parsed.per_page) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if parsed.product_id.as_deref().is_some_and(str::is_empty)
        || parsed.customer_id.as_deref().is_some_and(str::is_empty)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Filter IDs cannot be empty",
        )));
    }
    if let Some(ref st) = parsed.status
        && !matches!(st.as_str(), "pending" | "approved" | "consumed" | "revoked")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid evidence status",
        )
        .with_zod_field_error("status", "Invalid enum value")));
    }

    let site_id = ctx.site_id.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_pharmacy_evidence(
                conn,
                &tenant_id,
                site_id.as_deref(),
                parsed.product_id.as_deref(),
                parsed.customer_id.as_deref(),
                parsed.status.as_deref(),
                page,
                per_page,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordEvidenceRaw {
    product_id: String,
    customer_id: String,
    reference: String,
    #[serde(default)]
    prescriber_name: Option<String>,
    #[serde(default)]
    prescriber_credential: Option<String>,
    #[serde(default)]
    buyer_document: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    authorized_quantity: f64,
    valid_from: String,
    expires_at: String,
}

pub async fn record_evidence(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_cashier_manager_or_admin(state, ctx, "pharmacy.recordEvidence", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.recordEvidence",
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

    let validated = (|| -> Result<RecordEvidenceInput, TrpcError> {
        let parsed: RecordEvidenceRaw = parse_input(raw_input, "pharmacy.recordEvidence")?;
        validate_non_empty_id("productId", &parsed.product_id)?;
        validate_non_empty_id("customerId", &parsed.customer_id)?;
        let reference = validate_trimmed_bounds("reference", &parsed.reference, 2, 200)?;
        let prescriber_name = match parsed.prescriber_name {
            Some(s) => Some(validate_trimmed_bounds("prescriberName", &s, 2, 160)?),
            None => None,
        };
        let prescriber_credential = match parsed.prescriber_credential {
            Some(s) => Some(validate_trimmed_bounds("prescriberCredential", &s, 2, 160)?),
            None => None,
        };
        let buyer_document = match parsed.buyer_document {
            Some(s) => Some(validate_trimmed_bounds("buyerDocument", &s, 2, 120)?),
            None => None,
        };
        let notes = match parsed.notes {
            Some(s) => Some(validate_trimmed_bounds("notes", &s, 0, 500)?),
            None => None,
        };
        let authorized_quantity =
            validate_positive_qty("authorizedQuantity", parsed.authorized_quantity)?;
        validate_calendar_day("validFrom", &parsed.valid_from)?;
        validate_calendar_day("expiresAt", &parsed.expires_at)?;
        if parsed.expires_at.as_str() < parsed.valid_from.as_str() {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Prescription expiry cannot be before its start date",
            )
            .with_zod_field_error(
                "expiresAt",
                "Prescription expiry cannot be before its start date",
            ));
        }
        Ok(RecordEvidenceInput {
            product_id: parsed.product_id,
            customer_id: parsed.customer_id,
            reference,
            prescriber_name,
            prescriber_credential,
            buyer_document,
            notes,
            authorized_quantity,
            valid_from: parsed.valid_from,
            expires_at: parsed.expires_at,
        })
    })();

    let cmd_input = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.recordEvidence",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.recordEvidence",
            );
            record_pharmacy_evidence(conn, &meta, anchor.as_ref(), &cmd_input).map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.recordEvidence",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.evidence.record",
                        resource_type: "pharmacy_prescription_evidence",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.recordEvidence",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IdOnlyRaw {
    id: String,
}

pub async fn approve_evidence(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_cashier_manager_or_admin(state, ctx, "pharmacy.approveEvidence", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.approveEvidence",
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

    let validated = (|| -> Result<String, TrpcError> {
        let parsed: IdOnlyRaw = parse_input(raw_input, "pharmacy.approveEvidence")?;
        validate_non_empty_id("id", &parsed.id)?;
        Ok(parsed.id)
    })();
    let id = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.approveEvidence",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.approveEvidence",
            );
            approve_pharmacy_evidence(conn, &meta, anchor.as_ref(), &id).map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.approveEvidence",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.evidence.approve",
                        resource_type: "pharmacy_prescription_evidence",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.approveEvidence",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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

pub async fn revoke_evidence(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.revokeEvidence", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.revokeEvidence",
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

    let validated = (|| -> Result<(String, String), TrpcError> {
        let parsed: IdReasonRaw = parse_input(raw_input, "pharmacy.revokeEvidence")?;
        validate_non_empty_id("id", &parsed.id)?;
        let reason = validate_bounded_reason(&parsed.reason)?;
        Ok((parsed.id, reason))
    })();
    let (id, reason) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.revokeEvidence",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.revokeEvidence",
            );
            revoke_pharmacy_evidence(conn, &meta, anchor.as_ref(), &id, &reason).map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.revokeEvidence",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.evidence.revoke",
                        resource_type: "pharmacy_prescription_evidence",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.revokeEvidence",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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
// 11-15. Recalls & Affected Sales
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListRecallsRaw {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    status: Option<String>,
}

impl Default for ListRecallsRaw {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: 50,
            status: None,
        }
    }
}

pub async fn list_recalls(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "pharmacy.listRecalls", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListRecallsRaw = match parse_optional_input(raw_input, "pharmacy.listRecalls") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (page, per_page) = match validate_pagination(parsed.page, parsed.per_page) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Some(ref st) = parsed.status
        && !matches!(st.as_str(), "active" | "closed")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid recall status",
        )
        .with_zod_field_error("status", "Expected active or closed")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_pharmacy_recalls(conn, &tenant_id, parsed.status.as_deref(), page, per_page)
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct IdPaginatedRaw {
    id: String,
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
}

pub async fn get_recall(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "pharmacy.getRecall", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: IdPaginatedRaw = match parse_input(raw_input, "pharmacy.getRecall") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = validate_non_empty_id("id", &parsed.id) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let (page, per_page) = match validate_pagination(parsed.page, parsed.per_page) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            get_pharmacy_recall(conn, &tenant_id, &parsed.id, page, per_page).map_err(map_err)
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

pub async fn affected_sales(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.affectedSales", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: IdPaginatedRaw = match parse_input(raw_input, "pharmacy.affectedSales") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = validate_non_empty_id("id", &parsed.id) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let (page, per_page) = match validate_pagination(parsed.page, parsed.per_page) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let include_customer_identity = user.role == "admin";
    let paired_site_id = ctx.paired_site_id.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_recall_affected_sales(
                conn,
                &tenant_id,
                &parsed.id,
                page,
                per_page,
                include_customer_identity,
                paired_site_id.as_deref(),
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateRecallRaw {
    scope_type: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    product_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    lot_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    provider_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    sanitary_registration: Option<String>,
    reason: String,
}

pub async fn create_recall(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.createRecall", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.createRecall",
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

    let validated = (|| -> Result<CreateRecallInput, TrpcError> {
        let parsed: CreateRecallRaw = parse_input(raw_input, "pharmacy.createRecall")?;
        if !matches!(
            parsed.scope_type.as_str(),
            "product" | "lot" | "provider" | "sanitary_registration"
        ) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid recall scopeType")
                    .with_zod_field_error("scopeType", "Invalid enum value"),
            );
        }
        if parsed.product_id.as_deref().is_some_and(str::is_empty)
            || parsed.lot_id.as_deref().is_some_and(str::is_empty)
            || parsed.provider_id.as_deref().is_some_and(str::is_empty)
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Recall identifier cannot be empty",
            ));
        }
        let sanitary_registration = match parsed.sanitary_registration {
            Some(s) => Some(validate_trimmed_bounds("sanitaryRegistration", &s, 1, 160)?),
            None => None,
        };
        let present_count = usize::from(parsed.product_id.is_some())
            + usize::from(parsed.lot_id.is_some())
            + usize::from(parsed.provider_id.is_some())
            + usize::from(sanitary_registration.is_some());
        let matches_scope = match parsed.scope_type.as_str() {
            "product" => parsed.product_id.is_some(),
            "lot" => parsed.lot_id.is_some(),
            "provider" => parsed.provider_id.is_some(),
            "sanitary_registration" => sanitary_registration.is_some(),
            _ => false,
        };
        if present_count != 1 || !matches_scope {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Recall scope must provide exactly its matching identifier",
            ));
        }
        let reason = validate_bounded_reason(&parsed.reason)?;
        Ok(CreateRecallInput {
            scope_type: parsed.scope_type,
            product_id: parsed.product_id,
            lot_id: parsed.lot_id,
            provider_id: parsed.provider_id,
            sanitary_registration,
            reason,
        })
    })();

    let cmd_input = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.createRecall",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.createRecall",
            );
            create_pharmacy_recall(conn, &meta, anchor.as_ref(), &cmd_input).map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.createRecall",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.recall.create",
                        resource_type: "pharmacy_recall",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.createRecall",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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

pub async fn close_recall(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "pharmacy.closeRecall", None)
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.closeRecall",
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

    let validated = (|| -> Result<(String, String), TrpcError> {
        let parsed: IdReasonRaw = parse_input(raw_input, "pharmacy.closeRecall")?;
        validate_non_empty_id("id", &parsed.id)?;
        let reason = validate_bounded_reason(&parsed.reason)?;
        Ok((parsed.id, reason))
    })();
    let (id, reason) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.closeRecall",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.closeRecall",
            );
            close_pharmacy_recall(conn, &meta, anchor.as_ref(), &id, &reason).map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.closeRecall",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.recall.close",
                        resource_type: "pharmacy_recall",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) =
                    finish_critical_command_err(&db, &tenant_id, "pharmacy.closeRecall", &cmd, &err)
                {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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
// 16-17. Lot Transitions & Destruction
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TransitionLotRaw {
    lot_id: String,
    action: String,
    reason: String,
}

pub async fn transition_lot(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.transitionLot", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.transitionLot",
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

    let validated = (|| -> Result<(String, String, String), TrpcError> {
        let parsed: TransitionLotRaw = parse_input(raw_input, "pharmacy.transitionLot")?;
        validate_non_empty_id("lotId", &parsed.lot_id)?;
        if !matches!(
            parsed.action.as_str(),
            "quarantine" | "release" | "expiration" | "cold_chain_incident"
        ) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid lot transition action")
                    .with_zod_field_error("action", "Invalid enum value"),
            );
        }
        let reason = validate_bounded_reason(&parsed.reason)?;
        Ok((parsed.lot_id, parsed.action, reason))
    })();
    let (lot_id, action, reason) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.transitionLot",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.transitionLot",
            );
            transition_pharmacy_lot(conn, &meta, anchor.as_ref(), &lot_id, &action, &reason)
                .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.transitionLot",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.lot.transition",
                        resource_type: "inventory_lot",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.transitionLot",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DestroyLotRaw {
    lot_id: String,
    quantity: f64,
    reason: String,
}

pub async fn destroy_lot(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "pharmacy.destroyLot", None)
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.destroyLot",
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

    let validated = (|| -> Result<(String, f64, String), TrpcError> {
        let parsed: DestroyLotRaw = parse_input(raw_input, "pharmacy.destroyLot")?;
        validate_non_empty_id("lotId", &parsed.lot_id)?;
        let qty = validate_positive_qty("quantity", parsed.quantity)?;
        let reason = validate_bounded_reason(&parsed.reason)?;
        Ok((parsed.lot_id, qty, reason))
    })();
    let (lot_id, quantity, reason) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.destroyLot",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.destroyLot",
            );
            destroy_pharmacy_lot(conn, &meta, anchor.as_ref(), &lot_id, quantity, &reason)
                .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.destroyLot",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.lot.destroy",
                        resource_type: "inventory_lot",
                        resource_id: out.lot_id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) =
                    finish_critical_command_err(&db, &tenant_id, "pharmacy.destroyLot", &cmd, &err)
                {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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
// 18-19. Regulated Lot Fractionation
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FractionateLotRaw {
    source_lot_id: String,
    target_product_id: String,
    source_quantity: f64,
    target_quantity: f64,
    reason: String,
}

pub async fn fractionate_lot(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.fractionateLot", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.fractionateLot",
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

    let validated = (|| -> Result<FractionateLotInput, TrpcError> {
        let parsed: FractionateLotRaw = parse_input(raw_input, "pharmacy.fractionateLot")?;
        validate_non_empty_id("sourceLotId", &parsed.source_lot_id)?;
        validate_non_empty_id("targetProductId", &parsed.target_product_id)?;
        let source_quantity = validate_positive_qty("sourceQuantity", parsed.source_quantity)?;
        let target_quantity = validate_positive_qty("targetQuantity", parsed.target_quantity)?;
        let reason = validate_bounded_reason(&parsed.reason)?;
        Ok(FractionateLotInput {
            source_lot_id: parsed.source_lot_id,
            target_product_id: parsed.target_product_id,
            source_quantity,
            target_quantity,
            reason,
        })
    })();
    let cmd_input = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.fractionateLot",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.fractionateLot",
            );
            fractionate_pharmacy_lot(conn, &meta, anchor.as_ref(), &cmd_input).map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.fractionateLot",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.lot.fractionate",
                        resource_type: "pharmacy_lot_fractionation",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.fractionateLot",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListFractionationsRaw {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
}

impl Default for ListFractionationsRaw {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: 50,
            site_id: None,
        }
    }
}

pub async fn list_fractionations(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.listFractionations", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ListFractionationsRaw =
        match parse_optional_input(raw_input, "pharmacy.listFractionations") {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let (page, per_page) = match validate_pagination(parsed.page, parsed.per_page) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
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
            list_pharmacy_fractionations(
                conn,
                &tenant_id,
                parsed.site_id.as_deref(),
                page,
                per_page,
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

// ============================================================================
// 20-22. Environmental Logs & Report
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecordEnvLogRaw {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    period: String,
    zone: String,
    temperature_c: f64,
    #[serde(default)]
    humidity_percent: Option<f64>,
    #[serde(default)]
    corrective_action: Option<String>,
    #[serde(default)]
    instrument_code: Option<String>,
    #[serde(default)]
    notes: Option<String>,
}

pub async fn record_environmental_log(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (user, tenant_id) = match require_cashier_manager_or_admin(
        state,
        ctx,
        "pharmacy.recordEnvironmentalLog",
        req_site,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.recordEnvironmentalLog",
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

    let validated = (|| -> Result<RecordEnvironmentalLogInput, TrpcError> {
        let parsed: RecordEnvLogRaw = parse_input(raw_input, "pharmacy.recordEnvironmentalLog")?;
        if parsed.site_id.as_deref().is_some_and(str::is_empty) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "siteId cannot be empty")
                    .with_zod_field_error("siteId", "Required"),
            );
        }
        if !matches!(parsed.period.as_str(), "morning" | "afternoon") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid period")
                .with_zod_field_error("period", "Expected morning or afternoon"));
        }
        if !matches!(parsed.zone.as_str(), "ambient" | "refrigerator") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid zone")
                .with_zod_field_error("zone", "Expected ambient or refrigerator"));
        }
        if !parsed.temperature_c.is_finite() || !(-40.0..=80.0).contains(&parsed.temperature_c) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "temperatureC must be between -40 and 80",
            )
            .with_zod_field_error("temperatureC", "Must be between -40 and 80"));
        }
        if let Some(h) = parsed.humidity_percent
            && (!h.is_finite() || !(0.0..=100.0).contains(&h))
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "humidityPercent must be between 0 and 100",
            )
            .with_zod_field_error("humidityPercent", "Must be between 0 and 100"));
        }
        let corrective_action = match parsed.corrective_action {
            Some(s) => Some(validate_trimmed_bounds("correctiveAction", &s, 0, 500)?),
            None => None,
        };
        let instrument_code = match parsed.instrument_code {
            Some(s) => Some(validate_trimmed_bounds("instrumentCode", &s, 0, 120)?),
            None => None,
        };
        let notes = match parsed.notes {
            Some(s) => Some(validate_trimmed_bounds("notes", &s, 0, 500)?),
            None => None,
        };
        Ok(RecordEnvironmentalLogInput {
            site_id: parsed.site_id,
            period: parsed.period,
            zone: parsed.zone,
            temperature_c: parsed.temperature_c,
            humidity_percent: parsed.humidity_percent,
            corrective_action,
            instrument_code,
            notes,
        })
    })();
    let cmd_input = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.recordEnvironmentalLog",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = cmd_input.site_id {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.recordEnvironmentalLog",
            );
            record_pharmacy_environmental_log(conn, &meta, anchor.as_ref(), &cmd_input)
                .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.recordEnvironmentalLog",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.environmental_log.record",
                        resource_type: "pharmacy_environmental_log",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.recordEnvironmentalLog",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListEnvLogsRaw {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    from_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    to_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    zone: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    only_deviations: Option<bool>,
}

impl Default for ListEnvLogsRaw {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: 50,
            site_id: None,
            from_date: None,
            to_date: None,
            zone: None,
            only_deviations: None,
        }
    }
}

pub async fn list_environmental_logs(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (_, tenant_id) = match require_cashier_manager_or_admin(
        state,
        ctx,
        "pharmacy.listEnvironmentalLogs",
        req_site,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListEnvLogsRaw =
        match parse_optional_input(raw_input, "pharmacy.listEnvironmentalLogs") {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let (page, per_page) = match validate_pagination(parsed.page, parsed.per_page) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if parsed.site_id.as_deref().is_some_and(str::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )));
    }
    if let Some(ref d) = parsed.from_date
        && let Err(err) = validate_calendar_day("fromDate", d)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Some(ref d) = parsed.to_date
        && let Err(err) = validate_calendar_day("toDate", d)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Some(ref z) = parsed.zone
        && !matches!(z.as_str(), "ambient" | "refrigerator")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid environmental zone",
        )));
    }

    let explicit_site = parsed.site_id.clone();
    let Some(site_id) = parsed.site_id.or_else(|| ctx.site_id.clone()) else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before reading environmental logs",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED")));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = explicit_site {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            list_pharmacy_environmental_logs(
                conn,
                &tenant_id,
                &site_id,
                parsed.from_date.as_deref(),
                parsed.to_date.as_deref(),
                parsed.zone.as_deref(),
                parsed.only_deviations.unwrap_or(false),
                page,
                per_page,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EnvReportRaw {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    from_date: String,
    to_date: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    zone: Option<String>,
}

pub async fn get_environmental_report(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.getEnvironmentalReport", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: EnvReportRaw = match parse_input(raw_input, "pharmacy.getEnvironmentalReport") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if parsed.site_id.as_deref().is_some_and(str::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )));
    }
    if let Err(err) = validate_calendar_day("fromDate", &parsed.from_date) {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Err(err) = validate_calendar_day("toDate", &parsed.to_date) {
        return ProcedureOutcome::Handled(Err(err));
    }
    if parsed.to_date.as_str() < parsed.from_date.as_str() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "End date cannot be before start date",
        )
        .with_zod_field_error("toDate", "End date cannot be before start date")));
    }
    if let Some(ref z) = parsed.zone
        && !matches!(z.as_str(), "ambient" | "refrigerator")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid environmental zone",
        )));
    }

    let explicit_site = parsed.site_id.clone();
    let Some(site_id) = parsed.site_id.or_else(|| ctx.site_id.clone()) else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before generating environmental report",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED")));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = explicit_site {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            get_pharmacy_environmental_report(
                conn,
                &tenant_id,
                &site_id,
                &parsed.from_date,
                &parsed.to_date,
                parsed.zone.as_deref(),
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

// ============================================================================
// 23-24. INVIMA / CUM Official Catalog
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct InvimaRowRaw {
    cum_code: String,
    product_name: String,
    active_ingredient: String,
    #[serde(default)]
    concentration: Option<String>,
    #[serde(default)]
    dosage_form: Option<String>,
    #[serde(default)]
    administration_route: Option<String>,
    #[serde(default)]
    presentation: Option<String>,
    #[serde(default)]
    doses_per_pack: Option<i64>,
    #[serde(default)]
    manufacturer: Option<String>,
    #[serde(default)]
    authorization_holder: Option<String>,
    sanitary_registration: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    registration_status: Option<String>,
    #[serde(default)]
    registration_expires_at: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    classification: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ImportInvimaRaw {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    csv_text: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    rows: Option<Vec<InvimaRowRaw>>,
    #[serde(default)]
    sync_matching_products: bool,
}

pub async fn import_invima_catalog(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.importInvimaCatalog", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ImportInvimaRaw = match parse_input(raw_input, "pharmacy.importInvimaCatalog") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    if let Some(ref csv) = parsed.csv_text {
        let len = js_string_len(csv);
        if len == 0 || len > 2_000_000 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "csvText must be between 1 and 2,000,000 characters",
            )
            .with_zod_field_error("csvText", "Invalid length")));
        }
    }
    let has_csv = parsed
        .csv_text
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_rows = parsed.rows.as_ref().is_some_and(|r| !r.is_empty());
    if !has_csv && !has_rows {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Provide csvText or at least one INVIMA catalog row",
        )));
    }
    let validated_rows = if let Some(raw_rows) = parsed.rows {
        if raw_rows.len() > 2_000 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "rows cannot exceed 2,000 entries",
            )
            .with_zod_field_error("rows", "Array must contain at most 2000 element(s)")));
        }
        let mut out = Vec::with_capacity(raw_rows.len());
        for row in raw_rows {
            let entry = (|| -> Result<InvimaCatalogRowInput, TrpcError> {
                let cum_code = validate_trimmed_bounds("cumCode", &row.cum_code, 2, 80)?;
                let product_name =
                    validate_trimmed_bounds("productName", &row.product_name, 1, 255)?;
                let active_ingredient =
                    validate_trimmed_bounds("activeIngredient", &row.active_ingredient, 1, 255)?;
                let concentration = match row.concentration {
                    Some(s) => Some(validate_trimmed_bounds("concentration", &s, 0, 120)?),
                    None => None,
                };
                let dosage_form = match row.dosage_form {
                    Some(s) => Some(validate_trimmed_bounds("dosageForm", &s, 0, 120)?),
                    None => None,
                };
                let administration_route = match row.administration_route {
                    Some(s) => Some(validate_trimmed_bounds("administrationRoute", &s, 0, 120)?),
                    None => None,
                };
                let presentation = match row.presentation {
                    Some(s) => Some(validate_trimmed_bounds("presentation", &s, 0, 255)?),
                    None => None,
                };
                if let Some(d) = row.doses_per_pack
                    && !(1..=10_000).contains(&d)
                {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "dosesPerPack must be between 1 and 10,000",
                    )
                    .with_zod_field_error("dosesPerPack", "Must be between 1 and 10000"));
                }
                let manufacturer = match row.manufacturer {
                    Some(s) => Some(validate_trimmed_bounds("manufacturer", &s, 0, 255)?),
                    None => None,
                };
                let authorization_holder = match row.authorization_holder {
                    Some(s) => Some(validate_trimmed_bounds("authorizationHolder", &s, 0, 255)?),
                    None => None,
                };
                let sanitary_registration = validate_trimmed_bounds(
                    "sanitaryRegistration",
                    &row.sanitary_registration,
                    2,
                    160,
                )?;
                let registration_status = match row.registration_status {
                    Some(s) => {
                        if !matches!(
                            s.as_str(),
                            "vigente"
                                | "en_tramite_renovacion"
                                | "vencido"
                                | "cancelado"
                                | "suspendido"
                        ) {
                            return Err(TrpcError::new(
                                TrpcCode::BadRequest,
                                "Invalid registrationStatus",
                            )
                            .with_zod_field_error("registrationStatus", "Invalid enum value"));
                        }
                        s
                    }
                    None => "vigente".to_string(),
                };
                if let Some(ref exp) = row.registration_expires_at {
                    validate_calendar_day("registrationExpiresAt", exp)?;
                }
                let classification = match row.classification {
                    Some(s) => {
                        if !matches!(s.as_str(), "otc" | "prescription" | "controlled") {
                            return Err(TrpcError::new(
                                TrpcCode::BadRequest,
                                "Invalid classification",
                            )
                            .with_zod_field_error("classification", "Invalid enum value"));
                        }
                        s
                    }
                    None => "otc".to_string(),
                };
                Ok(InvimaCatalogRowInput {
                    cum_code,
                    product_name,
                    active_ingredient,
                    concentration,
                    dosage_form,
                    administration_route,
                    presentation,
                    doses_per_pack: row.doses_per_pack,
                    manufacturer,
                    authorization_holder,
                    sanitary_registration,
                    registration_status,
                    registration_expires_at: row.registration_expires_at,
                    classification,
                })
            })();
            match entry {
                Ok(v) => out.push(v),
                Err(err) => return ProcedureOutcome::Handled(Err(err)),
            }
        }
        Some(out)
    } else {
        None
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            import_pharmacy_invima_catalog(
                conn,
                &tenant_id,
                &user.id,
                anchor.as_ref(),
                parsed.csv_text.as_deref(),
                validated_rows,
                parsed.sync_matching_products,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SearchInvimaRaw {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    search: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    status: Option<String>,
}

impl Default for SearchInvimaRaw {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: 50,
            search: None,
            status: None,
        }
    }
}

pub async fn search_invima_catalog(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_cashier_manager_or_admin(state, ctx, "pharmacy.searchInvimaCatalog", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: SearchInvimaRaw =
        match parse_optional_input(raw_input, "pharmacy.searchInvimaCatalog") {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let (page, per_page) = match validate_pagination(parsed.page, parsed.per_page) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let search = match parsed.search {
        Some(s) => match validate_trimmed_bounds("search", &s, 0, 160) {
            Ok(v) => Some(v),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };
    if let Some(ref st) = parsed.status
        && !matches!(
            st.as_str(),
            "vigente" | "en_tramite_renovacion" | "vencido" | "cancelado" | "suspendido"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid INVIMA status",
        )
        .with_zod_field_error("status", "Invalid enum value")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            search_pharmacy_invima_catalog(
                conn,
                &tenant_id,
                search.as_deref(),
                parsed.status.as_deref(),
                page,
                per_page,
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

// ============================================================================
// 25-28. FNE Controlled Medicines
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListFneAuthorizationsRaw {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default = "default_true")]
    active_only: bool,
}

impl Default for ListFneAuthorizationsRaw {
    fn default() -> Self {
        Self {
            page: 1,
            per_page: 50,
            site_id: None,
            active_only: true,
        }
    }
}

pub async fn list_fne_authorizations(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.listFneAuthorizations", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ListFneAuthorizationsRaw =
        match parse_optional_input(raw_input, "pharmacy.listFneAuthorizations") {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let (page, per_page) = match validate_pagination(parsed.page, parsed.per_page) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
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
            list_pharmacy_fne_authorizations(
                conn,
                &tenant_id,
                parsed.site_id.as_deref(),
                parsed.active_only,
                page,
                per_page,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateFneAuthorizationRaw {
    #[serde(default)]
    site_id: Option<String>,
    country_code: String,
    resolution_number: String,
    issuing_authority: String,
    responsible_user_id: String,
    valid_from: String,
    #[serde(default)]
    valid_until: Option<String>,
}

pub async fn create_fne_authorization(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (user, tenant_id) =
        match require_admin(state, ctx, "pharmacy.createFneAuthorization", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.createFneAuthorization",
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

    let validated = (|| -> Result<CreateFneAuthorizationInput, TrpcError> {
        let parsed: CreateFneAuthorizationRaw =
            parse_input(raw_input, "pharmacy.createFneAuthorization")?;
        if parsed.site_id.as_deref().is_some_and(str::is_empty) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "siteId cannot be empty")
                    .with_zod_field_error("siteId", "Required"),
            );
        }
        let country_code = validate_country_code(&parsed.country_code)?;
        let resolution_number =
            validate_trimmed_bounds("resolutionNumber", &parsed.resolution_number, 3, 160)?;
        let issuing_authority =
            validate_trimmed_bounds("issuingAuthority", &parsed.issuing_authority, 3, 200)?;
        validate_non_empty_id("responsibleUserId", &parsed.responsible_user_id)?;
        validate_calendar_day("validFrom", &parsed.valid_from)?;
        if let Some(ref vu) = parsed.valid_until {
            validate_calendar_day("validUntil", vu)?;
            if vu.as_str() < parsed.valid_from.as_str() {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "FNE authorization end date cannot be before its start date",
                )
                .with_zod_field_error(
                    "validUntil",
                    "FNE authorization end date cannot be before its start date",
                ));
            }
        }
        Ok(CreateFneAuthorizationInput {
            site_id: parsed.site_id,
            country_code,
            resolution_number,
            issuing_authority,
            responsible_user_id: parsed.responsible_user_id,
            valid_from: parsed.valid_from,
            valid_until: parsed.valid_until,
        })
    })();
    let cmd_input = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.createFneAuthorization",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = cmd_input.site_id {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.createFneAuthorization",
            );
            create_pharmacy_fne_authorization(conn, &meta, anchor.as_ref(), &cmd_input)
                .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.createFneAuthorization",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.fne_authorization.create",
                        resource_type: "pharmacy_fne_authorization",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.createFneAuthorization",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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

pub async fn revoke_fne_authorization(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "pharmacy.revokeFneAuthorization", None)
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "pharmacy.revokeFneAuthorization",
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

    let validated = (|| -> Result<(String, String), TrpcError> {
        let parsed: IdReasonRaw = parse_input(raw_input, "pharmacy.revokeFneAuthorization")?;
        validate_non_empty_id("id", &parsed.id)?;
        let reason = validate_bounded_reason(&parsed.reason)?;
        Ok((parsed.id, reason))
    })();
    let (id, reason) = match validated {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "pharmacy.revokeFneAuthorization",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let site_id = ctx.site_id.clone();
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let exec = db.with_conn(|conn| {
            let meta = build_meta(
                &tenant_id,
                site_id.as_deref(),
                &user,
                &cmd,
                "pharmacy.revokeFneAuthorization",
            );
            revoke_pharmacy_fne_authorization(conn, &meta, anchor.as_ref(), &id, &reason)
                .map_err(map_err)
        });
        match exec {
            Ok(out) => {
                let val = serde_json::to_value(&out)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "pharmacy.revokeFneAuthorization",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "pharmacy.fne_authorization.revoke",
                        resource_type: "pharmacy_fne_authorization",
                        resource_id: out.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(cached) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "pharmacy.revokeFneAuthorization",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(cached));
                }
                Err(err.for_command())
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FneMonthlyReportRaw {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    month: String,
}

pub async fn get_fne_monthly_report(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let req_site = extract_str_field(&raw_input, "siteId");
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.getFneMonthlyReport", req_site) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: FneMonthlyReportRaw = match parse_input(raw_input, "pharmacy.getFneMonthlyReport") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if parsed.site_id.as_deref().is_some_and(str::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )));
    }
    if let Err(err) = validate_year_month(&parsed.month) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let explicit_site = parsed.site_id.clone();
    let Some(site_id) = parsed.site_id.or_else(|| ctx.site_id.clone()) else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before generating the FNE monthly report",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED")));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = explicit_site {
                ensure_site_sync(conn, &tenant_id, sid)?;
            }
            get_pharmacy_fne_monthly_report(conn, &tenant_id, &site_id, &parsed.month)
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

// ============================================================================
// 29-31. Customer Allergies
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListAllergiesRaw {
    customer_id: String,
}

pub async fn list_customer_allergies(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_cashier_manager_or_admin(
        state,
        ctx,
        "pharmacy.listCustomerAllergies",
        None,
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListAllergiesRaw = match parse_input(raw_input, "pharmacy.listCustomerAllergies") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = validate_non_empty_id("customerId", &parsed.customer_id) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_pharmacy_customer_allergies(conn, &tenant_id, &parsed.customer_id).map_err(map_err)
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AddAllergyRaw {
    customer_id: String,
    active_ingredient: String,
    #[serde(default = "default_severity")]
    severity: String,
    #[serde(default)]
    notes: Option<String>,
}

pub async fn add_customer_allergy(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_cashier_manager_or_admin(state, ctx, "pharmacy.addCustomerAllergy", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: AddAllergyRaw = match parse_input(raw_input, "pharmacy.addCustomerAllergy") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = validate_non_empty_id("customerId", &parsed.customer_id) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let active_ingredient =
        match validate_trimmed_bounds("activeIngredient", &parsed.active_ingredient, 2, 200) {
            Ok(v) => v,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if !matches!(parsed.severity.as_str(), "mild" | "moderate" | "severe") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid allergy severity",
        )
        .with_zod_field_error("severity", "Expected mild, moderate, or severe")));
    }
    let notes = match parsed.notes {
        Some(s) => match validate_trimmed_bounds("notes", &s, 0, 400) {
            Ok(v) => Some(v),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            add_pharmacy_customer_allergy(
                conn,
                &tenant_id,
                &user.id,
                anchor.as_ref(),
                &AddCustomerAllergyInput {
                    customer_id: &parsed.customer_id,
                    active_ingredient: &active_ingredient,
                    severity: &parsed.severity,
                    notes: notes.as_deref(),
                },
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

pub async fn remove_customer_allergy(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "pharmacy.removeCustomerAllergy", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: IdOnlyRaw = match parse_input(raw_input, "pharmacy.removeCustomerAllergy") {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if let Err(err) = validate_non_empty_id("id", &parsed.id) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            remove_pharmacy_customer_allergy(
                conn,
                &tenant_id,
                &user.id,
                anchor.as_ref(),
                &parsed.id,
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
