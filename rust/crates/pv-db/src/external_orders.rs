//! External order connectors, signed ingress, local quoting, sale acceptance,
//! and cancellation resolution mirroring
//! `packages/server/src/application/external-orders/*` and
//! `packages/server/src/services/external-orders/*`.

use std::collections::{HashMap, HashSet};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, Mac};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::audit::{
    AuditAnchorKey, WriteAuditLogArgs, normalize_js_json, serialize_js_canonical_json, sha256_hex,
    write_audit_log_in_tx,
};
use crate::cash_sessions::{assert_cash_session_still_open, get_active_cash_session_id};
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::kds::{KdsError, submit_kitchen_sale_in_tx};
use crate::locale::resolve_tenant_locale;
use crate::modules::is_module_active_for_tenant;
use crate::money::round_money;
use crate::sales_create::{
    CreateSaleError, apply_inventory_balance_and_valuation_in_tx, resolve_header_snapshots,
    resolve_tier_unit_price, split_line_tax, validate_fraction_policy,
};
use crate::sales_read::{
    COMMAND_RESULT_REF_KEY, GetSaleRecordOutcome, SaleRecord, get_sale_record,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, js_string_len, nanoid_21, now_iso_utc};

type HmacSha256 = Hmac<Sha256>;

pub const EXTERNAL_ORDER_SIGNATURE_WINDOW_MS: i64 = 5 * 60 * 1_000;
pub const EXTERNAL_ORDER_MAX_BODY_BYTES: usize = 64 * 1_024;
pub const EXTERNAL_ORDER_STATUSES: &[&str] = &[
    "received",
    "accepted",
    "cancel_requested",
    "cancelled",
    "rejected",
];

const QUANTITY_EPSILON: f64 = 1e-6;

fn round_quantity_12(val: f64) -> f64 {
    let factor = 1e12_f64;
    (val * factor).round() / factor
}

fn sha256_js_json(value: &Value) -> String {
    let normalized = normalize_js_json(value);
    let mut buf = String::new();
    serialize_js_canonical_json(&normalized, &mut buf);
    sha256_hex(&buf)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalOrderErrorKind {
    Auth,
    Invalid,
    Conflict,
    Missing,
    Key,
}

#[derive(Debug)]
pub enum ExternalOrderError {
    Domain(ExternalOrderErrorKind),
    Sale {
        kind: ExternalSaleFailure,
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Db(DbError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExternalSaleFailure {
    BadRequest,
    NotFound,
    Conflict,
}

impl From<ExternalOrderErrorKind> for ExternalOrderError {
    fn from(kind: ExternalOrderErrorKind) -> Self {
        Self::Domain(kind)
    }
}

impl From<DbError> for ExternalOrderError {
    fn from(err: DbError) -> Self {
        Self::Db(err)
    }
}

impl From<rusqlite::Error> for ExternalOrderError {
    fn from(err: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(err))
    }
}

impl From<KdsError> for ExternalOrderError {
    fn from(err: KdsError) -> Self {
        match err {
            KdsError::Db(db_err) => Self::Db(db_err),
            KdsError::BadRequest {
                error_code,
                message,
            } => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code,
                message: message.to_string(),
                details: None,
            },
            KdsError::NotFound {
                error_code,
                message,
            } => Self::Sale {
                kind: ExternalSaleFailure::NotFound,
                error_code,
                message: message.to_string(),
                details: None,
            },
            KdsError::Conflict {
                error_code,
                message,
            } => Self::Sale {
                kind: ExternalSaleFailure::Conflict,
                error_code,
                message: message.to_string(),
                details: None,
            },
            KdsError::Forbidden {
                error_code,
                message,
                details,
            } => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code,
                message: message.to_string(),
                details,
            },
        }
    }
}

impl From<CreateSaleError> for ExternalOrderError {
    fn from(err: CreateSaleError) -> Self {
        match err {
            CreateSaleError::Db(e) => Self::Db(e),
            CreateSaleError::SiteRequired => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "CASH_SESSION_SITE_REQUIRED",
                message: "Select an active site before creating a sale".to_string(),
                details: None,
            },
            CreateSaleError::CashSessionRequired => Self::Sale {
                kind: ExternalSaleFailure::Conflict,
                error_code: "CASH_SESSION_REQUIRED",
                message: "Open a cash session before creating sales".to_string(),
                details: None,
            },
            CreateSaleError::SequentialMissing { site_id } => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "SALE_SEQUENTIAL_MISSING",
                message: "No active sale sequential is configured for the selected site"
                    .to_string(),
                details: Some(json!({ "siteId": site_id })),
            },
            CreateSaleError::SequentialChanged { sequential_id } => Self::Sale {
                kind: ExternalSaleFailure::Conflict,
                error_code: "SALE_SEQUENTIAL_CONFLICT",
                message: "Sale sequential changed while saving the sale".to_string(),
                details: Some(json!({ "sequentialId": sequential_id })),
            },
            CreateSaleError::InsufficientStock {
                product_name,
                available,
                requested,
            } => Self::Sale {
                kind: ExternalSaleFailure::Conflict,
                error_code: "SALE_INSUFFICIENT_STOCK",
                message: format!(
                    "Insufficient stock for product \"{product_name}\" at the active site. Available: {available}, requested: {requested}"
                ),
                details: Some(json!({
                    "productName": product_name,
                    "available": available,
                    "requested": requested,
                })),
            },
            CreateSaleError::QuantityInvalid { product, quantity } => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "SALE_QUANTITY_INVALID",
                message: format!("Quantity {quantity} is invalid for product \"{product}\""),
                details: Some(json!({ "productName": product, "quantity": quantity })),
            },
            CreateSaleError::QuantityNotWhole { product, quantity } => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "SALE_QUANTITY_FRACTION_NOT_ALLOWED",
                message: format!(
                    "Product \"{product}\" does not allow fractional quantities ({quantity})"
                ),
                details: Some(json!({ "productName": product, "quantity": quantity })),
            },
            CreateSaleError::FractionPolicyMissing { product } => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "SALE_FRACTION_POLICY_INVALID",
                message: format!("Product \"{product}\" is missing fraction step or minimum"),
                details: Some(json!({ "productName": product })),
            },
            CreateSaleError::QuantityBelowMinimum {
                product,
                fraction_minimum,
                quantity,
            } => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "SALE_QUANTITY_BELOW_MINIMUM",
                message: format!(
                    "Quantity {quantity} is below minimum {fraction_minimum} for product \"{product}\""
                ),
                details: Some(json!({
                    "productName": product,
                    "fractionMinimum": fraction_minimum,
                    "quantity": quantity,
                })),
            },
            CreateSaleError::QuantityNotAligned {
                product,
                fraction_step,
                quantity,
            } => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "SALE_QUANTITY_STEP_INVALID",
                message: format!(
                    "Quantity {quantity} does not match step {fraction_step} for product \"{product}\""
                ),
                details: Some(json!({
                    "productName": product,
                    "fractionStep": fraction_step,
                    "quantity": quantity,
                })),
            },
            CreateSaleError::QuantityNonPositive => Self::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "SALE_QUANTITY_INVALID",
                message: "Normalized quantity must be greater than zero".to_string(),
                details: None,
            },
            CreateSaleError::InventoryValueChanged => Self::Sale {
                kind: ExternalSaleFailure::Conflict,
                error_code: "INVENTORY_VALUE_CHANGED",
                message: "Inventory valuation changed concurrently; retry the sale".to_string(),
                details: None,
            },
            _ => Self::Domain(ExternalOrderErrorKind::Conflict),
        }
    }
}

// ---------------------------------------------------------------------------
// Secret box (AES-256-GCM with AAD bound to tenant + connector)
// ---------------------------------------------------------------------------

pub fn is_valid_base64url_32_secret(value: &str) -> bool {
    if value.len() != 43
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return false;
    }
    match URL_SAFE_NO_PAD.decode(value) {
        Ok(bytes) => bytes.len() == 32 && URL_SAFE_NO_PAD.encode(&bytes) == value,
        Err(_) => false,
    }
}

fn decode_strict_base64url(value: &str, expected_len: usize) -> Result<Vec<u8>, ()> {
    let bytes = URL_SAFE_NO_PAD.decode(value).map_err(|_| ())?;
    if bytes.len() != expected_len || URL_SAFE_NO_PAD.encode(&bytes) != value {
        return Err(());
    }
    Ok(bytes)
}

fn derive_external_order_key(source: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(b"puntovivo:external-order:secret:v1\0");
    hasher.update(source.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

fn secret_aad(tenant_id: &str, connector_id: &str) -> Result<Vec<u8>, ExternalOrderErrorKind> {
    if tenant_id.is_empty() || connector_id.is_empty() {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    let val = json!([
        "puntovivo:external-order:secret:v1",
        tenant_id,
        connector_id
    ]);
    Ok(serde_json::to_vec(&val).expect("aad json"))
}

pub fn seal_external_order_secret(
    master_source: &str,
    secret: &str,
    tenant_id: &str,
    connector_id: &str,
) -> Result<String, ExternalOrderErrorKind> {
    if !is_valid_base64url_32_secret(secret) {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    let key = derive_external_order_key(master_source);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| ExternalOrderErrorKind::Key)?;
    let aad = secret_aad(tenant_id, connector_id)?;
    let mut iv = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let mut ciphertext = cipher
        .encrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: secret.as_bytes(),
                aad: &aad,
            },
        )
        .map_err(|_| ExternalOrderErrorKind::Key)?;
    let tag_start = ciphertext.len().saturating_sub(16);
    let tag = ciphertext.split_off(tag_start);
    Ok(format!(
        "v1.{}.{}.{}",
        URL_SAFE_NO_PAD.encode(iv),
        URL_SAFE_NO_PAD.encode(tag),
        URL_SAFE_NO_PAD.encode(ciphertext),
    ))
}

pub fn open_external_order_secret(
    master_source: &str,
    sealed: &str,
    tenant_id: &str,
    connector_id: &str,
) -> Result<String, ExternalOrderErrorKind> {
    let parts: Vec<&str> = sealed.split('.').collect();
    if parts.len() != 4 || parts[0] != "v1" {
        return Err(ExternalOrderErrorKind::Auth);
    }
    let iv = decode_strict_base64url(parts[1], 12).map_err(|_| ExternalOrderErrorKind::Auth)?;
    let tag = decode_strict_base64url(parts[2], 16).map_err(|_| ExternalOrderErrorKind::Auth)?;
    let mut encrypted =
        decode_strict_base64url(parts[3], 43).map_err(|_| ExternalOrderErrorKind::Auth)?;
    encrypted.extend_from_slice(&tag);
    let aad = secret_aad(tenant_id, connector_id).map_err(|_| ExternalOrderErrorKind::Auth)?;
    let key = derive_external_order_key(master_source);
    let cipher = Aes256Gcm::new_from_slice(&key).map_err(|_| ExternalOrderErrorKind::Auth)?;
    let plain = cipher
        .decrypt(
            Nonce::from_slice(&iv),
            Payload {
                msg: encrypted.as_slice(),
                aad: &aad,
            },
        )
        .map_err(|_| ExternalOrderErrorKind::Auth)?;
    let secret = String::from_utf8(plain).map_err(|_| ExternalOrderErrorKind::Auth)?;
    if !is_valid_base64url_32_secret(&secret) {
        return Err(ExternalOrderErrorKind::Auth);
    }
    Ok(secret)
}

// ---------------------------------------------------------------------------
// Envelope signature (HMAC-SHA256)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SignedEnvelopeInput {
    pub connector_id: String,
    pub timestamp: i64,
    pub nonce: String,
    pub body: String,
    pub signature: String,
}

