//! Launch-migration preview and commit repository mirroring
//! `packages/server/src/application/launch-migration/{numbers,safety,types,products,parties,customer-balances}.ts`.
//!
//! Opening-cash templates and multi-country fiscal profiles live in the sibling
//! module `launch_migration_cash_fiscal` and are re-exported here.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::customers::{CreateCustomerInput, CustomerSyncContext, create_customer_in_tx};
use crate::inventory_write::{RecordEntryArgs, record_inventory_entry_tx};
use crate::money::round_money;
use crate::products_write::{
    ProductWriteError, assert_unique_product_barcode_in_tx, get_or_create_default_unit_id_in_tx,
    has_invalid_gs1_check_digit, legacy_component_key, normalize_barcode,
    normalize_product_pricing,
};
use crate::providers::{CreateProviderArgs, ProviderWriteError, create_provider_in_tx};
use crate::sales_create::resolve_tenant_currency_code;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, js_string_len, nanoid_21, now_iso_utc};

pub use crate::launch_migration_cash_fiscal::{
    CommitFiscalProfileImportInput, CommitOpeningCashImportInput, FiscalProfileImportIssue,
    FiscalProfileImportPreviewRow, FiscalProfileImportReport, FiscalProfileImportRowInput,
    FiscalProfileImportRowValues, FiscalProfileImportedRow, FiscalProfilePreviewResult,
    LaunchOpeningCashDenomination, NormalizedLaunchFiscalProfile, NormalizedLaunchNumberingRange,
    NormalizedLaunchOpeningCash, OpeningCashImportIssue, OpeningCashImportPreviewRow,
    OpeningCashImportReport, OpeningCashImportRowInput, OpeningCashImportRowValues,
    OpeningCashImportedRow, OpeningCashPreviewResult, PreviewFiscalProfileImportInput,
    PreviewOpeningCashImportInput, commit_launch_fiscal_profile_import,
    commit_launch_opening_cash_import, hash_launch_fiscal_profile_import,
    hash_launch_opening_cash_import, preview_launch_fiscal_profile_import,
    preview_launch_opening_cash_import,
};

pub const MAX_OPENING_BALANCE: f64 = 999_999_999_999.99;

#[derive(Debug)]
pub enum LaunchMigrationError {
    BadRequest(String),
    Db(DbError),
}

