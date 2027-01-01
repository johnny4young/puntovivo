//! Multi-country fiscal settings repository (CO / MX / CL) mirroring
//! `packages/server/src/trpc/routers/fiscal-settings.ts` and
//! `packages/server/src/services/fiscal/{packs/{co,mx,cl}/*,contingency-restoration,orchestrator/intents}.ts`.

use chrono::{DateTime, Datelike, NaiveDate, SecondsFormat, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::read_tenant_settings_json;
use crate::fiscal_numbering::{FiscalNumberingError, assert_contingency_range_free_tx};
use crate::locale::resolve_tenant_locale;
use crate::{DbError, now_epoch_ms, now_iso_utc};

pub const DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS: i64 = 300;
pub const MIN_CLOCK_SKEW_THRESHOLD_SECONDS: i64 = 30;
pub const MAX_CLOCK_SKEW_THRESHOLD_SECONDS: i64 = 3600;
pub const DEFAULT_CLOCK_SKEW_WARN_SECONDS: i64 = 60;
pub const DEFAULT_CLOCK_SKEW_STALENESS_MS: i64 = 15 * 60_000;
pub const CLOCK_SKEW_BACKWARD_GRACE_MS: i64 = 60_000;
pub const CLOCK_SKEW_MIN_PERSIST_DELTA_MS: i64 = 5_000;
pub const DIAN_CONTINGENCY_WINDOW_MS: i64 = 48 * 60 * 60 * 1000;

pub const DIAN_SOAP_ENDPOINT_PROD: &str = "https://vpfe.dian.gov.co/WcfDianCustomerServices.svc";
pub const DIAN_SOAP_ENDPOINT_HAB: &str = "https://vpfe-hab.dian.gov.co/WcfDianCustomerServices.svc";

const DIAN_TAX_LEVEL_CODES: &[&str] = &["O-13", "O-15", "O-23", "O-47", "R-99-PN"];
const RETIRED_NUMBERING_KEYS: &[&str] = &["dianResolutionNumber", "prefix", "rangeFrom", "rangeTo"];

const MX_REGIMEN_CODES: &[&str] = &[
    "601", "603", "605", "606", "607", "608", "609", "610", "611", "612", "614", "615", "616",
    "620", "621", "622", "623", "624", "625", "626", "628", "629", "630",
];

const CL_GIRO_CODES: &[&str] = &[
    "4711", "4719", "4721", "4722", "4723", "4730", "4741", "4742", "4751", "4752", "4753", "4759",
    "4761", "4762", "4763", "4771", "4772", "4773", "4774", "4630", "4641", "4690", "5610", "5621",
    "5629", "5630", "9511", "9521", "9602", "4520",
];

const CL_COMUNA_CODES: &[i64] = &[
    13101, 13102, 13103, 13105, 13107, 13110, 13111, 13114, 13115, 13117, 13119, 13120, 13123,
    13125, 13126, 13128, 13131, 13132, 13133, 13201, 1101, 2101, 3101, 4101, 5109, 6101, 7101,
    8101, 9112, 10101, 11101, 12101, 14101, 15101, 16101,
];

const MX_BLACKLISTED_PREFIXES: &[&str] = &[
    "BUEI", "BUEY", "CACA", "CACO", "CAGA", "CAGO", "CAKA", "CAKO", "COGE", "COJA", "COJE", "COJI",
    "COJO", "CULO", "FETO", "GUEY", "JOTO", "KACA", "KACO", "KAGA", "KAGO", "KAKA", "KAKO", "KOGE",
    "KOJO", "KULO", "MAME", "MAMO", "MEAR", "MEAS", "MEON", "MIAR", "MION", "MOCO", "MULA", "PEDA",
    "PEDO", "PENE", "PUTA", "PUTO", "QULO", "RATA", "RUIN", "BUI", "COJ", "CUL", "KGA", "MEA",
    "PUT",
];

#[derive(Debug)]
pub enum FiscalSettingsError {
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Db(DbError),
}

impl From<DbError> for FiscalSettingsError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for FiscalSettingsError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

impl From<FiscalNumberingError> for FiscalSettingsError {
    fn from(value: FiscalNumberingError) -> Self {
        match value {
            FiscalNumberingError::Conflict {
                error_code,
                message,
                details,
            } => Self::Conflict {
                error_code,
                message,
                details,
            },
            FiscalNumberingError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code,
                message,
                details,
            },
            FiscalNumberingError::NotFound { message, .. } => Self::BadRequest {
                error_code: "FISCAL_NUMBERING_RANGE_INVALID",
                message,
                details: None,
            },
            FiscalNumberingError::Db(e) => Self::Db(e),
        }
    }
}

// ============================================================================
// Validation DTOs
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalValidationIssueDto {
    pub code: &'static str,
    pub message: String,
    pub field: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalValidationResultDto {
    pub ok: bool,
    pub issues: Vec<FiscalValidationIssueDto>,
}

// ============================================================================
// Country validators (NIT / RFC / RUT)
// ============================================================================

#[derive(Debug, Clone)]
pub struct NitValidation {
    pub valid: bool,
    pub nit: String,
    pub verification_digit: Option<u32>,
    pub reason: &'static str,
}

pub fn compute_nit_dv(nit_digits: &str) -> u32 {
    const WEIGHTS: [u32; 15] = [3, 7, 13, 17, 19, 23, 29, 37, 41, 43, 47, 53, 59, 67, 71];
    let bytes = nit_digits.as_bytes();
    let mut sum = 0u32;
    for (i, &b) in bytes.iter().rev().enumerate() {
        let digit = (b - b'0') as u32;
        if let Some(&w) = WEIGHTS.get(i) {
            sum += digit * w;
        }
    }
    let rem = sum % 11;
    if rem > 1 { 11 - rem } else { rem }
}

pub fn validate_nit(input: &str) -> NitValidation {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return NitValidation {
            valid: false,
            nit: String::new(),
            verification_digit: None,
            reason: "empty",
        };
    }

    let mut base_part = trimmed;
    let mut provided_digit: Option<u32> = None;
    if let Some(dash_idx) = trimmed.rfind('-') {
        let dv_candidate = trimmed[dash_idx + 1..].trim();
        if dv_candidate.len() == 1 && dv_candidate.bytes().all(|b| b.is_ascii_digit()) {
            provided_digit = dv_candidate.parse::<u32>().ok();
            base_part = &trimmed[..dash_idx];
        }
    }

    let nit: String = base_part
        .chars()
        .filter(|c| *c != '.' && !c.is_whitespace())
        .collect();
    if nit.is_empty() || !nit.bytes().all(|b| b.is_ascii_digit()) {
        return NitValidation {
            valid: false,
            nit,
            verification_digit: None,
            reason: "non_numeric",
        };
    }
    if nit.len() < 9 {
        return NitValidation {
            valid: false,
            nit,
            verification_digit: None,
            reason: "too_short",
        };
    }
    if nit.len() > 10 {
        return NitValidation {
            valid: false,
            nit,
            verification_digit: None,
            reason: "too_long",
        };
    }

    let dv = compute_nit_dv(&nit);
    if provided_digit.is_some_and(|p| p != dv) {
        return NitValidation {
            valid: false,
            nit,
            verification_digit: Some(dv),
            reason: "dv_mismatch",
        };
    }

    NitValidation {
        valid: true,
        nit,
        verification_digit: Some(dv),
        reason: "ok",
    }
}

pub fn normalize_dian_tax_level_code(value: &str) -> Option<String> {
    let mut seen = Vec::new();
    for part in value.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        if !DIAN_TAX_LEVEL_CODES.contains(&part) {
            return None;
        }
        if !seen.contains(&part) {
            seen.push(part);
        }
    }
    if seen.is_empty() {
        None
    } else {
        Some(seen.join(";"))
    }
}

#[derive(Debug, Clone)]
pub enum RfcValidation {
    Ok { normalized: String },
    Err { code: &'static str, message: String },
}

fn sat_char_value(ch: char) -> Option<u32> {
    match ch {
        '0'..='9' => Some((ch as u32) - ('0' as u32)),
        'A'..='Z' => Some(10 + (ch as u32) - ('A' as u32)),
        'Ñ' => Some(36),
        ' ' => Some(37),
        _ => None,
    }
}

fn verify_rfc_homoclave(chars: &[char], is_pm: bool) -> bool {
    let name_len = if is_pm { 3 } else { 4 };
    let homoclave = &chars[name_len + 6..];
    if homoclave.len() != 3 {
        return false;
    }

    let mut full: Vec<char> = Vec::with_capacity(10);
    if is_pm {
        full.push(' ');
    }
    full.extend_from_slice(&chars[..name_len + 6]);

    let mut weighted_sum = 0u32;
    for (i, &ch) in full.iter().enumerate() {
        let Some(val) = sat_char_value(ch) else {
            return true;
        };
        let weight = 13u32.saturating_sub(i as u32);
        weighted_sum += val * weight;
    }

    let checksum = weighted_sum % 11;
    let expected = match checksum {
        0 => '0',
        10 => 'A',
        n => char::from_digit(n, 10).unwrap_or('0'),
    };
    homoclave[2] == expected
}

fn is_valid_rfc_date(date_part: &str) -> bool {
    if date_part.len() != 6 || !date_part.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let Ok(yy) = date_part[0..2].parse::<i32>() else {
        return false;
    };
    let Ok(mm) = date_part[2..4].parse::<u32>() else {
        return false;
    };
    let Ok(dd) = date_part[4..6].parse::<u32>() else {
        return false;
    };
    let full_year = if yy >= 30 { 1900 + yy } else { 2000 + yy };
    NaiveDate::from_ymd_opt(full_year, mm, dd).is_some()
}

pub fn validate_rfc(input: &str) -> RfcValidation {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return RfcValidation::Err {
            code: "EMPTY",
            message: "El RFC es obligatorio.".to_string(),
        };
    }

