//! Tenant setup, vertical, checkout, and first-sale readiness projections
//! mirroring `packages/server/src/trpc/routers/setupReadiness/*` and
//! `packages/server/src/services/readiness/*`.

use std::collections::{HashMap, HashSet};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, NaiveDate, Utc};
use hmac::{Hmac, Mac};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use unicode_normalization::UnicodeNormalization;

use crate::DbError;
use crate::locale::resolve_tenant_locale;
use crate::modules::{VERTICAL_PRESET_IDS, resolve_modules_state};

pub const SYNC_BACKLOG_WARN_THRESHOLD: i64 = 25;

const REQUIRED_DOCUMENT_TYPES: &[&str] = &["sale", "purchase", "order", "quotation"];
const DIAN_TAX_LEVEL_CODES: &[&str] = &["O-13", "O-15", "O-23", "O-47", "R-99-PN"];
const NIT_DV_WEIGHTS: &[u32] = &[3, 7, 13, 17, 19, 23, 29, 37, 41, 43, 47, 53, 59, 67, 71];
const MAX_SEALED_EVIDENCE_CHARS: usize = 32_768;

const PAYMENT_RAIL_CREDENTIAL_KEYS: &[(&str, &[&str])] = &[
    ("wompi", &["publicKey", "privateKey"]),
    ("bold", &["apiKey", "secret", "merchantId"]),
    ("epayco", &["customerId", "publicKey", "privateKey", "pKey"]),
    ("mercado_pago", &["accessToken"]),
    ("nequi", &["apiKey", "merchantId"]),
    ("daviplata", &["apiKey", "merchantId"]),
];

const GS1_IN_STORE_PREFIXES: &[&str] =
    &["20", "21", "22", "23", "24", "25", "26", "27", "28", "29"];
