//! Owner push notification procedures (`ownerPush.{status,subscribe,unsubscribe}`).

use pv_db::js_string_len;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::owner_push::{
    OwnerPushError, PushSubscriptionKeys, find_push_subscription_language, get_vapid_public_key,
    is_valid_subscription_keys, remove_push_subscription, save_push_subscription,
};
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::events::assert_public_webhook_destination;
use crate::procedures::{ProcedureOutcome, ProcedureOutput, required_nullable};

async fn require_owner_push(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        ));
    }
    let db = state.db.clone();
    let tid = tenant_id.to_string();
    let active = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| is_module_active_for_tenant(conn, &tid, "companion"))
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))?
    .map_err(TrpcError::from)?;
    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'companion' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "companion" })));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn validate_endpoint_url(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || js_string_len(trimmed) > 2048 || Url::parse(trimmed).is_err() {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid push endpoint URL",
        ));
    }
    Ok(trimmed.to_string())
}

fn is_valid_base64url_field(raw: &str) -> bool {
    if raw.is_empty() || raw.len() > 128 {
        return false;
    }
    let trimmed = raw.trim_end_matches('=');
    let pad = raw.len() - trimmed.len();
    pad <= 2
        && !trimmed.is_empty()
        && trimmed
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn map_err(err: OwnerPushError) -> TrpcError {
    match err {
        OwnerPushError::KeyUnavailable => {
            TrpcError::new(TrpcCode::PreconditionFailed, "Push is not available")
        }
        OwnerPushError::InvalidKeys => {
            TrpcError::new(TrpcCode::BadRequest, "Invalid push subscription keys")
        }
        OwnerPushError::EndpointTaken => TrpcError::new(
            TrpcCode::Conflict,
            "Push endpoint belongs to another browser",
        ),
        OwnerPushError::OwnerNotFound => {
            TrpcError::new(TrpcCode::NotFound, "Push subscription owner not found")
        }
        OwnerPushError::Crypto => {
            TrpcError::new(TrpcCode::InternalServerError, "Web push key error")
        }
        OwnerPushError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StatusInput {
    #[serde(deserialize_with = "required_nullable")]
    endpoint: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscribeInput {
    endpoint: String,
    keys: PushSubscriptionKeys,
    language: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UnsubscribeInput {
    endpoint: String,
}

pub async fn status(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_owner_push(state, ctx, "ownerPush.status").await {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: StatusInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid ownerPush.status input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "endpoint is required",
            )));
        }
    };
    let endpoint = match parsed.endpoint {
        Some(raw) => match validate_endpoint_url(&raw) {
            Ok(valid) => Some(valid),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
        None => None,
    };

    let db = state.db.clone();
    let enc_key = state.config.encryption_key.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<Value, OwnerPushError> {
            let public_key = get_vapid_public_key(conn, enc_key.as_deref())?;
            let language = match (&public_key, &endpoint) {
                (Some(_), Some(ep)) => {
                    find_push_subscription_language(conn, &tenant_id, &user.id, ep)?
                }
                _ => None,
            };
            Ok(json!({
                "available": public_key.is_some(),
                "publicKey": public_key,
                "subscribed": language.is_some(),
                "language": language,
            }))
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn subscribe(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_owner_push(state, ctx, "ownerPush.subscribe").await {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    // Fastify sends push notifications; forward so the confirmation reaches the new device.
    if state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }
    let parsed: SubscribeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid ownerPush.subscribe input: {e}"),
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
    let endpoint = match validate_endpoint_url(&parsed.endpoint) {
        Ok(ep) => ep,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(parsed.language.as_str(), "es" | "en") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid push language",
        )));
    }
    if !is_valid_base64url_field(&parsed.keys.p256dh)
        || !is_valid_base64url_field(&parsed.keys.auth)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid push subscription keys",
        )));
    }

    if state.config.encryption_key.is_none() {
        return ProcedureOutcome::Handled(Err(map_err(OwnerPushError::KeyUnavailable)));
    }
    if !is_valid_subscription_keys(&parsed.keys) {
        return ProcedureOutcome::Handled(Err(map_err(OwnerPushError::InvalidKeys)));
    }
    if assert_public_webhook_destination(&endpoint).await.is_err() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid push endpoint",
        )));
    }

    let db = state.db.clone();
    let enc_key = state.config.encryption_key.clone();
    let keys = parsed.keys;
    let language = parsed.language;
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            save_push_subscription(
                conn,
                enc_key.as_deref(),
                &tenant_id,
                &user.id,
                &endpoint,
                &keys,
                &language,
            )
        })
    })
    .await
    {
        Ok(Ok(_added)) => {
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({ "subscribed": true }))))
        }
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn unsubscribe(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_owner_push(state, ctx, "ownerPush.unsubscribe").await {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: UnsubscribeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid ownerPush.unsubscribe input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "endpoint is required",
            )));
        }
    };
    let endpoint = match validate_endpoint_url(&parsed.endpoint) {
        Ok(ep) => ep,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| remove_push_subscription(conn, &tenant_id, &user.id, &endpoint))
    })
    .await
    {
        Ok(Ok(())) => {
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({ "subscribed": false }))))
        }
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
