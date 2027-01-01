//! External orders procedures (`externalOrders.*`, 10/10):
//! `connectors`, `createConnector`, `updateConnector`, `list`, `get`, `quote`,
//! `receive`, `accept`, `reject`, `resolveCancellation`.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use pv_db::external_orders::{
    CloseExternalOrderMode, EXTERNAL_ORDER_MAX_BODY_BYTES, EXTERNAL_ORDER_STATUSES,
    ExternalOrderError, ExternalOrderErrorKind, ExternalSaleFailure, SignedEnvelopeInput,
    accept_external_order_tx, accept_requires_fastify_fallback, build_accept_sale_response,
    close_external_order_tx, create_external_connector_tx, get_external_order,
    is_valid_base64url_32_secret, list_external_connectors, list_external_orders,
    quote_external_order, receive_external_order_tx, update_external_connector_tx,
};
use pv_db::idempotency::TxIdempotencyGuard;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::sales_read::resolve_sale_result_ref;
use pv_db::{ensure_tenant_site, js_string_len, now_epoch_ms};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok, has_committed_command,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::sales::map_create_sale_error;
use crate::procedures::{ProcedureOutcome, ProcedureOutput};
use crate::{AppState, ServerConfig};

const RECEIVE_RATE_LIMIT_MAX: u32 = 60;
const RECEIVE_RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
const RECEIVE_RATE_MAX_BUCKETS: usize = 5_000;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

struct ReceiveBucket {
    count: u32,
    expires_at: Instant,
    last_seen: Instant,
}

fn receive_rate_buckets() -> &'static Mutex<HashMap<String, ReceiveBucket>> {
    static BUCKETS: OnceLock<Mutex<HashMap<String, ReceiveBucket>>> = OnceLock::new();
    BUCKETS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn check_receive_rate_limit(scope_fingerprint: &str, client_ip: &str) -> Result<(), TrpcError> {
    let now = Instant::now();
    let key = format!("{scope_fingerprint}|ip={client_ip}");
    let mut map = receive_rate_buckets()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    if map.len() >= RECEIVE_RATE_MAX_BUCKETS
        && !map.contains_key(&key)
        && let Some(oldest) = map
            .iter()
            .min_by_key(|(_, b)| b.last_seen)
            .map(|(k, _)| k.clone())
    {
        map.remove(&oldest);
    }
    let entry = map.entry(key).or_insert(ReceiveBucket {
        count: 0,
        expires_at: now + RECEIVE_RATE_LIMIT_WINDOW,
        last_seen: now,
    });
    if entry.expires_at <= now {
        entry.count = 0;
        entry.expires_at = now + RECEIVE_RATE_LIMIT_WINDOW;
    }
    entry.last_seen = now;
    if entry.count >= RECEIVE_RATE_LIMIT_MAX {
        return Err(TrpcError::new(
            TrpcCode::TooManyRequests,
            "Too many requests. Please slow down and try again shortly.",
        )
        .with_error_code("AUTH_RATE_LIMIT_EXCEEDED"));
    }
    entry.count += 1;
    Ok(())
}

/// Mirrors `resolveExternalOrderWrappingKey`. A malformed dedicated key never falls back to the
/// database key, which would seal credentials that the corrected key cannot open.
pub fn resolve_external_order_key(config: &ServerConfig) -> Option<String> {
    match &config.external_order_key {
        Some(key) => {
            (key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit())).then(|| key.clone())
        }
        None => config.encryption_key.clone(),
    }
}

fn map_domain_error(kind: ExternalOrderErrorKind) -> TrpcError {
    match kind {
        ExternalOrderErrorKind::Auth => TrpcError::new(
            TrpcCode::Unauthorized,
            "External order authentication failed",
        )
        .with_error_code("EXTERNAL_ORDER_AUTH_INVALID"),
        ExternalOrderErrorKind::Invalid => {
            TrpcError::new(TrpcCode::BadRequest, "External order input is invalid")
                .with_error_code("EXTERNAL_ORDER_INPUT_INVALID")
        }
        ExternalOrderErrorKind::Conflict => TrpcError::new(
            TrpcCode::Conflict,
            "External order changed or conflicts with recorded evidence",
        )
        .with_error_code("EXTERNAL_ORDER_STATE_INVALID"),
        ExternalOrderErrorKind::Missing => TrpcError::new(
            TrpcCode::NotFound,
            "External order or connector is unavailable",
        )
        .with_error_code("EXTERNAL_ORDER_NOT_FOUND"),
        ExternalOrderErrorKind::Key => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Encrypted connector storage is unavailable",
        )
        .with_error_code("EXTERNAL_ORDER_KEY_UNAVAILABLE"),
    }
}