fn is_valid_token_chars(value: &str, min_len: usize, max_len: usize) -> bool {
    (min_len..=max_len).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn envelope_digest(
    secret: &str,
    connector_id: &str,
    timestamp: i64,
    nonce: &str,
    body: &str,
) -> [u8; 32] {
    let mut mac =
        <HmacSha256 as Mac>::new_from_slice(secret.as_bytes()).expect("HMAC accepts any key");
    mac.update(b"puntovivo:external-order:v1\n");
    mac.update(connector_id.as_bytes());
    mac.update(b"\n");
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b"\n");
    mac.update(nonce.as_bytes());
    mac.update(b"\n");
    mac.update(body.as_bytes());
    let mut out = [0u8; 32];
    out.copy_from_slice(&mac.finalize().into_bytes());
    out
}

pub fn sign_external_order_envelope(
    secret: &str,
    connector_id: &str,
    timestamp: i64,
    nonce: &str,
    body: &str,
) -> Result<String, ExternalOrderErrorKind> {
    if !is_valid_token_chars(connector_id, 1, 128)
        || !is_valid_token_chars(nonce, 16, 128)
        || timestamp < 0
        || body.len() > EXTERNAL_ORDER_MAX_BODY_BYTES
    {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    let digest = envelope_digest(secret, connector_id, timestamp, nonce, body);
    Ok(format!("v1={}", hex::encode(digest)))
}

pub fn verify_external_order_envelope(
    secret: &str,
    input: &SignedEnvelopeInput,
    now_ms: i64,
) -> bool {
    if !is_valid_token_chars(&input.connector_id, 1, 128)
        || !is_valid_token_chars(&input.nonce, 16, 128)
        || input.timestamp < 0
        || input.body.len() > EXTERNAL_ORDER_MAX_BODY_BYTES
        || (now_ms - input.timestamp).abs() > EXTERNAL_ORDER_SIGNATURE_WINDOW_MS
    {
        return false;
    }
    let Some(hex_part) = input.signature.strip_prefix("v1=") else {
        return false;
    };
    if hex_part.len() != 64
        || !hex_part
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return false;
    }
    let Ok(provided) = hex::decode(hex_part) else {
        return false;
    };
    let expected = envelope_digest(
        secret,
        &input.connector_id,
        input.timestamp,
        &input.nonce,
        &input.body,
    );
    provided.len() == expected.len() && bool::from(expected.ct_eq(&provided))
}

// ---------------------------------------------------------------------------
// Contract schemas & DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExternalOrderSnapshotItem {
    pub product_code: String,
    pub quantity: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ExternalOrderSnapshot {
    pub customer_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    pub currency_code: String,
    pub quoted_total: f64,
    pub items: Vec<ExternalOrderSnapshotItem>,
}

#[derive(Debug, Clone)]
pub enum ExternalOrderEventKind {
    Created(ExternalOrderSnapshot),
    Cancelled { reason: String },
}

#[derive(Debug, Clone)]
pub struct ExternalOrderEvent {
    pub event_id: String,
    pub order_id: String,
    pub kind: ExternalOrderEventKind,
}

fn is_valid_external_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn is_valid_currency_code(value: &str) -> bool {
    value.len() == 3 && value.bytes().all(|b| b.is_ascii_uppercase())
}