    let normalized = trimmed.to_uppercase();
    let chars: Vec<char> = normalized.chars().collect();
    if chars.len() != 12 && chars.len() != 13 {
        return RfcValidation::Err {
            code: "INVALID_LENGTH",
            message: format!(
                "El RFC debe tener 12 caracteres (persona moral) o 13 (persona física); recibido {}.",
                chars.len()
            ),
        };
    }

    if normalized == "XEXX010101000" || normalized == "XAXX010101000" {
        return RfcValidation::Ok { normalized };
    }

    let is_pm = chars.len() == 12;
    let name_len = if is_pm { 3 } else { 4 };
    let name_part: String = chars[..name_len].iter().collect();
    let date_part: String = chars[name_len..name_len + 6].iter().collect();
    let homoclave: String = chars[name_len + 6..].iter().collect();

    if !name_part
        .chars()
        .all(|c| c.is_ascii_uppercase() || c == 'Ñ' || c == '&')
    {
        return RfcValidation::Err {
            code: "INVALID_STRUCTURE",
            message: "Las primeras letras del RFC deben ser sólo caracteres del alfabeto."
                .to_string(),
        };
    }
    if homoclave.len() != 3
        || !homoclave
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit())
    {
        return RfcValidation::Err {
            code: "INVALID_STRUCTURE",
            message: "La homoclave debe tener 3 caracteres alfanuméricos.".to_string(),
        };
    }

    if !is_valid_rfc_date(&date_part) {
        return RfcValidation::Err {
            code: "INVALID_DATE",
            message: "La fecha embebida en el RFC no es una fecha calendario válida.".to_string(),
        };
    }

    if MX_BLACKLISTED_PREFIXES.contains(&name_part.as_str()) {
        return RfcValidation::Err {
            code: "BLACKLISTED",
            message: "El RFC contiene una combinación de letras que el SAT no permite.".to_string(),
        };
    }

    if !verify_rfc_homoclave(&chars, is_pm) {
        return RfcValidation::Err {
            code: "INVALID_HOMOCLAVE",
            message: "La homoclave del RFC no coincide con el dígito verificador esperado."
                .to_string(),
        };
    }

    RfcValidation::Ok { normalized }
}

pub fn find_mx_regimen_fiscal(code: &str) -> bool {
    MX_REGIMEN_CODES.contains(&code)
}

#[derive(Debug, Clone)]
pub enum RutValidation {
    Ok { normalized: String },
    Err { code: &'static str, message: String },
}

fn compute_rut_dv(mut body: u64) -> char {
    const WEIGHTS: [u64; 6] = [2, 3, 4, 5, 6, 7];
    let mut sum = 0u64;
    let mut i = 0usize;
    while body > 0 {
        let digit = body % 10;
        sum += digit * WEIGHTS[i % WEIGHTS.len()];
        body /= 10;
        i += 1;
    }
    match 11 - (sum % 11) {
        11 => '0',
        10 => 'K',
        n => char::from_digit(n as u32, 10).unwrap_or('0'),
    }
}

pub fn validate_rut(input: &str) -> RutValidation {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return RutValidation::Err {
            code: "EMPTY",
            message: "El RUT es obligatorio.".to_string(),
        };
    }

    let mut s = trimmed.to_uppercase().replace('.', "");
    if !s.contains('-')
        && s.len() >= 2
        && s.chars()
            .last()
            .is_some_and(|c| c.is_ascii_digit() || c == 'K')
    {
        let split = s.len() - 1;
        s = format!("{}-{}", &s[..split], &s[split..]);
    }

    if s == "55555555-5" {
        return RutValidation::Ok { normalized: s };
    }

    let Some((body_str, dv_str)) = s.split_once('-') else {
        return RutValidation::Err {
            code: "INVALID_FORMAT",
            message: "El RUT debe tener el formato cuerpo-dígito (p. ej. 12345678-K).".to_string(),
        };
    };

    if body_str.is_empty()
        || body_str.len() > 8
        || !body_str.bytes().all(|b| b.is_ascii_digit())
        || dv_str.len() != 1
        || !dv_str
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_digit() || c == 'K')
    {
        return RutValidation::Err {
            code: "INVALID_FORMAT",
            message: "El RUT debe tener el formato cuerpo-dígito (p. ej. 12345678-K).".to_string(),
        };
    }

    let Ok(body) = body_str.parse::<u64>() else {
        return RutValidation::Err {
            code: "INVALID_FORMAT",
            message: "El cuerpo del RUT debe ser un número positivo.".to_string(),
        };
    };
    if body < 1 {
        return RutValidation::Err {
            code: "INVALID_FORMAT",
            message: "El cuerpo del RUT debe ser un número positivo.".to_string(),
        };
    }

    let dv = dv_str.chars().next().unwrap_or('0');
    let expected = compute_rut_dv(body);
    if dv != expected {
        return RutValidation::Err {
            code: "INVALID_VERIFIER",
            message: format!("El dígito verificador no coincide con el esperado ({expected})."),
        };
    }

    RutValidation::Ok { normalized: s }
}

pub fn find_cl_giro_comercial(code: &str) -> bool {
    let normalized = code.replace('.', "");
    CL_GIRO_CODES.contains(&normalized.as_str())
}

pub fn find_cl_comuna(code: i64) -> bool {
    CL_COMUNA_CODES.contains(&code)
}

// ============================================================================
// Country settings models
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MxFiscalSettingsDto {
    pub enabled: bool,
    pub rfc: Option<String>,
    pub regimen_fiscal_code: Option<String>,
    pub lugar_expedicion: Option<String>,
    pub environment: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClFiscalSettingsDto {
    pub enabled: bool,
    pub rut: Option<String>,
    pub giro_code: Option<String>,
    pub comuna_code: Option<i64>,
    pub casa_matriz: Option<String>,
    pub environment: String,
}

#[derive(Debug, Clone)]
pub struct CoFiscalSettings {
    pub enabled: bool,
    pub nit: Option<String>,
    pub environment: String,
    pub software_id: Option<String>,
    pub software_pin: Option<String>,
    pub dian_outage_declared: bool,
    pub dian_outage_started_at: Option<String>,
    pub dian_outage_restored_at: Option<String>,
    pub contingency_resolution_number: Option<String>,
    pub contingency_prefix: Option<String>,
    pub contingency_range_from: Option<i64>,
    pub contingency_range_to: Option<i64>,
    pub contingency_current_number: Option<i64>,
    pub organization_type: Option<String>,
    pub tax_level_code: Option<String>,
    pub tax_regime_code: Option<String>,
    pub municipality_code: Option<String>,
    pub municipality_name: Option<String>,
    pub department_code: Option<String>,
    pub department_name: Option<String>,
    pub address_line: Option<String>,
    pub postal_zone: Option<String>,
    pub merchant_registration: Option<String>,
    pub fiscal_email: Option<String>,
    pub clock_skew_threshold_seconds: i64,
    pub last_clock_skew_ms: Option<i64>,
    pub last_clock_skew_measured_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CoFiscalSettingsViewDto {
    pub enabled: bool,
    pub nit: Option<String>,
    pub environment: String,
    pub software_id: Option<String>,
    pub software_pin_configured: bool,
    pub dian_outage_declared: bool,
    pub dian_outage_started_at: Option<String>,
    pub dian_outage_restored_at: Option<String>,
    pub contingency_resolution_number: Option<String>,
    pub contingency_prefix: Option<String>,
    pub contingency_range_from: Option<i64>,
    pub contingency_range_to: Option<i64>,
    pub contingency_current_number: Option<i64>,
    pub organization_type: Option<String>,
    pub tax_level_code: Option<String>,
    pub tax_regime_code: Option<String>,
    pub municipality_code: Option<String>,
    pub municipality_name: Option<String>,
    pub department_code: Option<String>,
    pub department_name: Option<String>,
    pub address_line: Option<String>,
    pub postal_zone: Option<String>,
    pub merchant_registration: Option<String>,
    pub fiscal_email: Option<String>,
    pub clock_skew_threshold_seconds: i64,
    pub last_clock_skew_ms: Option<i64>,
    pub last_clock_skew_measured_at: Option<String>,
}

impl CoFiscalSettings {
    pub fn to_view(&self) -> CoFiscalSettingsViewDto {
        CoFiscalSettingsViewDto {
            enabled: self.enabled,
            nit: self.nit.clone(),
            environment: self.environment.clone(),
            software_id: self.software_id.clone(),
            software_pin_configured: self.software_pin.is_some(),
            dian_outage_declared: self.dian_outage_declared,
            dian_outage_started_at: self.dian_outage_started_at.clone(),
            dian_outage_restored_at: self.dian_outage_restored_at.clone(),
            contingency_resolution_number: self.contingency_resolution_number.clone(),
            contingency_prefix: self.contingency_prefix.clone(),
            contingency_range_from: self.contingency_range_from,
            contingency_range_to: self.contingency_range_to,
            contingency_current_number: self.contingency_current_number,
            organization_type: self.organization_type.clone(),
            tax_level_code: self.tax_level_code.clone(),
            tax_regime_code: self.tax_regime_code.clone(),
            municipality_code: self.municipality_code.clone(),
            municipality_name: self.municipality_name.clone(),
            department_code: self.department_code.clone(),
            department_name: self.department_name.clone(),
            address_line: self.address_line.clone(),
            postal_zone: self.postal_zone.clone(),
            merchant_registration: self.merchant_registration.clone(),
            fiscal_email: self.fiscal_email.clone(),
            clock_skew_threshold_seconds: self.clock_skew_threshold_seconds,
            last_clock_skew_ms: self.last_clock_skew_ms,
            last_clock_skew_measured_at: self.last_clock_skew_measured_at.clone(),
        }
    }
}

fn read_non_empty_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string)
}