impl From<DbError> for LaunchMigrationError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for LaunchMigrationError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LaunchImportDataMode {
    Demo,
    Real,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ImportDecimalFormat {
    #[default]
    Auto,
    Dot,
    Comma,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PreviewRowStatus {
    Ready,
    Invalid,
    Duplicate,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreviewSummary {
    pub total: usize,
    pub ready: usize,
    pub duplicates: usize,
    pub invalid: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchImportActor<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub site_id: Option<&'a str>,
    pub paired_site_id: Option<&'a str>,
    pub device_id: Option<&'a str>,
    pub operation_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
}

// ============================================================================
// Shared safety, normalization, email, and locale-independent number helpers
// ============================================================================

pub fn get_import_source_format(source_name: &str) -> &'static str {
    let lower = source_name.trim().to_lowercase();
    if lower.ends_with(".csv") {
        "csv"
    } else if lower.ends_with(".tsv") {
        "tsv"
    } else if lower.ends_with(".xlsx") {
        "xlsx"
    } else {
        "unknown"
    }
}

pub fn normalize_launch_json(value: &Value) -> Value {
    crate::audit::normalize_js_json(value)
}

pub(crate) fn sha256_json_hex<T: Serialize>(payload: &T) -> String {
    crate::audit::sha256_hex(&serde_json::to_string(payload).unwrap_or_default())
}

pub(crate) fn optional_text(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

pub(crate) fn normalized_lower_key(value: &str) -> String {
    value.trim().to_lowercase()
}

pub(crate) fn optional_lower_key(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_lowercase)
}

pub(crate) fn strip_diacritics(value: &str) -> String {
    value
        .nfd()
        .filter(|c| !unicode_normalization::char::is_combining_mark(*c))
        .collect()
}

fn normalize_catalog_key(value: &str) -> String {
    let stripped = strip_diacritics(value.trim());
    let mut out = String::with_capacity(stripped.len());
    let mut prev_space = true;
    for ch in stripped.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_space = false;
        } else if !prev_space {
            out.push(' ');
            prev_space = true;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Mirrors Zod v3 `z.string().email()` without pulling in a regex crate.
pub fn is_valid_zod_email(value: &str) -> bool {
    let mut parts = value.split('@');
    let Some(local) = parts.next() else {
        return false;
    };
    let Some(domain) = parts.next() else {
        return false;
    };
    if parts.next().is_some() || local.is_empty() || domain.is_empty() {
        return false;
    }
    if local.starts_with('.') || local.contains("..") {
        return false;
    }
    let local_bytes = local.as_bytes();
    if !local_bytes
        .iter()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'\'' | b'+' | b'-' | b'.'))
    {
        return false;
    }
    if !local_bytes
        .last()
        .is_some_and(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'))
    {
        return false;
    }

    let labels: Vec<&str> = domain.split('.').collect();
    if labels.len() < 2 {
        return false;
    }
    let Some((tld, rest)) = labels.split_last() else {
        return false;
    };
    if tld.len() < 2 || !tld.bytes().all(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    rest.iter().all(|label| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes[0].is_ascii_alphanumeric()
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    })
}

fn is_currency_symbol(ch: char) -> bool {
    matches!(ch, '$' | '€' | '£' | '¥' | '₱' | '₡' | '₹')
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn is_space_grouped_number(s: &str) -> bool {
    // Matches `^[0-9]{1,3}(?: [0-9]{3})+(?:[.,][0-9]+)?$`
    let (int_part, frac_part) = match s.find(['.', ',']) {
        Some(idx) => (&s[..idx], Some(&s[idx + 1..])),
        None => (s, None),
    };
    if let Some(frac) = frac_part
        && !is_ascii_digits(frac)
    {
        return false;
    }
    let groups: Vec<&str> = int_part.split(' ').collect();
    if groups.len() < 2 {
        return false;
    }
    (1..=3).contains(&groups[0].len())
        && is_ascii_digits(groups[0])
        && groups[1..]
            .iter()
            .all(|g| g.len() == 3 && is_ascii_digits(g))
}

fn normalize_explicit_number(
    unsigned: &str,
    decimal_sep: char,
    thousands_sep: char,
) -> Option<String> {
    let mut decimal_parts = unsigned.split(decimal_sep);
    let integer_part = decimal_parts.next().unwrap_or("");
    let fraction_part = decimal_parts.next();
    if decimal_parts.next().is_some() {
        return None;
    }
    let groups: Vec<&str> = integer_part.split(thousands_sep).collect();
    if groups.len() > 1 {
        if !(1..=3).contains(&groups[0].len()) || !is_ascii_digits(groups[0]) {
            return None;
        }
        if groups[1..]
            .iter()
            .any(|g| g.len() != 3 || !is_ascii_digits(g))
        {
            return None;
        }
    } else if !is_ascii_digits(integer_part) {
        return None;
    }
    if let Some(frac) = fraction_part
        && !is_ascii_digits(frac)
    {
        return None;
    }
    let joined = groups.concat();
    match fraction_part {
        Some(frac) => Some(format!("{joined}.{frac}")),
        None => Some(joined),
    }
}

/// Locale-independent spreadsheet number parser matching
/// `packages/server/src/application/launch-migration/numbers.ts`.
pub fn parse_import_number(raw: Option<&str>, decimal_format: ImportDecimalFormat) -> Option<f64> {
    let trimmed = raw.unwrap_or("").trim();
    if trimmed.is_empty() {
        return Some(0.0);
    }
    let spaced_source = trimmed.replace('\u{00a0}', " ");
    if spaced_source
        .chars()
        .any(|c| matches!(c, '\t' | '\r' | '\n'))
    {
        return None;
    }
    let numeric_source_owned: String = spaced_source
        .chars()
        .filter(|&c| !is_currency_symbol(c) && c != '-')
        .collect();
    let numeric_source = numeric_source_owned.trim();
    if numeric_source.contains(' ') && !is_space_grouped_number(numeric_source) {
        return None;
    }
    let compact_source = spaced_source.replace(' ', "");
    let currency_count = compact_source
        .chars()
        .filter(|&c| is_currency_symbol(c))
        .count();
    if currency_count > 1 {
        return None;
    }

    // Validate `^(?:(?:[$€£¥₱₡₹]-?)|(?:-?[$€£¥₱₡₹]?))[0-9][0-9.,]*(?:[$€£¥₱₡₹])?$`
    let mut rest = compact_source.as_str();
    if let Some(first) = rest.chars().next() {
        if is_currency_symbol(first) {
            rest = &rest[first.len_utf8()..];
            if let Some(after_sign) = rest.strip_prefix('-') {
                rest = after_sign;
            }
        } else if let Some(after_sign) = rest.strip_prefix('-') {
            rest = after_sign;
            if let Some(next_c) = rest.chars().next()
                && is_currency_symbol(next_c)
            {
                rest = &rest[next_c.len_utf8()..];
            }
        }
    }
    if let Some(last) = rest.chars().next_back()
        && is_currency_symbol(last)
    {
        rest = &rest[..rest.len() - last.len_utf8()];
    }
    if !rest.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || !rest
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b',')
    {
        return None;
    }

    let compact: String = compact_source
        .chars()
        .filter(|&c| !is_currency_symbol(c))
        .collect();
    if compact.is_empty() {
        return None;
    }
    let (sign, unsigned) = match compact.strip_prefix('-') {
        Some(u) => ("-", u),
        None => ("", compact.as_str()),
    };
    if !unsigned.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || !unsigned
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b',')
    {
        return None;
    }

    let normalized_unsigned = match decimal_format {
        ImportDecimalFormat::Dot => normalize_explicit_number(unsigned, '.', ',')?,
        ImportDecimalFormat::Comma => normalize_explicit_number(unsigned, ',', '.')?,
        ImportDecimalFormat::Auto => {
            let last_comma = unsigned.rfind(',');
            let last_dot = unsigned.rfind('.');
            match (last_comma, last_dot) {
                (Some(lc), Some(ld)) => {
                    let dec = if lc > ld { ',' } else { '.' };
                    let thou = if dec == ',' { '.' } else { ',' };
                    normalize_explicit_number(unsigned, dec, thou)?
                }
                (None, None) => unsigned.to_string(),
                (Some(_), None) | (None, Some(_)) => {
                    let sep = if last_comma.is_some() { ',' } else { '.' };
                    let pieces: Vec<&str> = unsigned.split(sep).collect();
                    let suffix = pieces.last().copied().unwrap_or("");
                    let valid_thousands = (1..=3).contains(&pieces[0].len())
                        && is_ascii_digits(pieces[0])
                        && pieces[1..]
                            .iter()
                            .all(|g| g.len() == 3 && is_ascii_digits(g));
                    if pieces.len() > 2 {
                        if valid_thousands {
                            pieces.concat()
                        } else {
                            return None;
                        }
                    } else if suffix.len() == 3 && valid_thousands {
                        pieces.concat()
                    } else if is_ascii_digits(pieces[0]) && is_ascii_digits(suffix) {
                        format!("{}.{suffix}", pieces[0])
                    } else {
                        return None;
                    }
                }
            }
        }
    };

    let parsed: f64 = format!("{sign}{normalized_unsigned}").parse().ok()?;
    if !parsed.is_finite() {
        return None;
    }
    Some(if parsed == 0.0 { 0.0 } else { parsed })
}

fn assert_real_data_commit(
    data_mode: LaunchImportDataMode,
    confirmed_real_data: bool,
) -> Result<(), LaunchMigrationError> {
    if data_mode != LaunchImportDataMode::Real || !confirmed_real_data {
        return Err(LaunchMigrationError::BadRequest(
            "Demo imports are preview-only. Confirm real data before importing.".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn assert_preview_hash_matches(
    computed: &str,
    supplied: &str,
) -> Result<(), LaunchMigrationError> {
    if computed != supplied {
        return Err(LaunchMigrationError::BadRequest(
            "The import changed after preview. Preview it again before importing.".to_string(),
        ));
    }
    Ok(())
}

pub(crate) fn is_sqlite_unique_violation(err: &rusqlite::Error) -> bool {
    match err {
        rusqlite::Error::SqliteFailure(f, msg) => {
            f.code == rusqlite::ErrorCode::ConstraintViolation
                && (f.extended_code == 2067
                    || f.extended_code == 1555
                    || msg
                        .as_deref()
                        .is_some_and(|m| m.contains("UNIQUE constraint failed")))
        }
        _ => err.to_string().contains("UNIQUE constraint failed"),
    }
}

// ============================================================================
// 1. Products Import (`previewProducts`, `importProducts`)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductImportRowValues {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sku: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub barcode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price2: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price3: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stock: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_stock: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_rate: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracks_stock: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tracks_lots: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductImportRowInput {
    pub row_number: i64,
    pub values: ProductImportRowValues,
}

#[derive(Debug, Clone)]
pub struct PreviewProductImportInput {
    pub data_mode: LaunchImportDataMode,
    pub source_name: String,
    pub decimal_format: ImportDecimalFormat,
    pub rows: Vec<ProductImportRowInput>,
}

#[derive(Debug, Clone)]
pub struct CommitProductImportInput {
    pub preview: PreviewProductImportInput,
    pub confirmed_real_data: bool,
    pub preview_hash: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductImportIssue {
    pub code: &'static str,
    pub field: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedLaunchProduct {
    pub name: String,
    pub sku: String,
    pub description: Option<String>,
    pub barcode: Option<String>,
    pub unit: Option<String>,
    pub unit_id: Option<String>,
    pub price: f64,
    pub price2: f64,
    pub price3: f64,
    pub cost: f64,
    pub stock: f64,
    pub min_stock: f64,
    pub tax_name: Option<String>,
    pub tax_rate: f64,
    pub vat_rate_id: Option<String>,
    pub tracks_stock: bool,
    pub tracks_lots: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductImportPreviewRow {
    pub row_number: i64,
    pub status: PreviewRowStatus,
    pub normalized: NormalizedLaunchProduct,
    pub issues: Vec<ProductImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductImportPreviewResult {
    pub data_mode: LaunchImportDataMode,
    pub preview_hash: String,
    pub summary: PreviewSummary,
    pub rows: Vec<ProductImportPreviewRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductImportReportSummary {
    pub total: usize,
    pub imported: usize,
    pub stock_initialized: usize,
    pub skipped: usize,
    pub invalid: usize,
    pub failed: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductImportedRow {
    pub row_number: i64,
    pub product_id: String,
    pub stock_initialized: bool,
    pub issues: Vec<ProductImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductIssueRow {
    pub row_number: i64,
    pub issues: Vec<ProductImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductImportReport {
    pub data_mode: LaunchImportDataMode,
    pub import_id: String,
    pub completed_at: String,
    pub summary: ProductImportReportSummary,
    pub imported_rows: Vec<ProductImportedRow>,
    pub skipped_rows: Vec<ProductIssueRow>,
    pub failed_rows: Vec<ProductIssueRow>,
}

fn is_product_duplicate_issue(code: &str) -> bool {
    matches!(
        code,
        "duplicate_file_sku"
            | "duplicate_existing_sku"
            | "duplicate_file_barcode"
            | "duplicate_existing_barcode"
    )
}

fn canonical_unit_key(value: &str) -> String {
    let key = normalize_catalog_key(value);
    match key.as_str() {
        "each" | "piece" | "pieza" | "unit" | "unidad" | "unidades" | "un" => "und".to_string(),
        "kilogram" | "kilogramo" | "kilogramos" | "kgs" => "kg".to_string(),
        "pound" | "pounds" | "libra" | "libras" => "lb".to_string(),
        "box" | "caja" | "cajas" => "cj".to_string(),
        "dozen" | "docena" => "doc".to_string(),
        _ => key,
    }
}

fn is_no_tax_name(key: &str) -> bool {
    matches!(key, "none" | "ninguno" | "no tax" | "sin impuesto")
}

fn parse_import_boolean(value: Option<&str>, default_value: bool) -> Option<bool> {
    let normalized = strip_diacritics(value.unwrap_or("").trim()).to_lowercase();
    if normalized.is_empty() {
        return Some(default_value);
    }
    match normalized.as_str() {
        "true" | "yes" | "y" | "si" | "s" | "1" => Some(true),
        "false" | "no" | "n" | "0" => Some(false),
        _ => None,
    }
}

struct UnitCatalogEntry {
    id: String,
    name: String,
    abbreviation: String,
    standard_code: Option<String>,
}

struct VatRateCatalogEntry {
    id: String,
    name: String,
    rate: f64,
    kind: String,
}

struct ProductImportCatalogs {
    units: Vec<UnitCatalogEntry>,
    vat_rates: Vec<VatRateCatalogEntry>,
}

fn load_product_import_catalogs(
    conn: &Connection,
    tenant_id: &str,
) -> Result<ProductImportCatalogs, DbError> {
    let mut unit_stmt = conn.prepare(
        "SELECT id, name, abbreviation, standard_code
         FROM units
         WHERE tenant_id = ?1 AND is_active = 1",
    )?;
    let units = unit_stmt
        .query_map(params![tenant_id], |r| {
            Ok(UnitCatalogEntry {
                id: r.get(0)?,
                name: r.get(1)?,
                abbreviation: r.get(2)?,
                standard_code: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut vat_stmt = conn.prepare(
        "SELECT id, name, rate, kind
         FROM vat_rates
         WHERE tenant_id = ?1 AND is_active = 1",
    )?;
    let vat_rates = vat_stmt
        .query_map(params![tenant_id], |r| {
            Ok(VatRateCatalogEntry {
                id: r.get(0)?,
                name: r.get(1)?,
                rate: r.get(2)?,
                kind: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(ProductImportCatalogs { units, vat_rates })
}

fn resolve_import_unit(
    raw: Option<&str>,
    catalogs: &ProductImportCatalogs,
) -> (Option<String>, Option<String>, Option<ProductImportIssue>) {
    let Some(unit) = optional_text(raw) else {
        return (None, None, None);
    };
    let source_key = canonical_unit_key(&unit);
    let matches: Vec<&UnitCatalogEntry> = catalogs
        .units
        .iter()
        .filter(|candidate| {
            let mut candidates = vec![candidate.name.as_str(), candidate.abbreviation.as_str()];
            if let Some(ref sc) = candidate.standard_code
                && !sc.is_empty()
            {
                candidates.push(sc.as_str());
            }
            candidates
                .into_iter()
                .any(|v| canonical_unit_key(v) == source_key)
        })
        .collect();
    if matches.is_empty() {
        return (
            Some(unit),
            None,
            Some(ProductImportIssue {
                code: "unit_not_found",
                field: "unit",
            }),
        );
    }
    if matches.len() > 1 {
        return (
            Some(unit),
            None,
            Some(ProductImportIssue {
                code: "ambiguous_unit",
                field: "unit",
            }),
        );
    }
    (Some(unit), Some(matches[0].id.clone()), None)
}

fn resolve_import_tax(
    raw_name: Option<&str>,
    raw_rate: Option<&str>,
    parsed_rate: Option<f64>,
    catalogs: &ProductImportCatalogs,
) -> (
    Option<String>,
    f64,
    Option<String>,
    Option<ProductImportIssue>,
) {
    let Some(tax_name) = optional_text(raw_name) else {
        return (None, parsed_rate.unwrap_or(0.0), None, None);
    };
    let has_explicit_rate = optional_text(raw_rate).is_some();
    let tax_key = normalize_catalog_key(&tax_name);
    if is_no_tax_name(&tax_key) {
        if has_explicit_rate && parsed_rate.unwrap_or(0.0) != 0.0 {
            return (
                Some(tax_name),
                parsed_rate.unwrap_or(0.0),
                None,
                Some(ProductImportIssue {
                    code: "ambiguous_tax",
                    field: "taxName",
                }),
            );
        }
        return (Some(tax_name), 0.0, None, None);
    }

    let matches: Vec<&VatRateCatalogEntry> = catalogs
        .vat_rates
        .iter()
        .filter(|c| normalize_catalog_key(&c.name) == tax_key)
        .collect();
    if matches.is_empty() {
        return (
            Some(tax_name),
            parsed_rate.unwrap_or(0.0),
            None,
            Some(ProductImportIssue {
                code: "tax_not_found",
                field: "taxName",
            }),
        );
    }
    if matches.len() > 1 {
        return (
            Some(tax_name),
            parsed_rate.unwrap_or(0.0),
            None,
            Some(ProductImportIssue {
                code: "ambiguous_tax",
                field: "taxName",
            }),
        );
    }
    let matched = matches[0];
    if has_explicit_rate
        && let Some(pr) = parsed_rate
        && (matched.rate - pr).abs() > 1e-9
    {
        return (
            Some(tax_name),
            pr,
            None,
            Some(ProductImportIssue {
                code: "ambiguous_tax",
                field: "taxName",
            }),
        );
    }
    (Some(tax_name), matched.rate, Some(matched.id.clone()), None)
}

pub fn hash_launch_product_import(input: &PreviewProductImportInput) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Payload<'a> {
        data_mode: LaunchImportDataMode,
        source_name: &'a str,
        decimal_format: ImportDecimalFormat,
        rows: &'a [ProductImportRowInput],
    }
    sha256_json_hex(&Payload {
        data_mode: input.data_mode,
        source_name: &input.source_name,
        decimal_format: input.decimal_format,
        rows: &input.rows,
    })
}

fn normalize_product_row(
    row: &ProductImportRowInput,
    decimal_format: ImportDecimalFormat,
    catalogs: &ProductImportCatalogs,
) -> (NormalizedLaunchProduct, Vec<ProductImportIssue>) {
    let name = row
        .values
        .name
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let sku = row
        .values
        .sku
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_string();
    let description = optional_text(row.values.description.as_deref());
    let barcode = optional_text(row.values.barcode.as_deref());
    let mut issues = Vec::new();
    let tracks_stock = parse_import_boolean(row.values.tracks_stock.as_deref(), true);
    let tracks_lots = parse_import_boolean(row.values.tracks_lots.as_deref(), false);
    let (unit, unit_id, unit_issue) = resolve_import_unit(row.values.unit.as_deref(), catalogs);

    if name.is_empty() {
        issues.push(ProductImportIssue {
            code: "required",
            field: "name",
        });
    }
    if sku.is_empty() {
        issues.push(ProductImportIssue {
            code: "required",
            field: "sku",
        });
    }
    if js_string_len(&name) > 255 {
        issues.push(ProductImportIssue {
            code: "too_long",
            field: "name",
        });
    }
    if js_string_len(&sku) > 100 {
        issues.push(ProductImportIssue {
            code: "too_long",
            field: "sku",
        });
    }
    if let Some(ref desc) = description
        && js_string_len(desc) > 2_000
    {
        issues.push(ProductImportIssue {
            code: "too_long",
            field: "description",
        });
    }
    if let Some(ref bc) = barcode
        && js_string_len(bc) > 64
    {
        issues.push(ProductImportIssue {
            code: "too_long",
            field: "barcode",
        });
    }
    if has_invalid_gs1_check_digit(barcode.as_deref()) {
        issues.push(ProductImportIssue {
            code: "invalid_check_digit",
            field: "barcode",
        });
    }

    let price = parse_import_number(row.values.price.as_deref(), decimal_format);
    let price2 = parse_import_number(row.values.price2.as_deref(), decimal_format);
    let price3 = parse_import_number(row.values.price3.as_deref(), decimal_format);
    let cost = parse_import_number(row.values.cost.as_deref(), decimal_format);
    let stock = parse_import_number(row.values.stock.as_deref(), decimal_format);
    let min_stock = parse_import_number(row.values.min_stock.as_deref(), decimal_format);
    let tax_rate = parse_import_number(row.values.tax_rate.as_deref(), decimal_format);

    for (field, val) in [
        ("price", price),
        ("price2", price2),
        ("price3", price3),
        ("cost", cost),
        ("stock", stock),
        ("minStock", min_stock),
        ("taxRate", tax_rate),
    ] {
        match val {
            None => issues.push(ProductImportIssue {
                code: "invalid_number",
                field,
            }),
            Some(v) if v < 0.0 || (field == "taxRate" && v > 100.0) => {
                issues.push(ProductImportIssue {
                    code: "out_of_range",
                    field,
                });
            }
            Some(_) => {}
        }
    }

    let (tax_name, resolved_tax_rate, vat_rate_id, tax_issue) = resolve_import_tax(
        row.values.tax_name.as_deref(),
        row.values.tax_rate.as_deref(),
        tax_rate,
        catalogs,
    );
    if let Some(issue) = unit_issue {
        issues.push(issue);
    }
    if let Some(issue) = tax_issue {
        issues.push(issue);
    }
    if tracks_lots.is_none() {
        issues.push(ProductImportIssue {
            code: "invalid_boolean",
            field: "tracksLots",
        });
    }
    if tracks_stock.is_none() {
        issues.push(ProductImportIssue {
            code: "invalid_boolean",
            field: "tracksStock",
        });
    }
    if tracks_stock == Some(false) && stock.unwrap_or(0.0) > 0.0 {
        issues.push(ProductImportIssue {
            code: "service_requires_zero_stock",
            field: "stock",
        });
    }
    if tracks_stock == Some(false) && tracks_lots == Some(true) {
        issues.push(ProductImportIssue {
            code: "service_tracking_conflict",
            field: "tracksLots",
        });
    }
    if tracks_lots == Some(true) && stock.unwrap_or(0.0) > 0.0 {
        issues.push(ProductImportIssue {
            code: "lot_tracking_requires_zero_stock",
            field: "stock",
        });
    }

    (
        NormalizedLaunchProduct {
            name,
            sku,
            description,
            barcode,
            unit,
            unit_id,
            price: price.unwrap_or(0.0),
            price2: price2.unwrap_or(0.0),
            price3: price3.unwrap_or(0.0),
            cost: cost.unwrap_or(0.0),
            stock: stock.unwrap_or(0.0),
            min_stock: min_stock.unwrap_or(0.0),
            tax_name,
            tax_rate: resolved_tax_rate,
            vat_rate_id,
            tracks_stock: tracks_stock.unwrap_or(true),
            tracks_lots: tracks_lots.unwrap_or(false),
        },
        issues,
    )
}

fn load_existing_product_keys(
    conn: &Connection,
    tenant_id: &str,
    normalized_rows: &[NormalizedLaunchProduct],
) -> Result<(HashSet<String>, HashSet<String>), DbError> {
    let sku_keys: Vec<String> = normalized_rows
        .iter()
        .map(|r| normalized_lower_key(&r.sku))
        .filter(|s| !s.is_empty())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let barcode_keys: Vec<String> = normalized_rows
        .iter()
        .filter_map(|r| r.barcode.as_deref().map(str::trim))
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut existing_skus = HashSet::new();
    if !sku_keys.is_empty() {
        let skus_json = serde_json::to_string(&sku_keys).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT sku FROM products
             WHERE tenant_id = ?1
               AND lower(trim(sku)) IN (SELECT value FROM json_each(?2))",
        )?;
        let rows = stmt.query_map(params![tenant_id, skus_json], |r| r.get::<_, String>(0))?;
        for row in rows {
            existing_skus.insert(normalized_lower_key(&row?));
        }
    }

    let mut existing_barcodes = HashSet::new();
    if !barcode_keys.is_empty() {
        let bc_json = serde_json::to_string(&barcode_keys).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT barcode FROM products
             WHERE tenant_id = ?1 AND is_active = 1
               AND barcode IN (SELECT value FROM json_each(?2))",
        )?;
        let rows = stmt.query_map(params![tenant_id, bc_json], |r| {
            r.get::<_, Option<String>>(0)
        })?;
        for row in rows {
            if let Some(bc) = row? {
                let t = bc.trim();
                if !t.is_empty() {
                    existing_barcodes.insert(t.to_string());
                }
            }
        }

        let mut pkg_stmt = conn.prepare(
            "SELECT uxp.barcode
             FROM unit_x_product uxp
             INNER JOIN products p ON uxp.product_id = p.id
             WHERE p.tenant_id = ?1 AND p.is_active = 1
               AND uxp.barcode IN (SELECT value FROM json_each(?2))",
        )?;
        let pkg_rows = pkg_stmt.query_map(params![tenant_id, bc_json], |r| {
            r.get::<_, Option<String>>(0)
        })?;
        for row in pkg_rows {
            if let Some(bc) = row? {
                let t = bc.trim();
                if !t.is_empty() {
                    existing_barcodes.insert(t.to_string());
                }
            }
        }
    }

    Ok((existing_skus, existing_barcodes))
}

pub fn preview_launch_product_import(
    conn: &Connection,
    tenant_id: &str,
    input: &PreviewProductImportInput,
) -> Result<ProductImportPreviewResult, LaunchMigrationError> {
    let catalogs = load_product_import_catalogs(conn, tenant_id)?;
    let normalized_rows: Vec<(i64, NormalizedLaunchProduct, Vec<ProductImportIssue>)> = input
        .rows
        .iter()
        .map(|row| {
            let (norm, issues) = normalize_product_row(row, input.decimal_format, &catalogs);
            (row.row_number, norm, issues)
        })
        .collect();

    let norm_slice: Vec<NormalizedLaunchProduct> =
        normalized_rows.iter().map(|(_, n, _)| n.clone()).collect();
    let (existing_skus, existing_barcodes) =
        load_existing_product_keys(conn, tenant_id, &norm_slice)?;

    let mut seen_skus = HashSet::new();
    let mut seen_barcodes = HashSet::new();
    let mut rows = Vec::with_capacity(normalized_rows.len());

    for (row_number, normalized, mut issues) in normalized_rows {
        let sku_key = normalized_lower_key(&normalized.sku);
        let barcode_key = normalized
            .barcode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        if !sku_key.is_empty() {
            if seen_skus.contains(&sku_key) {
                issues.push(ProductImportIssue {
                    code: "duplicate_file_sku",
                    field: "sku",
                });
            } else if existing_skus.contains(&sku_key) {
                issues.push(ProductImportIssue {
                    code: "duplicate_existing_sku",
                    field: "sku",
                });
            }
            seen_skus.insert(sku_key);
        }
        if let Some(bc_key) = barcode_key {
            if seen_barcodes.contains(&bc_key) {
                issues.push(ProductImportIssue {
                    code: "duplicate_file_barcode",
                    field: "barcode",
                });
            } else if existing_barcodes.contains(&bc_key) {
                issues.push(ProductImportIssue {
                    code: "duplicate_existing_barcode",
                    field: "barcode",
                });
            }
            seen_barcodes.insert(bc_key);
        }

        let has_validation_issue = issues.iter().any(|i| !is_product_duplicate_issue(i.code));
        let status = if has_validation_issue {
            PreviewRowStatus::Invalid
        } else if !issues.is_empty() {
            PreviewRowStatus::Duplicate
        } else {
            PreviewRowStatus::Ready
        };
        rows.push(ProductImportPreviewRow {
            row_number,
            status,
            normalized,
            issues,
        });
    }

    let summary = PreviewSummary {
        total: rows.len(),
        ready: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Ready)
            .count(),
        duplicates: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Duplicate)
            .count(),
        invalid: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Invalid)
            .count(),
    };

    Ok(ProductImportPreviewResult {
        data_mode: input.data_mode,
        preview_hash: hash_launch_product_import(input),
        summary,
        rows,
    })
}

struct ProductImportCache {
    default_unit_id: String,
    active_unit_ids: HashSet<String>,
    vat_rates_by_id: HashMap<String, (f64, String)>,
    currency_code: String,
}

enum ProductRowCreateError {
    Conflict(&'static str),
    Failed,
}

fn create_product_for_import_tx(
    conn: &mut Connection,
    actor: &LaunchImportActor<'_>,
    row: &NormalizedLaunchProduct,
    cache: &ProductImportCache,
) -> Result<(String, String), ProductRowCreateError> {
    if has_invalid_gs1_check_digit(row.barcode.as_deref()) {
        return Err(ProductRowCreateError::Failed);
    }

    let pricing = normalize_product_pricing(
        row.cost,
        row.price,
        row.price2,
        row.price3,
        Some(0.0),
        Some(0.0),
        Some(0.0),
        Some(0.0),
        Some(0.0),
        Some(0.0),
    );

    let (base_unit_id, unit_price, unit_price2, unit_price3) = match row.unit_id.as_deref() {
        Some(uid) => {
            if !cache.active_unit_ids.contains(uid) {
                return Err(ProductRowCreateError::Failed);
            }
            (
                uid.to_string(),
                round_money(row.price),
                round_money(row.price2),
                round_money(row.price3),
            )
        }
        None => (cache.default_unit_id.clone(), pricing.price, 0.0, 0.0),
    };

    let (vat_rate_id, tax_rate, tax_kind) = match row.vat_rate_id.as_deref() {
        Some(vid) => match cache.vat_rates_by_id.get(vid) {
            Some((rate, kind)) => (Some(vid.to_string()), *rate, kind.clone()),
            None => {
                return Err(ProductRowCreateError::Failed);
            }
        },
        None => (None, row.tax_rate, "iva".to_string()),
    };

    let opening_initial_cost = round_money(row.cost);
    let normalized_barcode = normalize_barcode(row.barcode.as_deref());
    let now = now_iso_utc();
    let id = nanoid_21();
    let sku_lower = normalized_lower_key(&row.sku);

    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|_| ProductRowCreateError::Failed)?;

    let existing_sku: Option<String> = tx
        .query_row(
            "SELECT id FROM products WHERE tenant_id = ?1 AND lower(trim(sku)) = ?2 LIMIT 1",
            params![actor.tenant_id, sku_lower],
            |r| r.get(0),
        )
        .optional()
        .map_err(|_| ProductRowCreateError::Failed)?;
    if existing_sku.is_some() {
        return Err(ProductRowCreateError::Conflict("sku"));
    }

    if let Err(err) = assert_unique_product_barcode_in_tx(
        &tx,
        actor.tenant_id,
        None,
        normalized_barcode.as_deref(),
    ) {
        return match err {
            ProductWriteError::BarcodeConflict { .. } => {
                Err(ProductRowCreateError::Conflict("barcode"))
            }
            _ => Err(ProductRowCreateError::Failed),
        };
    }

    let insert_res = tx.execute(
        "INSERT INTO products (
            id, tenant_id, name, sku, description, category_id,
            price, price2, price3, cost,
            margin_percent1, margin_percent2, margin_percent3,
            margin_amount1, margin_amount2, margin_amount3,
            tax_rate, tax_kind, vat_rate_id, provider_id, location_id,
            initial_cost, currency_code, min_stock,
            sell_by_fraction, fraction_step, fraction_minimum,
            tracks_stock, tracks_lots, tracks_serials,
            is_returnable_container, returnable_deposit_amount,
            is_active, barcode, image_url,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, NULL,
            ?6, ?7, ?8, ?9,
            ?10, ?11, ?12,
            ?13, ?14, ?15,
            ?16, ?17, ?18, NULL, NULL,
            ?19, ?20, ?21,
            0, NULL, NULL,
            ?22, ?23, 0,
            0, 0,
            1, ?24, NULL,
            'pending', 1, ?25, ?25
         )",
        params![
            id,
            actor.tenant_id,
            row.name,
            row.sku,
            row.description,
            pricing.price,
            pricing.price2,
            pricing.price3,
            pricing.cost,
            pricing.margin_percent1,
            pricing.margin_percent2,
            pricing.margin_percent3,
            pricing.margin_amount1,
            pricing.margin_amount2,
            pricing.margin_amount3,
            tax_rate,
            tax_kind,
            vat_rate_id,
            opening_initial_cost,
            cache.currency_code,
            row.min_stock,
            i64::from(row.tracks_stock),
            i64::from(row.tracks_lots),
            normalized_barcode,
            now,
        ],
    );
    if let Err(err) = insert_res {
        if is_sqlite_unique_violation(&err) {
            let field = if err.to_string().to_lowercase().contains("barcode") {
                "barcode"
            } else {
                "sku"
            };
            return Err(ProductRowCreateError::Conflict(field));
        }
        return Err(ProductRowCreateError::Failed);
    }

    tx.execute(
        "INSERT INTO unit_x_product (
            id, product_id, unit_id, equivalence, price, price2, price3,
            is_base, barcode, created_at, updated_at
         ) VALUES (?1, ?2, ?3, 1, ?4, ?5, ?6, 1, NULL, ?7, ?7)",
        params![
            nanoid_21(),
            id,
            base_unit_id,
            unit_price,
            unit_price2,
            unit_price3,
            now,
        ],
    )
    .map_err(|_| ProductRowCreateError::Failed)?;

    let comp_key = legacy_component_key(vat_rate_id.as_deref(), &tax_kind, tax_rate);
    tx.execute(
        "INSERT INTO product_tax_components (
            id, tenant_id, product_id, component_key, vat_rate_id,
            tax_kind, tax_rate, position, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, ?8)",
        params![
            nanoid_21(),
            actor.tenant_id,
            id,
            comp_key,
            vat_rate_id,
            tax_kind,
            tax_rate,
            now,
        ],
    )
    .map_err(|_| ProductRowCreateError::Failed)?;

    let tax_components = json!([{
        "componentKey": comp_key,
        "vatRateId": vat_rate_id,
        "taxKind": tax_kind,
        "taxRate": tax_rate,
        "position": 0,
    }]);
    let mut sync_payload = json!({
        "id": id,
        "name": row.name,
        "sku": row.sku,
        "description": row.description,
        "price": pricing.price,
        "price2": pricing.price2,
        "price3": pricing.price3,
        "cost": pricing.cost,
        "marginPercent1": pricing.margin_percent1,
        "marginPercent2": pricing.margin_percent2,
        "marginPercent3": pricing.margin_percent3,
        "marginAmount1": pricing.margin_amount1,
        "marginAmount2": pricing.margin_amount2,
        "marginAmount3": pricing.margin_amount3,
        "taxRate": tax_rate,
        "taxKind": tax_kind,
        "vatRateId": vat_rate_id,
        "initialCost": opening_initial_cost,
        "stock": 0,
        "minStock": row.min_stock,
        "sellByFraction": false,
        "fractionStep": null,
        "fractionMinimum": null,
        "tracksStock": row.tracks_stock,
        "tracksLots": row.tracks_lots,
        "tracksSerials": false,
        "isReturnableContainer": false,
        "returnableDepositAmount": 0,
        "isActive": true,
        "barcode": normalized_barcode,
        "providerId": null,
        "locationId": null,
        "providerAssignments": [],
        "unitAssignments": [{
            "unitId": base_unit_id,
            "equivalence": 1,
            "price": unit_price,
            "price2": unit_price2,
            "price3": unit_price3,
            "isBase": true,
        }],
    });
    if let Some(obj) = sync_payload.as_object_mut() {
        obj.insert("taxComponents".to_string(), tax_components);
    }
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: actor.tenant_id,
            entity_type: "products",
            entity_id: &id,
            operation: "create",
            data: &sync_payload,
            device_id: actor.device_id,
            idempotency_key: actor.idempotency_key,
            operation_id: actor.operation_id,
        },
    )
    .map_err(|_| ProductRowCreateError::Failed)?;

    tx.commit().map_err(|_| ProductRowCreateError::Failed)?;

    Ok((id, base_unit_id))
}

pub fn commit_launch_product_import(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    actor: &LaunchImportActor<'_>,
    input: &CommitProductImportInput,
) -> Result<ProductImportReport, LaunchMigrationError> {
    assert_real_data_commit(input.preview.data_mode, input.confirmed_real_data)?;
    let preview = preview_launch_product_import(conn, actor.tenant_id, &input.preview)?;
    assert_preview_hash_matches(&preview.preview_hash, &input.preview_hash)?;

    let import_id = nanoid_21();
    let has_ready_rows = preview
        .rows
        .iter()
        .any(|r| r.status == PreviewRowStatus::Ready);

    let import_cache = if has_ready_rows {
        let now = now_iso_utc();
        let default_unit_id = {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let uid = get_or_create_default_unit_id_in_tx(&tx, actor.tenant_id, &now).map_err(
                |e| match e {
                    ProductWriteError::Db(db_err) => LaunchMigrationError::Db(db_err),
                    _ => LaunchMigrationError::BadRequest(
                        "Failed to resolve default unit".to_string(),
                    ),
                },
            )?;
            tx.commit()?;
            uid
        };
        let catalogs = load_product_import_catalogs(conn, actor.tenant_id)?;
        let currency_code = resolve_tenant_currency_code(conn, actor.tenant_id)?;
        Some(ProductImportCache {
            default_unit_id,
            active_unit_ids: catalogs.units.into_iter().map(|u| u.id).collect(),
            vat_rates_by_id: catalogs
                .vat_rates
                .into_iter()
                .map(|v| (v.id, (v.rate, v.kind)))
                .collect(),
            currency_code,
        })
    } else {
        None
    };

    let mut imported_rows = Vec::new();
    let mut failed_rows = Vec::new();
    let mut skipped_rows: Vec<ProductIssueRow> = preview
        .rows
        .iter()
        .filter(|r| r.status == PreviewRowStatus::Duplicate)
        .map(|r| ProductIssueRow {
            row_number: r.row_number,
            issues: r.issues.clone(),
        })
        .collect();

    if let Some(ref cache) = import_cache {
        let import_note = format!("Launch import {import_id}");
        for row in &preview.rows {
            if row.status != PreviewRowStatus::Ready {
                continue;
            }
            match create_product_for_import_tx(conn, actor, &row.normalized, cache) {
                Ok((product_id, base_unit_id)) => {
                    let mut issues = Vec::new();
                    let mut stock_initialized = false;
                    if row.normalized.tracks_stock && row.normalized.stock > 0.0 {
                        let entry_res = record_inventory_entry_tx(
                            conn,
                            &RecordEntryArgs {
                                tenant_id: actor.tenant_id,
                                user_id: actor.user_id,
                                device_id: actor.device_id,
                                operation_id: actor.operation_id,
                                idempotency_key: actor.idempotency_key,
                                request_site_id: actor.site_id,
                                paired_site_id: actor.paired_site_id,
                                product_id: &product_id,
                                unit_id: &base_unit_id,
                                mode: "initial",
                                quantity: row.normalized.stock,
                                cost: row.normalized.cost,
                                notes: Some(&import_note),
                            },
                            anchor_key,
                        );
                        match entry_res {
                            Ok(_) => stock_initialized = true,
                            Err(_) => {
                                issues.push(ProductImportIssue {
                                    code: "stock_failed",
                                    field: "stock",
                                });
                            }
                        }
                    }
                    imported_rows.push(ProductImportedRow {
                        row_number: row.row_number,
                        product_id,
                        stock_initialized,
                        issues,
                    });
                }
                Err(ProductRowCreateError::Conflict(field)) => {
                    skipped_rows.push(ProductIssueRow {
                        row_number: row.row_number,
                        issues: vec![ProductImportIssue {
                            code: "concurrent_duplicate",
                            field,
                        }],
                    });
                }
                Err(ProductRowCreateError::Failed) => {
                    failed_rows.push(ProductIssueRow {
                        row_number: row.row_number,
                        issues: vec![ProductImportIssue {
                            code: "import_failed",
                            field: "sku",
                        }],
                    });
                }
            }
        }
    }

    let completed_at = now_iso_utc();
    let stock_initialized = imported_rows.iter().filter(|r| r.stock_initialized).count();
    let skipped = skipped_rows.len();
    let warnings: usize = imported_rows.iter().map(|r| r.issues.len()).sum();

    let after_val = json!({
        "imported": imported_rows.len(),
        "stockInitialized": stock_initialized,
        "skipped": skipped,
        "invalid": preview.summary.invalid,
        "failed": failed_rows.len(),
    });
    let meta_val = json!({
        "dataMode": input.preview.data_mode,
        "sourceFormat": get_import_source_format(&input.preview.source_name),
        "previewHash": input.preview_hash,
        "totalRows": preview.summary.total,
        "warnings": warnings,
    });

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: actor.tenant_id,
            actor_id: actor.user_id,
            action: "data_import.products",
            resource_type: "data_import",
            resource_id: &import_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;

    Ok(ProductImportReport {
        data_mode: input.preview.data_mode,
        import_id,
        completed_at,
        summary: ProductImportReportSummary {
            total: preview.summary.total,
            imported: imported_rows.len(),
            stock_initialized,
            skipped,
            invalid: preview.summary.invalid,
            failed: failed_rows.len(),
            warnings,
        },
        imported_rows,
        skipped_rows,
        failed_rows,
    })
}

// ============================================================================
// 2 & 3. Customers and Providers Import (`previewCustomers`, `importCustomers`,
//        `previewProviders`, `importProviders`)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartyImportIssue {
    pub code: &'static str,
    pub field: &'static str,
}

fn is_party_duplicate_issue(code: &str) -> bool {
    matches!(
        code,
        "duplicate_file_name"
            | "duplicate_existing_name"
            | "duplicate_file_tax_id"
            | "duplicate_existing_tax_id"
            | "duplicate_file_email"
            | "duplicate_existing_email"
    )
}

fn classify_party_status(issues: &[PartyImportIssue]) -> PreviewRowStatus {
    if issues.iter().any(|i| !is_party_duplicate_issue(i.code)) {
        PreviewRowStatus::Invalid
    } else if !issues.is_empty() {
        PreviewRowStatus::Duplicate
    } else {
        PreviewRowStatus::Ready
    }
}

fn add_party_length_issue(
    issues: &mut Vec<PartyImportIssue>,
    field: &'static str,
    value: Option<&str>,
    max: usize,
) {
    if let Some(v) = value
        && js_string_len(v) > max
    {
        issues.push(PartyImportIssue {
            code: "too_long",
            field,
        });
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerImportRowValues {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub postal_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerImportRowInput {
    pub row_number: i64,
    pub values: CustomerImportRowValues,
}

#[derive(Debug, Clone)]
pub struct PreviewCustomerImportInput {
    pub data_mode: LaunchImportDataMode,
    pub source_name: String,
    pub rows: Vec<CustomerImportRowInput>,
}

#[derive(Debug, Clone)]
pub struct CommitCustomerImportInput {
    pub preview: PreviewCustomerImportInput,
    pub confirmed_real_data: bool,
    pub preview_hash: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedLaunchCustomer {
    pub name: String,
    pub tax_id: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerImportPreviewRow {
    pub row_number: i64,
    pub status: PreviewRowStatus,
    pub normalized: NormalizedLaunchCustomer,
    pub issues: Vec<PartyImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerImportPreviewResult {
    pub data_mode: LaunchImportDataMode,
    pub preview_hash: String,
    pub summary: PreviewSummary,
    pub rows: Vec<CustomerImportPreviewRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartyImportReportSummary {
    pub total: usize,
    pub imported: usize,
    pub skipped: usize,
    pub invalid: usize,
    pub failed: usize,
    pub warnings: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartyImportedRow {
    pub row_number: i64,
    pub record_id: String,
    pub issues: Vec<PartyImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartyIssueRow {
    pub row_number: i64,
    pub issues: Vec<PartyImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartyImportReport {
    pub data_mode: LaunchImportDataMode,
    pub import_id: String,
    pub completed_at: String,
    pub summary: PartyImportReportSummary,
    pub imported_rows: Vec<PartyImportedRow>,
    pub skipped_rows: Vec<PartyIssueRow>,
    pub failed_rows: Vec<PartyIssueRow>,
}

pub fn hash_launch_customer_import(input: &PreviewCustomerImportInput) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Payload<'a> {
        data_mode: LaunchImportDataMode,
        entity: &'static str,
        source_name: &'a str,
        rows: &'a [CustomerImportRowInput],
    }
    sha256_json_hex(&Payload {
        data_mode: input.data_mode,
        entity: "customers",
        source_name: &input.source_name,
        rows: &input.rows,
    })
}

fn normalize_customer_row(
    row: &CustomerImportRowInput,
) -> (NormalizedLaunchCustomer, Vec<PartyImportIssue>) {
    let normalized = NormalizedLaunchCustomer {
        name: row
            .values
            .name
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        tax_id: optional_text(row.values.tax_id.as_deref()),
        email: optional_lower_key(row.values.email.as_deref()),
        phone: optional_text(row.values.phone.as_deref()),
        address: optional_text(row.values.address.as_deref()),
        city: optional_text(row.values.city.as_deref()),
        state: optional_text(row.values.state.as_deref()),
        postal_code: optional_text(row.values.postal_code.as_deref()),
        country: optional_text(row.values.country.as_deref()),
        notes: optional_text(row.values.notes.as_deref()),
    };
    let mut issues = Vec::new();
    if normalized.name.is_empty() {
        issues.push(PartyImportIssue {
            code: "required",
            field: "name",
        });
    }
    add_party_length_issue(&mut issues, "name", Some(&normalized.name), 255);
    add_party_length_issue(&mut issues, "taxId", normalized.tax_id.as_deref(), 100);
    add_party_length_issue(&mut issues, "email", normalized.email.as_deref(), 254);
    add_party_length_issue(&mut issues, "phone", normalized.phone.as_deref(), 100);
    add_party_length_issue(&mut issues, "address", normalized.address.as_deref(), 500);
    add_party_length_issue(&mut issues, "city", normalized.city.as_deref(), 120);
    add_party_length_issue(&mut issues, "state", normalized.state.as_deref(), 120);
    add_party_length_issue(
        &mut issues,
        "postalCode",
        normalized.postal_code.as_deref(),
        40,
    );
    add_party_length_issue(&mut issues, "country", normalized.country.as_deref(), 120);
    add_party_length_issue(&mut issues, "notes", normalized.notes.as_deref(), 2_000);
    if let Some(ref email) = normalized.email
        && !is_valid_zod_email(email)
    {
        issues.push(PartyImportIssue {
            code: "invalid_email",
            field: "email",
        });
    }
    (normalized, issues)
}

pub fn preview_launch_customer_import(
    conn: &Connection,
    tenant_id: &str,
    input: &PreviewCustomerImportInput,
) -> Result<CustomerImportPreviewResult, LaunchMigrationError> {
    let normalized_rows: Vec<(i64, NormalizedLaunchCustomer, Vec<PartyImportIssue>)> = input
        .rows
        .iter()
        .map(|row| {
            let (norm, issues) = normalize_customer_row(row);
            (row.row_number, norm, issues)
        })
        .collect();

    let tax_ids: Vec<String> = normalized_rows
        .iter()
        .filter_map(|(_, n, _)| optional_lower_key(n.tax_id.as_deref()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let emails: Vec<String> = normalized_rows
        .iter()
        .filter_map(|(_, n, _)| optional_lower_key(n.email.as_deref()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut existing_tax_ids = HashSet::new();
    if !tax_ids.is_empty() {
        let j = serde_json::to_string(&tax_ids).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT tax_id FROM customers
             WHERE tenant_id = ?1 AND privacy_status = 'active'
               AND lower(trim(tax_id)) IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, j], |r| r.get::<_, Option<String>>(0))? {
            if let Some(key) = optional_lower_key(row?.as_deref()) {
                existing_tax_ids.insert(key);
            }
        }
    }

    let mut existing_emails = HashSet::new();
    if !emails.is_empty() {
        let j = serde_json::to_string(&emails).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT email FROM customers
             WHERE tenant_id = ?1 AND privacy_status = 'active'
               AND lower(trim(email)) IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, j], |r| r.get::<_, Option<String>>(0))? {
            if let Some(key) = optional_lower_key(row?.as_deref()) {
                existing_emails.insert(key);
            }
        }
    }

    let mut seen_tax_ids = HashSet::new();
    let mut seen_emails = HashSet::new();
    let mut rows = Vec::with_capacity(normalized_rows.len());
    for (row_number, normalized, mut issues) in normalized_rows {
        if let Some(tid) = optional_lower_key(normalized.tax_id.as_deref()) {
            if seen_tax_ids.contains(&tid) {
                issues.push(PartyImportIssue {
                    code: "duplicate_file_tax_id",
                    field: "taxId",
                });
            } else if existing_tax_ids.contains(&tid) {
                issues.push(PartyImportIssue {
                    code: "duplicate_existing_tax_id",
                    field: "taxId",
                });
            }
            seen_tax_ids.insert(tid);
        }
        if let Some(email) = optional_lower_key(normalized.email.as_deref()) {
            if seen_emails.contains(&email) {
                issues.push(PartyImportIssue {
                    code: "duplicate_file_email",
                    field: "email",
                });
            } else if existing_emails.contains(&email) {
                issues.push(PartyImportIssue {
                    code: "duplicate_existing_email",
                    field: "email",
                });
            }
            seen_emails.insert(email);
        }
        let status = classify_party_status(&issues);
        rows.push(CustomerImportPreviewRow {
            row_number,
            status,
            normalized,
            issues,
        });
    }

    let summary = PreviewSummary {
        total: rows.len(),
        ready: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Ready)
            .count(),
        duplicates: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Duplicate)
            .count(),
        invalid: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Invalid)
            .count(),
    };

    Ok(CustomerImportPreviewResult {
        data_mode: input.data_mode,
        preview_hash: hash_launch_customer_import(input),
        summary,
        rows,
    })
}

/// Undoes only the failed row, so the rest of the import still commits.
fn in_row_savepoint<T, E>(
    tx: &Transaction<'_>,
    insert_row: impl FnOnce() -> Result<T, E>,
) -> Result<Result<T, E>, DbError> {
    tx.execute_batch("SAVEPOINT launch_party_row")?;
    let result = insert_row();
    if result.is_err() {
        tx.execute_batch("ROLLBACK TO SAVEPOINT launch_party_row")?;
    }
    tx.execute_batch("RELEASE SAVEPOINT launch_party_row")?;
    Ok(result)
}

pub fn commit_launch_customer_import(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    actor: &LaunchImportActor<'_>,
    input: &CommitCustomerImportInput,
) -> Result<PartyImportReport, LaunchMigrationError> {
    assert_real_data_commit(input.preview.data_mode, input.confirmed_real_data)?;
    // Preview and inserts share one transaction, so a concurrent import cannot slip between them.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let preview = preview_launch_customer_import(&tx, actor.tenant_id, &input.preview)?;
    assert_preview_hash_matches(&preview.preview_hash, &input.preview_hash)?;

    let import_id = nanoid_21();
    let mut imported_rows = Vec::new();
    let mut failed_rows = Vec::new();
    let skipped_rows: Vec<PartyIssueRow> = preview
        .rows
        .iter()
        .filter(|r| r.status == PreviewRowStatus::Duplicate)
        .map(|r| PartyIssueRow {
            row_number: r.row_number,
            issues: r.issues.clone(),
        })
        .collect();

    for row in &preview.rows {
        if row.status != PreviewRowStatus::Ready {
            continue;
        }
        let create_input = CreateCustomerInput {
            name: row.normalized.name.clone(),
            email: row.normalized.email.clone(),
            phone: row.normalized.phone.clone(),
            address: row.normalized.address.clone(),
            city: row.normalized.city.clone(),
            state: row.normalized.state.clone(),
            postal_code: row.normalized.postal_code.clone(),
            country: row.normalized.country.clone(),
            tax_id: row.normalized.tax_id.clone(),
            identification_type_id: None,
            person_type_id: None,
            regime_type_id: None,
            client_type_id: None,
            commercial_activity_id: None,
            notes: row.normalized.notes.clone(),
            credit_limit: None,
            default_credit_term_days: None,
            price_tier: None,
            is_active: true,
        };
        let mut raw_sync = Map::new();
        raw_sync.insert("name".to_string(), json!(create_input.name));
        if let Some(ref v) = create_input.tax_id {
            raw_sync.insert("taxId".to_string(), json!(v));
        }
        if let Some(ref v) = create_input.email {
            raw_sync.insert("email".to_string(), json!(v));
        }
        if let Some(ref v) = create_input.phone {
            raw_sync.insert("phone".to_string(), json!(v));
        }
        if let Some(ref v) = create_input.address {
            raw_sync.insert("address".to_string(), json!(v));
        }
        if let Some(ref v) = create_input.city {
            raw_sync.insert("city".to_string(), json!(v));
        }
        if let Some(ref v) = create_input.state {
            raw_sync.insert("state".to_string(), json!(v));
        }
        if let Some(ref v) = create_input.postal_code {
            raw_sync.insert("postalCode".to_string(), json!(v));
        }
        if let Some(ref v) = create_input.country {
            raw_sync.insert("country".to_string(), json!(v));
        }
        if let Some(ref v) = create_input.notes {
            raw_sync.insert("notes".to_string(), json!(v));
        }
        raw_sync.insert("isActive".to_string(), json!(true));

        match in_row_savepoint(&tx, || {
            create_customer_in_tx(
                &tx,
                actor.tenant_id,
                &create_input,
                &Value::Object(raw_sync),
                CustomerSyncContext {
                    device_id: actor.device_id,
                    idempotency_key: actor.idempotency_key,
                    operation_id: actor.operation_id,
                },
            )
        })? {
            Ok(created) => {
                imported_rows.push(PartyImportedRow {
                    row_number: row.row_number,
                    record_id: created.id,
                    issues: Vec::new(),
                });
            }
            Err(_) => {
                failed_rows.push(PartyIssueRow {
                    row_number: row.row_number,
                    issues: vec![PartyImportIssue {
                        code: "import_failed",
                        field: "name",
                    }],
                });
            }
        }
    }

    let completed_at = now_iso_utc();
    let after_val = json!({
        "imported": imported_rows.len(),
        "skipped": skipped_rows.len(),
        "invalid": preview.summary.invalid,
        "failed": failed_rows.len(),
    });
    let meta_val = json!({
        "dataMode": "real",
        "sourceFormat": get_import_source_format(&input.preview.source_name),
        "previewHash": input.preview_hash,
        "totalRows": preview.summary.total,
    });

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: actor.tenant_id,
            actor_id: actor.user_id,
            action: "data_import.customers",
            resource_type: "data_import",
            resource_id: &import_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;

    Ok(PartyImportReport {
        data_mode: LaunchImportDataMode::Real,
        import_id,
        completed_at,
        summary: PartyImportReportSummary {
            total: preview.summary.total,
            imported: imported_rows.len(),
            skipped: skipped_rows.len(),
            invalid: preview.summary.invalid,
            failed: failed_rows.len(),
            warnings: 0,
        },
        imported_rows,
        skipped_rows,
        failed_rows,
    })
}

// ============================================================================
// 3. Providers Import (`previewProviders`, `importProviders`)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderImportRowValues {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contact_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub city_code: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderImportRowInput {
    pub row_number: i64,
    pub values: ProviderImportRowValues,
}

#[derive(Debug, Clone)]
pub struct PreviewProviderImportInput {
    pub data_mode: LaunchImportDataMode,
    pub source_name: String,
    pub rows: Vec<ProviderImportRowInput>,
}

#[derive(Debug, Clone)]
pub struct CommitProviderImportInput {
    pub preview: PreviewProviderImportInput,
    pub confirmed_real_data: bool,
    pub preview_hash: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedLaunchProvider {
    pub name: String,
    pub tax_id: Option<String>,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub contact_name: Option<String>,
    pub city_code: Option<String>,
    pub city_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderImportPreviewRow {
    pub row_number: i64,
    pub status: PreviewRowStatus,
    pub normalized: NormalizedLaunchProvider,
    pub issues: Vec<PartyImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderImportPreviewResult {
    pub data_mode: LaunchImportDataMode,
    pub preview_hash: String,
    pub summary: PreviewSummary,
    pub rows: Vec<ProviderImportPreviewRow>,
}

pub fn hash_launch_provider_import(input: &PreviewProviderImportInput) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Payload<'a> {
        data_mode: LaunchImportDataMode,
        entity: &'static str,
        source_name: &'a str,
        rows: &'a [ProviderImportRowInput],
    }
    sha256_json_hex(&Payload {
        data_mode: input.data_mode,
        entity: "providers",
        source_name: &input.source_name,
        rows: &input.rows,
    })
}

fn normalize_provider_row(
    row: &ProviderImportRowInput,
) -> (NormalizedLaunchProvider, Vec<PartyImportIssue>) {
    let normalized = NormalizedLaunchProvider {
        name: row
            .values
            .name
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string(),
        tax_id: optional_text(row.values.tax_id.as_deref()),
        email: optional_lower_key(row.values.email.as_deref()),
        phone: optional_text(row.values.phone.as_deref()),
        address: optional_text(row.values.address.as_deref()),
        contact_name: optional_text(row.values.contact_name.as_deref()),
        city_code: optional_text(row.values.city_code.as_deref()),
        city_id: None,
    };
    let mut issues = Vec::new();
    if normalized.name.is_empty() {
        issues.push(PartyImportIssue {
            code: "required",
            field: "name",
        });
    }
    add_party_length_issue(&mut issues, "name", Some(&normalized.name), 255);
    add_party_length_issue(&mut issues, "taxId", normalized.tax_id.as_deref(), 100);
    add_party_length_issue(&mut issues, "email", normalized.email.as_deref(), 254);
    add_party_length_issue(&mut issues, "phone", normalized.phone.as_deref(), 100);
    add_party_length_issue(&mut issues, "address", normalized.address.as_deref(), 500);
    add_party_length_issue(
        &mut issues,
        "contactName",
        normalized.contact_name.as_deref(),
        255,
    );
    add_party_length_issue(
        &mut issues,
        "cityCode",
        normalized.city_code.as_deref(),
        100,
    );
    if let Some(ref email) = normalized.email
        && !is_valid_zod_email(email)
    {
        issues.push(PartyImportIssue {
            code: "invalid_email",
            field: "email",
        });
    }
    (normalized, issues)
}

pub fn preview_launch_provider_import(
    conn: &Connection,
    tenant_id: &str,
    input: &PreviewProviderImportInput,
) -> Result<ProviderImportPreviewResult, LaunchMigrationError> {
    let normalized_rows: Vec<(i64, NormalizedLaunchProvider, Vec<PartyImportIssue>)> = input
        .rows
        .iter()
        .map(|row| {
            let (norm, issues) = normalize_provider_row(row);
            (row.row_number, norm, issues)
        })
        .collect();

    let names: Vec<String> = normalized_rows
        .iter()
        .filter_map(|(_, n, _)| optional_lower_key(Some(&n.name)))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let tax_ids: Vec<String> = normalized_rows
        .iter()
        .filter_map(|(_, n, _)| optional_lower_key(n.tax_id.as_deref()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let emails: Vec<String> = normalized_rows
        .iter()
        .filter_map(|(_, n, _)| optional_lower_key(n.email.as_deref()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let city_codes: Vec<String> = normalized_rows
        .iter()
        .filter_map(|(_, n, _)| optional_lower_key(n.city_code.as_deref()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut existing_names = HashSet::new();
    if !names.is_empty() {
        let j = serde_json::to_string(&names).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT name FROM providers
             WHERE tenant_id = ?1
               AND lower(trim(name)) IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, j], |r| r.get::<_, String>(0))? {
            existing_names.insert(normalized_lower_key(&row?));
        }
    }

    let mut existing_tax_ids = HashSet::new();
    if !tax_ids.is_empty() {
        let j = serde_json::to_string(&tax_ids).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT tax_id FROM providers
             WHERE tenant_id = ?1
               AND lower(trim(tax_id)) IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, j], |r| r.get::<_, Option<String>>(0))? {
            if let Some(key) = optional_lower_key(row?.as_deref()) {
                existing_tax_ids.insert(key);
            }
        }
    }

    let mut existing_emails = HashSet::new();
    if !emails.is_empty() {
        let j = serde_json::to_string(&emails).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT email FROM providers
             WHERE tenant_id = ?1
               AND lower(trim(email)) IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, j], |r| r.get::<_, Option<String>>(0))? {
            if let Some(key) = optional_lower_key(row?.as_deref()) {
                existing_emails.insert(key);
            }
        }
    }

    let mut city_ids_by_code = HashMap::new();
    if !city_codes.is_empty() {
        let j = serde_json::to_string(&city_codes).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT id, code FROM cities
             WHERE tenant_id = ?1 AND is_active = 1
               AND lower(trim(code)) IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, j], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })? {
            let (id, code) = row?;
            city_ids_by_code.insert(normalized_lower_key(&code), id);
        }
    }

    let mut seen_names = HashSet::new();
    let mut seen_tax_ids = HashSet::new();
    let mut seen_emails = HashSet::new();
    let mut rows = Vec::with_capacity(normalized_rows.len());

    for (row_number, mut normalized, mut issues) in normalized_rows {
        if let Some(name_key) = optional_lower_key(Some(&normalized.name)) {
            if seen_names.contains(&name_key) {
                issues.push(PartyImportIssue {
                    code: "duplicate_file_name",
                    field: "name",
                });
            } else if existing_names.contains(&name_key) {
                issues.push(PartyImportIssue {
                    code: "duplicate_existing_name",
                    field: "name",
                });
            }
            seen_names.insert(name_key);
        }
        if let Some(tid) = optional_lower_key(normalized.tax_id.as_deref()) {
            if seen_tax_ids.contains(&tid) {
                issues.push(PartyImportIssue {
                    code: "duplicate_file_tax_id",
                    field: "taxId",
                });
            } else if existing_tax_ids.contains(&tid) {
                issues.push(PartyImportIssue {
                    code: "duplicate_existing_tax_id",
                    field: "taxId",
                });
            }
            seen_tax_ids.insert(tid);
        }
        if let Some(email) = optional_lower_key(normalized.email.as_deref()) {
            if seen_emails.contains(&email) {
                issues.push(PartyImportIssue {
                    code: "duplicate_file_email",
                    field: "email",
                });
            } else if existing_emails.contains(&email) {
                issues.push(PartyImportIssue {
                    code: "duplicate_existing_email",
                    field: "email",
                });
            }
            seen_emails.insert(email);
        }
        if let Some(cc) = optional_lower_key(normalized.city_code.as_deref()) {
            match city_ids_by_code.get(&cc) {
                Some(cid) => normalized.city_id = Some(cid.clone()),
                None => issues.push(PartyImportIssue {
                    code: "city_not_found",
                    field: "cityCode",
                }),
            }
        }
        let status = classify_party_status(&issues);
        rows.push(ProviderImportPreviewRow {
            row_number,
            status,
            normalized,
            issues,
        });
    }

    let summary = PreviewSummary {
        total: rows.len(),
        ready: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Ready)
            .count(),
        duplicates: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Duplicate)
            .count(),
        invalid: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Invalid)
            .count(),
    };

    Ok(ProviderImportPreviewResult {
        data_mode: input.data_mode,
        preview_hash: hash_launch_provider_import(input),
        summary,
        rows,
    })
}

pub fn commit_launch_provider_import(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    actor: &LaunchImportActor<'_>,
    input: &CommitProviderImportInput,
) -> Result<PartyImportReport, LaunchMigrationError> {
    assert_real_data_commit(input.preview.data_mode, input.confirmed_real_data)?;
    // Preview and inserts share one transaction, so a concurrent import cannot slip between them.
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let preview = preview_launch_provider_import(&tx, actor.tenant_id, &input.preview)?;
    assert_preview_hash_matches(&preview.preview_hash, &input.preview_hash)?;

    let import_id = nanoid_21();
    let mut imported_rows = Vec::new();
    let mut failed_rows = Vec::new();
    let mut skipped_rows: Vec<PartyIssueRow> = preview
        .rows
        .iter()
        .filter(|r| r.status == PreviewRowStatus::Duplicate)
        .map(|r| PartyIssueRow {
            row_number: r.row_number,
            issues: r.issues.clone(),
        })
        .collect();

    for row in &preview.rows {
        if row.status != PreviewRowStatus::Ready {
            continue;
        }
        let args = CreateProviderArgs {
            tenant_id: actor.tenant_id,
            device_id: actor.device_id,
            operation_id: actor.operation_id,
            idempotency_key: actor.idempotency_key,
            name: &row.normalized.name,
            tax_id: row.normalized.tax_id.as_deref(),
            phone: row.normalized.phone.as_deref(),
            email: row.normalized.email.as_deref(),
            address: row.normalized.address.as_deref(),
            city_id: row.normalized.city_id.as_deref(),
            contact_name: row.normalized.contact_name.as_deref(),
            is_active: true,
        };
        match in_row_savepoint(&tx, || create_provider_in_tx(&tx, &args))? {
            Ok(created) => {
                imported_rows.push(PartyImportedRow {
                    row_number: row.row_number,
                    record_id: created.id,
                    issues: Vec::new(),
                });
            }
            Err(ProviderWriteError::Db(DbError::Sqlite(ref err)))
                if is_sqlite_unique_violation(err) =>
            {
                skipped_rows.push(PartyIssueRow {
                    row_number: row.row_number,
                    issues: vec![PartyImportIssue {
                        code: "concurrent_duplicate",
                        field: "name",
                    }],
                });
            }
            Err(_) => {
                failed_rows.push(PartyIssueRow {
                    row_number: row.row_number,
                    issues: vec![PartyImportIssue {
                        code: "import_failed",
                        field: "name",
                    }],
                });
            }
        }
    }

    let completed_at = now_iso_utc();
    let after_val = json!({
        "imported": imported_rows.len(),
        "skipped": skipped_rows.len(),
        "invalid": preview.summary.invalid,
        "failed": failed_rows.len(),
    });
    let meta_val = json!({
        "dataMode": "real",
        "sourceFormat": get_import_source_format(&input.preview.source_name),
        "previewHash": input.preview_hash,
        "totalRows": preview.summary.total,
    });

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: actor.tenant_id,
            actor_id: actor.user_id,
            action: "data_import.providers",
            resource_type: "data_import",
            resource_id: &import_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;

    Ok(PartyImportReport {
        data_mode: LaunchImportDataMode::Real,
        import_id,
        completed_at,
        summary: PartyImportReportSummary {
            total: preview.summary.total,
            imported: imported_rows.len(),
            skipped: skipped_rows.len(),
            invalid: preview.summary.invalid,
            failed: failed_rows.len(),
            warnings: 0,
        },
        imported_rows,
        skipped_rows,
        failed_rows,
    })
}

// ============================================================================
// 4. Customer Opening Balances (`previewCustomerBalances`, `importCustomerBalances`)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerBalanceImportRowValues {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opening_balance: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerBalanceImportRowInput {
    pub row_number: i64,
    pub values: CustomerBalanceImportRowValues,
}

#[derive(Debug, Clone)]
pub struct PreviewCustomerBalanceImportInput {
    pub data_mode: LaunchImportDataMode,
    pub source_name: String,
    pub decimal_format: ImportDecimalFormat,
    pub rows: Vec<CustomerBalanceImportRowInput>,
}

#[derive(Debug, Clone)]
pub struct CommitCustomerBalanceImportInput {
    pub preview: PreviewCustomerBalanceImportInput,
    pub confirmed_real_data: bool,
    pub preview_hash: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerBalanceImportIssue {
    pub code: &'static str,
    pub field: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedLaunchCustomerBalance {
    pub customer_id: Option<String>,
    pub customer_name: Option<String>,
    pub tax_id: Option<String>,
    pub email: Option<String>,
    pub opening_balance: f64,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerBalanceImportPreviewRow {
    pub row_number: i64,
    pub status: PreviewRowStatus,
    pub normalized: NormalizedLaunchCustomerBalance,
    pub issues: Vec<CustomerBalanceImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerBalancePreviewResult {
    pub data_mode: LaunchImportDataMode,
    pub preview_hash: String,
    pub summary: PreviewSummary,
    pub rows: Vec<CustomerBalanceImportPreviewRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerBalanceImportedRow {
    pub adjustment_id: String,
    pub amount: f64,
    pub customer_id: String,
    pub row_number: i64,
    pub issues: Vec<CustomerBalanceImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerBalanceIssueRow {
    pub row_number: i64,
    pub issues: Vec<CustomerBalanceImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerBalanceImportReport {
    pub data_mode: LaunchImportDataMode,
    pub import_id: String,
    pub completed_at: String,
    pub summary: PartyImportReportSummary,
    pub imported_rows: Vec<CustomerBalanceImportedRow>,
    pub skipped_rows: Vec<CustomerBalanceIssueRow>,
    pub failed_rows: Vec<CustomerBalanceIssueRow>,
}

fn is_balance_duplicate_issue(code: &str) -> bool {
    matches!(
        code,
        "duplicate_file_customer" | "duplicate_existing_balance"
    )
}

pub fn hash_launch_customer_balance_import(input: &PreviewCustomerBalanceImportInput) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Payload<'a> {
        data_mode: LaunchImportDataMode,
        source_name: &'a str,
        decimal_format: ImportDecimalFormat,
        rows: &'a [CustomerBalanceImportRowInput],
    }
    sha256_json_hex(&Payload {
        data_mode: input.data_mode,
        source_name: &input.source_name,
        decimal_format: input.decimal_format,
        rows: &input.rows,
    })
}

fn normalize_customer_balance_row(
    row: &CustomerBalanceImportRowInput,
    decimal_format: ImportDecimalFormat,
) -> (
    NormalizedLaunchCustomerBalance,
    Vec<CustomerBalanceImportIssue>,
) {
    let tax_id = optional_text(row.values.tax_id.as_deref());
    let email = optional_lower_key(row.values.email.as_deref());
    let note = optional_text(row.values.note.as_deref());
    let parsed_balance = parse_import_number(row.values.opening_balance.as_deref(), decimal_format);
    let mut issues = Vec::new();

    if tax_id.is_none() && email.is_none() {
        issues.push(CustomerBalanceImportIssue {
            code: "identity_required",
            field: "taxId",
        });
    }
    if let Some(ref tid) = tax_id
        && js_string_len(tid) > 100
    {
        issues.push(CustomerBalanceImportIssue {
            code: "too_long",
            field: "taxId",
        });
    }
    if let Some(ref em) = email
        && js_string_len(em) > 254
    {
        issues.push(CustomerBalanceImportIssue {
            code: "too_long",
            field: "email",
        });
    }
    if let Some(ref n) = note
        && js_string_len(n) > 300
    {
        issues.push(CustomerBalanceImportIssue {
            code: "too_long",
            field: "note",
        });
    }
    if let Some(ref em) = email
        && !is_valid_zod_email(em)
    {
        issues.push(CustomerBalanceImportIssue {
            code: "invalid_email",
            field: "email",
        });
    }

    match parsed_balance {
        None => issues.push(CustomerBalanceImportIssue {
            code: "invalid_number",
            field: "openingBalance",
        }),
        Some(v) if v <= 0.0 => issues.push(CustomerBalanceImportIssue {
            code: "balance_must_be_positive",
            field: "openingBalance",
        }),
        Some(v) if v > MAX_OPENING_BALANCE => issues.push(CustomerBalanceImportIssue {
            code: "out_of_range",
            field: "openingBalance",
        }),
        Some(_) => {}
    }

    (
        NormalizedLaunchCustomerBalance {
            customer_id: None,
            customer_name: None,
            tax_id,
            email,
            opening_balance: parsed_balance.map(round_money).unwrap_or(0.0),
            note,
        },
        issues,
    )
}

#[derive(Debug, Clone)]
struct CustomerCandidate {
    id: String,
    name: String,
    tax_id: Option<String>,
    email: Option<String>,
}

struct CustomerResolutionState {
    by_tax_id: HashMap<String, Vec<CustomerCandidate>>,
    by_email: HashMap<String, Vec<CustomerCandidate>>,
    existing_ledger_customer_ids: HashSet<String>,
}

fn load_customer_resolution_state(
    conn: &Connection,
    tenant_id: &str,
    rows: &[NormalizedLaunchCustomerBalance],
) -> Result<CustomerResolutionState, DbError> {
    let tax_ids: Vec<String> = rows
        .iter()
        .filter_map(|r| optional_lower_key(r.tax_id.as_deref()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let emails: Vec<String> = rows
        .iter()
        .filter_map(|r| optional_lower_key(r.email.as_deref()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut tax_rows = Vec::new();
    if !tax_ids.is_empty() {
        let j = serde_json::to_string(&tax_ids).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT id, name, tax_id, email FROM customers
             WHERE tenant_id = ?1 AND is_active = 1 AND privacy_status = 'active'
               AND lower(trim(tax_id)) IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, j], |r| {
            Ok(CustomerCandidate {
                id: r.get(0)?,
                name: r.get(1)?,
                tax_id: r.get(2)?,
                email: r.get(3)?,
            })
        })? {
            tax_rows.push(row?);
        }
    }

    let mut email_rows = Vec::new();
    if !emails.is_empty() {
        let j = serde_json::to_string(&emails).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT id, name, tax_id, email FROM customers
             WHERE tenant_id = ?1 AND is_active = 1 AND privacy_status = 'active'
               AND lower(trim(email)) IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, j], |r| {
            Ok(CustomerCandidate {
                id: r.get(0)?,
                name: r.get(1)?,
                tax_id: r.get(2)?,
                email: r.get(3)?,
            })
        })? {
            email_rows.push(row?);
        }
    }

    let mut all_ids = HashSet::new();
    let mut by_tax_id: HashMap<String, Vec<CustomerCandidate>> = HashMap::new();
    for c in &tax_rows {
        all_ids.insert(c.id.clone());
        if let Some(key) = optional_lower_key(c.tax_id.as_deref()) {
            by_tax_id.entry(key).or_default().push(c.clone());
        }
    }
    let mut by_email: HashMap<String, Vec<CustomerCandidate>> = HashMap::new();
    for c in &email_rows {
        all_ids.insert(c.id.clone());
        if let Some(key) = optional_lower_key(c.email.as_deref()) {
            by_email.entry(key).or_default().push(c.clone());
        }
    }

    let mut existing_ledger_customer_ids = HashSet::new();
    if !all_ids.is_empty() {
        let id_vec: Vec<String> = all_ids.into_iter().collect();
        let j = serde_json::to_string(&id_vec).unwrap_or_else(|_| "[]".into());
        let mut stmt = conn.prepare(
            "SELECT DISTINCT customer_id FROM customer_ledger_entries
             WHERE tenant_id = ?1
               AND customer_id IN (SELECT value FROM json_each(?2))",
        )?;
        for row in stmt.query_map(params![tenant_id, j], |r| r.get::<_, String>(0))? {
            existing_ledger_customer_ids.insert(row?);
        }
    }

    Ok(CustomerResolutionState {
        by_tax_id,
        by_email,
        existing_ledger_customer_ids,
    })
}

fn resolve_customer_candidate<'a>(
    row: &NormalizedLaunchCustomerBalance,
    state: &'a CustomerResolutionState,
) -> (
    Option<&'a CustomerCandidate>,
    Option<CustomerBalanceImportIssue>,
) {
    let tax_matches: &[CustomerCandidate] = optional_lower_key(row.tax_id.as_deref())
        .and_then(|k| state.by_tax_id.get(&k))
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let email_matches: &[CustomerCandidate] = optional_lower_key(row.email.as_deref())
        .and_then(|k| state.by_email.get(&k))
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if tax_matches.len() > 1 || email_matches.len() > 1 {
        return (
            None,
            Some(CustomerBalanceImportIssue {
                code: "ambiguous_customer",
                field: if tax_matches.len() > 1 {
                    "taxId"
                } else {
                    "email"
                },
            }),
        );
    }
    if tax_matches.len() == 1
        && email_matches.len() == 1
        && tax_matches[0].id != email_matches[0].id
    {
        return (
            None,
            Some(CustomerBalanceImportIssue {
                code: "identifier_conflict",
                field: "email",
            }),
        );
    }
    match tax_matches.first().or_else(|| email_matches.first()) {
        Some(candidate) => (Some(candidate), None),
        None => (
            None,
            Some(CustomerBalanceImportIssue {
                code: "customer_not_found",
                field: if row.tax_id.is_some() {
                    "taxId"
                } else {
                    "email"
                },
            }),
        ),
    }
}

pub fn preview_launch_customer_balance_import(
    conn: &Connection,
    tenant_id: &str,
    input: &PreviewCustomerBalanceImportInput,
) -> Result<CustomerBalancePreviewResult, LaunchMigrationError> {
    let normalized_rows: Vec<(
        i64,
        NormalizedLaunchCustomerBalance,
        Vec<CustomerBalanceImportIssue>,
    )> = input
        .rows
        .iter()
        .map(|row| {
            let (norm, issues) = normalize_customer_balance_row(row, input.decimal_format);
            (row.row_number, norm, issues)
        })
        .collect();

    let norm_vec: Vec<NormalizedLaunchCustomerBalance> =
        normalized_rows.iter().map(|(_, n, _)| n.clone()).collect();
    let state = load_customer_resolution_state(conn, tenant_id, &norm_vec)?;

    let mut seen_customer_ids = HashSet::new();
    let mut rows = Vec::with_capacity(normalized_rows.len());

    for (row_number, mut normalized, mut issues) in normalized_rows {
        let (candidate, res_issue) = if normalized.tax_id.is_some() || normalized.email.is_some() {
            resolve_customer_candidate(&normalized, &state)
        } else {
            (None, None)
        };
        if let Some(issue) = res_issue {
            issues.push(issue);
        }
        if let Some(c) = candidate {
            normalized.customer_id = Some(c.id.clone());
            normalized.customer_name = Some(c.name.clone());
            if seen_customer_ids.contains(&c.id) {
                issues.push(CustomerBalanceImportIssue {
                    code: "duplicate_file_customer",
                    field: if normalized.tax_id.is_some() {
                        "taxId"
                    } else {
                        "email"
                    },
                });
            } else if state.existing_ledger_customer_ids.contains(&c.id) {
                issues.push(CustomerBalanceImportIssue {
                    code: "duplicate_existing_balance",
                    field: "openingBalance",
                });
            }
            seen_customer_ids.insert(c.id.clone());
        }

        let has_invalid = issues.iter().any(|i| !is_balance_duplicate_issue(i.code));
        let status = if has_invalid {
            PreviewRowStatus::Invalid
        } else if !issues.is_empty() {
            PreviewRowStatus::Duplicate
        } else {
            PreviewRowStatus::Ready
        };
        rows.push(CustomerBalanceImportPreviewRow {
            row_number,
            status,
            normalized,
            issues,
        });
    }

    let summary = PreviewSummary {
        total: rows.len(),
        ready: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Ready)
            .count(),
        duplicates: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Duplicate)
            .count(),
        invalid: rows
            .iter()
            .filter(|r| r.status == PreviewRowStatus::Invalid)
            .count(),
    };

    Ok(CustomerBalancePreviewResult {
        data_mode: input.data_mode,
        preview_hash: hash_launch_customer_balance_import(input),
        summary,
        rows,
    })
}

enum OpeningBalanceInsertResult {
    Created(String),
    Existing,
}

fn import_opening_customer_balance_tx(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    customer_id: &str,
    amount_raw: f64,
    note: &str,
) -> Result<OpeningBalanceInsertResult, DbError> {
    let amount = round_money(amount_raw);
    if !amount.is_finite() || amount <= 0.0 {
        return Err(DbError::Sqlite(rusqlite::Error::InvalidParameterName(
            "Opening customer balance must be a positive finite amount".to_string(),
        )));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let customer_exists: Option<String> = tx
        .query_row(
            "SELECT id FROM customers
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 AND privacy_status = 'active'
             LIMIT 1",
            params![customer_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if customer_exists.is_none() {
        return Err(DbError::Sqlite(rusqlite::Error::QueryReturnedNoRows));
    }

    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM customer_ledger_entries
             WHERE tenant_id = ?1 AND customer_id = ?2
             LIMIT 1",
            params![tenant_id, customer_id],
            |r| r.get(0),
        )
        .optional()?;
    if existing.is_some() {
        tx.commit()?;
        return Ok(OpeningBalanceInsertResult::Existing);
    }

    let id = nanoid_21();
    tx.execute(
        "INSERT INTO customer_ledger_entries (
            id, tenant_id, customer_id, kind, amount, note, created_by
         ) VALUES (?1, ?2, ?3, 'adjustment', ?4, ?5, ?6)",
        params![id, tenant_id, customer_id, amount, note, actor_id],
    )?;
    tx.commit()?;
    Ok(OpeningBalanceInsertResult::Created(id))
}

pub fn commit_launch_customer_balance_import(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    actor: &LaunchImportActor<'_>,
    input: &CommitCustomerBalanceImportInput,
) -> Result<CustomerBalanceImportReport, LaunchMigrationError> {
    assert_real_data_commit(input.preview.data_mode, input.confirmed_real_data)?;
    let preview = preview_launch_customer_balance_import(conn, actor.tenant_id, &input.preview)?;
    assert_preview_hash_matches(&preview.preview_hash, &input.preview_hash)?;

    let import_id = nanoid_21();
    let mut imported_rows = Vec::new();
    let mut failed_rows = Vec::new();
    let mut skipped_rows: Vec<CustomerBalanceIssueRow> = preview
        .rows
        .iter()
        .filter(|r| r.status == PreviewRowStatus::Duplicate)
        .map(|r| CustomerBalanceIssueRow {
            row_number: r.row_number,
            issues: r.issues.clone(),
        })
        .collect();

    for row in &preview.rows {
        if row.status != PreviewRowStatus::Ready {
            continue;
        }
        let Some(ref customer_id) = row.normalized.customer_id else {
            continue;
        };
        let note = match row.normalized.note.as_deref() {
            Some(n) => format!("Opening balance import {import_id} — {n}"),
            None => format!("Opening balance import {import_id}"),
        };
        match import_opening_customer_balance_tx(
            conn,
            actor.tenant_id,
            actor.user_id,
            customer_id,
            row.normalized.opening_balance,
            &note,
        ) {
            Ok(OpeningBalanceInsertResult::Existing) => {
                skipped_rows.push(CustomerBalanceIssueRow {
                    row_number: row.row_number,
                    issues: vec![CustomerBalanceImportIssue {
                        code: "duplicate_existing_balance",
                        field: "openingBalance",
                    }],
                });
            }
            Ok(OpeningBalanceInsertResult::Created(adjustment_id)) => {
                imported_rows.push(CustomerBalanceImportedRow {
                    adjustment_id,
                    amount: row.normalized.opening_balance,
                    customer_id: customer_id.clone(),
                    row_number: row.row_number,
                    issues: Vec::new(),
                });
            }
            Err(_) => {
                failed_rows.push(CustomerBalanceIssueRow {
                    row_number: row.row_number,
                    issues: vec![CustomerBalanceImportIssue {
                        code: "import_failed",
                        field: "openingBalance",
                    }],
                });
            }
        }
    }

    let completed_at = now_iso_utc();
    let after_val = json!({
        "imported": imported_rows.len(),
        "skipped": skipped_rows.len(),
        "invalid": preview.summary.invalid,
        "failed": failed_rows.len(),
    });
    let meta_val = json!({
        "dataMode": "real",
        "sourceFormat": get_import_source_format(&input.preview.source_name),
        "previewHash": input.preview_hash,
        "totalRows": preview.summary.total,
    });

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: actor.tenant_id,
            actor_id: actor.user_id,
            action: "data_import.customer_balances",
            resource_type: "data_import",
            resource_id: &import_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;

    Ok(CustomerBalanceImportReport {
        data_mode: LaunchImportDataMode::Real,
        import_id,
        completed_at,
        summary: PartyImportReportSummary {
            total: preview.summary.total,
            imported: imported_rows.len(),
            skipped: skipped_rows.len(),
            invalid: preview.summary.invalid,
            failed: failed_rows.len(),
            warnings: 0,
        },
        imported_rows,
        skipped_rows,
        failed_rows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_dot_comma_currency_and_auto_numbers() {
        assert_eq!(
            parse_import_number(Some("1,234.56"), ImportDecimalFormat::Dot),
            Some(1234.56)
        );
        assert_eq!(
            parse_import_number(Some("$ 1.234,56"), ImportDecimalFormat::Comma),
            Some(1234.56)
        );
        assert_eq!(
            parse_import_number(Some("1,234,567.89"), ImportDecimalFormat::Dot),
            Some(1_234_567.89)
        );
        assert_eq!(
            parse_import_number(Some("1.234.567,89"), ImportDecimalFormat::Comma),
            Some(1_234_567.89)
        );
        assert_eq!(
            parse_import_number(Some("1.234,56"), ImportDecimalFormat::Auto),
            Some(1234.56)
        );
        assert_eq!(
            parse_import_number(Some("2.500"), ImportDecimalFormat::Auto),
            Some(2500.0)
        );
        assert_eq!(
            parse_import_number(Some("1234.567"), ImportDecimalFormat::Auto),
            Some(1234.567)
        );
        assert_eq!(
            parse_import_number(Some("2,5"), ImportDecimalFormat::Auto),
            Some(2.5)
        );
        assert_eq!(
            parse_import_number(Some("1 234,56"), ImportDecimalFormat::Auto),
            Some(1234.56)
        );
        assert_eq!(
            parse_import_number(None, ImportDecimalFormat::Auto),
            Some(0.0)
        );
        assert_eq!(
            parse_import_number(Some(""), ImportDecimalFormat::Auto),
            Some(0.0)
        );

        for invalid in [
            "not-a-number",
            "abc12",
            "=1+1",
            "1$2",
            "1,2,3",
            "1 2",
            "1\n2",
        ] {
            assert_eq!(
                parse_import_number(Some(invalid), ImportDecimalFormat::Auto),
                None,
                "expected None for {invalid:?}"
            );
        }
        assert_eq!(
            parse_import_number(Some("1,23.45"), ImportDecimalFormat::Dot),
            None
        );
    }

    #[test]
    fn validates_zod_emails_and_source_formats() {
        assert!(is_valid_zod_email("user@example.com"));
        assert!(is_valid_zod_email("user.name+tag@sub.example.co"));
        assert!(!is_valid_zod_email("broken"));
        assert!(!is_valid_zod_email("broken-email"));
        assert!(!is_valid_zod_email(".leading@example.com"));
        assert!(!is_valid_zod_email("double..dot@example.com"));
        assert!(!is_valid_zod_email("user@localhost"));

        assert_eq!(get_import_source_format("Merchant Name.XLSX"), "xlsx");
        assert_eq!(get_import_source_format("pasted-cells.TSV"), "tsv");
        assert_eq!(get_import_source_format("rows.csv"), "csv");
        assert_eq!(get_import_source_format("unknown.txt"), "unknown");
    }
}