fn validate_snapshot(raw: Value) -> Result<ExternalOrderSnapshot, ExternalOrderErrorKind> {
    let mut parsed: ExternalOrderSnapshot =
        serde_json::from_value(raw).map_err(|_| ExternalOrderErrorKind::Invalid)?;
    parsed.customer_name = parsed.customer_name.trim().to_string();
    let cname_len = js_string_len(&parsed.customer_name);
    if !(1..=160).contains(&cname_len) {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    if let Some(ref p) = parsed.phone {
        let trimmed = p.trim().to_string();
        if js_string_len(&trimmed) > 40 {
            return Err(ExternalOrderErrorKind::Invalid);
        }
        parsed.phone = Some(trimmed);
    }
    parsed.address = parsed.address.trim().to_string();
    let addr_len = js_string_len(&parsed.address);
    if !(1..=500).contains(&addr_len) {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    if let Some(ref n) = parsed.notes {
        let trimmed = n.trim().to_string();
        if js_string_len(&trimmed) > 500 {
            return Err(ExternalOrderErrorKind::Invalid);
        }
        parsed.notes = Some(trimmed);
    }
    if !is_valid_currency_code(&parsed.currency_code) {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    if !parsed.quoted_total.is_finite()
        || parsed.quoted_total < 0.0
        || parsed.quoted_total > 1_000_000_000.0
        || (parsed.quoted_total * 100.0 - (parsed.quoted_total * 100.0).round()).abs() >= 0.00001
    {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    if !(1..=100).contains(&parsed.items.len()) {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    for item in &mut parsed.items {
        item.product_code = item.product_code.trim().to_string();
        let code_len = js_string_len(&item.product_code);
        if !(1..=128).contains(&code_len) {
            return Err(ExternalOrderErrorKind::Invalid);
        }
        if !item.quantity.is_finite()
            || item.quantity <= 0.0
            || item.quantity > 1_000_000.0
            || (item.quantity * 1000.0 - (item.quantity * 1000.0).round()).abs() >= 0.00001
        {
            return Err(ExternalOrderErrorKind::Invalid);
        }
    }
    Ok(parsed)
}

pub fn parse_external_order_event(
    body: &str,
) -> Result<ExternalOrderEvent, ExternalOrderErrorKind> {
    let val: Value = serde_json::from_str(body).map_err(|_| ExternalOrderErrorKind::Invalid)?;
    let obj = val.as_object().ok_or(ExternalOrderErrorKind::Invalid)?;
    let schema_version = obj
        .get("schemaVersion")
        .and_then(Value::as_i64)
        .ok_or(ExternalOrderErrorKind::Invalid)?;
    if schema_version != 1 {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    let event_id = obj
        .get("eventId")
        .and_then(Value::as_str)
        .ok_or(ExternalOrderErrorKind::Invalid)?;
    let order_id = obj
        .get("orderId")
        .and_then(Value::as_str)
        .ok_or(ExternalOrderErrorKind::Invalid)?;
    if !is_valid_external_id(event_id) || !is_valid_external_id(order_id) {
        return Err(ExternalOrderErrorKind::Invalid);
    }
    let kind = obj
        .get("kind")
        .and_then(Value::as_str)
        .ok_or(ExternalOrderErrorKind::Invalid)?;
    match kind {
        "order.created" => {
            // Strict keys: schemaVersion, eventId, orderId, kind, order
            if obj.len() != 5 || !obj.contains_key("order") {
                return Err(ExternalOrderErrorKind::Invalid);
            }
            let snapshot = validate_snapshot(obj.get("order").cloned().unwrap_or(Value::Null))?;
            Ok(ExternalOrderEvent {
                event_id: event_id.to_string(),
                order_id: order_id.to_string(),
                kind: ExternalOrderEventKind::Created(snapshot),
            })
        }
        "order.cancelled" => {
            // Strict keys: schemaVersion, eventId, orderId, kind, reason
            if obj.len() != 5 || !obj.contains_key("reason") {
                return Err(ExternalOrderErrorKind::Invalid);
            }
            let reason = obj
                .get("reason")
                .and_then(Value::as_str)
                .map(str::trim)
                .ok_or(ExternalOrderErrorKind::Invalid)?;
            let rlen = js_string_len(reason);
            if !(1..=500).contains(&rlen) {
                return Err(ExternalOrderErrorKind::Invalid);
            }
            Ok(ExternalOrderEvent {
                event_id: event_id.to_string(),
                order_id: order_id.to_string(),
                kind: ExternalOrderEventKind::Cancelled {
                    reason: reason.to_string(),
                },
            })
        }
        _ => Err(ExternalOrderErrorKind::Invalid),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalConnectorProjection {
    pub id: String,
    pub site_id: String,
    pub name: String,
    pub adapter: String,
    pub enabled: bool,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
struct FullConnectorRow {
    id: String,
    tenant_id: String,
    site_id: String,
    name: String,
    adapter: String,
    sealed_secret: String,
    enabled: bool,
    version: i64,
    created_at: String,
    updated_at: String,
}

impl FullConnectorRow {
    fn project(self) -> ExternalConnectorProjection {
        ExternalConnectorProjection {
            id: self.id,
            site_id: self.site_id,
            name: self.name,
            adapter: self.adapter,
            enabled: self.enabled,
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalOrderRowDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub connector_id: String,
    pub external_id: String,
    pub status: String,
    pub snapshot: Option<Value>,
    pub create_hash: Option<String>,
    pub sale_id: Option<String>,
    pub reason: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalOrderEventRowDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub order_id: String,
    pub version: i64,
    pub from_status: Option<String>,
    pub to_status: String,
    pub source: String,
    pub actor_id: Option<String>,
    pub source_event_id: Option<String>,
    pub operation_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalOrderSaleSummaryDto {
    pub id: String,
    pub sale_number: String,
    pub status: String,
    pub payment_status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalOrderDetailDto {
    #[serde(flatten)]
    pub order: ExternalOrderRowDto,
    pub events: Vec<ExternalOrderEventRowDto>,
    pub sale: Option<ExternalOrderSaleSummaryDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalOrderListDto {
    pub rows: Vec<ExternalOrderRowDto>,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiveExternalOrderResultDto {
    pub event_id: String,
    pub order_id: String,
    pub status: String,
    pub version: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalOrderQuoteItemDto {
    pub product_id: String,
    pub unit_id: String,
    pub unit_price: f64,
    pub quantity: f64,
    pub discount: f64,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalOrderQuoteDto {
    pub id: String,
    pub expected_version: i64,
    pub catalog_hash: String,
    pub line_hash: String,
    pub fingerprint: String,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub total: f64,
    pub currency_code: String,
    pub quoted_total: f64,
    pub amount_differs: bool,
    pub items: Vec<ExternalOrderQuoteItemDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseExternalOrderResultDto {
    pub id: String,
    pub version: i64,
    pub status: String,
}

// ---------------------------------------------------------------------------
// Invariants & row readers
// ---------------------------------------------------------------------------

pub fn assert_external_order_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), ExternalOrderError> {
    let tenant: Option<Option<i64>> = conn
        .query_row(
            "SELECT is_active FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let site: Option<String> = conn
        .query_row(
            "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, site_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(is_active) = tenant else {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Missing));
    };
    if is_active != Some(1)
        || site.is_none()
        || !is_module_active_for_tenant(conn, tenant_id, "delivery")?
    {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Missing));
    }
    Ok(())
}

fn map_connector_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<FullConnectorRow> {
    Ok(FullConnectorRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        name: r.get(3)?,
        adapter: r.get(4)?,
        sealed_secret: r.get(5)?,
        enabled: r.get::<_, i64>(6)? != 0,
        version: r.get(7)?,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

fn map_order_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ExternalOrderRowDto> {
    let raw_snapshot: Option<String> = r.get(6)?;
    let snapshot = raw_snapshot
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    Ok(ExternalOrderRowDto {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        connector_id: r.get(3)?,
        external_id: r.get(4)?,
        status: r.get(5)?,
        snapshot,
        create_hash: r.get(7)?,
        sale_id: r.get(8)?,
        reason: r.get(9)?,
        version: r.get(10)?,
        created_at: r.get(11)?,
        updated_at: r.get(12)?,
    })
}

fn require_external_order(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<ExternalOrderRowDto, ExternalOrderError> {
    assert_external_order_site(conn, tenant_id, site_id)?;
    conn.query_row(
        "SELECT id, tenant_id, site_id, connector_id, external_id, status, snapshot,
                create_hash, sale_id, reason, version, created_at, updated_at
         FROM external_orders
         WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
         LIMIT 1",
        params![tenant_id, site_id, id],
        map_order_row,
    )
    .optional()?
    .ok_or(ExternalOrderError::Domain(ExternalOrderErrorKind::Missing))
}

// ---------------------------------------------------------------------------
// Connector queries & commands
// ---------------------------------------------------------------------------

pub fn list_external_connectors(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<ExternalConnectorProjection>, ExternalOrderError> {
    assert_external_order_site(conn, tenant_id, site_id)?;
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, site_id, name, adapter, sealed_secret, enabled, version, created_at, updated_at
         FROM external_order_connectors
         WHERE tenant_id = ?1 AND site_id = ?2
         ORDER BY id ASC
         LIMIT 100",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id], map_connector_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows.into_iter().map(FullConnectorRow::project).collect())
}

#[allow(clippy::too_many_arguments)]
pub fn create_external_connector_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    operation_id: &str,
    name: &str,
    adapter: &str,
    secret: &str,
    master_key: &str,
    idempotency: &TxIdempotencyGuard<'_>,
    anchor: Option<&AuditAnchorKey>,
) -> Result<ExternalConnectorProjection, ExternalOrderError> {
    let id = nanoid_21();
    let sealed_secret = seal_external_order_secret(master_key, secret, tenant_id, &id)?;
    let now = now_iso_utc();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_external_order_site(&tx, tenant_id, site_id)?;
    let configured: i64 = tx.query_row(
        "SELECT COUNT(*) FROM external_order_connectors WHERE tenant_id = ?1 AND site_id = ?2",
        params![tenant_id, site_id],
        |r| r.get(0),
    )?;
    if configured >= 100 {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Invalid));
    }
    tx.execute(
        "INSERT INTO external_order_connectors (
            id, tenant_id, site_id, name, adapter, sealed_secret, enabled, version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, 1, ?7, ?7)",
        params![id, tenant_id, site_id, name, adapter, sealed_secret, now],
    )?;
    let row = tx.query_row(
        "SELECT id, tenant_id, site_id, name, adapter, sealed_secret, enabled, version, created_at, updated_at
         FROM external_order_connectors
         WHERE tenant_id = ?1 AND id = ?2
         LIMIT 1",
        params![tenant_id, id],
        map_connector_row,
    )?;
    let after_audit = json!({
        "id": row.id,
        "siteId": row.site_id,
        "adapter": row.adapter,
        "enabled": row.enabled,
        "version": row.version,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "external_order.connector",
            resource_type: "external_order_connector",
            resource_id: &row.id,
            before: None,
            after: Some(&after_audit),
            metadata: None,
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;
    let result = row.project();
    let result_val = serde_json::to_value(&result).expect("connector json");
    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idempotency.device_id,
        idempotency_key: idempotency.idempotency_key,
        operation_kind: idempotency.operation_kind,
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &idempotency.identity,
        idempotency.reservation_id,
        idempotency.request_hash,
        &result_val,
    )?;
    tx.commit()?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn update_external_connector_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
    actor_id: &str,
    operation_id: &str,
    expected_version: i64,
    enabled: bool,
    secret: Option<&str>,
    master_key: Option<&str>,
    idempotency: &TxIdempotencyGuard<'_>,
    anchor: Option<&AuditAnchorKey>,
) -> Result<ExternalConnectorProjection, ExternalOrderError> {
    let sealed_secret = match secret {
        Some(raw) => {
            let Some(key) = master_key else {
                return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Key));
            };
            Some(seal_external_order_secret(key, raw, tenant_id, id)?)
        }
        None => None,
    };
    let now = now_iso_utc();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_external_order_site(&tx, tenant_id, site_id)?;
    let before = tx
        .query_row(
            "SELECT id, tenant_id, site_id, name, adapter, sealed_secret, enabled, version, created_at, updated_at
             FROM external_order_connectors
             WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
             LIMIT 1",
            params![tenant_id, site_id, id],
            map_connector_row,
        )
        .optional()?
        .ok_or(ExternalOrderError::Domain(ExternalOrderErrorKind::Missing))?;
    if before.version != expected_version {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }
    let next_version = before.version + 1;
    let changes = if let Some(ref sealed) = sealed_secret {
        tx.execute(
            "UPDATE external_order_connectors
             SET enabled = ?1, sealed_secret = ?2, version = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND site_id = ?6 AND id = ?7 AND version = ?8",
            params![
                i64::from(enabled),
                sealed,
                next_version,
                now,
                tenant_id,
                site_id,
                id,
                before.version
            ],
        )?
    } else {
        tx.execute(
            "UPDATE external_order_connectors
             SET enabled = ?1, version = ?2, updated_at = ?3
             WHERE tenant_id = ?4 AND site_id = ?5 AND id = ?6 AND version = ?7",
            params![
                i64::from(enabled),
                next_version,
                now,
                tenant_id,
                site_id,
                id,
                before.version
            ],
        )?
    };
    if changes != 1 {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }
    let row = tx.query_row(
        "SELECT id, tenant_id, site_id, name, adapter, sealed_secret, enabled, version, created_at, updated_at
         FROM external_order_connectors
         WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
         LIMIT 1",
        params![tenant_id, site_id, id],
        map_connector_row,
    )?;
    let before_audit = json!({ "version": before.version, "enabled": before.enabled });
    let after_audit = json!({
        "id": row.id,
        "siteId": row.site_id,
        "adapter": row.adapter,
        "enabled": row.enabled,
        "version": row.version,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "external_order.connector",
            resource_type: "external_order_connector",
            resource_id: &row.id,
            before: Some(&before_audit),
            after: Some(&after_audit),
            metadata: None,
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;
    let result = row.project();
    let result_val = serde_json::to_value(&result).expect("connector json");
    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idempotency.device_id,
        idempotency_key: idempotency.idempotency_key,
        operation_kind: idempotency.operation_kind,
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &idempotency.identity,
        idempotency.reservation_id,
        idempotency.request_hash,
        &result_val,
    )?;
    tx.commit()?;
    Ok(result)
}

// ---------------------------------------------------------------------------
// Order listing & detail
// ---------------------------------------------------------------------------

pub fn list_external_orders(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    status: Option<&str>,
    limit: i64,
    cursor: Option<(&str, &str)>,
) -> Result<ExternalOrderListDto, ExternalOrderError> {
    assert_external_order_site(conn, tenant_id, site_id)?;
    let fetch_limit = limit + 1;
    let rows = match (status, cursor) {
        (None, None) => {
            let mut stmt = conn.prepare(
                "SELECT id, tenant_id, site_id, connector_id, external_id, status, snapshot,
                        create_hash, sale_id, reason, version, created_at, updated_at
                 FROM external_orders
                 WHERE tenant_id = ?1 AND site_id = ?2
                 ORDER BY created_at ASC, id ASC
                 LIMIT ?3",
            )?;
            stmt.query_map(params![tenant_id, site_id, fetch_limit], map_order_row)?
                .collect::<Result<Vec<_>, _>>()?
        }
        (Some(st), None) => {
            let mut stmt = conn.prepare(
                "SELECT id, tenant_id, site_id, connector_id, external_id, status, snapshot,
                        create_hash, sale_id, reason, version, created_at, updated_at
                 FROM external_orders
                 WHERE tenant_id = ?1 AND site_id = ?2 AND status = ?3
                 ORDER BY created_at ASC, id ASC
                 LIMIT ?4",
            )?;
            stmt.query_map(params![tenant_id, site_id, st, fetch_limit], map_order_row)?
                .collect::<Result<Vec<_>, _>>()?
        }
        (None, Some((cur_at, cur_id))) => {
            let mut stmt = conn.prepare(
                "SELECT id, tenant_id, site_id, connector_id, external_id, status, snapshot,
                        create_hash, sale_id, reason, version, created_at, updated_at
                 FROM external_orders
                 WHERE tenant_id = ?1 AND site_id = ?2
                   AND (created_at > ?3 OR (created_at = ?3 AND id > ?4))
                 ORDER BY created_at ASC, id ASC
                 LIMIT ?5",
            )?;
            stmt.query_map(
                params![tenant_id, site_id, cur_at, cur_id, fetch_limit],
                map_order_row,
            )?
            .collect::<Result<Vec<_>, _>>()?
        }
        (Some(st), Some((cur_at, cur_id))) => {
            let mut stmt = conn.prepare(
                "SELECT id, tenant_id, site_id, connector_id, external_id, status, snapshot,
                        create_hash, sale_id, reason, version, created_at, updated_at
                 FROM external_orders
                 WHERE tenant_id = ?1 AND site_id = ?2 AND status = ?3
                   AND (created_at > ?4 OR (created_at = ?4 AND id > ?5))
                 ORDER BY created_at ASC, id ASC
                 LIMIT ?6",
            )?;
            stmt.query_map(
                params![tenant_id, site_id, st, cur_at, cur_id, fetch_limit],
                map_order_row,
            )?
            .collect::<Result<Vec<_>, _>>()?
        }
    };
    let limit_usize = limit.max(0) as usize;
    let has_more = rows.len() > limit_usize;
    let trimmed = rows.into_iter().take(limit_usize).collect();
    Ok(ExternalOrderListDto {
        rows: trimmed,
        has_more,
    })
}

pub fn get_external_order(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<ExternalOrderDetailDto, ExternalOrderError> {
    let order = require_external_order(conn, tenant_id, site_id, id)?;
    let mut ev_stmt = conn.prepare(
        "SELECT id, tenant_id, site_id, order_id, version, from_status, to_status,
                source, actor_id, source_event_id, operation_id, created_at
         FROM external_order_events
         WHERE tenant_id = ?1 AND site_id = ?2 AND order_id = ?3
         ORDER BY version DESC
         LIMIT 100",
    )?;
    let events = ev_stmt
        .query_map(params![tenant_id, site_id, order.id], |r| {
            Ok(ExternalOrderEventRowDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                order_id: r.get(3)?,
                version: r.get(4)?,
                from_status: r.get(5)?,
                to_status: r.get(6)?,
                source: r.get(7)?,
                actor_id: r.get(8)?,
                source_event_id: r.get(9)?,
                operation_id: r.get(10)?,
                created_at: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let sale = match order.sale_id.as_deref() {
        Some(sid) => conn
            .query_row(
                "SELECT id, sale_number, status, payment_status
                 FROM sales
                 WHERE tenant_id = ?1 AND id = ?2
                 LIMIT 1",
                params![tenant_id, sid],
                |r| {
                    Ok(ExternalOrderSaleSummaryDto {
                        id: r.get(0)?,
                        sale_number: r.get(1)?,
                        status: r.get(2)?,
                        payment_status: r.get(3)?,
                    })
                },
            )
            .optional()?,
        None => None,
    };
    Ok(ExternalOrderDetailDto {
        order,
        events,
        sale,
    })
}

// ---------------------------------------------------------------------------
// Signed ingress (`externalOrders.receive`)
// ---------------------------------------------------------------------------

fn record_connector_transition(
    tx: &Transaction<'_>,
    connector: &FullConnectorRow,
    event_id: &str,
    row: &ExternalOrderRowDto,
    before: Option<&ExternalOrderRowDto>,
    now: &str,
) -> Result<(), ExternalOrderError> {
    tx.execute(
        "INSERT INTO external_order_events (
            id, tenant_id, site_id, order_id, version, from_status, to_status,
            source, actor_id, source_event_id, operation_id, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'connector', NULL, ?8, NULL, ?9)",
        params![
            nanoid_21(),
            connector.tenant_id,
            connector.site_id,
            row.id,
            row.version,
            before.map(|b| b.status.as_str()),
            row.status,
            event_id,
            now
        ],
    )?;
    let sync_data = normalize_js_json(&json!({
        "id": row.id,
        "siteId": row.site_id,
        "connectorId": row.connector_id,
        "status": row.status,
        "version": row.version,
    }));
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id: &connector.tenant_id,
            entity_type: "external_orders",
            entity_id: &row.id,
            operation: if before.is_some() { "update" } else { "create" },
            data: &sync_data,
            operation_id: None,
            device_id: None,
            idempotency_key: None,
        },
    )?;
    Ok(())
}

fn apply_connector_event(
    tx: &Transaction<'_>,
    connector: &FullConnectorRow,
    event: &ExternalOrderEvent,
) -> Result<ExternalOrderRowDto, ExternalOrderError> {
    let before = tx
        .query_row(
            "SELECT id, tenant_id, site_id, connector_id, external_id, status, snapshot,
                    create_hash, sale_id, reason, version, created_at, updated_at
             FROM external_orders
             WHERE tenant_id = ?1 AND connector_id = ?2 AND external_id = ?3
             LIMIT 1",
            params![connector.tenant_id, connector.id, event.order_id],
            map_order_row,
        )
        .optional()?;
    let (create_hash, snapshot_json) = match &event.kind {
        ExternalOrderEventKind::Created(snap) => {
            let val = serde_json::to_value(snap).expect("snapshot json");
            let normalized = normalize_js_json(&val);
            let mut canonical = String::new();
            serialize_js_canonical_json(&normalized, &mut canonical);
            (Some(sha256_hex(&canonical)), Some(canonical))
        }
        ExternalOrderEventKind::Cancelled { .. } => (None, None),
    };
    let now = now_iso_utc();

    if let Some(prev) = before {
        match &event.kind {
            ExternalOrderEventKind::Created(_) => {
                if prev.create_hash.is_some() && prev.create_hash != create_hash {
                    return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
                }
                return Ok(prev);
            }
            ExternalOrderEventKind::Cancelled { reason } => {
                if prev.status != "received" && prev.status != "accepted" {
                    return Ok(prev);
                }
                let next_status = if prev.status == "accepted" {
                    "cancel_requested"
                } else {
                    "cancelled"
                };
                let next_version = prev.version + 1;
                let changes = tx.execute(
                    "UPDATE external_orders
                     SET status = ?1, reason = ?2, version = ?3, updated_at = ?4
                     WHERE tenant_id = ?5 AND connector_id = ?6 AND external_id = ?7 AND version = ?8",
                    params![
                        next_status,
                        reason,
                        next_version,
                        now,
                        connector.tenant_id,
                        connector.id,
                        event.order_id,
                        prev.version
                    ],
                )?;
                if changes != 1 {
                    return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
                }
                let updated = tx.query_row(
                    "SELECT id, tenant_id, site_id, connector_id, external_id, status, snapshot,
                            create_hash, sale_id, reason, version, created_at, updated_at
                     FROM external_orders
                     WHERE tenant_id = ?1 AND id = ?2
                     LIMIT 1",
                    params![connector.tenant_id, prev.id],
                    map_order_row,
                )?;
                record_connector_transition(
                    tx,
                    connector,
                    &event.event_id,
                    &updated,
                    Some(&prev),
                    &now,
                )?;
                return Ok(updated);
            }
        }
    }

    let id = nanoid_21();
    let (status, reason) = match &event.kind {
        ExternalOrderEventKind::Created(_) => ("received", None),
        ExternalOrderEventKind::Cancelled { reason } => ("cancelled", Some(reason.as_str())),
    };
    tx.execute(
        "INSERT INTO external_orders (
            id, tenant_id, site_id, connector_id, external_id, status, snapshot,
            create_hash, sale_id, reason, version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, 1, ?10, ?10)",
        params![
            id,
            connector.tenant_id,
            connector.site_id,
            connector.id,
            event.order_id,
            status,
            snapshot_json,
            create_hash,
            reason,
            now
        ],
    )?;
    let row = tx.query_row(
        "SELECT id, tenant_id, site_id, connector_id, external_id, status, snapshot,
                create_hash, sale_id, reason, version, created_at, updated_at
         FROM external_orders
         WHERE tenant_id = ?1 AND id = ?2
         LIMIT 1",
        params![connector.tenant_id, id],
        map_order_row,
    )?;
    record_connector_transition(tx, connector, &event.event_id, &row, None, &now)?;
    Ok(row)
}

pub fn receive_external_order_tx(
    conn: &mut Connection,
    master_key: Option<&str>,
    input: &SignedEnvelopeInput,
    now_ms: i64,
) -> Result<ReceiveExternalOrderResultDto, ExternalOrderError> {
    let connector = conn
        .query_row(
            "SELECT id, tenant_id, site_id, name, adapter, sealed_secret, enabled, version, created_at, updated_at
             FROM external_order_connectors
             WHERE id = ?1
             LIMIT 1",
            params![input.connector_id],
            map_connector_row,
        )
        .optional()?
        .ok_or(ExternalOrderError::Domain(ExternalOrderErrorKind::Auth))?;
    if !connector.enabled || connector.adapter != "sandbox_v1" {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Auth));
    }
    let Some(key) = master_key else {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Auth));
    };
    let secret = open_external_order_secret(
        key,
        &connector.sealed_secret,
        &connector.tenant_id,
        &connector.id,
    )?;
    if !verify_external_order_envelope(&secret, input, now_ms) {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Auth));
    }

    let event = parse_external_order_event(&input.body)?;
    let payload_hash = sha256_hex(&input.body);
    let envelope_hash = sha256_js_json(&json!([input.timestamp, input.signature, payload_hash]));

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let writer_now_ms = crate::now_epoch_ms();
    let current = tx
        .query_row(
            "SELECT enabled, version FROM external_order_connectors
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![connector.tenant_id, connector.id],
            |r| Ok((r.get::<_, i64>(0)? != 0, r.get::<_, i64>(1)?)),
        )
        .optional()?;
    let Some((cur_enabled, cur_version)) = current else {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Auth));
    };
    if !cur_enabled
        || cur_version != connector.version
        || (writer_now_ms - input.timestamp).abs() > EXTERNAL_ORDER_SIGNATURE_WINDOW_MS
    {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Auth));
    }

    assert_external_order_site(&tx, &connector.tenant_id, &connector.site_id)?;

    tx.execute(
        "DELETE FROM external_order_nonces
         WHERE tenant_id = ?1 AND connector_id = ?2 AND expires_at < ?3",
        params![connector.tenant_id, connector.id, writer_now_ms],
    )?;

    let existing_nonce: Option<(String, String)> = tx
        .query_row(
            "SELECT envelope_hash, receipt_id FROM external_order_nonces
             WHERE tenant_id = ?1 AND connector_id = ?2 AND nonce = ?3
             LIMIT 1",
            params![connector.tenant_id, connector.id, input.nonce],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    if let Some((ref stored_env_hash, _)) = existing_nonce
        && stored_env_hash != &envelope_hash
    {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }

    let existing_receipt: Option<(String, String, String, i64)> = tx
        .query_row(
            "SELECT id, payload_hash, result_status, result_version
             FROM external_order_receipts
             WHERE tenant_id = ?1 AND connector_id = ?2 AND event_id = ?3
             LIMIT 1",
            params![connector.tenant_id, connector.id, event.event_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    if let Some((_, ref stored_payload_hash, _, _)) = existing_receipt
        && stored_payload_hash != &payload_hash
    {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }
    if let Some((_, ref nonce_receipt_id)) = existing_nonce {
        match &existing_receipt {
            Some((rec_id, _, _, _)) if rec_id == nonce_receipt_id => {}
            _ => return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict)),
        }
    }

    let (receipt_id, result_status, result_version) = match existing_receipt {
        Some((id, _, st, ver)) => (id, st, ver),
        None => {
            let order = apply_connector_event(&tx, &connector, &event)?;
            let rec_id = nanoid_21();
            let now = now_iso_utc();
            let kind_str = match event.kind {
                ExternalOrderEventKind::Created(_) => "order.created",
                ExternalOrderEventKind::Cancelled { .. } => "order.cancelled",
            };
            tx.execute(
                "INSERT INTO external_order_receipts (
                    id, tenant_id, connector_id, order_id, event_id, payload_hash,
                    kind, result_status, result_version, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                params![
                    rec_id,
                    connector.tenant_id,
                    connector.id,
                    order.id,
                    event.event_id,
                    payload_hash,
                    kind_str,
                    order.status,
                    order.version,
                    now
                ],
            )?;
            (rec_id, order.status, order.version)
        }
    };

    if existing_nonce.is_none() {
        tx.execute(
            "INSERT INTO external_order_nonces (
                id, tenant_id, connector_id, nonce, envelope_hash, receipt_id, expires_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                nanoid_21(),
                connector.tenant_id,
                connector.id,
                input.nonce,
                envelope_hash,
                receipt_id,
                input.timestamp + EXTERNAL_ORDER_SIGNATURE_WINDOW_MS
            ],
        )?;
    }

    tx.commit()?;
    Ok(ReceiveExternalOrderResultDto {
        event_id: event.event_id,
        order_id: event.order_id,
        status: result_status,
        version: result_version,
    })
}

// ---------------------------------------------------------------------------
// Local catalog quoting & acceptance
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct CatalogItemSpec {
    product_id: String,
    unit_id: String,
    unit_price: f64,
    quantity: f64,
    discount: f64,
}

#[derive(Debug, Clone)]
struct ResolvedTaxComp {
    product_id: Option<String>,
    component_key: String,
    vat_rate_id: Option<String>,
    tax_kind: String,
    tax_rate: f64,
    taxable_amount: f64,
    tax_amount: f64,
    position: i64,
}

#[derive(Debug, Clone)]
struct ResolvedExternalLine {
    id: String,
    product_id: String,
    product_name: String,
    product_sku: String,
    unit_id: String,
    unit_equivalence: f64,
    unit_standard_code: Option<String>,
    quantity: f64,
    normalized_quantity: f64,
    unit_price: f64,
    cat_price1: f64,
    cat_price2: f64,
    cat_price3: f64,
    discount: f64,
    tax_rate: f64,
    tax_kind: String,
    tax_amount: f64,
    cost_at_sale: f64,
    total: f64,
    tracks_stock: bool,
    tax_components: Vec<ResolvedTaxComp>,
}

struct ReadCatalogResult {
    snapshot: ExternalOrderSnapshot,
    items: Vec<CatalogItemSpec>,
    catalog_hash: String,
    currency_code: String,
    price_includes_tax: bool,
    country_code: String,
}

fn read_external_catalog(
    conn: &Connection,
    tenant_id: &str,
    row: &ExternalOrderRowDto,
) -> Result<ReadCatalogResult, ExternalOrderError> {
    let raw_snap = row
        .snapshot
        .clone()
        .ok_or(ExternalOrderError::Domain(ExternalOrderErrorKind::Invalid))?;
    let snapshot = validate_snapshot(raw_snap)?;

    let mut unique_codes: Vec<String> = Vec::new();
    let mut seen_codes: HashSet<String> = HashSet::new();
    for item in &snapshot.items {
        if seen_codes.insert(item.product_code.clone()) {
            unique_codes.push(item.product_code.clone());
        }
    }

    let tenant_row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT default_currency_code, settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((Some(currency_code), settings_raw)) = tenant_row else {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Invalid));
    };
    if currency_code != snapshot.currency_code {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Invalid));
    }

    let settings: Value = settings_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));
    let price_includes_tax = settings
        .get("pricing")
        .and_then(|p| p.get("priceIncludesTax"))
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let codes_json = serde_json::to_string(&unique_codes).unwrap_or_else(|_| "[]".into());
    let mut prod_stmt = conn.prepare(
        "SELECT id, name, sku, version, is_active, vat_rate_id, tax_rate, tax_kind, price, cost, currency_code
         FROM products
         WHERE tenant_id = ?1 AND sku IN (SELECT value FROM json_each(?2))
         ORDER BY id ASC
         LIMIT ?3",
    )?;
    type CatalogRow = (
        String,
        String,
        String,
        i64,
        bool,
        Option<String>,
        f64,
        String,
        f64,
        f64,
        String,
    );
    let catalog_rows: Vec<CatalogRow> = prod_stmt
        .query_map(
            params![tenant_id, codes_json, (unique_codes.len() + 1) as i64],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, Option<i64>>(4)?.unwrap_or(1) != 0,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    if catalog_rows.len() != unique_codes.len()
        || catalog_rows.iter().any(|p| !p.4 || p.10 != currency_code)
    {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Invalid));
    }

    let product_ids: Vec<String> = catalog_rows.iter().map(|p| p.0.clone()).collect();
    let product_ids_json = serde_json::to_string(&product_ids).unwrap_or_else(|_| "[]".into());

    let mut uxp_stmt = conn.prepare(
        "SELECT uxp.product_id, uxp.unit_id, uxp.price, uxp.equivalence,
                u.is_active, u.name, u.abbreviation, u.standard_code
         FROM unit_x_product uxp
         INNER JOIN units u ON uxp.unit_id = u.id
         WHERE u.tenant_id = ?1 AND uxp.is_base = 1
           AND uxp.product_id IN (SELECT value FROM json_each(?2))
         ORDER BY uxp.product_id ASC, uxp.unit_id ASC
         LIMIT ?3",
    )?;
    type AssignmentRow = (
        String,
        String,
        f64,
        f64,
        bool,
        String,
        String,
        Option<String>,
    );
    let assignment_rows: Vec<AssignmentRow> = uxp_stmt
        .query_map(
            params![tenant_id, product_ids_json, (product_ids.len() + 1) as i64],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get::<_, Option<i64>>(4)?.unwrap_or(1) != 0,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                ))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    if assignment_rows.len() != product_ids.len()
        || assignment_rows
            .iter()
            .any(|u| !u.4 || u.3 != 1.0 || !u.2.is_finite() || u.2 < 0.0)
    {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Invalid));
    }

    let max_components = (product_ids.len() * 4) as i64;
    let mut comp_stmt = conn.prepare(
        "SELECT id, tenant_id, product_id, component_key, vat_rate_id, tax_kind, tax_rate, position, created_at, updated_at
         FROM product_tax_components
         WHERE tenant_id = ?1 AND product_id IN (SELECT value FROM json_each(?2))
         ORDER BY product_id ASC, position ASC
         LIMIT ?3",
    )?;
    let comp_rows: Vec<Value> = comp_stmt
        .query_map(
            params![tenant_id, product_ids_json, max_components + 1],
            |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "tenantId": r.get::<_, String>(1)?,
                    "productId": r.get::<_, String>(2)?,
                    "componentKey": r.get::<_, String>(3)?,
                    "vatRateId": r.get::<_, Option<String>>(4)?,
                    "taxKind": r.get::<_, String>(5)?,
                    "taxRate": r.get::<_, f64>(6)?,
                    "position": r.get::<_, i64>(7)?,
                    "createdAt": r.get::<_, String>(8)?,
                    "updatedAt": r.get::<_, String>(9)?,
                }))
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    if comp_rows.len() as i64 > max_components {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Invalid));
    }

    let mut rate_id_set: HashSet<String> = HashSet::new();
    for p in &catalog_rows {
        if let Some(ref vid) = p.5 {
            rate_id_set.insert(vid.clone());
        }
    }
    for c in &comp_rows {
        if let Some(vid) = c.get("vatRateId").and_then(Value::as_str) {
            rate_id_set.insert(vid.to_string());
        }
    }
    let rate_rows: Vec<Value> = if rate_id_set.is_empty() {
        Vec::new()
    } else {
        let rate_ids: Vec<String> = rate_id_set.into_iter().collect();
        let rate_ids_json = serde_json::to_string(&rate_ids).unwrap_or_else(|_| "[]".into());
        let mut r_stmt = conn.prepare(
            "SELECT id, tenant_id, name, rate, kind, is_active, created_at, updated_at
             FROM vat_rates
             WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))
             ORDER BY id ASC
             LIMIT ?3",
        )?;
        r_stmt
            .query_map(
                params![tenant_id, rate_ids_json, rate_ids.len() as i64],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, String>(0)?,
                        "tenantId": r.get::<_, String>(1)?,
                        "name": r.get::<_, String>(2)?,
                        "rate": r.get::<_, f64>(3)?,
                        "kind": r.get::<_, String>(4)?,
                        "isActive": r.get::<_, Option<i64>>(5)?.unwrap_or(1) != 0,
                        "createdAt": r.get::<_, String>(6)?,
                        "updatedAt": r.get::<_, String>(7)?,
                    }))
                },
            )?
            .collect::<Result<Vec<_>, _>>()?
    };

    let mut items = Vec::with_capacity(snapshot.items.len());
    for snap_item in &snapshot.items {
        let Some(prod) = catalog_rows.iter().find(|p| p.2 == snap_item.product_code) else {
            return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Invalid));
        };
        let matching_units: Vec<_> = assignment_rows.iter().filter(|u| u.0 == prod.0).collect();
        if matching_units.len() != 1 {
            return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Invalid));
        }
        items.push(CatalogItemSpec {
            product_id: prod.0.clone(),
            unit_id: matching_units[0].1.clone(),
            unit_price: round_money(matching_units[0].2),
            quantity: snap_item.quantity,
            discount: 0.0,
        });
    }

    let country_code: String = conn
        .query_row(
            "SELECT country_code FROM tenant_locale_settings WHERE tenant_id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| "CO".to_string());

    let catalog_json: Vec<Value> = catalog_rows
        .iter()
        .map(|p| {
            json!({
                "id": p.0,
                "name": p.1,
                "sku": p.2,
                "version": p.3,
                "isActive": p.4,
                "vatRateId": p.5,
                "taxRate": p.6,
                "taxKind": p.7,
                "price": p.8,
                "cost": p.9,
                "currencyCode": p.10,
            })
        })
        .collect();
    let assignments_json: Vec<Value> = assignment_rows
        .iter()
        .map(|u| {
            json!({
                "productId": u.0,
                "unitId": u.1,
                "price": u.2,
                "equivalence": u.3,
                "active": u.4,
                "name": u.5,
                "abbreviation": u.6,
                "standardCode": u.7,
            })
        })
        .collect();

    let catalog_hash = sha256_js_json(&json!({
        "catalog": catalog_json,
        "assignments": assignments_json,
        "components": comp_rows,
        "rates": rate_rows,
        "currencyCode": currency_code,
        "countryCode": country_code,
        "pricing": { "priceIncludesTax": price_includes_tax },
    }));

    Ok(ReadCatalogResult {
        snapshot,
        items,
        catalog_hash,
        currency_code,
        price_includes_tax,
        country_code,
    })
}

