//! Site peripherals CRUD, driver config validation, ESC/POS byte builder,
//! receipt rendering, hardware outbox management, and cash drawer approval
//! lifecycle mirroring `packages/server/src/trpc/routers/peripherals/*`,
//! `packages/server/src/services/peripherals/*`, and
//! `packages/server/src/application/peripherals/cashDrawerApproval.ts`.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use chrono::{DateTime, Utc};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use subtle::ConstantTimeEq;
use thiserror::Error;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::locale::{ResolvedLocale, resolve_tenant_locale};
use crate::loss_prevention::evaluate_shift_loss_prevention;
use crate::manager_approvals::{
    can_role_approve_action, find_approval_by_id, manager_approval_count, to_public_row,
};
use crate::money::{round_money, to_fixed};
use crate::receipt_renderer::{
    ReceiptRenderLabels, charset_code, encode_for_charset, encode_qr_escpos_bytes,
    format_receipt_amount_for_locale, receipt_labels_for_language, render_receipt,
    render_receipt_plain_text, render_receipt_with_charset, safe_scanner_url,
};
use crate::receipt_templates::{
    ReceiptTemplateRecord, list_receipt_templates, validate_receipt_layout,
};
use crate::sales_read::{SaleRecord, check_can_view_sale_draft};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_with_priority_in_tx};
use crate::{DbError, epoch_ms_to_iso_utc, js_string_len, nanoid_21, now_epoch_ms, now_iso_utc};

pub const PERIPHERAL_KINDS: &[&str] = &[
    "printer",
    "cash_drawer",
    "scanner",
    "payment_terminal",
    "customer_display",
];

pub const ESC_POS_ALLOWED_TCP_PORTS: &[i64] = &[9100, 9101, 9102, 9103];
pub const ESCPOS_DRAWER_KICK: [u8; 5] = [0x1b, 0x70, 0x00, 0x19, 0xfa];
const ESCPOS_INIT: [u8; 2] = [0x1b, 0x40];
const ESCPOS_CUT_FULL: [u8; 3] = [0x1d, 0x56, 0x00];
const ESCPOS_BOLD_ON: [u8; 3] = [0x1b, 0x45, 0x01];
const ESCPOS_BOLD_OFF: [u8; 3] = [0x1b, 0x45, 0x00];
const ESCPOS_DOUBLE_HEIGHT: [u8; 3] = [0x1d, 0x21, 0x01];
const ESCPOS_NORMAL_HEIGHT: [u8; 3] = [0x1d, 0x21, 0x00];
const ESCPOS_LF: u8 = 0x0a;

const GS1_SCHEMES: &[&str] = &["none", "generic", "co", "mx", "cl"];
const GS1_IN_STORE_PREFIXES: &[&str] =
    &["20", "21", "22", "23", "24", "25", "26", "27", "28", "29"];

const MANAGER_APPROVAL_CLAIM_TTL_MS: i64 = 30_000;

const PRE_WRITE_HARDWARE_ERRORS: &[&str] = &[
    "DEVICE_OFFLINE",
    "DEVICE_TIMEOUT",
    "INVALID_CONFIG",
    "DRIVER_NOT_IMPLEMENTED",
];

#[derive(Debug, Error)]
pub enum PeripheralsError {
    #[error("{message}")]
    NotFound {
        error_code: &'static str,
        message: &'static str,
    },
    #[error("{message}")]
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
    },
    #[error("{message}")]
    Conflict {
        error_code: &'static str,
        message: &'static str,
    },
    #[error("{message}")]
    Forbidden {
        error_code: &'static str,
        message: &'static str,
    },
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for PeripheralsError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SitePeripheralRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub kind: String,
    pub driver: String,
    pub config: Value,
    pub display_name: Option<String>,
    pub is_active: bool,
    pub last_tested_at: Option<String>,
    pub last_test_result: Option<String>,
    pub last_test_details: Option<Value>,
    pub created_at: String,
    pub updated_at: String,
    #[serde(skip_serializing)]
    pub config_json_raw: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivePeripheralSummary {
    pub kind: String,
    pub driver: String,
    pub config: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HardwareOutboxPeekRow {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub attempts: i64,
    pub peripheral_id: Option<String>,
    pub last_error: Option<Value>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct EscPosTransportConfig {
    pub channel: String,
    pub host: Option<String>,
    pub port: Option<i64>,
    pub vendor_id: Option<i64>,
    pub product_id: Option<i64>,
    pub device_path: Option<String>,
    pub paper_width: String,
    pub character_set: String,
    pub kick_drawer_after_receipt: bool,
    pub timeout_ms: Option<i64>,
}

impl EscPosTransportConfig {
    pub fn to_transport_hint(&self) -> Value {
        json!({
            "channel": self.channel,
            "host": self.host,
            "port": self.port,
            "vendorId": self.vendor_id,
            "productId": self.product_id,
            "devicePath": self.device_path,
            "timeoutMs": self.timeout_ms,
        })
    }
}

// ============================================================================
// LAN TCP Target Policy + Peripheral Config Validation
// ============================================================================

fn trim_ipv6_zone(value: &str) -> &str {
    value.split('%').next().unwrap_or(value)
}

fn is_allowed_private_ipv4(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 10 || (a == 172 && (16..=31).contains(&b)) || (a == 192 && b == 168)
}

fn is_allowed_ula_ipv6(ip: Ipv6Addr) -> bool {
    if ip.is_unspecified() || ip.is_loopback() {
        return false;
    }
    if let Some(v4) = ip.to_ipv4_mapped() {
        return is_allowed_private_ipv4(v4);
    }
    let first = ip.segments()[0];
    (first & 0xfe00) == 0xfc00
}

pub fn is_allowed_escpos_tcp_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_allowed_private_ipv4(v4),
        IpAddr::V6(v6) => is_allowed_ula_ipv6(v6),
    }
}

fn is_valid_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    if host
        .chars()
        .any(|c| matches!(c, '/' | '?' | '#' | '@' | '\\'))
    {
        return false;
    }
    if trim_ipv6_zone(host).parse::<IpAddr>().is_ok() {
        return true;
    }
    let stripped = host.strip_suffix('.').unwrap_or(host);
    if stripped.is_empty() {
        return false;
    }
    for label in stripped.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

pub fn validate_escpos_tcp_target_config(
    channel: &str,
    host: Option<&str>,
    port: Option<i64>,
) -> Vec<String> {
    if channel != "tcp" {
        return Vec::new();
    }
    let mut issues = Vec::new();
    let trimmed_host = host.map(str::trim).unwrap_or("");
    if trimmed_host.is_empty() {
        issues.push("ESC/POS TCP host is required".to_string());
    } else if !is_valid_hostname(trimmed_host) {
        issues.push("ESC/POS TCP host must be a hostname or IP address, not a URL or path".into());
    } else if let Ok(ip) = trim_ipv6_zone(trimmed_host).parse::<IpAddr>() {
        if !is_allowed_escpos_tcp_ip(ip) {
            issues.push("ESC/POS TCP host must be a private LAN address".to_string());
        }
    } else if trimmed_host.eq_ignore_ascii_case("localhost") {
        issues.push("ESC/POS TCP host cannot be localhost".to_string());
    }

    let resolved_port = port.unwrap_or(9100);
    if !ESC_POS_ALLOWED_TCP_PORTS.contains(&resolved_port) {
        issues.push("ESC/POS TCP port must be one of 9100, 9101, 9102, 9103".to_string());
    }
    issues
}

fn reject_unknown_keys(map: &Map<String, Value>, allowed: &[&str]) -> Result<(), String> {
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("Unrecognized key in config: '{key}'"));
        }
    }
    Ok(())
}

fn optional_int_in_range(
    map: &Map<String, Value>,
    key: &str,
    min: i64,
    max: i64,
) -> Result<Option<i64>, String> {
    let Some(val) = map.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Err(format!("{key}: expected integer"));
    }
    let Some(n) = val.as_i64() else {
        return Err(format!("{key}: expected integer"));
    };
    if n < min || n > max {
        return Err(format!("{key}: must be between {min} and {max}"));
    }
    Ok(Some(n))
}

fn optional_bool(map: &Map<String, Value>, key: &str) -> Result<Option<bool>, String> {
    let Some(val) = map.get(key) else {
        return Ok(None);
    };
    val.as_bool()
        .map(Some)
        .ok_or_else(|| format!("{key}: expected boolean"))
}

fn optional_string(map: &Map<String, Value>, key: &str) -> Result<Option<String>, String> {
    let Some(val) = map.get(key) else {
        return Ok(None);
    };
    val.as_str()
        .map(|s| Some(s.to_string()))
        .ok_or_else(|| format!("{key}: expected string"))
}

pub fn parse_escpos_printer_config(raw: &Value) -> Result<EscPosTransportConfig, String> {
    let Some(map) = raw.as_object() else {
        return Err("config must be an object".to_string());
    };
    reject_unknown_keys(
        map,
        &[
            "channel",
            "host",
            "port",
            "vendorId",
            "productId",
            "devicePath",
            "paperWidth",
            "characterSet",
            "kickDrawerAfterReceipt",
            "autoPrintOnComplete",
            "timeoutMs",
        ],
    )?;
    let channel = optional_string(map, "channel")?.unwrap_or_else(|| "tcp".to_string());
    if !matches!(channel.as_str(), "usb" | "tcp" | "serial" | "mock") {
        return Err(format!("channel: invalid value '{channel}'"));
    }
    let host = optional_string(map, "host")?;
    let port = optional_int_in_range(map, "port", 1, 65535)?;
    let vendor_id = optional_int_in_range(map, "vendorId", i64::MIN, i64::MAX)?;
    let product_id = optional_int_in_range(map, "productId", i64::MIN, i64::MAX)?;
    let device_path = optional_string(map, "devicePath")?;
    let paper_width = optional_string(map, "paperWidth")?.unwrap_or_else(|| "80mm".to_string());
    if !matches!(paper_width.as_str(), "58mm" | "80mm") {
        return Err(format!("paperWidth: invalid value '{paper_width}'"));
    }
    let character_set =
        optional_string(map, "characterSet")?.unwrap_or_else(|| "cp858".to_string());
    if !matches!(
        character_set.as_str(),
        "cp437" | "cp858" | "cp850" | "pc858_euro"
    ) {
        return Err(format!("characterSet: invalid value '{character_set}'"));
    }
    let kick_drawer_after_receipt = optional_bool(map, "kickDrawerAfterReceipt")?.unwrap_or(true);
    let _auto_print = optional_bool(map, "autoPrintOnComplete")?.unwrap_or(false);
    let timeout_ms = optional_int_in_range(map, "timeoutMs", 100, 30_000)?;

    let tcp_issues = validate_escpos_tcp_target_config(&channel, host.as_deref(), port);
    if !tcp_issues.is_empty() {
        return Err(tcp_issues.join("; "));
    }

    Ok(EscPosTransportConfig {
        channel,
        host,
        port,
        vendor_id,
        product_id,
        device_path,
        paper_width,
        character_set,
        kick_drawer_after_receipt,
        timeout_ms,
    })
}