fn read_non_empty_raw_str(obj: &Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn read_non_negative_int(obj: &Map<String, Value>, key: &str) -> Option<i64> {
    obj.get(key).and_then(Value::as_i64).filter(|&v| v >= 0)
}

fn read_finite_i64(obj: &Map<String, Value>, key: &str) -> Option<i64> {
    obj.get(key).and_then(|v| {
        v.as_i64().or_else(|| {
            v.as_f64()
                .filter(|f| f.is_finite())
                .map(|f| f.round() as i64)
        })
    })
}

pub fn read_mx_fiscal_settings(settings: &Value) -> MxFiscalSettingsDto {
    let Some(mx) = settings
        .get("fiscal")
        .and_then(Value::as_object)
        .and_then(|f| f.get("mx"))
        .and_then(Value::as_object)
    else {
        return MxFiscalSettingsDto {
            enabled: false,
            rfc: None,
            regimen_fiscal_code: None,
            lugar_expedicion: None,
            environment: "sandbox".to_string(),
        };
    };

    let environment = match mx.get("environment").and_then(Value::as_str) {
        Some("production") => "production",
        _ => "sandbox",
    };

    MxFiscalSettingsDto {
        enabled: mx.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        rfc: read_non_empty_raw_str(mx, "rfc"),
        regimen_fiscal_code: read_non_empty_raw_str(mx, "regimenFiscalCode"),
        lugar_expedicion: read_non_empty_raw_str(mx, "lugarExpedicion"),
        environment: environment.to_string(),
    }
}

pub fn read_cl_fiscal_settings(settings: &Value) -> ClFiscalSettingsDto {
    let Some(cl) = settings
        .get("fiscal")
        .and_then(Value::as_object)
        .and_then(|f| f.get("cl"))
        .and_then(Value::as_object)
    else {
        return ClFiscalSettingsDto {
            enabled: false,
            rut: None,
            giro_code: None,
            comuna_code: None,
            casa_matriz: None,
            environment: "certificacion".to_string(),
        };
    };

    let environment = match cl.get("environment").and_then(Value::as_str) {
        Some("produccion") => "produccion",
        _ => "certificacion",
    };

    ClFiscalSettingsDto {
        enabled: cl.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        rut: read_non_empty_raw_str(cl, "rut"),
        giro_code: read_non_empty_raw_str(cl, "giroCode"),
        comuna_code: cl.get("comunaCode").and_then(Value::as_i64),
        casa_matriz: read_non_empty_raw_str(cl, "casaMatriz"),
        environment: environment.to_string(),
    }
}

pub fn read_co_fiscal_settings(settings: &Value) -> CoFiscalSettings {
    let enabled = settings
        .get("fiscal_dian_enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let default_co = CoFiscalSettings {
        enabled,
        nit: None,
        environment: "habilitacion".to_string(),
        software_id: None,
        software_pin: None,
        dian_outage_declared: false,
        dian_outage_started_at: None,
        dian_outage_restored_at: None,
        contingency_resolution_number: None,
        contingency_prefix: None,
        contingency_range_from: None,
        contingency_range_to: None,
        contingency_current_number: None,
        organization_type: None,
        tax_level_code: None,
        tax_regime_code: None,
        municipality_code: None,
        municipality_name: None,
        department_code: None,
        department_name: None,
        address_line: None,
        postal_zone: None,
        merchant_registration: None,
        fiscal_email: None,
        clock_skew_threshold_seconds: DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS,
        last_clock_skew_ms: None,
        last_clock_skew_measured_at: None,
    };

    let Some(co) = settings
        .get("fiscal")
        .and_then(Value::as_object)
        .and_then(|f| f.get("co"))
        .and_then(Value::as_object)
    else {
        return default_co;
    };

    let environment = match co.get("environment").and_then(Value::as_str) {
        Some("produccion") => "produccion",
        _ => "habilitacion",
    };

    let threshold = co
        .get("clockSkewThresholdSeconds")
        .and_then(Value::as_i64)
        .filter(|&v| {
            (MIN_CLOCK_SKEW_THRESHOLD_SECONDS..=MAX_CLOCK_SKEW_THRESHOLD_SECONDS).contains(&v)
        })
        .unwrap_or(DEFAULT_CLOCK_SKEW_THRESHOLD_SECONDS);

    CoFiscalSettings {
        enabled,
        nit: read_non_empty_str(co, "nit"),
        environment: environment.to_string(),
        software_id: read_non_empty_str(co, "softwareId"),
        software_pin: read_non_empty_str(co, "softwarePin"),
        dian_outage_declared: co
            .get("dianOutageDeclared")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        dian_outage_started_at: read_non_empty_str(co, "dianOutageStartedAt"),
        dian_outage_restored_at: read_non_empty_str(co, "dianOutageRestoredAt"),
        contingency_resolution_number: read_non_empty_str(co, "contingencyResolutionNumber"),
        contingency_prefix: read_non_empty_str(co, "contingencyPrefix"),
        contingency_range_from: read_non_negative_int(co, "contingencyRangeFrom"),
        contingency_range_to: read_non_negative_int(co, "contingencyRangeTo"),
        contingency_current_number: read_non_negative_int(co, "contingencyCurrentNumber"),
        organization_type: co
            .get("organizationType")
            .and_then(Value::as_str)
            .filter(|v| *v == "1" || *v == "2")
            .map(ToString::to_string),
        tax_level_code: read_non_empty_str(co, "taxLevelCode"),
        tax_regime_code: co
            .get("taxRegimeCode")
            .and_then(Value::as_str)
            .filter(|v| *v == "48" || *v == "49")
            .map(ToString::to_string),
        municipality_code: read_non_empty_str(co, "municipalityCode"),
        municipality_name: read_non_empty_str(co, "municipalityName"),
        department_code: read_non_empty_str(co, "departmentCode"),
        department_name: read_non_empty_str(co, "departmentName"),
        address_line: read_non_empty_str(co, "addressLine"),
        postal_zone: read_non_empty_str(co, "postalZone"),
        merchant_registration: read_non_empty_str(co, "merchantRegistration"),
        fiscal_email: read_non_empty_str(co, "fiscalEmail"),
        clock_skew_threshold_seconds: threshold,
        last_clock_skew_ms: read_finite_i64(co, "lastClockSkewMs"),
        last_clock_skew_measured_at: read_non_empty_str(co, "lastClockSkewMeasuredAt"),
    }
}

// ============================================================================
// Country config validators
// ============================================================================

pub fn validate_mx_config(mx: &MxFiscalSettingsDto) -> FiscalValidationResultDto {
    let mut issues = Vec::new();
    match mx.rfc.as_deref() {
        None => issues.push(FiscalValidationIssueDto {
            code: "MISSING_RFC",
            field: "fiscal.mx.rfc",
            message: "Capture el RFC del emisor antes de habilitar la emisión.".to_string(),
        }),
        Some(rfc) => {
            if let RfcValidation::Err { message, .. } = validate_rfc(rfc) {
                issues.push(FiscalValidationIssueDto {
                    code: "MISSING_RFC",
                    field: "fiscal.mx.rfc",
                    message: format!(
                        "El RFC del emisor no es válido según las reglas del SAT. {message}"
                    ),
                });
            }
        }
    }

    match mx.regimen_fiscal_code.as_deref() {
        None => issues.push(FiscalValidationIssueDto {
            code: "MISSING_RESOLUTION",
            field: "fiscal.mx.regimenFiscalCode",
            message: "Capture el régimen fiscal del emisor.".to_string(),
        }),
        Some(code) if !find_mx_regimen_fiscal(code) => issues.push(FiscalValidationIssueDto {
            code: "MISSING_RESOLUTION",
            field: "fiscal.mx.regimenFiscalCode",
            message: "El código del régimen fiscal no existe en el catálogo SAT.".to_string(),
        }),
        Some(_) => {}
    }

    match mx.lugar_expedicion.as_deref() {
        None => issues.push(FiscalValidationIssueDto {
            code: "MISSING_CERTIFICATE",
            field: "fiscal.mx.lugarExpedicion",
            message: "Capture el lugar de expedición (código postal de 5 dígitos).".to_string(),
        }),
        Some(cp) if !(cp.len() == 5 && cp.bytes().all(|b| b.is_ascii_digit())) => {
            issues.push(FiscalValidationIssueDto {
                code: "MISSING_CERTIFICATE",
                field: "fiscal.mx.lugarExpedicion",
                message: "El lugar de expedición debe ser un código postal de 5 dígitos."
                    .to_string(),
            });
        }
        Some(_) => {}
    }

    if mx.environment != "sandbox" && mx.environment != "production" {
        issues.push(FiscalValidationIssueDto {
            code: "INVALID_ENVIRONMENT",
            field: "fiscal.mx.environment",
            message: "El ambiente debe ser sandbox o production.".to_string(),
        });
    }

    FiscalValidationResultDto {
        ok: issues.is_empty(),
        issues,
    }
}

pub fn validate_cl_config(cl: &ClFiscalSettingsDto) -> FiscalValidationResultDto {
    let mut issues = Vec::new();
    match cl.rut.as_deref() {
        None => issues.push(FiscalValidationIssueDto {
            code: "MISSING_RUT",
            field: "fiscal.cl.rut",
            message: "Capture el RUT del emisor antes de habilitar la emisión.".to_string(),
        }),
        Some(rut) => {
            if let RutValidation::Err { message, .. } = validate_rut(rut) {
                issues.push(FiscalValidationIssueDto {
                    code: "MISSING_RUT",
                    field: "fiscal.cl.rut",
                    message: format!(
                        "El RUT del emisor no es válido según las reglas del SII. {message}"
                    ),
                });
            }
        }
    }

    match cl.giro_code.as_deref() {
        None => issues.push(FiscalValidationIssueDto {
            code: "MISSING_RESOLUTION",
            field: "fiscal.cl.giroCode",
            message: "Capture el giro comercial del emisor.".to_string(),
        }),
        Some(code) if !find_cl_giro_comercial(code) => issues.push(FiscalValidationIssueDto {
            code: "MISSING_RESOLUTION",
            field: "fiscal.cl.giroCode",
            message: "El código del giro comercial no existe en el catálogo CIIU.cl.".to_string(),
        }),
        Some(_) => {}
    }

    if cl
        .casa_matriz
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        issues.push(FiscalValidationIssueDto {
            code: "MISSING_CERTIFICATE",
            field: "fiscal.cl.casaMatriz",
            message: "Capture la dirección de la casa matriz.".to_string(),
        });
    }

    match cl.comuna_code {
        None => issues.push(FiscalValidationIssueDto {
            code: "MISSING_CERTIFICATE",
            field: "fiscal.cl.comunaCode",
            message: "Capture la comuna del lugar de emisión.".to_string(),
        }),
        Some(code) if !find_cl_comuna(code) => issues.push(FiscalValidationIssueDto {
            code: "MISSING_CERTIFICATE",
            field: "fiscal.cl.comunaCode",
            message: "El código de la comuna no existe en el catálogo SUBDERE.".to_string(),
        }),
        Some(_) => {}
    }

    if cl.environment != "certificacion" && cl.environment != "produccion" {
        issues.push(FiscalValidationIssueDto {
            code: "INVALID_ENVIRONMENT",
            field: "fiscal.cl.environment",
            message: "El ambiente debe ser certificacion o produccion.".to_string(),
        });
    }

    FiscalValidationResultDto {
        ok: issues.is_empty(),
        issues,
    }
}

