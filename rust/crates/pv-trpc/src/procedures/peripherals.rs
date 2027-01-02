//! Peripherals procedures (`peripherals.*`, 15/15).

use std::net::IpAddr;
use std::time::Duration;

use pv_db::peripherals::{
    ESCPOS_DRAWER_KICK, EscPosTransportConfig, PERIPHERAL_KINDS, PeripheralsError,
    active_peripherals_for_site, build_escpos_bytes, build_test_banner_document,
    claim_cash_drawer_approval, claim_restaurant_print_job, enqueue_hardware_outbox,
    find_active_peripheral, is_allowed_escpos_tcp_ip, leaves_paper_in_doubt, list_peripherals,
    load_peripheral, parse_escpos_drawer_config, parse_escpos_printer_config, peek_hardware_outbox,
    record_cash_drawer_dispatch, register_peripheral, release_cash_drawer_approval,
    remove_peripheral, render_sale_receipt_escpos_bytes, render_sale_receipt_html_response,
    render_sale_receipt_share_response, retry_hardware_outbox, set_peripheral_active,
    settle_print_job, stamp_peripheral_test_result, update_peripheral,
    validate_escpos_tcp_target_config,
};
use pv_db::sales_read::{GetSaleRecordOutcome, get_sale_record};
use pv_db::{ensure_tenant_site, epoch_ms_to_iso_utc, js_string_len, now_epoch_ms};
use serde::{Deserialize, Deserializer};
use serde_json::{Map, Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpStream;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site)?;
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
    requested_site: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site)?;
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
    requested_site: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site)?;
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_err(err: PeripheralsError) -> TrpcError {
    match err {
        PeripheralsError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        PeripheralsError::BadRequest {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        PeripheralsError::Conflict {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        PeripheralsError::Forbidden {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code),
        PeripheralsError::Db(e) => TrpcError::from(e),
    }
}

fn site_not_found() -> TrpcError {
    TrpcError::new(TrpcCode::NotFound, "Site not found")
}

fn sale_not_found() -> TrpcError {
    TrpcError::new(TrpcCode::NotFound, "Sale not found").with_error_code("SALE_NOT_FOUND")
}

// ============================================================================
// Async ESC/POS Hardware Transport (mock / LAN TCP / USB+serial stubs)
// ============================================================================

struct HardwareTransportError {
    kind: &'static str,
    message: String,
    details: Option<Value>,
}

async fn write_escpos_transport(
    cfg: &EscPosTransportConfig,
    bytes: &[u8],
) -> Result<(), HardwareTransportError> {
    match cfg.channel.as_str() {
        "mock" => Ok(()),
        "usb" => Err(HardwareTransportError {
            kind: "DRIVER_NOT_IMPLEMENTED",
            message: "USB ESC/POS transport pending — register with channel=tcp or mock".into(),
            details: None,
        }),
        "serial" => Err(HardwareTransportError {
            kind: "DRIVER_NOT_IMPLEMENTED",
            message: "Serial ESC/POS transport pending — register with channel=tcp or mock".into(),
            details: None,
        }),
        "tcp" => {
            let host = cfg.host.as_deref().map(str::trim).unwrap_or("");
            let port = cfg.port.unwrap_or(9100);
            let issues = validate_escpos_tcp_target_config("tcp", Some(host), Some(port));
            if !issues.is_empty() {
                return Err(HardwareTransportError {
                    kind: "INVALID_CONFIG",
                    message: issues.join("; "),
                    details: Some(json!({ "host": host, "port": port })),
                });
            }

            let target_ip: IpAddr =
                if let Ok(ip) = host.split('%').next().unwrap_or(host).parse::<IpAddr>() {
                    if !is_allowed_escpos_tcp_ip(ip) {
                        return Err(HardwareTransportError {
                            kind: "INVALID_CONFIG",
                            message: "ESC/POS TCP host must be a private LAN address".into(),
                            details: Some(json!({ "host": host, "port": port })),
                        });
                    }
                    ip
                } else {
                    let addrs: Vec<IpAddr> = tokio::net::lookup_host((host, port as u16))
                        .await
                        .map_err(|e| HardwareTransportError {
                            kind: "DEVICE_OFFLINE",
                            message: e.to_string(),
                            details: Some(json!({ "host": host, "port": port })),
                        })?
                        .map(|sa| sa.ip())
                        .collect();
                    if addrs.is_empty() || addrs.iter().any(|&ip| !is_allowed_escpos_tcp_ip(ip)) {
                        return Err(HardwareTransportError {
                            kind: "INVALID_CONFIG",
                            message: "ESC/POS TCP host resolved outside private LAN ranges".into(),
                            details: Some(json!({ "host": host, "port": port })),
                        });
                    }
                    addrs[0]
                };

            let timeout_ms = cfg.timeout_ms.unwrap_or(3000) as u64;
            let connect_fut = TcpStream::connect((target_ip, port as u16));
            let mut stream =
                match tokio::time::timeout(Duration::from_millis(timeout_ms), connect_fut).await {
                    Ok(Ok(s)) => s,
                    Ok(Err(e)) => {
                        return Err(HardwareTransportError {
                            kind: "DEVICE_OFFLINE",
                            message: e.to_string(),
                            details: Some(json!({ "host": host, "port": port })),
                        });
                    }
                    Err(_) => {
                        return Err(HardwareTransportError {
                            kind: "DEVICE_TIMEOUT",
                            message: "Connect timed out".into(),
                            details: Some(json!({
                                "host": host,
                                "port": port,
                                "timeoutMs": timeout_ms,
                            })),
                        });
                    }
                };

            stream
                .write_all(bytes)
                .await
                .map_err(|e| HardwareTransportError {
                    kind: "PROTOCOL_ERROR",
                    message: e.to_string(),
                    details: None,
                })?;
            let _ = stream.shutdown().await;
            Ok(())
        }
        other => Err(HardwareTransportError {
            kind: "INVALID_CONFIG",
            message: format!("Unknown ESC/POS channel: {other}"),
            details: None,
        }),
    }
}

/// Prints the tickets a restaurant command just queued, without delaying its answer.
/// Fastify's worker only looks every 30 seconds, and without an upstream there is none.
pub(crate) fn dispatch_restaurant_print_jobs(state: &AppState, tenant_id: String) {
    let db = state.db.clone();
    let worker_can_retry = state.proxy.is_some();
    tokio::spawn(async move {
        loop {
            let (db2, tid) = (db.clone(), tenant_id.clone());
            let claimed = tokio::task::spawn_blocking(move || {
                db2.with_conn(|conn| claim_restaurant_print_job(conn, &tid))
            })
            .await;
            let job = match claimed {
                Ok(Ok(Some(job))) => job,
                Ok(Ok(None)) => return,
                Ok(Err(err)) => {
                    tracing::warn!(?err, "could not claim a queued restaurant ticket");
                    return;
                }
                Err(_) => return,
            };
            let sent = match &job.printer {
                Ok(cfg) => tokio::time::timeout(
                    Duration::from_secs(30),
                    write_escpos_transport(cfg, &job.bytes),
                )
                .await
                .unwrap_or_else(|_| {
                    Err(HardwareTransportError {
                        kind: "UNKNOWN",
                        message: "The printer stopped answering".into(),
                        details: None,
                    })
                }),
                Err(reason) => Err(HardwareTransportError {
                    kind: "INVALID_CONFIG",
                    message: reason.clone(),
                    details: None,
                }),
            };
            let failure = sent.err().map(|err| {
                let recoverable = !matches!(err.kind, "INVALID_CONFIG" | "DRIVER_NOT_IMPLEMENTED");
                tracing::warn!(
                    error_code = err.kind,
                    job_id = job.id,
                    "restaurant ticket failed"
                );
                let error = json!({
                    "errorCode": err.kind,
                    "providerMessage": err.message,
                    "recoverable": recoverable,
                    "details": err.details,
                });
                let retry_at = (recoverable && worker_can_retry)
                    .then(|| epoch_ms_to_iso_utc(now_epoch_ms() + 60_000));
                (error, retry_at)
            });
            let (db2, tid) = (db.clone(), tenant_id.clone());
            let settled = tokio::task::spawn_blocking(move || {
                let (error, retry_at) = failure.unzip();
                db2.with_conn(|conn| {
                    settle_print_job(
                        conn,
                        &tid,
                        &job,
                        error.as_ref(),
                        retry_at.flatten().as_deref(),
                    )
                })
            })
            .await;
            if let Ok(Err(err)) = settled {
                tracing::warn!(?err, "could not record a restaurant ticket outcome");
                return;
            }
        }
    });
}

// ============================================================================
// Input DTOs
// ============================================================================

fn deserialize_optional_nullable_string<'de, D>(
    deserializer: D,
) -> Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SiteIdInput {
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct IdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaleSiteInput {
    sale_id: String,
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RegisterInput {
    site_id: String,
    kind: String,
    driver: String,
    #[serde(default = "default_empty_object")]
    config: Value,
    #[serde(default)]
    display_name: Option<String>,
}

fn default_empty_object() -> Value {
    json!({})
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateInput {
    id: String,
    #[serde(default)]
    driver: Option<String>,
    #[serde(default)]
    config: Option<Value>,
    #[serde(default, deserialize_with = "deserialize_optional_nullable_string")]
    display_name: Option<Option<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SetActiveInput {
    id: String,
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PrintReceiptInput {
    sale_id: String,
    site_id: String,
    #[serde(default)]
    idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KickCashDrawerInput {
    site_id: String,
    #[serde(default)]
    approval_request_id: Option<String>,
    #[serde(default)]
    idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BuildDrawerKickBytesInput {
    site_id: String,
    #[serde(default)]
    approval_request_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PeekHardwareOutboxInput {
    #[serde(default = "default_20")]
    limit: i64,
}

fn default_20() -> i64 {
    20
}

fn normalize_idempotency_key(raw: Option<String>) -> Result<Option<String>, TrpcError> {
    match raw {
        None => Ok(None),
        Some(s) if s.is_empty() => Ok(None),
        Some(s) if js_string_len(&s) <= 128 => Ok(Some(s)),
        Some(_) => Err(TrpcError::new(
            TrpcCode::BadRequest,
            "idempotencyKey must be 128 characters or fewer",
        )),
    }
}

fn normalize_display_name(raw: Option<String>) -> Result<Option<String>, TrpcError> {
    match raw {
        None => Ok(None),
        Some(s) => {
            let trimmed = s.trim();
            let len = js_string_len(trimmed);
            if len == 0 || len > 120 {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Display name must be between 1 and 120 characters",
                ));
            }
            Ok(Some(trimmed.to_string()))
        }
    }
}

// ============================================================================
// Read Procedures
// ============================================================================

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) = require_manager_or_admin(state, ctx, "peripherals.list", None) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let parsed: SiteIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.list input: {e}"),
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
        )));
    }
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "peripherals.list", Some(&parsed.site_id)) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<Value, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &parsed.site_id)? {
                return Err(site_not_found());
            }
            let rows = list_peripherals(conn, &tenant_id, &parsed.site_id).map_err(map_err)?;
            Ok(json!(rows))
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(e)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn active_for_site(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) = require_tenant(&state.db, ctx, "peripherals.activeForSite", None) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let parsed: SiteIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.activeForSite input: {e}"),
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
        )));
    }
    let (_, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "peripherals.activeForSite",
        Some(&parsed.site_id),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<Value, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &parsed.site_id)? {
                return Err(site_not_found());
            }
            let rows =
                active_peripherals_for_site(conn, &tenant_id, &parsed.site_id).map_err(map_err)?;
            Ok(json!(rows))
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(e)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn render_receipt_html(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) = require_tenant(&state.db, ctx, "peripherals.renderReceiptHtml", None) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let parsed: SaleSiteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.renderReceiptHtml input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "saleId and siteId are required",
            )));
        }
    };
    if parsed.sale_id.is_empty() || parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "saleId and siteId are required",
        )));
    }
    let (user, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "peripherals.renderReceiptHtml",
        Some(&parsed.site_id),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<Value, TrpcError> {
            let sale = match get_sale_record(conn, &tenant_id, &parsed.sale_id)? {
                GetSaleRecordOutcome::Found(s) => s,
                GetSaleRecordOutcome::NotFound => return Err(sale_not_found()),
            };
            if !ensure_tenant_site(conn, &tenant_id, &parsed.site_id)? {
                return Err(site_not_found());
            }
            render_sale_receipt_html_response(
                conn,
                &tenant_id,
                &parsed.site_id,
                &user.id,
                &user.role,
                &sale,
            )
            .map_err(map_err)
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(e)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn render_receipt_share(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) = require_tenant(&state.db, ctx, "peripherals.renderReceiptShare", None) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let parsed: SaleSiteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.renderReceiptShare input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "saleId and siteId are required",
            )));
        }
    };
    if parsed.sale_id.is_empty() || parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "saleId and siteId are required",
        )));
    }
    let (user, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "peripherals.renderReceiptShare",
        Some(&parsed.site_id),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<Value, TrpcError> {
            let sale = match get_sale_record(conn, &tenant_id, &parsed.sale_id)? {
                GetSaleRecordOutcome::Found(s) => s,
                GetSaleRecordOutcome::NotFound => return Err(sale_not_found()),
            };
            if !ensure_tenant_site(conn, &tenant_id, &parsed.site_id)? {
                return Err(site_not_found());
            }
            render_sale_receipt_share_response(
                conn,
                &tenant_id,
                &parsed.site_id,
                &user.id,
                &user.role,
                &sale,
            )
            .map_err(map_err)
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(e)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn build_receipt_bytes(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) = require_tenant(&state.db, ctx, "peripherals.buildReceiptBytes", None) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let parsed: SaleSiteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.buildReceiptBytes input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "saleId and siteId are required",
            )));
        }
    };
    if parsed.sale_id.is_empty() || parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "saleId and siteId are required",
        )));
    }
    let (user, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "peripherals.buildReceiptBytes",
        Some(&parsed.site_id),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<Value, TrpcError> {
            let sale = match get_sale_record(conn, &tenant_id, &parsed.sale_id)? {
                GetSaleRecordOutcome::Found(s) => s,
                GetSaleRecordOutcome::NotFound => return Err(sale_not_found()),
            };
            if !ensure_tenant_site(conn, &tenant_id, &parsed.site_id)? {
                return Err(site_not_found());
            }
            if pv_db::sales_read::check_can_view_sale_draft(
                conn,
                &tenant_id,
                Some(&parsed.site_id),
                &user.id,
                &user.role,
                &sale,
            )
            .is_err()
            {
                return Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "You do not have permission to view this sale draft",
                ));
            }
            let printer = find_active_peripheral(conn, &tenant_id, &parsed.site_id, "printer")
                .map_err(map_err)?;
            let Some(printer) = printer else {
                return Ok(json!({
                    "status": "system-fallback",
                    "bytes": [],
                    "paperWidth": Value::Null,
                    "characterSet": Value::Null,
                    "transportHint": Value::Null,
                }));
            };
            if printer.driver != "escpos" {
                return Ok(json!({
                    "status": "system-fallback",
                    "bytes": [],
                    "paperWidth": Value::Null,
                    "characterSet": Value::Null,
                    "transportHint": Value::Null,
                }));
            }
            let cfg = parse_escpos_printer_config(&printer.config).map_err(|_| {
                TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid ESC/POS printer configuration",
                )
            })?;
            let (bytes, _) =
                render_sale_receipt_escpos_bytes(conn, &tenant_id, &parsed.site_id, &sale, &cfg)
                    .map_err(map_err)?;
            let byte_nums: Vec<u8> = bytes;
            Ok(json!({
                "status": "ready",
                "bytes": byte_nums,
                "paperWidth": cfg.paper_width,
                "characterSet": cfg.character_set,
                "transportHint": cfg.to_transport_hint(),
            }))
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(e)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn build_drawer_kick_bytes(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) =
        require_cashier_manager_or_admin(state, ctx, "peripherals.buildDrawerKickBytes", None)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: BuildDrawerKickBytesInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.buildDrawerKickBytes input: {e}"),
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
        )));
    }
    if let Some(ref req_id) = parsed.approval_request_id
        && req_id.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "approvalRequestId cannot be empty",
        )));
    }

    let (user, tenant_id) = match require_cashier_manager_or_admin(
        state,
        ctx,
        "peripherals.buildDrawerKickBytes",
        Some(&parsed.site_id),
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let cmd = match begin_critical_command(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "peripherals.buildDrawerKickBytes",
        &raw_for_hash,
    ) {
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Ok(CriticalCommandGate::Cached(cached)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
        }
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let tid = tenant_id.clone();
    let op_id = cmd.envelope.operation_id.clone();
    let dev_id = cmd.device_id.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<Value, TrpcError> {
            if !ensure_tenant_site(conn, &tid, &parsed.site_id)? {
                return Err(site_not_found());
            }
            let drawer = find_active_peripheral(conn, &tid, &parsed.site_id, "cash_drawer")
                .map_err(map_err)?;
            let Some(drawer) = drawer else {
                return Ok(json!({
                    "status": "no-drawer-registered",
                    "bytes": [],
                    "transportHint": Value::Null,
                }));
            };
            if drawer.driver != "escpos" {
                return Ok(json!({
                    "status": "no-drawer-registered",
                    "bytes": [],
                    "transportHint": Value::Null,
                }));
            }
            let Ok(cfg) = parse_escpos_drawer_config(&drawer.config) else {
                return Ok(json!({
                    "status": "no-drawer-registered",
                    "bytes": [],
                    "transportHint": Value::Null,
                }));
            };

            let claim = claim_cash_drawer_approval(
                conn,
                anchor.as_ref(),
                &tid,
                &parsed.site_id,
                &user.id,
                &user.role,
                parsed.approval_request_id.as_deref(),
                Some(&op_id),
            )
            .map_err(map_err)?;

            if let Err(err) = record_cash_drawer_dispatch(
                conn,
                anchor.as_ref(),
                &tid,
                &parsed.site_id,
                &user.id,
                Some(&dev_id),
                claim.as_ref(),
                &drawer.id,
                "hub_client",
            ) {
                if let Some(ref c) = claim {
                    release_cash_drawer_approval(conn, &tid, c);
                }
                return Err(map_err(err));
            }

            Ok(json!({
                "status": "ready",
                "bytes": ESCPOS_DRAWER_KICK.to_vec(),
                "transportHint": cfg.to_transport_hint(),
            }))
        })
    })
    .await;

    match res {
        Ok(Ok(data)) => {
            finish_critical_command_ok(
                &state.db,
                &tenant_id,
                "peripherals.buildDrawerKickBytes",
                &cmd,
                &data,
                &[],
            );
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data)))
        }
        Ok(Err(err)) => {
            if let Some(replayed) = finish_critical_command_err(
                &state.db,
                &tenant_id,
                "peripherals.buildDrawerKickBytes",
                &cmd,
                &err,
            ) {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(replayed)));
            }
            ProcedureOutcome::Handled(Err(err))
        }
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            let _ = finish_critical_command_err(
                &state.db,
                &tenant_id,
                "peripherals.buildDrawerKickBytes",
                &cmd,
                &err,
            );
            ProcedureOutcome::Handled(Err(err))
        }
    }
}