/// Mirrors `externalOrderErrors` middleware: bare internal errors become retryable
/// `EXTERNAL_ORDER_TEMPORARILY_UNAVAILABLE` without leaking driver/SQL details.
fn wrap_external_order_error(err: TrpcError) -> TrpcError {
    if err.code == TrpcCode::InternalServerError && err.error_code.is_none() {
        return TrpcError::new(
            TrpcCode::InternalServerError,
            "External orders are temporarily unavailable; retry the same request",
        )
        .with_error_code("EXTERNAL_ORDER_TEMPORARILY_UNAVAILABLE");
    }
    err
}

/// Non-command procedures do not carry command busy semantics, so SQLITE_BUSY
/// maps to `EXTERNAL_ORDER_TEMPORARILY_UNAVAILABLE` as in TS middleware.
fn wrap_non_command_external_order_error(err: TrpcError) -> TrpcError {
    if err.code == TrpcCode::InternalServerError
        && (err.error_code.is_none() || err.error_code.as_deref() == Some("COMMAND_DATABASE_BUSY"))
    {
        return TrpcError::new(
            TrpcCode::InternalServerError,
            "External orders are temporarily unavailable; retry the same request",
        )
        .with_error_code("EXTERNAL_ORDER_TEMPORARILY_UNAVAILABLE");
    }
    err
}

fn map_err(err: ExternalOrderError) -> TrpcError {
    match err {
        ExternalOrderError::Domain(kind) => map_domain_error(kind),
        ExternalOrderError::Sale {
            kind,
            error_code,
            message,
            details,
        } => {
            let code = match kind {
                ExternalSaleFailure::BadRequest => TrpcCode::BadRequest,
                ExternalSaleFailure::NotFound => TrpcCode::NotFound,
                ExternalSaleFailure::Conflict => TrpcCode::Conflict,
            };
            let mut e = TrpcError::new(code, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        ExternalOrderError::CreateSale(err) => map_create_sale_error(err),
        ExternalOrderError::Db(db_err) => wrap_external_order_error(TrpcError::from(db_err)),
    }
}

async fn require_delivery_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    admin_only: bool,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    let allowed = if admin_only {
        user.role == "admin"
    } else {
        matches!(user.role.as_str(), "manager" | "admin")
    };
    if !allowed {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            if admin_only {
                "Only administrators can perform this action"
            } else {
                "Only managers and administrators can perform this action"
            },
        ));
    }
    let db = state.db.clone();
    let tid = tenant_id.to_string();
    let active = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| is_module_active_for_tenant(conn, &tid, "delivery"))
    })
    .await
    .map_err(|_| {
        wrap_external_order_error(TrpcError::new(
            TrpcCode::InternalServerError,
            "task join failed",
        ))
    })?
    .map_err(|e| wrap_external_order_error(TrpcError::from(e)))?;
    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'delivery' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "delivery" })));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn validate_trimmed_id(raw: &str, field: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim().to_string();
    let len = js_string_len(&trimmed);
    if !(1..=128).contains(&len) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, format!("Invalid {field}"))
                .with_zod_field_error(field, "Must be between 1 and 128 characters"),
        );
    }
    Ok(trimmed)
}

fn validate_version(v: i64) -> Result<(), TrpcError> {
    if !(1..MAX_SAFE_INTEGER).contains(&v) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid expectedVersion")
                .with_zod_field_error("expectedVersion", "Invalid version"),
        );
    }
    Ok(())
}