fn external_resolved_line_hash(rows: &[ResolvedExternalLine]) -> String {
    let projected: Vec<Value> = rows
        .iter()
        .map(|r| {
            let comps: Vec<Value> = r
                .tax_components
                .iter()
                .map(|c| {
                    let mut map = Map::new();
                    if let Some(ref pid) = c.product_id {
                        map.insert("productId".to_string(), json!(pid));
                    }
                    map.insert("componentKey".to_string(), json!(c.component_key));
                    map.insert("vatRateId".to_string(), json!(c.vat_rate_id));
                    map.insert("taxKind".to_string(), json!(c.tax_kind));
                    map.insert("taxRate".to_string(), json!(c.tax_rate));
                    map.insert("position".to_string(), json!(c.position));
                    map.insert("taxableAmount".to_string(), json!(c.taxable_amount));
                    map.insert("taxAmount".to_string(), json!(c.tax_amount));
                    Value::Object(map)
                })
                .collect();
            json!({
                "productId": r.product_id,
                "unitId": r.unit_id,
                "quantity": r.quantity,
                "unitPrice": r.unit_price,
                "unitEquivalence": r.unit_equivalence,
                "discount": r.discount,
                "taxComponents": comps,
                "total": r.total,
                "taxAmount": r.tax_amount,
            })
        })
        .collect();
    sha256_js_json(&Value::Array(projected))
}

