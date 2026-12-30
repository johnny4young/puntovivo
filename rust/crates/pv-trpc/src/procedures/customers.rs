//! Customer procedures: `customers.list`, `customers.search`, `customers.getById`,
//! `customers.create`, `customers.update`, `customers.exportPersonalData`,
//! `customers.previewPersonalDataDisposition`, `customers.disposePersonalData`,
//! and `customers.delete`.

use pv_db::customer_privacy::{
    CustomerPrivacyError, delete_unlinked_customer_in_tx, dispose_customer_personal_data_in_tx,
    export_customer_personal_data_in_tx, preview_customer_privacy_disposition,
};
use pv_db::customers::{
    CreateCustomerInput, CustomerMutationError, ListCustomersInput, UpdateCustomerInput,
    create_customer_tx, get_customer_by_id, list_customers, search_customers, update_customer_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListCustomersInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    search: Option<String>,
    is_active: Option<bool>,
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawGetCustomerInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSearchCustomersInput {
    q: String,
    #[serde(default = "default_search_limit")]
    limit: i64,
    is_active: Option<bool>,
}

fn default_search_limit() -> i64 {
    20
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListCustomersInput = match raw_input {
        None | Some(Value::Null) => RawListCustomersInput {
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
                    format!("Invalid customer list input: {err}"),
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

    let (_, tenant_id) = match require_tenant(&state.db, ctx, "customers.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListCustomersInput {
        page: parsed.page,
        per_page: parsed.per_page,
        search: parsed.search,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_customers(conn, &tenant_id, &input))?;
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
    let parsed: RawGetCustomerInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid customer id input: {err}"),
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

    let (_, tenant_id) = match require_tenant(&state.db, ctx, "customers.getById", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let customer = db
            .with_conn(|conn| get_customer_by_id(conn, &tenant_id, &id))?
            .ok_or_else(|| TrpcError::new(TrpcCode::NotFound, "Customer not found"))?;
        let val = serde_json::to_value(customer)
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

pub async fn search(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSearchCustomersInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid customer search input: {err}"),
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

    let (_, tenant_id) = match require_tenant(&state.db, ctx, "customers.search", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let q = parsed.q;
    let limit = parsed.limit;
    let is_active = parsed.is_active;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items =
            db.with_conn(|conn| search_customers(conn, &tenant_id, &q, limit, is_active))?;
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

fn default_is_active() -> bool {
    true
}

fn deserialize_tri_str<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn deserialize_tri_i64<'de, D>(deserializer: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn normalize_and_validate_email(raw: &str) -> Result<String, TrpcError> {
    if raw.chars().count() < 3 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid email address")
                .with_zod_field_error("email", "Invalid email address"),
        );
    }
    let normalized = raw.trim().to_ascii_lowercase();
    let mut parts = normalized.split('@');
    let local = parts.next().unwrap_or("");
    let domain = parts.next().unwrap_or("");
    let extra = parts.next();
    let valid = !local.is_empty()
        && !domain.is_empty()
        && extra.is_none()
        && !normalized.contains(char::is_whitespace)
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.');
    if !valid {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid email address")
                .with_zod_field_error("email", "Invalid email address"),
        );
    }
    Ok(normalized)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateCustomerInput {
    name: String,
    email: Option<String>,
    phone: Option<String>,
    address: Option<String>,
    city: Option<String>,
    state: Option<String>,
    postal_code: Option<String>,
    country: Option<String>,
    tax_id: Option<String>,
    identification_type_id: Option<String>,
    person_type_id: Option<String>,
    regime_type_id: Option<String>,
    client_type_id: Option<String>,
    commercial_activity_id: Option<String>,
    notes: Option<String>,
    credit_limit: Option<f64>,
    default_credit_term_days: Option<i64>,
    price_tier: Option<i64>,
    #[serde(default = "default_is_active")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateCustomerInput {
    id: String,
    version: i64,
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    email: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    phone: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    address: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    city: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    state: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    postal_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    country: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    tax_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    identification_type_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    person_type_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    regime_type_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    client_type_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    commercial_activity_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    notes: Option<Option<String>>,
    credit_limit: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_tri_i64")]
    default_credit_term_days: Option<Option<i64>>,
    price_tier: Option<i64>,
    is_active: Option<bool>,
}

fn map_customer_mutation_error(err: CustomerMutationError) -> TrpcError {
    match err {
        CustomerMutationError::NotFound => TrpcError::new(TrpcCode::NotFound, "Customer not found"),
        CustomerMutationError::StaleVersion { expected } => TrpcError::new(
            TrpcCode::Conflict,
            "This customer was modified by another user. Reload and try again.",
        )
        .with_error_code("STALE_VERSION")
        .with_details(json!({ "entity": "customer", "expectedVersion": expected })),
        CustomerMutationError::InvalidCatalog { label } => TrpcError::new(
            TrpcCode::BadRequest,
            format!("Selected {label} was not found or is inactive"),
        ),
        CustomerMutationError::Db(e) => TrpcError::from(e),
    }
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "customers.create", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Name is required",
            )
            .with_zod_field_error("name", "Name is required")));
        }
    };
    let parsed: RawCreateCustomerInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid customer create input: {err}"),
            )));
        }
    };
    if parsed.name.is_empty() || parsed.name.chars().count() > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name is required",
        )
        .with_zod_field_error("name", "Name is required")));
    }
    let email = match parsed.email {
        Some(ref raw) => match normalize_and_validate_email(raw) {
            Ok(norm) => Some(norm),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };
    if let Some(lim) = parsed.credit_limit
        && (!lim.is_finite() || lim < 0.0)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "creditLimit must be zero or greater",
        )
        .with_zod_field_error("creditLimit", "creditLimit must be zero or greater")));
    }
    if let Some(days) = parsed.default_credit_term_days
        && !(0..=3650).contains(&days)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "defaultCreditTermDays must be between 0 and 3650",
        )
        .with_zod_field_error(
            "defaultCreditTermDays",
            "defaultCreditTermDays must be between 0 and 3650",
        )));
    }
    if let Some(tier) = parsed.price_tier
        && !(1..=3).contains(&tier)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "priceTier must be 1, 2, or 3",
        )
        .with_zod_field_error("priceTier", "priceTier must be 1, 2, or 3")));
    }

    let input = CreateCustomerInput {
        name: parsed.name,
        email,
        phone: parsed.phone,
        address: parsed.address,
        city: parsed.city,
        state: parsed.state,
        postal_code: parsed.postal_code,
        country: parsed.country,
        tax_id: parsed.tax_id,
        identification_type_id: parsed.identification_type_id,
        person_type_id: parsed.person_type_id,
        regime_type_id: parsed.regime_type_id,
        client_type_id: parsed.client_type_id,
        commercial_activity_id: parsed.commercial_activity_id,
        notes: parsed.notes,
        credit_limit: parsed.credit_limit,
        default_credit_term_days: parsed.default_credit_term_days,
        price_tier: parsed.price_tier,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let created = db
            .with_conn(|conn| create_customer_tx(conn, &tenant_id, &input, &raw_val))
            .map_err(map_customer_mutation_error)?;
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

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "customers.update", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let parsed: RawUpdateCustomerInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid customer update input: {err}"),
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
    if parsed.version < 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "version must be non-negative",
        )
        .with_zod_field_error("version", "version must be non-negative")));
    }
    if let Some(ref n) = parsed.name
        && (n.is_empty() || n.chars().count() > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name must be between 1 and 255 characters",
        )
        .with_zod_field_error("name", "Name must be between 1 and 255 characters")));
    }
    let email = match parsed.email {
        None => None,
        Some(None) => Some(None),
        Some(Some(ref raw)) => match normalize_and_validate_email(raw) {
            Ok(norm) => Some(Some(norm)),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
    };
    if let Some(lim) = parsed.credit_limit
        && (!lim.is_finite() || lim < 0.0)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "creditLimit must be zero or greater",
        )
        .with_zod_field_error("creditLimit", "creditLimit must be zero or greater")));
    }
    if let Some(Some(days)) = parsed.default_credit_term_days
        && !(0..=3650).contains(&days)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "defaultCreditTermDays must be between 0 and 3650",
        )
        .with_zod_field_error(
            "defaultCreditTermDays",
            "defaultCreditTermDays must be between 0 and 3650",
        )));
    }
    if let Some(tier) = parsed.price_tier
        && !(1..=3).contains(&tier)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "priceTier must be 1, 2, or 3",
        )
        .with_zod_field_error("priceTier", "priceTier must be 1, 2, or 3")));
    }

    let input = UpdateCustomerInput {
        id: parsed.id,
        version: parsed.version,
        name: parsed.name,
        email,
        phone: parsed.phone,
        address: parsed.address,
        city: parsed.city,
        state: parsed.state,
        postal_code: parsed.postal_code,
        country: parsed.country,
        tax_id: parsed.tax_id,
        identification_type_id: parsed.identification_type_id,
        person_type_id: parsed.person_type_id,
        regime_type_id: parsed.regime_type_id,
        client_type_id: parsed.client_type_id,
        commercial_activity_id: parsed.commercial_activity_id,
        notes: parsed.notes,
        credit_limit: parsed.credit_limit,
        default_credit_term_days: parsed.default_credit_term_days,
        price_tier: parsed.price_tier,
        is_active: parsed.is_active,
    };
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let updated = db
            .with_conn(|conn| {
                update_customer_tx(conn, anchor.as_ref(), &tenant_id, &user.id, &input)
            })
            .map_err(map_customer_mutation_error)?;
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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StrictCustomerIdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DisposeCustomerPersonalDataInput {
    id: String,
    version: i64,
    confirmation: String,
}