fn validate_token_regex(val: &str, min_len: usize, max_len: usize) -> bool {
    (min_len..=max_len).contains(&val.len())
        && val
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

// ---------------------------------------------------------------------------
// Input schemas
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExternalSiteInput {
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ExternalTargetInput {
    site_id: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateConnectorInput {
    site_id: String,
    name: String,
    adapter: String,
    secret: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateConnectorInput {
    site_id: String,
    id: String,
    expected_version: i64,
    enabled: bool,
    secret: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListCursorInput {
    created_at: String,
    id: String,
}

fn default_list_limit() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListExternalOrdersInput {
    site_id: String,
    status: Option<String>,
    #[serde(default = "default_list_limit")]
    limit: i64,
    cursor: Option<ListCursorInput>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReceiveExternalOrderInput {
    connector_id: String,
    timestamp: i64,
    nonce: String,
    body: String,
    signature: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AcceptExternalOrderInput {
    site_id: String,
    id: String,
    expected_version: i64,
    fingerprint: String,
    confirmed_local_pricing: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CloseExternalOrderInput {
    site_id: String,
    id: String,
    expected_version: i64,
    reason: String,
}

fn parse_input<T: for<'de> Deserialize<'de>>(
    raw: Option<Value>,
    proc_name: &str,
) -> Result<T, TrpcError> {
    let Some(val) = raw else {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Input is required for {proc_name}"),
        ));
    };
    serde_json::from_value(val).map_err(|e| {
        TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid {proc_name} input: {e}"),
        )
    })
}

// ---------------------------------------------------------------------------
// 1. externalOrders.connectors
// ---------------------------------------------------------------------------

pub async fn connectors(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_delivery_role(state, ctx, "externalOrders.connectors", true).await {
            Ok(p) => p,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ExternalSiteInput = match parse_input(raw_input, "externalOrders.connectors") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let site_id = match validate_trimmed_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let key_available = resolve_external_order_key(&state.config).is_some();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            list_external_connectors(conn, &tenant_id, &site_id).map_err(map_err)
        })?;
        Ok(ProcedureOutput::ok(json!({
            "keyAvailable": key_available,
            "rows": rows,
        })))
    })
    .await;
    match res {
        Ok(inner) => {
            ProcedureOutcome::Handled(inner.map_err(wrap_non_command_external_order_error))
        }
        Err(_) => ProcedureOutcome::Handled(Err(wrap_non_command_external_order_error(
            TrpcError::new(TrpcCode::InternalServerError, "task join failed"),
        ))),
    }
}

// ---------------------------------------------------------------------------
// 2. externalOrders.createConnector
// ---------------------------------------------------------------------------

pub async fn create_connector(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_delivery_role(state, ctx, "externalOrders.createConnector", true).await {
            Ok(p) => p,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: CreateConnectorInput =
        match parse_input(raw_input, "externalOrders.createConnector") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let site_id = match validate_trimmed_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let name = parsed.name.trim().to_string();
    let name_len = js_string_len(&name);
    if !(1..=100).contains(&name_len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Connector name must be between 1 and 100 characters",
        )
        .with_zod_field_error("name", "Invalid connector name")));
    }
    if parsed.adapter != "sandbox_v1" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid connector adapter",
        )
        .with_zod_field_error("adapter", "Must be sandbox_v1")));
    }
    if !is_valid_base64url_32_secret(&parsed.secret) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid connector secret",
        )
        .with_zod_field_error("secret", "Must be 32 random bytes encoded as base64url")));
    }

    let master_key = resolve_external_order_key(&state.config);
    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let adapter = parsed.adapter;
    let secret = parsed.secret;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "externalOrders.createConnector",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(c) => c,
        };

        let result = (|| -> Result<Value, TrpcError> {
            let site_ok = db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &site_id))?;
            if !site_ok {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let Some(ref key) = master_key else {
                return Err(map_domain_error(ExternalOrderErrorKind::Key));
            };
            let idem_guard = TxIdempotencyGuard {
                device_id: &cmd.device_id,
                identity: cmd.identity(),
                idempotency_key: &cmd.envelope.idempotency_key,
                operation_kind: "externalOrders.createConnector",
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
            };
            let created = db
                .with_conn(|conn| {
                    create_external_connector_tx(
                        conn,
                        &tenant_id,
                        &site_id,
                        &user.id,
                        &cmd.envelope.operation_id,
                        &name,
                        &adapter,
                        &secret,
                        key,
                        &idem_guard,
                        anchor.as_ref(),
                    )
                })
                .map_err(map_err)?;
            Ok(serde_json::to_value(created).expect("connector json"))
        })();

        match result {
            Ok(val) => {
                let res_id = val
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string();
                let effects = [JournalEffect {
                    kind: "external_order_connector.created",
                    resource_type: "external_order_connector",
                    resource_id: res_id,
                    effect_data: None,
                }];
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "externalOrders.createConnector",
                    &cmd,
                    &val,
                    &effects,
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(replayed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "externalOrders.createConnector",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(replayed));
                }
                Err(err)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner.map_err(wrap_external_order_error)),
        Err(_) => ProcedureOutcome::Handled(Err(wrap_external_order_error(TrpcError::new(
            TrpcCode::InternalServerError,
            "task join failed",
        )))),
    }
}

