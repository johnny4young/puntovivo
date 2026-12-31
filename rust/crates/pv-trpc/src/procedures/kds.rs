//! Kitchen Display System (KDS) tRPC procedures:
//! `kds.{list,markReady,recall,transitionLine,resend,stations,routingTargets,saveStation,saveRoutingRule,removeRoutingRule}`.

use std::net::IpAddr;

use pv_db::kds::{
    KDS_READY_TTL_MINUTES, KdsActorScope, KdsError, KdsListResponse, KdsStationPrinterConfig,
    ListKdsRoutingTargetsArgs, PrinterConfigUpdate, RemoveKdsRoutingRuleArgs,
    SaveKdsRoutingRuleArgs, SaveKdsStationArgs, TransitionKdsLineArgs, list_kds_orders,
    list_kds_routing_targets, list_kds_stations, remove_kds_routing_rule_tx, resend_kds_order_tx,
    save_kds_routing_rule_tx, save_kds_station_tx, transition_kds_line_tx, transition_kds_order_tx,
};
use pv_db::modules::is_module_active_for_tenant;
use pv_db::{ensure_tenant_site, js_string_len};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

fn default_orders_limit() -> i64 {
    200
}

fn default_targets_limit() -> i64 {
    25
}

fn default_printer_mode() -> String {
    "none".to_string()
}

fn default_paper_width() -> String {
    "80mm".to_string()
}

fn default_character_set() -> String {
    "cp858".to_string()
}

fn default_copies() -> i64 {
    1
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

pub(crate) fn map_kds_err(err: KdsError) -> TrpcError {
    match err {
        KdsError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        KdsError::Forbidden {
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
        KdsError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        KdsError::Conflict {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        KdsError::Db(e) => TrpcError::from(e),
    }
}

async fn require_kds_operator(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    manager_only: bool,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if manager_only {
        if !matches!(user.role.as_str(), "manager" | "admin") {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "Only administrators and managers can perform this action",
            ));
        }
    } else if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        ));
    }

    let user_owned = user.clone();
    let tid = tenant_id.to_string();
    let db = state.db.clone();
    let tid_check = tid.clone();
    let active = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| is_module_active_for_tenant(conn, &tid_check, "kds"))
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))??;

    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'kds' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "kds" })));
    }
    Ok((user_owned, tid))
}

fn validate_non_empty_id(raw: &str, field: &str, max_len: usize) -> Result<String, TrpcError> {
    let len = js_string_len(raw);
    if len == 0 || len > max_len {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, format!("Invalid {field}")).with_zod_field_error(
                field,
                &format!("Must be between 1 and {max_len} characters"),
            ),
        );
    }
    Ok(raw.to_string())
}

fn is_valid_station_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    if bytes.is_empty() || bytes.len() > 80 {
        return false;
    }
    let first = bytes[0];
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) {
        return false;
    }
    bytes
        .iter()
        .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
}

fn is_allowed_private_ipv4(octets: [u8; 4]) -> bool {
    octets[0] == 10
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 168)
}

fn is_allowed_escpos_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_allowed_private_ipv4(v4.octets()),
        IpAddr::V6(v6) => {
            if v6.is_unspecified() || v6.is_loopback() {
                return false;
            }
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return is_allowed_private_ipv4(mapped.octets());
            }
            let seg0 = v6.segments()[0];
            (seg0 & 0xfe00) == 0xfc00
        }
    }
}

fn is_valid_hostname(host: &str) -> bool {
    let trimmed = host.strip_suffix('.').unwrap_or(host);
    if trimmed.is_empty() || trimmed.len() > 253 {
        return false;
    }
    for label in trimmed.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return false;
        }
        if !bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