const GS1_SCHEMES: &[&str] = &["none", "generic", "co", "mx", "cl"];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadinessCta {
    pub route: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tab: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupReadinessSection {
    pub id: &'static str,
    pub status: &'static str,
    pub cta: Option<ReadinessCta>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NumberingGap {
    pub site_id: String,
    pub site_name: String,
    pub document_types: Vec<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetupReadinessOutput {
    pub score: i64,
    pub blocker_count: i64,
    pub sections: Vec<SetupReadinessSection>,
    pub acknowledged_at: Option<String>,
    pub business_type: Option<String>,
    pub numbering_gaps: Vec<NumberingGap>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerticalReadinessCheck {
    pub id: &'static str,
    pub status: &'static str,
    pub configured_count: i64,
    pub cta: Option<ReadinessCta>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VerticalReadinessOutput {
    pub business_type: Option<String>,
    pub profile: Option<&'static str>,
    pub checks: Vec<VerticalReadinessCheck>,
    pub ready_count: i64,
    pub attention_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutReadinessItem {
    pub id: &'static str,
    pub severity: &'static str,
    pub cta: Option<ReadinessCta>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckoutReadinessOutput {
    pub items: Vec<CheckoutReadinessItem>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirstSaleReadinessStep {
    pub id: &'static str,
    pub completed: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FirstSaleReadinessOutput {
    pub completed: bool,
    pub steps: Vec<FirstSaleReadinessStep>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CheckoutFiscalState {
    Issuing,
    Disabled,
    IssuerIncomplete,
    NumberingMissing,
    NumberingFevOnly,
}

struct SyncBacklog {
    pending: i64,
    conflicts: i64,
}

fn read_tenant_settings_raw(
    conn: &Connection,
    tenant_id: &str,
) -> Result<(Option<String>, Map<String, Value>), DbError> {
    let raw: Option<Option<String>> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let raw_str = raw.flatten();
    let map = raw_str
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();
    Ok((raw_str, map))
}

fn read_locale_country_code(conn: &Connection, tenant_id: &str) -> Result<Option<String>, DbError> {
    let row: Option<String> = conn
        .query_row(
            "SELECT country_code FROM tenant_locale_settings WHERE tenant_id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(row)
}

fn surface_fiscal_reminders(country_code: Option<&str>) -> bool {
    country_code
        .map(|c| c.trim().to_ascii_uppercase())
        .is_some_and(|c| c == "CO")
}

fn has_populated_settings_value(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(s) => !s.trim().is_empty(),
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        Value::Array(arr) => arr.iter().any(has_populated_settings_value),
        Value::Object(obj) => obj.values().any(has_populated_settings_value),
    }
}

fn is_dian_flag_on(settings: &Map<String, Value>) -> bool {
    let flag = settings
        .get("fiscal_dian_enabled")
        .filter(|v| !v.is_null())
        .or_else(|| settings.get("fiscalDianEnabled"));
    match flag {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) if s == "true" => true,
        Some(Value::Number(n)) if n.as_i64() == Some(1) || n.as_f64() == Some(1.0) => true,
        _ => false,
    }
}

fn is_country_fiscal_enabled(settings: &Map<String, Value>, country_code: &str) -> bool {
    let Some(Value::Object(fiscal)) = settings.get("fiscal") else {
        return true;
    };
    let key = country_code.to_ascii_lowercase();
    let Some(Value::Object(country_settings)) = fiscal.get(&key) else {
        return true;
    };
    country_settings.get("enabled") != Some(&Value::Bool(false))
}

fn read_non_empty_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
}

fn validate_co_nit(input: &str) -> bool {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return false;
    }
    let (base_part, provided_dv) = if let Some(dash_idx) = trimmed.rfind('-') {
        let dv_candidate = trimmed[dash_idx + 1..].trim();
        if dv_candidate.len() == 1 && dv_candidate.bytes().all(|b| b.is_ascii_digit()) {
            (
                &trimmed[..dash_idx],
                Some((dv_candidate.as_bytes()[0] - b'0') as u32),
            )
        } else {
            (trimmed, None)
        }
    } else {
        (trimmed, None)
    };
    let nit: String = base_part
        .chars()
        .filter(|c| *c != '.' && !c.is_whitespace())
        .collect();
    if nit.is_empty() || !nit.bytes().all(|b| b.is_ascii_digit()) || nit.len() < 9 || nit.len() > 10
    {
        return false;
    }
    let mut sum: u32 = 0;
    for (i, byte) in nit.bytes().rev().enumerate() {
        sum += u32::from(byte - b'0') * NIT_DV_WEIGHTS[i];
    }
    let remainder = sum % 11;
    let computed_dv = if remainder > 1 {
        11 - remainder
    } else {
        remainder
    };
    match provided_dv {
        Some(dv) => dv == computed_dv,
        None => true,
    }
}

fn is_valid_dian_tax_level_code(value: &str) -> bool {
    let mut count = 0usize;
    for raw in value.split(';') {
        let part = raw.trim();
        if part.is_empty() {
            continue;
        }
        if !DIAN_TAX_LEVEL_CODES.contains(&part) {
            return false;
        }
        count += 1;
    }
    count > 0
}

fn co_fiscal_environment(settings: &Map<String, Value>) -> &'static str {
    let co = settings
        .get("fiscal")
        .and_then(Value::as_object)
        .and_then(|f| f.get("co"))
        .and_then(Value::as_object);
    match co
        .and_then(|c| c.get("environment"))
        .and_then(Value::as_str)
    {
        Some("produccion") => "produccion",
        _ => "habilitacion",
    }
}

fn validate_co_emission_config(settings: &Map<String, Value>) -> bool {
    let Some(co) = settings
        .get("fiscal")
        .and_then(Value::as_object)
        .and_then(|f| f.get("co"))
        .and_then(Value::as_object)
    else {
        return false;
    };

    let Some(nit) = read_non_empty_str(co, "nit") else {
        return false;
    };
    if !validate_co_nit(&nit) {
        return false;
    }
    if read_non_empty_str(co, "softwareId").is_none()
        || read_non_empty_str(co, "softwarePin").is_none()
    {
        return false;
    }

    if co_fiscal_environment(settings) == "produccion" {
        let org_type = co.get("organizationType").and_then(Value::as_str);
        if !matches!(org_type, Some("1") | Some("2")) {
            return false;
        }
        let tax_level = read_non_empty_str(co, "taxLevelCode");
        let tax_regime = co.get("taxRegimeCode").and_then(Value::as_str);
        if !tax_level
            .as_deref()
            .is_some_and(is_valid_dian_tax_level_code)
            || !matches!(tax_regime, Some("48") | Some("49"))
        {
            return false;
        }
        let mun_code = read_non_empty_str(co, "municipalityCode");
        let dept_code = read_non_empty_str(co, "departmentCode");
        let valid_mun = mun_code
            .as_deref()
            .is_some_and(|s| s.len() == 5 && s.bytes().all(|b| b.is_ascii_digit()));
        let valid_dept = dept_code
            .as_deref()
            .is_some_and(|s| s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit()));
        let dane_consistent = valid_mun
            && valid_dept
            && mun_code
                .as_deref()
                .zip(dept_code.as_deref())
                .is_some_and(|(m, d)| m.starts_with(d));
        if !dane_consistent
            || read_non_empty_str(co, "municipalityName").is_none()
            || read_non_empty_str(co, "departmentName").is_none()
            || read_non_empty_str(co, "addressLine").is_none()
        {
            return false;
        }
    }
    true
}

fn is_valid_calendar_date(s: &str) -> bool {
    if s.len() != 10 {
        return false;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

fn validity_boundary_ms(value: &str, end_of_day: bool) -> Option<i64> {
    let trimmed = value.trim();
    if trimmed.len() == 10
        && trimmed.as_bytes()[4] == b'-'
        && trimmed.as_bytes()[7] == b'-'
        && trimmed
            .bytes()
            .enumerate()
            .all(|(i, b)| i == 4 || i == 7 || b.is_ascii_digit())
    {
        if !is_valid_calendar_date(trimmed) {
            return None;
        }
        let suffix = if end_of_day {
            "T23:59:59.999-05:00"
        } else {
            "T00:00:00.000-05:00"
        };
        let full = format!("{trimmed}{suffix}");
        return DateTime::parse_from_rfc3339(&full)
            .ok()
            .map(|dt| dt.timestamp_millis());
    }
    DateTime::parse_from_rfc3339(trimmed)
        .ok()
        .map(|dt| dt.timestamp_millis())
}

struct ResolutionRow {
    kind: String,
    from_number: i64,
    to_number: i64,
    current_number: i64,
    technical_key: Option<String>,
    valid_from: String,
    valid_until: String,
}

impl ResolutionRow {
    fn misses_technical_key(&self) -> bool {
        self.kind == "FEV" && self.technical_key.as_deref().is_none_or(|s| s.is_empty())
    }

    fn is_usable(&self, now_ms: i64) -> bool {
        let Some(from_ms) = validity_boundary_ms(&self.valid_from, false) else {
            return false;
        };
        let Some(until_ms) = validity_boundary_ms(&self.valid_until, true) else {
            return false;
        };
        if now_ms < from_ms || now_ms > until_ms {
            return false;
        }
        self.current_number >= self.from_number - 1 && self.current_number < self.to_number
    }

    fn is_terminal(&self, now_ms: i64) -> bool {
        if self.current_number >= self.to_number {
            return true;
        }
        validity_boundary_ms(&self.valid_until, true).is_some_and(|until_ms| now_ms > until_ms)
    }
}

fn peek_numbering_range_ok(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    kind: &str,
    environment: &str,
    now_ms: i64,
) -> Result<bool, DbError> {
    let active = conn
        .query_row(
            "SELECT kind, from_number, to_number, current_number, technical_key, valid_from, valid_until
             FROM fiscal_numbering_resolutions
             WHERE tenant_id = ?1 AND site_id = ?2 AND kind = ?3 AND environment = ?4 AND status = 'active'
             LIMIT 1",
            params![tenant_id, site_id, kind, environment],
            |r| {
                Ok(ResolutionRow {
                    kind: r.get(0)?,
                    from_number: r.get(1)?,
                    to_number: r.get(2)?,
                    current_number: r.get(3)?,
                    technical_key: r.get(4)?,
                    valid_from: r.get(5)?,
                    valid_until: r.get(6)?,
                })
            },
        )
        .optional()?;

    if let Some(ref range) = active {
        if range.misses_technical_key() {
            return Ok(false);
        }
        if range.is_usable(now_ms) {
            return Ok(true);
        }
        if !range.is_terminal(now_ms) {
            return Ok(false);
        }
    }

    let mut stmt = conn.prepare(
        "SELECT kind, from_number, to_number, current_number, technical_key, valid_from, valid_until
         FROM fiscal_numbering_resolutions
         WHERE tenant_id = ?1 AND site_id = ?2 AND kind = ?3 AND environment = ?4 AND status = 'scheduled'
         ORDER BY created_at ASC, id ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id, kind, environment], |r| {
            Ok(ResolutionRow {
                kind: r.get(0)?,
                from_number: r.get(1)?,
                to_number: r.get(2)?,
                current_number: r.get(3)?,
                technical_key: r.get(4)?,
                valid_from: r.get(5)?,
                valid_until: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(rows
        .iter()
        .any(|candidate| !candidate.misses_technical_key() && candidate.is_usable(now_ms)))
}

fn read_checkout_fiscal_state(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    settings: &Map<String, Value>,
    now_ms: i64,
) -> Result<CheckoutFiscalState, DbError> {
    if !is_dian_flag_on(settings) || !is_country_fiscal_enabled(settings, "CO") {
        return Ok(CheckoutFiscalState::Disabled);
    }
    if !validate_co_emission_config(settings) {
        return Ok(CheckoutFiscalState::IssuerIncomplete);
    }
    let env = co_fiscal_environment(settings);
    if peek_numbering_range_ok(conn, tenant_id, site_id, "DEE", env, now_ms)? {
        return Ok(CheckoutFiscalState::Issuing);
    }
    if peek_numbering_range_ok(conn, tenant_id, site_id, "FEV", env, now_ms)? {
        return Ok(CheckoutFiscalState::NumberingFevOnly);
    }
    Ok(CheckoutFiscalState::NumberingMissing)
}

fn read_tenant_fiscal_state(
    conn: &Connection,
    tenant_id: &str,
    site_ids: &[String],
    settings: &Map<String, Value>,
    now_ms: i64,
) -> Result<CheckoutFiscalState, DbError> {
    if site_ids.is_empty() {
        return read_checkout_fiscal_state(conn, tenant_id, "", settings, now_ms);
    }
    let mut states = Vec::with_capacity(site_ids.len());
    for site_id in site_ids {
        states.push(read_checkout_fiscal_state(
            conn, tenant_id, site_id, settings, now_ms,
        )?);
    }
    for worst in [
        CheckoutFiscalState::Disabled,
        CheckoutFiscalState::IssuerIncomplete,
        CheckoutFiscalState::NumberingMissing,
        CheckoutFiscalState::NumberingFevOnly,
    ] {
        if states.contains(&worst) {
            return Ok(worst);
        }
    }
    Ok(CheckoutFiscalState::Issuing)
}

fn count_configured_payment_rails(settings: &Map<String, Value>) -> i64 {
    let Some(Value::Object(payments)) = settings.get("payments") else {
        return 0;
    };
    let mut count = 0i64;
    for &(rail_id, declared_keys) in PAYMENT_RAIL_CREDENTIAL_KEYS {
        let Some(Value::Object(rail)) = payments.get(rail_id) else {
            continue;
        };
        let Some(Value::Object(creds)) = rail.get("credentials") else {
            continue;
        };
        let has_any = declared_keys.iter().any(|key| {
            creds
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(|v| !v.trim().is_empty())
        });
        if has_any {
            count += 1;
        }
    }
    count
}

fn count_non_cash_tenders(
    conn: &Connection,
    tenant_id: &str,
    settings: &Map<String, Value>,
    site_id: Option<&str>,
) -> Result<i64, DbError> {
    let destinations: i64 = match site_id {
        Some(sid) => conn.query_row(
            "SELECT COUNT(id) FROM site_transfer_destinations WHERE tenant_id = ?1 AND site_id = ?2",
            params![tenant_id, sid],
            |r| r.get(0),
        )?,
        None => conn.query_row(
            "SELECT COUNT(id) FROM site_transfer_destinations WHERE tenant_id = ?1",
            params![tenant_id],
            |r| r.get(0),
        )?,
    };
    Ok(count_configured_payment_rails(settings) + destinations)
}

fn count_fiscal_outbox_failures(conn: &Connection, tenant_id: &str) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT COUNT(id) FROM fiscal_outbox WHERE tenant_id = ?1 AND status IN ('rejected', 'dead_letter')",
        params![tenant_id],
        |r| r.get(0),
    )?)
}

fn count_active_receipt_printers(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT COUNT(id) FROM site_peripherals
         WHERE tenant_id = ?1 AND site_id = ?2 AND kind = 'printer' AND is_active = 1",
        params![tenant_id, site_id],
        |r| r.get(0),
    )?)
}

fn read_sync_backlog(conn: &Connection, tenant_id: &str) -> Result<SyncBacklog, DbError> {
    let pending: i64 = conn.query_row(
        "SELECT COUNT(id) FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('queued', 'submitting', 'retrying')",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let terminal_outbox: i64 = conn.query_row(
        "SELECT COUNT(id) FROM sync_outbox
         WHERE tenant_id = ?1 AND status IN ('conflict', 'dead_letter')",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let pending_conflicts: i64 = conn.query_row(
        "SELECT COUNT(id) FROM sync_conflicts
         WHERE tenant_id = ?1 AND status = 'pending'",
        params![tenant_id],
        |r| r.get(0),
    )?;
    Ok(SyncBacklog {
        pending,
        conflicts: terminal_outbox + pending_conflicts,
    })
}

fn make_section(
    id: &'static str,
    status: &'static str,
    route: &str,
    tab: Option<&str>,
) -> SetupReadinessSection {
    let resolved_tab = tab
        .map(ToString::to_string)
        .or_else(|| (route == "/company").then(|| id.to_string()));
    SetupReadinessSection {
        id,
        status,
        cta: if status == "not-applicable" {
            None
        } else {
            Some(ReadinessCta {
                route: route.to_string(),
                tab: resolved_tab,
            })
        },
    }
}

/// Mirrors `buildReadiness` in `trpc/routers/setupReadiness/overview.ts`.
pub fn build_setup_readiness(
    conn: &Connection,
    tenant_id: &str,
) -> Result<SetupReadinessOutput, DbError> {
    let now_ms = crate::now_epoch_ms();
    let (raw_settings, settings) = read_tenant_settings_raw(conn, tenant_id)?;
    let locale_country_code = read_locale_country_code(conn, tenant_id)?;

    let mut sites_stmt =
        conn.prepare("SELECT id, name FROM sites WHERE tenant_id = ?1 AND is_active = 1")?;
    let active_sites: Vec<(String, String)> = sites_stmt
        .query_map(params![tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut seq_stmt = conn.prepare(
        "SELECT sq.site_id, sq.document_type
         FROM sequentials sq
         INNER JOIN sites s ON sq.site_id = s.id
         WHERE sq.tenant_id = ?1 AND s.tenant_id = ?1 AND s.is_active = 1",
    )?;
    let mut configured_by_site: HashMap<String, HashSet<String>> = HashMap::new();
    let seq_rows = seq_stmt.query_map(params![tenant_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in seq_rows {
        let (site_id, doc_type) = row?;
        configured_by_site
            .entry(site_id)
            .or_default()
            .insert(doc_type);
    }

    let mut numbering_gaps = Vec::new();
    let mut missing_sale_numbering = false;
    for (site_id, site_name) in &active_sites {
        let configured = configured_by_site.get(site_id);
        let missing: Vec<&'static str> = REQUIRED_DOCUMENT_TYPES
            .iter()
            .copied()
            .filter(|doc_type| configured.is_none_or(|set| !set.contains(*doc_type)))
            .collect();
        if !missing.is_empty() {
            if missing.contains(&"sale") {
                missing_sale_numbering = true;
            }
            numbering_gaps.push(NumberingGap {
                site_id: site_id.clone(),
                site_name: site_name.clone(),
                document_types: missing,
            });
        }
    }

    let product_count: i64 = conn.query_row(
        "SELECT COUNT(id) FROM products WHERE tenant_id = ?1 AND is_active = 1",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let user_count: i64 = conn.query_row(
        "SELECT COUNT(id) FROM users WHERE tenant_id = ?1 AND is_active = 1",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let peripheral_count: i64 = conn.query_row(
        "SELECT COUNT(id) FROM site_peripherals WHERE tenant_id = ?1 AND is_active = 1",
        params![tenant_id],
        |r| r.get(0),
    )?;
    let open_cash_session_count: i64 = conn.query_row(
        "SELECT COUNT(id) FROM cash_sessions WHERE tenant_id = ?1 AND status = 'open'",
        params![tenant_id],
        |r| r.get(0),
    )?;

    let locale_status = if locale_country_code
        .as_deref()
        .is_some_and(|c| !c.trim().is_empty())
    {
        "ready"
    } else {
        "blocker"
    };
    let sites_status = if !active_sites.is_empty() {
        "ready"
    } else {
        "blocker"
    };
    let sequentials_status = if active_sites.is_empty() || missing_sale_numbering {
        "blocker"
    } else if !numbering_gaps.is_empty() {
        "optional-pending"
    } else {
        "ready"
    };

    let fiscal_status = if surface_fiscal_reminders(locale_country_code.as_deref()) {
        let site_ids: Vec<String> = active_sites.iter().map(|(id, _)| id.clone()).collect();
        let fiscal_state = read_tenant_fiscal_state(conn, tenant_id, &site_ids, &settings, now_ms)?;
        match fiscal_state {
            CheckoutFiscalState::Disabled => "optional-pending",
            CheckoutFiscalState::Issuing => {
                if count_fiscal_outbox_failures(conn, tenant_id)? > 0 {
                    "warning"
                } else {
                    "ready"
                }
            }
            _ => "warning",
        }
    } else {
        let fiscal_enabled = settings.get("fiscal_dian_enabled") == Some(&Value::Bool(true));
        let has_fiscal_profile = settings
            .get("fiscal")
            .and_then(Value::as_object)
            .is_some_and(|obj| obj.values().any(has_populated_settings_value));
        if fiscal_enabled {
            if has_fiscal_profile {
                "ready"
            } else {
                "blocker"
            }
        } else {
            "not-applicable"
        }
    };

    let peripherals_status = if peripheral_count >= 1 {
        "ready"
    } else {
        "optional-pending"
    };
    let payments_status = if count_non_cash_tenders(conn, tenant_id, &settings, None)? >= 1 {
        "ready"
    } else {
        "optional-pending"
    };

    let effective_modules = resolve_modules_state(raw_settings.as_deref());
    let enabled_module_count = effective_modules
        .values()
        .filter(|v| **v == Value::Bool(true))
        .count();
    let modules_status = if enabled_module_count >= 1 {
        "ready"
    } else {
        "optional-pending"
    };
    let users_status = if user_count >= 2 {
        "ready"
    } else {
        "optional-pending"
    };

    let ai_blob = settings.get("ai").and_then(Value::as_object);
    let ai_enabled = ai_blob.and_then(|o| o.get("enabled")) == Some(&Value::Bool(true));
    let ai_provider_count = ai_blob
        .and_then(|o| o.get("providers"))
        .and_then(Value::as_object)
        .map_or(0, Map::len);
    let ai_status = if !ai_enabled {
        "not-applicable"
    } else if ai_provider_count >= 1 {
        "ready"
    } else {
        "optional-pending"
    };

    let catalog_status = if product_count >= 1 {
        "ready"
    } else {
        "blocker"
    };
    let cash_session_status = if open_cash_session_count >= 1 {
        "ready"
    } else {
        "optional-pending"
    };

    let sync_backlog = read_sync_backlog(conn, tenant_id)?;
    let sync_status =
        if sync_backlog.conflicts > 0 || sync_backlog.pending > SYNC_BACKLOG_WARN_THRESHOLD {
            "warning"
        } else {
            "ready"
        };

    let business_type = settings
        .get("businessType")
        .and_then(Value::as_str)
        .filter(|bt| VERTICAL_PRESET_IDS.contains(bt))
        .map(ToString::to_string);

    let sections = vec![
        make_section(
            "businessType",
            if business_type.is_none() {
                "optional-pending"
            } else {
                "ready"
            },
            "/company",
            Some("readiness"),
        ),
        make_section("locale", locale_status, "/company", Some("locale")),
        make_section("sites", sites_status, "/sites", None),
        make_section("sequentials", sequentials_status, "/sequentials", None),
        make_section("fiscal", fiscal_status, "/company", Some("fiscal")),
        make_section("peripherals", peripherals_status, "/peripherals", None),
        make_section("payments", payments_status, "/company", Some("payments")),
        make_section("modules", modules_status, "/company", Some("modules")),
        make_section("users", users_status, "/users", None),
        make_section("ai", ai_status, "/company", Some("ai")),
        make_section("catalog", catalog_status, "/products", None),
        make_section("cashSession", cash_session_status, "/sales", None),
        make_section("sync", sync_status, "/operations", None),
    ];

    let applicable: Vec<&SetupReadinessSection> = sections
        .iter()
        .filter(|s| s.status != "not-applicable")
        .collect();
    let ready_count = applicable.iter().filter(|s| s.status == "ready").count();
    let half_weight_count = applicable
        .iter()
        .filter(|s| s.status == "optional-pending" || s.status == "warning")
        .count();
    let blocker_count = applicable.iter().filter(|s| s.status == "blocker").count() as i64;
    let score = if applicable.is_empty() {
        0
    } else {
        let ratio = (ready_count as f64 + 0.5 * half_weight_count as f64) / applicable.len() as f64;
        ((ratio * 100.0) + 0.5).floor() as i64
    };

    let acknowledged_at = settings
        .get("setupAcknowledgedAt")
        .and_then(Value::as_str)
        .map(ToString::to_string);

    Ok(SetupReadinessOutput {
        score,
        blocker_count,
        sections,
        acknowledged_at,
        business_type,
        numbering_gaps,
    })
}

/// Mirrors `buildCheckoutReadiness` in `trpc/routers/setupReadiness/selling.ts`.
pub fn build_checkout_readiness(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<CheckoutReadinessOutput, DbError> {
    let now_ms = crate::now_epoch_ms();
    let (_, settings) = read_tenant_settings_raw(conn, tenant_id)?;
    let locale_country_code = read_locale_country_code(conn, tenant_id)?;

    let mut items = Vec::new();
    let has_sale_seq = conn
        .query_row(
            "SELECT sq.id
             FROM sequentials sq
             INNER JOIN sites s ON sq.site_id = s.id
             WHERE sq.tenant_id = ?1 AND sq.site_id = ?2 AND sq.document_type = 'sale'
               AND s.tenant_id = ?1 AND s.is_active = 1
             LIMIT 1",
            params![tenant_id, site_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    if !has_sale_seq {
        items.push(CheckoutReadinessItem {
            id: "sale_sequential",
            severity: "blocker",
            cta: Some(ReadinessCta {
                route: "/sequentials".to_string(),
                tab: None,
            }),
        });
    }

    if !surface_fiscal_reminders(locale_country_code.as_deref()) {
        return Ok(CheckoutReadinessOutput { items });
    }

    let fiscal_state = read_checkout_fiscal_state(conn, tenant_id, site_id, &settings, now_ms)?;
    let fiscal_item_id = match fiscal_state {
        CheckoutFiscalState::Issuing => None,
        CheckoutFiscalState::Disabled => Some("fiscal"),
        CheckoutFiscalState::IssuerIncomplete => Some("fiscal_issuer"),
        CheckoutFiscalState::NumberingMissing => Some("fiscal_numbering"),
        CheckoutFiscalState::NumberingFevOnly => Some("fiscal_numbering_fev_only"),
    };
    if let Some(id) = fiscal_item_id {
        items.push(CheckoutReadinessItem {
            id,
            severity: "warning",
            cta: Some(ReadinessCta {
                route: "/company".to_string(),
                tab: Some("fiscal".to_string()),
            }),
        });
    }

    // ColombiaMockAdapter maturity is not 'certified', so test mode warning always fires
    // when documents are being produced.
    if matches!(
        fiscal_state,
        CheckoutFiscalState::Issuing | CheckoutFiscalState::NumberingFevOnly
    ) {
        items.push(CheckoutReadinessItem {
            id: "fiscal_test_mode",
            severity: "warning",
            cta: None,
        });
    }

    if count_active_receipt_printers(conn, tenant_id, site_id)? == 0 {
        items.push(CheckoutReadinessItem {
            id: "receipt_hardware",
            severity: "warning",
            cta: Some(ReadinessCta {
                route: "/peripherals".to_string(),
                tab: None,
            }),
        });
    }

    if count_non_cash_tenders(conn, tenant_id, &settings, Some(site_id))? == 0 {
        items.push(CheckoutReadinessItem {
            id: "payment_rail",
            severity: "warning",
            cta: Some(ReadinessCta {
                route: "/company".to_string(),
                tab: Some("payments".to_string()),
            }),
        });
    }

    let backlog = read_sync_backlog(conn, tenant_id)?;
    if backlog.conflicts > 0 || backlog.pending > SYNC_BACKLOG_WARN_THRESHOLD {
        items.push(CheckoutReadinessItem {
            id: "sync",
            severity: "warning",
            cta: Some(ReadinessCta {
                route: "/operations".to_string(),
                tab: None,
            }),
        });
    }

    Ok(CheckoutReadinessOutput { items })
}

/// Mirrors `buildFirstSaleReadiness` in `trpc/routers/setupReadiness/selling.ts`.
pub fn build_first_sale_readiness(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
) -> Result<FirstSaleReadinessOutput, DbError> {
    let has_first_sale = conn
        .query_row(
            "SELECT id FROM sales WHERE tenant_id = ?1 AND status = 'completed' LIMIT 1",
            params![tenant_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();

    if has_first_sale {
        return Ok(FirstSaleReadinessOutput {
            completed: true,
            steps: vec![
                FirstSaleReadinessStep {
                    id: "product",
                    completed: true,
                },
                FirstSaleReadinessStep {
                    id: "cashSession",
                    completed: true,
                },
                FirstSaleReadinessStep {
                    id: "firstSale",
                    completed: true,
                },
            ],
        });
    }

    let has_product = conn
        .query_row(
            "SELECT id FROM products WHERE tenant_id = ?1 AND is_active = 1 LIMIT 1",
            params![tenant_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    let has_cash_session = conn
        .query_row(
            "SELECT id FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
             LIMIT 1",
            params![tenant_id, site_id, user_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();

    Ok(FirstSaleReadinessOutput {
        completed: false,
        steps: vec![
            FirstSaleReadinessStep {
                id: "product",
                completed: has_product,
            },
            FirstSaleReadinessStep {
                id: "cashSession",
                completed: has_cash_session,
            },
            FirstSaleReadinessStep {
                id: "firstSale",
                completed: false,
            },
        ],
    })
}

fn vertical_profile_for(business_type: Option<&str>) -> Option<&'static str> {
    match business_type? {
        "pharmacy" => Some("pharmacy"),
        "hardware" => Some("hardware"),
        "butchery" => Some("butchery"),
        "restaurant" | "quickservice" => Some("restaurant"),
        _ => Some("retail"),
    }
}

fn vertical_check(
    id: &'static str,
    status: &'static str,
    configured_count: i64,
    cta: Option<ReadinessCta>,
) -> VerticalReadinessCheck {
    VerticalReadinessCheck {
        id,
        status,
        configured_count: configured_count.max(0),
        cta,
    }
}

fn configured_check(
    id: &'static str,
    configured_count: i64,
    route: &str,
) -> VerticalReadinessCheck {
    vertical_check(
        id,
        if configured_count > 0 {
            "ready"
        } else {
            "attention"
        },
        configured_count,
        Some(ReadinessCta {
            route: route.to_string(),
            tab: None,
        }),
    )
}

/// Validates a `site_peripherals.config_json` object against `wedgeScannerConfigSchema`
/// and returns true iff valid AND `gs1Scheme != "none"`.
fn is_weighted_wedge_scanner_config(raw: Option<&str>) -> bool {
    let val: Value = match raw {
        Some(s) if !s.trim().is_empty() => match serde_json::from_str(s) {
            Ok(v) => v,
            Err(_) => return false,
        },
        _ => Value::Object(Map::new()),
    };
    let Value::Object(obj) = val else {
        return false;
    };

    const ALLOWED_KEYS: &[&str] = &[
        "minLength",
        "maxLength",
        "interCharGapMs",
        "endOfScan",
        "prefix",
        "suffix",
        "gs1Scheme",
        "gs1Prefixes",
        "gs1PriceDivisor",
    ];
    if obj.keys().any(|k| !ALLOWED_KEYS.contains(&k.as_str())) {
        return false;
    }

    let read_int_range = |key: &str, min: i64, max: i64, default: i64| -> Option<i64> {
        match obj.get(key) {
            None => Some(default),
            Some(v) => {
                let n = v.as_i64()?;
                if v.as_f64().is_some_and(|f| f.fract() != 0.0) {
                    return None;
                }
                (min..=max).contains(&n).then_some(n)
            }
        }
    };

    let Some(min_length) = read_int_range("minLength", 2, 64, 6) else {
        return false;
    };
    let Some(max_length) = read_int_range("maxLength", 2, 64, 32) else {
        return false;
    };
    if min_length > max_length {
        return false;
    }
    if read_int_range("interCharGapMs", 10, 500, 30).is_none() {
        return false;
    }
    if let Some(eos) = obj.get("endOfScan")
        && !matches!(eos.as_str(), Some("enter" | "tab" | "gap-only"))
    {
        return false;
    }
    if let Some(p) = obj.get("prefix")
        && !p.is_string()
    {
        return false;
    }
    if let Some(s) = obj.get("suffix")
        && !s.is_string()
    {
        return false;
    }

    let gs1_scheme = match obj.get("gs1Scheme") {
        None => "generic",
        Some(v) => match v.as_str() {
            Some(s) if GS1_SCHEMES.contains(&s) => s,
            _ => return false,
        },
    };

    if let Some(prefixes_val) = obj.get("gs1Prefixes") {
        let Some(po) = prefixes_val.as_object() else {
            return false;
        };
        if po.len() != 2 || !po.contains_key("weight") || !po.contains_key("price") {
            return false;
        }
        let (Some(w), Some(p)) = (
            po.get("weight").and_then(Value::as_array),
            po.get("price").and_then(Value::as_array),
        ) else {
            return false;
        };
        if w.len() > GS1_IN_STORE_PREFIXES.len() || p.len() > GS1_IN_STORE_PREFIXES.len() {
            return false;
        }
        let mut seen = HashSet::new();
        for item in w.iter().chain(p.iter()) {
            let Some(s) = item.as_str() else {
                return false;
            };
            if !GS1_IN_STORE_PREFIXES.contains(&s) || !seen.insert(s) {
                return false;
            }
        }
        if seen.is_empty() {
            return false;
        }
    }

    if let Some(div) = obj.get("gs1PriceDivisor")
        && !matches!(div.as_i64(), Some(1 | 100))
    {
        return false;
    }

    gs1_scheme != "none"
}

struct PharmacyKeys {
    encryption: [u8; 32],
    digest: [u8; 32],
}

fn load_pharmacy_evidence_keys(conn: &Connection) -> Result<Option<PharmacyKeys>, DbError> {
    let secret: Option<String> = conn
        .query_row(
            "SELECT secret_material FROM pharmacy_evidence_keys WHERE id = 'evidence-v1' LIMIT 1",
            [],
            |r| r.get(0),
        )
        .optional()?;
    let Some(secret) = secret else {
        return Ok(None);
    };
    if secret.trim() != secret || secret.len() < 32 {
        return Ok(None);
    }

    let mut enc_hasher = Sha256::new();
    enc_hasher.update(b"puntovivo:pharmacy-evidence:encryption:v1");
    enc_hasher.update(secret.as_bytes());
    let encryption: [u8; 32] = enc_hasher.finalize().into();

    let mut dig_hasher = Sha256::new();
    dig_hasher.update(b"puntovivo:pharmacy-evidence:digest:v1");
    dig_hasher.update(secret.as_bytes());
    let digest: [u8; 32] = dig_hasher.finalize().into();

    Ok(Some(PharmacyKeys { encryption, digest }))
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

fn normalize_pharmacy_reference(value: &str) -> String {
    let nfkc: String = value.nfkc().collect();
    let collapsed = nfkc.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.to_uppercase()
}

fn hmac_pharmacy_digest(digest_key: &[u8; 32], domain: &[u8], reference: &str) -> String {
    type HmacSha256 = Hmac<Sha256>;
    let mut mac = <HmacSha256 as Mac>::new_from_slice(digest_key).expect("32-byte key");
    mac.update(domain);
    mac.update(b"\0");
    mac.update(normalize_pharmacy_reference(reference).as_bytes());
    hex::encode(mac.finalize().into_bytes())
}

fn ct_eq_str(a: &str, b: &str) -> bool {
    a.len() == b.len() && bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}

struct PharmacyAuthRow {
    id: String,
    tenant_id: String,
    country_code: String,
    credential_type: String,
    credential_digest: String,
    sealed_credential: String,
}

fn verify_pharmacy_professional_credential(keys: &PharmacyKeys, row: &PharmacyAuthRow) -> bool {
    if row.sealed_credential.len() > MAX_SEALED_EVIDENCE_CHARS {
        return false;
    }
    let parts: Vec<&str> = row.sealed_credential.split('.').collect();
    if parts.len() != 5 {
        return false;
    }
    let (version, purpose, iv_b64, tag_b64, ct_b64) =
        (parts[0], parts[1], parts[2], parts[3], parts[4]);
    if (version != "v1" && version != "v2") || purpose != "professional-credential" {
        return false;
    }
    let Some(iv) = decode_canonical_base64url(iv_b64, Some(12)) else {
        return false;
    };
    let Some(tag) = decode_canonical_base64url(tag_b64, Some(16)) else {
        return false;
    };
    let Some(mut ciphertext) = decode_canonical_base64url(ct_b64, None) else {
        return false;
    };
    ciphertext.extend_from_slice(&tag);

    let aad = if version == "v1" {
        b"puntovivo:pharmacy-secret:professional-credential:v1".to_vec()
    } else {
        match serde_json::to_vec(&[
            "puntovivo:pharmacy-secret:v2",
            "professional-credential",
            row.tenant_id.as_str(),
            row.id.as_str(),
        ]) {
            Ok(bytes) => bytes,
            Err(_) => return false,
        }
    };

    let cipher = Aes256Gcm::new_from_slice(&keys.encryption).expect("32-byte AES key");
    let nonce = Nonce::from_slice(&iv);
    let Ok(plaintext) = cipher.decrypt(
        nonce,
        Payload {
            msg: &ciphertext,
            aad: &aad,
        },
    ) else {
        return false;
    };

    let Ok(Value::Object(payload)) = serde_json::from_slice::<Value>(&plaintext) else {
        return false;
    };
    let Some(reference) = payload.get("reference").and_then(Value::as_str) else {
        return false;
    };
    for field in [
        "prescriberName",
        "prescriberCredential",
        "buyerDocument",
        "notes",
    ] {
        if let Some(v) = payload.get(field)
            && !v.is_null()
            && !v.is_string()
        {
            return false;
        }
    }
    if payload.get("notes").and_then(Value::as_str) != Some(row.credential_type.as_str()) {
        return false;
    }

    let Ok(current_domain) = serde_json::to_vec(&[
        "puntovivo:pharmacy-secret:v2",
        "professional-credential",
        row.tenant_id.as_str(),
        row.country_code.as_str(),
    ]) else {
        return false;
    };
    let current_digest = hmac_pharmacy_digest(&keys.digest, &current_domain, reference);
    let legacy_digest = hmac_pharmacy_digest(
        &keys.digest,
        b"puntovivo:pharmacy-secret:professional-credential:v1",
        reference,
    );
    ct_eq_str(&row.credential_digest, &current_digest)
        || ct_eq_str(&row.credential_digest, &legacy_digest)
}

fn pharmacy_policy_allowed_and_requires_registration(
    country_code: &str,
    business_date: &str,
    classification: &str,
) -> (bool, bool) {
    if country_code == "CO" && business_date >= "2026-09-01" {
        return match classification {
            "otc" | "prescription" => (true, true),
            _ => (false, true),
        };
    }
    (classification == "otc", false)
}

/// Mirrors `buildVerticalReadiness` in `trpc/routers/setupReadiness/vertical.ts`.
pub fn build_vertical_readiness(
    conn: &Connection,
    tenant_id: &str,
) -> Result<VerticalReadinessOutput, DbError> {
    let (raw_settings, settings) = read_tenant_settings_raw(conn, tenant_id)?;
    let business_type = settings
        .get("businessType")
        .and_then(Value::as_str)
        .filter(|bt| VERTICAL_PRESET_IDS.contains(bt))
        .map(ToString::to_string);
    let Some(profile) = vertical_profile_for(business_type.as_deref()) else {
        return Ok(VerticalReadinessOutput {
            business_type,
            profile: None,
            checks: Vec::new(),
            ready_count: 0,
            attention_count: 0,
        });
    };

    let resolved_locale = resolve_tenant_locale(conn, tenant_id)?;
    let Some(tz) = crate::dashboard::parse_supported_timezone(&resolved_locale.timezone) else {
        return Ok(VerticalReadinessOutput {
            business_type,
            profile: Some(profile),
            checks: vec![vertical_check(
                "businessCalendar",
                "attention",
                0,
                Some(ReadinessCta {
                    route: "/company".to_string(),
                    tab: Some("locale".to_string()),
                }),
            )],
            ready_count: 0,
            attention_count: 1,
        });
    };
    let business_date = Utc::now().with_timezone(&tz).format("%Y-%m-%d").to_string();
    let country_code = resolved_locale.country_code;

    let (product_count, fractional_count, lot_count, serial_count): (i64, i64, i64, i64) = conn
        .query_row(
            "SELECT
                COUNT(id),
                COALESCE(SUM(CASE WHEN sell_by_fraction = 1 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN tracks_lots = 1 THEN 1 ELSE 0 END), 0),
                COALESCE(SUM(CASE WHEN tracks_serials = 1 THEN 1 ELSE 0 END), 0)
             FROM products
             WHERE tenant_id = ?1 AND is_active = 1",
            params![tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;

    let product_unit_count: i64 = conn.query_row(
        "SELECT COUNT(DISTINCT p.id)
         FROM products p
         INNER JOIN unit_x_product uxp ON uxp.product_id = p.id
         INNER JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?1 AND u.is_active = 1
         WHERE p.tenant_id = ?1 AND p.is_active = 1",
        params![tenant_id],
        |r| r.get(0),
    )?;

    let modules = resolve_modules_state(raw_settings.as_deref());
    let has_customer_display = modules.get("customer-display") == Some(&Value::Bool(true));

    let common = [
        configured_check("catalog", product_count, "/products"),
        vertical_check(
            "productUnits",
            if product_count > 0 && product_unit_count == product_count {
                "ready"
            } else {
                "attention"
            },
            product_unit_count,
            Some(ReadinessCta {
                route: "/products".to_string(),
                tab: None,
            }),
        ),
    ];
    let customer_display = vertical_check(
        "customerDisplay",
        if has_customer_display {
            "ready"
        } else {
            "not-applicable"
        },
        if has_customer_display { 1 } else { 0 },
        if has_customer_display {
            Some(ReadinessCta {
                route: "/sales".to_string(),
                tab: None,
            })
        } else {
            None
        },
    );

    let checks = match profile {
        "pharmacy" => {
            let mut stmt = conn.prepare(
                "SELECT
                    pp.classification,
                    COUNT(pp.product_id),
                    COALESCE(SUM(CASE WHEN p.tracks_lots = 1 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN LENGTH(TRIM(COALESCE(pp.sanitary_registration, ''))) > 0
                        AND (pp.registration_expires_at IS NULL OR pp.registration_expires_at >= ?2)
                        THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN pp.registration_expires_at IS NULL
                        OR pp.registration_expires_at >= ?2
                        THEN 1 ELSE 0 END), 0)
                 FROM pharmacy_product_profiles pp
                 INNER JOIN products p ON p.id = pp.product_id AND p.tenant_id = pp.tenant_id
                 WHERE pp.tenant_id = ?1 AND p.is_active = 1
                 GROUP BY pp.classification",
            )?;
            let mut profile_counts = HashMap::<String, i64>::new();
            let mut registered_counts = HashMap::<String, i64>::new();
            let mut unexpired_counts = HashMap::<String, i64>::new();
            let mut pharmacy_lot_count = 0i64;
            let rows = stmt.query_map(params![tenant_id, business_date], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                ))
            })?;
            for row in rows {
                let (cls, total, lot_tracked, registered, unexpired) = row?;
                profile_counts.insert(cls.clone(), total);
                registered_counts.insert(cls.clone(), registered);
                unexpired_counts.insert(cls, unexpired);
                pharmacy_lot_count += lot_tracked;
            }
            let pharmacy_count: i64 = profile_counts.values().sum();
            let mut supported_count = 0i64;
            for cls in ["otc", "prescription", "controlled"] {
                let (allowed, requires_reg) = pharmacy_policy_allowed_and_requires_registration(
                    &country_code,
                    &business_date,
                    cls,
                );
                if allowed {
                    supported_count += if requires_reg {
                        *registered_counts.get(cls).unwrap_or(&0)
                    } else {
                        *unexpired_counts.get(cls).unwrap_or(&0)
                    };
                }
            }
            let regulated_count = *profile_counts.get("prescription").unwrap_or(&0)
                + *profile_counts.get("controlled").unwrap_or(&0);

            let mut auth_stmt = conn.prepare(
                "SELECT a.id, a.tenant_id, a.country_code, a.credential_type,
                        a.credential_digest, a.sealed_credential
                 FROM pharmacy_professional_authorizations a
                 INNER JOIN users u ON u.id = a.user_id AND u.tenant_id = ?1 AND u.is_active = 1
                 WHERE a.tenant_id = ?1
                   AND a.status = 'active'
                   AND a.valid_from <= ?2
                   AND (a.valid_until IS NULL OR a.valid_until >= ?2)",
            )?;
            let auth_rows: Vec<PharmacyAuthRow> = auth_stmt
                .query_map(params![tenant_id, business_date], |r| {
                    Ok(PharmacyAuthRow {
                        id: r.get(0)?,
                        tenant_id: r.get(1)?,
                        country_code: r.get(2)?,
                        credential_type: r.get(3)?,
                        credential_digest: r.get(4)?,
                        sealed_credential: r.get(5)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;

            let pharmacy_keys = if auth_rows.is_empty() {
                None
            } else {
                load_pharmacy_evidence_keys(conn)?
            };
            let authorization_count = match pharmacy_keys {
                Some(ref keys) => auth_rows
                    .iter()
                    .filter(|a| {
                        a.country_code == country_code
                            && verify_pharmacy_professional_credential(keys, a)
                    })
                    .count() as i64,
                None => 0,
            };

            vec![
                common[0].clone(),
                common[1].clone(),
                configured_check("pharmacyCatalog", pharmacy_count, "/products"),
                vertical_check(
                    "lotTracking",
                    if pharmacy_count > 0 && pharmacy_lot_count == pharmacy_count {
                        "ready"
                    } else {
                        "attention"
                    },
                    pharmacy_lot_count,
                    Some(ReadinessCta {
                        route: "/inventory?view=pharmacy".to_string(),
                        tab: None,
                    }),
                ),
                vertical_check(
                    "pharmacyPolicy",
                    if pharmacy_count > 0 && supported_count == pharmacy_count {
                        "ready"
                    } else {
                        "attention"
                    },
                    supported_count,
                    Some(ReadinessCta {
                        route: "/inventory?view=pharmacy".to_string(),
                        tab: None,
                    }),
                ),
                vertical_check(
                    "pharmacyAuthorizations",
                    if regulated_count == 0 {
                        "not-applicable"
                    } else if authorization_count > 0 {
                        "ready"
                    } else {
                        "attention"
                    },
                    authorization_count,
                    if regulated_count == 0 {
                        None
                    } else {
                        Some(ReadinessCta {
                            route: "/inventory?view=pharmacy".to_string(),
                            tab: None,
                        })
                    },
                ),
                customer_display,
            ]
        }
        "hardware" => {
            let recipe_count: i64 = conn.query_row(
                "SELECT COUNT(id) FROM inventory_transformation_recipes
                 WHERE tenant_id = ?1 AND is_active = 1 AND kind IN ('cut', 'assembly')",
                params![tenant_id],
                |r| r.get(0),
            )?;
            vec![
                common[0].clone(),
                common[1].clone(),
                configured_check("fractionalSales", fractional_count, "/products"),
                configured_check("serializedInventory", serial_count, "/products"),
                configured_check(
                    "transformationRecipes",
                    recipe_count,
                    "/inventory?view=transformations",
                ),
                customer_display,
            ]
        }
        "butchery" => {
            let mut sc_stmt = conn.prepare(
                "SELECT config_json FROM site_peripherals
                 WHERE tenant_id = ?1 AND kind = 'scanner' AND driver = 'wedge' AND is_active = 1",
            )?;
            let scanner_configs: Vec<Option<String>> = sc_stmt
                .query_map(params![tenant_id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            let weighted_barcode_count = scanner_configs
                .iter()
                .filter(|cfg| is_weighted_wedge_scanner_config(cfg.as_deref()))
                .count() as i64;
            let recipe_count: i64 = conn.query_row(
                "SELECT COUNT(id) FROM inventory_transformation_recipes
                 WHERE tenant_id = ?1 AND is_active = 1 AND kind IN ('cut', 'disassembly')",
                params![tenant_id],
                |r| r.get(0),
            )?;
            vec![
                common[0].clone(),
                common[1].clone(),
                configured_check("fractionalSales", fractional_count, "/products"),
                configured_check("lotTracking", lot_count, "/inventory?view=stock"),
                configured_check("weightedBarcode", weighted_barcode_count, "/peripherals"),
                configured_check(
                    "transformationRecipes",
                    recipe_count,
                    "/inventory?view=transformations",
                ),
                customer_display,
            ]
        }
        "restaurant" => {
            let table_count: i64 = conn.query_row(
                "SELECT COUNT(id) FROM restaurant_tables WHERE tenant_id = ?1 AND is_active = 1",
                params![tenant_id],
                |r| r.get(0),
            )?;
            let station_count: i64 = conn.query_row(
                "SELECT COUNT(id) FROM kds_stations WHERE tenant_id = ?1 AND is_active = 1",
                params![tenant_id],
                |r| r.get(0),
            )?;
            let recipe_count: i64 = conn.query_row(
                "SELECT COUNT(id) FROM inventory_transformation_recipes
                 WHERE tenant_id = ?1 AND is_active = 1 AND kind IN ('recipe', 'assembly')",
                params![tenant_id],
                |r| r.get(0),
            )?;
            let has_dine_in = modules.get("dine-in") == Some(&Value::Bool(true));
            let has_kds = modules.get("kds") == Some(&Value::Bool(true));
            vec![
                common[0].clone(),
                common[1].clone(),
                vertical_check(
                    "restaurantTables",
                    if has_dine_in {
                        if table_count > 0 {
                            "ready"
                        } else {
                            "attention"
                        }
                    } else {
                        "not-applicable"
                    },
                    table_count,
                    if has_dine_in {
                        Some(ReadinessCta {
                            route: "/restaurants/tables".to_string(),
                            tab: None,
                        })
                    } else {
                        None
                    },
                ),
                vertical_check(
                    "kdsStations",
                    if has_kds {
                        if station_count > 0 {
                            "ready"
                        } else {
                            "attention"
                        }
                    } else {
                        "not-applicable"
                    },
                    station_count,
                    if has_kds {
                        Some(ReadinessCta {
                            route: "/kds".to_string(),
                            tab: None,
                        })
                    } else {
                        None
                    },
                ),
                configured_check(
                    "transformationRecipes",
                    recipe_count,
                    "/inventory?view=transformations",
                ),
                customer_display,
            ]
        }
        _ => vec![common[0].clone(), common[1].clone(), customer_display],
    };

    let ready_count = checks.iter().filter(|c| c.status == "ready").count() as i64;
    let attention_count = checks.iter().filter(|c| c.status == "attention").count() as i64;

    Ok(VerticalReadinessOutput {
        business_type,
        profile: Some(profile),
        checks,
        ready_count,
        attention_count,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_colombian_nit_with_and_without_dv() {
        assert!(validate_co_nit("900373115"));
        assert!(validate_co_nit("900373115-3"));
        assert!(validate_co_nit("900.373.115-3"));
        assert!(!validate_co_nit("900373115-4"));
        assert!(!validate_co_nit("12345"));
    }

    #[test]
    fn wedge_scanner_config_matches_zod_rules() {
        assert!(is_weighted_wedge_scanner_config(None));
        assert!(is_weighted_wedge_scanner_config(Some("{}")));
        assert!(!is_weighted_wedge_scanner_config(Some(
            r#"{"gs1Scheme":"none"}"#
        )));
        assert!(is_weighted_wedge_scanner_config(Some(
            r#"{"gs1Scheme":"co","gs1PriceDivisor":1,"gs1Prefixes":{"weight":["20"],"price":["21"]}}"#
        )));
        assert!(!is_weighted_wedge_scanner_config(Some(
            r#"{"gs1Scheme":"co","unknownKey":1}"#
        )));
        assert!(!is_weighted_wedge_scanner_config(Some(
            r#"{"minLength":20,"maxLength":10}"#
        )));
    }

    #[test]
    fn dian_flag_falls_through_explicit_null_to_camel_case() {
        let map = serde_json::from_value::<Map<String, Value>>(serde_json::json!({
            "fiscal_dian_enabled": null,
            "fiscalDianEnabled": true
        }))
        .unwrap();
        assert!(is_dian_flag_on(&map));
    }
}