fn map_privacy_error(err: CustomerPrivacyError) -> Option<TrpcError> {
    match err {
        CustomerPrivacyError::RequiresFastifyFallback => None,
        CustomerPrivacyError::NotFound => {
            Some(TrpcError::new(TrpcCode::NotFound, "Customer not found"))
        }
        CustomerPrivacyError::AlreadyAnonymized => Some(TrpcError::new(
            TrpcCode::Conflict,
            "Customer is already anonymized",
        )),
        CustomerPrivacyError::ConfirmationMismatch => Some(TrpcError::new(
            TrpcCode::BadRequest,
            "Confirmation does not match the customer name",
        )),
        CustomerPrivacyError::ActiveDeliveriesBlock => Some(
            TrpcError::new(
                TrpcCode::Conflict,
                "Customer has deliveries in progress; deliver or cancel them first",
            )
            .with_error_code("DELIVERY_ACTIVE_BLOCKS_PRIVACY_DISPOSAL"),
        ),
        CustomerPrivacyError::HasLinkedRecords => Some(TrpcError::new(
            TrpcCode::Conflict,
            "Customer has linked records and must use the privacy disposition flow",
        )),
        CustomerPrivacyError::StaleVersion { expected_version } => Some(
            TrpcError::new(
                TrpcCode::Conflict,
                "The customer record was modified by another session. Reload and try again.",
            )
            .with_error_code("STALE_VERSION")
            .with_details(json!({ "entity": "customer", "expectedVersion": expected_version })),
        ),
        CustomerPrivacyError::Db(e) => Some(TrpcError::from(e)),
    }
}

