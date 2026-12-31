//! Authority Node procedures (`authority.{status,createPairingCode,consumePairingCode,revokeDevice}`).

use pv_db::authority::{
    AuthorityError, AuthorityRuntimeSummary, ConsumePairingCodeOutcome, consume_pairing_code_in_tx,
    create_pairing_code_in_tx, get_authority_topology, revoke_authority_device_in_tx,
};
use pv_db::js_string_len;
use pv_db::modules::is_module_active_for_tenant;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

pub(crate) fn map_err(err: AuthorityError) -> TrpcError {
    match err {
        AuthorityError::SiteNotFound { site_id } => TrpcError::new(
            TrpcCode::NotFound,
            "Pairing site was not found for this tenant",
        )
        .with_error_code("AUTHORITY_SITE_NOT_FOUND")
        .with_details(json!({ "siteId": site_id })),
        AuthorityError::AllocationExhausted { tenant_id, site_id } => TrpcError::new(
            TrpcCode::InternalServerError,
            "Unable to allocate unique device pairing code",
        )
        .with_error_code("DEVICE_PAIRING_CODE_ALLOCATION_EXHAUSTED")
        .with_details(json!({
            "tenantId": tenant_id,
            "siteId": site_id,
            "attempts": 3,
        })),
        AuthorityError::PairingCodeInvalid => {
            TrpcError::new(TrpcCode::NotFound, "Pairing code is invalid")
                .with_error_code("AUTHORITY_PAIRING_CODE_INVALID")
        }
        AuthorityError::PairingCodeUsed { status } => TrpcError::new(
            TrpcCode::Conflict,
            "Pairing code has already been used or revoked",
        )
        .with_error_code("AUTHORITY_PAIRING_CODE_USED")
        .with_details(json!({ "status": status })),
        AuthorityError::PairingCodeExpired => {
            TrpcError::new(TrpcCode::Conflict, "Pairing code has expired")
                .with_error_code("AUTHORITY_PAIRING_CODE_EXPIRED")
        }
        AuthorityError::DeviceNotRegistered { device_id } => TrpcError::new(
            TrpcCode::NotFound,
            "Device is not registered for this tenant",
        )
        .with_error_code("DEVICE_NOT_REGISTERED")
        .with_details(json!({ "deviceId": device_id })),
        AuthorityError::DeviceNotHubClient { device_id, kind } => TrpcError::new(
            TrpcCode::BadRequest,
            "Only hub client devices can consume pairing codes",
        )
        .with_error_code("AUTHORITY_DEVICE_NOT_REVOKABLE")
        .with_details(json!({ "deviceId": device_id, "kind": kind })),
        AuthorityError::DeviceNotRevokable { device_id, role } => TrpcError::new(
            TrpcCode::BadRequest,
            "Only hub client devices can be revoked from Authority health",
        )
        .with_error_code("AUTHORITY_DEVICE_NOT_REVOKABLE")
        .with_details(json!({ "deviceId": device_id, "role": role })),
        AuthorityError::Db(e) => TrpcError::from(e),
    }
}

async fn require_ops_center(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    admin_only: bool,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if admin_only {
        if user.role != "admin" {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "Only administrators can perform this action",
            ));
        }
    } else if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }

    let user_owned = user.clone();
    let tid = tenant_id.to_string();
    let db = state.db.clone();
    let tid_check = tid.clone();
    let active = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| is_module_active_for_tenant(conn, &tid_check, "operations-center"))
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))??;
    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'operations-center' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "operations-center" })));
    }
    Ok((user_owned, tid))
}

