//! Pharmacy core domain: shared types, error mapping, AES-256-GCM evidence box
//! & keyring, policy engine, operational-state probe, allergy matcher,
//! `pharmacy.context`, `pharmacy.checkoutRequirements`,
//! `pharmacy.genericAlternatives`, INVIMA/CUM catalog import & search, and
//! customer allergies.

use std::collections::{HashMap, HashSet};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{NaiveDate, Utc};
use hmac::{Hmac, Mac};
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{CommandIdentity, IdempotencyLookup};
use crate::inventory_lots::{
    InventoryLotsError, days_until_lot_expiry, is_iso_date_only, is_lot_expired_at,
    resolve_expiry_discount_tiers,
};
use crate::inventory_write::{InventoryWriteError, round_quantity};
use crate::locale::{BusinessClockError, TenantBusinessClock, resolve_tenant_business_clock};
use crate::money::round_money;
use crate::pharmacy_compliance::find_effective_fne_authorization;
use crate::pharmacy_custody::{
    PharmacyAuthorizationSnapshot, find_effective_pharmacy_authorization,
    inspect_pharmacy_approval_capability, inspect_pharmacy_authorization_snapshot,
};
use crate::sales_create::resolve_tier_unit_price;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, js_string_len, nanoid_21, now_iso_utc};

pub const MAX_PHARMACY_EVIDENCE_IDS_PER_SALE: usize = 200;
pub const QUANTITY_EPSILON: f64 = 1e-6;
const EVIDENCE_KEY_ID: &str = "evidence-v1";
const MINIMUM_SECRET_BYTES: usize = 32;
const MAX_SEALED_EVIDENCE_CHARACTERS: usize = 32_768;
const MAX_INVIMA_IMPORT_ROWS: usize = 2_000;
const LOT_EVENT_HISTORY_PAGE_SIZE: i64 = 128;

// ============================================================================
// Shared errors & command metadata
// ============================================================================