pub fn parse_escpos_drawer_config(raw: &Value) -> Result<EscPosTransportConfig, String> {
    let Some(map) = raw.as_object() else {
        return Err("config must be an object".to_string());
    };
    reject_unknown_keys(
        map,
        &[
            "channel",
            "host",
            "port",
            "vendorId",
            "productId",
            "devicePath",
            "timeoutMs",
        ],
    )?;
    let channel = optional_string(map, "channel")?.unwrap_or_else(|| "tcp".to_string());
    if !matches!(channel.as_str(), "usb" | "tcp" | "serial" | "mock") {
        return Err(format!("channel: invalid value '{channel}'"));
    }
    let host = optional_string(map, "host")?;
    let port = optional_int_in_range(map, "port", 1, 65535)?;
    let vendor_id = optional_int_in_range(map, "vendorId", i64::MIN, i64::MAX)?;
    let product_id = optional_int_in_range(map, "productId", i64::MIN, i64::MAX)?;
    let device_path = optional_string(map, "devicePath")?;
    let timeout_ms = optional_int_in_range(map, "timeoutMs", 100, 30_000)?;

    let tcp_issues = validate_escpos_tcp_target_config(&channel, host.as_deref(), port);
    if !tcp_issues.is_empty() {
        return Err(tcp_issues.join("; "));
    }

    Ok(EscPosTransportConfig {
        channel,
        host,
        port,
        vendor_id,
        product_id,
        device_path,
        paper_width: "80mm".to_string(),
        character_set: "cp858".to_string(),
        kick_drawer_after_receipt: false,
        timeout_ms,
    })
}

pub fn validate_peripheral_config(
    kind: &str,
    driver: &str,
    config: &Value,
) -> Result<(), PeripheralsError> {
    let Some(map) = config.as_object() else {
        return Err(PeripheralsError::BadRequest {
            error_code: Some("PERIPHERAL_CONFIG_INVALID"),
            message: "config must be a JSON object".to_string(),
        });
    };
    match (kind, driver) {
        ("printer", "system") => reject_unknown_keys(map, &["autoPrintOnComplete"])
            .and_then(|_| optional_bool(map, "autoPrintOnComplete").map(|_| ()))
            .map_err(|message| PeripheralsError::BadRequest {
                error_code: Some("PERIPHERAL_CONFIG_INVALID"),
                message,
            }),
        ("printer", "escpos") => {
            parse_escpos_printer_config(config)
                .map(|_| ())
                .map_err(|message| PeripheralsError::BadRequest {
                    error_code: Some("PERIPHERAL_CONFIG_INVALID"),
                    message,
                })
        }
        ("payment_terminal", "manual") => reject_unknown_keys(map, &["prompt"])
            .and_then(|_| {
                if let Some(prompt) = optional_string(map, "prompt")? {
                    let len = js_string_len(prompt.trim());
                    if len == 0 || len > 200 {
                        return Err("prompt: must be 1 to 200 characters".to_string());
                    }
                }
                Ok(())
            })
            .map_err(|message| PeripheralsError::BadRequest {
                error_code: Some("PERIPHERAL_CONFIG_INVALID"),
                message,
            }),
        ("scanner", "wedge") => {
            let res: Result<(), String> = (|| {
                reject_unknown_keys(
                    map,
                    &[
                        "minLength",
                        "maxLength",
                        "interCharGapMs",
                        "endOfScan",
                        "prefix",
                        "suffix",
                        "gs1Scheme",
                        "gs1Prefixes",
                        "gs1PriceDivisor",
                    ],
                )?;
                let min_len = optional_int_in_range(map, "minLength", 2, 64)?.unwrap_or(6);
                let max_len = optional_int_in_range(map, "maxLength", 2, 64)?.unwrap_or(32);
                if min_len > max_len {
                    return Err(
                        "minLength: minLength must be less than or equal to maxLength".to_string(),
                    );
                }
                let _gap = optional_int_in_range(map, "interCharGapMs", 10, 500)?.unwrap_or(30);
                if let Some(eos) = optional_string(map, "endOfScan")?
                    && !matches!(eos.as_str(), "enter" | "tab" | "gap-only")
                {
                    return Err(format!("endOfScan: invalid value '{eos}'"));
                }
                let _ = optional_string(map, "prefix")?;
                let _ = optional_string(map, "suffix")?;
                if let Some(scheme) = optional_string(map, "gs1Scheme")?
                    && !GS1_SCHEMES.contains(&scheme.as_str())
                {
                    return Err(format!("gs1Scheme: invalid value '{scheme}'"));
                }
                if let Some(div_val) = map.get("gs1PriceDivisor")
                    && !matches!(div_val.as_i64(), Some(1 | 100))
                {
                    return Err("gs1PriceDivisor: must be 1 or 100".to_string());
                }
                if let Some(prefixes_val) = map.get("gs1Prefixes") {
                    let Some(pmap) = prefixes_val.as_object() else {
                        return Err("gs1Prefixes: expected object".to_string());
                    };
                    reject_unknown_keys(pmap, &["weight", "price"])?;
                    let parse_arr = |k: &str| -> Result<Vec<String>, String> {
                        let arr = pmap
                            .get(k)
                            .and_then(Value::as_array)
                            .ok_or_else(|| format!("gs1Prefixes.{k}: expected array"))?;
                        if arr.len() > GS1_IN_STORE_PREFIXES.len() {
                            return Err(format!("gs1Prefixes.{k}: too many prefixes"));
                        }
                        let mut out = Vec::with_capacity(arr.len());
                        for item in arr {
                            let s = item
                                .as_str()
                                .ok_or_else(|| format!("gs1Prefixes.{k}: expected string"))?;
                            if !GS1_IN_STORE_PREFIXES.contains(&s) {
                                return Err(format!("gs1Prefixes.{k}: invalid prefix '{s}'"));
                            }
                            out.push(s.to_string());
                        }
                        Ok(out)
                    };
                    let weight = parse_arr("weight")?;
                    let price = parse_arr("price")?;
                    let total = weight.len() + price.len();
                    let mut seen = HashSet::new();
                    for p in weight.iter().chain(price.iter()) {
                        if !seen.insert(p.as_str()) {
                            return Err("Assign at least one unique GS1 prefix".to_string());
                        }
                    }
                    if total == 0 {
                        return Err("Assign at least one unique GS1 prefix".to_string());
                    }
                }
                Ok(())
            })();
            res.map_err(|message| PeripheralsError::BadRequest {
                error_code: Some("PERIPHERAL_CONFIG_INVALID"),
                message,
            })
        }
        ("cash_drawer", "escpos") => {
            parse_escpos_drawer_config(config)
                .map(|_| ())
                .map_err(|message| PeripheralsError::BadRequest {
                    error_code: Some("PERIPHERAL_CONFIG_INVALID"),
                    message,
                })
        }
        ("customer_display", _) => Err(PeripheralsError::BadRequest {
            error_code: Some("PERIPHERAL_DRIVER_INVALID"),
            message: "No drivers are registered for kind 'customer_display' yet.".to_string(),
        }),
        _ => Err(PeripheralsError::BadRequest {
            error_code: Some("PERIPHERAL_DRIVER_INVALID"),
            message: format!("Driver '{driver}' is not registered for kind '{kind}'."),
        }),
    }
}

// ============================================================================
// Pure ESC/POS Legacy Receipt Builder (matches services/peripherals/escpos/byte-builder.ts)
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptLine {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub align: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub double_height: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub qr_data: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptDocument {
    pub lines: Vec<ReceiptLine>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cut: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kick_drawer: Option<bool>,
}

pub(crate) fn wrap_to_columns(text: &str, cols: usize) -> Vec<String> {
    if text.is_empty() {
        return vec![String::new()];
    }
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        if paragraph.is_empty() {
            out.push(String::new());
            continue;
        }
        let words: Vec<&str> = paragraph.split_whitespace().collect();
        if words.is_empty() {
            out.push(String::new());
            continue;
        }
        let mut current = String::new();
        for word in words {
            let word_chars: Vec<char> = word.chars().collect();
            if word_chars.len() > cols {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
                for chunk in word_chars.chunks(cols) {
                    out.push(chunk.iter().collect());
                }
                continue;
            }
            let next_len = if current.is_empty() {
                word_chars.len()
            } else {
                current.chars().count() + 1 + word_chars.len()
            };
            if next_len <= cols {
                if !current.is_empty() {
                    current.push(' ');
                }
                current.push_str(word);
            } else {
                out.push(std::mem::take(&mut current));
                current.push_str(word);
            }
        }
        if !current.is_empty() {
            out.push(current);
        }
    }
    out
}

pub fn build_escpos_bytes(
    doc: &ReceiptDocument,
    paper_width: &str,
    character_set: &str,
) -> Vec<u8> {
    let cols = if paper_width == "58mm" { 32 } else { 48 };
    let narrow = paper_width == "58mm";
    let mut out = Vec::with_capacity(512);
    out.extend_from_slice(&ESCPOS_INIT);
    out.extend_from_slice(&[0x1b, 0x74, charset_code(character_set)]);

    let mut last_align: Option<&str> = None;
    let mut last_bold = false;
    let mut last_double = false;

    for line in &doc.lines {
        let align = line.align.as_deref().unwrap_or("left");
        if last_align != Some(align) {
            let code = match align {
                "center" => 1,
                "right" => 2,
                _ => 0,
            };
            out.extend_from_slice(&[0x1b, 0x61, code]);
            last_align = Some(align);
        }
        let bold = line.bold == Some(true);
        if bold != last_bold {
            out.extend_from_slice(if bold {
                &ESCPOS_BOLD_ON
            } else {
                &ESCPOS_BOLD_OFF
            });
            last_bold = bold;
        }
        let dbl = line.double_height == Some(true);
        if dbl != last_double {
            out.extend_from_slice(if dbl {
                &ESCPOS_DOUBLE_HEIGHT
            } else {
                &ESCPOS_NORMAL_HEIGHT
            });
            last_double = dbl;
        }
        if let Some(ref qr) = line.qr_data
            && !qr.is_empty()
            && let Some(qr_bytes) = encode_qr_escpos_bytes(qr, narrow)
        {
            out.extend_from_slice(&qr_bytes);
            out.push(ESCPOS_LF);
            if line.text.is_empty() {
                continue;
            }
        }
        if line.text.is_empty() {
            out.push(ESCPOS_LF);
            continue;
        }
        for piece in wrap_to_columns(&line.text, cols) {
            out.extend(encode_for_charset(&piece, character_set));
            out.push(ESCPOS_LF);
        }
    }

    if last_bold {
        out.extend_from_slice(&ESCPOS_BOLD_OFF);
    }
    if last_double {
        out.extend_from_slice(&ESCPOS_NORMAL_HEIGHT);
    }
    if doc.kick_drawer == Some(true) {
        out.extend_from_slice(&ESCPOS_DRAWER_KICK);
    }
    if doc.cut != Some(false) {
        out.extend_from_slice(&ESCPOS_CUT_FULL);
    }
    out
}

pub fn build_test_banner_document() -> ReceiptDocument {
    ReceiptDocument {
        lines: vec![
            ReceiptLine {
                text: "Puntovivo".to_string(),
                align: Some("center".into()),
                bold: Some(true),
                double_height: None,
                qr_data: None,
            },
            ReceiptLine {
                text: "Prueba ESC/POS".to_string(),
                align: Some("center".into()),
                bold: None,
                double_height: None,
                qr_data: None,
            },
            ReceiptLine {
                text: now_iso_utc(),
                align: Some("center".into()),
                bold: None,
                double_height: None,
                qr_data: None,
            },
            ReceiptLine {
                text: String::new(),
                align: None,
                bold: None,
                double_height: None,
                qr_data: None,
            },
        ],
        cut: Some(true),
        kick_drawer: Some(false),
    }
}

// ============================================================================
// Fiscal Evidence & Tax Breakdown Helpers
// ============================================================================