fn read_trimmed_env(key: &str) -> Option<String> {
    std::env::var(key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(crate) fn resolve_runtime_summary(state: &AppState) -> AuthorityRuntimeSummary {
    let bind_host = read_trimmed_env("PUNTOVIVO_BIND_HOST")
        .or_else(|| read_trimmed_env("HOST"))
        .unwrap_or_else(|| state.config.bind_addr.ip().to_string());
    let bind_port = read_trimmed_env("PUNTOVIVO_BIND_PORT")
        .or_else(|| read_trimmed_env("PORT"))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or_else(|| state.config.bind_addr.port());
    let allowed_lan_origins = std::env::var("PUNTOVIVO_ALLOWED_LAN_ORIGINS")
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect();

    AuthorityRuntimeSummary {
        authority_mode: state.config.authority_mode.clone(),
        hub_url: read_trimmed_env("PUNTOVIVO_HUB_URL"),
        site_id: read_trimmed_env("PUNTOVIVO_SITE_ID"),
        device_id: read_trimmed_env("PUNTOVIVO_DEVICE_ID"),
        bind_host,
        bind_port,
        allowed_lan_origins,
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreatePairingCodeInput {
    site_id: String,
    device_name: Option<String>,
    expires_in_minutes: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConsumePairingCodeInput {
    code: String,
    device_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RevokeDeviceInput {
    device_id: String,
}

pub async fn status(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_ops_center(state, ctx, "authority.status", false).await {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let runtime = resolve_runtime_summary(state);
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_authority_topology(conn, &tenant_id, runtime))?;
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

pub async fn create_pairing_code(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_ops_center(state, ctx, "authority.createPairingCode", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: CreatePairingCodeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid authority.createPairingCode input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "siteId is required",
            )));
        }
    };
    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId is required",
        )
        .with_zod_field_error("siteId", "String must contain at least 1 character(s)")));
    }
    let device_name = match parsed.device_name {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if trimmed.is_empty() || js_string_len(&trimmed) > 120 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "deviceName must be between 1 and 120 characters",
                )
                .with_zod_field_error("deviceName", "Must be between 1 and 120 characters")));
            }
            Some(trimmed)
        }
        None => None,
    };
    if let Some(mins) = parsed.expires_in_minutes
        && !(1..=60).contains(&mins)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "expiresInMinutes must be between 1 and 60",
        )
        .with_zod_field_error("expiresInMinutes", "Must be between 1 and 60")));
    }

    let db = state.db.clone();
    let site_id = parsed.site_id;
    let expires_in_minutes = parsed.expires_in_minutes;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                create_pairing_code_in_tx(
                    tx,
                    &tenant_id,
                    &site_id,
                    &user.id,
                    device_name.as_deref(),
                    expires_in_minutes,
                )
            })
            .map_err(map_err)?;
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

pub async fn consume_pairing_code(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_ops_center(state, ctx, "authority.consumePairingCode", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: ConsumePairingCodeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid authority.consumePairingCode input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "code and deviceId are required",
            )));
        }
    };
    let code = parsed.code.trim().to_string();
    let code_len = js_string_len(&code);
    if !(4..=32).contains(&code_len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "code must be between 4 and 32 characters",
        )
        .with_zod_field_error("code", "Must be between 4 and 32 characters")));
    }
    let dev_len = js_string_len(&parsed.device_id);
    if !(8..=64).contains(&dev_len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "deviceId must be between 8 and 64 characters",
        )
        .with_zod_field_error("deviceId", "Must be between 8 and 64 characters")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let device_id = parsed.device_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let outcome = db
            .with_immediate_tx(|tx| {
                consume_pairing_code_in_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &code,
                    &device_id,
                    &user.id,
                )
            })
            .map_err(map_err)?;
        let out = match outcome {
            ConsumePairingCodeOutcome::Claimed(claimed) => claimed,
            ConsumePairingCodeOutcome::Expired => {
                return Err(map_err(AuthorityError::PairingCodeExpired));
            }
        };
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

pub async fn revoke_device(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_ops_center(state, ctx, "authority.revokeDevice", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: RevokeDeviceInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid authority.revokeDevice input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "deviceId is required",
            )));
        }
    };
    let dev_len = js_string_len(&parsed.device_id);
    if !(8..=64).contains(&dev_len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "deviceId must be between 8 and 64 characters",
        )
        .with_zod_field_error("deviceId", "Must be between 8 and 64 characters")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let device_id = parsed.device_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                revoke_authority_device_in_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &device_id,
                    &user.id,
                    user.family_id.as_deref(),
                )
            })
            .map_err(map_err)?;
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
