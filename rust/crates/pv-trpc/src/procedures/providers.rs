//! Supplier / provider procedures (`providers.{list,getById,search,create,update,delete,listCategoryAssignments,replaceCategoryAssignments}`).

use pv_db::js_string_len;
use pv_db::providers::{
    CreateProviderArgs, ListProvidersInput, ProviderWriteError, UpdateProviderArgs,
    create_provider_tx, delete_provider_tx, get_provider_by_id, list_provider_category_assignments,
    list_providers, replace_provider_category_assignments_tx, search_providers, update_provider_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

fn default_search_limit() -> i64 {
    20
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

fn normalize_strict_email(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim().to_ascii_lowercase();
    let valid = trimmed.split_once('@').is_some_and(|(local, domain)| {
        if local.is_empty()
            || domain.is_empty()
            || domain.contains('@')
            || local.starts_with('.')
            || local.contains("..")
        {
            return false;
        }
        let local_bytes = local.as_bytes();
        let last_local = local_bytes[local_bytes.len() - 1];
        let last_local_ok =
            last_local.is_ascii_alphanumeric() || matches!(last_local, b'_' | b'+' | b'-');
        let all_local_ok = local_bytes
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'\'' | b'+' | b'-' | b'.'));
        if !last_local_ok || !all_local_ok {
            return false;
        }
        let labels: Vec<&str> = domain.split('.').collect();
        if labels.len() < 2 {
            return false;
        }
        let tld = labels[labels.len() - 1];
        if tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
            return false;
        }
        labels[..labels.len() - 1].iter().all(|label| {
            let bytes = label.as_bytes();
            !bytes.is_empty()
                && bytes[0].is_ascii_alphanumeric()
                && bytes
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        })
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
// providers.{create,update,delete}
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateProviderInput {
    name: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    tax_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    phone: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    email: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    address: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    city_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    contact_name: Option<String>,
    #[serde(default = "default_true")]
    is_active: bool,
}

pub async fn providers_create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "providers.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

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
    if parsed.name.is_empty() || js_string_len(&parsed.name) > 255 {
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

    let db = state.db.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone());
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
    let (_, tenant_id) = match require_admin(state, ctx, "providers.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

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
        && (name.is_empty() || js_string_len(name) > 255)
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

    let db = state.db.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone());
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

pub async fn providers_delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "providers.delete") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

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

    let db = state.db.clone();
    let id = parsed.id;
    let device_id = ctx
        .bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone());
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListCategoryAssignmentsInput {
    provider_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReplaceCategoryAssignmentsInput {
    provider_id: String,
    category_ids: Vec<String>,
}

pub async fn providers_list_category_assignments(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "providers.listCategoryAssignments") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawListCategoryAssignmentsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid providers.listCategoryAssignments input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Provider ID is required",
            )
            .with_zod_field_error("providerId", "Provider ID is required")));
        }
    };
    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Provider ID is required",
        )
        .with_zod_field_error("providerId", "Provider ID is required")));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_provider_category_assignments(conn, &tenant_id, &parsed.provider_id)
            })
            .map_err(map_provider_write_err)?;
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

pub async fn providers_replace_category_assignments(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "providers.replaceCategoryAssignments") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawReplaceCategoryAssignmentsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid providers.replaceCategoryAssignments input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Provider ID is required",
            )
            .with_zod_field_error("providerId", "Provider ID is required")));
        }
    };
    if parsed.provider_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Provider ID is required",
        )
        .with_zod_field_error("providerId", "Provider ID is required")));
    }
    if parsed.category_ids.len() > 1000 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At most 1000 category IDs are allowed",
        )
        .with_zod_field_error("categoryIds", "Array must contain at most 1000 element(s)")));
    }
    if parsed.category_ids.iter().any(String::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Category ID is required",
        )
        .with_zod_field_error("categoryIds", "Category ID is required")));
    }

    let db = state.db.clone();
    let device_id = ctx
        .bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone());
    let opt_env = ctx
        .command_envelope_header
        .as_deref()
        .and_then(|s| serde_json::from_str::<crate::envelope::CommandEnvelope>(s).ok());
    let provider_id = parsed.provider_id;
    let category_ids = parsed.category_ids;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let unique_ids = db
            .with_conn(|conn| {
                replace_provider_category_assignments_tx(
                    conn,
                    &tenant_id,
                    &provider_id,
                    &category_ids,
                    device_id.as_deref(),
                    opt_env.as_ref().map(|e| e.operation_id.as_str()),
                    opt_env.as_ref().map(|e| e.idempotency_key.as_str()),
                )
            })
            .map_err(map_provider_write_err)?;
        Ok(ProcedureOutput::ok(json!({
            "success": true,
            "providerId": provider_id,
            "categoryIds": unique_ids,
        })))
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