// ---------------------------------------------------------------------------
// 3. externalOrders.updateConnector
// ---------------------------------------------------------------------------

pub async fn update_connector(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_delivery_role(state, ctx, "externalOrders.updateConnector", true).await {
            Ok(p) => p,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: UpdateConnectorInput =
        match parse_input(raw_input, "externalOrders.updateConnector") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let site_id = match validate_trimmed_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let id = match validate_trimmed_id(&parsed.id, "id") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_version(parsed.expected_version) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if let Some(ref s) = parsed.secret
        && !is_valid_base64url_32_secret(s)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid connector secret",
        )
        .with_zod_field_error("secret", "Must be 32 random bytes encoded as base64url")));
    }

    let master_key = resolve_external_order_key(&state.config);
    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let expected_version = parsed.expected_version;
    let enabled = parsed.enabled;
    let secret = parsed.secret;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "externalOrders.updateConnector",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(c) => c,
        };

        let result = (|| -> Result<Value, TrpcError> {
            let site_ok = db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &site_id))?;
            if !site_ok {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let idem_guard = TxIdempotencyGuard {
                device_id: &cmd.device_id,
                identity: cmd.identity(),
                idempotency_key: &cmd.envelope.idempotency_key,
                operation_kind: "externalOrders.updateConnector",
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
            };
            let updated = db
                .with_conn(|conn| {
                    update_external_connector_tx(
                        conn,
                        &tenant_id,
                        &site_id,
                        &id,
                        &user.id,
                        &cmd.envelope.operation_id,
                        expected_version,
                        enabled,
                        secret.as_deref(),
                        master_key.as_deref(),
                        &idem_guard,
                        anchor.as_ref(),
                    )
                })
                .map_err(map_err)?;
            Ok(serde_json::to_value(updated).expect("connector json"))
        })();

        match result {
            Ok(val) => {
                let effects = [JournalEffect {
                    kind: "external_order_connector.updated",
                    resource_type: "external_order_connector",
                    resource_id: id,
                    effect_data: None,
                }];
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "externalOrders.updateConnector",
                    &cmd,
                    &val,
                    &effects,
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(replayed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "externalOrders.updateConnector",
                    &cmd,
                    &err,
                ) {
                    return Ok(ProcedureOutput::ok(replayed));
                }
                Err(err)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner.map_err(wrap_external_order_error)),
        Err(_) => ProcedureOutcome::Handled(Err(wrap_external_order_error(TrpcError::new(
            TrpcCode::InternalServerError,
            "task join failed",
        )))),
    }
}

// ---------------------------------------------------------------------------
// 4. externalOrders.list
// ---------------------------------------------------------------------------

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_delivery_role(state, ctx, "externalOrders.list", false).await
    {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListExternalOrdersInput = match parse_input(raw_input, "externalOrders.list") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let site_id = match validate_trimmed_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )
        .with_zod_field_error("limit", "Must be between 1 and 100")));
    }
    if let Some(ref st) = parsed.status
        && !EXTERNAL_ORDER_STATUSES.contains(&st.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid external order status",
        )
        .with_zod_field_error("status", "Invalid status")));
    }
    let cursor = match parsed.cursor {
        Some(c) => {
            if js_string_len(&c.created_at) > 40 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid cursor.createdAt",
                )));
            }
            let cid = match validate_trimmed_id(&c.id, "cursor.id") {
                Ok(v) => v,
                Err(e) => return ProcedureOutcome::Handled(Err(e)),
            };
            Some((c.created_at, cid))
        }
        None => None,
    };

    let db = state.db.clone();
    let status = parsed.status;
    let limit = parsed.limit;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            list_external_orders(
                conn,
                &tenant_id,
                &site_id,
                status.as_deref(),
                limit,
                cursor.as_ref().map(|(a, b)| (a.as_str(), b.as_str())),
            )
            .map_err(map_err)
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("list json"),
        ))
    })
    .await;

    match res {
        Ok(inner) => {
            ProcedureOutcome::Handled(inner.map_err(wrap_non_command_external_order_error))
        }
        Err(_) => ProcedureOutcome::Handled(Err(wrap_non_command_external_order_error(
            TrpcError::new(TrpcCode::InternalServerError, "task join failed"),
        ))),
    }
}

