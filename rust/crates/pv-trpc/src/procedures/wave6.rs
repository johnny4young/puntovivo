//! Wave 6 procedures:
//! - `providers.{create,update,delete}`
//! - `purchases.{list,getById}`
//! - `orders.{list,getById}`

use pv_db::wave6::{
    CreateProviderArgs, ListOrdersInput, ListPurchasesInput, ProviderWriteError,
    UpdateProviderArgs, create_provider_tx, delete_provider_tx, get_order_record,
    get_purchase_record, list_orders, list_purchases, update_provider_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

fn default_true() -> bool {
    true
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

fn normalize_strict_email(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let valid = trimmed.len() >= 3
        && !trimmed.contains(char::is_whitespace)
        && trimmed.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty()
                && !domain.is_empty()
                && !domain.contains('@')
                && domain.contains('.')
                && !domain.starts_with('.')
                && !domain.ends_with('.')
        });
    if !valid {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid email address")
                .with_zod_field_error("email", "Invalid email address"),
        );
    }
    Ok(trimmed)
}

fn map_provider_write_err(err: ProviderWriteError) -> TrpcError {
    match err {
        ProviderWriteError::NotFound => TrpcError::new(TrpcCode::NotFound, "Provider not found"),
        ProviderWriteError::BadRequest {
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
        ProviderWriteError::StaleVersion { supplied_version } => TrpcError::new(
            TrpcCode::Conflict,
            format!("Stale provider version: no row matched version {supplied_version}"),
        )
        .with_error_code("STALE_VERSION")
        .with_details(json!({
            "entity": "provider",
            "suppliedVersion": supplied_version,
        })),
        ProviderWriteError::Db(e) => TrpcError::from(e),
    }
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

// ============================================================================
// providers.{create,update,delete}
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateProviderInput {
    name: String,
    tax_id: Option<String>,
    phone: Option<String>,
    email: Option<String>,
    address: Option<String>,
    city_id: Option<String>,
    contact_name: Option<String>,
    #[serde(default = "default_true")]
    is_active: bool,
}

pub async fn providers_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawCreateProviderInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid providers.create input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Name is required",
            )
            .with_zod_field_error("name", "Name is required")));
        }
    };
    if parsed.name.is_empty() || parsed.name.chars().count() > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Name is required",
        )
        .with_zod_field_error("name", "Name is required")));
    }
    let normalized_email = match parsed.email {
        Some(ref raw) => match normalize_strict_email(raw) {
            Ok(e) => Some(e),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };

    let (_, tenant_id) = match require_admin(state, ctx, "providers.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let device_id = ctx.request_device_id.clone();
    let opt_env = ctx
        .command_envelope_header
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::envelope::CommandEnvelope>(s).ok());

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let created = db
            .with_conn(|conn| {
                create_provider_tx(
                    conn,
                    &CreateProviderArgs {
                        tenant_id: &tenant_id,
                        device_id: device_id.as_deref(),
                        operation_id: opt_env.as_ref().map(|e| e.operation_id.as_str()),
                        idempotency_key: opt_env.as_ref().map(|e| e.idempotency_key.as_str()),
                        name: &parsed.name,
                        tax_id: parsed.tax_id.as_deref(),
                        phone: parsed.phone.as_deref(),
                        email: normalized_email.as_deref(),
                        address: parsed.address.as_deref(),
                        city_id: parsed.city_id.as_deref(),
                        contact_name: parsed.contact_name.as_deref(),
                        is_active: parsed.is_active,
                    },
                )
            })
            .map_err(map_provider_write_err)?;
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
struct RawUpdateProviderInput {
    id: String,
    version: i64,
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    tax_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    phone: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    email: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    address: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    city_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    contact_name: Option<Option<String>>,
    is_active: Option<bool>,
}

pub async fn providers_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpdateProviderInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid providers.update input: {err}"),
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
    if let Some(ref name) = parsed.name
        && (name.is_empty() || name.chars().count() > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid name",
        )
        .with_zod_field_error("name", "Name must be between 1 and 255 characters")));
    }
    let normalized_email: Option<Option<String>> = match parsed.email {
        None => None,
        Some(None) => Some(None),
        Some(Some(ref raw)) => match normalize_strict_email(raw) {
            Ok(e) => Some(Some(e)),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
    };

    let (_, tenant_id) = match require_admin(state, ctx, "providers.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let device_id = ctx.request_device_id.clone();
    let opt_env = ctx
        .command_envelope_header
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::envelope::CommandEnvelope>(s).ok());

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let updated = db
            .with_conn(|conn| {
                update_provider_tx(
                    conn,
                    &UpdateProviderArgs {
                        tenant_id: &tenant_id,
                        device_id: device_id.as_deref(),
                        operation_id: opt_env.as_ref().map(|e| e.operation_id.as_str()),
                        idempotency_key: opt_env.as_ref().map(|e| e.idempotency_key.as_str()),
                        id: &parsed.id,
                        version: parsed.version,
                        name: parsed.name,
                        tax_id: parsed.tax_id,
                        phone: parsed.phone,
                        email: normalized_email,
                        address: parsed.address,
                        city_id: parsed.city_id,
                        contact_name: parsed.contact_name,
                        is_active: parsed.is_active,
                    },
                )
            })
            .map_err(map_provider_write_err)?;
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
struct RawIdInput {
    id: String,
}

pub async fn providers_delete(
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
                    format!("Invalid providers.delete input: {err}"),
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

    let (_, tenant_id) = match require_admin(state, ctx, "providers.delete") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let id = parsed.id;
    let device_id = ctx.request_device_id.clone();
    let opt_env = ctx
        .command_envelope_header
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::envelope::CommandEnvelope>(s).ok());

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            delete_provider_tx(
                conn,
                &tenant_id,
                &id,
                device_id.as_deref(),
                opt_env.as_ref().map(|e| e.operation_id.as_str()),
                opt_env.as_ref().map(|e| e.idempotency_key.as_str()),
            )
        })
        .map_err(map_provider_write_err)?;
        Ok(ProcedureOutput::ok(json!({ "success": true, "id": id })))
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