pub fn validate_co_emission_config(co: &CoFiscalSettings) -> FiscalValidationResultDto {
    let mut issues = Vec::new();
    if co.nit.as_deref().is_none_or(|n| !validate_nit(n).valid) {
        issues.push(FiscalValidationIssueDto {
            code: "MISSING_NIT",
            message: "Issuer NIT is missing or invalid".to_string(),
            field: "fiscal.co.nit",
        });
    }

    if co.software_id.is_none() || co.software_pin.is_none() {
        issues.push(FiscalValidationIssueDto {
            code: "MISSING_SOFTWARE",
            message: "DIAN software ID or PIN is missing".to_string(),
            field: if co.software_id.is_some() {
                "fiscal.co.softwarePin"
            } else {
                "fiscal.co.softwareId"
            },
        });
    }

    if co.environment == "produccion" {
        if co.organization_type.is_none() {
            issues.push(FiscalValidationIssueDto {
                code: "MISSING_ORGANIZATION_TYPE",
                message:
                    "Issuer person type (AdditionalAccountID: 1 Jurídica or 2 Natural) is required"
                        .to_string(),
                field: "fiscal.co.organizationType",
            });
        }
        let valid_tax_level = co
            .tax_level_code
            .as_deref()
            .and_then(normalize_dian_tax_level_code)
            .is_some();
        if !valid_tax_level || co.tax_regime_code.is_none() {
            issues.push(FiscalValidationIssueDto {
                code: "MISSING_TAX_LEVEL_CODE",
                message:
                    "Issuer DIAN tax responsibilities (TaxLevelCode) and VAT regime (48/49) are required"
                        .to_string(),
                field: if co.tax_level_code.is_some() {
                    "fiscal.co.taxRegimeCode"
                } else {
                    "fiscal.co.taxLevelCode"
                },
            });
        }

        let valid_muni = co
            .municipality_code
            .as_deref()
            .is_some_and(|c| c.len() == 5 && c.bytes().all(|b| b.is_ascii_digit()));
        let valid_dept = co
            .department_code
            .as_deref()
            .is_some_and(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_digit()));
        let dane_consistent = valid_muni
            && valid_dept
            && co
                .municipality_code
                .as_deref()
                .zip(co.department_code.as_deref())
                .is_some_and(|(m, d)| m.starts_with(d));

        if !dane_consistent
            || co.municipality_name.is_none()
            || co.department_name.is_none()
            || co.address_line.is_none()
        {
            issues.push(FiscalValidationIssueDto {
                code: "MISSING_ISSUER_ADDRESS",
                message: "Issuer fiscal address with consistent DANE municipality/department codes and names is required"
                    .to_string(),
                field: "fiscal.co.municipalityCode",
            });
        }
    }

    FiscalValidationResultDto {
        ok: issues.is_empty(),
        issues,
    }
}

pub fn validate_co_issuer_profile(co: &CoFiscalSettings) -> FiscalValidationResultDto {
    let mut prod = co.clone();
    prod.environment = "produccion".to_string();
    validate_co_emission_config(&prod)
}

// ============================================================================
// Clock skew evaluation & recording
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DianClockSkewSampleDto {
    pub server_date_iso: String,
    pub clock_skew_ms: i64,
    pub measured_at_iso: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ClockSkewEvaluationDto {
    pub state: &'static str,
    pub stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abs_skew_ms: Option<i64>,
}

pub fn evaluate_co_clock_skew(
    co: &CoFiscalSettings,
    now_ms: Option<i64>,
) -> ClockSkewEvaluationDto {
    let (Some(skew_ms), Some(measured_iso)) = (
        co.last_clock_skew_ms,
        co.last_clock_skew_measured_at.as_deref(),
    ) else {
        return ClockSkewEvaluationDto {
            state: "unknown",
            stale: false,
            reason: None,
            abs_skew_ms: None,
        };
    };

    let Ok(parsed_dt) = DateTime::parse_from_rfc3339(measured_iso) else {
        return ClockSkewEvaluationDto {
            state: "unknown",
            stale: false,
            reason: None,
            abs_skew_ms: None,
        };
    };
    let measured_at_ms = parsed_dt.timestamp_millis();
    let now = now_ms.unwrap_or_else(now_epoch_ms);
    let threshold_ms = co.clock_skew_threshold_seconds * 1_000;
    let warn_ms = (DEFAULT_CLOCK_SKEW_WARN_SECONDS * 1_000).min(threshold_ms);
    let abs_skew_ms = skew_ms.abs();

    let earliest_ms = measured_at_ms.min(measured_at_ms - skew_ms);
    if earliest_ms > now + CLOCK_SKEW_BACKWARD_GRACE_MS {
        return ClockSkewEvaluationDto {
            state: "blocked",
            stale: true,
            reason: Some("clock_jumped_backward"),
            abs_skew_ms: Some(abs_skew_ms),
        };
    }

    let stale = now - measured_at_ms > DEFAULT_CLOCK_SKEW_STALENESS_MS;
    if abs_skew_ms > threshold_ms {
        return ClockSkewEvaluationDto {
            state: "blocked",
            stale,
            reason: Some("skew_exceeded"),
            abs_skew_ms: Some(abs_skew_ms),
        };
    }
    if abs_skew_ms > warn_ms {
        return ClockSkewEvaluationDto {
            state: "warn",
            stale,
            reason: None,
            abs_skew_ms: Some(abs_skew_ms),
        };
    }
    ClockSkewEvaluationDto {
        state: "ok",
        stale,
        reason: None,
        abs_skew_ms: Some(abs_skew_ms),
    }
}

pub fn record_co_clock_skew_measurement_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sample: &DianClockSkewSampleDto,
    force: bool,
) -> Result<bool, DbError> {
    let exists: Option<String> = tx
        .query_row(
            "SELECT id FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Ok(false);
    }

    let settings = read_tenant_settings_json(tx, tenant_id)?;
    let current = read_co_fiscal_settings(&settings);
    let now_ms = DateTime::parse_from_rfc3339(&sample.measured_at_iso)
        .map(|dt| dt.timestamp_millis())
        .unwrap_or_else(|_| now_epoch_ms());

    if !force
        && let (Some(prev_skew), Some(_)) = (
            current.last_clock_skew_ms,
            current.last_clock_skew_measured_at.as_deref(),
        )
    {
        let prev_eval = evaluate_co_clock_skew(&current, Some(now_ms));
        let mut next_co = current.clone();
        next_co.last_clock_skew_ms = Some(sample.clock_skew_ms);
        next_co.last_clock_skew_measured_at = Some(sample.measured_at_iso.clone());
        let next_eval = evaluate_co_clock_skew(&next_co, Some(now_ms));
        let delta_ms = (sample.clock_skew_ms - prev_skew).abs();
        if prev_eval.state == next_eval.state
            && !prev_eval.stale
            && delta_ms < CLOCK_SKEW_MIN_PERSIST_DELTA_MS
        {
            return Ok(false);
        }
    }

    let mut patch = Map::new();
    patch.insert("lastClockSkewMs".to_string(), json!(sample.clock_skew_ms));
    patch.insert(
        "lastClockSkewMeasuredAt".to_string(),
        json!(sample.measured_at_iso),
    );
    let next_settings = merge_co_settings_blob(&settings, None, &patch);
    let encoded = serde_json::to_string(&next_settings).map_err(DbError::InvalidTenantSettings)?;

    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![encoded, sample.measured_at_iso, tenant_id],
    )?;
    Ok(true)
}