fn validate_tcp_printer_target(
    host_opt: Option<&str>,
    port_opt: Option<i64>,
) -> Result<(), TrpcError> {
    let host = host_opt.map(str::trim).unwrap_or("");
    if host.is_empty() {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "ESC/POS TCP host is required")
                .with_zod_field_error("host", "ESC/POS TCP host is required"),
        );
    }
    if host.len() > 253
        || host
            .chars()
            .any(|c| matches!(c, '/' | '?' | '#' | '@' | '\\'))
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ESC/POS TCP host must be a hostname or IP address, not a URL or path",
        )
        .with_zod_field_error(
            "host",
            "ESC/POS TCP host must be a hostname or IP address, not a URL or path",
        ));
    }
    let ip_candidate = host.split('%').next().unwrap_or(host);
    if let Ok(ip) = ip_candidate.parse::<IpAddr>() {
        if !is_allowed_escpos_ip(ip) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ESC/POS TCP host must be a private LAN address",
            )
            .with_zod_field_error("host", "ESC/POS TCP host must be a private LAN address"));
        }
    } else if !is_valid_hostname(host) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ESC/POS TCP host must be a hostname or IP address, not a URL or path",
        )
        .with_zod_field_error(
            "host",
            "ESC/POS TCP host must be a hostname or IP address, not a URL or path",
        ));
    } else if host.eq_ignore_ascii_case("localhost") {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "ESC/POS TCP host cannot be localhost")
                .with_zod_field_error("host", "ESC/POS TCP host cannot be localhost"),
        );
    }

    let port = port_opt.unwrap_or(9100);
    if !matches!(port, 9100..=9103) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ESC/POS TCP port must be one of 9100, 9101, 9102, 9103",
        )
        .with_zod_field_error(
            "port",
            "ESC/POS TCP port must be one of 9100, 9101, 9102, 9103",
        ));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListKdsOrdersInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    station: Option<String>,
    #[serde(default = "default_orders_limit")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OrderVersionInput {
    id: String,
    expected_version: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TransitionLineInput {
    order_id: String,
    line_id: String,
    expected_version: i64,
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct KitchenSiteInput {
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListRoutingTargetsInput {
    site_id: String,
    target_kind: String,
    #[serde(default)]
    search: String,
    #[serde(default)]
    configured_only: bool,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<String>,
    #[serde(default = "default_targets_limit")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPrinterConfigInput {
    #[serde(default = "default_printer_mode")]
    mode: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    host: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    port: Option<i64>,
    #[serde(default = "default_paper_width")]
    paper_width: String,
    #[serde(default = "default_character_set")]
    character_set: String,
    #[serde(default = "default_copies")]
    copies: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveStationInput {
    site_id: String,
    code: String,
    name: String,
    is_active: bool,
    position: i64,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    printer_config: Option<Option<RawPrinterConfigInput>>,
    expected_version: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SaveRoutingRuleInput {
    site_id: String,
    target_kind: String,
    target_id: String,
    #[serde(deserialize_with = "crate::procedures::required_nullable")]
    expected_rule_id: Option<String>,
    expected_version: i64,
    #[serde(deserialize_with = "crate::procedures::required_nullable")]
    station_id: Option<String>,
    route: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RemoveRoutingRuleInput {
    site_id: String,
    target_kind: String,
    target_id: String,
    #[serde(deserialize_with = "crate::procedures::required_nullable")]
    expected_rule_id: Option<String>,
    expected_version: i64,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_kds_operator(state, ctx, "kds.list", false).await {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: ListKdsOrdersInput = match raw_input {
        None | Some(Value::Null) => ListKdsOrdersInput {
            site_id: None,
            station: None,
            limit: default_orders_limit(),
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid kds.list input: {err}"),
                )));
            }
        },
    };
    if !(1..=500).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid limit",
        )
        .with_zod_field_error("limit", "Must be between 1 and 500")));
    }
    if let Some(ref sid) = parsed.site_id
        && validate_non_empty_id(sid, "siteId", 128).is_err()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid siteId",
        )
        .with_zod_field_error("siteId", "Invalid siteId")));
    }
    if let Some(ref st) = parsed.station
        && validate_non_empty_id(st, "station", 80).is_err()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid station",
        )
        .with_zod_field_error("station", "Invalid station")));
    }

    let resolved_site = parsed.site_id.or_else(|| ctx.site_id.clone());
    let Some(site_id) = resolved_site else {
        let empty = KdsListResponse {
            items: Vec::new(),
            has_more: false,
            ready_ttl_minutes: KDS_READY_TTL_MINUTES,
        };
        let val = serde_json::to_value(empty).expect("KdsListResponse serializes");
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
    };

    let station = parsed.station;
    let limit = parsed.limit;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let out = list_kds_orders(conn, &tenant_id, &site_id, station.as_deref(), limit)?;
            let val = serde_json::to_value(out)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
            Ok(ProcedureOutput::ok(val))
        })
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