fn dian_identifier_name(kind: &str, contingency_type: Option<&str>) -> &'static str {
    if kind == "credit_note" || kind == "debit_note" {
        return "CUDE";
    }
    if kind == "pos_equivalent" {
        return "CUDE";
    }
    if kind == "contingency" && contingency_type == Some("03") {
        return "CUDE";
    }
    "CUFE"
}

fn fiscal_authority_label(country_code: &str) -> String {
    match country_code.to_ascii_uppercase().as_str() {
        "CO" => "DIAN".to_string(),
        "MX" => "SAT".to_string(),
        "CL" => "SII".to_string(),
        other => other.to_string(),
    }
}

fn fiscal_status_label(status: &str, lang: &str) -> &'static str {
    let es = lang == "es";
    match status {
        "pending" => {
            if es {
                "Pendiente"
            } else {
                "Pending"
            }
        }
        "sent" => {
            if es {
                "Enviado"
            } else {
                "Sent"
            }
        }
        "accepted" => {
            if es {
                "Aceptado"
            } else {
                "Accepted"
            }
        }
        "rejected" => {
            if es {
                "Rechazado"
            } else {
                "Rejected"
            }
        }
        "contingency" => {
            if es {
                "Contingencia"
            } else {
                "Contingency"
            }
        }
        "voided" => {
            if es {
                "Anulado"
            } else {
                "Voided"
            }
        }
        "notified_correction" => {
            if es {
                "Corrección notificada"
            } else {
                "Correction notified"
            }
        }
        "partial_send" => {
            if es {
                "Enviado parcialmente"
            } else {
                "Partially sent"
            }
        }
        _ => {
            if es {
                "Pendiente"
            } else {
                "Pending"
            }
        }
    }
}

struct FiscalEvidence {
    authority: String,
    is_certified: bool,
    identifier_label: String,
    identifier_value: Option<String>,
    qr_payload: Option<String>,
    verification_legend: Option<String>,
    non_certified_notice: Option<String>,
}

fn build_fiscal_evidence(doc: &Value, lang: &str) -> FiscalEvidence {
    let country = doc
        .get("countryCode")
        .and_then(Value::as_str)
        .unwrap_or("CO");
    let kind = doc.get("kind").and_then(Value::as_str).unwrap_or("invoice");
    let contingency = doc.get("contingencyType").and_then(Value::as_str);
    let maturity = doc
        .get("maturity")
        .and_then(Value::as_str)
        .unwrap_or("draft");
    let identifier = doc.get("cufe").and_then(Value::as_str).unwrap_or("");
    let raw_qr = doc.get("qrPayload").and_then(Value::as_str).unwrap_or("");

    let is_certified = maturity == "certified";
    let authority = fiscal_authority_label(country);
    let identifier_label = if is_certified {
        match country.to_ascii_uppercase().as_str() {
            "MX" => "Folio fiscal UUID".to_string(),
            "CL" => "TED".to_string(),
            _ => dian_identifier_name(kind, contingency).to_string(),
        }
    } else if lang == "es" {
        "Identificador fiscal local".to_string()
    } else {
        "Local fiscal identifier".to_string()
    };
    let trimmed_id = identifier.trim();
    let identifier_value = if !trimmed_id.is_empty() && !trimmed_id.starts_with("pending-") {
        Some(trimmed_id.to_string())
    } else {
        None
    };
    let qr_payload = if is_certified {
        let safe = safe_scanner_url(raw_qr);
        let t = safe.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    } else {
        None
    };
    let verification_legend = qr_payload.as_ref().map(|_| {
        if lang == "es" {
            format!("Verifique en {authority}")
        } else {
            format!("Verify with {authority}")
        }
    });
    let non_certified_notice = if is_certified {
        None
    } else if lang == "es" {
        if maturity == "mock" {
            Some(format!(
                "Solo demostración — este documento no se transmitió a {authority} y no puede verificarse allí."
            ))
        } else {
            Some(format!(
                "Borrador sin firma — este documento no se transmitió a {authority} y no puede verificarse allí."
            ))
        }
    } else if maturity == "mock" {
        Some(format!(
            "Demo only — this document was not transmitted to {authority} and cannot be verified there."
        ))
    } else {
        Some(format!(
            "Unsigned draft — this document was not transmitted to {authority} and cannot be verified there."
        ))
    };

    FiscalEvidence {
        authority,
        is_certified,
        identifier_label,
        identifier_value,
        qr_payload,
        verification_legend,
        non_certified_notice,
    }
}

fn localize_render_fiscal(doc: &Value, lang: &str) -> Value {
    let ev = build_fiscal_evidence(doc, lang);
    let status = doc
        .get("status")
        .and_then(Value::as_str)
        .unwrap_or("pending");
    let maturity = doc
        .get("maturity")
        .and_then(Value::as_str)
        .unwrap_or("draft");
    let maturity_label = match (lang == "es", maturity) {
        (true, "mock") => "Solo demostración",
        (true, "certified") => "Certificado",
        (true, _) => "Borrador sin firma",
        (false, "mock") => "Demo only",
        (false, "certified") => "Certified",
        (false, _) => "Unsigned draft",
    };
    let evidence_labels = if lang == "es" {
        json!({
            "document": "Documento",
            "status": "Estado",
            "maturity": "Modo fiscal",
            "resolution": "Resolución",
            "dueDate": "Vencimiento",
            "identifier": ev.identifier_label,
        })
    } else {
        json!({
            "document": "Document",
            "status": "Status",
            "maturity": "Fiscal mode",
            "resolution": "Resolution",
            "dueDate": "Due date",
            "identifier": ev.identifier_label,
        })
    };
    json!({
        "cufe": ev.identifier_value,
        "identifierLabel": ev.identifier_label,
        "qrUrl": ev.qr_payload,
        "verificationLegend": ev.verification_legend,
        "resolution": doc.get("resolution").cloned().unwrap_or(Value::Null),
        "creditDueDate": doc.get("creditDueDate").cloned().unwrap_or(Value::Null),
        "documentNumber": doc.get("documentNumber").cloned().unwrap_or(Value::Null),
        "status": status,
        "statusLabel": fiscal_status_label(status, lang),
        "maturity": maturity,
        "maturityLabel": maturity_label,
        "nonCertifiedNotice": ev.non_certified_notice,
        "countryCode": doc.get("countryCode").cloned().unwrap_or(json!("CO")),
        "evidenceLabels": evidence_labels,
    })
}

/// `(tax_kind, tax_amount)` of every printed line to `(iva, inc)`. A kind no line carries is
/// `None`; an exempt line keeps its zero.
fn summarize_tax_breakdown<'a>(
    taxes: impl Iterator<Item = (&'a str, f64)>,
) -> (Option<f64>, Option<f64>) {
    let (mut iva, mut inc) = (None, None);
    for (kind, amount) in taxes {
        let sum: &mut Option<f64> = if kind == "inc" { &mut inc } else { &mut iva };
        *sum = Some(round_money(sum.unwrap_or(0.0) + amount));
    }
    (iva, inc)
}

fn summarize_sale_tax_breakdown(sale: &SaleRecord) -> (Option<f64>, Option<f64>) {
    summarize_tax_breakdown(
        sale.items
            .iter()
            .flat_map(|item| &item.tax_components)
            .map(|c| (c.tax_kind.as_str(), c.tax_amount)),
    )
}

struct PrimaryFiscalHeader {
    buyer_name: Option<String>,
    buyer_tax_id: Option<String>,
    subtotal: f64,
    tax_amount: f64,
    discount_amount: f64,
    total_amount: f64,
    currency_code: String,
    locale_code: Option<String>,
    emitted_at: String,
}

struct PrimaryFiscalTaxComponent {
    tax_kind: String,
    tax_amount: f64,
}

struct PrimaryFiscalItem {
    product_name: String,
    product_sku: Option<String>,
    quantity: f64,
    unit_price: f64,
    discount_amount: f64,
    tax_rate: f64,
    line_total: f64,
    tax_components: Vec<PrimaryFiscalTaxComponent>,
}

struct PrimaryFiscalSnapshot {
    header: PrimaryFiscalHeader,
    items: Vec<PrimaryFiscalItem>,
}