// ============================================================================
// Settings JSON merges
// ============================================================================

pub(crate) fn merge_country_branch(
    existing: &Value,
    country_key: &str,
    patch: &Map<String, Value>,
) -> Value {
    let mut base = existing.as_object().cloned().unwrap_or_default();
    let mut fiscal = base
        .get("fiscal")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut branch = fiscal
        .get(country_key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    for (k, v) in patch {
        branch.insert(k.clone(), v.clone());
    }

    fiscal.insert(country_key.to_string(), Value::Object(branch));
    base.insert("fiscal".to_string(), Value::Object(fiscal));
    Value::Object(base)
}

pub(crate) fn merge_co_settings_blob(
    existing: &Value,
    enabled: Option<bool>,
    co_patch: &Map<String, Value>,
) -> Value {
    let mut base = existing.as_object().cloned().unwrap_or_default();
    if let Some(flag) = enabled {
        base.insert("fiscal_dian_enabled".to_string(), Value::Bool(flag));
    }
    let mut fiscal = base
        .get("fiscal")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let mut co = fiscal
        .get("co")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    for retired in RETIRED_NUMBERING_KEYS {
        co.remove(*retired);
    }
    for (k, v) in co_patch {
        co.insert(k.clone(), v.clone());
    }
    fiscal.insert("co".to_string(), Value::Object(co));
    base.insert("fiscal".to_string(), Value::Object(fiscal));
    Value::Object(base)
}

// ============================================================================
// Contingency restoration + blocked intent re-arming
// ============================================================================

fn compute_dian_contingency_deadline(
    started_at_iso: &str,
    service_restored_at_iso: Option<&str>,
) -> (Option<String>, &'static str) {
    if let Some(restored) = service_restored_at_iso
        && let Ok(dt) = DateTime::parse_from_rfc3339(restored)
    {
        let deadline_ms = dt.timestamp_millis() + DIAN_CONTINGENCY_WINDOW_MS;
        let iso = Utc
            .timestamp_millis_opt(deadline_ms)
            .single()
            .map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true));
        return (iso, "service_restored");
    }
    if let Ok(dt) = DateTime::parse_from_rfc3339(started_at_iso) {
        let deadline_ms = dt.timestamp_millis() + DIAN_CONTINGENCY_WINDOW_MS;
        let iso = Utc
            .timestamp_millis_opt(deadline_ms)
            .single()
            .map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true));
        return (iso, "contingency_started");
    }
    (None, "contingency_started")
}

fn restore_contingency_documents_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    now_iso: &str,
    lifted_by_admin: bool,
) -> Result<Vec<String>, DbError> {
    let mut stmt = tx.prepare(
        "SELECT id, emitted_at, provider_response
         FROM fiscal_documents
         WHERE tenant_id = ?1
           AND status = 'contingency'
           AND json_extract(provider_response, '$.contingencyType') IS NOT NULL",
    )?;
    let signed: Vec<(String, String, Option<String>)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut restored_ids = Vec::new();
    for (doc_id, emitted_at, raw_resp) in &signed {
        let Some(mut response) = raw_resp
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| v.as_object().cloned())
        else {
            continue;
        };

        let already_ended = response.get("serviceRestoredAt").is_some_and(|v| {
            !v.is_null() && v != &Value::Bool(false) && v != &Value::String(String::new())
        }) || response.get("outageEndedAt").is_some_and(|v| {
            !v.is_null() && v != &Value::Bool(false) && v != &Value::String(String::new())
        });
        if already_ended {
            continue;
        }

        let is_dian_outage =
            response.get("contingencyCause").and_then(Value::as_str) == Some("dian_outage");
        if !is_dian_outage {
            if lifted_by_admin {
                continue;
            }
            response.insert("outageEndedAt".to_string(), json!(now_iso));
            let encoded = serde_json::to_string(&Value::Object(response))
                .map_err(DbError::InvalidTenantSettings)?;
            tx.execute(
                "UPDATE fiscal_documents
                 SET provider_response = ?1, updated_at = ?2
                 WHERE tenant_id = ?3 AND id = ?4",
                params![encoded, now_iso, tenant_id, doc_id],
            )?;
            continue;
        }

        let started_at = response
            .get("contingencyStartedAt")
            .and_then(Value::as_str)
            .unwrap_or(emitted_at.as_str());
        let (deadline_iso, deadline_basis) =
            compute_dian_contingency_deadline(started_at, Some(now_iso));
        response.insert("serviceRestoredAt".to_string(), json!(now_iso));
        response.insert("contingencyDeadlineAt".to_string(), json!(deadline_iso));
        response.insert(
            "contingencyDeadlineBasis".to_string(),
            json!(deadline_basis),
        );
        let encoded = serde_json::to_string(&Value::Object(response))
            .map_err(DbError::InvalidTenantSettings)?;
        tx.execute(
            "UPDATE fiscal_documents
             SET provider_response = ?1, updated_at = ?2
             WHERE tenant_id = ?3 AND id = ?4",
            params![encoded, now_iso, tenant_id, doc_id],
        )?;
        restored_ids.push(doc_id.clone());
    }

    if lifted_by_admin {
        tx.execute(
            "UPDATE fiscal_outbox
             SET next_retry_at = NULL, updated_at = ?1
             WHERE tenant_id = ?2 AND status = 'contingency'",
            params![now_iso, tenant_id],
        )?;
    } else {
        tx.execute(
            "UPDATE fiscal_outbox
             SET next_retry_at = NULL, updated_at = ?1
             WHERE tenant_id = ?2
               AND status = 'contingency'
               AND json_extract(last_error, '$.details.providerCode') IN ('CIRCUIT_OPEN', 'CONTINGENCY_PENDING')",
            params![now_iso, tenant_id],
        )?;
        return Ok(restored_ids);
    }

    for (doc_id, _, _) in &signed {
        let mut att_stmt = tx.prepare(
            "SELECT id, status
             FROM fiscal_outbox
             WHERE tenant_id = ?1 AND fiscal_document_id = ?2
             ORDER BY rowid DESC",
        )?;
        let attempts: Vec<(String, String)> = att_stmt
            .query_map(params![tenant_id, doc_id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        let Some((latest_id, _)) = attempts.first() else {
            continue;
        };
        if attempts.iter().any(|(_, st)| st != "dead_letter") {
            continue;
        }
        tx.execute(
            "UPDATE fiscal_outbox
             SET status = 'contingency', attempts = 0, next_retry_at = NULL, updated_at = ?1
             WHERE id = ?2",
            params![now_iso, latest_id],
        )?;
    }

    Ok(restored_ids)
}

fn freeze_fiscal_settings(settings: &Value, country_code: &str) -> Value {
    let country_key = country_code.to_ascii_lowercase();
    let mut snapshot = Map::new();
    if let Some(v) = settings.get("fiscal_dian_enabled") {
        snapshot.insert("fiscal_dian_enabled".to_string(), v.clone());
    }
    if let Some(v) = settings.get("fiscalDianEnabled") {
        snapshot.insert("fiscalDianEnabled".to_string(), v.clone());
    }
    if let Some(country_val) = settings
        .get("fiscal")
        .and_then(Value::as_object)
        .and_then(|f| f.get(&country_key))
    {
        let mut cleaned = country_val.clone();
        if country_key == "co"
            && let Some(obj) = cleaned.as_object_mut()
        {
            obj.remove("softwarePin");
        }
        let mut fiscal = Map::new();
        fiscal.insert(country_key, cleaned);
        snapshot.insert("fiscal".to_string(), Value::Object(fiscal));
    }
    Value::Object(snapshot)
}

pub fn resolve_fiscal_issuer_tax_id(
    country_code: &str,
    settings: &Value,
    fallback: &str,
) -> String {
    match country_code.to_ascii_uppercase().as_str() {
        "CO" => {
            let co = read_co_fiscal_settings(settings);
            let Some(nit) = co.nit.as_deref() else {
                return fallback.to_string();
            };
            let parsed = validate_nit(nit);
            if parsed.valid {
                parsed.nit
            } else {
                fallback.to_string()
            }
        }
        "MX" => read_mx_fiscal_settings(settings)
            .rfc
            .unwrap_or_else(|| fallback.to_string()),
        "CL" => read_cl_fiscal_settings(settings)
            .rut
            .unwrap_or_else(|| fallback.to_string()),
        _ => fallback.to_string(),
    }
}

pub fn resolve_fiscal_hash_environment(country_code: &str, settings: &Value) -> &'static str {
    if !country_code.eq_ignore_ascii_case("CO") {
        return "2";
    }
    if read_co_fiscal_settings(settings).environment == "produccion" {
        "1"
    } else {
        "2"
    }
}