pub async fn mark_ready(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    transition_order_common(state, ctx, raw_input, "kds.markReady", "ready").await
}

pub async fn recall(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    transition_order_common(state, ctx, raw_input, "kds.recall", "pending").await
}

async fn transition_order_common(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
    procedure: &str,
    target: &'static str,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_kds_operator(state, ctx, procedure, false).await {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: OrderVersionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid {procedure} input: {err}"),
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
    let id = match validate_non_empty_id(&parsed.id, "id", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if parsed.expected_version <= 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "expectedVersion must be positive",
        )
        .with_zod_field_error("expectedVersion", "Must be positive")));
    }

    let site_id = ctx.site_id.clone();
    let expected_version = parsed.expected_version;
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                let scope = KdsActorScope {
                    tenant_id: &tenant_id,
                    site_id: site_id.as_deref(),
                    actor_id: &user.id,
                };
                transition_kds_order_tx(
                    conn,
                    anchor.as_ref(),
                    &scope,
                    &id,
                    target,
                    expected_version,
                )
            })
            .map_err(map_kds_err)?;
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

pub async fn transition_line(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_kds_operator(state, ctx, "kds.transitionLine", false).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: TransitionLineInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid kds.transitionLine input: {err}"),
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
    let order_id = match validate_non_empty_id(&parsed.order_id, "orderId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let line_id = match validate_non_empty_id(&parsed.line_id, "lineId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if parsed.expected_version <= 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "expectedVersion must be positive",
        )
        .with_zod_field_error("expectedVersion", "Must be positive")));
    }
    if !matches!(parsed.status.as_str(), "pending" | "preparing" | "ready") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid status",
        )
        .with_zod_field_error("status", "Must be pending, preparing, or ready")));
    }

    let site_id = ctx.site_id.clone();
    let expected_version = parsed.expected_version;
    let status = parsed.status;
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                let scope = KdsActorScope {
                    tenant_id: &tenant_id,
                    site_id: site_id.as_deref(),
                    actor_id: &user.id,
                };
                let args = TransitionKdsLineArgs {
                    order_id: &order_id,
                    line_id: &line_id,
                    expected_version,
                    status: &status,
                };
                transition_kds_line_tx(conn, anchor.as_ref(), &scope, &args)
            })
            .map_err(map_kds_err)?;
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

pub async fn resend(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_kds_operator(state, ctx, "kds.resend", false).await {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: OrderVersionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid kds.resend input: {err}"),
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
    let id = match validate_non_empty_id(&parsed.id, "id", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if parsed.expected_version <= 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "expectedVersion must be positive",
        )
        .with_zod_field_error("expectedVersion", "Must be positive")));
    }

    let site_id = ctx.site_id.clone();
    let expected_version = parsed.expected_version;
    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                let scope = KdsActorScope {
                    tenant_id: &tenant_id,
                    site_id: site_id.as_deref(),
                    actor_id: &user.id,
                };
                resend_kds_order_tx(conn, anchor.as_ref(), &scope, &id, expected_version)
            })
            .map_err(map_kds_err)?;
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