fn resolve_external_lines(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    items: &[CatalogItemSpec],
    price_includes_tax: bool,
    country_code: &str,
) -> Result<(Vec<ResolvedExternalLine>, f64, f64), ExternalOrderError> {
    let mut remaining_stock: HashMap<String, f64> = HashMap::new();
    let mut subtotal = 0.0;
    let mut tax_amount = 0.0;
    let mut lines = Vec::with_capacity(items.len());

    for item in items {
        type ProdRow = (
            String,
            String,
            f64,
            f64,
            f64,
            f64,
            f64,
            String,
            Option<String>,
            bool,
            Option<f64>,
            Option<f64>,
            bool,
            bool,
            bool,
        );
        let prod: Option<ProdRow> = conn
            .query_row(
                "SELECT name, sku, price, price2, price3, cost, tax_rate, tax_kind, vat_rate_id,
                        sell_by_fraction, fraction_step, fraction_minimum,
                        tracks_stock, tracks_serials, is_active
                 FROM products
                 WHERE tenant_id = ?1 AND id = ?2
                 LIMIT 1",
                params![tenant_id, item.product_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get::<_, i64>(9)? != 0,
                        r.get(10)?,
                        r.get(11)?,
                        r.get::<_, i64>(12)? != 0,
                        r.get::<_, i64>(13)? != 0,
                        r.get::<_, Option<i64>>(14)?.unwrap_or(1) != 0,
                    ))
                },
            )
            .optional()?;
        let Some((
            prod_name,
            prod_sku,
            prod_p1,
            prod_p2,
            prod_p3,
            prod_cost,
            prod_tax_rate,
            prod_tax_kind,
            prod_vat_rate_id,
            sell_by_fraction,
            fraction_step,
            fraction_minimum,
            tracks_stock,
            tracks_serials,
            is_active,
        )) = prod
        else {
            return Err(ExternalOrderError::Sale {
                kind: ExternalSaleFailure::NotFound,
                error_code: "SALE_PRODUCT_INVALID",
                message: format!("Product {} was not found or is inactive", item.product_id),
                details: Some(json!({
                    "productId": item.product_id,
                    "productName": item.product_id,
                })),
            });
        };
        if !is_active {
            return Err(ExternalOrderError::Sale {
                kind: ExternalSaleFailure::NotFound,
                error_code: "SALE_PRODUCT_INVALID",
                message: format!("Product {} was not found or is inactive", item.product_id),
                details: Some(json!({
                    "productId": item.product_id,
                    "productName": prod_name,
                })),
            });
        }

        type UnitRow = (f64, f64, f64, f64, i64, Option<String>, Option<i64>);
        let uxp: Option<UnitRow> = conn
            .query_row(
                "SELECT uxp.equivalence, uxp.price, uxp.price2, uxp.price3, uxp.is_base,
                        u.standard_code, u.is_active
                 FROM unit_x_product uxp
                 INNER JOIN units u ON u.id = uxp.unit_id
                 WHERE u.tenant_id = ?1 AND uxp.product_id = ?2 AND uxp.unit_id = ?3
                 LIMIT 1",
                params![tenant_id, item.product_id, item.unit_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((equivalence, cat_p1, uxp_p2, uxp_p3, is_base_unit, unit_standard_code, u_active)) =
            uxp
        else {
            return Err(ExternalOrderError::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "SALE_UNIT_INVALID",
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: Some(json!({ "productName": prod_name, "unitId": item.unit_id })),
            });
        };
        if u_active == Some(0) {
            return Err(ExternalOrderError::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "SALE_UNIT_INVALID",
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: Some(json!({ "productName": prod_name, "unitId": item.unit_id })),
            });
        }

        validate_fraction_policy(
            item.quantity,
            &prod_name,
            sell_by_fraction,
            fraction_step,
            fraction_minimum,
        )?;
        let normalized_qty = round_quantity_12(item.quantity * equivalence);
        if tracks_serials {
            return Err(ExternalOrderError::Sale {
                kind: ExternalSaleFailure::BadRequest,
                error_code: "PRODUCT_SERIAL_SELECTION_REQUIRED",
                message: "Select exactly one unique serial number per serialized base unit"
                    .to_string(),
                details: Some(json!({
                    "productId": item.product_id,
                    "requiredCount": normalized_qty,
                    "selectedCount": 0,
                })),
            });
        }

        if tracks_stock {
            let current_avail = match remaining_stock.get(&item.product_id) {
                Some(&v) => v,
                None => conn
                    .query_row(
                        "SELECT on_hand FROM inventory_balances
                         WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3
                         LIMIT 1",
                        params![tenant_id, site_id, item.product_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or(0.0),
            };
            let next_avail = round_quantity_12(current_avail - normalized_qty);
            if next_avail < 0.0 {
                return Err(ExternalOrderError::Sale {
                    kind: ExternalSaleFailure::Conflict,
                    error_code: "SALE_INSUFFICIENT_STOCK",
                    message: format!(
                        "Insufficient stock for product \"{prod_name}\" at the active site. Available: {current_avail}, requested: {normalized_qty}"
                    ),
                    details: Some(json!({
                        "productName": prod_name,
                        "available": current_avail,
                        "requested": normalized_qty,
                    })),
                });
            }
            remaining_stock.insert(item.product_id.clone(), next_avail);
        }

        let mut comp_stmt = conn.prepare(
            "SELECT component_key, vat_rate_id, tax_kind, tax_rate, position
             FROM product_tax_components
             WHERE tenant_id = ?1 AND product_id = ?2
             ORDER BY position ASC",
        )?;
        type TaxCompDefRow = (Option<String>, String, Option<String>, String, f64, i64);
        let mut defs: Vec<TaxCompDefRow> = comp_stmt
            .query_map(params![tenant_id, item.product_id], |r| {
                Ok((
                    Some(item.product_id.clone()),
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if defs.is_empty() {
            let key = match &prod_vat_rate_id {
                Some(vid) => format!("vat:{vid}"),
                None => format!("legacy:{prod_tax_kind}:{prod_tax_rate:.6}"),
            };
            defs.push((
                None,
                key,
                prod_vat_rate_id,
                prod_tax_kind.clone(),
                prod_tax_rate,
                0,
            ));
        }

        if matches!(country_code, "MX" | "CL") {
            let non_zero: Vec<_> = defs.iter().filter(|d| d.4 > 0.0).collect();
            if non_zero.len() > 1 || non_zero.iter().any(|d| d.3 != "iva") {
                return Err(ExternalOrderError::Sale {
                    kind: ExternalSaleFailure::BadRequest,
                    error_code: "TAX_COMPONENTS_UNREPRESENTABLE",
                    message: format!(
                        "Tax component mix is not representable for country {country_code}"
                    ),
                    details: None,
                });
            }
        }

        let total_tax_rate: f64 = defs.iter().map(|d| d.4).sum();
        let primary_tax_kind = defs[0].3.clone();
        let (line_base, line_tax, line_total, _) = split_line_tax(
            item.unit_price,
            item.quantity,
            0.0,
            total_tax_rate,
            price_includes_tax,
        );
        let mut comp_snaps: Vec<ResolvedTaxComp> = defs
            .into_iter()
            .map(|(pid, key, vid, kind, rate, pos)| ResolvedTaxComp {
                product_id: pid,
                component_key: key,
                vat_rate_id: vid,
                tax_kind: kind,
                tax_rate: rate,
                taxable_amount: line_base,
                tax_amount: round_money(line_base * (rate / 100.0)),
                position: pos,
            })
            .collect();
        let allocated: f64 = comp_snaps
            .iter()
            .fold(0.0, |sum, c| round_money(sum + c.tax_amount));
        let remainder = round_money(line_tax - allocated);
        if remainder != 0.0 && !comp_snaps.is_empty() {
            let mut target = 0usize;
            for idx in 1..comp_snaps.len() {
                if comp_snaps[idx].tax_rate > comp_snaps[target].tax_rate {
                    target = idx;
                }
            }
            comp_snaps[target].tax_amount = round_money(comp_snaps[target].tax_amount + remainder);
        }

        subtotal = round_money(subtotal + line_base);
        tax_amount = round_money(tax_amount + line_tax);

        let catalog_price = |tier| {
            resolve_tier_unit_price(
                tier,
                [cat_p1, uxp_p2, uxp_p3],
                is_base_unit != 0,
                [prod_p1, prod_p2, prod_p3],
            )
        };
        lines.push(ResolvedExternalLine {
            id: nanoid_21(),
            product_id: item.product_id.clone(),
            product_name: prod_name,
            product_sku: prod_sku,
            unit_id: item.unit_id.clone(),
            unit_equivalence: equivalence,
            unit_standard_code,
            quantity: item.quantity,
            normalized_quantity: normalized_qty,
            unit_price: round_money(item.unit_price),
            cat_price1: round_money(cat_p1),
            cat_price2: round_money(catalog_price(2)),
            cat_price3: round_money(catalog_price(3)),
            discount: 0.0,
            tax_rate: total_tax_rate,
            tax_kind: primary_tax_kind,
            tax_amount: line_tax,
            cost_at_sale: round_money(prod_cost),
            total: line_total,
            tracks_stock,
            tax_components: comp_snaps,
        });
    }

    Ok((lines, subtotal, tax_amount))
}

pub fn quote_external_order(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<ExternalOrderQuoteDto, ExternalOrderError> {
    let row = require_external_order(conn, tenant_id, site_id, id)?;
    if row.status != "received" || row.sale_id.is_some() {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }
    let catalog = read_external_catalog(conn, tenant_id, &row)?;
    let (resolved_lines, subtotal, tax_amount) = resolve_external_lines(
        conn,
        tenant_id,
        site_id,
        &catalog.items,
        catalog.price_includes_tax,
        &catalog.country_code,
    )?;
    let recheck = read_external_catalog(conn, tenant_id, &row)?;
    if recheck.catalog_hash != catalog.catalog_hash {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }
    let subtotal = round_money(subtotal);
    let tax_amount = round_money(tax_amount);
    let total = round_money(subtotal + tax_amount);
    let fingerprint = sha256_js_json(&json!([
        row.id,
        row.version,
        catalog.catalog_hash,
        subtotal,
        tax_amount,
        total
    ]));
    let line_hash = external_resolved_line_hash(&resolved_lines);
    let items: Vec<ExternalOrderQuoteItemDto> = catalog
        .items
        .iter()
        .enumerate()
        .map(|(i, item)| ExternalOrderQuoteItemDto {
            product_id: item.product_id.clone(),
            unit_id: item.unit_id.clone(),
            unit_price: item.unit_price,
            quantity: item.quantity,
            discount: item.discount,
            name: resolved_lines[i].product_name.clone(),
        })
        .collect();
    Ok(ExternalOrderQuoteDto {
        id: row.id,
        expected_version: row.version,
        catalog_hash: catalog.catalog_hash,
        line_hash,
        fingerprint,
        subtotal,
        tax_amount,
        total,
        currency_code: catalog.currency_code,
        quoted_total: catalog.snapshot.quoted_total,
        amount_differs: total != catalog.snapshot.quoted_total,
        items,
    })
}

#[allow(clippy::too_many_arguments)]
fn transition_external_order_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    operation_id: &str,
    device_id: Option<&str>,
    before: &ExternalOrderRowDto,
    next_status: &str,
    sale_id: Option<&str>,
    reason: Option<&str>,
    anchor: Option<&AuditAnchorKey>,
) -> Result<ExternalOrderRowDto, ExternalOrderError> {
    let now = now_iso_utc();
    let next_version = before.version + 1;
    let changes = match (sale_id, reason) {
        (Some(sid), Some(rsn)) => tx.execute(
            "UPDATE external_orders
             SET status = ?1, sale_id = ?2, reason = ?3, version = ?4, updated_at = ?5
             WHERE tenant_id = ?6 AND id = ?7 AND version = ?8",
            params![
                next_status,
                sid,
                rsn,
                next_version,
                now,
                tenant_id,
                before.id,
                before.version
            ],
        )?,
        (Some(sid), None) => tx.execute(
            "UPDATE external_orders
             SET status = ?1, sale_id = ?2, version = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND id = ?6 AND version = ?7",
            params![
                next_status,
                sid,
                next_version,
                now,
                tenant_id,
                before.id,
                before.version
            ],
        )?,
        (None, Some(rsn)) => tx.execute(
            "UPDATE external_orders
             SET status = ?1, reason = ?2, version = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND id = ?6 AND version = ?7",
            params![
                next_status,
                rsn,
                next_version,
                now,
                tenant_id,
                before.id,
                before.version
            ],
        )?,
        (None, None) => tx.execute(
            "UPDATE external_orders
             SET status = ?1, version = ?2, updated_at = ?3
             WHERE tenant_id = ?4 AND id = ?5 AND version = ?6",
            params![
                next_status,
                next_version,
                now,
                tenant_id,
                before.id,
                before.version
            ],
        )?,
    };
    if changes != 1 {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }
    let row = tx.query_row(
        "SELECT id, tenant_id, site_id, connector_id, external_id, status, snapshot,
                create_hash, sale_id, reason, version, created_at, updated_at
         FROM external_orders
         WHERE tenant_id = ?1 AND id = ?2
         LIMIT 1",
        params![tenant_id, before.id],
        map_order_row,
    )?;
    tx.execute(
        "INSERT INTO external_order_events (
            id, tenant_id, site_id, order_id, version, from_status, to_status,
            source, actor_id, source_event_id, operation_id, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 'operator', ?8, NULL, ?9, ?10)",
        params![
            nanoid_21(),
            tenant_id,
            row.site_id,
            row.id,
            row.version,
            before.status,
            row.status,
            actor_id,
            operation_id,
            now
        ],
    )?;
    let before_audit = json!({ "status": before.status, "version": before.version });
    let facts = json!({
        "id": row.id,
        "siteId": row.site_id,
        "saleId": row.sale_id,
        "status": row.status,
        "version": row.version,
    });
    write_audit_log_in_tx(
        tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "external_order.update",
            resource_type: "external_order",
            resource_id: &row.id,
            before: Some(&before_audit),
            after: Some(&facts),
            metadata: None,
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "external_orders",
            entity_id: &row.id,
            operation: "update",
            data: &facts,
            operation_id: Some(operation_id),
            device_id,
            idempotency_key: None,
        },
    )?;
    Ok(row)
}

pub struct AcceptExternalOrderOutcome {
    pub record: SaleRecord,
    pub sale_site_id: String,
    pub cash_session_id: String,
    pub payment_id: String,
    pub inventory_movement_ids: Vec<String>,
    pub sync_outbox_id: String,
}

fn has_complex_inventory_in_conn(
    conn: &Connection,
    tenant_id: &str,
    product_ids: &[String],
) -> Result<bool, ExternalOrderError> {
    if product_ids.is_empty() {
        return Ok(false);
    }
    let ids_json = serde_json::to_string(product_ids).unwrap_or_else(|_| "[]".into());
    let complex: Option<String> = conn
        .query_row(
            "SELECT id FROM products
             WHERE tenant_id = ?1
               AND id IN (SELECT value FROM json_each(?2))
               AND (tracks_lots = 1 OR is_returnable_container = 1 OR catalog_type IN ('bundle', 'variant_parent'))
             LIMIT 1",
            params![tenant_id, ids_json],
            |r| r.get(0),
        )
        .optional()?;
    if complex.is_some() {
        return Ok(true);
    }
    let has_bundle: Option<String> = conn
        .query_row(
            "SELECT id FROM product_bundle_components
             WHERE tenant_id = ?1
               AND bundle_product_id IN (SELECT value FROM json_each(?2))
             LIMIT 1",
            params![tenant_id, ids_json],
            |r| r.get(0),
        )
        .optional()?;
    Ok(has_bundle.is_some())
}

/// Checks if accepting this order involves complex inventory flows (lots/bundles/returnables)
/// that Fastify should handle when a proxy is configured.
pub fn accept_requires_fastify_fallback(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<bool, ExternalOrderError> {
    let row = match require_external_order(conn, tenant_id, site_id, id) {
        Ok(r) => r,
        Err(_) => return Ok(false),
    };
    let catalog = match read_external_catalog(conn, tenant_id, &row) {
        Ok(c) => c,
        Err(_) => return Ok(false),
    };
    let product_ids: Vec<String> = catalog.items.iter().map(|i| i.product_id.clone()).collect();
    has_complex_inventory_in_conn(conn, tenant_id, &product_ids)
}

#[allow(clippy::too_many_arguments)]
pub fn accept_external_order_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    device_id: &str,
    operation_id: &str,
    order_id: &str,
    expected_version: i64,
    fingerprint: &str,
    idempotency: &TxIdempotencyGuard<'_>,
    anchor: Option<&AuditAnchorKey>,
) -> Result<AcceptExternalOrderOutcome, ExternalOrderError> {
    let quote = quote_external_order(conn, tenant_id, site_id, order_id)?;
    if quote.expected_version != expected_version || quote.fingerprint != fingerprint {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }

    let Some(active_session_id) = get_active_cash_session_id(conn, tenant_id, site_id, actor_id)?
    else {
        return Err(CreateSaleError::CashSessionRequired.into());
    };

    let sequential: Option<(String, String)> = conn
        .query_row(
            "SELECT seq.id, s.name
             FROM sequentials seq
             INNER JOIN sites s ON seq.site_id = s.id
             WHERE seq.tenant_id = ?1 AND seq.document_type = 'sale'
               AND s.tenant_id = ?1 AND s.is_active = 1 AND seq.site_id = ?2
             LIMIT 1",
            params![tenant_id, site_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((sequential_id, site_name_for_notes)) = sequential else {
        return Err(CreateSaleError::SequentialMissing {
            site_id: site_id.to_string(),
        }
        .into());
    };

    let tenant_locale = resolve_tenant_locale(conn, tenant_id)?;
    let snapshots = resolve_header_snapshots(
        conn,
        tenant_id,
        None,
        site_id,
        actor_id,
        &tenant_locale.locale,
    )?;

    let settings_raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let settings: Value = settings_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));
    let cash_fee_rate = settings
        .get("cashClose")
        .and_then(|c| c.get("paymentFeeRates"))
        .and_then(|r| r.get("cash"))
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(round_money)
        .filter(|r| *r > 0.0 && *r <= 100.0)
        .unwrap_or(0.0);

    let now = now_iso_utc();
    let sale_id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if !assert_cash_session_still_open(&tx, tenant_id, &active_session_id)? {
        return Err(CreateSaleError::CashSessionRequired.into());
    }

    // Re-read external order & catalog inside the immediate writer lock (assertExternalAcceptance).
    let order_row = require_external_order(&tx, tenant_id, site_id, order_id)?;
    if order_row.status != "received"
        || order_row.sale_id.is_some()
        || order_row.version != quote.expected_version
    {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }
    let catalog = read_external_catalog(&tx, tenant_id, &order_row)?;
    let product_ids: Vec<String> = catalog.items.iter().map(|i| i.product_id.clone()).collect();
    if has_complex_inventory_in_conn(&tx, tenant_id, &product_ids)? {
        return Err(ExternalOrderError::Sale {
            kind: ExternalSaleFailure::BadRequest,
            error_code: "EXTERNAL_ORDER_COMPLEX_INVENTORY_UNSUPPORTED",
            message: "This order includes products (lots, bundles, returnables, or variant parents) not supported by standalone acceptance".to_string(),
            details: None,
        });
    }
    let (resolved_lines, subtotal, tax_amount) = resolve_external_lines(
        &tx,
        tenant_id,
        site_id,
        &catalog.items,
        catalog.price_includes_tax,
        &catalog.country_code,
    )?;
    let subtotal = round_money(subtotal);
    let tax_amount = round_money(tax_amount);
    let total = round_money(subtotal + tax_amount);
    if external_resolved_line_hash(&resolved_lines) != quote.line_hash
        || catalog.catalog_hash != quote.catalog_hash
        || catalog.currency_code != quote.currency_code
        || subtotal != quote.subtotal
        || tax_amount != quote.tax_amount
        || total != quote.total
    {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }

    // Verify aggregate stock under the writer lock.
    let mut required_by_product: HashMap<String, (f64, String)> = HashMap::new();
    for line in &resolved_lines {
        if !line.tracks_stock {
            continue;
        }
        let entry = required_by_product
            .entry(line.product_id.clone())
            .or_insert_with(|| (0.0, line.product_name.clone()));
        entry.0 = round_quantity_12(entry.0 + line.normalized_quantity);
    }
    let mut global_stock_state: HashMap<String, f64> = HashMap::new();
    for (product_id, (requested, product_name)) in &required_by_product {
        let available: f64 = tx
            .query_row(
                "SELECT on_hand FROM inventory_balances
                 WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                params![tenant_id, site_id, product_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        if available + QUANTITY_EPSILON < *requested {
            return Err(CreateSaleError::InsufficientStock {
                product_name: product_name.clone(),
                available,
                requested: *requested,
            }
            .into());
        }
        let total_stock: f64 = tx
            .query_row(
                "SELECT COALESCE(total, 0) FROM product_stock_totals
                 WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                params![tenant_id, product_id],
                |r| r.get(0),
            )
            .optional()?
            .unwrap_or(0.0);
        global_stock_state.insert(product_id.clone(), total_stock);
    }

    // Allocate sequential atomically.
    let seq_curr: Option<(String, i64)> = tx
        .query_row(
            "SELECT prefix, current_value FROM sequentials
             WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sequential_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((seq_prefix, current_val)) = seq_curr else {
        return Err(CreateSaleError::SequentialChanged { sequential_id }.into());
    };
    let next_val = current_val + 1;
    let seq_changes = tx.execute(
        "UPDATE sequentials SET current_value = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND current_value = ?5",
        params![next_val, now, sequential_id, tenant_id, current_val],
    )?;
    if seq_changes != 1 {
        return Err(CreateSaleError::SequentialChanged { sequential_id }.into());
    }
    let sale_number = format!("{seq_prefix}{next_val:06}");

    // Insert parked draft sale header (completed-only snapshots remain NULL until checkout).
    tx.execute(
        "INSERT INTO sales (
            id, tenant_id, sale_number, customer_id, price_tier,
            customer_name_snapshot, site_name_snapshot, cashier_name_snapshot,
            receipt_identity_snapshot_version, company_name_snapshot,
            company_tax_id_snapshot, company_address_snapshot, company_phone_snapshot,
            company_email_snapshot, customer_tax_id_snapshot,
            receipt_presentation_snapshot_version, receipt_template_id_snapshot,
            receipt_template_kind_snapshot, receipt_template_name_snapshot,
            receipt_template_layout_snapshot, receipt_logo_url_snapshot,
            receipt_locale_snapshot, cash_received_snapshot, cash_change_snapshot,
            table_id, subtotal, tax_amount, discount_amount, currency_code,
            exchange_rate_at_sale, settle_currency_code, tip_amount, tip_method,
            service_charge_amount, service_charge_rate, total, rounding_adjustment,
            payment_method, payment_status, status, cash_session_id, notes,
            suspended_at, suspended_by, suspended_label,
            created_by, checkout_started_at, checkout_completed_at,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, NULL, 1,
            ?4, ?5, ?6,
            NULL, NULL,
            NULL, NULL, NULL,
            NULL, NULL,
            NULL, NULL,
            NULL, NULL,
            NULL, NULL,
            NULL, NULL, NULL,
            NULL, ?7, ?8, 0, ?9,
            1, NULL, 0, NULL,
            0, NULL, ?10, 0,
            'cash', 'pending', 'draft', ?11, NULL,
            ?12, ?13, ?14,
            ?13, NULL, NULL,
            'pending', 1, ?12, ?12
         )",
        params![
            sale_id,
            tenant_id,
            sale_number,
            snapshots.customer_name,
            snapshots.site_name,
            snapshots.cashier_name,
            subtotal,
            tax_amount,
            catalog.currency_code,
            total,
            active_session_id,
            now,
            actor_id,
            order_row.external_id,
        ],
    )?;

    // Insert placeholder legacy tender row (matches resolveSalePaymentPlan for fresh drafts).
    let payment_id = nanoid_21();
    let (fee_rate_pct, fee_amount) = if cash_fee_rate > 0.0 && total > 0.0 {
        (cash_fee_rate, round_money((total * cash_fee_rate) / 100.0))
    } else {
        (0.0, 0.0)
    };
    tx.execute(
        "INSERT INTO sale_payments (
            id, tenant_id, sale_id, method, amount, reference, loyalty_points,
            transfer_destination_id, transfer_destination_label,
            fee_rate_pct, fee_amount, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, 'cash', ?4, NULL, NULL, NULL, NULL, ?5, ?6, 'pending', 1, ?7)",
        params![
            payment_id,
            tenant_id,
            sale_id,
            total,
            fee_rate_pct,
            fee_amount,
            now
        ],
    )?;

    // Insert sale_items, tax components, and inventory deductions.
    let mut inventory_movement_ids = Vec::new();
    for line in &resolved_lines {
        tx.execute(
            "INSERT INTO sale_items (
                id, sale_id, product_id, product_name_snapshot, product_sku_snapshot,
                quantity, unit_price, catalog_unit_price1, catalog_unit_price2,
                catalog_unit_price3, unit_id, unit_equivalence, discount,
                manual_discount_rate, tax_rate, tax_kind, unit_standard_code,
                tax_amount, cost_at_sale, total, currency_code,
                exchange_rate_at_sale, settle_currency_code, notes,
                restaurant_modifier_amount, tracks_stock_snapshot
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11, ?12, 0,
                0, ?13, ?14, ?15,
                ?16, ?17, ?18, ?19,
                1, NULL, NULL,
                0, ?20
             )",
            params![
                line.id,
                sale_id,
                line.product_id,
                line.product_name,
                line.product_sku,
                line.quantity,
                line.unit_price,
                line.cat_price1,
                line.cat_price2,
                line.cat_price3,
                line.unit_id,
                line.unit_equivalence,
                line.tax_rate,
                line.tax_kind,
                line.unit_standard_code,
                line.tax_amount,
                line.cost_at_sale,
                line.total,
                catalog.currency_code,
                i64::from(line.tracks_stock),
            ],
        )?;
        for comp in &line.tax_components {
            tx.execute(
                "INSERT INTO sale_item_tax_components (
                    id, tenant_id, sale_item_id, component_key, vat_rate_id,
                    tax_kind, tax_rate, taxable_amount, tax_amount, position, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    nanoid_21(),
                    tenant_id,
                    line.id,
                    comp.component_key,
                    comp.vat_rate_id,
                    comp.tax_kind,
                    comp.tax_rate,
                    comp.taxable_amount,
                    comp.tax_amount,
                    comp.position,
                    now,
                ],
            )?;
        }
        if !line.tracks_stock {
            continue;
        }
        let prev_stock = global_stock_state
            .get(&line.product_id)
            .copied()
            .unwrap_or(0.0);
        let new_stock = round_quantity_12(prev_stock - line.normalized_quantity);
        global_stock_state.insert(line.product_id.clone(), new_stock);
        let inv_mv_id = nanoid_21();
        let mv_note = format!("Sale {sale_number} · {site_name_for_notes}");
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type, quantity,
                previous_stock, new_stock, reference, notes, created_by,
                sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'sale', ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11)",
            params![
                inv_mv_id,
                tenant_id,
                line.product_id,
                site_id,
                line.normalized_quantity,
                prev_stock,
                new_stock,
                sale_id,
                mv_note,
                actor_id,
                now,
            ],
        )?;
        inventory_movement_ids.push(inv_mv_id.clone());
        if let Some((inv_delta_cents, cogs_delta_cents)) =
            apply_inventory_balance_and_valuation_in_tx(
                &tx,
                tenant_id,
                site_id,
                &line.product_id,
                -line.normalized_quantity,
                &now,
            )?
        {
            tx.execute(
                "UPDATE sale_items SET inventory_cost_cents = ?1, cogs_cost_cents = ?2 WHERE id = ?3",
                params![-inv_delta_cents, -cogs_delta_cents, line.id],
            )?;
            tx.execute(
                "UPDATE inventory_movements
                 SET inventory_value_delta_cents = ?1, cogs_value_delta_cents = ?2
                 WHERE id = ?3 AND tenant_id = ?4",
                params![inv_delta_cents, cogs_delta_cents, inv_mv_id, tenant_id],
            )?;
        }
    }

    // Bind external order atomically to the new draft sale.
    transition_external_order_in_tx(
        &tx,
        tenant_id,
        actor_id,
        operation_id,
        Some(device_id),
        &order_row,
        "accepted",
        Some(&sale_id),
        None,
        anchor,
    )?;

    // Enqueue sales sync outbox.
    let sync_data = normalize_js_json(&json!({
        "id": sale_id,
        "saleNumber": sale_number,
        "total": total,
        "siteId": site_id,
        "cashSessionId": active_session_id,
        "paymentStatus": "pending",
    }));
    let (sync_outbox_id, _) = enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: &sale_id,
            operation: "create",
            data: &sync_data,
            operation_id: Some(operation_id),
            device_id: Some(device_id),
            idempotency_key: Some(idempotency.idempotency_key),
        },
    )?;

    // Submit to KDS if active (same hook as runFreshSale.ts when externalOrder is set).
    submit_kitchen_sale_in_tx(&tx, tenant_id, site_id, actor_id, &sale_id)?;

    // Complete idempotency reservation inside the transaction.
    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idempotency.device_id,
        idempotency_key: idempotency.idempotency_key,
        operation_kind: idempotency.operation_kind,
    };
    let committed_ref = json!({
        COMMAND_RESULT_REF_KEY: {
            "schemaVersion": 1,
            "kind": "sale_completion",
            "saleId": sale_id,
            "responseShape": "fresh",
            "change": 0,
            "loyaltyPointsEarned": 0,
        }
    });
    complete_command_in_tx(
        &tx,
        &lookup,
        &idempotency.identity,
        idempotency.reservation_id,
        idempotency.request_hash,
        &committed_ref,
    )?;

    tx.commit()?;

    let record = match get_sale_record(conn, tenant_id, &sale_id)? {
        GetSaleRecordOutcome::Found(r) => r,
        _ => return Err(DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows).into()),
    };

    Ok(AcceptExternalOrderOutcome {
        record: *record,
        sale_site_id: site_id.to_string(),
        cash_session_id: active_session_id,
        payment_id,
        inventory_movement_ids,
        sync_outbox_id,
    })
}