// ---------------------------------------------------------------------------
// 5. externalOrders.get
// ---------------------------------------------------------------------------

pub async fn get(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_delivery_role(state, ctx, "externalOrders.get", false).await
    {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ExternalTargetInput = match parse_input(raw_input, "externalOrders.get") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let site_id = match validate_trimmed_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let id = match validate_trimmed_id(&parsed.id, "id") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            get_external_order(conn, &tenant_id, &site_id, &id).map_err(map_err)
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("order detail json"),
        ))
    })
    .await;

    match res {
        Ok(inner) => {
            ProcedureOutcome::Handled(inner.map_err(wrap_non_command_external_order_error))
        }
        Err(_) => ProcedureOutcome::Handled(Err(wrap_non_command_external_order_error(
            TrpcError::new(TrpcCode::InternalServerError, "task join failed"),
        ))),
    }
}

// ---------------------------------------------------------------------------
// 6. externalOrders.quote
// ---------------------------------------------------------------------------

pub async fn quote(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_delivery_role(state, ctx, "externalOrders.quote", false).await {
            Ok(p) => p,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ExternalTargetInput = match parse_input(raw_input, "externalOrders.quote") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let site_id = match validate_trimmed_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let id = match validate_trimmed_id(&parsed.id, "id") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            quote_external_order(conn, &tenant_id, &site_id, &id).map_err(map_err)
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("quote json"),
        ))
    })
    .await;

    match res {
        Ok(inner) => {
            ProcedureOutcome::Handled(inner.map_err(wrap_non_command_external_order_error))
        }
        Err(_) => ProcedureOutcome::Handled(Err(wrap_non_command_external_order_error(
            TrpcError::new(TrpcCode::InternalServerError, "task join failed"),
        ))),
    }
}

// ---------------------------------------------------------------------------
// 7. externalOrders.receive (publicProcedure + 60/min IP rate limit)
// ---------------------------------------------------------------------------

pub async fn receive(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) = check_receive_rate_limit(state.db.db_path_fingerprint(), &ctx.client_ip) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let parsed: ReceiveExternalOrderInput = match parse_input(raw_input, "externalOrders.receive") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    if !validate_token_regex(&parsed.connector_id, 1, 128)
        || !(0..=MAX_SAFE_INTEGER).contains(&parsed.timestamp)
        || !validate_token_regex(&parsed.nonce, 16, 128)
        || parsed.body.len() > EXTERNAL_ORDER_MAX_BODY_BYTES
        || js_string_len(&parsed.signature) > 67
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid externalOrders.receive input",
        )));
    }

    let envelope = SignedEnvelopeInput {
        connector_id: parsed.connector_id,
        timestamp: parsed.timestamp,
        nonce: parsed.nonce,
        body: parsed.body,
        signature: parsed.signature,
    };
    let master_key = resolve_external_order_key(&state.config);
    let db = state.db.clone();
    let now_ms = now_epoch_ms();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                receive_external_order_tx(conn, master_key.as_deref(), &envelope, now_ms)
            })
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("receive json"),
        ))
    })
    .await;

    match res {
        Ok(inner) => {
            ProcedureOutcome::Handled(inner.map_err(wrap_non_command_external_order_error))
        }
        Err(_) => ProcedureOutcome::Handled(Err(wrap_non_command_external_order_error(
            TrpcError::new(TrpcCode::InternalServerError, "task join failed"),
        ))),
    }
}

// ---------------------------------------------------------------------------
// 8. externalOrders.accept
// ---------------------------------------------------------------------------