pub async fn stations(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_kds_operator(state, ctx, "kds.stations", false).await {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: KitchenSiteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid kds.stations input: {err}"),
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
    let site_id = match validate_non_empty_id(&parsed.site_id, "siteId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let out = list_kds_stations(conn, &tenant_id, &site_id).map_err(map_kds_err)?;
            let val = serde_json::to_value(out)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
            Ok(ProcedureOutput::ok(val))
        })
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

pub async fn routing_targets(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) =
        match require_kds_operator(state, ctx, "kds.routingTargets", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: ListRoutingTargetsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid kds.routingTargets input: {err}"),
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
    let site_id = match validate_non_empty_id(&parsed.site_id, "siteId", 128) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if !matches!(parsed.target_kind.as_str(), "product" | "category") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid targetKind",
        )
        .with_zod_field_error("targetKind", "Must be product or category")));
    }
    let search = parsed.search.trim().to_string();
    if js_string_len(&search) > 120 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid search",
        )
        .with_zod_field_error("search", "At most 120 characters")));
    }
    if let Some(ref c) = parsed.cursor
        && validate_non_empty_id(c, "cursor", 128).is_err()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid cursor",
        )
        .with_zod_field_error("cursor", "Invalid cursor")));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid limit",
        )
        .with_zod_field_error("limit", "Must be between 1 and 50")));
    }

    let target_kind = parsed.target_kind;
    let configured_only = parsed.configured_only;
    let cursor = parsed.cursor;
    let limit = parsed.limit;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let args = ListKdsRoutingTargetsArgs {
                site_id: &site_id,
                target_kind: &target_kind,
                search: &search,
                configured_only,
                cursor: cursor.as_deref(),
                limit,
            };
            let out = list_kds_routing_targets(conn, &tenant_id, &args).map_err(map_kds_err)?;
            let val = serde_json::to_value(out)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
            Ok(ProcedureOutput::ok(val))
        })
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

pub async fn save_station(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_kds_operator(state, ctx, "kds.saveStation", true).await {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: SaveStationInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid kds.saveStation input: {err}"),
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

    let args = (|| -> Result<SaveKdsStationArgs, TrpcError> {
        let site_id = validate_non_empty_id(&parsed.site_id, "siteId", 128)?;
        let code = parsed.code.trim().to_string();
        if !is_valid_station_code(&code) {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid station code")
                .with_zod_field_error(
                    "code",
                    "Must match ^[a-z0-9][a-z0-9_-]*$ (1-80 characters)",
                ));
        }
        let name = parsed.name.trim().to_string();
        let name_len = js_string_len(&name);
        if name_len == 0 || name_len > 120 {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid name")
                .with_zod_field_error("name", "Must be between 1 and 120 characters"));
        }
        if !(0..=999).contains(&parsed.position) {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid position")
                .with_zod_field_error("position", "Must be between 0 and 999"));
        }
        if parsed.expected_version < 0 {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid expectedVersion")
                    .with_zod_field_error("expectedVersion", "Must be non-negative"),
            );
        }

        let printer_config = match parsed.printer_config {
            None => PrinterConfigUpdate::Keep,
            Some(None) => PrinterConfigUpdate::Clear,
            Some(Some(raw_cfg)) => {
                if !matches!(raw_cfg.mode.as_str(), "none" | "site_printer" | "tcp") {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid printer mode")
                        .with_zod_field_error("printerConfig", "Invalid mode"));
                }
                if !matches!(raw_cfg.paper_width.as_str(), "58mm" | "80mm") {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid paperWidth")
                        .with_zod_field_error("printerConfig", "Invalid paperWidth"));
                }
                if !matches!(
                    raw_cfg.character_set.as_str(),
                    "cp437" | "cp858" | "cp850" | "pc858_euro"
                ) {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid characterSet")
                        .with_zod_field_error("printerConfig", "Invalid characterSet"));
                }
                if !(1..=3).contains(&raw_cfg.copies) {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid copies")
                        .with_zod_field_error("printerConfig", "Copies must be between 1 and 3"));
                }
                if let Some(p) = raw_cfg.port
                    && !(1..=65535).contains(&p)
                {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid port")
                        .with_zod_field_error("port", "Port must be between 1 and 65535"));
                }
                if let Some(ref h) = raw_cfg.host
                    && js_string_len(h.trim()) > 253
                {
                    return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid host")
                        .with_zod_field_error(
                            "printerConfig.host",
                            "Host must be at most 253 characters",
                        ));
                }
                if raw_cfg.mode == "tcp" {
                    validate_tcp_printer_target(raw_cfg.host.as_deref(), raw_cfg.port)?;
                }
                PrinterConfigUpdate::Set(KdsStationPrinterConfig {
                    mode: raw_cfg.mode,
                    host: raw_cfg.host,
                    port: raw_cfg.port,
                    paper_width: Some(raw_cfg.paper_width),
                    character_set: Some(raw_cfg.character_set),
                    copies: Some(raw_cfg.copies),
                })
            }
        };

        Ok(SaveKdsStationArgs {
            site_id,
            code,
            name,
            is_active: parsed.is_active,
            position: parsed.position,
            printer_config,
            expected_version: parsed.expected_version,
        })
    })();

    let args = match args {
        Ok(a) => a,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &args.site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let out = save_kds_station_tx(conn, anchor.as_ref(), &tenant_id, &user.id, &args)
                .map_err(map_kds_err)?;
            let val = serde_json::to_value(out)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
            Ok(ProcedureOutput::ok(val))
        })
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