#[derive(Debug)]
pub enum PharmacyError {
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    NotFound {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Forbidden {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    PreconditionFailed {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Db(DbError),
}

impl From<DbError> for PharmacyError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for PharmacyError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for PharmacyError {
    fn from(value: BusinessClockError) -> Self {
        match value {
            BusinessClockError::InvalidTimezone => Self::PreconditionFailed {
                error_code: "TENANT_TIMEZONE_INVALID",
                message: "Tenant business timezone is unsupported".to_string(),
                details: None,
            },
            BusinessClockError::StaleLocale => Self::Conflict {
                error_code: "STALE_VERSION",
                message:
                    "Tenant locale changed before the business-date operation acquired its transaction"
                        .to_string(),
                details: None,
            },
            BusinessClockError::StaleBusinessDate => Self::Conflict {
                error_code: "STALE_VERSION",
                message:
                    "Tenant business date changed before the operation acquired its transaction"
                        .to_string(),
                details: None,
            },
            BusinessClockError::Db(e) => Self::Db(e),
        }
    }
}

impl From<InventoryLotsError> for PharmacyError {
    fn from(value: InventoryLotsError) -> Self {
        match value {
            InventoryLotsError::NotFound {
                error_code,
                message,
                details,
            } => Self::NotFound {
                error_code,
                message,
                details,
            },
            InventoryLotsError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code,
                message,
                details,
            },
            InventoryLotsError::Forbidden {
                error_code,
                message,
            } => Self::Forbidden {
                error_code,
                message,
                details: None,
            },
            InventoryLotsError::Conflict {
                error_code,
                message,
                details,
            } => Self::Conflict {
                error_code,
                message,
                details,
            },
            InventoryLotsError::PreconditionFailed {
                error_code,
                message,
            } => Self::PreconditionFailed {
                error_code,
                message,
                details: None,
            },
            InventoryLotsError::Db(e) => Self::Db(e),
        }
    }
}

impl From<InventoryWriteError> for PharmacyError {
    fn from(value: InventoryWriteError) -> Self {
        match value {
            InventoryWriteError::NotFound(msg) => Self::NotFound {
                error_code: "NOT_FOUND",
                message: msg,
                details: None,
            },
            InventoryWriteError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code: error_code.unwrap_or("BAD_REQUEST"),
                message,
                details,
            },
            InventoryWriteError::Forbidden {
                error_code,
                message,
            } => Self::Forbidden {
                error_code,
                message,
                details: None,
            },
            InventoryWriteError::Conflict {
                error_code,
                message,
            } => Self::Conflict {
                error_code,
                message,
                details: None,
            },
            InventoryWriteError::ValueInvalid(msg) => Self::BadRequest {
                error_code: "LOT_COST_INVALID",
                message: msg,
                details: None,
            },
            InventoryWriteError::Db(e) => Self::Db(e),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PharmacyCommandMeta<'a> {
    pub tenant_id: &'a str,
    pub site_id: Option<&'a str>,
    pub actor_id: &'a str,
    pub actor_role: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub operation_kind: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
}

impl<'a> PharmacyCommandMeta<'a> {
    pub fn lookup(&self) -> IdempotencyLookup<'a> {
        IdempotencyLookup {
            tenant_id: self.tenant_id,
            device_id: self.device_id,
            idempotency_key: self.idempotency_key,
            operation_kind: self.operation_kind,
        }
    }
}

pub fn clamp_pharmacy_page(total: i64, per_page: i64, requested_page: i64) -> i64 {
    let per = per_page.max(1);
    let page_count = if total <= 0 {
        1
    } else {
        (total + per - 1) / per
    };
    requested_page.max(1).min(page_count)
}

pub fn round_pharmacy_qty(value: f64) -> f64 {
    round_quantity(value, 9)
}

pub fn is_valid_calendar_day(value: &str) -> bool {
    is_iso_date_only(value)
}

pub fn is_calendar_date_expired(value: Option<&str>, business_date: &str) -> bool {
    let Some(val) = value else {
        return false;
    };
    if !is_iso_date_only(val) {
        return true;
    }
    val < business_date
}

// ============================================================================
// Normalization & dose-count helpers
// ============================================================================

pub fn normalize_sanitary_registration(value: &str) -> String {
    let nfkc: String = value.nfkc().collect();
    nfkc.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

pub fn normalize_cum_code(value: &str) -> String {
    let nfkc: String = value.nfkc().collect();
    nfkc.chars()
        .filter(|c| !c.is_whitespace())
        .collect::<String>()
        .to_uppercase()
}

fn fold_diacritics_lower(value: &str) -> String {
    value
        .nfkd()
        .filter(|c| !is_combining_mark(*c))
        .flat_map(char::to_lowercase)
        .collect()
}

/// Accent-, case- and spacing-insensitive key: `500mg` matches `500 mg` and `0,5` matches `0.5`.
pub fn pharmacy_equivalence_key(value: Option<&str>) -> Option<String> {
    let raw = value?;
    if raw.is_empty() {
        return None;
    }
    let folded = fold_diacritics_lower(raw);
    let chars: Vec<char> = folded.chars().collect();
    let mut out = String::with_capacity(folded.len());
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_whitespace() {
            continue;
        }
        if ch == ','
            && i > 0
            && i + 1 < chars.len()
            && chars[i - 1].is_ascii_digit()
            && chars[i + 1].is_ascii_digit()
        {
            out.push('.');
        } else {
            out.push(ch);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

const MASS_VOLUME_UNITS: &[&str] = &["mg", "mcg", "ug", "g", "kg", "ml", "l", "cc", "ui", "%"];

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn starts_with_mass_volume_unit(rest: &str) -> bool {
    let trimmed = rest.trim_start();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.starts_with('%') {
        return true;
    }
    for &unit in MASS_VOLUME_UNITS {
        if unit == "%" {
            continue;
        }
        if trimmed.starts_with(unit) {
            return true;
        }
    }
    false
}

fn is_count_unit_word(word: &str, allow_blister: bool) -> bool {
    matches!(
        word,
        "tableta"
            | "tabletas"
            | "tab"
            | "tabs"
            | "capsula"
            | "capsulas"
            | "cap"
            | "caps"
            | "comprimido"
            | "comprimidos"
            | "gragea"
            | "grageas"
            | "sobre"
            | "sobres"
            | "ampolla"
            | "ampollas"
            | "vial"
            | "viales"
            | "unidad"
            | "unidades"
            | "dosis"
            | "supositorio"
            | "supositorios"
            | "ovulo"
            | "ovulos"
            | "parche"
            | "parches"
    ) || (allow_blister && matches!(word, "blister" | "blisters"))
}

fn parse_prefix_digits(s: &str, max_digits: usize) -> Option<(i64, usize)> {
    let bytes = s.as_bytes();
    let mut len = 0;
    while len < bytes.len() && bytes[len].is_ascii_digit() {
        len += 1;
    }
    if len == 0 || len > max_digits {
        return None;
    }
    let val: i64 = s[..len].parse().ok()?;
    Some((val, len))
}

fn parse_multiplier_prefix(s: &str, idx: usize) -> Option<usize> {
    let tail = &s[idx..];
    if let Some(after) = tail.strip_prefix('×') {
        let ws = after.len() - after.trim_start().len();
        return Some(idx + '×'.len_utf8() + ws);
    }
    let prev_is_word = idx > 0 && is_word_char(s.as_bytes()[idx - 1]);
    if prev_is_word {
        return None;
    }
    for kw in ["por", "x"] {
        if let Some(after) = tail.strip_prefix(kw) {
            let next_is_letter_or_underscore = after
                .as_bytes()
                .first()
                .is_some_and(|&b| b.is_ascii_alphabetic() || b == b'_');
            if !next_is_letter_or_underscore {
                let ws = after.len() - after.trim_start().len();
                return Some(idx + kw.len() + ws);
            }
        }
    }
    None
}

/// Resolves dose/unit count per commercial pack from explicit `doses_per_pack` or
/// standard Colombian/LATAM presentation strings ("Caja x 30 tabletas",
/// "Blíster × 10", "Caja por 3 blíster por 10 tabletas"). Ignores mass/volume units.
pub fn resolve_doses_per_pack(
    explicit_doses: Option<i64>,
    presentation: Option<&str>,
) -> Option<i64> {
    if let Some(d) = explicit_doses
        && (1..=10_000).contains(&d)
    {
        return Some(d);
    }
    let normalized = fold_diacritics_lower(presentation?);
    let bytes = normalized.as_bytes();

    // 0) Compound multi-pack ("caja por 3 blister por 10 tabletas", "2 blisters x 15 capsulas")
    for (idx, _) in normalized.char_indices() {
        let num_start = if let Some(after_mul) = parse_multiplier_prefix(&normalized, idx) {
            after_mul
        } else if idx == 0 || !is_word_char(bytes[idx - 1]) {
            idx
        } else {
            continue;
        };
        let Some((outer, outer_len)) = parse_prefix_digits(&normalized[num_start..], 3) else {
            continue;
        };
        let after_outer = &normalized[num_start + outer_len..];
        let trimmed = after_outer.trim_start();
        let after_blister = if let Some(r) = trimmed.strip_prefix("blisters") {
            r
        } else if let Some(r) = trimmed.strip_prefix("blister") {
            r
        } else {
            continue;
        };
        if after_blister
            .as_bytes()
            .first()
            .is_some_and(|&b| is_word_char(b))
        {
            continue;
        }
        let ws_after_blister = after_blister.len() - after_blister.trim_start().len();
        let mul_idx = normalized.len() - after_blister.len() + ws_after_blister;
        let Some(inner_start) = parse_multiplier_prefix(&normalized, mul_idx) else {
            continue;
        };
        let Some((inner, inner_len)) = parse_prefix_digits(&normalized[inner_start..], 4) else {
            continue;
        };
        let after_inner = &normalized[inner_start + inner_len..];
        if starts_with_mass_volume_unit(after_inner) {
            continue;
        }
        let total = outer.saturating_mul(inner);
        if outer > 0 && inner > 0 && total <= 10_000 {
            return Some(total);
        }
    }

    // 1) Explicit pack multiplier ("x 30 tabletas", "×10", "por 24 capsulas")
    for (idx, _) in normalized.char_indices() {
        let Some(num_start) = parse_multiplier_prefix(&normalized, idx) else {
            continue;
        };
        let Some((parsed, num_len)) = parse_prefix_digits(&normalized[num_start..], 4) else {
            continue;
        };
        let after_num = &normalized[num_start + num_len..];
        if starts_with_mass_volume_unit(after_num) {
            continue;
        }
        if (1..=10_000).contains(&parsed) {
            return Some(parsed);
        }
    }

    // 2) Direct count phrase ("30 tabletas", "10 capsulas")
    for (idx, _) in normalized.char_indices() {
        if idx > 0 && is_word_char(bytes[idx - 1]) {
            continue;
        }
        let Some((parsed, num_len)) = parse_prefix_digits(&normalized[idx..], 4) else {
            continue;
        };
        let after_num = &normalized[idx + num_len..];
        let trimmed = after_num.trim_start();
        let word_end = trimmed
            .bytes()
            .position(|b| !is_word_char(b))
            .unwrap_or(trimmed.len());
        let word = &trimmed[..word_end];
        if is_count_unit_word(word, true) && (1..=10_000).contains(&parsed) {
            return Some(parsed);
        }
    }

    None
}

// ============================================================================
// AES-256-GCM Evidence Box & Keyring
// ============================================================================

#[derive(Debug, Clone)]
pub struct PharmacyEvidenceKeys {
    pub encryption: [u8; 32],
    pub digest: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PharmacySecretPurpose {
    Prescription,
    ProfessionalCredential,
}

impl PharmacySecretPurpose {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prescription => "prescription",
            Self::ProfessionalCredential => "professional-credential",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct PharmacySecretContext<'a> {
    pub purpose: PharmacySecretPurpose,
    pub tenant_id: &'a str,
    pub subject_id: &'a str,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PharmacyEvidencePayload {
    pub reference: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prescriber_name: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prescriber_credential: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buyer_document: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<Option<String>>,
}

#[derive(Debug, Clone)]
pub struct StoredPrescriptionEvidence<'a> {
    pub id: &'a str,
    pub tenant_id: &'a str,
    pub product_id: &'a str,
    pub reference_digest: &'a str,
    pub sealed_evidence: &'a str,
}

#[derive(Debug, Clone)]
pub struct StoredProfessionalCredential<'a> {
    pub id: &'a str,
    pub tenant_id: &'a str,
    pub country_code: &'a str,
    pub credential_type: &'a str,
    pub credential_digest: &'a str,
    pub sealed_credential: &'a str,
}

impl PharmacyEvidenceKeys {
    pub fn from_secret(secret: &str) -> Option<Self> {
        if secret.trim() != secret || secret.len() < MINIMUM_SECRET_BYTES {
            return None;
        }
        let mut enc = Sha256::new();
        enc.update(b"puntovivo:pharmacy-evidence:encryption:v1");
        enc.update(secret.as_bytes());
        let encryption: [u8; 32] = enc.finalize().into();

        let mut dig = Sha256::new();
        dig.update(b"puntovivo:pharmacy-evidence:digest:v1");
        dig.update(secret.as_bytes());
        let digest: [u8; 32] = dig.finalize().into();

        Some(Self { encryption, digest })
    }
}

/// Seeds `pharmacy_evidence_keys` (`evidence-v1`) if the table exists and has no row yet,
/// matching `resolvePharmacyEvidenceKey` in `services/pharmacy/keyring.ts`.
pub fn ensure_pharmacy_evidence_key(conn: &mut Connection) -> Result<(), DbError> {
    let table_exists: Option<String> = conn
        .query_row(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'pharmacy_evidence_keys' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    if table_exists.is_none() {
        return Ok(());
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<String> = tx
        .query_row(
            "SELECT secret_material FROM pharmacy_evidence_keys WHERE id = ?1 LIMIT 1",
            params![EVIDENCE_KEY_ID],
            |r| r.get(0),
        )
        .optional()?;
    if existing.is_none() {
        let mut raw = [0u8; MINIMUM_SECRET_BYTES];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let secret = URL_SAFE_NO_PAD.encode(raw);
        let now = now_iso_utc();
        tx.execute(
            "INSERT INTO pharmacy_evidence_keys (id, secret_material, created_at)
             VALUES (?1, ?2, ?3)",
            params![EVIDENCE_KEY_ID, secret, now],
        )?;
    }
    tx.commit()?;
    Ok(())
}

pub fn load_pharmacy_evidence_keys(
    conn: &Connection,
) -> Result<Option<PharmacyEvidenceKeys>, DbError> {
    let secret: Option<String> = conn
        .query_row(
            "SELECT secret_material FROM pharmacy_evidence_keys WHERE id = ?1 LIMIT 1",
            params![EVIDENCE_KEY_ID],
            |r| r.get(0),
        )
        .optional()?;
    Ok(secret
        .as_deref()
        .and_then(PharmacyEvidenceKeys::from_secret))
}

pub fn require_pharmacy_evidence_keys(
    conn: &Connection,
    unavailable_message: &str,
) -> Result<PharmacyEvidenceKeys, PharmacyError> {
    load_pharmacy_evidence_keys(conn)?.ok_or_else(|| PharmacyError::PreconditionFailed {
        error_code: "PHARMACY_EVIDENCE_KEY_UNAVAILABLE",
        message: unavailable_message.to_string(),
        details: None,
    })
}

fn purpose_bytes(purpose: PharmacySecretPurpose) -> Vec<u8> {
    format!("puntovivo:pharmacy-secret:{}:v1", purpose.as_str()).into_bytes()
}

fn context_bytes(ctx: &PharmacySecretContext<'_>) -> Option<Vec<u8>> {
    if ctx.tenant_id.is_empty() || ctx.subject_id.is_empty() {
        return None;
    }
    serde_json::to_vec(&[
        "puntovivo:pharmacy-secret:v2",
        ctx.purpose.as_str(),
        ctx.tenant_id,
        ctx.subject_id,
    ])
    .ok()
}

fn normalize_sensitive_reference(value: &str) -> String {
    let nfkc: String = value.nfkc().collect();
    nfkc.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

fn hmac_digest(digest_key: &[u8; 32], domain: &[u8], reference: &str) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = <HmacSha256 as Mac>::new_from_slice(digest_key).expect("32-byte key");
    mac.update(domain);
    mac.update(b"\0");
    mac.update(normalize_sensitive_reference(reference).as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

pub fn digest_pharmacy_reference_v2(
    keys: &PharmacyEvidenceKeys,
    reference: &str,
    ctx: &PharmacySecretContext<'_>,
) -> Option<String> {
    let domain = context_bytes(ctx)?;
    Some(hmac_digest(&keys.digest, &domain, reference))
}

pub fn digest_pharmacy_reference_v1(
    keys: &PharmacyEvidenceKeys,
    reference: &str,
    purpose: PharmacySecretPurpose,
) -> String {
    let domain = purpose_bytes(purpose);
    hmac_digest(&keys.digest, &domain, reference)
}

pub fn seal_pharmacy_evidence_v2(
    keys: &PharmacyEvidenceKeys,
    payload: &Value,
    ctx: &PharmacySecretContext<'_>,
) -> Option<String> {
    let aad = context_bytes(ctx)?;
    let plaintext = serde_json::to_vec(payload).ok()?;
    let mut iv = [0u8; 12];
    rand::rngs::OsRng.fill_bytes(&mut iv);
    let cipher = Aes256Gcm::new_from_slice(&keys.encryption).expect("32-byte key");
    let nonce = Nonce::from_slice(&iv);
    let ct_with_tag = cipher
        .encrypt(
            nonce,
            Payload {
                msg: &plaintext,
                aad: &aad,
            },
        )
        .ok()?;
    if ct_with_tag.len() < 16 {
        return None;
    }
    let split = ct_with_tag.len() - 16;
    let ciphertext = &ct_with_tag[..split];
    let tag = &ct_with_tag[split..];
    Some(format!(
        "v2.{}.{}.{}.{}",
        ctx.purpose.as_str(),
        URL_SAFE_NO_PAD.encode(iv),
        URL_SAFE_NO_PAD.encode(tag),
        URL_SAFE_NO_PAD.encode(ciphertext)
    ))
}

fn decode_canonical_base64url(value: &str, expected_bytes: Option<usize>) -> Option<Vec<u8>> {
    if value.is_empty()
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return None;
    }
    let decoded = URL_SAFE_NO_PAD.decode(value).ok()?;
    if URL_SAFE_NO_PAD.encode(&decoded) != value {
        return None;
    }
    if let Some(len) = expected_bytes
        && decoded.len() != len
    {
        return None;
    }
    Some(decoded)
}

fn ct_eq_str(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

#[derive(Debug, Clone)]
pub struct OpenedEvidencePayload {
    pub reference: String,
    pub prescriber_name: Option<String>,
    pub prescriber_credential: Option<String>,
    pub buyer_document: Option<String>,
    pub notes: Option<String>,
}

impl OpenedEvidencePayload {
    pub fn field_value(&self, field: &str) -> Option<&str> {
        match field {
            "prescriberName" => self.prescriber_name.as_deref(),
            "prescriberCredential" => self.prescriber_credential.as_deref(),
            "buyerDocument" => self.buyer_document.as_deref(),
            _ => None,
        }
    }
}

pub fn open_pharmacy_evidence(
    keys: &PharmacyEvidenceKeys,
    sealed: &str,
    ctx: &PharmacySecretContext<'_>,
) -> Option<OpenedEvidencePayload> {
    if sealed.len() > MAX_SEALED_EVIDENCE_CHARACTERS {
        return None;
    }
    let parts: Vec<&str> = sealed.split('.').collect();
    if parts.len() != 5 {
        return None;
    }
    let (version, purpose, iv_b64, tag_b64, ct_b64) =
        (parts[0], parts[1], parts[2], parts[3], parts[4]);
    if (version != "v1" && version != "v2") || purpose != ctx.purpose.as_str() {
        return None;
    }
    let iv = decode_canonical_base64url(iv_b64, Some(12))?;
    let tag = decode_canonical_base64url(tag_b64, Some(16))?;
    let mut ciphertext = decode_canonical_base64url(ct_b64, None)?;
    ciphertext.extend_from_slice(&tag);

    let aad = if version == "v1" {
        purpose_bytes(ctx.purpose)
    } else {
        context_bytes(ctx)?
    };

    let cipher = Aes256Gcm::new_from_slice(&keys.encryption).expect("32-byte key");
    let nonce = Nonce::from_slice(&iv);
    let plaintext = cipher
        .decrypt(
            nonce,
            Payload {
                msg: &ciphertext,
                aad: &aad,
            },
        )
        .ok()?;

    let Value::Object(obj) = serde_json::from_slice::<Value>(&plaintext).ok()? else {
        return None;
    };
    let reference = obj.get("reference").and_then(Value::as_str)?.to_string();
    let parse_opt = |key: &str| -> Option<Option<String>> {
        match obj.get(key) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(s)) => Some(Some(s.clone())),
            _ => None,
        }
    };
    Some(OpenedEvidencePayload {
        reference,
        prescriber_name: parse_opt("prescriberName")?,
        prescriber_credential: parse_opt("prescriberCredential")?,
        buyer_document: parse_opt("buyerDocument")?,
        notes: parse_opt("notes")?,
    })
}

pub fn require_authentic_prescription_evidence(
    conn: &Connection,
    evidence: &StoredPrescriptionEvidence<'_>,
) -> Result<OpenedEvidencePayload, PharmacyError> {
    let keys =
        require_pharmacy_evidence_keys(conn, "Prescription evidence encryption is unavailable")?;
    let invalid = || PharmacyError::PreconditionFailed {
        error_code: "PHARMACY_EVIDENCE_INVALID",
        message: "Prescription evidence could not be authenticated".to_string(),
        details: None,
    };
    let payload = open_pharmacy_evidence(
        &keys,
        evidence.sealed_evidence,
        &PharmacySecretContext {
            purpose: PharmacySecretPurpose::Prescription,
            tenant_id: evidence.tenant_id,
            subject_id: evidence.id,
        },
    )
    .ok_or_else(invalid)?;
    let current_digest = digest_pharmacy_reference_v2(
        &keys,
        &payload.reference,
        &PharmacySecretContext {
            purpose: PharmacySecretPurpose::Prescription,
            tenant_id: evidence.tenant_id,
            subject_id: evidence.product_id,
        },
    )
    .ok_or_else(invalid)?;
    let legacy_digest = digest_pharmacy_reference_v1(
        &keys,
        &payload.reference,
        PharmacySecretPurpose::Prescription,
    );
    if !ct_eq_str(evidence.reference_digest, &current_digest)
        && !ct_eq_str(evidence.reference_digest, &legacy_digest)
    {
        return Err(invalid());
    }
    Ok(payload)
}

pub fn require_authentic_professional_credential(
    conn: &Connection,
    auth: &StoredProfessionalCredential<'_>,
) -> Result<OpenedEvidencePayload, PharmacyError> {
    let keys = require_pharmacy_evidence_keys(conn, "Pharmacy secret protection is unavailable")?;
    let invalid = || PharmacyError::PreconditionFailed {
        error_code: "PHARMACY_AUTHORIZATION_INVALID",
        message: "Professional authorization credential could not be authenticated".to_string(),
        details: None,
    };
    let payload = open_pharmacy_evidence(
        &keys,
        auth.sealed_credential,
        &PharmacySecretContext {
            purpose: PharmacySecretPurpose::ProfessionalCredential,
            tenant_id: auth.tenant_id,
            subject_id: auth.id,
        },
    )
    .ok_or_else(invalid)?;
    let current_digest = digest_pharmacy_reference_v2(
        &keys,
        &payload.reference,
        &PharmacySecretContext {
            purpose: PharmacySecretPurpose::ProfessionalCredential,
            tenant_id: auth.tenant_id,
            subject_id: auth.country_code,
        },
    )
    .ok_or_else(invalid)?;
    let legacy_digest = digest_pharmacy_reference_v1(
        &keys,
        &payload.reference,
        PharmacySecretPurpose::ProfessionalCredential,
    );
    if payload.notes.as_deref() != Some(auth.credential_type)
        || (!ct_eq_str(auth.credential_digest, &current_digest)
            && !ct_eq_str(auth.credential_digest, &legacy_digest))
    {
        return Err(invalid());
    }
    Ok(payload)
}

// ============================================================================
// Pharmacy Policy Engine
// ============================================================================

#[derive(Debug, Clone)]
pub struct PharmacyPolicyDecision {
    pub country_code: String,
    pub policy_version: String,
    pub effective_from: &'static str,
    pub classification: String,
    pub allowed: bool,
    pub error_code: Option<&'static str>,
    pub evidence_required: bool,
    pub professional_approval_required: bool,
    pub customer_required: bool,
    pub required_evidence_fields: &'static [&'static str],
    pub required_product_fields: &'static [&'static str],
}

pub fn resolve_pharmacy_policy(
    country_code: &str,
    business_date: &str,
    classification: &str,
    fne_authorized: bool,
) -> PharmacyPolicyDecision {
    if country_code == "CO" && "2026-09-01" <= business_date {
        return match classification {
            "otc" => PharmacyPolicyDecision {
                country_code: "CO".to_string(),
                policy_version: "co-pharmacy-v1-2026-09-01".to_string(),
                effective_from: "2026-09-01",
                classification: classification.to_string(),
                allowed: true,
                error_code: None,
                evidence_required: false,
                professional_approval_required: false,
                customer_required: false,
                required_evidence_fields: &[],
                required_product_fields: &["sanitaryRegistration"],
            },
            "prescription" => PharmacyPolicyDecision {
                country_code: "CO".to_string(),
                policy_version: "co-pharmacy-v1-2026-09-01".to_string(),
                effective_from: "2026-09-01",
                classification: classification.to_string(),
                allowed: true,
                error_code: None,
                evidence_required: true,
                professional_approval_required: true,
                customer_required: true,
                required_evidence_fields: &["prescriberName", "prescriberCredential"],
                required_product_fields: &["sanitaryRegistration"],
            },
            _ if fne_authorized => PharmacyPolicyDecision {
                country_code: "CO".to_string(),
                policy_version: "co-pharmacy-fne-v1-2026-11-27".to_string(),
                effective_from: "2026-09-01",
                classification: classification.to_string(),
                allowed: true,
                error_code: None,
                evidence_required: true,
                professional_approval_required: true,
                customer_required: true,
                required_evidence_fields: &[
                    "prescriberName",
                    "prescriberCredential",
                    "buyerDocument",
                ],
                required_product_fields: &["sanitaryRegistration"],
            },
            _ => PharmacyPolicyDecision {
                country_code: "CO".to_string(),
                policy_version: "co-pharmacy-v1-2026-09-01".to_string(),
                effective_from: "2026-09-01",
                classification: classification.to_string(),
                allowed: false,
                error_code: Some("PHARMACY_CONTROLLED_NOT_ENABLED"),
                evidence_required: true,
                professional_approval_required: true,
                customer_required: true,
                required_evidence_fields: &[
                    "prescriberName",
                    "prescriberCredential",
                    "buyerDocument",
                ],
                required_product_fields: &["sanitaryRegistration"],
            },
        };
    }

    let allowed = classification == "otc";
    PharmacyPolicyDecision {
        country_code: country_code.to_string(),
        policy_version: format!("generic-otc-only-v1:{country_code}"),
        effective_from: "1970-01-01",
        classification: classification.to_string(),
        allowed,
        error_code: if allowed {
            None
        } else {
            Some("PHARMACY_POLICY_UNAVAILABLE")
        },
        evidence_required: !allowed,
        professional_approval_required: !allowed,
        customer_required: !allowed,
        required_evidence_fields: &[],
        required_product_fields: &[],
    }
}

pub struct PolicyProfileCheck<'a> {
    pub classification: &'a str,
    pub sanitary_registration: Option<&'a str>,
    pub registration_expires_at: Option<&'a str>,
    pub registration_inactive: bool,
}

pub fn pharmacy_product_policy_block_code(
    decision: &PharmacyPolicyDecision,
    profile: &PolicyProfileCheck<'_>,
    business_date: &str,
) -> Option<&'static str> {
    if !decision.allowed {
        return Some(decision.error_code.unwrap_or("PHARMACY_POLICY_UNAVAILABLE"));
    }
    if decision
        .required_product_fields
        .contains(&"sanitaryRegistration")
        && profile
            .sanitary_registration
            .map(str::trim)
            .is_none_or(str::is_empty)
    {
        return Some("PHARMACY_PRODUCT_REGISTRATION_REQUIRED");
    }
    if profile.registration_expires_at.is_some()
        && is_calendar_date_expired(profile.registration_expires_at, business_date)
    {
        return Some("PHARMACY_PRODUCT_REGISTRATION_EXPIRED");
    }
    if profile.registration_inactive {
        return Some("PHARMACY_PRODUCT_REGISTRATION_INACTIVE");
    }
    None
}

pub fn assert_pharmacy_product_policy(
    profile: &PolicyProfileCheck<'_>,
    country_code: &str,
    business_date: &str,
    customer_id: Option<&str>,
    fne_authorized: bool,
) -> Result<PharmacyPolicyDecision, PharmacyError> {
    let decision = resolve_pharmacy_policy(
        country_code,
        business_date,
        profile.classification,
        fne_authorized,
    );
    if let Some(code) = pharmacy_product_policy_block_code(&decision, profile, business_date) {
        let message = match code {
            "PHARMACY_PRODUCT_REGISTRATION_REQUIRED" => "A sanitary registration is required",
            "PHARMACY_PRODUCT_REGISTRATION_EXPIRED" => "The sanitary registration is expired",
            "PHARMACY_PRODUCT_REGISTRATION_INACTIVE" => {
                "The INVIMA catalog marks this sanitary registration as expired, cancelled or suspended"
            }
            _ => "The effective pharmacy policy blocks this product",
        };
        return Err(PharmacyError::PreconditionFailed {
            error_code: code,
            message: message.to_string(),
            details: None,
        });
    }
    if decision.customer_required && customer_id.is_none() {
        return Err(PharmacyError::PreconditionFailed {
            error_code: "PHARMACY_CUSTOMER_REQUIRED",
            message: "A customer is required by the pharmacy policy".to_string(),
            details: None,
        });
    }
    Ok(decision)
}

// ============================================================================
// Operational State & Lot Event Helpers
// ============================================================================

pub fn has_pharmacy_operational_data(conn: &Connection, tenant_id: &str) -> Result<bool, DbError> {
    let queries = [
        "SELECT 1 FROM pharmacy_product_profiles WHERE tenant_id = ?1 LIMIT 1",
        "SELECT 1 FROM pharmacy_professional_authorizations WHERE tenant_id = ?1 LIMIT 1",
        "SELECT 1 FROM pharmacy_prescription_evidence WHERE tenant_id = ?1 LIMIT 1",
        "SELECT 1 FROM pharmacy_recalls WHERE tenant_id = ?1 LIMIT 1",
        "SELECT 1 FROM pharmacy_environmental_logs WHERE tenant_id = ?1 LIMIT 1",
        "SELECT 1 FROM pharmacy_invima_catalog WHERE tenant_id = ?1 LIMIT 1",
        "SELECT 1 FROM pharmacy_fne_authorizations WHERE tenant_id = ?1 LIMIT 1",
        "SELECT 1 FROM pharmacy_lot_fractionations WHERE tenant_id = ?1 LIMIT 1",
        "SELECT 1 FROM pharmacy_fne_ledger WHERE tenant_id = ?1 LIMIT 1",
        "SELECT 1 FROM pharmacy_customer_allergies WHERE tenant_id = ?1 LIMIT 1",
    ];
    for sql in queries {
        let found: Option<i64> = conn
            .query_row(sql, params![tenant_id], |r| r.get(0))
            .optional()?;
        if found.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

pub struct InventoryLotEventSnapshot<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub product_id: &'a str,
    pub lot_id: &'a str,
    pub event_type: &'a str,
    pub previous_status: Option<&'a str>,
    pub next_status: &'a str,
    pub quantity_snapshot: f64,
    pub reason: &'a str,
    pub reference_type: Option<&'a str>,
    pub reference_id: Option<&'a str>,
    pub actor_id: &'a str,
    pub occurred_at: &'a str,
}

pub fn write_inventory_lot_event_in_tx(
    tx: &Transaction<'_>,
    meta: &PharmacyCommandMeta<'_>,
    snapshot: &InventoryLotEventSnapshot<'_>,
) -> Result<String, DbError> {
    let id = nanoid_21();
    tx.execute(
        "INSERT INTO inventory_lot_events (
            id, tenant_id, site_id, product_id, lot_id, event_type,
            previous_status, next_status, quantity_snapshot, reason,
            reference_type, reference_id, actor_id, occurred_at, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
        params![
            id,
            snapshot.tenant_id,
            snapshot.site_id,
            snapshot.product_id,
            snapshot.lot_id,
            snapshot.event_type,
            snapshot.previous_status,
            snapshot.next_status,
            snapshot.quantity_snapshot,
            snapshot.reason,
            snapshot.reference_type,
            snapshot.reference_id,
            snapshot.actor_id,
            snapshot.occurred_at,
        ],
    )?;
    let mut data = Map::new();
    data.insert("id".to_string(), json!(id));
    data.insert("tenantId".to_string(), json!(snapshot.tenant_id));
    data.insert("siteId".to_string(), json!(snapshot.site_id));
    data.insert("productId".to_string(), json!(snapshot.product_id));
    data.insert("lotId".to_string(), json!(snapshot.lot_id));
    data.insert("eventType".to_string(), json!(snapshot.event_type));
    data.insert(
        "previousStatus".to_string(),
        json!(snapshot.previous_status),
    );
    data.insert("nextStatus".to_string(), json!(snapshot.next_status));
    data.insert(
        "quantitySnapshot".to_string(),
        json!(snapshot.quantity_snapshot),
    );
    data.insert("reason".to_string(), json!(snapshot.reason));
    if let Some(rt) = snapshot.reference_type {
        data.insert("referenceType".to_string(), json!(rt));
    }
    if let Some(ri) = snapshot.reference_id {
        data.insert("referenceId".to_string(), json!(ri));
    }
    data.insert("actorId".to_string(), json!(snapshot.actor_id));
    data.insert("occurredAt".to_string(), json!(snapshot.occurred_at));

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id: meta.tenant_id,
            entity_type: "inventory_lot_events",
            entity_id: &id,
            operation: "create",
            data: &Value::Object(data),
            device_id: Some(meta.device_id),
            idempotency_key: Some(meta.idempotency_key),
            operation_id: Some(meta.operation_id),
        },
    )?;
    Ok(id)
}

#[derive(Debug, Clone)]
pub struct InventoryLotEventHistoryRow {
    pub event_type: String,
    pub previous_status: Option<String>,
    pub next_status: String,
    pub reference_type: Option<String>,
    pub reference_id: Option<String>,
}

pub fn read_lot_events_page_newest_first(
    conn: &Connection,
    tenant_id: &str,
    lot_id: &str,
    offset: i64,
) -> Result<Vec<InventoryLotEventHistoryRow>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT event_type, previous_status, next_status, reference_type, reference_id
         FROM inventory_lot_events
         WHERE tenant_id = ?1 AND lot_id = ?2
         ORDER BY occurred_at DESC, rowid DESC
         LIMIT ?3 OFFSET ?4",
    )?;
    let rows = stmt
        .query_map(
            params![tenant_id, lot_id, LOT_EVENT_HISTORY_PAGE_SIZE, offset],
            |r| {
                Ok(InventoryLotEventHistoryRow {
                    event_type: r.get(0)?,
                    previous_status: r.get(1)?,
                    next_status: r.get(2)?,
                    reference_type: r.get(3)?,
                    reference_id: r.get(4)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

// ============================================================================
// Allergy Matcher (exact mirror of allergy-match.ts)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AllergyMatch {
    Ingredient,
    Family,
}

const ALLERGY_MODIFIERS: &[&str] = &[
    "sodico",
    "sodica",
    "potasico",
    "potasica",
    "calcico",
    "calcica",
    "magnesico",
    "magnesica",
    "trihidrato",
    "dihidrato",
    "monohidrato",
    "hemihidrato",
    "anhidro",
    "anhidra",
    "clorhidrato",
    "hidrocloruro",
    "hcl",
    "bromhidrato",
    "maleato",
    "tartrato",
    "succinato",
    "besilato",
    "mesilato",
    "fosfato",
    "acetato",
    "citrato",
    "fumarato",
    "valerato",
    "propionato",
    "dipropionato",
    "acido",
    "de",
    "del",
];

fn allergy_synonym(word: &str) -> &str {
    match word {
        "paracetamol" => "acetaminofen",
        "metamizol" => "dipirona",
        "aspirina" => "acetilsalicilico",
        "cotrimoxazol" => "sulfametoxazol",
        _ => word,
    }
}

fn allergy_family_index(word: &str) -> Option<usize> {
    match word {
        // Family 0: beta-lactams (penicillins + cephalosporins)
        "betalactamico"
        | "betalactamicos"
        | "penicilina"
        | "penicilinas"
        | "cefalosporina"
        | "cefalosporinas"
        | "amoxicilina"
        | "ampicilina"
        | "bencilpenicilina"
        | "cloxacilina"
        | "dicloxacilina"
        | "fenoximetilpenicilina"
        | "flucloxacilina"
        | "oxacilina"
        | "piperacilina"
        | "sultamicilina"
        | "cefaclor"
        | "cefadroxilo"
        | "cefalexina"
        | "cefalotina"
        | "cefazolina"
        | "cefdinir"
        | "cefditoren"
        | "cefepima"
        | "cefepime"
        | "cefixima"
        | "cefotaxima"
        | "cefpodoxima"
        | "cefprozilo"
        | "cefradina"
        | "ceftazidima"
        | "ceftibuteno"
        | "ceftriaxona"
        | "cefuroxima" => Some(0),
        // Family 1: sulfonamides
        "sulfa" | "sulfas" | "sulfamida" | "sulfamidas" | "sulfonamida" | "sulfonamidas"
        | "sulfacetamida" | "sulfadiazina" | "sulfadoxina" | "sulfametoxazol" | "sulfasalazina"
        | "sulfisoxazol" => Some(1),
        // Family 2: NSAIDs / AINEs
        "aine" | "aines" | "antiinflamatorio" | "antiinflamatorios" | "aceclofenaco"
        | "acetilsalicilico" | "celecoxib" | "clonixinato" | "dexibuprofeno" | "dexketoprofeno"
        | "diclofenaco" | "dipirona" | "etodolaco" | "etoricoxib" | "flurbiprofeno"
        | "ibuprofeno" | "indometacina" | "ketoprofeno" | "ketorolaco" | "lornoxicam"
        | "mefenamico" | "meloxicam" | "naproxeno" | "nimesulida" | "piroxicam" | "sulindaco"
        | "tenoxicam" => Some(2),
        _ => None,
    }
}

fn substance_words(value: &str) -> Vec<String> {
    let folded = fold_diacritics_lower(value);
    let words: Vec<String> = folded
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| w.len() >= 3)
        .map(ToString::to_string)
        .collect();
    let base: Vec<String> = words
        .iter()
        .filter(|w| !ALLERGY_MODIFIERS.contains(&w.as_str()))
        .cloned()
        .collect();
    let chosen = if base.is_empty() { words } else { base };
    chosen
        .into_iter()
        .map(|w| allergy_synonym(&w).to_string())
        .collect()
}

fn split_allergy_components(value: &str) -> Vec<String> {
    // Splits on `+`, `/`, `,`, `;` or `\s(y|con)\s` case-insensitively.
    let mut parts = Vec::new();
    let mut current = String::new();
    let chars: Vec<char> = value.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if matches!(ch, '+' | '/' | ',' | ';') {
            if !current.trim().is_empty() {
                parts.push(current.clone());
            }
            current.clear();
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            // Check ` y ` or ` con `
            if i + 2 < chars.len()
                && chars[i + 1].eq_ignore_ascii_case(&'y')
                && chars[i + 2].is_whitespace()
            {
                if !current.trim().is_empty() {
                    parts.push(current.clone());
                }
                current.clear();
                i += 3;
                continue;
            }
            if i + 4 < chars.len()
                && chars[i + 1].eq_ignore_ascii_case(&'c')
                && chars[i + 2].eq_ignore_ascii_case(&'o')
                && chars[i + 3].eq_ignore_ascii_case(&'n')
                && chars[i + 4].is_whitespace()
            {
                if !current.trim().is_empty() {
                    parts.push(current.clone());
                }
                current.clear();
                i += 5;
                continue;
            }
        }
        current.push(ch);
        i += 1;
    }
    if !current.trim().is_empty() {
        parts.push(current);
    }
    parts
}

pub fn match_allergy(
    medicine_ingredient: Option<&str>,
    allergy_ingredient: &str,
) -> Option<AllergyMatch> {
    let med = medicine_ingredient?;
    if med.is_empty() {
        return None;
    }
    let compact = |v: &str| -> String {
        fold_diacritics_lower(v)
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect()
    };
    if compact(med) == compact(allergy_ingredient) {
        return Some(AllergyMatch::Ingredient);
    }

    let medicine_words = substance_words(med);
    let medicine_joined = medicine_words.join(" ");
    let same_substance = split_allergy_components(allergy_ingredient)
        .iter()
        .any(|component| {
            let words = substance_words(component);
            if words.is_empty() {
                return false;
            }
            if words.join(" ") == medicine_joined {
                return true;
            }
            words
                .iter()
                .all(|w| w.len() >= 4 && medicine_words.contains(w))
        });
    if same_substance {
        return Some(AllergyMatch::Ingredient);
    }

    let medicine_families: HashSet<usize> = medicine_words
        .iter()
        .filter_map(|w| allergy_family_index(w))
        .collect();
    let same_family = substance_words(allergy_ingredient)
        .iter()
        .filter_map(|w| allergy_family_index(w))
        .any(|f| medicine_families.contains(&f));
    if same_family {
        Some(AllergyMatch::Family)
    } else {
        None
    }
}

// ============================================================================
// 1. pharmacy.context
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PharmacyContextView {
    pub country_code: String,
    pub business_date: String,
    pub can_approve_evidence: bool,
    pub approval_capability_error_code: Option<&'static str>,
    pub fne_enabled: bool,
    pub fne_resolution_number: Option<String>,
    pub has_operational_data: bool,
}

pub fn get_pharmacy_context(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    site_id: Option<&str>,
) -> Result<PharmacyContextView, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let capability = inspect_pharmacy_approval_capability(
        conn,
        tenant_id,
        user_id,
        site_id,
        &clock.country_code,
        &clock.business_date,
    )?;
    let active_fne = find_effective_fne_authorization(
        conn,
        tenant_id,
        site_id,
        &clock.country_code,
        &clock.business_date,
    )?;
    let has_data = has_pharmacy_operational_data(conn, tenant_id)?;
    Ok(PharmacyContextView {
        country_code: clock.country_code,
        business_date: clock.business_date,
        can_approve_evidence: capability.authorization.is_some(),
        approval_capability_error_code: capability.error_code,
        fne_enabled: active_fne.is_some(),
        fne_resolution_number: active_fne.map(|f| f.resolution_number),
        has_operational_data: has_data,
    })
}