// ---------------------------------------------------------------------------
// Reject / Resolve cancellation
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseExternalOrderMode {
    Reject,
    ResolveCancellation,
}

#[allow(clippy::too_many_arguments)]
pub fn close_external_order_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    order_id: &str,
    actor_id: &str,
    device_id: &str,
    operation_id: &str,
    expected_version: i64,
    reason: &str,
    mode: CloseExternalOrderMode,
    idempotency: &TxIdempotencyGuard<'_>,
    anchor: Option<&AuditAnchorKey>,
) -> Result<CloseExternalOrderResultDto, ExternalOrderError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row = require_external_order(&tx, tenant_id, site_id, order_id)?;
    if row.version != expected_version {
        return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
    }
    match mode {
        CloseExternalOrderMode::Reject => {
            if row.status != "received" || row.sale_id.is_some() {
                return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
            }
        }
        CloseExternalOrderMode::ResolveCancellation => {
            let Some(ref sid) = row.sale_id else {
                return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
            };
            if row.status != "cancel_requested" {
                return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
            }
            let sale_state: Option<(String, Option<String>)> = tx
                .query_row(
                    "SELECT status, return_state FROM sales WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                    params![tenant_id, sid],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((sale_status, return_state)) = sale_state else {
                return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
            };
            if sale_status != "cancelled" && return_state.as_deref() != Some("refunded") {
                return Err(ExternalOrderError::Domain(ExternalOrderErrorKind::Conflict));
            }
        }
    }

    let next_status = match mode {
        CloseExternalOrderMode::Reject => "rejected",
        CloseExternalOrderMode::ResolveCancellation => "cancelled",
    };
    let updated = transition_external_order_in_tx(
        &tx,
        tenant_id,
        actor_id,
        operation_id,
        Some(device_id),
        &row,
        next_status,
        None,
        Some(reason),
        anchor,
    )?;

    let result = CloseExternalOrderResultDto {
        id: updated.id,
        version: updated.version,
        status: updated.status,
    };
    let result_val = serde_json::to_value(&result).expect("close result json");
    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idempotency.device_id,
        idempotency_key: idempotency.idempotency_key,
        operation_kind: idempotency.operation_kind,
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &idempotency.identity,
        idempotency.reservation_id,
        idempotency.request_hash,
        &result_val,
    )?;
    tx.commit()?;
    Ok(result)
}

/// Helper to build the exact `accept` sale response JSON (`{ ...sale, change: 0, loyaltyPointsEarned: 0 }`).
pub fn build_accept_sale_response(record: &SaleRecord) -> Value {
    let mut map = match serde_json::to_value(record).unwrap_or_else(|_| Value::Object(Map::new())) {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    map.insert("change".to_string(), json!(0));
    map.insert("loyaltyPointsEarned".to_string(), json!(0));
    Value::Object(map)
}