fn is_intent_payload_v1(val: &Value) -> bool {
    let Some(obj) = val.as_object() else {
        return false;
    };
    obj.get("version").and_then(Value::as_i64) == Some(1)
        && obj.get("requestedAt").and_then(Value::as_str).is_some()
        && obj.get("countryCode").and_then(Value::as_str).is_some()
        && obj.get("providerId").and_then(Value::as_str).is_some()
        && obj.get("siteId").and_then(Value::as_str).is_some()
        && obj.get("adapterInput").and_then(Value::as_object).is_some()
        && obj.get("amounts").and_then(Value::as_object).is_some()
        && obj.get("lines").and_then(Value::as_array).is_some()
}

fn rearm_configuration_blocked_intents_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    country_code: &str,
    live_settings: &Value,
    now_iso: &str,
) -> Result<i64, DbError> {
    let mut stmt = tx.prepare(
        "SELECT id, attempts, payload, last_error
         FROM fiscal_emission_intents
         WHERE tenant_id = ?1 AND status = 'blocked'",
    )?;
    let rows: Vec<(String, i64, String, Option<String>)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut rearmed = 0i64;
    for (id, attempts, payload_raw, last_error_raw) in rows {
        let reason = last_error_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| {
                v.get("reason")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            });
        if reason.as_deref() != Some("adapter_configuration_invalid") {
            continue;
        }
        let Ok(mut payload) = serde_json::from_str::<Value>(&payload_raw) else {
            continue;
        };
        if !is_intent_payload_v1(&payload) {
            continue;
        }
        if payload.get("countryCode").and_then(Value::as_str) != Some(country_code) {
            continue;
        }
        if let Some(adapter_input) = payload
            .get_mut("adapterInput")
            .and_then(Value::as_object_mut)
        {
            let fallback_tid = adapter_input
                .get("tenantId")
                .and_then(Value::as_str)
                .unwrap_or(tenant_id)
                .to_string();
            adapter_input.insert(
                "tenantSettings".to_string(),
                freeze_fiscal_settings(live_settings, country_code),
            );
            adapter_input.insert(
                "issuerNit".to_string(),
                Value::String(resolve_fiscal_issuer_tax_id(
                    country_code,
                    live_settings,
                    &fallback_tid,
                )),
            );
            adapter_input.insert(
                "environment".to_string(),
                Value::String(
                    resolve_fiscal_hash_environment(country_code, live_settings).to_string(),
                ),
            );
        }
        let encoded = serde_json::to_string(&payload).map_err(DbError::InvalidTenantSettings)?;
        tx.execute(
            "UPDATE fiscal_emission_intents
             SET payload = ?1, status = 'queued', next_retry_at = NULL,
                 claim_token = NULL, locked_at = NULL, updated_at = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND status = 'blocked'",
            params![encoded, now_iso, id, tenant_id],
        )?;
        let before = json!({ "status": "blocked", "attempts": attempts });
        let after = json!({
            "status": "queued",
            "attempts": attempts,
            "issuerContractRefreshed": true,
        });
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "fiscal.intent.rearmed",
                resource_type: "fiscal_emission_intent",
                resource_id: &id,
                before: Some(&before),
                after: Some(&after),
                metadata: None,
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
        rearmed += 1;
    }

    Ok(rearmed)
}

fn split_issue_timestamp(now: DateTime<Utc>, timezone: &str) -> (String, String) {
    let instant_secs = now.timestamp();
    let truncated = Utc.timestamp_opt(instant_secs, 0).single().unwrap_or(now);

    if let Some(tz) = crate::dashboard::parse_supported_timezone(timezone) {
        let local = truncated.with_timezone(&tz);
        let date = format!(
            "{:04}-{:02}-{:02}",
            local.year(),
            local.month(),
            local.day()
        );
        let time = local.format("%H:%M:%S").to_string();
        let offset_secs = chrono::Offset::fix(local.offset()).local_minus_utc();
        if offset_secs == 0 {
            return (date, format!("{time}Z"));
        }
        let sign = if offset_secs < 0 { '-' } else { '+' };
        let abs_mins = (offset_secs / 60).abs();
        let offset = format!("{sign}{:02}:{:02}", abs_mins / 60, abs_mins % 60);
        return (date, format!("{time}{offset}"));
    }

    let iso = truncated.to_rfc3339_opts(SecondsFormat::Secs, true);
    (iso[..10].to_string(), format!("{}Z", &iso[11..19]))
}

pub fn rearm_clock_skew_blocked_intents_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: Option<&str>,
    country_code: &str,
    trigger: Option<&str>,
    timezone: &str,
) -> Result<i64, DbError> {
    let now = Utc::now();
    let now_iso = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let (issue_date, issue_time) = split_issue_timestamp(now, timezone);

    let mut stmt = tx.prepare(
        "SELECT id, attempts, payload, last_error, requested_by_user_id
         FROM fiscal_emission_intents
         WHERE tenant_id = ?1 AND status = 'blocked'",
    )?;
    let rows: Vec<(String, i64, String, Option<String>, String)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut rearmed = 0i64;
    for (id, attempts, payload_raw, last_error_raw, requested_by_user_id) in rows {
        let reason = last_error_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| {
                v.get("reason")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            });
        if reason.as_deref() != Some("clock_skew_exceeded") {
            continue;
        }
        let Ok(mut payload) = serde_json::from_str::<Value>(&payload_raw) else {
            continue;
        };
        if !is_intent_payload_v1(&payload) {
            continue;
        }
        if payload.get("countryCode").and_then(Value::as_str) != Some(country_code) {
            continue;
        }
        let prev_requested_at = payload
            .get("requestedAt")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();

        if let Some(obj) = payload.as_object_mut() {
            obj.insert("requestedAt".to_string(), Value::String(now_iso.clone()));
            if let Some(adapter_input) = obj.get_mut("adapterInput").and_then(Value::as_object_mut)
            {
                adapter_input.insert("issueDate".to_string(), Value::String(issue_date.clone()));
                adapter_input.insert("issueTime".to_string(), Value::String(issue_time.clone()));
            }
        }

        let encoded = serde_json::to_string(&payload).map_err(DbError::InvalidTenantSettings)?;
        tx.execute(
            "UPDATE fiscal_emission_intents
             SET payload = ?1, status = 'queued', last_error = NULL,
                 next_retry_at = NULL, claim_token = NULL, locked_at = NULL,
                 updated_at = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND status = 'blocked'",
            params![encoded, now_iso, id, tenant_id],
        )?;

        let before = json!({
            "status": "blocked",
            "attempts": attempts,
            "reason": "clock_skew_exceeded",
            "requestedAt": prev_requested_at,
        });
        let after = json!({
            "status": "queued",
            "attempts": attempts,
            "requestedAt": now_iso,
        });
        let meta = trigger.map(|t| json!({ "trigger": t }));
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id: actor_id.unwrap_or(&requested_by_user_id),
                action: "fiscal.intent.rearmed",
                resource_type: "fiscal_emission_intent",
                resource_id: &id,
                before: Some(&before),
                after: Some(&after),
                metadata: meta.as_ref(),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
        rearmed += 1;
    }

    Ok(rearmed)
}

// ============================================================================
// Queries & Mutations
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ActiveCafDto {
    pub caf_id: String,
    pub tipo_dte: String,
    pub folio_desde: i64,
    pub folio_hasta: i64,
    pub current_folio: i64,
    pub range_remaining: i64,
    pub fecha_autorizacion: String,
}

pub fn read_co_fiscal_settings_for_tenant(
    conn: &Connection,
    tenant_id: &str,
) -> Result<(CoFiscalSettings, &'static str), DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let co = read_co_fiscal_settings(&settings);
    let env = resolve_fiscal_hash_environment("CO", &settings);
    Ok((co, env))
}