// ============================================================================
// 2. pharmacy.checkoutRequirements
// ============================================================================

#[derive(Debug, Clone)]
pub struct CheckoutRequirementLineInput {
    pub product_id: String,
    pub quantity: f64,
    pub unit_equivalence: f64,
}

#[derive(Debug, Clone)]
pub struct CheckoutRequirementsInput {
    pub customer_id: Option<String>,
    pub items: Vec<CheckoutRequirementLineInput>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NextLotHintView {
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub days_to_expiry: Option<i64>,
    pub near_expiry: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EligibleEvidenceSummaryView {
    pub id: String,
    pub authorized_quantity: f64,
    pub dispensed_quantity: f64,
    pub valid_from: String,
    pub expires_at: String,
    pub status: &'static str,
    pub remaining_quantity: f64,
    pub approver_name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReapprovalEvidenceItemView {
    pub id: String,
    pub reason_code: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductCheckoutRequirementView {
    pub product_id: String,
    pub product_name: String,
    pub classification: String,
    pub requested_quantity: f64,
    pub policy_version: String,
    pub evidence_required: bool,
    pub professional_approval_required: bool,
    pub customer_required: bool,
    pub next_lot: Option<NextLotHintView>,
    pub blocked_error_code: Option<&'static str>,
    pub eligible_evidence: Vec<EligibleEvidenceSummaryView>,
    pub reapproval_evidence: Vec<ReapprovalEvidenceItemView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind")]
pub enum PharmacySafetyAlertView {
    #[serde(rename = "duplicate_active_ingredient", rename_all = "camelCase")]
    DuplicateActiveIngredient {
        severity: &'static str,
        active_ingredient: String,
        product_ids: Vec<String>,
        product_names: Vec<String>,
    },
    #[serde(rename = "customer_allergy", rename_all = "camelCase")]
    CustomerAllergy {
        #[serde(rename = "match")]
        match_kind: AllergyMatch,
        severity: String,
        active_ingredient: String,
        product_id: String,
        product_name: String,
    },
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutRequirementsView {
    pub country_code: String,
    pub business_date: String,
    pub fne_enabled: bool,
    pub customer_valid: Option<bool>,
    pub can_approve_evidence: bool,
    pub requirements: Vec<ProductCheckoutRequirementView>,
    pub safety_alerts: Vec<PharmacySafetyAlertView>,
    pub ready: bool,
}

struct SellableLotRow {
    product_id: String,
    lot_number: String,
    expires_at: Option<String>,
    on_hand: f64,
    received_at: String,
    id: String,
}

fn list_sellable_lots(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_ids: &[String],
    clock: &TenantBusinessClock,
) -> Result<Vec<SellableLotRow>, DbError> {
    if product_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids_json = serde_json::to_string(product_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT product_id, lot_number, expires_at, on_hand, received_at, id
         FROM inventory_lots
         WHERE tenant_id = ?1
           AND site_id = ?2
           AND product_id IN (SELECT value FROM json_each(?3))
           AND status = 'active'
           AND on_hand > 0",
    )?;
    let mut rows: Vec<SellableLotRow> = stmt
        .query_map(params![tenant_id, site_id, ids_json], |r| {
            Ok(SellableLotRow {
                product_id: r.get(0)?,
                lot_number: r.get(1)?,
                expires_at: r.get(2)?,
                on_hand: r.get(3)?,
                received_at: r.get(4)?,
                id: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    rows.retain(|r| {
        !is_lot_expired_at(
            r.expires_at.as_deref(),
            &clock.now_iso,
            Some(&clock.business_date),
        )
    });
    rows.sort_by(|a, b| match (&a.expires_at, &b.expires_at) {
        (Some(ea), Some(eb)) => ea
            .cmp(eb)
            .then(a.received_at.cmp(&b.received_at))
            .then(a.id.cmp(&b.id)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.received_at.cmp(&b.received_at).then(a.id.cmp(&b.id)),
    });
    Ok(rows)
}

fn resolve_next_lot_hints_with_clock(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_ids: &[String],
    clock: &TenantBusinessClock,
) -> Result<HashMap<String, NextLotHintView>, DbError> {
    let mut hints = HashMap::new();
    if product_ids.is_empty() {
        return Ok(hints);
    }
    let near_expiry_days = resolve_expiry_discount_tiers(conn, tenant_id)
        .ok()
        .and_then(|tiers| tiers.iter().map(|t| t.max_days).max())
        .unwrap_or(0);
    let lots = list_sellable_lots(conn, tenant_id, site_id, product_ids, clock)?;
    for lot in lots {
        if hints.contains_key(&lot.product_id) {
            continue;
        }
        let days = days_until_lot_expiry(
            lot.expires_at.as_deref(),
            &clock.now_iso,
            Some(&clock.business_date),
        );
        let near_expiry = days.is_some_and(|d| d <= near_expiry_days);
        hints.insert(
            lot.product_id,
            NextLotHintView {
                lot_number: lot.lot_number,
                expires_at: lot.expires_at,
                days_to_expiry: days,
                near_expiry,
            },
        );
    }
    Ok(hints)
}

pub fn get_pharmacy_checkout_requirements(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    input: &CheckoutRequirementsInput,
) -> Result<CheckoutRequirementsView, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;

    let mut unique_ids = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut requested_by_product: HashMap<String, f64> = HashMap::new();
    for item in &input.items {
        if seen_ids.insert(item.product_id.clone()) {
            unique_ids.push(item.product_id.clone());
        }
        let prev = requested_by_product
            .get(&item.product_id)
            .copied()
            .unwrap_or(0.0);
        requested_by_product.insert(
            item.product_id.clone(),
            round_pharmacy_qty(prev + item.quantity * item.unit_equivalence),
        );
    }

    struct ProfileRow {
        product_id: String,
        product_name: String,
        active_ingredient: Option<String>,
        generic_name: Option<String>,
        classification: String,
        sanitary_registration: Option<String>,
        registration_expires_at: Option<String>,
        cum_code: Option<String>,
        registration_inactive: bool,
    }

    let ids_json = serde_json::to_string(&unique_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT p.id, p.name, pp.active_ingredient, pp.generic_name, pp.classification,
                pp.sanitary_registration, pp.registration_expires_at, pp.cum_code
         FROM products p
         INNER JOIN pharmacy_product_profiles pp
           ON pp.product_id = p.id AND pp.tenant_id = ?1
         WHERE p.tenant_id = ?1
           AND p.is_active = 1
           AND p.id IN (SELECT value FROM json_each(?2))",
    )?;
    let mut raw_profiles: Vec<ProfileRow> = stmt
        .query_map(params![tenant_id, ids_json], |r| {
            Ok(ProfileRow {
                product_id: r.get(0)?,
                product_name: r.get(1)?,
                active_ingredient: r.get(2)?,
                generic_name: r.get(3)?,
                classification: r.get(4)?,
                sanitary_registration: r.get(5)?,
                registration_expires_at: r.get(6)?,
                cum_code: r.get(7)?,
                registration_inactive: false,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let lookup_profiles: Vec<InvimaRegistrationLookup<'_>> = raw_profiles
        .iter()
        .map(|p| InvimaRegistrationLookup {
            product_id: &p.product_id,
            cum_code: p.cum_code.as_deref(),
            sanitary_registration: p.sanitary_registration.as_deref(),
        })
        .collect();
    let inactive_regs =
        find_inactive_invima_registration_product_ids(conn, tenant_id, &lookup_profiles)?;
    for p in &mut raw_profiles {
        p.registration_inactive = inactive_regs.contains(&p.product_id);
    }

    let mut by_product: HashMap<String, ProfileRow> = raw_profiles
        .into_iter()
        .map(|p| (p.product_id.clone(), p))
        .collect();
    let mut profiles: Vec<ProfileRow> = Vec::new();
    for pid in &unique_ids {
        if let Some(p) = by_product.remove(pid) {
            profiles.push(p);
        }
    }

    let customer_is_valid = if let Some(cid) = input.customer_id.as_deref() {
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM customers
                 WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 AND privacy_status = 'active'
                 LIMIT 1",
                params![cid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        found.is_some()
    } else {
        false
    };

    let fne_auth = find_effective_fne_authorization(
        conn,
        tenant_id,
        Some(site_id),
        &clock.country_code,
        &clock.business_date,
    )?;
    let fne_enabled = fne_auth.is_some();

    struct ReqContext {
        profile_idx: usize,
        decision: PharmacyPolicyDecision,
        block_code: Option<&'static str>,
    }

    let req_contexts: Vec<ReqContext> = profiles
        .iter()
        .enumerate()
        .map(|(idx, profile)| {
            let decision = resolve_pharmacy_policy(
                &clock.country_code,
                &clock.business_date,
                &profile.classification,
                fne_enabled,
            );
            let effective_customer = if customer_is_valid {
                input.customer_id.as_deref()
            } else {
                None
            };
            let block_code = pharmacy_product_policy_block_code(
                &decision,
                &PolicyProfileCheck {
                    classification: &profile.classification,
                    sanitary_registration: profile.sanitary_registration.as_deref(),
                    registration_expires_at: profile.registration_expires_at.as_deref(),
                    registration_inactive: profile.registration_inactive,
                },
                &clock.business_date,
            )
            .or_else(|| {
                if decision.customer_required && effective_customer.is_none() {
                    Some("PHARMACY_CUSTOMER_REQUIRED")
                } else {
                    None
                }
            });
            ReqContext {
                profile_idx: idx,
                decision,
                block_code,
            }
        })
        .collect();

    let mut evidence_by_product: HashMap<String, Vec<EligibleEvidenceSummaryView>> = HashMap::new();
    let mut eligible_evidence_ids: HashSet<String> = HashSet::new();
    let mut selection_limit_products: HashSet<String> = HashSet::new();
    let mut authenticated_auth_ids: HashSet<String> = HashSet::new();
    let mut remaining_selection_slots = MAX_PHARMACY_EVIDENCE_IDS_PER_SALE;

    if customer_is_valid && let Some(cid) = input.customer_id.as_deref() {
        for rc in &req_contexts {
            if rc.block_code.is_some() || !rc.decision.evidence_required {
                continue;
            }
            let profile = &profiles[rc.profile_idx];
            let requested_qty = requested_by_product
                .get(&profile.product_id)
                .copied()
                .unwrap_or(0.0);
            let limit = (remaining_selection_slots + 1) as i64;
            let mut ev_stmt = conn.prepare_cached(
                "SELECT e.id, e.tenant_id, e.product_id, e.reference_digest, e.sealed_evidence,
                        e.authorized_quantity, e.dispensed_quantity, e.valid_from, e.expires_at,
                        a.id, a.tenant_id, a.country_code, a.credential_type,
                        a.credential_digest, a.sealed_credential, u.name
                 FROM pharmacy_prescription_evidence e
                 INNER JOIN pharmacy_professional_authorizations a
                   ON a.id = e.approval_authorization_id
                  AND a.tenant_id = ?1
                  AND a.user_id = e.approved_by
                  AND a.country_code = ?2
                  AND a.status = 'active'
                  AND a.valid_from <= ?3
                  AND (a.valid_until IS NULL OR a.valid_until >= ?3)
                  AND (a.site_id IS NULL OR a.site_id = ?4)
                 INNER JOIN users u
                   ON u.id = a.user_id AND u.tenant_id = ?1 AND u.is_active = 1
                 WHERE e.tenant_id = ?1
                   AND e.product_id = ?5
                   AND e.customer_id = ?6
                   AND e.country_code = ?2
                   AND e.policy_version = ?7
                   AND e.status = 'approved'
                   AND e.valid_from <= ?3
                   AND e.expires_at >= ?3
                   AND e.dispensed_quantity < e.authorized_quantity
                 ORDER BY e.expires_at ASC, e.created_at ASC, e.id ASC
                 LIMIT ?8",
            )?;
            struct EligibleRow {
                id: String,
                tenant_id: String,
                product_id: String,
                reference_digest: String,
                sealed_evidence: String,
                authorized_quantity: f64,
                dispensed_quantity: f64,
                valid_from: String,
                expires_at: String,
                auth_id: String,
                auth_tenant_id: String,
                auth_country_code: String,
                auth_credential_type: String,
                auth_credential_digest: String,
                auth_sealed_credential: String,
                approver_name: String,
            }
            let rows: Vec<EligibleRow> = ev_stmt
                .query_map(
                    params![
                        tenant_id,
                        clock.country_code,
                        clock.business_date,
                        site_id,
                        profile.product_id,
                        cid,
                        rc.decision.policy_version,
                        limit,
                    ],
                    |r| {
                        Ok(EligibleRow {
                            id: r.get(0)?,
                            tenant_id: r.get(1)?,
                            product_id: r.get(2)?,
                            reference_digest: r.get(3)?,
                            sealed_evidence: r.get(4)?,
                            authorized_quantity: r.get(5)?,
                            dispensed_quantity: r.get(6)?,
                            valid_from: r.get(7)?,
                            expires_at: r.get(8)?,
                            auth_id: r.get(9)?,
                            auth_tenant_id: r.get(10)?,
                            auth_country_code: r.get(11)?,
                            auth_credential_type: r.get(12)?,
                            auth_credential_digest: r.get(13)?,
                            auth_sealed_credential: r.get(14)?,
                            approver_name: r.get(15)?,
                        })
                    },
                )?
                .collect::<Result<Vec<_>, _>>()?;

            let mut eligible = Vec::new();
            let mut covered_qty = 0.0;
            for row in rows {
                if covered_qty + QUANTITY_EPSILON >= requested_qty {
                    break;
                }
                if remaining_selection_slots == 0 {
                    selection_limit_products.insert(profile.product_id.clone());
                    break;
                }
                require_authentic_prescription_evidence(
                    conn,
                    &StoredPrescriptionEvidence {
                        id: &row.id,
                        tenant_id: &row.tenant_id,
                        product_id: &row.product_id,
                        reference_digest: &row.reference_digest,
                        sealed_evidence: &row.sealed_evidence,
                    },
                )?;
                if !authenticated_auth_ids.contains(&row.auth_id) {
                    require_authentic_professional_credential(
                        conn,
                        &StoredProfessionalCredential {
                            id: &row.auth_id,
                            tenant_id: &row.auth_tenant_id,
                            country_code: &row.auth_country_code,
                            credential_type: &row.auth_credential_type,
                            credential_digest: &row.auth_credential_digest,
                            sealed_credential: &row.auth_sealed_credential,
                        },
                    )?;
                    authenticated_auth_ids.insert(row.auth_id.clone());
                }
                let remaining_qty =
                    round_pharmacy_qty(row.authorized_quantity - row.dispensed_quantity);
                eligible_evidence_ids.insert(row.id.clone());
                eligible.push(EligibleEvidenceSummaryView {
                    id: row.id,
                    authorized_quantity: row.authorized_quantity,
                    dispensed_quantity: row.dispensed_quantity,
                    valid_from: row.valid_from,
                    expires_at: row.expires_at,
                    status: "approved",
                    remaining_quantity: remaining_qty,
                    approver_name: row.approver_name,
                });
                remaining_selection_slots -= 1;
                covered_qty = round_pharmacy_qty(covered_qty + remaining_qty);
            }
            evidence_by_product.insert(profile.product_id.clone(), eligible);
        }
    }

    // Re-approval recovery scan
    let mut reapproval_by_product: HashMap<String, Vec<ReapprovalEvidenceItemView>> =
        HashMap::new();
    let mut remaining_reapproval_slots = MAX_PHARMACY_EVIDENCE_IDS_PER_SALE;
    if customer_is_valid && let Some(cid) = input.customer_id.as_deref() {
        for rc in &req_contexts {
            let profile = &profiles[rc.profile_idx];
            if rc.block_code.is_some()
                || !rc.decision.evidence_required
                || selection_limit_products.contains(&profile.product_id)
                || remaining_reapproval_slots == 0
            {
                continue;
            }
            let requested_qty = requested_by_product
                .get(&profile.product_id)
                .copied()
                .unwrap_or(0.0);
            let eligible_list = evidence_by_product.get(&profile.product_id);
            let eligible_qty: f64 = eligible_list
                .map(|list| {
                    list.iter()
                        .fold(0.0, |s, e| round_pharmacy_qty(s + e.remaining_quantity))
                })
                .unwrap_or(0.0);
            if eligible_qty + QUANTITY_EPSILON >= requested_qty {
                continue;
            }
            let scan_limit =
                (MAX_PHARMACY_EVIDENCE_IDS_PER_SALE + eligible_list.map_or(0, Vec::len) + 1) as i64;
            let mut re_stmt = conn.prepare_cached(
                "SELECT e.id, e.tenant_id, e.product_id, e.reference_digest, e.sealed_evidence,
                        e.authorized_quantity, e.dispensed_quantity,
                        a.id, a.tenant_id, a.user_id, u.is_active, a.site_id, a.country_code,
                        a.credential_type, a.credential_digest, a.sealed_credential,
                        a.valid_from, a.valid_until, a.status
                 FROM pharmacy_prescription_evidence e
                 LEFT JOIN pharmacy_professional_authorizations a
                   ON a.id = e.approval_authorization_id
                  AND a.tenant_id = ?1
                  AND a.user_id = e.approved_by
                  AND a.country_code = e.country_code
                 LEFT JOIN users u
                   ON u.id = a.user_id AND u.tenant_id = ?1
                 WHERE e.tenant_id = ?1
                   AND e.product_id = ?2
                   AND e.customer_id = ?3
                   AND e.country_code = ?4
                   AND e.policy_version = ?5
                   AND e.status = 'approved'
                   AND e.valid_from <= ?6
                   AND e.expires_at >= ?6
                   AND e.dispensed_quantity < e.authorized_quantity
                 ORDER BY e.expires_at ASC, e.created_at ASC, e.id ASC
                 LIMIT ?7",
            )?;
            struct ReapprovalRow {
                id: String,
                tenant_id: String,
                product_id: String,
                reference_digest: String,
                sealed_evidence: String,
                authorized_quantity: f64,
                dispensed_quantity: f64,
                auth: Option<PharmacyAuthorizationSnapshot>,
            }
            let rows: Vec<ReapprovalRow> = re_stmt
                .query_map(
                    params![
                        tenant_id,
                        profile.product_id,
                        cid,
                        clock.country_code,
                        rc.decision.policy_version,
                        clock.business_date,
                        scan_limit,
                    ],
                    |r| {
                        let auth_id: Option<String> = r.get(7)?;
                        let auth_tenant: Option<String> = r.get(8)?;
                        let auth_user: Option<String> = r.get(9)?;
                        let auth_user_active: Option<i64> = r.get(10)?;
                        let auth_site: Option<String> = r.get(11)?;
                        let auth_country: Option<String> = r.get(12)?;
                        let auth_cred_type: Option<String> = r.get(13)?;
                        let auth_cred_digest: Option<String> = r.get(14)?;
                        let auth_sealed: Option<String> = r.get(15)?;
                        let auth_vf: Option<String> = r.get(16)?;
                        let auth_vu: Option<String> = r.get(17)?;
                        let auth_status: Option<String> = r.get(18)?;
                        let auth = match (
                            auth_id,
                            auth_tenant,
                            auth_user,
                            auth_country,
                            auth_cred_type,
                            auth_cred_digest,
                            auth_sealed,
                            auth_vf,
                            auth_status,
                        ) {
                            (
                                Some(id),
                                Some(tenant_id),
                                Some(user_id),
                                Some(country_code),
                                Some(credential_type),
                                Some(credential_digest),
                                Some(sealed_credential),
                                Some(valid_from),
                                Some(status),
                            ) => Some(PharmacyAuthorizationSnapshot {
                                id,
                                tenant_id,
                                user_id,
                                user_is_active: auth_user_active.map(|v| v != 0),
                                site_id: auth_site,
                                country_code,
                                credential_type,
                                credential_digest,
                                sealed_credential,
                                valid_from,
                                valid_until: auth_vu,
                                status,
                            }),
                            _ => None,
                        };
                        Ok(ReapprovalRow {
                            id: r.get(0)?,
                            tenant_id: r.get(1)?,
                            product_id: r.get(2)?,
                            reference_digest: r.get(3)?,
                            sealed_evidence: r.get(4)?,
                            authorized_quantity: r.get(5)?,
                            dispensed_quantity: r.get(6)?,
                            auth,
                        })
                    },
                )?
                .collect::<Result<Vec<_>, _>>()?;

            let mut recoverable_qty = 0.0;
            let mut group = Vec::new();
            for row in rows {
                if eligible_evidence_ids.contains(&row.id) {
                    continue;
                }
                if remaining_reapproval_slots == 0 {
                    break;
                }
                require_authentic_prescription_evidence(
                    conn,
                    &StoredPrescriptionEvidence {
                        id: &row.id,
                        tenant_id: &row.tenant_id,
                        product_id: &row.product_id,
                        reference_digest: &row.reference_digest,
                        sealed_evidence: &row.sealed_evidence,
                    },
                )?;
                let reason_code = inspect_pharmacy_authorization_snapshot(
                    conn,
                    row.auth.as_ref(),
                    tenant_id,
                    Some(site_id),
                    &clock.country_code,
                    &clock.business_date,
                )?;
                if !matches!(
                    reason_code,
                    Some("PHARMACY_AUTHORIZATION_NOT_EFFECTIVE" | "PHARMACY_AUTHORIZATION_INVALID")
                ) {
                    continue;
                }
                group.push(ReapprovalEvidenceItemView {
                    id: row.id,
                    reason_code: reason_code.unwrap(),
                });
                remaining_reapproval_slots -= 1;
                recoverable_qty = round_pharmacy_qty(
                    recoverable_qty + row.authorized_quantity - row.dispensed_quantity,
                );
                if eligible_qty + recoverable_qty + QUANTITY_EPSILON >= requested_qty {
                    break;
                }
            }
            if !group.is_empty() {
                reapproval_by_product.insert(profile.product_id.clone(), group);
            }
        }
    }

    let profile_ids: Vec<String> = profiles.iter().map(|p| p.product_id.clone()).collect();
    let mut next_lots =
        resolve_next_lot_hints_with_clock(conn, tenant_id, site_id, &profile_ids, &clock)?;

    let mut requirements = Vec::with_capacity(req_contexts.len());
    for rc in &req_contexts {
        let profile = &profiles[rc.profile_idx];
        let blocked_error_code = rc.block_code.or_else(|| {
            if selection_limit_products.contains(&profile.product_id) {
                Some("PHARMACY_EVIDENCE_SELECTION_INVALID")
            } else {
                None
            }
        });
        requirements.push(ProductCheckoutRequirementView {
            product_id: profile.product_id.clone(),
            product_name: profile.product_name.clone(),
            classification: profile.classification.clone(),
            requested_quantity: requested_by_product
                .get(&profile.product_id)
                .copied()
                .unwrap_or(0.0),
            policy_version: rc.decision.policy_version.clone(),
            evidence_required: rc.decision.evidence_required,
            professional_approval_required: rc.decision.professional_approval_required,
            customer_required: rc.decision.customer_required,
            next_lot: next_lots.remove(&profile.product_id),
            blocked_error_code,
            eligible_evidence: evidence_by_product
                .remove(&profile.product_id)
                .unwrap_or_default(),
            reapproval_evidence: reapproval_by_product
                .remove(&profile.product_id)
                .unwrap_or_default(),
        });
    }

    // Clinical safety alerts: duplicate active ingredients + customer allergies
    let mut safety_alerts = Vec::new();
    let mut ingredient_order: Vec<String> = Vec::new();
    let mut ingredient_groups: HashMap<String, (String, Vec<String>, Vec<String>)> = HashMap::new();
    for profile in &profiles {
        let Some(ref raw_ing) = profile.active_ingredient else {
            continue;
        };
        let Some(key) = pharmacy_equivalence_key(Some(raw_ing)) else {
            continue;
        };
        if let Some(entry) = ingredient_groups.get_mut(&key) {
            entry.1.push(profile.product_id.clone());
            entry.2.push(profile.product_name.clone());
        } else {
            ingredient_order.push(key.clone());
            ingredient_groups.insert(
                key,
                (
                    raw_ing.clone(),
                    vec![profile.product_id.clone()],
                    vec![profile.product_name.clone()],
                ),
            );
        }
    }
    for key in ingredient_order {
        if let Some((label, pids, pnames)) = ingredient_groups.remove(&key)
            && pids.len() >= 2
        {
            safety_alerts.push(PharmacySafetyAlertView::DuplicateActiveIngredient {
                severity: "warning",
                active_ingredient: label,
                product_ids: pids,
                product_names: pnames,
            });
        }
    }

    if customer_is_valid
        && let Some(cid) = input.customer_id.as_deref()
        && !profiles.is_empty()
    {
        let mut allergy_stmt = conn.prepare_cached(
            "SELECT active_ingredient, severity
             FROM pharmacy_customer_allergies
             WHERE tenant_id = ?1 AND customer_id = ?2",
        )?;
        let allergies: Vec<(String, String)> = allergy_stmt
            .query_map(params![tenant_id, cid], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        for (allergy_ing, severity) in allergies {
            for profile in &profiles {
                let m1 = match_allergy(profile.active_ingredient.as_deref(), &allergy_ing);
                let m2 = match_allergy(profile.generic_name.as_deref(), &allergy_ing);
                let matched = if m1 == Some(AllergyMatch::Ingredient)
                    || m2 == Some(AllergyMatch::Ingredient)
                {
                    Some(AllergyMatch::Ingredient)
                } else if m1 == Some(AllergyMatch::Family) || m2 == Some(AllergyMatch::Family) {
                    Some(AllergyMatch::Family)
                } else {
                    None
                };
                if let Some(match_kind) = matched {
                    safety_alerts.push(PharmacySafetyAlertView::CustomerAllergy {
                        match_kind,
                        severity: severity.clone(),
                        active_ingredient: allergy_ing.clone(),
                        product_id: profile.product_id.clone(),
                        product_name: profile.product_name.clone(),
                    });
                }
            }
        }
    }

    let needs_prof_approval = req_contexts
        .iter()
        .any(|c| c.block_code.is_none() && c.decision.professional_approval_required);
    let can_approve_evidence = needs_prof_approval
        && find_effective_pharmacy_authorization(
            conn,
            tenant_id,
            user_id,
            Some(site_id),
            &clock.country_code,
            &clock.business_date,
        )?
        .is_some();

    let ready = requirements.iter().all(|req| {
        req.blocked_error_code.is_none()
            && (!req.evidence_required
                || req.eligible_evidence.iter().fold(0.0, |s, item| {
                    round_pharmacy_qty(s + item.remaining_quantity)
                }) + QUANTITY_EPSILON
                    >= req.requested_quantity)
    });

    Ok(CheckoutRequirementsView {
        country_code: clock.country_code,
        business_date: clock.business_date,
        fne_enabled,
        customer_valid: input.customer_id.as_ref().map(|_| customer_is_valid),
        can_approve_evidence,
        requirements,
        safety_alerts,
        ready,
    })
}

// ============================================================================
// 3. pharmacy.genericAlternatives
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenericAlternativeNextLot {
    pub lot_number: String,
    pub expires_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenericAlternativeItemView {
    pub product_id: String,
    pub name: String,
    pub sku: String,
    pub price: f64,
    pub savings: f64,
    pub doses_per_pack: Option<i64>,
    pub price_per_dose: Option<f64>,
    pub source_doses_per_pack: Option<i64>,
    pub source_price_per_dose: Option<f64>,
    pub savings_per_dose: Option<f64>,
    pub comparison_mode: &'static str,
    pub classification: String,
    pub generic_name: Option<String>,
    pub manufacturer: Option<String>,
    pub concentration: Option<String>,
    pub presentation: Option<String>,
    pub site_stock: f64,
    pub next_lot: GenericAlternativeNextLot,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenericAlternativesView {
    pub source_price: Option<f64>,
    pub items: Vec<GenericAlternativeItemView>,
}

struct MedicineRow {
    product_id: String,
    name: String,
    sku: String,
    price: f64,
    price2: Option<f64>,
    price3: Option<f64>,
    currency_code: String,
    active_ingredient: Option<String>,
    generic_name: Option<String>,
    concentration: Option<String>,
    dosage_form: Option<String>,
    presentation: Option<String>,
    doses_per_pack: Option<i64>,
    manufacturer: Option<String>,
    classification: String,
    sanitary_registration: Option<String>,
    registration_expires_at: Option<String>,
}

fn tier_price(row: &MedicineRow, tier: i64) -> f64 {
    let prices = [
        row.price,
        row.price2.unwrap_or(0.0),
        row.price3.unwrap_or(0.0),
    ];
    resolve_tier_unit_price(tier, prices, true, prices)
}

pub fn list_pharmacy_generic_alternatives(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    price_tier: i64,
    limit: usize,
) -> Result<GenericAlternativesView, PharmacyError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let source: Option<MedicineRow> = conn
        .query_row(
            "SELECT p.id, p.name, p.sku, p.price, p.price2, p.price3, p.currency_code,
                    pp.active_ingredient, pp.generic_name, pp.concentration, pp.dosage_form,
                    pp.presentation, pp.doses_per_pack, pp.manufacturer, pp.classification,
                    pp.sanitary_registration, pp.registration_expires_at
             FROM products p
             INNER JOIN pharmacy_product_profiles pp
               ON pp.product_id = p.id AND pp.tenant_id = ?1
             WHERE p.tenant_id = ?1 AND p.id = ?2
             LIMIT 1",
            params![tenant_id, product_id],
            map_medicine_row,
        )
        .optional()?;
    let Some(source) = source else {
        return Ok(GenericAlternativesView {
            source_price: None,
            items: Vec::new(),
        });
    };

    let source_price = tier_price(&source, price_tier);
    let ingredient = pharmacy_equivalence_key(source.active_ingredient.as_deref());
    let concentration = pharmacy_equivalence_key(source.concentration.as_deref());
    let dosage_form = pharmacy_equivalence_key(source.dosage_form.as_deref());
    let presentation = pharmacy_equivalence_key(source.presentation.as_deref());
    let source_doses =
        resolve_doses_per_pack(source.doses_per_pack, source.presentation.as_deref());

    if ingredient.is_none()
        || concentration.is_none()
        || dosage_form.is_none()
        || (presentation.is_none() && source_doses.is_none())
        || source.classification == "controlled"
        || !source_price.is_finite()
        || source_price <= 0.0
    {
        return Ok(GenericAlternativesView {
            source_price: Some(source_price),
            items: Vec::new(),
        });
    }

    let source_price_per_dose = source_doses.map(|d| round_money(source_price / d as f64));
    let otc_only = source.classification == "otc";

    let rows: Vec<MedicineRow> = if otc_only {
        let mut stmt = conn.prepare_cached(
            "SELECT p.id, p.name, p.sku, p.price, p.price2, p.price3, p.currency_code,
                    pp.active_ingredient, pp.generic_name, pp.concentration, pp.dosage_form,
                    pp.presentation, pp.doses_per_pack, pp.manufacturer, pp.classification,
                    pp.sanitary_registration, pp.registration_expires_at
             FROM products p
             INNER JOIN pharmacy_product_profiles pp
               ON pp.product_id = p.id AND pp.tenant_id = ?1
             WHERE p.tenant_id = ?1
               AND p.id <> ?2
               AND p.is_active = 1
               AND p.catalog_type <> 'variant_parent'
               AND p.currency_code = ?3
               AND p.price > 0
               AND pp.active_ingredient IS NOT NULL
               AND pp.concentration IS NOT NULL
               AND pp.dosage_form IS NOT NULL
               AND pp.classification = 'otc'",
        )?;
        stmt.query_map(
            params![tenant_id, source.product_id, source.currency_code],
            map_medicine_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT p.id, p.name, p.sku, p.price, p.price2, p.price3, p.currency_code,
                    pp.active_ingredient, pp.generic_name, pp.concentration, pp.dosage_form,
                    pp.presentation, pp.doses_per_pack, pp.manufacturer, pp.classification,
                    pp.sanitary_registration, pp.registration_expires_at
             FROM products p
             INNER JOIN pharmacy_product_profiles pp
               ON pp.product_id = p.id AND pp.tenant_id = ?1
             WHERE p.tenant_id = ?1
               AND p.id <> ?2
               AND p.is_active = 1
               AND p.catalog_type <> 'variant_parent'
               AND p.currency_code = ?3
               AND p.price > 0
               AND pp.active_ingredient IS NOT NULL
               AND pp.concentration IS NOT NULL
               AND pp.dosage_form IS NOT NULL
               AND pp.classification <> 'controlled'",
        )?;
        stmt.query_map(
            params![tenant_id, source.product_id, source.currency_code],
            map_medicine_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
    };

    struct EvaluatedCandidate {
        row: MedicineRow,
        price: f64,
        savings: f64,
        doses_per_pack: Option<i64>,
        price_per_dose: Option<f64>,
        source_doses_per_pack: Option<i64>,
        source_price_per_dose: Option<f64>,
        savings_per_dose: Option<f64>,
        comparison_mode: &'static str,
    }

    let mut decisions: HashMap<String, PharmacyPolicyDecision> = HashMap::new();
    let mut candidates = Vec::new();

    for row in rows {
        if pharmacy_equivalence_key(row.active_ingredient.as_deref()) != ingredient
            || pharmacy_equivalence_key(row.concentration.as_deref()) != concentration
            || pharmacy_equivalence_key(row.dosage_form.as_deref()) != dosage_form
        {
            continue;
        }
        let decision = decisions
            .entry(row.classification.clone())
            .or_insert_with(|| {
                resolve_pharmacy_policy(
                    &clock.country_code,
                    &clock.business_date,
                    &row.classification,
                    false,
                )
            });
        let blocked = pharmacy_product_policy_block_code(
            decision,
            &PolicyProfileCheck {
                classification: &row.classification,
                sanitary_registration: row.sanitary_registration.as_deref(),
                registration_expires_at: row.registration_expires_at.as_deref(),
                registration_inactive: false,
            },
            &clock.business_date,
        );
        if blocked.is_some() {
            continue;
        }

        let price = tier_price(&row, price_tier);
        let cand_pres = pharmacy_equivalence_key(row.presentation.as_deref());
        let cand_doses = resolve_doses_per_pack(row.doses_per_pack, row.presentation.as_deref());
        let price_per_dose = cand_doses.map(|d| round_money(price / d as f64));

        if presentation.is_some()
            && cand_pres == presentation
            && (source_doses.is_none() || cand_doses.is_none() || source_doses == cand_doses)
        {
            if !price.is_finite() || price >= source_price {
                continue;
            }
            let savings = round_money(source_price - price);
            let raw_per_dose = match (source_price_per_dose, price_per_dose) {
                (Some(s), Some(c)) => Some(round_money(s - c)),
                _ => None,
            };
            let savings_per_dose = raw_per_dose.filter(|&v| v > 0.0);
            candidates.push(EvaluatedCandidate {
                row,
                price,
                savings,
                doses_per_pack: cand_doses,
                price_per_dose,
                source_doses_per_pack: source_doses,
                source_price_per_dose,
                savings_per_dose,
                comparison_mode: "same_presentation",
            });
            continue;
        }

        if let (Some(_sd), Some(cd), Some(sppd), Some(ppd)) = (
            source_doses,
            cand_doses,
            source_price_per_dose,
            price_per_dose,
        ) && ppd < sppd
        {
            let savings_per_dose = round_money(sppd - ppd);
            let savings = round_money(savings_per_dose * cd as f64);
            if !savings.is_finite()
                || !savings_per_dose.is_finite()
                || savings <= 0.0
                || savings_per_dose <= 0.0
            {
                continue;
            }
            candidates.push(EvaluatedCandidate {
                row,
                price,
                savings,
                doses_per_pack: Some(cd),
                price_per_dose: Some(ppd),
                source_doses_per_pack: source_doses,
                source_price_per_dose,
                savings_per_dose: Some(savings_per_dose),
                comparison_mode: "per_dose",
            });
        }
    }

    if candidates.is_empty() {
        return Ok(GenericAlternativesView {
            source_price: Some(source_price),
            items: Vec::new(),
        });
    }

    let cand_ids: Vec<String> = candidates
        .iter()
        .map(|c| c.row.product_id.clone())
        .collect();
    let sellable = list_sellable_lots(conn, tenant_id, site_id, &cand_ids, &clock)?;
    let mut lots_by_product: HashMap<String, Vec<SellableLotRow>> = HashMap::new();
    for lot in sellable {
        lots_by_product
            .entry(lot.product_id.clone())
            .or_default()
            .push(lot);
    }

    let mut items = Vec::new();
    for cand in candidates {
        let Some(lots) = lots_by_product.get(&cand.row.product_id) else {
            continue;
        };
        if lots.is_empty() {
            continue;
        }
        let site_stock = round_quantity(lots.iter().map(|l| l.on_hand).sum(), 6);
        items.push(GenericAlternativeItemView {
            product_id: cand.row.product_id,
            name: cand.row.name,
            sku: cand.row.sku,
            price: cand.price,
            savings: cand.savings,
            doses_per_pack: cand.doses_per_pack,
            price_per_dose: cand.price_per_dose,
            source_doses_per_pack: cand.source_doses_per_pack,
            source_price_per_dose: cand.source_price_per_dose,
            savings_per_dose: cand.savings_per_dose,
            comparison_mode: cand.comparison_mode,
            classification: cand.row.classification,
            generic_name: cand.row.generic_name,
            manufacturer: cand.row.manufacturer,
            concentration: cand.row.concentration,
            presentation: cand.row.presentation,
            site_stock,
            next_lot: GenericAlternativeNextLot {
                lot_number: lots[0].lot_number.clone(),
                expires_at: lots[0].expires_at.clone(),
            },
        });
    }

    sort_generic_alternatives(&mut items);
    items.truncate(limit);

    Ok(GenericAlternativesView {
        source_price: Some(source_price),
        items,
    })
}

/// TypeScript ranks two equal presentations by savings and any other pair by savings per dose.
/// Mixed, that has cycles and `sort_by` may panic, so one unit applies to the whole list.
fn sort_generic_alternatives(items: &mut [GenericAlternativeItemView]) {
    let is_same_presentation = items
        .iter()
        .all(|item| item.comparison_mode == "same_presentation");
    let rate = |item: &GenericAlternativeItemView| {
        if is_same_presentation {
            item.savings
        } else {
            item.savings_per_dose.unwrap_or(item.savings)
        }
    };
    items.sort_by(|a, b| {
        rate(b)
            .total_cmp(&rate(a))
            .then_with(|| b.savings.total_cmp(&a.savings))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
}

fn map_medicine_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<MedicineRow> {
    Ok(MedicineRow {
        product_id: r.get(0)?,
        name: r.get(1)?,
        sku: r.get(2)?,
        price: r.get(3)?,
        price2: r.get(4)?,
        price3: r.get(5)?,
        currency_code: r.get(6)?,
        active_ingredient: r.get(7)?,
        generic_name: r.get(8)?,
        concentration: r.get(9)?,
        dosage_form: r.get(10)?,
        presentation: r.get(11)?,
        doses_per_pack: r.get(12)?,
        manufacturer: r.get(13)?,
        classification: r.get(14)?,
        sanitary_registration: r.get(15)?,
        registration_expires_at: r.get(16)?,
    })
}

// ============================================================================
// 4. Customer Allergies
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerAllergyView {
    pub id: String,
    pub customer_id: String,
    pub active_ingredient: String,
    pub severity: String,
    pub notes: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerAllergyListView {
    pub items: Vec<CustomerAllergyView>,
}

pub fn list_pharmacy_customer_allergies(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
) -> Result<CustomerAllergyListView, PharmacyError> {
    let active_customer: Option<String> = conn
        .query_row(
            "SELECT id FROM customers
             WHERE id = ?1 AND tenant_id = ?2 AND privacy_status = 'active'
             LIMIT 1",
            params![customer_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if active_customer.is_none() {
        return Ok(CustomerAllergyListView { items: Vec::new() });
    }
    let mut stmt = conn.prepare_cached(
        "SELECT id, customer_id, active_ingredient, severity, notes, created_at
         FROM pharmacy_customer_allergies
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY active_ingredient ASC",
    )?;
    let items = stmt
        .query_map(params![tenant_id, customer_id], |r| {
            Ok(CustomerAllergyView {
                id: r.get(0)?,
                customer_id: r.get(1)?,
                active_ingredient: r.get(2)?,
                severity: r.get(3)?,
                notes: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(CustomerAllergyListView { items })
}

#[derive(Debug, Clone)]
pub struct AddCustomerAllergyInput<'a> {
    pub customer_id: &'a str,
    pub active_ingredient: &'a str,
    pub severity: &'a str,
    pub notes: Option<&'a str>,
}

pub fn add_pharmacy_customer_allergy(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    anchor: Option<&AuditAnchorKey>,
    input: &AddCustomerAllergyInput<'_>,
) -> Result<CustomerAllergyView, PharmacyError> {
    let customer_id = input.customer_id;
    let active_ingredient = input.active_ingredient;
    let severity = input.severity;
    let notes = input.notes;
    let Some(normalized) = pharmacy_equivalence_key(Some(active_ingredient)) else {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_ALLERGY_NOT_FOUND",
            message: "Active ingredient is required".to_string(),
            details: None,
        });
    };
    let trimmed_ing = active_ingredient.trim().to_string();
    let trimmed_notes = notes
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let now = now_iso_utc();
    let id = nanoid_21();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let customer: Option<String> = tx
        .query_row(
            "SELECT id FROM customers
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
             LIMIT 1",
            params![customer_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if customer.is_none() {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_CUSTOMER_REQUIRED",
            message: "Customer not found for this tenant".to_string(),
            details: None,
        });
    }
    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM pharmacy_customer_allergies
             WHERE tenant_id = ?1 AND customer_id = ?2 AND active_ingredient_normalized = ?3
             LIMIT 1",
            params![tenant_id, customer_id, normalized],
            |r| r.get(0),
        )
        .optional()?;
    if existing.is_some() {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_ALLERGY_DUPLICATE",
            message: "This active-ingredient allergy is already registered for the customer"
                .to_string(),
            details: None,
        });
    }

    tx.execute(
        "INSERT INTO pharmacy_customer_allergies (
            id, tenant_id, customer_id, active_ingredient, active_ingredient_normalized,
            severity, notes, created_by, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        params![
            id,
            tenant_id,
            customer_id,
            trimmed_ing,
            normalized,
            severity,
            trimmed_notes,
            actor_id,
            now,
        ],
    )?;

    let after_val = json!({
        "customerId": customer_id,
        "severity": severity,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "pharmacy.customer_allergy.create",
            resource_type: "pharmacy_customer_allergy",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(CustomerAllergyView {
        id,
        customer_id: customer_id.to_string(),
        active_ingredient: trimmed_ing,
        severity: severity.to_string(),
        notes: trimmed_notes,
        created_at: now,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveAllergyResult {
    pub id: String,
    pub removed: bool,
}

pub fn remove_pharmacy_customer_allergy(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    anchor: Option<&AuditAnchorKey>,
    id: &str,
) -> Result<RemoveAllergyResult, PharmacyError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(String, String, String)> = tx
        .query_row(
            "SELECT id, customer_id, severity
             FROM pharmacy_customer_allergies
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((existing_id, customer_id, severity)) = existing else {
        return Err(PharmacyError::NotFound {
            error_code: "PHARMACY_ALLERGY_NOT_FOUND",
            message: "Customer allergy record not found".to_string(),
            details: None,
        });
    };

    tx.execute(
        "DELETE FROM pharmacy_customer_allergies WHERE id = ?1 AND tenant_id = ?2",
        params![existing_id, tenant_id],
    )?;

    let before_val = json!({
        "customerId": customer_id,
        "severity": severity,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "pharmacy.customer_allergy.delete",
            resource_type: "pharmacy_customer_allergy",
            resource_id: &existing_id,
            before: Some(&before_val),
            after: None,
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(RemoveAllergyResult {
        id: existing_id,
        removed: true,
    })
}

// ============================================================================
// 5. INVIMA / CUM Official Catalog Import & Search
// ============================================================================

#[derive(Debug, Clone)]
pub struct InvimaCatalogRowInput {
    pub cum_code: String,
    pub product_name: String,
    pub active_ingredient: String,
    pub concentration: Option<String>,
    pub dosage_form: Option<String>,
    pub administration_route: Option<String>,
    pub presentation: Option<String>,
    pub doses_per_pack: Option<i64>,
    pub manufacturer: Option<String>,
    pub authorization_holder: Option<String>,
    pub sanitary_registration: String,
    pub registration_status: String,
    pub registration_expires_at: Option<String>,
    pub classification: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvimaImportResult {
    pub imported: usize,
    pub skipped: usize,
    pub inserted: usize,
    pub updated: usize,
    pub linked_products: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvimaCatalogItemView {
    pub id: String,
    pub tenant_id: String,
    pub cum_code: String,
    pub cum_normalized: String,
    pub product_name: String,
    pub active_ingredient: String,
    pub concentration: Option<String>,
    pub dosage_form: Option<String>,
    pub administration_route: Option<String>,
    pub presentation: Option<String>,
    pub doses_per_pack: Option<i64>,
    pub manufacturer: Option<String>,
    pub authorization_holder: Option<String>,
    pub sanitary_registration: String,
    pub sanitary_registration_normalized: String,
    pub registration_status: String,
    pub registration_expires_at: Option<String>,
    pub classification: String,
    pub imported_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InvimaCatalogSearchView {
    pub items: Vec<InvimaCatalogItemView>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

fn sanitize_csv_text_field(value: &str, max_len: usize) -> String {
    let collapsed = value
        .replace(['\r', '\n', '\t'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let stripped = collapsed
        .trim()
        .trim_start_matches(['=', '+', '-', '@'])
        .trim();
    stripped.chars().take(max_len).collect()
}

fn normalize_header(header: &str) -> String {
    let without_bom = header.strip_prefix('\u{FEFF}').unwrap_or(header);
    fold_diacritics_lower(without_bom)
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

fn normalize_invima_date(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.len() == 10 && is_iso_date_only(trimmed) {
        return Some(trimmed.to_string());
    }
    if trimmed.len() >= 11 && trimmed.is_char_boundary(10) {
        let prefix = &trimmed[..10];
        let sep = trimmed.as_bytes()[10];
        if (sep == b'T' || sep == b' ') && is_iso_date_only(prefix) {
            return Some(prefix.to_string());
        }
    }
    // DD/MM/YYYY or DD-MM-YYYY
    let sep = if trimmed.contains('/') {
        '/'
    } else if trimmed.contains('-') {
        '-'
    } else {
        return None;
    };
    let parts: Vec<&str> = trimmed.split(sep).collect();
    if parts.len() == 3
        && (1..=2).contains(&parts[0].len())
        && (1..=2).contains(&parts[1].len())
        && parts[2].len() == 4
        && parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit()))
    {
        let day: u32 = parts[0].parse().ok()?;
        let month: u32 = parts[1].parse().ok()?;
        let year: i32 = parts[2].parse().ok()?;
        let d = NaiveDate::from_ymd_opt(year, month, day)?;
        return Some(d.format("%Y-%m-%d").to_string());
    }
    None
}

fn normalize_invima_status(raw: &str) -> &'static str {
    if raw.is_empty() {
        return "vigente";
    }
    let key = normalize_header(raw);
    if key.contains("tramite") || key.contains("renov") {
        return "en_tramite_renovacion";
    }
    if key.contains("vencid") || key.contains("expir") {
        return "vencido";
    }
    if key.contains("cancel") || key.contains("perdid") {
        return "cancelado";
    }
    if key.contains("suspen") {
        return "suspendido";
    }
    "vigente"
}

fn normalize_invima_classification(raw: &str) -> &'static str {
    if raw.is_empty() {
        return "otc";
    }
    let key = normalize_header(raw);
    if key.contains("control") || key.contains("estupef") || key.contains("violeta") || key == "fne"
    {
        return "controlled";
    }
    if key.contains("formula")
        || key.contains("prescrip")
        || key.contains("receta")
        || key.contains("facultativa")
    {
        return "prescription";
    }
    "otc"
}

fn split_rfc4180_rows(text: &str) -> Result<Vec<String>, PharmacyError> {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let chars: Vec<char> = normalized.chars().collect();
    let mut rows = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '"' {
            current.push(ch);
            if in_quotes && i + 1 < chars.len() && chars[i + 1] == '"' {
                current.push('"');
                i += 1;
            } else {
                in_quotes = !in_quotes;
            }
        } else if ch == '\n' && !in_quotes {
            if !current.trim().is_empty() {
                rows.push(current.clone());
            }
            current.clear();
        } else {
            current.push(ch);
        }
        i += 1;
    }
    if in_quotes {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_INVIMA_IMPORT_INVALID",
            message: "Malformed INVIMA CSV: unclosed double quote".to_string(),
            details: None,
        });
    }
    if !current.trim().is_empty() {
        rows.push(current);
    }
    Ok(rows)
}

fn split_delimited_line(line: &str, delimiter: char) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '"' {
            if in_quotes && i + 1 < chars.len() && chars[i + 1] == '"' {
                current.push('"');
                i += 1;
            } else {
                in_quotes = !in_quotes;
            }
        } else if ch == delimiter && !in_quotes {
            fields.push(current.trim().to_string());
            current.clear();
        } else {
            current.push(ch);
        }
        i += 1;
    }
    fields.push(current.trim().to_string());
    fields
}

fn validate_invima_candidate_row(row: &InvimaCatalogRowInput) -> bool {
    let cum_len = js_string_len(&row.cum_code);
    let prod_len = js_string_len(&row.product_name);
    let ing_len = js_string_len(&row.active_ingredient);
    let reg_len = js_string_len(&row.sanitary_registration);
    if !(2..=80).contains(&cum_len)
        || !(1..=255).contains(&prod_len)
        || !(1..=255).contains(&ing_len)
        || !(2..=160).contains(&reg_len)
    {
        return false;
    }
    if row
        .concentration
        .as_deref()
        .is_some_and(|v| js_string_len(v) > 120)
        || row
            .dosage_form
            .as_deref()
            .is_some_and(|v| js_string_len(v) > 120)
        || row
            .administration_route
            .as_deref()
            .is_some_and(|v| js_string_len(v) > 120)
        || row
            .presentation
            .as_deref()
            .is_some_and(|v| js_string_len(v) > 255)
        || row
            .manufacturer
            .as_deref()
            .is_some_and(|v| js_string_len(v) > 255)
        || row
            .authorization_holder
            .as_deref()
            .is_some_and(|v| js_string_len(v) > 255)
    {
        return false;
    }
    if row
        .doses_per_pack
        .is_some_and(|d| !(1..=10_000).contains(&d))
    {
        return false;
    }
    if row
        .registration_expires_at
        .as_deref()
        .is_some_and(|d| !is_iso_date_only(d))
    {
        return false;
    }
    true
}

fn parse_invima_csv(csv_text: &str) -> Result<(Vec<InvimaCatalogRowInput>, usize), PharmacyError> {
    let raw_lines = split_rfc4180_rows(csv_text)?;
    if raw_lines.len() < 2 {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_INVIMA_IMPORT_INVALID",
            message: "INVIMA CSV must contain a header row and at least one medicine row"
                .to_string(),
            details: None,
        });
    }
    if raw_lines.len() - 1 > MAX_INVIMA_IMPORT_ROWS {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_INVIMA_IMPORT_INVALID",
            message: format!(
                "INVIMA CSV exceeds the {MAX_INVIMA_IMPORT_ROWS}-row import limit per batch"
            ),
            details: None,
        });
    }

    let header_line = &raw_lines[0];
    let semi_count = header_line.matches(';').count();
    let comma_count = header_line.matches(',').count();
    let tab_count = header_line.matches('\t').count();
    let delimiter = if tab_count > comma_count && tab_count > semi_count {
        '\t'
    } else if semi_count > comma_count {
        ';'
    } else {
        ','
    };

    let headers: Vec<String> = split_delimited_line(header_line, delimiter)
        .into_iter()
        .map(|h| normalize_header(&h))
        .collect();
    let col_index = |aliases: &[&str]| -> Option<usize> {
        for alias in aliases {
            if let Some(pos) = headers.iter().position(|h| h == alias) {
                return Some(pos);
            }
        }
        None
    };

    let idx_cum = col_index(&["cum", "codigocum", "cumcode"]);
    let idx_exp = col_index(&["expediente", "expedientecum"]);
    let idx_cons = col_index(&["consecutivocum", "consecutivo"]);
    let idx_product = col_index(&["producto", "nombreproducto", "productname", "medicamento"]);
    let idx_ingredient = col_index(&["principioactivo", "activeingredient", "dci", "generico"]);
    let idx_conc = col_index(&["concentracion", "concentration"]);
    let idx_cant = col_index(&["cantidad"]);
    let idx_unidad = col_index(&["unidadmedida", "unidadreferencia"]);
    let idx_dosage = col_index(&["formafarmaceutica", "dosageform", "forma"]);
    let idx_route = col_index(&["viaadministracion", "administrationroute", "via"]);
    let idx_pres = col_index(&[
        "descripcioncomercial",
        "presentacion",
        "presentation",
        "presentacioncomercial",
    ]);
    let idx_doses = col_index(&["dosisporempaque", "dosesperpack", "unidadesporempaque"]);
    let idx_holder = col_index(&["titular", "authorizationholder"]);
    let idx_mfg = col_index(&["fabricante", "laboratorio", "manufacturer"]);
    let idx_reg = col_index(&["registrosanitario", "sanitaryregistration", "registro"]);
    let idx_status = col_index(&["estadoregistro", "estadocum", "status", "estado"]);
    let idx_expiry = col_index(&[
        "fechavencimiento",
        "registrationexpiresat",
        "vencimientoregistro",
        "vigencia",
    ]);
    let idx_class = col_index(&[
        "condicionventa",
        "clasificacion",
        "classification",
        "tipoventa",
        "modalidadventa",
    ]);

    let mut entries = Vec::new();
    let mut skipped = 0_usize;

    for raw_line in &raw_lines[1..] {
        if raw_line.trim().is_empty() {
            continue;
        }
        let cols = split_delimited_line(raw_line, delimiter);
        let val = |idx: Option<usize>| -> &str {
            idx.and_then(|i| cols.get(i))
                .map(|s| s.trim())
                .unwrap_or("")
        };

        let mut cum_code = sanitize_csv_text_field(val(idx_cum), 80);
        if cum_code.is_empty() && idx_exp.is_some() {
            let exp = sanitize_csv_text_field(val(idx_exp), 60);
            let cons = sanitize_csv_text_field(val(idx_cons), 16);
            if !exp.is_empty() {
                cum_code = if !cons.is_empty() {
                    if cons.len() < 2 {
                        format!("{exp}-0{cons}")
                    } else {
                        format!("{exp}-{cons}")
                    }
                } else {
                    exp
                };
            }
        }
        let product_name = sanitize_csv_text_field(val(idx_product), 255);
        let active_ingredient = sanitize_csv_text_field(val(idx_ingredient), 255);
        let sanitary_registration = sanitize_csv_text_field(val(idx_reg), 160);
        if cum_code.is_empty()
            || product_name.is_empty()
            || active_ingredient.is_empty()
            || sanitary_registration.is_empty()
        {
            skipped += 1;
            continue;
        }

        let mut concentration = {
            let s = sanitize_csv_text_field(val(idx_conc), 160);
            if s.is_empty() { None } else { Some(s) }
        };
        if concentration.is_none() && idx_cant.is_some() && !val(idx_cant).is_empty() {
            let qty = sanitize_csv_text_field(val(idx_cant), 80);
            let unit = sanitize_csv_text_field(val(idx_unidad), 75);
            if !qty.is_empty() {
                concentration = Some(if !unit.is_empty() {
                    format!("{qty} {unit}")
                } else {
                    qty
                });
            }
        }

        let presentation = {
            let s = sanitize_csv_text_field(val(idx_pres), 160);
            if s.is_empty() { None } else { Some(s) }
        };
        let explicit_doses = val(idx_doses)
            .parse::<i64>()
            .ok()
            .filter(|&d| (1..=10_000).contains(&d));
        let doses_per_pack = resolve_doses_per_pack(explicit_doses, presentation.as_deref());

        let mfg = sanitize_csv_text_field(val(idx_mfg), 255);
        let holder = sanitize_csv_text_field(val(idx_holder), 255);
        let manufacturer = if !mfg.is_empty() {
            Some(mfg)
        } else if !holder.is_empty() {
            Some(holder.clone())
        } else {
            None
        };
        let authorization_holder = if holder.is_empty() {
            None
        } else {
            Some(holder)
        };
        let dosage_form = {
            let s = sanitize_csv_text_field(val(idx_dosage), 120);
            if s.is_empty() { None } else { Some(s) }
        };
        let administration_route = {
            let s = sanitize_csv_text_field(val(idx_route), 120);
            if s.is_empty() { None } else { Some(s) }
        };

        let candidate = InvimaCatalogRowInput {
            cum_code,
            product_name,
            active_ingredient,
            concentration,
            dosage_form,
            administration_route,
            presentation,
            doses_per_pack,
            manufacturer,
            authorization_holder,
            sanitary_registration,
            registration_status: normalize_invima_status(val(idx_status)).to_string(),
            registration_expires_at: normalize_invima_date(val(idx_expiry)),
            classification: normalize_invima_classification(val(idx_class)).to_string(),
        };
        if !validate_invima_candidate_row(&candidate) {
            skipped += 1;
            continue;
        }
        entries.push(candidate);
    }

    if entries.is_empty() {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_INVIMA_IMPORT_INVALID",
            message: "No valid INVIMA rows found. Ensure CUM/expediente, product, active ingredient, and sanitary registration columns are present.".to_string(),
            details: None,
        });
    }
    Ok((entries, skipped))
}

pub fn import_pharmacy_invima_catalog(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    anchor: Option<&AuditAnchorKey>,
    csv_text: Option<&str>,
    rows: Option<Vec<InvimaCatalogRowInput>>,
    sync_matching_products: bool,
) -> Result<InvimaImportResult, PharmacyError> {
    let (parsed_rows, skipped) = if let Some(csv) = csv_text {
        parse_invima_csv(csv)?
    } else {
        let mapped: Vec<InvimaCatalogRowInput> = rows
            .unwrap_or_default()
            .into_iter()
            .map(|mut r| {
                r.doses_per_pack =
                    resolve_doses_per_pack(r.doses_per_pack, r.presentation.as_deref());
                r
            })
            .collect();
        (mapped, 0)
    };

    if parsed_rows.is_empty() {
        return Err(PharmacyError::BadRequest {
            error_code: "PHARMACY_INVIMA_IMPORT_INVALID",
            message: "Provide at least one INVIMA catalog entry or CSV text to import".to_string(),
            details: None,
        });
    }

    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut inserted = 0_usize;
    let mut updated = 0_usize;
    let mut linked_product_ids: HashSet<String> = HashSet::new();

    for row in &parsed_rows {
        let sanitized_product_name = sanitize_csv_text_field(&row.product_name, 255);
        let sanitized_ingredient = sanitize_csv_text_field(&row.active_ingredient, 255);
        let cum_code = sanitize_csv_text_field(&row.cum_code, 80);
        let cum_normalized = normalize_cum_code(&cum_code);
        let sanitary_registration = sanitize_csv_text_field(&row.sanitary_registration, 160);
        let sanitary_registration_normalized =
            normalize_sanitary_registration(&sanitary_registration);

        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM pharmacy_invima_catalog
                 WHERE tenant_id = ?1 AND cum_normalized = ?2
                 LIMIT 1",
                params![tenant_id, cum_normalized],
                |r| r.get(0),
            )
            .optional()?;

        if let Some(existing_id) = existing {
            tx.execute(
                "UPDATE pharmacy_invima_catalog
                 SET cum_code = ?1,
                     product_name = ?2,
                     active_ingredient = ?3,
                     concentration = ?4,
                     dosage_form = ?5,
                     administration_route = ?6,
                     presentation = ?7,
                     doses_per_pack = ?8,
                     manufacturer = ?9,
                     authorization_holder = ?10,
                     sanitary_registration = ?11,
                     sanitary_registration_normalized = ?12,
                     registration_status = ?13,
                     registration_expires_at = ?14,
                     classification = ?15,
                     updated_at = ?16
                 WHERE id = ?17 AND tenant_id = ?18",
                params![
                    cum_code,
                    sanitized_product_name,
                    sanitized_ingredient,
                    row.concentration,
                    row.dosage_form,
                    row.administration_route,
                    row.presentation,
                    row.doses_per_pack,
                    row.manufacturer,
                    row.authorization_holder,
                    sanitary_registration,
                    sanitary_registration_normalized,
                    row.registration_status,
                    row.registration_expires_at,
                    row.classification,
                    now,
                    existing_id,
                    tenant_id,
                ],
            )?;
            updated += 1;
        } else {
            tx.execute(
                "INSERT INTO pharmacy_invima_catalog (
                    id, tenant_id, cum_code, cum_normalized, product_name, active_ingredient,
                    concentration, dosage_form, administration_route, presentation, doses_per_pack,
                    manufacturer, authorization_holder, sanitary_registration,
                    sanitary_registration_normalized, registration_status, registration_expires_at,
                    classification, imported_at, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?19
                 )",
                params![
                    nanoid_21(),
                    tenant_id,
                    cum_code,
                    cum_normalized,
                    sanitized_product_name,
                    sanitized_ingredient,
                    row.concentration,
                    row.dosage_form,
                    row.administration_route,
                    row.presentation,
                    row.doses_per_pack,
                    row.manufacturer,
                    row.authorization_holder,
                    sanitary_registration,
                    sanitary_registration_normalized,
                    row.registration_status,
                    row.registration_expires_at,
                    row.classification,
                    now,
                ],
            )?;
            inserted += 1;
        }

        if sync_matching_products {
            struct CandidateProfile {
                product_id: String,
                cum_code: Option<String>,
                presentation: Option<String>,
                doses_per_pack: Option<i64>,
                registration_expires_at: Option<String>,
                sanitary_registration_normalized: Option<String>,
            }
            let candidates: Vec<CandidateProfile> = {
                let mut cand_stmt = tx.prepare_cached(
                    "SELECT product_id, cum_code, presentation, doses_per_pack,
                            registration_expires_at, sanitary_registration_normalized
                     FROM pharmacy_product_profiles
                     WHERE tenant_id = ?1
                       AND (cum_code = ?2 OR sanitary_registration_normalized = ?3)",
                )?;
                cand_stmt
                    .query_map(
                        params![tenant_id, cum_code, sanitary_registration_normalized],
                        |r| {
                            Ok(CandidateProfile {
                                product_id: r.get(0)?,
                                cum_code: r.get(1)?,
                                presentation: r.get(2)?,
                                doses_per_pack: r.get(3)?,
                                registration_expires_at: r.get(4)?,
                                sanitary_registration_normalized: r.get(5)?,
                            })
                        },
                    )?
                    .collect::<Result<Vec<_>, _>>()?
            };

            let same_reg_count = candidates
                .iter()
                .filter(|c| {
                    c.sanitary_registration_normalized.as_deref()
                        == Some(sanitary_registration_normalized.as_str())
                })
                .count();
            let row_pres_key = pharmacy_equivalence_key(row.presentation.as_deref());

            for candidate in candidates {
                let cand_cum_norm = candidate.cum_code.as_deref().map(normalize_cum_code);
                if cand_cum_norm.is_some() && cand_cum_norm.as_deref() != Some(&cum_normalized) {
                    continue;
                }
                let exact_cum_match = cand_cum_norm.as_deref() == Some(&cum_normalized);
                let unambiguous_reg_match = cand_cum_norm.is_none()
                    && (same_reg_count == 1
                        || (row_pres_key.is_some()
                            && pharmacy_equivalence_key(candidate.presentation.as_deref())
                                == row_pres_key));
                if !exact_cum_match && !unambiguous_reg_match {
                    continue;
                }

                let next_expires_at = row
                    .registration_expires_at
                    .as_deref()
                    .or(candidate.registration_expires_at.as_deref());
                let next_doses_per_pack = candidate.doses_per_pack.or(row.doses_per_pack);

                if candidate.cum_code.as_deref() == Some(cum_code.as_str())
                    && candidate.registration_expires_at.as_deref() == next_expires_at
                    && candidate.doses_per_pack == next_doses_per_pack
                {
                    linked_product_ids.insert(candidate.product_id);
                    continue;
                }

                tx.execute(
                    "UPDATE pharmacy_product_profiles
                     SET cum_code = ?1,
                         registration_expires_at = ?2,
                         doses_per_pack = ?3,
                         updated_at = ?4
                     WHERE product_id = ?5 AND tenant_id = ?6",
                    params![
                        cum_code,
                        next_expires_at,
                        next_doses_per_pack,
                        now,
                        candidate.product_id,
                        tenant_id,
                    ],
                )?;
                tx.execute(
                    "UPDATE products
                     SET version = version + 1,
                         sync_status = 'pending',
                         sync_version = COALESCE(sync_version, 0) + 1,
                         updated_at = ?1
                     WHERE id = ?2 AND tenant_id = ?3",
                    params![now, candidate.product_id, tenant_id],
                )?;
                linked_product_ids.insert(candidate.product_id);
            }
        }
    }

    let linked_products = linked_product_ids.len();
    let imported = parsed_rows.len();
    let after_val = json!({
        "imported": imported,
        "skipped": skipped,
        "inserted": inserted,
        "updated": updated,
        "linkedProducts": linked_products,
    });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "pharmacy.invima.import",
            resource_type: "pharmacy_invima_catalog",
            resource_id: tenant_id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(InvimaImportResult {
        imported,
        skipped,
        inserted,
        updated,
        linked_products,
    })
}

pub struct InvimaRegistrationLookup<'a> {
    pub product_id: &'a str,
    pub cum_code: Option<&'a str>,
    pub sanitary_registration: Option<&'a str>,
}

fn is_inactive_invima_status(status: &str) -> bool {
    matches!(status, "vencido" | "cancelado" | "suspendido")
}

pub fn find_inactive_invima_registration_product_ids(
    conn: &Connection,
    tenant_id: &str,
    profiles: &[InvimaRegistrationLookup<'_>],
) -> Result<HashSet<String>, DbError> {
    let mut keyed = Vec::with_capacity(profiles.len());
    let mut cums = Vec::new();
    let mut cum_seen = HashSet::new();
    let mut regs = Vec::new();
    let mut reg_seen = HashSet::new();

    for p in profiles {
        let cum = p.cum_code.map(normalize_cum_code).filter(|s| !s.is_empty());
        let reg = p
            .sanitary_registration
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(normalize_sanitary_registration);
        if let Some(ref c) = cum {
            if cum_seen.insert(c.clone()) {
                cums.push(c.clone());
            }
        } else if let Some(ref r) = reg
            && reg_seen.insert(r.clone())
        {
            regs.push(r.clone());
        }
        keyed.push((p.product_id, cum, reg));
    }

    if cums.is_empty() && regs.is_empty() {
        return Ok(HashSet::new());
    }

    let cums_json = serde_json::to_string(&cums).unwrap_or_else(|_| "[]".to_string());
    let regs_json = serde_json::to_string(&regs).unwrap_or_else(|_| "[]".to_string());

    let mut stmt = conn.prepare_cached(
        "SELECT cum_normalized, sanitary_registration_normalized, registration_status
         FROM pharmacy_invima_catalog
         WHERE tenant_id = ?1
           AND (
             cum_normalized IN (SELECT value FROM json_each(?2))
             OR sanitary_registration_normalized IN (SELECT value FROM json_each(?3))
           )",
    )?;
    let rows: Vec<(String, String, String)> = stmt
        .query_map(params![tenant_id, cums_json, regs_json], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut status_by_cum: HashMap<String, String> = HashMap::new();
    let mut statuses_by_reg: HashMap<String, Vec<String>> = HashMap::new();
    for (cum, reg, status) in rows {
        status_by_cum.insert(cum, status.clone());
        statuses_by_reg.entry(reg).or_default().push(status);
    }

    let mut inactive = HashSet::new();
    for (product_id, cum, reg) in keyed {
        if let Some(c) = cum {
            if status_by_cum
                .get(&c)
                .is_some_and(|s| is_inactive_invima_status(s))
            {
                inactive.insert(product_id.to_string());
            }
        } else if let Some(r) = reg
            && let Some(statuses) = statuses_by_reg.get(&r)
            && !statuses.is_empty()
            && statuses.iter().all(|s| is_inactive_invima_status(s))
        {
            inactive.insert(product_id.to_string());
        }
    }
    Ok(inactive)
}

pub fn search_pharmacy_invima_catalog(
    conn: &Connection,
    tenant_id: &str,
    search: Option<&str>,
    status: Option<&str>,
    requested_page: i64,
    per_page: i64,
) -> Result<InvimaCatalogSearchView, PharmacyError> {
    let pattern: Option<String> = search.map(str::trim).filter(|s| !s.is_empty()).map(|q| {
        let escaped = q
            .to_lowercase()
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        format!("%{escaped}%")
    });

    let total: i64 = conn.query_row(
        "SELECT count(*)
         FROM pharmacy_invima_catalog
         WHERE tenant_id = ?1
           AND (?2 IS NULL OR registration_status = ?2)
           AND (
             ?3 IS NULL
             OR lower(cum_code) LIKE ?3 ESCAPE '\\'
             OR lower(sanitary_registration) LIKE ?3 ESCAPE '\\'
             OR lower(product_name) LIKE ?3 ESCAPE '\\'
             OR lower(active_ingredient) LIKE ?3 ESCAPE '\\'
             OR lower(COALESCE(authorization_holder, '')) LIKE ?3 ESCAPE '\\'
           )",
        params![tenant_id, status, pattern],
        |r| r.get(0),
    )?;
    let page = clamp_pharmacy_page(total, per_page, requested_page);
    let offset = (page - 1) * per_page;

    let mut stmt = conn.prepare_cached(
        "SELECT id, tenant_id, cum_code, cum_normalized, product_name, active_ingredient,
                concentration, dosage_form, administration_route, presentation, doses_per_pack,
                manufacturer, authorization_holder, sanitary_registration,
                sanitary_registration_normalized, registration_status, registration_expires_at,
                classification, imported_at, updated_at
         FROM pharmacy_invima_catalog
         WHERE tenant_id = ?1
           AND (?2 IS NULL OR registration_status = ?2)
           AND (
             ?3 IS NULL
             OR lower(cum_code) LIKE ?3 ESCAPE '\\'
             OR lower(sanitary_registration) LIKE ?3 ESCAPE '\\'
             OR lower(product_name) LIKE ?3 ESCAPE '\\'
             OR lower(active_ingredient) LIKE ?3 ESCAPE '\\'
             OR lower(COALESCE(authorization_holder, '')) LIKE ?3 ESCAPE '\\'
           )
         ORDER BY product_name ASC, cum_code ASC
         LIMIT ?4 OFFSET ?5",
    )?;
    let items = stmt
        .query_map(params![tenant_id, status, pattern, per_page, offset], |r| {
            Ok(InvimaCatalogItemView {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                cum_code: r.get(2)?,
                cum_normalized: r.get(3)?,
                product_name: r.get(4)?,
                active_ingredient: r.get(5)?,
                concentration: r.get(6)?,
                dosage_form: r.get(7)?,
                administration_route: r.get(8)?,
                presentation: r.get(9)?,
                doses_per_pack: r.get(10)?,
                manufacturer: r.get(11)?,
                authorization_holder: r.get(12)?,
                sanitary_registration: r.get(13)?,
                sanitary_registration_normalized: r.get(14)?,
                registration_status: r.get(15)?,
                registration_expires_at: r.get(16)?,
                classification: r.get(17)?,
                imported_at: r.get(18)?,
                updated_at: r.get(19)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(InvimaCatalogSearchView {
        items,
        total,
        page,
        per_page,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alternative(name: &str, savings: f64, per_dose: Option<f64>) -> GenericAlternativeItemView {
        GenericAlternativeItemView {
            product_id: name.to_string(),
            name: name.to_string(),
            sku: name.to_string(),
            price: 0.0,
            savings,
            doses_per_pack: None,
            price_per_dose: None,
            source_doses_per_pack: None,
            source_price_per_dose: None,
            savings_per_dose: per_dose,
            comparison_mode: if per_dose.is_some() {
                "per_dose"
            } else {
                "same_presentation"
            },
            classification: "otc".to_string(),
            generic_name: None,
            manufacturer: None,
            concentration: None,
            presentation: None,
            site_stock: 1.0,
            next_lot: GenericAlternativeNextLot {
                lot_number: "L".to_string(),
                expires_at: None,
            },
        }
    }

    #[test]
    fn mixed_generic_alternatives_have_one_total_order() {
        let names = |mut items: Vec<GenericAlternativeItemView>| {
            sort_generic_alternatives(&mut items);
            items.into_iter().map(|item| item.name).collect::<Vec<_>>()
        };
        let same = |name: &str, savings: f64, per_dose: Option<f64>| GenericAlternativeItemView {
            comparison_mode: "same_presentation",
            ..alternative(name, savings, per_dose)
        };
        // One presentation: by savings, then by name.
        assert_eq!(
            names(vec![
                same("b", 10.0, Some(9.0)),
                same("A", 10.0, Some(1.0)),
                same("c", 20.0, None),
            ]),
            ["c", "A", "b"]
        );
        // Pair by pair these form a cycle, so the order would depend on the input.
        let cycle = |n: usize| {
            [
                same(&format!("x{n}"), 30.0, Some(1.0)),
                same(&format!("y{n}"), 20.0, Some(3.0)),
                alternative(&format!("z{n}"), 5.0, Some(2.0)),
            ]
        };
        let sorted = names((0..100).flat_map(cycle).collect());
        assert!(sorted[..100].iter().all(|name| name.starts_with('y')));
        assert!(sorted[100..200].iter().all(|name| name.starts_with('z')));
        assert!(sorted[200..].iter().all(|name| name.starts_with('x')));
    }

    #[test]
    fn resolves_colombian_presentation_doses() {
        assert_eq!(resolve_doses_per_pack(Some(12), None), Some(12));
        assert_eq!(
            resolve_doses_per_pack(None, Some("Caja x 30 tabletas")),
            Some(30)
        );
        assert_eq!(resolve_doses_per_pack(None, Some("Blíster × 10")), Some(10));
        assert_eq!(
            resolve_doses_per_pack(None, Some("Caja por 3 blíster por 10 tabletas")),
            Some(30)
        );
        assert_eq!(resolve_doses_per_pack(None, Some("Frasco x 120 ml")), None);
        assert_eq!(
            resolve_doses_per_pack(None, Some("500 mg 20 cápsulas")),
            Some(20)
        );
    }

    #[test]
    fn matches_allergies_by_ingredient_synonym_and_family() {
        assert_eq!(
            match_allergy(Some("Acetaminofén"), "Paracetamol"),
            Some(AllergyMatch::Ingredient)
        );
        assert_eq!(
            match_allergy(Some("Amoxicilina Trihidrato"), "Penicilina"),
            Some(AllergyMatch::Family)
        );
        assert_eq!(match_allergy(Some("Sulfato ferroso"), "Sulfa"), None);
        assert_eq!(
            match_allergy(Some("Ibuprofeno"), "AINEs"),
            Some(AllergyMatch::Family)
        );
    }

    #[test]
    fn seals_and_opens_v2_evidence_envelope() {
        let keys = PharmacyEvidenceKeys::from_secret("test-pharmacy-secret-material-32bytes!")
            .expect("valid secret");
        let ctx = PharmacySecretContext {
            purpose: PharmacySecretPurpose::Prescription,
            tenant_id: "t1",
            subject_id: "ev1",
        };
        let sealed = seal_pharmacy_evidence_v2(
            &keys,
            &json!({"reference": "RX-100", "prescriberName": "Dr. House"}),
            &ctx,
        )
        .expect("seal");
        assert!(sealed.starts_with("v2.prescription."));
        let opened = open_pharmacy_evidence(&keys, &sealed, &ctx).expect("open");
        assert_eq!(opened.reference, "RX-100");
        assert_eq!(opened.prescriber_name.as_deref(), Some("Dr. House"));

        // Wrong subject_id must fail AAD check.
        let wrong = PharmacySecretContext {
            purpose: PharmacySecretPurpose::Prescription,
            tenant_id: "t1",
            subject_id: "ev2",
        };
        assert!(open_pharmacy_evidence(&keys, &sealed, &wrong).is_none());
    }

    #[test]
    fn invima_date_handles_multibyte_utf8_and_doses_parse_unspaced_multipliers() {
        assert_eq!(normalize_invima_date("En revisión"), None);
        assert_eq!(
            normalize_invima_date("2026-12-31T10:00:00Z"),
            Some("2026-12-31".to_string())
        );

        assert_eq!(
            resolve_doses_per_pack(None, Some("Caja x10 tabletas")),
            Some(10)
        );
        assert_eq!(resolve_doses_per_pack(None, Some("Blíster x10")), Some(10));
        assert_eq!(
            resolve_doses_per_pack(None, Some("Caja por 3 blíster x10 tabletas")),
            Some(30)
        );
        assert_eq!(
            resolve_doses_per_pack(None, Some("Caja x3 blister x 10 tabletas")),
            Some(30)
        );
        assert_eq!(resolve_doses_per_pack(None, Some("Box10")), None);
        assert_eq!(resolve_doses_per_pack(None, Some("Amox10")), None);
    }
}