pub async fn export_personal_data(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "customers.exportPersonalData", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }
    let parsed: StrictCustomerIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid exportPersonalData input: {e}"),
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

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let id = parsed.id;
    let res = tokio::task::spawn_blocking(move || {
        db.with_immediate_tx(|tx| {
            export_customer_personal_data_in_tx(tx, anchor.as_ref(), &tenant_id, &user.id, &id)
        })
    })
    .await;

    match res {
        Ok(Ok(doc)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(doc))),
        Ok(Err(err)) => match map_privacy_error(err) {
            Some(e) => ProcedureOutcome::Handled(Err(e)),
            None => ProcedureOutcome::FallbackToFastify,
        },
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn preview_personal_data_disposition(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "customers.previewPersonalDataDisposition",
        None,
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }
    let parsed: StrictCustomerIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid previewPersonalDataDisposition input: {e}"),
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
    let id = parsed.id;
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| preview_customer_privacy_disposition(conn, &tenant_id, &id))
    })
    .await;

    match res {
        Ok(Ok(preview)) => match serde_json::to_value(preview) {
            Ok(v) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v))),
            Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                e.to_string(),
            ))),
        },
        Ok(Err(err)) => match map_privacy_error(err) {
            Some(e) => ProcedureOutcome::Handled(Err(e)),
            None => ProcedureOutcome::FallbackToFastify,
        },
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn dispose_personal_data(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_tenant(&state.db, ctx, "customers.disposePersonalData", None) {
            Ok(pair) => (pair.0.clone(), pair.1.to_string()),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }
    let parsed: DisposeCustomerPersonalDataInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid disposePersonalData input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID, version and confirmation are required",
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
    if parsed.version < 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "version must be non-negative",
        )
        .with_zod_field_error("version", "Number must be greater than or equal to 0")));
    }
    if parsed.confirmation.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Confirmation is required",
        )
        .with_zod_field_error("confirmation", "Confirmation is required")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let id = parsed.id;
    let version = parsed.version;
    let confirmation = parsed.confirmation;
    let res = tokio::task::spawn_blocking(move || {
        db.with_immediate_tx(|tx| {
            dispose_customer_personal_data_in_tx(
                tx,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &id,
                version,
                &confirmation,
            )
        })
    })
    .await;

    match res {
        Ok(Ok(out)) => match serde_json::to_value(out) {
            Ok(v) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v))),
            Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                e.to_string(),
            ))),
        },
        Ok(Err(err)) => match map_privacy_error(err) {
            Some(e) => ProcedureOutcome::Handled(Err(e)),
            None => ProcedureOutcome::FallbackToFastify,
        },
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn delete_customer(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "customers.delete", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }
    let parsed: RawGetCustomerInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid customer delete input: {e}"),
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

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let id = parsed.id;
    let res = tokio::task::spawn_blocking(move || {
        db.with_immediate_tx(|tx| {
            delete_unlinked_customer_in_tx(tx, anchor.as_ref(), &tenant_id, &user.id, &id)
        })
    })
    .await;

    match res {
        Ok(Ok(out)) => match serde_json::to_value(out) {
            Ok(v) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v))),
            Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                e.to_string(),
            ))),
        },
        Ok(Err(err)) => match map_privacy_error(err) {
            Some(e) => ProcedureOutcome::Handled(Err(e)),
            None => ProcedureOutcome::FallbackToFastify,
        },
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