pub async fn save_routing_rule(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_kds_operator(state, ctx, "kds.saveRoutingRule", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: SaveRoutingRuleInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid kds.saveRoutingRule input: {err}"),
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

    let args = (|| -> Result<SaveKdsRoutingRuleArgs, TrpcError> {
        let site_id = validate_non_empty_id(&parsed.site_id, "siteId", 128)?;
        if !matches!(parsed.target_kind.as_str(), "product" | "category") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid targetKind")
                .with_zod_field_error("targetKind", "Must be product or category"));
        }
        let target_id = validate_non_empty_id(&parsed.target_id, "targetId", 128)?;
        if let Some(ref rid) = parsed.expected_rule_id {
            validate_non_empty_id(rid, "expectedRuleId", 128)?;
        }
        if parsed.expected_version < 0 {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid expectedVersion")
                    .with_zod_field_error("expectedVersion", "Must be non-negative"),
            );
        }
        if !matches!(parsed.route.as_str(), "station" | "exclude") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid route")
                .with_zod_field_error("route", "Must be station or exclude"));
        }
        if let Some(ref sid) = parsed.station_id {
            validate_non_empty_id(sid, "stationId", 128)?;
        }
        if (parsed.route == "station") != parsed.station_id.is_some() {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "stationId is required when route is station and must be null when route is exclude",
            ));
        }
        Ok(SaveKdsRoutingRuleArgs {
            site_id,
            target_kind: parsed.target_kind,
            target_id,
            route: parsed.route,
            station_id: parsed.station_id,
            expected_rule_id: parsed.expected_rule_id,
            expected_version: parsed.expected_version,
        })
    })();

    let args = match args {
        Ok(a) => a,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &args.site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let out = save_kds_routing_rule_tx(conn, anchor.as_ref(), &tenant_id, &user.id, &args)
                .map_err(map_kds_err)?;
            let val = serde_json::to_value(out)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
            Ok(ProcedureOutput::ok(val))
        })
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

pub async fn remove_routing_rule(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_kds_operator(state, ctx, "kds.removeRoutingRule", true).await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: RemoveRoutingRuleInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid kds.removeRoutingRule input: {err}"),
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

    let args = (|| -> Result<RemoveKdsRoutingRuleArgs, TrpcError> {
        let site_id = validate_non_empty_id(&parsed.site_id, "siteId", 128)?;
        if !matches!(parsed.target_kind.as_str(), "product" | "category") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid targetKind")
                .with_zod_field_error("targetKind", "Must be product or category"));
        }
        let target_id = validate_non_empty_id(&parsed.target_id, "targetId", 128)?;
        if let Some(ref rid) = parsed.expected_rule_id {
            validate_non_empty_id(rid, "expectedRuleId", 128)?;
        }
        if parsed.expected_version < 0 {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid expectedVersion")
                    .with_zod_field_error("expectedVersion", "Must be non-negative"),
            );
        }
        Ok(RemoveKdsRoutingRuleArgs {
            site_id,
            target_kind: parsed.target_kind,
            target_id,
            expected_rule_id: parsed.expected_rule_id,
            expected_version: parsed.expected_version,
        })
    })();

    let args = match args {
        Ok(a) => a,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &args.site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let removed =
                remove_kds_routing_rule_tx(conn, anchor.as_ref(), &tenant_id, &user.id, &args)
                    .map_err(map_kds_err)?;
            Ok(ProcedureOutput::ok(json!({ "removed": removed })))
        })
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