pub async fn peek_hardware_outbox_proc(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "peripherals.peekHardwareOutbox", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: PeekHardwareOutboxInput = match raw_input {
        Some(v) if !v.is_null() => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.peekHardwareOutbox input: {e}"),
                )));
            }
        },
        _ => PeekHardwareOutboxInput { limit: 20 },
    };
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| peek_hardware_outbox(conn, &tenant_id, parsed.limit))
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

// ============================================================================
// Admin CRUD Procedures
// ============================================================================

pub async fn register(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) = require_admin(state, ctx, "peripherals.register", None) {
        return ProcedureOutcome::Handled(Err(err));
    }
    let parsed: RegisterInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.register input: {e}"),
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
    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId is required",
        )));
    }
    if !PERIPHERAL_KINDS.contains(&parsed.kind.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid peripheral kind: {}", parsed.kind),
        )));
    }
    let driver = parsed.driver.trim().to_string();
    let driver_len = js_string_len(&driver);
    if driver_len == 0 || driver_len > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Driver id must be between 1 and 64 characters",
        )));
    }
    let display_name = match normalize_display_name(parsed.display_name) {
        Ok(v) => v,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !parsed.config.is_object() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "config must be an object",
        )));
    }

    let (_, tenant_id) =
        match require_admin(state, ctx, "peripherals.register", Some(&parsed.site_id)) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<Value, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &parsed.site_id)? {
                return Err(site_not_found());
            }
            let row = register_peripheral(
                conn,
                &tenant_id,
                &parsed.site_id,
                &parsed.kind,
                &driver,
                &parsed.config,
                display_name.as_deref(),
            )
            .map_err(map_err)?;
            Ok(json!(row))
        })
    })
    .await
    {
        Ok(Ok(data)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(data))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(e)),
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
    let (_, tenant_id) = match require_admin(state, ctx, "peripherals.update", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: UpdateInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.update input: {e}"),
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
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "id is required",
        )));
    }
    let driver = match parsed.driver {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            let len = js_string_len(&trimmed);
            if len == 0 || len > 64 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Driver id must be between 1 and 64 characters",
                )));
            }
            Some(trimmed)
        }
        None => None,
    };
    if let Some(ref cfg) = parsed.config
        && !cfg.is_object()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "config must be an object",
        )));
    }
    let display_name = match parsed.display_name {
        None => None,
        Some(inner) => match normalize_display_name(inner) {
            Ok(v) => Some(v),
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        },
    };

    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let dn_ref = display_name.as_ref().map(|opt| opt.as_deref());
            update_peripheral(
                conn,
                &tenant_id,
                &parsed.id,
                driver.as_deref(),
                parsed.config.as_ref(),
                dn_ref,
            )
        })
    })
    .await
    {
        Ok(Ok(row)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(row)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn set_active(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "peripherals.setActive", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: SetActiveInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.setActive input: {e}"),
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
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "id is required",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| set_peripheral_active(conn, &tenant_id, &parsed.id, parsed.is_active))
    })
    .await
    {
        Ok(Ok(row)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!(row)))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn test(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "peripherals.test", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.test input: {e}"),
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
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "id is required",
        )));
    }

    let db = state.db.clone();
    let tid = tenant_id.clone();
    let pid = parsed.id.clone();
    let row = match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| load_peripheral(conn, &tid, &pid))
    })
    .await
    {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };

    // Execute adapter test (async for ESC/POS network transport).
    let (status_ok, message, details): (bool, String, Option<Value>) = match (
        row.kind.as_str(),
        row.driver.as_str(),
    ) {
        ("printer", "system") => (
            true,
            "System printer registered. Use Ctrl+P or the Reimprimir flow to print a real receipt."
                .to_string(),
            Some(json!({ "kind": "REGISTRATION_ONLY" })),
        ),
        ("payment_terminal", "manual") => (
            true,
            "Manual entry adapter — no real terminal to test. Use the sales flow to charge."
                .to_string(),
            None,
        ),
        ("scanner", "wedge") => (
            true,
            "Keyboard wedge scanner registered. Open /sales and scan a code to verify.".to_string(),
            None,
        ),
        ("printer", "escpos") => match parse_escpos_printer_config(&row.config) {
            Ok(cfg) => {
                let banner = build_test_banner_document();
                let bytes = build_escpos_bytes(&banner, &cfg.paper_width, &cfg.character_set);
                match write_escpos_transport(&cfg, &bytes).await {
                    Ok(()) => (true, "ESC/POS test page sent.".to_string(), None),
                    Err(err) => {
                        let mut det = match err.details {
                            Some(Value::Object(m)) => m,
                            _ => Map::new(),
                        };
                        det.insert("kind".into(), json!(err.kind));
                        (false, err.message, Some(Value::Object(det)))
                    }
                }
            }
            Err(msg) => (false, msg, Some(json!({ "kind": "INVALID_CONFIG" }))),
        },
        ("cash_drawer", "escpos") => match parse_escpos_drawer_config(&row.config) {
            Ok(cfg) => match write_escpos_transport(&cfg, &ESCPOS_DRAWER_KICK).await {
                Ok(()) => (true, "Drawer pulse sent.".to_string(), None),
                Err(err) => {
                    let mut det = match err.details {
                        Some(Value::Object(m)) => m,
                        _ => Map::new(),
                    };
                    det.insert("kind".into(), json!(err.kind));
                    (false, err.message, Some(Value::Object(det)))
                }
            },
            Err(msg) => (false, msg, Some(json!({ "kind": "INVALID_CONFIG" }))),
        },
        _ => (
            false,
            "Driver not implemented for this kind yet.".to_string(),
            Some(json!({ "code": "PERIPHERAL_DRIVER_NOT_IMPLEMENTED" })),
        ),
    };

    let mut stored_details = match details.clone() {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    if !message.is_empty() {
        let truncated: String = message.chars().take(512).collect();
        stored_details.insert("message".into(), json!(truncated));
    }
    let stored_details_val = if stored_details.is_empty() {
        None
    } else {
        Some(Value::Object(stored_details))
    };

    let db2 = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db2.with_conn(|conn| {
            stamp_peripheral_test_result(
                conn,
                &tenant_id,
                &row,
                status_ok,
                stored_details_val.as_ref(),
            )
        })
    })
    .await
    {
        Ok(Ok((true, updated))) => {
            let mut resp = Map::new();
            resp.insert(
                "status".into(),
                json!(if status_ok { "ok" } else { "failed" }),
            );
            resp.insert("message".into(), json!(message));
            if let Some(d) = details {
                resp.insert("details".into(), d);
            }
            resp.insert("peripheral".into(), json!(updated));
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(Value::Object(resp))))
        }
        Ok(Ok((false, updated))) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "status": "failed",
            "message": "Configuration changed while the test was running. Test the current connection again.",
            "details": { "kind": "STALE_CONFIG" },
            "peripheral": updated,
        })))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn remove(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "peripherals.remove", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.remove input: {e}"),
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
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "id is required",
        )));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| remove_peripheral(conn, &tenant_id, &parsed.id))
    })
    .await
    {
        Ok(Ok(())) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({ "ok": true })))),
        Ok(Err(e)) => ProcedureOutcome::Handled(Err(map_err(e))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// Hardware Action Procedures
// ============================================================================

pub async fn print_receipt(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) = require_cashier_manager_or_admin(state, ctx, "peripherals.printReceipt", None)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let parsed: PrintReceiptInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.printReceipt input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "saleId and siteId are required",
            )));
        }
    };
    if parsed.sale_id.is_empty() || parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "saleId and siteId are required",
        )));
    }
    let idempotency_key = match normalize_idempotency_key(parsed.idempotency_key) {
        Ok(k) => k,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (user, tenant_id) = match require_cashier_manager_or_admin(
        state,
        ctx,
        "peripherals.printReceipt",
        Some(&parsed.site_id),
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    enum PrintPrep {
        SystemFallback,
        DriverNotImplemented,
        Ready {
            peripheral_id: String,
            cfg: Box<EscPosTransportConfig>,
            bytes: Vec<u8>,
            payload: Value,
        },
    }

    let db = state.db.clone();
    let tid = tenant_id.clone();
    let sale_id = parsed.sale_id.clone();
    let site_id = parsed.site_id.clone();

    let prep = match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<PrintPrep, TrpcError> {
            let sale = match get_sale_record(conn, &tid, &sale_id)? {
                GetSaleRecordOutcome::Found(s) => s,
                GetSaleRecordOutcome::NotFound => return Err(sale_not_found()),
            };
            if !ensure_tenant_site(conn, &tid, &site_id)? {
                return Err(site_not_found());
            }
            if pv_db::sales_read::check_can_view_sale_draft(
                conn,
                &tid,
                Some(&site_id),
                &user.id,
                &user.role,
                &sale,
            )
            .is_err()
            {
                return Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "You do not have permission to view this sale draft",
                ));
            }
            let printer =
                find_active_peripheral(conn, &tid, &site_id, "printer").map_err(map_err)?;
            let Some(printer) = printer else {
                return Ok(PrintPrep::SystemFallback);
            };
            if printer.driver == "system" {
                return Ok(PrintPrep::SystemFallback);
            }
            if printer.driver != "escpos" {
                return Ok(PrintPrep::DriverNotImplemented);
            }
            let cfg = parse_escpos_printer_config(&printer.config).map_err(|msg| {
                TrpcError::new(TrpcCode::BadRequest, msg)
                    .with_error_code("PERIPHERAL_CONFIG_INVALID")
            })?;
            let (bytes, legacy_doc) =
                render_sale_receipt_escpos_bytes(conn, &tid, &site_id, &sale, &cfg)
                    .map_err(map_err)?;
            let payload = json!({
                "kind": "print-receipt",
                "document": legacy_doc,
                "escposBytes": bytes,
                "saleId": sale.id,
                "siteId": site_id,
            });
            Ok(PrintPrep::Ready {
                peripheral_id: printer.id,
                cfg: Box::new(cfg),
                bytes,
                payload,
            })
        })
    })
    .await
    {
        Ok(Ok(p)) => p,
        Ok(Err(e)) => return ProcedureOutcome::Handled(Err(e)),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };

    match prep {
        PrintPrep::SystemFallback => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "status": "system-fallback"
        })))),
        PrintPrep::DriverNotImplemented => {
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                "status": "fallback",
                "error": "DRIVER_NOT_IMPLEMENTED",
                "errorMessage": "Active printer driver is not registered",
            }))))
        }
        PrintPrep::Ready {
            peripheral_id,
            cfg,
            bytes,
            payload,
        } => match write_escpos_transport(&cfg, &bytes).await {
            Ok(()) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                "status": "printed"
            })))),
            // The outbox worker runs in Fastify, so without it nothing would print a queued job.
            Err(hw_err) if state.proxy.is_none() => {
                // `system-fallback` has no field for the cause, and the message can hold a host.
                tracing::warn!(
                    error_code = hw_err.kind,
                    peripheral_id,
                    "receipt printer failed; the caller prints instead"
                );
                let value = if leaves_paper_in_doubt(Some(&json!({ "errorCode": hw_err.kind }))) {
                    json!({
                        "status": "fallback",
                        "error": hw_err.kind,
                        "errorMessage": hw_err.message,
                        "retryQueued": false,
                    })
                } else {
                    json!({ "status": "system-fallback" })
                };
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(value)))
            }
            Err(hw_err) => {
                let db2 = state.db.clone();
                let err_kind = hw_err.kind;
                let err_msg = hw_err.message.clone();
                let next_retry = epoch_ms_to_iso_utc(now_epoch_ms() + 60_000);
                let last_err = json!({
                    "errorCode": err_kind,
                    "providerMessage": err_msg,
                    "recoverable": true,
                });
                let retry_queued = tokio::task::spawn_blocking(move || {
                    db2.with_conn(|conn| {
                        enqueue_hardware_outbox(
                            conn,
                            &tenant_id,
                            "print-receipt",
                            Some(&peripheral_id),
                            &payload,
                            "retrying",
                            1,
                            Some(&next_retry),
                            Some(&last_err),
                            idempotency_key.as_deref(),
                        )
                    })
                })
                .await
                .ok()
                .and_then(Result::ok)
                .is_some();

                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
                    "status": "fallback",
                    "error": err_kind,
                    "errorMessage": hw_err.message,
                    "retryQueued": retry_queued,
                }))))
            }
        },
    }
}