fn load_primary_fiscal_snapshot(
    conn: &Connection,
    tenant_id: &str,
    fiscal_documents: &[Value],
) -> Result<Option<PrimaryFiscalSnapshot>, PeripheralsError> {
    let primary = fiscal_documents
        .iter()
        .find(|d| d.get("source").and_then(Value::as_str) == Some("sale"))
        .or_else(|| fiscal_documents.first());
    let Some(doc_id) = primary.and_then(|d| d.get("id")).and_then(Value::as_str) else {
        return Ok(None);
    };

    let header: Option<PrimaryFiscalHeader> = conn
        .query_row(
            "SELECT buyer_name, buyer_tax_id, subtotal, tax_amount, discount_amount,
                    total_amount, currency_code, locale_code, emitted_at
             FROM fiscal_documents
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![doc_id, tenant_id],
            |r| {
                Ok(PrimaryFiscalHeader {
                    buyer_name: r.get(0)?,
                    buyer_tax_id: r.get(1)?,
                    subtotal: r.get(2)?,
                    tax_amount: r.get(3)?,
                    discount_amount: r.get(4)?,
                    total_amount: r.get(5)?,
                    currency_code: r.get(6)?,
                    locale_code: r.get(7)?,
                    emitted_at: r.get(8)?,
                })
            },
        )
        .optional()?;
    let Some(header) = header else {
        return Ok(None);
    };

    struct RawFiscalItem {
        id: String,
        product_name: String,
        product_sku: Option<String>,
        quantity: f64,
        unit_price: f64,
        discount_amount: f64,
        tax_rate: f64,
        tax_amount: f64,
        tax_category_code: String,
        line_total: f64,
    }

    let raw_items: Vec<RawFiscalItem> = conn
        .prepare_cached(
            "SELECT id, product_name, product_sku, quantity, unit_price, discount_amount,
                    tax_rate, tax_amount, tax_category_code, line_total
             FROM fiscal_document_items
             WHERE fiscal_document_id = ?1
             ORDER BY line_number ASC",
        )?
        .query_map(params![doc_id], |r| {
            Ok(RawFiscalItem {
                id: r.get(0)?,
                product_name: r.get(1)?,
                product_sku: r.get(2)?,
                quantity: r.get(3)?,
                unit_price: r.get(4)?,
                discount_amount: r.get(5)?,
                tax_rate: r.get(6)?,
                tax_amount: r.get(7)?,
                tax_category_code: r.get(8)?,
                line_total: r.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut components_by_item: HashMap<String, Vec<PrimaryFiscalTaxComponent>> = HashMap::new();
    if !raw_items.is_empty() {
        let placeholders = (0..raw_items.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT fiscal_document_item_id, tax_kind, tax_amount
             FROM fiscal_document_item_tax_components
             WHERE tenant_id = ?1
               AND fiscal_document_item_id IN ({placeholders})
             ORDER BY fiscal_document_item_id ASC, position ASC"
        );
        let mut bind: Vec<&dyn rusqlite::ToSql> = Vec::with_capacity(raw_items.len() + 1);
        bind.push(&tenant_id);
        for item in &raw_items {
            bind.push(&item.id);
        }
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(bind), |r| {
            Ok((
                r.get::<_, String>(0)?,
                PrimaryFiscalTaxComponent {
                    tax_kind: r.get(1)?,
                    tax_amount: r.get(2)?,
                },
            ))
        })?;
        for row in rows {
            let (item_id, comp) = row?;
            components_by_item.entry(item_id).or_default().push(comp);
        }
    }

    let items = raw_items
        .into_iter()
        .map(|item| {
            let tax_components = components_by_item.remove(&item.id).unwrap_or_else(|| {
                vec![PrimaryFiscalTaxComponent {
                    tax_kind: if item.tax_category_code == "04" {
                        "inc".to_string()
                    } else {
                        "iva".to_string()
                    },
                    tax_amount: item.tax_amount,
                }]
            });
            PrimaryFiscalItem {
                product_name: item.product_name,
                product_sku: item.product_sku,
                quantity: item.quantity,
                unit_price: item.unit_price,
                discount_amount: item.discount_amount,
                tax_rate: item.tax_rate,
                line_total: item.line_total,
                tax_components,
            }
        })
        .collect();

    Ok(Some(PrimaryFiscalSnapshot { header, items }))
}

pub fn build_legacy_sale_receipt_document(
    conn: &Connection,
    tenant_id: &str,
    sale: &SaleRecord,
    kick_drawer: bool,
) -> Result<ReceiptDocument, PeripheralsError> {
    let tenant_name_db: Option<String> = conn
        .query_row(
            "SELECT name FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let has_identity = sale.receipt_identity_snapshot_version.unwrap_or(0) >= 1;
    let header_name = (if has_identity {
        sale.company_name_snapshot.as_deref()
    } else {
        None
    })
    .or(tenant_name_db.as_deref())
    .unwrap_or(&sale.tenant_id);

    let line = |text: String, align: Option<&str>, bold: bool, dbl: bool| ReceiptLine {
        text,
        align: align.map(ToString::to_string),
        bold: bold.then_some(true),
        double_height: dbl.then_some(true),
        qr_data: None,
    };

    let mut lines = Vec::new();
    lines.push(line(header_name.to_string(), Some("center"), true, false));
    if let Some(ref s) = sale.site_name_snapshot {
        lines.push(line(s.clone(), Some("center"), false, false));
    }
    if has_identity {
        if let Some(ref tax) = sale.company_tax_id_snapshot {
            lines.push(line(format!("NIT: {tax}"), Some("center"), false, false));
        }
        if let Some(ref addr) = sale.company_address_snapshot {
            lines.push(line(addr.clone(), Some("center"), false, false));
        }
        if let Some(ref phone) = sale.company_phone_snapshot {
            lines.push(line(phone.clone(), Some("center"), false, false));
        }
        if let Some(ref email) = sale.company_email_snapshot {
            lines.push(line(email.clone(), Some("center"), false, false));
        }
    }
    lines.push(line(String::new(), None, false, false));

    lines.push(line(
        format!("Venta: {}", sale.sale_number),
        None,
        false,
        false,
    ));
    if let Some(ref cashier) = sale.cashier_name_snapshot {
        lines.push(line(format!("Cajero: {cashier}"), None, false, false));
    }
    if let Some(customer) = sale
        .customer_name_snapshot
        .as_deref()
        .or(sale.customer_name.as_deref())
    {
        lines.push(line(format!("Cliente: {customer}"), None, false, false));
    }
    if has_identity && let Some(ref ctax) = sale.customer_tax_id_snapshot {
        lines.push(line(format!("Identificación: {ctax}"), None, false, false));
    }
    lines.push(line(String::new(), None, false, false));

    for item in &sale.items {
        let name = item
            .product_name_snapshot
            .as_deref()
            .or(item.product_name.as_deref())
            .or(item.product_sku_snapshot.as_deref())
            .or(item.product_sku.as_deref())
            .unwrap_or("—");
        lines.push(line(name.to_string(), None, false, false));
        lines.push(line(
            format!(
                "{} x {}   {}",
                item.quantity,
                to_fixed(item.unit_price, 2),
                to_fixed(item.total, 2)
            ),
            Some("right"),
            false,
            false,
        ));
    }
    lines.push(line(String::new(), None, false, false));

    lines.push(line(
        format!("Subtotal: {}", to_fixed(sale.subtotal, 2)),
        Some("right"),
        false,
        false,
    ));
    let (iva, inc) = summarize_sale_tax_breakdown(sale);
    if let Some(v) = iva {
        lines.push(line(
            format!("IVA: {}", to_fixed(v, 2)),
            Some("right"),
            false,
            false,
        ));
    }
    if let Some(v) = inc {
        lines.push(line(
            format!("INC: {}", to_fixed(v, 2)),
            Some("right"),
            false,
            false,
        ));
    }
    lines.push(line(
        format!("TOTAL: {}", to_fixed(sale.total, 2)),
        Some("right"),
        true,
        true,
    ));

    for fiscal in &sale.fiscal_documents {
        let ev = build_fiscal_evidence(fiscal, "es");
        let doc_num = fiscal
            .get("documentNumber")
            .and_then(Value::as_str)
            .unwrap_or("");
        let status = fiscal
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("pending");
        let maturity = fiscal
            .get("maturity")
            .and_then(Value::as_str)
            .unwrap_or("draft");
        lines.push(line(String::new(), None, false, false));
        lines.push(line(
            "COMPROBANTE FISCAL".to_string(),
            Some("center"),
            true,
            false,
        ));
        lines.push(line(format!("Documento: {doc_num}"), None, false, false));
        lines.push(line(
            format!(
                "{}: {}",
                if ev.is_certified {
                    "Estado fiscal"
                } else {
                    "Estado local"
                },
                fiscal_status_label(status, "es")
            ),
            None,
            false,
            false,
        ));
        if !ev.is_certified {
            lines.push(line(
                format!(
                    "Modo fiscal: {}",
                    if maturity == "mock" {
                        "Demo"
                    } else {
                        "Borrador"
                    }
                ),
                None,
                true,
                false,
            ));
        }
        if let Some(res) = fiscal.get("resolution").and_then(Value::as_str)
            && !res.is_empty()
        {
            lines.push(line(format!("Resolución: {res}"), None, false, false));
        }
        if let Some(due) = fiscal.get("creditDueDate").and_then(Value::as_str)
            && !due.is_empty()
        {
            lines.push(line(format!("Vencimiento: {due}"), None, false, false));
        }
        if let Some(ref id_val) = ev.identifier_value {
            lines.push(line(
                format!("{}: {id_val}", ev.identifier_label),
                None,
                false,
                false,
            ));
        }
        if !ev.is_certified {
            lines.push(line(
                format!("NO TRANSMITIDO A {}. NO VERIFICABLE.", ev.authority),
                Some("center"),
                true,
                false,
            ));
        } else if let Some(ref qr) = ev.qr_payload {
            lines.push(ReceiptLine {
                text: String::new(),
                align: Some("center".into()),
                bold: None,
                double_height: None,
                qr_data: Some(qr.clone()),
            });
            if let Some(ref legend) = ev.verification_legend {
                lines.push(line(legend.clone(), Some("center"), false, false));
            }
        }
    }

    lines.push(line(String::new(), None, false, false));
    Ok(ReceiptDocument {
        lines,
        cut: Some(true),
        kick_drawer: Some(kick_drawer),
    })
}

// ============================================================================
// Declarative Sale Receipt Template Context
// ============================================================================

pub struct SaleReceiptTemplateContext {
    pub template: ReceiptTemplateRecord,
    pub data: Value,
    pub locale: ResolvedLocale,
    pub labels: ReceiptRenderLabels,
}

fn select_template_for_sale(
    conn: &Connection,
    tenant_id: &str,
    sale: &SaleRecord,
) -> Result<Option<ReceiptTemplateRecord>, PeripheralsError> {
    if sale.fiscal_documents.is_empty()
        && sale.receipt_presentation_snapshot_version.unwrap_or(0) >= 1
    {
        let has_any = sale.receipt_template_id_snapshot.is_some()
            || sale.receipt_template_kind_snapshot.is_some()
            || sale.receipt_template_name_snapshot.is_some()
            || sale.receipt_template_layout_snapshot.is_some();
        if !has_any {
            return Ok(None);
        }
        let Some(ref tid) = sale.receipt_template_id_snapshot else {
            return Err(PeripheralsError::BadRequest {
                error_code: None,
                message: format!("Invalid receipt presentation snapshot for sale {}", sale.id),
            });
        };
        let Some(ref tkind) = sale.receipt_template_kind_snapshot else {
            return Err(PeripheralsError::BadRequest {
                error_code: None,
                message: format!("Invalid receipt presentation snapshot for sale {}", sale.id),
            });
        };
        let Some(ref tname) = sale.receipt_template_name_snapshot else {
            return Err(PeripheralsError::BadRequest {
                error_code: None,
                message: format!("Invalid receipt presentation snapshot for sale {}", sale.id),
            });
        };
        let Some(ref layout) = sale.receipt_template_layout_snapshot else {
            return Err(PeripheralsError::BadRequest {
                error_code: None,
                message: format!("Invalid receipt presentation snapshot for sale {}", sale.id),
            });
        };
        if tkind != "sale" {
            return Err(PeripheralsError::BadRequest {
                error_code: None,
                message: format!("Invalid receipt presentation snapshot for sale {}", sale.id),
            });
        }
        let paper_width =
            validate_receipt_layout(layout).map_err(|_| PeripheralsError::BadRequest {
                error_code: None,
                message: format!("Invalid receipt presentation snapshot for sale {}", sale.id),
            })?;
        return Ok(Some(ReceiptTemplateRecord {
            id: tid.clone(),
            tenant_id: sale.tenant_id.clone(),
            kind: tkind.clone(),
            name: tname.clone(),
            paper_width,
            layout: layout.clone(),
            is_default: true,
            is_active: true,
            created_by: sale.created_by.clone(),
            updated_by: None,
            created_at: sale.created_at.clone(),
            updated_at: sale.created_at.clone(),
        }));
    }

    let preferred_kind = if !sale.fiscal_documents.is_empty() {
        "fiscal_dee"
    } else {
        "sale"
    };
    let preferred = list_receipt_templates(conn, tenant_id, Some(preferred_kind), false, 1)?;
    if let Some(first) = preferred.into_iter().next() {
        return Ok(Some(first));
    }
    if preferred_kind != "sale" {
        let fallback = list_receipt_templates(conn, tenant_id, Some("sale"), false, 1)?;
        return Ok(fallback.into_iter().next());
    }
    Ok(None)
}

fn language_from_locale(locale: &str) -> &'static str {
    let prefix = locale.split(['-', '_']).next().unwrap_or("en");
    if prefix.eq_ignore_ascii_case("es") {
        "es"
    } else {
        "en"
    }
}

fn country_from_locale(locale: &str) -> Option<String> {
    let mut parts = locale.split(['-', '_']);
    let _lang = parts.next()?;
    let region = parts.next()?;
    if region.len() == 2 && region.bytes().all(|b| b.is_ascii_alphabetic()) {
        Some(region.to_ascii_uppercase())
    } else {
        None
    }
}

pub fn resolve_sale_receipt_template_context(
    conn: &Connection,
    tenant_id: &str,
    fallback_site_id: &str,
    sale: &SaleRecord,
) -> Result<Option<SaleReceiptTemplateContext>, PeripheralsError> {
    let Some(template) = select_template_for_sale(conn, tenant_id, sale)? else {
        return Ok(None);
    };

    let session_site_id: Option<String> = if let Some(ref csid) = sale.cash_session_id {
        conn.query_row(
            "SELECT site_id FROM cash_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![csid, tenant_id],
            |r| r.get(0),
        )
        .optional()?
    } else {
        None
    };
    let sale_site_id = session_site_id.as_deref().unwrap_or(fallback_site_id);

    struct SiteCompanyRow {
        site_name: String,
        company_name: String,
        company_tax_id: Option<String>,
        company_address: Option<String>,
        company_phone: Option<String>,
        company_email: Option<String>,
        company_logo_url: Option<String>,
    }

    let site_company: Option<SiteCompanyRow> = conn
        .query_row(
            "SELECT s.name, c.name, c.tax_id, c.address, c.phone, c.email, c.logo_url
             FROM sites s
             INNER JOIN companies c ON c.id = s.company_id AND c.tenant_id = ?2
             WHERE s.id = ?1 AND s.tenant_id = ?2
             LIMIT 1",
            params![sale_site_id, tenant_id],
            |r| {
                Ok(SiteCompanyRow {
                    site_name: r.get(0)?,
                    company_name: r.get(1)?,
                    company_tax_id: r.get(2)?,
                    company_address: r.get(3)?,
                    company_phone: r.get(4)?,
                    company_email: r.get(5)?,
                    company_logo_url: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(sc) = site_company else {
        return Ok(None);
    };

    let cashier_name: Option<String> = conn
        .query_row(
            "SELECT name FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sale.created_by, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let customer_tax_id_db: Option<String> = if let Some(ref cid) = sale.customer_id {
        conn.query_row(
            "SELECT tax_id FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![cid, tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten()
    } else {
        None
    };

    let tenant_locale = resolve_tenant_locale(conn, tenant_id)?;
    let fiscal_snapshot = load_primary_fiscal_snapshot(conn, tenant_id, &sale.fiscal_documents)?;
    let has_ordinary_pres = sale.fiscal_documents.is_empty()
        && sale.receipt_presentation_snapshot_version.unwrap_or(0) >= 1;
    if has_ordinary_pres && sale.receipt_locale_snapshot.is_none() {
        return Err(PeripheralsError::BadRequest {
            error_code: None,
            message: format!("Missing receipt locale snapshot for sale {}", sale.id),
        });
    }

    let receipt_locale_code = fiscal_snapshot
        .as_ref()
        .and_then(|fs| fs.header.locale_code.clone())
        .unwrap_or_else(|| {
            if has_ordinary_pres {
                sale.receipt_locale_snapshot
                    .clone()
                    .unwrap_or_else(|| tenant_locale.locale.clone())
            } else {
                tenant_locale.locale.clone()
            }
        });
    let receipt_lang = language_from_locale(&receipt_locale_code);
    let receipt_currency_code = fiscal_snapshot
        .as_ref()
        .map(|fs| fs.header.currency_code.clone())
        .or_else(|| sale.currency_code.clone())
        .unwrap_or_else(|| tenant_locale.currency.clone());

    let currency_decimals: Option<(i64, i64)> = conn
        .query_row(
            "SELECT decimals, display_decimals FROM currency_catalog WHERE code = ?1 LIMIT 1",
            params![receipt_currency_code],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let country_date_fmt: Option<String> =
        if let Some(cc) = country_from_locale(&receipt_locale_code) {
            conn.query_row(
                "SELECT date_format_short FROM country_catalog WHERE code = ?1 LIMIT 1",
                params![cc],
                |r| r.get(0),
            )
            .optional()?
        } else {
            None
        };

    let resolved_locale = ResolvedLocale {
        currency: receipt_currency_code.clone(),
        locale: receipt_locale_code.clone(),
        legal_decimals: currency_decimals
            .map(|(l, _)| l)
            .unwrap_or(tenant_locale.legal_decimals),
        display_decimals: currency_decimals
            .map(|(_, d)| d)
            .unwrap_or(tenant_locale.display_decimals),
        date_format_short: country_date_fmt
            .unwrap_or_else(|| tenant_locale.date_format_short.clone()),
        ..tenant_locale
    };

    let render_fiscal_docs: Vec<Value> = sale
        .fiscal_documents
        .iter()
        .map(|d| localize_render_fiscal(d, receipt_lang))
        .collect();
    let primary_fiscal = sale
        .fiscal_documents
        .iter()
        .find(|d| d.get("source").and_then(Value::as_str) == Some("sale"))
        .or_else(|| sale.fiscal_documents.first())
        .map(|d| localize_render_fiscal(d, receipt_lang));

    let tender_total: f64 = sale.payments.iter().map(|p| p.amount).sum();
    let receipt_items: Vec<Value> = if let Some(ref fs) = fiscal_snapshot {
        fs.items
            .iter()
            .map(|item| {
                let gross_amount = item.quantity * item.unit_price;
                let discount_pct = if gross_amount > 0.0 {
                    (item.discount_amount / gross_amount) * 100.0
                } else {
                    0.0
                };
                json!({
                    "name": item.product_name,
                    "sku": item.product_sku,
                    "qty": item.quantity,
                    "unitPrice": item.unit_price,
                    "taxPercent": item.tax_rate,
                    "discount": discount_pct,
                    "total": item.line_total,
                })
            })
            .collect()
    } else {
        sale.items
            .iter()
            .map(|item| {
                let name = item
                    .product_name_snapshot
                    .as_deref()
                    .or(item.product_name.as_deref())
                    .or(item.product_sku_snapshot.as_deref())
                    .or(item.product_sku.as_deref())
                    .unwrap_or("—");
                let promos: Vec<Value> = item
                    .promotions
                    .iter()
                    .map(|p| {
                        json!({
                            "name": p.name_snapshot,
                            "version": p.promotion_version,
                            "discountAmount": p.discount_amount,
                        })
                    })
                    .collect();
                json!({
                    "name": name,
                    "sku": item.product_sku_snapshot.as_deref().or(item.product_sku.as_deref()),
                    "qty": item.quantity,
                    "unitPrice": item.unit_price,
                    "taxPercent": item.tax_rate,
                    "discount": item.discount,
                    "total": item.total,
                    "promotions": promos,
                })
            })
            .collect()
    };

    let receipt_header = fiscal_snapshot.as_ref().map(|fs| &fs.header);
    let (iva, inc) = match fiscal_snapshot {
        Some(ref fs) => summarize_tax_breakdown(
            fs.items
                .iter()
                .flat_map(|item| &item.tax_components)
                .map(|c| (c.tax_kind.as_str(), c.tax_amount)),
        ),
        None => summarize_sale_tax_breakdown(sale),
    };
    let has_identity = sale.receipt_identity_snapshot_version.unwrap_or(0) >= 1;
    let tenders: Vec<Value> = sale
        .payments
        .iter()
        .map(|p| {
            json!({
                "method": p.method,
                "amount": p.amount,
                "reference": p.reference,
                "points": p.loyalty_points,
            })
        })
        .collect();

    let mut data_obj = Map::new();
    data_obj.insert(
        "company".into(),
        json!({
            "name": if has_identity { sale.company_name_snapshot.clone().unwrap_or_default() } else { sc.company_name },
            "taxId": if has_identity { sale.company_tax_id_snapshot.clone().unwrap_or_default() } else { sc.company_tax_id.unwrap_or_default() },
            "address": if has_identity { sale.company_address_snapshot.clone() } else { sc.company_address },
            "phone": if has_identity { sale.company_phone_snapshot.clone() } else { sc.company_phone },
            "email": if has_identity { sale.company_email_snapshot.clone() } else { sc.company_email },
            "city": Value::Null,
        }),
    );
    let grand_total = match receipt_header {
        Some(h) => round_money(h.total_amount + sale.rounding_adjustment),
        None => sale.total,
    };
    data_obj.insert(
        "sale".into(),
        json!({
            "saleNumber": sale.sale_number,
            "cashier": sale.cashier_name_snapshot.as_deref().or(cashier_name.as_deref()),
            "site": sale.site_name_snapshot.as_deref().unwrap_or(&sc.site_name),
            "customer": receipt_header
                .and_then(|h| h.buyer_name.as_deref())
                .or(sale.customer_name_snapshot.as_deref())
                .or(sale.customer_name.as_deref()),
            "customerTaxId": receipt_header
                .and_then(|h| h.buyer_tax_id.as_deref())
                .or(if has_identity { sale.customer_tax_id_snapshot.as_deref() } else { customer_tax_id_db.as_deref() }),
            "createdAt": receipt_header
                .map(|h| h.emitted_at.as_str())
                .unwrap_or(sale.created_at.as_str()),
            "subtotal": receipt_header.map(|h| h.subtotal).unwrap_or(sale.subtotal),
            "discount": receipt_header.map(|h| h.discount_amount).unwrap_or(sale.discount_amount),
            "taxTotal": receipt_header.map(|h| h.tax_amount).unwrap_or(sale.tax_amount),
            "taxBreakdown": { "iva": iva, "inc": inc },
            "tip": sale.tip_amount,
            "serviceCharge": sale.service_charge_amount,
            "serviceChargeRate": sale.service_charge_rate,
            "rounding": sale.rounding_adjustment,
            "grandTotal": grand_total,
            "cashReceived": sale.cash_received_snapshot,
            "changeDue": sale.cash_change_snapshot.unwrap_or_else(|| (tender_total - sale.total).max(0.0)),
            "notes": sale.notes,
            "items": receipt_items,
            "tenders": tenders,
        }),
    );
    if let Some(pf) = primary_fiscal {
        data_obj.insert("fiscal".into(), pf);
    }
    data_obj.insert("fiscalDocuments".into(), json!(render_fiscal_docs));
    data_obj.insert(
        "logoDataUrl".into(),
        json!(if has_ordinary_pres {
            sale.receipt_logo_url_snapshot.clone()
        } else {
            sc.company_logo_url
        }),
    );
    data_obj.insert(
        "locale".into(),
        json!({
            "locale": resolved_locale.locale,
            "currency": resolved_locale.currency,
            "legalDecimals": resolved_locale.legal_decimals,
            "displayDecimals": resolved_locale.display_decimals,
            "dateFormat": resolved_locale.date_format_short,
        }),
    );

    Ok(Some(SaleReceiptTemplateContext {
        template,
        data: Value::Object(data_obj),
        locale: resolved_locale,
        labels: receipt_labels_for_language(receipt_lang),
    }))
}

pub fn render_sale_receipt_html_response(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    role: &str,
    sale: &SaleRecord,
) -> Result<Value, PeripheralsError> {
    if check_can_view_sale_draft(conn, tenant_id, Some(site_id), user_id, role, sale).is_err() {
        return Err(PeripheralsError::Forbidden {
            error_code: "FORBIDDEN",
            message: "You do not have permission to view this sale draft",
        });
    }
    let Some(ctx) = resolve_sale_receipt_template_context(conn, tenant_id, site_id, sale)? else {
        return Ok(json!({
            "status": "legacy-fallback",
            "html": Value::Null,
            "templateId": Value::Null,
            "templateKind": Value::Null,
        }));
    };
    let rendered = render_receipt(
        &ctx.template.layout,
        &ctx.data,
        &ctx.locale,
        &ctx.labels,
        false,
    );
    Ok(json!({
        "status": "ready",
        "html": rendered.html,
        "templateId": ctx.template.id,
        "templateKind": ctx.template.kind,
    }))
}

pub fn render_sale_receipt_share_response(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    role: &str,
    sale: &SaleRecord,
) -> Result<Value, PeripheralsError> {
    if check_can_view_sale_draft(conn, tenant_id, Some(site_id), user_id, role, sale).is_err() {
        return Err(PeripheralsError::Forbidden {
            error_code: "FORBIDDEN",
            message: "You do not have permission to view this sale draft",
        });
    }
    if let Some(ctx) = resolve_sale_receipt_template_context(conn, tenant_id, site_id, sale)? {
        let rendered = render_receipt(
            &ctx.template.layout,
            &ctx.data,
            &ctx.locale,
            &ctx.labels,
            false,
        );
        let text =
            render_receipt_plain_text(&ctx.template.layout, &ctx.data, &ctx.locale, &ctx.labels);
        return Ok(json!({
            "status": "ready",
            "html": rendered.html,
            "text": text,
            "locale": ctx.locale.locale,
            "saleNumber": sale.sale_number,
        }));
    }

    let tenant_locale = resolve_tenant_locale(conn, tenant_id)?;
    let currency_code = sale
        .currency_code
        .clone()
        .unwrap_or_else(|| tenant_locale.currency.clone());
    let currency_decimals: Option<(i64, i64)> = conn
        .query_row(
            "SELECT decimals, display_decimals FROM currency_catalog WHERE code = ?1 LIMIT 1",
            params![currency_code],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let locale_code = sale
        .receipt_locale_snapshot
        .clone()
        .unwrap_or_else(|| tenant_locale.locale.clone());
    let is_es = locale_code.to_ascii_lowercase().starts_with("es");
    let loc = ResolvedLocale {
        currency: currency_code,
        locale: locale_code.clone(),
        legal_decimals: currency_decimals
            .map(|(l, _)| l)
            .unwrap_or(tenant_locale.legal_decimals),
        display_decimals: currency_decimals
            .map(|(_, d)| d)
            .unwrap_or(tenant_locale.display_decimals),
        ..tenant_locale
    };
    let money = |v: f64| format_receipt_amount_for_locale(v, &loc);
    let mut parts = Vec::new();
    parts.push(format!(
        "{} {}",
        if is_es { "Recibo" } else { "Receipt" },
        sale.sale_number
    ));
    if let Some(ref c) = sale.company_name_snapshot
        && !c.is_empty()
    {
        parts.push(c.clone());
    }
    if let Some(c) = sale
        .customer_name_snapshot
        .as_deref()
        .or(sale.customer_name.as_deref())
        && !c.is_empty()
    {
        parts.push(c.to_string());
    }
    for item in &sale.items {
        let name = item
            .product_name_snapshot
            .as_deref()
            .or(item.product_name.as_deref())
            .or(item.product_sku_snapshot.as_deref())
            .or(item.product_sku.as_deref())
            .unwrap_or("—");
        parts.push(format!(
            "{} × {} — {}",
            item.quantity,
            name,
            money(item.total)
        ));
    }
    parts.push(format!("Subtotal: {}", money(sale.subtotal)));
    parts.push(format!(
        "{}: {}",
        if is_es { "Impuesto" } else { "Tax" },
        money(sale.tax_amount)
    ));
    parts.push(format!("Total: {}", money(sale.total)));

    Ok(json!({
        "status": "text-fallback",
        "html": Value::Null,
        "text": parts.join("\n"),
        "saleNumber": sale.sale_number,
        "locale": locale_code,
    }))
}

pub fn render_sale_receipt_escpos_bytes(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    sale: &SaleRecord,
    cfg: &EscPosTransportConfig,
) -> Result<(Vec<u8>, ReceiptDocument), PeripheralsError> {
    let legacy_doc = build_legacy_sale_receipt_document(conn, tenant_id, sale, false)?;
    if let Some(ctx) = resolve_sale_receipt_template_context(conn, tenant_id, site_id, sale)? {
        let mut layout = ctx.template.layout.clone();
        if let Some(obj) = layout.as_object_mut() {
            obj.insert("paperWidth".into(), json!(cfg.paper_width));
        }
        let rendered = render_receipt_with_charset(
            &layout,
            &ctx.data,
            &ctx.locale,
            &ctx.labels,
            cfg.kick_drawer_after_receipt,
            Some(cfg.character_set.as_str()),
        );
        return Ok((rendered.escpos, legacy_doc));
    }
    let mut doc_with_kick = legacy_doc.clone();
    doc_with_kick.kick_drawer = Some(cfg.kick_drawer_after_receipt);
    let bytes = build_escpos_bytes(&doc_with_kick, &cfg.paper_width, &cfg.character_set);
    Ok((bytes, legacy_doc))
}

// ============================================================================
// Site Peripherals CRUD & Hardware Outbox Persistence
// ============================================================================

fn map_peripheral_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<SitePeripheralRow> {
    let config_raw: String = r.get(5)?;
    let config = serde_json::from_str::<Value>(&config_raw).unwrap_or_else(|_| json!({}));
    let details_raw: Option<String> = r.get(10)?;
    let last_test_details = details_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    Ok(SitePeripheralRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        kind: r.get(3)?,
        driver: r.get(4)?,
        config,
        display_name: r.get(6)?,
        is_active: r.get::<_, i64>(7)? != 0,
        last_tested_at: r.get(8)?,
        last_test_result: r.get(9)?,
        last_test_details,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
        config_json_raw: config_raw,
    })
}

pub fn load_peripheral(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<SitePeripheralRow, PeripheralsError> {
    conn.query_row(
        "SELECT id, tenant_id, site_id, kind, driver, config_json, display_name,
                is_active, last_tested_at, last_test_result, last_test_details,
                created_at, updated_at
         FROM site_peripherals
         WHERE id = ?1 AND tenant_id = ?2
         LIMIT 1",
        params![id, tenant_id],
        map_peripheral_row,
    )
    .optional()?
    .ok_or(PeripheralsError::NotFound {
        error_code: "PERIPHERAL_NOT_FOUND",
        message: "Peripheral not found",
    })
}

pub fn find_active_peripheral(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    kind: &str,
) -> Result<Option<SitePeripheralRow>, PeripheralsError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, site_id, kind, driver, config_json, display_name,
                    is_active, last_tested_at, last_test_result, last_test_details,
                    created_at, updated_at
             FROM site_peripherals
             WHERE tenant_id = ?1 AND site_id = ?2 AND kind = ?3 AND is_active = 1
             LIMIT 1",
            params![tenant_id, site_id, kind],
            map_peripheral_row,
        )
        .optional()?)
}

pub fn list_peripherals(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<SitePeripheralRow>, PeripheralsError> {
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, site_id, kind, driver, config_json, display_name,
                is_active, last_tested_at, last_test_result, last_test_details,
                created_at, updated_at
         FROM site_peripherals
         WHERE tenant_id = ?1 AND site_id = ?2
         ORDER BY kind ASC, created_at ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id], map_peripheral_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn active_peripherals_for_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<ActivePeripheralSummary>, PeripheralsError> {
    let mut stmt = conn.prepare(
        "SELECT kind, driver, config_json
         FROM site_peripherals
         WHERE tenant_id = ?1 AND site_id = ?2 AND is_active = 1
         ORDER BY kind ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id], |r| {
            let raw: String = r.get(2)?;
            Ok(ActivePeripheralSummary {
                kind: r.get(0)?,
                driver: r.get(1)?,
                config: serde_json::from_str(&raw).unwrap_or_else(|_| json!({})),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn is_active_peripheral_unique_conflict(err: &rusqlite::Error) -> bool {
    let msg = err.to_string().to_ascii_lowercase();
    msg.contains("unique constraint failed") && msg.contains("site_peripherals")
}

pub fn register_peripheral(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    kind: &str,
    driver: &str,
    config: &Value,
    display_name: Option<&str>,
) -> Result<SitePeripheralRow, PeripheralsError> {
    validate_peripheral_config(kind, driver, config)?;
    let id = nanoid_21();
    let now = now_iso_utc();
    let config_str = serde_json::to_string(config).unwrap_or_else(|_| "{}".into());

    let res = conn.execute(
        "INSERT INTO site_peripherals (
            id, tenant_id, site_id, kind, driver, config_json, display_name,
            is_active, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?8)",
        params![
            id,
            tenant_id,
            site_id,
            kind,
            driver,
            config_str,
            display_name,
            now
        ],
    );
    if let Err(err) = res {
        if is_active_peripheral_unique_conflict(&err) {
            return Err(PeripheralsError::Conflict {
                error_code: "PERIPHERAL_ACTIVE_DUPLICATE",
                message: "Another active peripheral of this kind already exists for the site. Toggle it off before swapping drivers.",
            });
        }
        return Err(PeripheralsError::from(err));
    }
    load_peripheral(conn, tenant_id, &id)
}

pub fn update_peripheral(
    conn: &mut Connection,
    tenant_id: &str,
    id: &str,
    driver: Option<&str>,
    config: Option<&Value>,
    display_name: Option<Option<&str>>,
) -> Result<SitePeripheralRow, PeripheralsError> {
    let existing = load_peripheral(conn, tenant_id, id)?;
    let next_driver = driver.unwrap_or(&existing.driver);
    let next_config = config.unwrap_or(&existing.config);
    validate_peripheral_config(&existing.kind, next_driver, next_config)?;

    let now = now_iso_utc();
    let config_str = serde_json::to_string(next_config).unwrap_or_else(|_| "{}".into());
    let next_display: Option<&str> = match display_name {
        Some(explicit) => explicit,
        None => existing.display_name.as_deref(),
    };
    let clear_test = driver.is_some() || config.is_some();

    if clear_test {
        conn.execute(
            "UPDATE site_peripherals
             SET driver = ?1, config_json = ?2, display_name = ?3,
                 last_tested_at = NULL, last_test_result = NULL, last_test_details = NULL,
                 updated_at = ?4
             WHERE id = ?5 AND tenant_id = ?6",
            params![next_driver, config_str, next_display, now, id, tenant_id],
        )?;
    } else {
        conn.execute(
            "UPDATE site_peripherals
             SET driver = ?1, config_json = ?2, display_name = ?3, updated_at = ?4
             WHERE id = ?5 AND tenant_id = ?6",
            params![next_driver, config_str, next_display, now, id, tenant_id],
        )?;
    }
    load_peripheral(conn, tenant_id, id)
}

pub fn set_peripheral_active(
    conn: &mut Connection,
    tenant_id: &str,
    id: &str,
    is_active: bool,
) -> Result<SitePeripheralRow, PeripheralsError> {
    let _ = load_peripheral(conn, tenant_id, id)?;
    let now = now_iso_utc();
    let res = conn.execute(
        "UPDATE site_peripherals
         SET is_active = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4",
        params![if is_active { 1 } else { 0 }, now, id, tenant_id],
    );
    if let Err(err) = res {
        if is_active_peripheral_unique_conflict(&err) {
            return Err(PeripheralsError::Conflict {
                error_code: "PERIPHERAL_ACTIVE_DUPLICATE",
                message: "Cannot activate this peripheral — another row of the same kind is already active for this site.",
            });
        }
        return Err(PeripheralsError::from(err));
    }
    load_peripheral(conn, tenant_id, id)
}

pub fn remove_peripheral(
    conn: &mut Connection,
    tenant_id: &str,
    id: &str,
) -> Result<(), PeripheralsError> {
    let _ = load_peripheral(conn, tenant_id, id)?;
    conn.execute(
        "DELETE FROM site_peripherals WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;
    Ok(())
}

pub fn stamp_peripheral_test_result(
    conn: &mut Connection,
    tenant_id: &str,
    snapshot: &SitePeripheralRow,
    status_ok: bool,
    details: Option<&Value>,
) -> Result<(bool, SitePeripheralRow), PeripheralsError> {
    let now = now_iso_utc();
    let details_json = details.map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".into()));
    let changed = conn.execute(
        "UPDATE site_peripherals
         SET last_tested_at = ?1,
             last_test_result = ?2,
             last_test_details = ?3,
             updated_at = ?1
         WHERE id = ?4 AND tenant_id = ?5
           AND driver = ?6 AND config_json = ?7 AND updated_at = ?8",
        params![
            now,
            if status_ok { "ok" } else { "failed" },
            details_json,
            snapshot.id,
            tenant_id,
            snapshot.driver,
            snapshot.config_json_raw,
            snapshot.updated_at,
        ],
    )?;
    let updated = load_peripheral(conn, tenant_id, &snapshot.id)?;
    Ok((changed > 0, updated))
}

pub fn peek_hardware_outbox(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
) -> Result<Vec<HardwareOutboxPeekRow>, PeripheralsError> {
    let mut stmt = conn.prepare(
        "SELECT id, kind, status, attempts, peripheral_id, last_error, created_at, updated_at
         FROM hardware_outbox
         WHERE tenant_id = ?1
         ORDER BY created_at DESC
         LIMIT ?2",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, limit], |r| {
            let err_raw: Option<String> = r.get(5)?;
            let last_error = err_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());
            Ok(HardwareOutboxPeekRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                status: r.get(2)?,
                attempts: r.get(3)?,
                peripheral_id: r.get(4)?,
                last_error,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[allow(clippy::too_many_arguments)]
pub fn enqueue_hardware_outbox(
    conn: &mut Connection,
    tenant_id: &str,
    kind: &str,
    peripheral_id: Option<&str>,
    payload: &Value,
    status: &str,
    attempts: i64,
    next_retry_at: Option<&str>,
    last_error: Option<&Value>,
    idempotency_key: Option<&str>,
) -> Result<(String, bool), PeripheralsError> {
    let idem = idempotency_key.filter(|s| !s.is_empty());
    let id = nanoid_21();
    let now = now_iso_utc();
    let payload_str = serde_json::to_string(payload).unwrap_or_else(|_| "{}".into());
    let err_str = last_error.map(|v| serde_json::to_string(v).unwrap_or_else(|_| "{}".into()));

    let res = conn.execute(
        "INSERT INTO hardware_outbox (
            id, tenant_id, status, kind, peripheral_id, payload, payload_version,
            attempts, next_retry_at, last_error, priority, idempotency_key,
            created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7, ?8, ?9, 0, ?10, ?11, ?11)",
        params![
            id,
            tenant_id,
            status,
            kind,
            peripheral_id,
            payload_str,
            attempts,
            next_retry_at,
            err_str,
            idem,
            now,
        ],
    );
    match res {
        Ok(_) => Ok((id, false)),
        Err(err) if idem.is_some() => {
            let msg = err.to_string().to_ascii_lowercase();
            if msg.contains("unique constraint failed") && msg.contains("hardware_outbox") {
                let existing: Option<String> = conn
                    .query_row(
                        "SELECT id FROM hardware_outbox
                         WHERE tenant_id = ?1 AND kind = ?2 AND idempotency_key = ?3
                         LIMIT 1",
                        params![tenant_id, kind, idem],
                        |r| r.get(0),
                    )
                    .optional()?;
                return Ok((existing.unwrap_or(id), true));
            }
            Err(PeripheralsError::from(err))
        }
        Err(err) => Err(PeripheralsError::from(err)),
    }
}

pub fn leaves_paper_in_doubt(last_error: Option<&Value>) -> bool {
    let Some(err_obj) = last_error else {
        return false;
    };
    let code = err_obj.get("errorCode").and_then(Value::as_str);
    !matches!(code, Some(c) if PRE_WRITE_HARDWARE_ERRORS.contains(&c))
}

/// A queued ticket this process owns until `settle_print_job`.
pub struct ClaimedPrintJob {
    pub id: String,
    pub claim_token: String,
    pub bytes: Vec<u8>,
    /// Where it prints, or why it cannot.
    pub printer: Result<EscPosTransportConfig, String>,
}

/// Claims one restaurant ticket that can print exactly as stored. A late, voided or already
/// tried one needs the outbox worker, which rebuilds it.
pub fn claim_restaurant_print_job(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Option<ClaimedPrintJob>, PeripheralsError> {
    const LATE_COMANDA_MS: i64 = 10 * 60_000;
    let claim_token = format!("pv-trpc:{}", nanoid_21());
    let claimed: Option<(String, String)> = conn
        .query_row(
            "UPDATE hardware_outbox
             SET status = 'submitting', claim_token = ?2, locked_at = ?3, updated_at = ?3
             WHERE id = (
               SELECT o.id FROM hardware_outbox o
               WHERE o.tenant_id = ?1 AND o.status = 'queued' AND o.claim_token IS NULL
                 AND o.attempts = 0 AND o.created_at > ?4
                 AND ((o.kind = 'print-receipt' AND json_extract(o.payload, '$.isPrecheck') = 1)
                   OR (o.kind = 'print-kitchen-ticket'
                     AND json_extract(o.payload, '$.ticketKind') = 'order'
                     AND NOT EXISTS (
                       SELECT 1 FROM kds_order_lines l
                       WHERE l.tenant_id = ?1 AND l.status = 'voided'
                         AND l.order_id = json_extract(o.payload, '$.orderId'))))
               ORDER BY o.priority DESC, o.created_at, o.rowid
               LIMIT 1)
             RETURNING id, payload",
            params![
                tenant_id,
                claim_token,
                now_iso_utc(),
                epoch_ms_to_iso_utc(now_epoch_ms() - LATE_COMANDA_MS),
            ],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((id, payload_raw)) = claimed else {
        return Ok(None);
    };
    let payload: Value = serde_json::from_str(&payload_raw).unwrap_or(Value::Null);
    let bytes = serde_json::from_value(payload["escposBytes"].clone()).unwrap_or_default();
    let station = &payload["stationPrinterConfig"];
    let printer = if station["mode"] == "tcp" {
        parse_escpos_printer_config(&json!({
            "channel": "tcp",
            "host": station["host"],
            "port": station["port"].as_i64().unwrap_or(9100),
        }))
    } else {
        let site_id = payload["siteId"].as_str().unwrap_or_default();
        match find_active_peripheral(conn, tenant_id, site_id, "printer")? {
            Some(row) if row.driver == "escpos" => parse_escpos_printer_config(&row.config),
            _ => Err("No active ESC/POS printer is registered for the site".to_string()),
        }
    };
    Ok(Some(ClaimedPrintJob {
        id,
        claim_token,
        bytes,
        printer,
    }))
}

/// Records the outcome of a claimed job. A failure without `retry_at` is final.
pub fn settle_print_job(
    conn: &Connection,
    tenant_id: &str,
    job: &ClaimedPrintJob,
    error: Option<&Value>,
    retry_at: Option<&str>,
) -> Result<(), PeripheralsError> {
    let status = match (error, retry_at) {
        (None, _) => "printed",
        (Some(_), Some(_)) => "retrying",
        (Some(_), None) => "dead_letter",
    };
    conn.execute(
        "UPDATE hardware_outbox
         SET status = ?1, attempts = attempts + ?2, last_error = ?3, next_retry_at = ?4,
             payload = CASE WHEN ?5 AND kind = 'print-kitchen-ticket'
               THEN json_set(payload, '$.mayHavePrinted', json('true')) ELSE payload END,
             claim_token = NULL, locked_at = NULL, updated_at = ?6
         WHERE id = ?7 AND tenant_id = ?8 AND claim_token = ?9",
        params![
            status,
            i64::from(error.is_some()),
            error.map(Value::to_string),
            retry_at,
            error.is_some() && leaves_paper_in_doubt(error),
            now_iso_utc(),
            job.id,
            tenant_id,
            job.claim_token,
        ],
    )?;
    Ok(())
}

pub fn retry_hardware_outbox(
    conn: &mut Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Value, PeripheralsError> {
    let existing: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT status, kind, last_error FROM hardware_outbox
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((status, kind, last_error_raw)) = existing else {
        return Err(PeripheralsError::NotFound {
            error_code: "HARDWARE_OUTBOX_NOT_FOUND",
            message: "hardware_outbox row not found",
        });
    };
    if !matches!(status.as_str(), "retrying" | "dead_letter" | "failed") {
        return Ok(json!({ "ok": true, "id": id }));
    }
    let last_error = last_error_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    let mark_comanda = kind == "print-kitchen-ticket" && leaves_paper_in_doubt(last_error.as_ref());
    let now = now_iso_utc();

    if mark_comanda {
        conn.execute(
            "UPDATE hardware_outbox
             SET status = 'queued',
                 attempts = 0,
                 next_retry_at = NULL,
                 last_error = NULL,
                 payload = json_set(payload, '$.mayHavePrinted', json('true')),
                 claim_token = NULL,
                 locked_at = NULL,
                 updated_at = ?1
             WHERE id = ?2 AND tenant_id = ?3
               AND status IN ('retrying', 'dead_letter', 'failed')",
            params![now, id, tenant_id],
        )?;
    } else {
        conn.execute(
            "UPDATE hardware_outbox
             SET status = 'queued',
                 attempts = 0,
                 next_retry_at = NULL,
                 last_error = NULL,
                 claim_token = NULL,
                 locked_at = NULL,
                 updated_at = ?1
             WHERE id = ?2 AND tenant_id = ?3
               AND status IN ('retrying', 'dead_letter', 'failed')",
            params![now, id, tenant_id],
        )?;
    }
    Ok(json!({ "ok": true, "id": id }))
}

// ============================================================================
// Cash Drawer Approval Workflow (mirrors application/peripherals/cashDrawerApproval.ts)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CashDrawerApprovalClaim {
    pub request_id: String,
    pub token: String,
    pub approver_id: String,
}

fn claim_manager_approval_grant(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    requester_id: &str,
    request_id: &str,
) -> Result<CashDrawerApprovalClaim, PeripheralsError> {
    struct ReqRow {
        id: String,
        site_id: String,
        action: String,
        resource_type: String,
        resource_id: Option<String>,
        status: String,
        decided_by: Option<String>,
        required_approvals: i64,
        grant_expires_at: Option<String>,
    }

    let req: Option<ReqRow> = conn
        .query_row(
            "SELECT id, site_id, action, resource_type, resource_id, status,
                    decided_by, required_approvals, grant_expires_at
             FROM manager_approval_requests
             WHERE id = ?1 AND tenant_id = ?2 AND requester_id = ?3
             LIMIT 1",
            params![request_id, tenant_id, requester_id],
            |r| {
                Ok(ReqRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    action: r.get(2)?,
                    resource_type: r.get(3)?,
                    resource_id: r.get(4)?,
                    status: r.get(5)?,
                    decided_by: r.get(6)?,
                    required_approvals: r.get(7)?,
                    grant_expires_at: r.get(8)?,
                })
            },
        )
        .optional()?;
    let Some(req) = req else {
        return Err(PeripheralsError::Forbidden {
            error_code: "MANAGER_APPROVAL_REQUIRED",
            message: "An approved manager request is required for this action",
        });
    };
    if req.site_id != site_id
        || req.action != "cash_drawer_open"
        || req.resource_type != "site"
        || req.resource_id.as_deref() != Some(site_id)
    {
        return Err(PeripheralsError::Forbidden {
            error_code: "MANAGER_APPROVAL_MISMATCH",
            message: "Manager approval does not match this action",
        });
    }
    if req.status != "approved" && req.status != "executing" {
        return Err(PeripheralsError::Forbidden {
            error_code: "MANAGER_APPROVAL_REQUIRED",
            message: "An approved manager request is required for this action",
        });
    }
    let Some(approver_id) = req.decided_by else {
        return Err(PeripheralsError::Forbidden {
            error_code: "MANAGER_APPROVAL_REQUIRED",
            message: "An approved manager request is required for this action",
        });
    };
    let approval_count = find_approval_by_id(conn, tenant_id, &req.id)?
        .map(|row| manager_approval_count(&row) as i64)
        .unwrap_or(0);
    if approval_count < req.required_approvals {
        return Err(PeripheralsError::Forbidden {
            error_code: "MANAGER_APPROVAL_REQUIRED",
            message: "An approved manager request is required for this action",
        });
    }

    let now_ms = now_epoch_ms();
    let now = epoch_ms_to_iso_utc(now_ms);
    let Some(grant_expires_at) = req.grant_expires_at else {
        return Err(PeripheralsError::Conflict {
            error_code: "MANAGER_APPROVAL_EXPIRED",
            message: "Manager approval has expired",
        });
    };
    if grant_expires_at <= now {
        conn.execute(
            "UPDATE manager_approval_requests
             SET status = 'expired', claim_token = NULL, claim_expires_at = NULL, updated_at = ?1
             WHERE id = ?2 AND tenant_id = ?3
               AND status IN ('approved', 'executing')
               AND grant_expires_at <= ?1",
            params![now, req.id, tenant_id],
        )?;
        return Err(PeripheralsError::Conflict {
            error_code: "MANAGER_APPROVAL_EXPIRED",
            message: "Manager approval has expired",
        });
    }

    let grant_ms = DateTime::parse_from_rfc3339(&grant_expires_at)
        .map(|dt| dt.with_timezone(&Utc).timestamp_millis())
        .unwrap_or(now_ms + MANAGER_APPROVAL_CLAIM_TTL_MS);
    let claim_expires_at =
        epoch_ms_to_iso_utc((now_ms + MANAGER_APPROVAL_CLAIM_TTL_MS).min(grant_ms));
    let mut token_bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut token_bytes);
    let claim_token = hex::encode(token_bytes);

    let claimed = conn.execute(
        "UPDATE manager_approval_requests
         SET status = 'executing', claim_token = ?1, claim_expires_at = ?2, updated_at = ?3
         WHERE id = ?4 AND tenant_id = ?5 AND requester_id = ?6
           AND grant_expires_at > ?3
           AND (status = 'approved' OR (status = 'executing' AND claim_expires_at <= ?3))",
        params![
            claim_token,
            claim_expires_at,
            now,
            req.id,
            tenant_id,
            requester_id,
        ],
    )?;
    if claimed != 1 {
        return Err(PeripheralsError::Conflict {
            error_code: "MANAGER_APPROVAL_UNAVAILABLE",
            message: "Manager approval is already being used or expired",
        });
    }

    Ok(CashDrawerApprovalClaim {
        request_id: req.id,
        token: claim_token,
        approver_id,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn claim_cash_drawer_approval(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    role: &str,
    request_id: Option<&str>,
    operation_id: Option<&str>,
) -> Result<Option<CashDrawerApprovalClaim>, PeripheralsError> {
    let evaluation = evaluate_shift_loss_prevention(
        conn,
        tenant_id,
        site_id,
        user_id,
        role,
        "cash_drawer_open",
        0.0,
    )?;

    if let Some(violations) = evaluation.get("violations").and_then(Value::as_array)
        && !violations.is_empty()
    {
        let alert_channels = evaluation
            .get("alertChannels")
            .cloned()
            .unwrap_or_else(|| json!(["in_app"]));
        let cash_session_id = evaluation
            .get("cashSessionId")
            .cloned()
            .unwrap_or(Value::Null);
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(DbError::from)?;
        for violation in violations {
            let v_kind = violation
                .get("kind")
                .and_then(Value::as_str)
                .unwrap_or("no_sale_limit");
            let v_action = violation
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("cash_drawer_open");
            let after_val = json!({
                "requiredAction": v_action,
                "approvalProvided": request_id.is_some(),
                "alertChannels": alert_channels,
            });
            let mut meta_map = match violation.clone() {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            meta_map.insert("siteId".into(), json!(site_id));
            meta_map.insert("actionResourceType".into(), json!("site"));
            meta_map.insert("actionResourceId".into(), json!(site_id));
            meta_map.insert("role".into(), json!(role));
            meta_map.insert("cashSessionId".into(), cash_session_id.clone());
            let meta_val = Value::Object(meta_map);
            write_audit_log_in_tx(
                &tx,
                anchor_key,
                &WriteAuditLogArgs {
                    tenant_id,
                    actor_id: user_id,
                    action: "loss_prevention.triggered",
                    resource_type: "loss_prevention_rule",
                    resource_id: v_kind,
                    before: None,
                    after: Some(&after_val),
                    metadata: Some(&meta_val),
                    operation_id,
                    id: None,
                    created_at: None,
                },
            )?;
        }
        tx.commit().map_err(DbError::from)?;
    }

    let requires_approval = evaluation
        .get("requiresApproval")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !requires_approval && can_role_approve_action(role, "cash_drawer_open") {
        return Ok(None);
    }
    let Some(req_id) = request_id else {
        return Err(PeripheralsError::Forbidden {
            error_code: "MANAGER_APPROVAL_REQUIRED",
            message: "An approved manager request is required for this action",
        });
    };
    let claim = claim_manager_approval_grant(conn, tenant_id, site_id, user_id, req_id)?;
    Ok(Some(claim))
}

pub fn release_cash_drawer_approval(
    conn: &mut Connection,
    tenant_id: &str,
    claim: &CashDrawerApprovalClaim,
) {
    let now = now_iso_utc();
    let _ = conn.execute(
        "UPDATE manager_approval_requests
         SET status = 'approved', claim_token = NULL, claim_expires_at = NULL, updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3
           AND status = 'executing' AND claim_token = ?4 AND grant_expires_at > ?1",
        params![now, claim.request_id, tenant_id, claim.token],
    );
}

#[allow(clippy::too_many_arguments)]
pub fn record_cash_drawer_dispatch(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    device_id: Option<&str>,
    claim: Option<&CashDrawerApprovalClaim>,
    peripheral_id: &str,
    dispatch_mode: &str,
) -> Result<(), PeripheralsError> {
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(DbError::from)?;

    let after_open = json!({
        "peripheralId": peripheral_id,
        "dispatchMode": dispatch_mode,
    });
    let mut meta_open = Map::new();
    meta_open.insert("requesterId".into(), json!(user_id));
    if let Some(c) = claim {
        meta_open.insert("approvalRequestId".into(), json!(c.request_id));
        meta_open.insert("approverId".into(), json!(c.approver_id));
    }
    let meta_open_val = Value::Object(meta_open);

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: user_id,
            action: "cash_drawer.open",
            resource_type: "site",
            resource_id: site_id,
            before: None,
            after: Some(&after_open),
            metadata: Some(&meta_open_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    if let Some(c) = claim {
        consume_claim_in_tx(
            &tx,
            anchor_key,
            tenant_id,
            site_id,
            user_id,
            c,
            peripheral_id,
            dispatch_mode,
        )?;
    }

    tx.commit().map_err(DbError::from)?;

    // Best-effort sync enqueue of the consumed manager approval row.
    if let Some(c) = claim
        && let Ok(tx2) = conn.transaction_with_behavior(TransactionBehavior::Immediate)
        && let Ok(Some(row)) = find_approval_by_id(&tx2, tenant_id, &c.request_id)
        && row.status == "consumed"
        && let Ok(payload) = serde_json::to_value(to_public_row(&row))
    {
        let _ = enqueue_sync_with_priority_in_tx(
            &tx2,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "manager_approval_requests",
                entity_id: &c.request_id,
                operation: "update",
                data: &payload,
                device_id,
                idempotency_key: None,
                operation_id: None,
            },
            Some(10.0),
        );
        let _ = tx2.commit();
    }

    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn consume_claim_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    requester_id: &str,
    claim: &CashDrawerApprovalClaim,
    peripheral_id: &str,
    dispatch_mode: &str,
) -> Result<(), PeripheralsError> {
    let now = now_iso_utc();
    struct ClaimRow {
        claim_token: Option<String>,
        claim_expires_at: Option<String>,
        grant_expires_at: Option<String>,
        action: String,
    }
    let row: Option<ClaimRow> = tx
        .query_row(
            "SELECT claim_token, claim_expires_at, grant_expires_at, action
             FROM manager_approval_requests
             WHERE id = ?1 AND tenant_id = ?2 AND requester_id = ?3 AND status = 'executing'
             LIMIT 1",
            params![claim.request_id, tenant_id, requester_id],
            |r| {
                Ok(ClaimRow {
                    claim_token: r.get(0)?,
                    claim_expires_at: r.get(1)?,
                    grant_expires_at: r.get(2)?,
                    action: r.get(3)?,
                })
            },
        )
        .optional()?;
    let Some(ClaimRow {
        claim_token: Some(stored_token),
        claim_expires_at: Some(claim_exp),
        grant_expires_at: Some(grant_exp),
        action,
    }) = row
    else {
        return Err(PeripheralsError::Conflict {
            error_code: "MANAGER_APPROVAL_UNAVAILABLE",
            message: "Manager approval is already being used or expired",
        });
    };
    if claim_exp <= now || grant_exp <= now {
        return Err(PeripheralsError::Conflict {
            error_code: "MANAGER_APPROVAL_UNAVAILABLE",
            message: "Manager approval is already being used or expired",
        });
    }
    let expected = hex::decode(&claim.token).unwrap_or_default();
    let actual = hex::decode(&stored_token).unwrap_or_default();
    if expected.len() != actual.len() || !bool::from(expected.ct_eq(&actual)) {
        return Err(PeripheralsError::Conflict {
            error_code: "MANAGER_APPROVAL_UNAVAILABLE",
            message: "Manager approval is already being used or expired",
        });
    }

    let consumed = tx.execute(
        "UPDATE manager_approval_requests
         SET status = 'consumed',
             resource_type = 'site',
             resource_id = ?1,
             consumed_at = ?2,
             claim_token = NULL,
             claim_expires_at = NULL,
             updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND requester_id = ?5
           AND status = 'executing' AND claim_token = ?6
           AND claim_expires_at > ?2 AND grant_expires_at > ?2",
        params![
            site_id,
            now,
            claim.request_id,
            tenant_id,
            requester_id,
            stored_token,
        ],
    )?;
    if consumed != 1 {
        return Err(PeripheralsError::Conflict {
            error_code: "MANAGER_APPROVAL_UNAVAILABLE",
            message: "Manager approval is already being used or expired",
        });
    }

    let before_val = json!({
        "status": "approved",
        "action": action,
        "resourceType": "site",
        "resourceId": site_id,
    });
    let after_val = json!({
        "status": "consumed",
        "resourceType": "site",
        "resourceId": site_id,
        "consumedAt": now,
    });
    let meta_val = json!({
        "requesterId": requester_id,
        "approverId": claim.approver_id,
        "peripheralId": peripheral_id,
        "dispatchMode": dispatch_mode,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id: requester_id,
            action: "manager_approval.consume",
            resource_type: "manager_approval",
            resource_id: &claim.request_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exempt_tax_line_keeps_its_zero_in_the_breakdown() {
        let summarize =
            |lines: &[(&'static str, f64)]| summarize_tax_breakdown(lines.iter().copied());
        assert_eq!(summarize(&[("iva", 0.0)]), (Some(0.0), None));
        assert_eq!(
            summarize(&[("inc", 0.0), ("iva", 190.0), ("iva", 0.1)]),
            (Some(190.1), Some(0.0))
        );
        assert_eq!(summarize(&[]), (None, None));
    }
}