pub async fn accept(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_delivery_role(state, ctx, "externalOrders.accept", false).await {
            Ok(p) => p,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: AcceptExternalOrderInput = match parse_input(raw_input, "externalOrders.accept") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let site_id = match validate_trimmed_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let id = match validate_trimmed_id(&parsed.id, "id") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_version(parsed.expected_version) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if parsed.fingerprint.len() != 64
        || !parsed
            .fingerprint
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid fingerprint",
        )
        .with_zod_field_error("fingerprint", "Must be a 64-character lowercase hex string")));
    }
    if !parsed.confirmed_local_pricing {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "confirmedLocalPricing must be true",
        )
        .with_zod_field_error("confirmedLocalPricing", "Must be true")));
    }

    let has_proxy = state.proxy.is_some();
    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let expected_version = parsed.expected_version;
    let fingerprint = parsed.fingerprint;

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        // Fastify runs the fiscal worker and corrects these sales (returns, voids); without it a
        // new order would take stock that nobody can give back. A committed one still replays.
        if !has_proxy {
            match has_committed_command(&db, &ctx_clone, &tenant_id, "externalOrders.accept") {
                Ok(true) => {}
                Ok(false) => {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::PreconditionFailed,
                        "External orders cannot be accepted in this version",
                    )
                    .with_error_code("EXTERNAL_ORDER_ACCEPT_UNAVAILABLE")));
                }
                Err(err) => {
                    return ProcedureOutcome::Handled(Err(wrap_external_order_error(err)));
                }
            }
        } else if matches!(
            db.with_conn(|conn| accept_requires_fastify_fallback(conn, &tenant_id, &site_id, &id)),
            Ok(true)
        ) {
            return ProcedureOutcome::FallbackToFastify;
        }

        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "externalOrders.accept",
            &raw_for_hash,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return match db
                    .with_conn(|conn| resolve_sale_result_ref(conn, &tenant_id, cached.clone()))
                {
                    Ok(Some(resolved)) => {
                        ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(resolved)))
                    }
                    Ok(None) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached))),
                    Err(e) => ProcedureOutcome::Handled(Err(wrap_external_order_error(
                        TrpcError::from(e),
                    ))),
                };
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(err) => return ProcedureOutcome::Handled(Err(wrap_external_order_error(err))),
        };

        let result = (|| -> Result<(_, Value), TrpcError> {
            let site_ok = db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &site_id))?;
            if !site_ok {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            if ctx_clone.site_id.as_deref() != Some(site_id.as_str()) {
                return Err(map_domain_error(ExternalOrderErrorKind::Invalid));
            }
            let idem_guard = TxIdempotencyGuard {
                device_id: &cmd.device_id,
                identity: cmd.identity(),
                idempotency_key: &cmd.envelope.idempotency_key,
                operation_kind: "externalOrders.accept",
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
            };
            let outcome = db
                .with_conn(|conn| {
                    accept_external_order_tx(
                        conn,
                        &tenant_id,
                        &site_id,
                        &user.id,
                        &cmd.device_id,
                        &cmd.envelope.operation_id,
                        &id,
                        expected_version,
                        &fingerprint,
                        &idem_guard,
                        anchor.as_ref(),
                    )
                })
                .map_err(map_err)?;
            let body = build_accept_sale_response(&outcome.record);
            Ok((outcome, body))
        })();

        match result {
            Ok((outcome, body)) => {
                let mut effects = vec![
                    JournalEffect {
                        kind: "sale.created",
                        resource_type: "sale",
                        resource_id: outcome.record.id.clone(),
                        effect_data: Some(json!({
                            "saleNumber": outcome.record.sale_number,
                            "total": outcome.record.total,
                        })),
                    },
                    JournalEffect {
                        kind: "sale_payment.created",
                        resource_type: "sale_payment",
                        resource_id: outcome.payment_id,
                        effect_data: None,
                    },
                    JournalEffect {
                        kind: "sync_outbox.enqueued",
                        resource_type: "sync_outbox",
                        resource_id: outcome.sync_outbox_id,
                        effect_data: None,
                    },
                ];
                for inv_id in outcome.inventory_movement_ids {
                    effects.push(JournalEffect {
                        kind: "inventory_movement.created",
                        resource_type: "inventory_movement",
                        resource_id: inv_id,
                        effect_data: None,
                    });
                }
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "externalOrders.accept",
                    &cmd,
                    &body,
                    &effects,
                );
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(body)))
            }
            Err(err) => {
                let err = wrap_external_order_error(err);
                if let Some(replayed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "externalOrders.accept",
                    &cmd,
                    &err,
                ) {
                    let body = db
                        .with_conn(|conn| {
                            resolve_sale_result_ref(conn, &tenant_id, replayed.clone())
                        })
                        .ok()
                        .flatten()
                        .unwrap_or(replayed);
                    return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(body)));
                }
                ProcedureOutcome::Handled(Err(err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(_) => ProcedureOutcome::Handled(Err(wrap_external_order_error(TrpcError::new(
            TrpcCode::InternalServerError,
            "task join failed",
        )))),
    }
}