pub async fn kick_cash_drawer(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    if let Err(err) =
        require_cashier_manager_or_admin(state, ctx, "peripherals.kickCashDrawer", None)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: KickCashDrawerInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.kickCashDrawer input: {e}"),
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
        )));
    }
    if let Some(ref req_id) = parsed.approval_request_id
        && req_id.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "approvalRequestId cannot be empty",
        )));
    }
    let idempotency_key = match normalize_idempotency_key(parsed.idempotency_key) {
        Ok(k) => k,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let (user, tenant_id) = match require_cashier_manager_or_admin(
        state,
        ctx,
        "peripherals.kickCashDrawer",
        Some(&parsed.site_id),
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let cmd = match begin_critical_command(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "peripherals.kickCashDrawer",
        &raw_for_hash,
    ) {
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Ok(CriticalCommandGate::Cached(cached)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
        }
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    enum KickPrep {
        NoDrawer,
        DriverNotImplemented,
        Dispatched {
            peripheral_id: String,
            cfg: Box<EscPosTransportConfig>,
        },
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let tid = tenant_id.clone();
    let site_id = parsed.site_id.clone();
    let op_id = cmd.envelope.operation_id.clone();
    let dev_id = cmd.device_id.clone();

    let prep_res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| -> Result<KickPrep, TrpcError> {
            if !ensure_tenant_site(conn, &tid, &site_id)? {
                return Err(site_not_found());
            }
            let drawer =
                find_active_peripheral(conn, &tid, &site_id, "cash_drawer").map_err(map_err)?;
            let Some(drawer) = drawer else {
                return Ok(KickPrep::NoDrawer);
            };
            if drawer.driver != "escpos" {
                return Ok(KickPrep::DriverNotImplemented);
            }
            let cfg = parse_escpos_drawer_config(&drawer.config).map_err(|msg| {
                TrpcError::new(TrpcCode::BadRequest, msg)
                    .with_error_code("PERIPHERAL_CONFIG_INVALID")
            })?;

            let claim = claim_cash_drawer_approval(
                conn,
                anchor.as_ref(),
                &tid,
                &site_id,
                &user.id,
                &user.role,
                parsed.approval_request_id.as_deref(),
                Some(&op_id),
            )
            .map_err(map_err)?;

            if let Err(err) = record_cash_drawer_dispatch(
                conn,
                anchor.as_ref(),
                &tid,
                &site_id,
                &user.id,
                Some(&dev_id),
                claim.as_ref(),
                &drawer.id,
                "server",
            ) {
                if let Some(ref c) = claim {
                    release_cash_drawer_approval(conn, &tid, c);
                }
                return Err(map_err(err));
            }
            Ok(KickPrep::Dispatched {
                peripheral_id: drawer.id,
                cfg: Box::new(cfg),
            })
        })
    })
    .await;

    let response_value = match prep_res {
        Ok(Ok(KickPrep::NoDrawer)) => json!({ "status": "no-drawer-registered" }),
        Ok(Ok(KickPrep::DriverNotImplemented)) => json!({
            "status": "error",
            "error": "DRIVER_NOT_IMPLEMENTED",
            "errorMessage": "Active drawer driver is not registered",
        }),
        Ok(Ok(KickPrep::Dispatched { peripheral_id, cfg })) => {
            match write_escpos_transport(&cfg, &ESCPOS_DRAWER_KICK).await {
                Ok(()) => json!({ "status": "ok" }),
                // A queued kick would open the drawer long after the operator gave up on it.
                Err(hw_err) if state.proxy.is_none() => json!({
                    "status": "error",
                    "error": hw_err.kind,
                    "errorMessage": hw_err.message,
                }),
                Err(hw_err) => {
                    let db2 = state.db.clone();
                    let tid2 = tenant_id.clone();
                    let site_id2 = parsed.site_id.clone();
                    let err_kind = hw_err.kind;
                    let err_msg = hw_err.message.clone();
                    let next_retry = epoch_ms_to_iso_utc(now_epoch_ms() + 60_000);
                    let last_err = json!({
                        "errorCode": err_kind,
                        "providerMessage": err_msg,
                        "recoverable": true,
                    });
                    let payload = json!({
                        "kind": "kick-drawer",
                        "siteId": site_id2,
                    });
                    let _ = tokio::task::spawn_blocking(move || {
                        db2.with_conn(|conn| {
                            enqueue_hardware_outbox(
                                conn,
                                &tid2,
                                "kick-drawer",
                                Some(&peripheral_id),
                                &payload,
                                "retrying",
                                1,
                                Some(&next_retry),
                                Some(&last_err),
                                idempotency_key.as_deref(),
                            )
                        })
                    })
                    .await;
                    json!({
                        "status": "error",
                        "error": err_kind,
                        "errorMessage": hw_err.message,
                    })
                }
            }
        }
        Ok(Err(err)) => {
            if let Some(replayed) = finish_critical_command_err(
                &state.db,
                &tenant_id,
                "peripherals.kickCashDrawer",
                &cmd,
                &err,
            ) {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(replayed)));
            }
            return ProcedureOutcome::Handled(Err(err));
        }
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            let _ = finish_critical_command_err(
                &state.db,
                &tenant_id,
                "peripherals.kickCashDrawer",
                &cmd,
                &err,
            );
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    finish_critical_command_ok(
        &state.db,
        &tenant_id,
        "peripherals.kickCashDrawer",
        &cmd,
        &response_value,
        &[],
    );
    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(response_value)))
}

pub async fn retry_hardware_outbox_proc(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "peripherals.retryHardwareOutbox", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: IdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid peripherals.retryHardwareOutbox input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "hardware_outbox row id is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "hardware_outbox row id is required",
        )));
    }
    if state.proxy.is_none() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Hardware jobs cannot be retried in this version",
        )
        .with_error_code("HARDWARE_RETRY_UNAVAILABLE")));
    }
    let db = state.db.clone();
    match tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| retry_hardware_outbox(conn, &tenant_id, &parsed.id))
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