pub fn peek_active_caf(
    conn: &Connection,
    tenant_id: &str,
    tipo_dte: &str,
) -> Result<Option<ActiveCafDto>, DbError> {
    let row = conn
        .query_row(
            "SELECT id, tipo_dte, folio_desde, folio_hasta, current_folio, fecha_autorizacion
             FROM fiscal_cafs
             WHERE tenant_id = ?1 AND tipo_dte = ?2 AND status = 'active'
             LIMIT 1",
            params![tenant_id, tipo_dte],
            |r| {
                let folio_desde: i64 = r.get(2)?;
                let folio_hasta: i64 = r.get(3)?;
                let current_folio: i64 = r.get(4)?;
                Ok(ActiveCafDto {
                    caf_id: r.get(0)?,
                    tipo_dte: r.get(1)?,
                    folio_desde,
                    folio_hasta,
                    current_folio,
                    range_remaining: folio_hasta - current_folio + 1,
                    fecha_autorizacion: r.get(5)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

pub fn get_fiscal_settings_by_country(
    conn: &Connection,
    tenant_id: &str,
    country_code: &str,
) -> Result<Value, DbError> {
    let tenant_settings = read_tenant_settings_json(conn, tenant_id)?;
    match country_code {
        "MX" => {
            let mx = read_mx_fiscal_settings(&tenant_settings);
            let validation = validate_mx_config(&mx);
            Ok(json!({
                "countryCode": "MX",
                "settings": mx,
                "validation": validation,
                "providerId": "cfdi-mx",
                "maturity": "draft",
            }))
        }
        "CL" => {
            let cl = read_cl_fiscal_settings(&tenant_settings);
            let validation = validate_cl_config(&cl);
            Ok(json!({
                "countryCode": "CL",
                "settings": cl,
                "validation": validation,
                "providerId": "sii-cl",
                "maturity": "draft",
            }))
        }
        _ => {
            let co = read_co_fiscal_settings(&tenant_settings);
            let validation = validate_co_issuer_profile(&co);
            Ok(json!({
                "countryCode": "CO",
                "settings": co.to_view(),
                "validation": validation,
                "providerId": "mock-co",
                "maturity": "mock",
            }))
        }
    }
}

#[derive(Debug, Default)]
pub struct UpdateMxPatch {
    pub enabled: Option<bool>,
    pub rfc: Option<Option<String>>,
    pub regimen_fiscal_code: Option<Option<String>>,
    pub lugar_expedicion: Option<Option<String>>,
    pub environment: Option<String>,
}

pub fn update_mx_fiscal_settings_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    patch: &UpdateMxPatch,
) -> Result<Value, FiscalSettingsError> {
    let normalized_rfc = match &patch.rfc {
        Some(Some(raw)) => match validate_rfc(raw) {
            RfcValidation::Ok { normalized } => Some(Some(normalized)),
            RfcValidation::Err { code, message } => {
                return Err(FiscalSettingsError::BadRequest {
                    error_code: "FISCAL_RFC_INVALID",
                    message,
                    details: Some(json!({ "code": code, "field": "fiscal.mx.rfc" })),
                });
            }
        },
        Some(None) => Some(None),
        None => None,
    };

    if let Some(Some(code)) = &patch.regimen_fiscal_code
        && !find_mx_regimen_fiscal(code)
    {
        return Err(FiscalSettingsError::BadRequest {
            error_code: "FISCAL_REGIMEN_INVALID",
            message: format!("El régimen fiscal {code} no existe en el catálogo SAT."),
            details: Some(json!({ "code": code, "field": "fiscal.mx.regimenFiscalCode" })),
        });
    }

    let tenant_settings = read_tenant_settings_json(tx, tenant_id)?;
    let before_mx = read_mx_fiscal_settings(&tenant_settings);

    let mut mx_patch = Map::new();
    if let Some(v) = patch.enabled {
        mx_patch.insert("enabled".to_string(), Value::Bool(v));
    }
    if let Some(v) = normalized_rfc {
        mx_patch.insert("rfc".to_string(), json!(v));
    }
    if let Some(v) = &patch.regimen_fiscal_code {
        mx_patch.insert("regimenFiscalCode".to_string(), json!(v));
    }
    if let Some(v) = &patch.lugar_expedicion {
        mx_patch.insert("lugarExpedicion".to_string(), json!(v));
    }
    if let Some(v) = &patch.environment {
        mx_patch.insert("environment".to_string(), Value::String(v.clone()));
    }

    let next_settings = merge_country_branch(&tenant_settings, "mx", &mx_patch);
    let after_mx = read_mx_fiscal_settings(&next_settings);
    let now_iso = now_iso_utc();
    let encoded = serde_json::to_string(&next_settings).map_err(DbError::InvalidTenantSettings)?;

    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![encoded, now_iso, tenant_id],
    )?;

    let mut before_obj = serde_json::to_value(&before_mx)
        .unwrap_or_else(|_| json!({}))
        .as_object()
        .cloned()
        .unwrap_or_default();
    before_obj.insert("countryCode".to_string(), json!("MX"));
    let mut after_obj = serde_json::to_value(&after_mx)
        .unwrap_or_else(|_| json!({}))
        .as_object()
        .cloned()
        .unwrap_or_default();
    after_obj.insert("countryCode".to_string(), json!("MX"));

    let before_val = Value::Object(before_obj);
    let after_val = Value::Object(after_obj);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "fiscal.settings.update",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let validation = validate_mx_config(&after_mx);
    Ok(json!({
        "ok": true,
        "settings": after_mx,
        "validation": validation,
    }))
}

#[derive(Debug, Default)]
pub struct UpdateClPatch {
    pub enabled: Option<bool>,
    pub rut: Option<Option<String>>,
    pub giro_code: Option<Option<String>>,
    pub comuna_code: Option<Option<i64>>,
    pub casa_matriz: Option<Option<String>>,
    pub environment: Option<String>,
}

pub fn update_cl_fiscal_settings_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    patch: &UpdateClPatch,
) -> Result<Value, FiscalSettingsError> {
    let normalized_rut = match &patch.rut {
        Some(Some(raw)) => match validate_rut(raw) {
            RutValidation::Ok { normalized } => Some(Some(normalized)),
            RutValidation::Err { code, message } => {
                return Err(FiscalSettingsError::BadRequest {
                    error_code: "FISCAL_RUT_INVALID",
                    message,
                    details: Some(json!({ "code": code, "field": "fiscal.cl.rut" })),
                });
            }
        },
        Some(None) => Some(None),
        None => None,
    };

    if let Some(Some(code)) = &patch.giro_code
        && !find_cl_giro_comercial(code)
    {
        return Err(FiscalSettingsError::BadRequest {
            error_code: "FISCAL_REGIMEN_INVALID",
            message: format!("El giro {code} no existe en el catálogo CIIU.cl."),
            details: Some(json!({ "code": code, "field": "fiscal.cl.giroCode" })),
        });
    }

    let tenant_settings = read_tenant_settings_json(tx, tenant_id)?;
    let before_cl = read_cl_fiscal_settings(&tenant_settings);

    let mut cl_patch = Map::new();
    if let Some(v) = patch.enabled {
        cl_patch.insert("enabled".to_string(), Value::Bool(v));
    }
    if let Some(v) = normalized_rut {
        cl_patch.insert("rut".to_string(), json!(v));
    }
    if let Some(v) = &patch.giro_code {
        cl_patch.insert("giroCode".to_string(), json!(v));
    }
    if let Some(v) = &patch.comuna_code {
        cl_patch.insert("comunaCode".to_string(), json!(v));
    }
    if let Some(v) = &patch.casa_matriz {
        let trimmed = v.as_deref().map(|s| s.trim().to_string());
        cl_patch.insert("casaMatriz".to_string(), json!(trimmed));
    }
    if let Some(v) = &patch.environment {
        cl_patch.insert("environment".to_string(), Value::String(v.clone()));
    }

    let next_settings = merge_country_branch(&tenant_settings, "cl", &cl_patch);
    let after_cl = read_cl_fiscal_settings(&next_settings);
    let now_iso = now_iso_utc();
    let encoded = serde_json::to_string(&next_settings).map_err(DbError::InvalidTenantSettings)?;

    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![encoded, now_iso, tenant_id],
    )?;

    let mut before_obj = serde_json::to_value(&before_cl)
        .unwrap_or_else(|_| json!({}))
        .as_object()
        .cloned()
        .unwrap_or_default();
    before_obj.insert("countryCode".to_string(), json!("CL"));
    let mut after_obj = serde_json::to_value(&after_cl)
        .unwrap_or_else(|_| json!({}))
        .as_object()
        .cloned()
        .unwrap_or_default();
    after_obj.insert("countryCode".to_string(), json!("CL"));

    let before_val = Value::Object(before_obj);
    let after_val = Value::Object(after_obj);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "fiscal.settings.update",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let validation = validate_cl_config(&after_cl);
    Ok(json!({
        "ok": true,
        "settings": after_cl,
        "validation": validation,
    }))
}

#[derive(Debug, Default)]
pub struct UpdateCoPatch {
    pub enabled: Option<bool>,
    pub nit: Option<Option<String>>,
    pub environment: Option<String>,
    pub software_id: Option<Option<String>>,
    pub software_pin: Option<Option<String>>,
    pub organization_type: Option<Option<String>>,
    pub tax_level_code: Option<Option<String>>,
    pub tax_regime_code: Option<Option<String>>,
    pub municipality_code: Option<Option<String>>,
    pub municipality_name: Option<Option<String>>,
    pub department_code: Option<Option<String>>,
    pub department_name: Option<Option<String>>,
    pub address_line: Option<Option<String>>,
    pub postal_zone: Option<Option<String>>,
    pub merchant_registration: Option<Option<String>>,
    pub fiscal_email: Option<Option<String>>,
    pub dian_outage_declared: Option<bool>,
    pub contingency_resolution_number: Option<Option<String>>,
    pub contingency_prefix: Option<Option<String>>,
    pub contingency_range_from: Option<Option<i64>>,
    pub contingency_range_to: Option<Option<i64>>,
    pub clock_skew_threshold_seconds: Option<i64>,
}

pub fn update_co_fiscal_settings_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    patch: &UpdateCoPatch,
) -> Result<Value, FiscalSettingsError> {
    if let Some(Some(raw_nit)) = &patch.nit {
        let res = validate_nit(raw_nit);
        if !res.valid {
            let message = if res.reason == "dv_mismatch" {
                format!(
                    "El dígito de verificación del NIT es incorrecto. Para {} el DV correcto es {}.",
                    res.nit,
                    res.verification_digit.unwrap_or(0)
                )
            } else {
                format!(
                    "El NIT {raw_nit} no tiene un formato válido (9-10 dígitos con dígito de verificación opcional)."
                )
            };
            return Err(FiscalSettingsError::BadRequest {
                error_code: "FISCAL_NIT_INVALID",
                message,
                details: Some(json!({ "field": "fiscal.co.nit" })),
            });
        }
    }

    let normalized_tax_level = match &patch.tax_level_code {
        Some(Some(raw)) => match normalize_dian_tax_level_code(raw) {
            Some(norm) => Some(Some(norm)),
            None => {
                return Err(FiscalSettingsError::BadRequest {
                    error_code: "FISCAL_REGIMEN_INVALID",
                    message: format!(
                        "El código de responsabilidad fiscal DIAN {raw} no es válido (use O-13, O-15, O-23, O-47 o R-99-PN)."
                    ),
                    details: Some(json!({ "field": "fiscal.co.taxLevelCode" })),
                });
            }
        },
        Some(None) => Some(None),
        None => None,
    };

    let now_iso = now_iso_utc();
    let locale = resolve_tenant_locale(tx, tenant_id)?;
    let tenant_settings = read_tenant_settings_json(tx, tenant_id)?;
    let current_co = read_co_fiscal_settings(&tenant_settings);

    let mut co_patch = Map::new();
    if let Some(v) = &patch.nit {
        co_patch.insert("nit".to_string(), json!(v.as_deref().map(str::trim)));
    }
    if let Some(v) = &patch.environment {
        co_patch.insert("environment".to_string(), json!(v));
    }
    if let Some(v) = &patch.software_id {
        co_patch.insert("softwareId".to_string(), json!(v));
    }
    if let Some(v) = &patch.software_pin {
        co_patch.insert("softwarePin".to_string(), json!(v));
    }
    if let Some(v) = &patch.organization_type {
        co_patch.insert("organizationType".to_string(), json!(v));
    }
    if let Some(v) = &normalized_tax_level {
        co_patch.insert("taxLevelCode".to_string(), json!(v));
    }
    if let Some(v) = &patch.tax_regime_code {
        co_patch.insert("taxRegimeCode".to_string(), json!(v));
    }
    if let Some(v) = &patch.municipality_code {
        co_patch.insert("municipalityCode".to_string(), json!(v));
    }
    if let Some(v) = &patch.municipality_name {
        co_patch.insert("municipalityName".to_string(), json!(v));
    }
    if let Some(v) = &patch.department_code {
        co_patch.insert("departmentCode".to_string(), json!(v));
    }
    if let Some(v) = &patch.department_name {
        co_patch.insert("departmentName".to_string(), json!(v));
    }
    if let Some(v) = &patch.address_line {
        co_patch.insert("addressLine".to_string(), json!(v));
    }
    if let Some(v) = &patch.postal_zone {
        co_patch.insert("postalZone".to_string(), json!(v));
    }
    if let Some(v) = &patch.merchant_registration {
        co_patch.insert("merchantRegistration".to_string(), json!(v));
    }
    if let Some(v) = &patch.fiscal_email {
        co_patch.insert("fiscalEmail".to_string(), json!(v));
    }
    if let Some(v) = &patch.contingency_resolution_number {
        co_patch.insert("contingencyResolutionNumber".to_string(), json!(v));
    }
    if let Some(v) = &patch.contingency_prefix {
        co_patch.insert("contingencyPrefix".to_string(), json!(v));
    }
    if let Some(v) = &patch.contingency_range_from {
        co_patch.insert("contingencyRangeFrom".to_string(), json!(v));
    }
    if let Some(v) = &patch.contingency_range_to {
        co_patch.insert("contingencyRangeTo".to_string(), json!(v));
    }

    let eff_res = patch
        .contingency_resolution_number
        .as_ref()
        .cloned()
        .unwrap_or_else(|| current_co.contingency_resolution_number.clone());
    let eff_prefix = patch
        .contingency_prefix
        .as_ref()
        .cloned()
        .unwrap_or_else(|| current_co.contingency_prefix.clone());
    let eff_from = patch
        .contingency_range_from
        .unwrap_or(current_co.contingency_range_from);
    let eff_to = patch
        .contingency_range_to
        .unwrap_or(current_co.contingency_range_to);

    let mut missing = Vec::new();
    if eff_res.is_none() {
        missing.push("contingencyResolutionNumber");
    }
    if eff_prefix.is_none() {
        missing.push("contingencyPrefix");
    }
    if eff_from.is_none() {
        missing.push("contingencyRangeFrom");
    }
    if eff_to.is_none() {
        missing.push("contingencyRangeTo");
    }

    if (!missing.is_empty() && missing.len() < 4)
        || eff_from.zip(eff_to).is_some_and(|(f, t)| f > t)
    {
        let field_name = missing.first().copied().unwrap_or("contingencyRangeTo");
        return Err(FiscalSettingsError::BadRequest {
            error_code: "FISCAL_CONTINGENCY_RANGE_INVALID",
            message: "Contingency range needs a resolution, a prefix and a valid start and end"
                .to_string(),
            details: Some(json!({
                "field": format!("fiscal.co.{field_name}"),
                "from": eff_from,
                "to": eff_to,
            })),
        });
    }

    if eff_res != current_co.contingency_resolution_number
        || eff_prefix != current_co.contingency_prefix
    {
        co_patch.insert("contingencyCurrentNumber".to_string(), Value::Null);
    }

    let outage_restored_now =
        patch.dian_outage_declared == Some(false) && current_co.dian_outage_declared;
    if let Some(declared) = patch.dian_outage_declared {
        co_patch.insert("dianOutageDeclared".to_string(), Value::Bool(declared));
        if declared && !current_co.dian_outage_declared {
            co_patch.insert("dianOutageStartedAt".to_string(), json!(now_iso));
            co_patch.insert("dianOutageRestoredAt".to_string(), Value::Null);
        } else if outage_restored_now {
            co_patch.insert("dianOutageRestoredAt".to_string(), json!(now_iso));
        }
    }
    if let Some(secs) = patch.clock_skew_threshold_seconds {
        co_patch.insert("clockSkewThresholdSeconds".to_string(), json!(secs));
    }

    let before_co = current_co.to_view();
    let next_settings = merge_co_settings_blob(&tenant_settings, patch.enabled, &co_patch);
    let next_co = read_co_fiscal_settings(&next_settings);

    let touched_contingency = patch.contingency_resolution_number.is_some()
        || patch.contingency_prefix.is_some()
        || patch.contingency_range_from.is_some()
        || patch.contingency_range_to.is_some();
    if touched_contingency {
        assert_contingency_range_free_tx(tx, tenant_id, &next_settings)?;
    }

    if let (Some(muni), Some(dept)) = (
        next_co.municipality_code.as_deref(),
        next_co.department_code.as_deref(),
    ) && !muni.starts_with(dept)
    {
        return Err(FiscalSettingsError::BadRequest {
            error_code: "FISCAL_DANE_CODE_MISMATCH",
            message: format!(
                "El código DANE de municipio ({muni}) no coincide con el departamento ({dept})."
            ),
            details: Some(json!({ "field": "fiscal.co.municipalityCode" })),
        });
    }

    let validation = validate_co_issuer_profile(&next_co);
    let after_co = next_co.to_view();
    let encoded = serde_json::to_string(&next_settings).map_err(DbError::InvalidTenantSettings)?;

    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![encoded, now_iso, tenant_id],
    )?;

    let restored_doc_ids = if outage_restored_now {
        restore_contingency_documents_tx(tx, tenant_id, &now_iso, true)?
    } else {
        Vec::new()
    };

    let mut before_obj = serde_json::to_value(&before_co)
        .unwrap_or_else(|_| json!({}))
        .as_object()
        .cloned()
        .unwrap_or_default();
    before_obj.insert("countryCode".to_string(), json!("CO"));
    let mut after_obj = serde_json::to_value(&after_co)
        .unwrap_or_else(|_| json!({}))
        .as_object()
        .cloned()
        .unwrap_or_default();
    after_obj.insert("countryCode".to_string(), json!("CO"));
    let before_val = Value::Object(before_obj);
    let after_val = Value::Object(after_obj);
    let meta = if !restored_doc_ids.is_empty() {
        Some(json!({
            "restoredContingencyCount": restored_doc_ids.len(),
            "restoredContingencyDocumentIds": restored_doc_ids.iter().take(50).cloned().collect::<Vec<_>>(),
        }))
    } else {
        None
    };

    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "fiscal.settings.update",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: meta.as_ref(),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    if next_co.enabled && validate_co_emission_config(&next_co).ok {
        let _ = rearm_configuration_blocked_intents_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            "CO",
            &next_settings,
            &now_iso,
        )?;
        if before_co.clock_skew_threshold_seconds != next_co.clock_skew_threshold_seconds {
            let skew_after = evaluate_co_clock_skew(&next_co, None);
            if skew_after.state != "blocked" {
                let _ = rearm_clock_skew_blocked_intents_tx(
                    tx,
                    anchor_key,
                    tenant_id,
                    Some(actor_id),
                    "CO",
                    Some("threshold_change"),
                    &locale.timezone,
                )?;
            }
        }
    }

    Ok(json!({
        "ok": true,
        "settings": after_co,
        "validation": validation,
    }))
}