// ---------------------------------------------------------------------------
// 9 & 10. externalOrders.reject / externalOrders.resolveCancellation
// ---------------------------------------------------------------------------

async fn close_order(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
    mode: CloseExternalOrderMode,
) -> ProcedureOutcome {
    let op_name = match mode {
        CloseExternalOrderMode::Reject => "externalOrders.reject",
        CloseExternalOrderMode::ResolveCancellation => "externalOrders.resolveCancellation",
    };
    let (user, tenant_id) = match require_delivery_role(state, ctx, op_name, false).await {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: CloseExternalOrderInput = match parse_input(raw_input, op_name) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let site_id = match validate_trimmed_id(&parsed.site_id, "siteId") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let id = match validate_trimmed_id(&parsed.id, "id") {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_version(parsed.expected_version) {
        return ProcedureOutcome::Handled(Err(e));
    }
    let reason = parsed.reason.trim().to_string();
    let rlen = js_string_len(&reason);
    if !(1..=500).contains(&rlen) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Reason must be between 1 and 500 characters",
        )
        .with_zod_field_error("reason", "Must be between 1 and 500 characters")));
    }

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let expected_version = parsed.expected_version;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            op_name,
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(c) => c,
        };

        let result = (|| -> Result<Value, TrpcError> {
            let site_ok = db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &site_id))?;
            if !site_ok {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let idem_guard = TxIdempotencyGuard {
                device_id: &cmd.device_id,
                identity: cmd.identity(),
                idempotency_key: &cmd.envelope.idempotency_key,
                operation_kind: op_name,
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
            };
            let closed = db
                .with_conn(|conn| {
                    close_external_order_tx(
                        conn,
                        &tenant_id,
                        &site_id,
                        &id,
                        &user.id,
                        &cmd.device_id,
                        &cmd.envelope.operation_id,
                        expected_version,
                        &reason,
                        mode,
                        &idem_guard,
                        anchor.as_ref(),
                    )
                })
                .map_err(map_err)?;
            Ok(serde_json::to_value(closed).expect("close json"))
        })();

        match result {
            Ok(val) => {
                let effects = [JournalEffect {
                    kind: "external_order.updated",
                    resource_type: "external_order",
                    resource_id: id,
                    effect_data: None,
                }];
                finish_critical_command_ok(&db, &tenant_id, op_name, &cmd, &val, &effects);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                if let Some(replayed) =
                    finish_critical_command_err(&db, &tenant_id, op_name, &cmd, &err)
                {
                    return Ok(ProcedureOutput::ok(replayed));
                }
                Err(err)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner.map_err(wrap_external_order_error)),
        Err(_) => ProcedureOutcome::Handled(Err(wrap_external_order_error(TrpcError::new(
            TrpcCode::InternalServerError,
            "task join failed",
        )))),
    }
}

pub async fn reject(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    close_order(state, ctx, raw_input, CloseExternalOrderMode::Reject).await
}

pub async fn resolve_cancellation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    close_order(
        state,
        ctx,
        raw_input,
        CloseExternalOrderMode::ResolveCancellation,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_malformed_dedicated_key_never_falls_back_to_the_database_key() {
        let database = "ab".repeat(32);
        let dedicated = "cd".repeat(32);
        let mut config = ServerConfig::from_env();
        config.encryption_key = Some(database.clone());
        for (key, expected) in [
            (None, Some(database)),
            (Some(dedicated.clone()), Some(dedicated)),
            (Some("short".to_string()), None),
        ] {
            config.external_order_key = key;
            assert_eq!(resolve_external_order_key(&config), expected);
        }
    }
}
