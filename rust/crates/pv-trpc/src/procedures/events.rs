//! Public webhook events procedures (`events.*`).

use std::net::IpAddr;

use pv_db::events::{
    EventsError, PUBLIC_EVENT_TYPES, build_public_event_contract, create_webhook_subscription,
    disable_webhook_subscription, is_private_ip, is_public_event_type, list_webhook_deliveries,
    list_webhook_subscriptions, normalize_hostname, parse_webhook_destination, peek_webhook_outbox,
    retry_webhook_delivery, revoke_webhook_subscription,
};
use pv_db::js_string_len;
use serde::Deserialize;
use serde_json::{Value, json};
use url::Url;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_manager_or_admin(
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
    Ok((user.clone(), tenant_id.to_string()))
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

fn map_err(err: EventsError) -> TrpcError {
    match err {
        EventsError::KeyUnavailable => {
            TrpcError::new(TrpcCode::PreconditionFailed, err.to_string())
        }
        EventsError::InvalidDestination(msg) => TrpcError::new(TrpcCode::BadRequest, msg),
        EventsError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        EventsError::Conflict(msg) => TrpcError::new(TrpcCode::Conflict, msg),
        EventsError::Db(e) => TrpcError::from(e),
    }
}

/// Validates HTTPS public webhook/push destination URL and resolves DNS to reject private IPs.
pub async fn assert_public_webhook_destination(value: &str) -> Result<Url, EventsError> {
    let url = parse_webhook_destination(value)?;
    let host_str = url
        .host_str()
        .ok_or_else(|| EventsError::InvalidDestination("WEBHOOK_DESTINATION_INVALID".into()))?;
    let hostname = normalize_hostname(host_str);

    if let Ok(ip) = hostname.parse::<IpAddr>() {
        if is_private_ip(ip) {
            return Err(EventsError::InvalidDestination(
                "WEBHOOK_DESTINATION_PRIVATE".into(),
            ));
        }
        return Ok(url);
    }

    let addrs: Vec<IpAddr> = tokio::net::lookup_host((hostname.as_str(), 443u16))
        .await
        .map_err(|_| EventsError::InvalidDestination("WEBHOOK_DESTINATION_PRIVATE".into()))?
        .map(|sa| sa.ip())
        .collect();
    if addrs.is_empty() || addrs.iter().any(|&ip| is_private_ip(ip)) {
        return Err(EventsError::InvalidDestination(
            "WEBHOOK_DESTINATION_PRIVATE".into(),
        ));
    }
    Ok(url)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateSubscriptionInput {
    name: String,
    destination_url: String,
    event_types: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubscriptionIdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetryDeliveryInput {
    outbox_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListDeliveriesInput {
    #[serde(default = "default_deliveries_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

fn default_deliveries_limit() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PeekOutboxInput {
    #[serde(default = "default_deliveries_limit")]
    limit: i64,
}

pub async fn get_contract(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    if let Err(err) = require_manager_or_admin(state, ctx, "events.getContract") {
        return ProcedureOutcome::Handled(Err(err));
    }
    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(build_public_event_contract())))
}

pub async fn list_subscriptions(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "events.listSubscriptions") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| list_webhook_subscriptions(conn, &tenant_id))
    })
    .await
    {
        Ok(Ok(rows)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(rows)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn create_subscription(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "events.createSubscription") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: CreateSubscriptionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid events.createSubscription input: {e}"),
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

    let name = parsed.name.trim().to_string();
    let name_len = js_string_len(&name);
    if name_len == 0 || name_len > 80 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Subscription name must be between 1 and 80 characters",
        )));
    }
    let dest_trimmed = parsed.destination_url.trim().to_string();
    if dest_trimmed.is_empty() || js_string_len(&dest_trimmed) > 2048 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "WEBHOOK_DESTINATION_INVALID",
        )));
    }
    if let Err(err) = parse_webhook_destination(&dest_trimmed) {
        return ProcedureOutcome::Handled(Err(map_err(err)));
    }
    if parsed.event_types.is_empty()
        || parsed.event_types.len() > PUBLIC_EVENT_TYPES.len()
        || !parsed
            .event_types
            .iter()
            .all(|t| is_public_event_type(t.as_str()))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid webhook eventTypes",
        )));
    }

    if state.config.encryption_key.is_none() {
        return ProcedureOutcome::Handled(Err(map_err(EventsError::KeyUnavailable)));
    }

    let destination = match assert_public_webhook_destination(&dest_trimmed).await {
        Ok(url) => url.to_string(),
        Err(err) => return ProcedureOutcome::Handled(Err(map_err(err))),
    };

    let db = state.db.clone();
    let enc_key = state.config.encryption_key.clone();
    let anchor = state.audit_anchor.clone();
    let event_types = parsed.event_types;
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            create_webhook_subscription(
                conn,
                &tenant_id,
                &user.id,
                enc_key.as_deref(),
                anchor.as_ref(),
                &name,
                &destination,
                &event_types,
            )
        })
    })
    .await
    {
        Ok(Ok(created)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(created)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn disable_subscription(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "events.disableSubscription") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: SubscriptionIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid events.disableSubscription input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "id is required",
            )));
        }
    };
    let id_len = js_string_len(&parsed.id);
    if id_len == 0 || id_len > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid subscription id",
        )));
    }
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            disable_webhook_subscription(conn, &tenant_id, &user.id, anchor.as_ref(), &parsed.id)
        })
    })
    .await
    {
        Ok(Ok(res)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(res)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn revoke_subscription(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "events.revokeSubscription") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: SubscriptionIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid events.revokeSubscription input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "id is required",
            )));
        }
    };
    let id_len = js_string_len(&parsed.id);
    if id_len == 0 || id_len > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid subscription id",
        )));
    }
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            revoke_webhook_subscription(conn, &tenant_id, &user.id, anchor.as_ref(), &parsed.id)
        })
    })
    .await
    {
        Ok(Ok(res)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(res)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn list_deliveries(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "events.listDeliveries") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListDeliveriesInput = match raw_input {
        Some(v) if !v.is_null() => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid events.listDeliveries input: {e}"),
                )));
            }
        },
        _ => ListDeliveriesInput {
            limit: 50,
            offset: 0,
        },
    };
    if parsed.limit < 1 || parsed.limit > 200 || parsed.offset < 0 || parsed.offset > 10_000 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be 1..=200 and offset 0..=10000",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| list_webhook_deliveries(conn, &tenant_id, parsed.limit, parsed.offset))
    })
    .await
    {
        Ok(Ok(rows)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(rows)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn retry_delivery(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "events.retryDelivery") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RetryDeliveryInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid events.retryDelivery input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "outboxId is required",
            )));
        }
    };
    let id_len = js_string_len(&parsed.outbox_id);
    if id_len == 0 || id_len > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid outboxId",
        )));
    }
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            retry_webhook_delivery(
                conn,
                &tenant_id,
                &user.id,
                anchor.as_ref(),
                &parsed.outbox_id,
            )
        })
    })
    .await
    {
        Ok(Ok(res)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(res)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn peek_outbox(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "events.peekOutbox") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: PeekOutboxInput = match raw_input {
        Some(v) if !v.is_null() => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid events.peekOutbox input: {e}"),
                )));
            }
        },
        _ => PeekOutboxInput { limit: 50 },
    };
    if parsed.limit < 1 || parsed.limit > 200 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| peek_webhook_outbox(conn, &tenant_id, parsed.limit))
    })
    .await
    {
        Ok(Ok(rows)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(rows)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
