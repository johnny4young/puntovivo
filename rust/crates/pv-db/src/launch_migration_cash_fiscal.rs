//! Opening-cash register templates and multi-country fiscal issuer-profile
//! launch imports mirroring
//! `packages/server/src/application/launch-migration/{opening-cash,fiscal-profiles}.ts`.

use std::collections::{HashMap, HashSet};

use chrono::DateTime;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, normalize_js_json, write_audit_log_in_tx};
use crate::companies::read_tenant_settings_json;
use crate::fiscal_numbering::{
    CreateNumberingRangeArgs, FiscalNumberingError, create_numbering_range_tx,
    to_colombian_day_boundary, within_max_validity,
};
use crate::fiscal_settings::{
    RfcValidation, RutValidation, find_cl_comuna, find_cl_giro_comercial, find_mx_regimen_fiscal,
    merge_co_settings_blob, merge_country_branch, read_cl_fiscal_settings, read_co_fiscal_settings,
    read_mx_fiscal_settings, validate_nit, validate_rfc, validate_rut,
};
use crate::launch_migration::{
    ImportDecimalFormat, LaunchImportActor, LaunchImportDataMode, LaunchMigrationError,
    PartyImportReportSummary, PreviewRowStatus, PreviewSummary, assert_preview_hash_matches,
    get_import_source_format, optional_text, parse_import_number, sha256_json_hex,
    strip_diacritics,
};
use crate::money::round_money;
use crate::{DbError, js_string_len, nanoid_21, now_iso_utc};

const MAX_OPENING_FLOAT: f64 = 999_999_999_999.99;
const MONEY_EPSILON: f64 = 0.001;

// ============================================================================
// 5. Opening Cash (`previewOpeningCash`, `importOpeningCash`)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningCashImportRowValues {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub register_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opening_float: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub denominations: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningCashImportRowInput {
    pub row_number: i64,
    pub values: OpeningCashImportRowValues,
}

#[derive(Debug, Clone)]
pub struct PreviewOpeningCashImportInput {
    pub data_mode: LaunchImportDataMode,
    pub source_name: String,
    pub decimal_format: ImportDecimalFormat,
    pub rows: Vec<OpeningCashImportRowInput>,
}

#[derive(Debug, Clone)]
pub struct CommitOpeningCashImportInput {
    pub preview: PreviewOpeningCashImportInput,
    pub confirmed_real_data: bool,
    pub preview_hash: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LaunchOpeningCashDenomination {
    pub value: f64,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningCashImportIssue {
    pub code: &'static str,
    pub field: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedLaunchOpeningCash {
    pub site_id: Option<String>,
    pub site_name: String,
    pub register_name: String,
    pub opening_float: f64,
    pub denominations: Vec<LaunchOpeningCashDenomination>,
    pub operation: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningCashImportPreviewRow {
    pub row_number: i64,
    pub status: PreviewRowStatus,
    pub normalized: NormalizedLaunchOpeningCash,
    pub issues: Vec<OpeningCashImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningCashPreviewResult {
    pub data_mode: LaunchImportDataMode,
    pub preview_hash: String,
    pub summary: PreviewSummary,
    pub rows: Vec<OpeningCashImportPreviewRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningCashImportedRow {
    pub row_number: i64,
    pub template_id: String,
    pub issues: Vec<OpeningCashImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningCashIssueRow {
    pub row_number: i64,
    pub issues: Vec<OpeningCashImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OpeningCashImportReport {
    pub data_mode: LaunchImportDataMode,
    pub import_id: String,
    pub completed_at: String,
    pub summary: PartyImportReportSummary,
    pub imported_rows: Vec<OpeningCashImportedRow>,
    pub skipped_rows: Vec<OpeningCashIssueRow>,
    pub invalid_rows: Vec<OpeningCashIssueRow>,
    pub failed_rows: Vec<OpeningCashIssueRow>,
}

fn is_opening_cash_duplicate_issue(code: &str) -> bool {
    matches!(
        code,
        "duplicate_file_register" | "duplicate_existing_register"
    )
}

fn nfkc_lower_key(value: &str) -> String {
    value.trim().nfkc().collect::<String>().to_lowercase()
}

fn register_key(site_id: &str, register_name: &str) -> String {
    format!("{site_id}\u{0000}{}", nfkc_lower_key(register_name))
}

fn denomination_total(denominations: &[LaunchOpeningCashDenomination]) -> f64 {
    denominations.iter().fold(0.0, |total, denom| {
        round_money(total + round_money(denom.value * denom.count as f64))
    })
}

fn denominations_equal(
    left: &[LaunchOpeningCashDenomination],
    right: &[LaunchOpeningCashDenomination],
) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let normalize = |items: &[LaunchOpeningCashDenomination]| {
        let mut v: Vec<(f64, i64)> = items
            .iter()
            .map(|d| (round_money(d.value), d.count))
            .collect();
        v.sort_by(|a, b| b.0.total_cmp(&a.0));
        v
    };
    normalize(left) == normalize(right)
}

fn serialize_denominations(denominations: &[LaunchOpeningCashDenomination]) -> String {
    let val = serde_json::to_value(denominations).unwrap_or_else(|_| Value::Array(Vec::new()));
    let norm = normalize_js_json(&val);
    serde_json::to_string(&norm).unwrap_or_else(|_| "[]".to_string())
}

fn parse_denominations(
    value: Option<&str>,
    decimal_format: ImportDecimalFormat,
) -> Option<Vec<LaunchOpeningCashDenomination>> {
    let Some(raw) = optional_text(value) else {
        return Some(Vec::new());
    };
    let segments: Vec<&str> = raw
        .split([';', '|'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        return None;
    }

    let mut denominations = Vec::with_capacity(segments.len());
    let mut seen_values = HashSet::new();

    for segment in segments {
        let sep_idx = segment.rfind([':', 'x', 'X', '*'])?;
        let left = segment[..sep_idx].trim();
        let right = segment[sep_idx + 1..].trim();
        if left.is_empty() || right.is_empty() || !right.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let parsed_value = parse_import_number(Some(left), decimal_format)?;
        let count: i64 = right.parse().ok()?;
        let rounded = round_money(parsed_value);
        if parsed_value <= 0.0
            || parsed_value > MAX_OPENING_FLOAT
            || count <= 0
            || (parsed_value - rounded).abs() >= MONEY_EPSILON
        {
            return None;
        }
        let value_key = (rounded * 100.0).round() as i64;
        if !seen_values.insert(value_key) {
            return None;
        }
        denominations.push(LaunchOpeningCashDenomination {
            value: rounded,
            count,
        });
    }

    denominations.sort_by(|a, b| b.value.total_cmp(&a.value));
    Some(denominations)
}

pub fn hash_launch_opening_cash_import(input: &PreviewOpeningCashImportInput) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Payload<'a> {
        data_mode: LaunchImportDataMode,
        source_name: &'a str,
        decimal_format: ImportDecimalFormat,
        rows: &'a [OpeningCashImportRowInput],
    }
    sha256_json_hex(&Payload {
        data_mode: input.data_mode,
        source_name: &input.source_name,
        decimal_format: input.decimal_format,
        rows: &input.rows,
    })
}

fn normalize_opening_cash_row(
    row: &OpeningCashImportRowInput,
    decimal_format: ImportDecimalFormat,
) -> (NormalizedLaunchOpeningCash, Vec<OpeningCashImportIssue>) {
    let site_name = optional_text(row.values.site_name.as_deref()).unwrap_or_default();
    let register_name = optional_text(row.values.register_name.as_deref()).unwrap_or_default();
    let opening_float_raw = optional_text(row.values.opening_float.as_deref());
    let parsed_opening_float = opening_float_raw
        .as_deref()
        .and_then(|s| parse_import_number(Some(s), decimal_format));
    let denominations = parse_denominations(row.values.denominations.as_deref(), decimal_format);
    let mut issues = Vec::new();

    if site_name.is_empty() {
        issues.push(OpeningCashImportIssue {
            code: "required",
            field: "siteName",
        });
    }
    if register_name.is_empty() {
        issues.push(OpeningCashImportIssue {
            code: "required",
            field: "registerName",
        });
    }
    if opening_float_raw.is_none() {
        issues.push(OpeningCashImportIssue {
            code: "required",
            field: "openingFloat",
        });
    }
    if js_string_len(&site_name) > 120 {
        issues.push(OpeningCashImportIssue {
            code: "too_long",
            field: "siteName",
        });
    }
    if js_string_len(&register_name) > 80 {
        issues.push(OpeningCashImportIssue {
            code: "too_long",
            field: "registerName",
        });
    }
    if opening_float_raw.is_some() && parsed_opening_float.is_none() {
        issues.push(OpeningCashImportIssue {
            code: "invalid_number",
            field: "openingFloat",
        });
    } else if let Some(pf) = parsed_opening_float
        && !(0.0..=MAX_OPENING_FLOAT).contains(&pf)
    {
        issues.push(OpeningCashImportIssue {
            code: "out_of_range",
            field: "openingFloat",
        });
    }

    match &denominations {
        None => issues.push(OpeningCashImportIssue {
            code: "invalid_denominations",
            field: "denominations",
        }),
        Some(denoms) if parsed_opening_float.unwrap_or(0.0) > 0.0 && denoms.is_empty() => {
            issues.push(OpeningCashImportIssue {
                code: "required",
                field: "denominations",
            });
        }
        Some(denoms) => {
            if let Some(pf) = parsed_opening_float
                && (denomination_total(denoms) - round_money(pf)).abs() >= MONEY_EPSILON
            {
                issues.push(OpeningCashImportIssue {
                    code: "denomination_total_mismatch",
                    field: "denominations",
                });
            }
        }
    }

    (
        NormalizedLaunchOpeningCash {
            site_id: None,
            site_name,
            register_name,
            opening_float: parsed_opening_float.map(round_money).unwrap_or(0.0),
            denominations: denominations.unwrap_or_default(),
            operation: "create",
        },
        issues,
    )
}

#[derive(Debug, Clone)]
struct SiteRef {
    id: String,
    name: String,
}

#[derive(Debug, Clone)]
struct RegisterTemplateState {
    id: String,
    site_id: String,
    register_name: String,
    opening_float: f64,
    denominations: Vec<LaunchOpeningCashDenomination>,
    sort_order: i64,
}

struct OpeningCashResolutionState {
    active_register_keys: HashSet<String>,
    historical_register_keys: HashSet<String>,
    next_sort_order_by_site: HashMap<String, i64>,
    sites_by_name: HashMap<String, Vec<SiteRef>>,
    templates_by_register: HashMap<String, Vec<RegisterTemplateState>>,
}

fn is_pristine_default_template(
    template: &RegisterTemplateState,
    state: &OpeningCashResolutionState,
) -> bool {
    template.opening_float.abs() < MONEY_EPSILON
        && denomination_total(&template.denominations).abs() < MONEY_EPSILON
        && !state
            .historical_register_keys
            .contains(&register_key(&template.site_id, &template.register_name))
}

fn load_opening_cash_resolution_state(
    conn: &Connection,
    tenant_id: &str,
    rows: &[NormalizedLaunchOpeningCash],
) -> Result<OpeningCashResolutionState, DbError> {
    let requested_site_names: HashSet<String> = rows
        .iter()
        .map(|r| nfkc_lower_key(&r.site_name))
        .filter(|s| !s.is_empty())
        .collect();
    let requested_registers: HashSet<String> = rows
        .iter()
        .map(|r| nfkc_lower_key(&r.register_name))
        .filter(|s| !s.is_empty())
        .collect();

    let mut site_rows = Vec::new();
    if !requested_site_names.is_empty() {
        let mut stmt =
            conn.prepare("SELECT id, name FROM sites WHERE tenant_id = ?1 AND is_active = 1")?;
        for row in stmt.query_map(params![tenant_id], |r| {
            Ok(SiteRef {
                id: r.get(0)?,
                name: r.get(1)?,
            })
        })? {
            let site = row?;
            if requested_site_names.contains(&nfkc_lower_key(&site.name)) {
                site_rows.push(site);
            }
        }
    }

    let site_ids: Vec<String> = site_rows.iter().map(|s| s.id.clone()).collect();
    let mut next_sort_order_by_site: HashMap<String, i64> = HashMap::new();
    let mut templates_by_register: HashMap<String, Vec<RegisterTemplateState>> = HashMap::new();
    let mut active_register_keys = HashSet::new();
    let mut historical_register_keys = HashSet::new();

    if !site_ids.is_empty() && !requested_registers.is_empty() {
        let site_ids_json = serde_json::to_string(&site_ids).unwrap_or_else(|_| "[]".into());
        let mut tpl_stmt = conn.prepare(
            "SELECT id, site_id, register_name, opening_float, denominations, sort_order
             FROM denomination_templates
             WHERE tenant_id = ?1
               AND site_id IN (SELECT value FROM json_each(?2))",
        )?;
        for row in tpl_stmt.query_map(params![tenant_id, site_ids_json], |r| {
            let denoms_raw: String = r.get(4)?;
            let denoms = serde_json::from_str::<Vec<LaunchOpeningCashDenomination>>(&denoms_raw)
                .unwrap_or_default();
            Ok(RegisterTemplateState {
                id: r.get(0)?,
                site_id: r.get(1)?,
                register_name: r.get(2)?,
                opening_float: r.get(3)?,
                denominations: denoms,
                sort_order: r.get(5)?,
            })
        })? {
            let tpl = row?;
            let entry = next_sort_order_by_site
                .entry(tpl.site_id.clone())
                .or_insert(0);
            *entry = (*entry).max(tpl.sort_order + 1);
            if requested_registers.contains(&nfkc_lower_key(&tpl.register_name)) {
                let key = register_key(&tpl.site_id, &tpl.register_name);
                templates_by_register.entry(key).or_default().push(tpl);
            }
        }

        let mut sess_stmt = conn.prepare(
            "SELECT site_id, register_name, status
             FROM cash_sessions
             WHERE tenant_id = ?1
               AND site_id IN (SELECT value FROM json_each(?2))
             GROUP BY site_id, register_name, status",
        )?;
        for row in sess_stmt.query_map(params![tenant_id, site_ids_json], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })? {
            let (site_id, reg_name, status) = row?;
            if requested_registers.contains(&nfkc_lower_key(&reg_name)) {
                let key = register_key(&site_id, &reg_name);
                if status == "open" {
                    active_register_keys.insert(key.clone());
                }
                historical_register_keys.insert(key);
            }
        }
    }

    let mut sites_by_name: HashMap<String, Vec<SiteRef>> = HashMap::new();
    for s in site_rows {
        sites_by_name
            .entry(nfkc_lower_key(&s.name))
            .or_default()
            .push(s);
    }

    Ok(OpeningCashResolutionState {
        active_register_keys,
        historical_register_keys,
        next_sort_order_by_site,
        sites_by_name,
        templates_by_register,
    })
}

pub fn preview_launch_opening_cash_import(
    conn: &Connection,
    tenant_id: &str,
    input: &PreviewOpeningCashImportInput,
) -> Result<OpeningCashPreviewResult, LaunchMigrationError> {
    let normalized_rows: Vec<(
        i64,
        NormalizedLaunchOpeningCash,
        Vec<OpeningCashImportIssue>,
    )> = input
        .rows
        .iter()
        .map(|row| {
            let (norm, issues) = normalize_opening_cash_row(row, input.decimal_format);
            (row.row_number, norm, issues)
        })
        .collect();

    let norm_vec: Vec<NormalizedLaunchOpeningCash> =
        normalized_rows.iter().map(|(_, n, _)| n.clone()).collect();
    let state = load_opening_cash_resolution_state(conn, tenant_id, &norm_vec)?;

    let mut seen_registers = HashSet::new();
    let mut rows = Vec::with_capacity(normalized_rows.len());

    for (row_number, mut normalized, mut issues) in normalized_rows {
        let site_matches = state
            .sites_by_name
            .get(&nfkc_lower_key(&normalized.site_name))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if !normalized.site_name.is_empty() && site_matches.is_empty() {
            issues.push(OpeningCashImportIssue {
                code: "site_not_found",
                field: "siteName",
            });
        } else if site_matches.len() > 1 {
            issues.push(OpeningCashImportIssue {
                code: "ambiguous_site",
                field: "siteName",
            });
        }

        let site = if site_matches.len() == 1 {
            Some(&site_matches[0])
        } else {
            None
        };
        if let Some(s) = site {
            normalized.site_id = Some(s.id.clone());
            normalized.site_name = s.name.clone();
            if !normalized.register_name.is_empty() {
                let key = register_key(&s.id, &normalized.register_name);
                let existing_templates = state
                    .templates_by_register
                    .get(&key)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                if seen_registers.contains(&key) {
                    issues.push(OpeningCashImportIssue {
                        code: "duplicate_file_register",
                        field: "registerName",
                    });
                } else if state.active_register_keys.contains(&key) {
                    issues.push(OpeningCashImportIssue {
                        code: "active_register",
                        field: "registerName",
                    });
                } else if existing_templates.len() > 1 {
                    issues.push(OpeningCashImportIssue {
                        code: "duplicate_existing_register",
                        field: "registerName",
                    });
                } else if existing_templates.len() == 1 {
                    let existing = &existing_templates[0];
                    if existing.opening_float == normalized.opening_float
                        && denominations_equal(&existing.denominations, &normalized.denominations)
                    {
                        issues.push(OpeningCashImportIssue {
                            code: "duplicate_existing_register",
                            field: "registerName",
                        });
                    } else if is_pristine_default_template(existing, &state) {
                        normalized.operation = "replace_default";
                    } else {
                        issues.push(OpeningCashImportIssue {
                            code: "duplicate_existing_register",
                            field: "registerName",
                        });
                    }
                }
                seen_registers.insert(key);
            }
        }

        let has_invalid = issues
            .iter()
            .any(|i| !is_opening_cash_duplicate_issue(i.code));
        let status = if has_invalid {
            PreviewRowStatus::Invalid
        } else if !issues.is_empty() {
            PreviewRowStatus::Duplicate
        } else {
            PreviewRowStatus::Ready
        };
        rows.push(OpeningCashImportPreviewRow {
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

    Ok(OpeningCashPreviewResult {
        data_mode: input.data_mode,
        preview_hash: hash_launch_opening_cash_import(input),
        summary,
        rows,
    })
}

enum OpeningCashCommitRowResult {
    Imported(String),
    Existing,
    Conflict,
    Active,
    SiteMissing,
}

fn commit_opening_cash_row_in_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    row: &NormalizedLaunchOpeningCash,
    state: &mut OpeningCashResolutionState,
) -> Result<OpeningCashCommitRowResult, DbError> {
    let Some(ref row_site_id) = row.site_id else {
        return Ok(OpeningCashCommitRowResult::SiteMissing);
    };
    let site_id = match state
        .sites_by_name
        .get(&nfkc_lower_key(&row.site_name))
        .map(Vec::as_slice)
    {
        Some([only]) if only.id == *row_site_id => only.id.clone(),
        _ => return Ok(OpeningCashCommitRowResult::SiteMissing),
    };

    let key = register_key(&site_id, &row.register_name);
    if state.active_register_keys.contains(&key) {
        return Ok(OpeningCashCommitRowResult::Active);
    }
    let existing_count = state
        .templates_by_register
        .get(&key)
        .map(Vec::len)
        .unwrap_or(0);
    if existing_count > 1 {
        return Ok(OpeningCashCommitRowResult::Conflict);
    }

    let denoms_json = serialize_denominations(&row.denominations);
    let now = now_iso_utc();

    if existing_count == 1 {
        let existing = state.templates_by_register.get(&key).unwrap()[0].clone();
        if existing.opening_float == row.opening_float
            && denominations_equal(&existing.denominations, &row.denominations)
        {
            return Ok(OpeningCashCommitRowResult::Existing);
        }
        if !is_pristine_default_template(&existing, state) {
            return Ok(OpeningCashCommitRowResult::Conflict);
        }
        tx.execute(
            "UPDATE denomination_templates
             SET label = ?1, register_name = ?2, opening_float = ?3,
                 denominations = ?4, is_active = 1, updated_at = ?5
             WHERE id = ?6 AND tenant_id = ?7",
            params![
                row.register_name,
                row.register_name,
                row.opening_float,
                denoms_json,
                now,
                existing.id,
                tenant_id,
            ],
        )?;
        let updated_id = existing.id.clone();
        state.templates_by_register.insert(
            key,
            vec![RegisterTemplateState {
                id: existing.id,
                site_id: existing.site_id,
                register_name: row.register_name.clone(),
                opening_float: row.opening_float,
                denominations: row.denominations.clone(),
                sort_order: existing.sort_order,
            }],
        );
        return Ok(OpeningCashCommitRowResult::Imported(updated_id));
    }

    let template_id = nanoid_21();
    let sort_order = state
        .next_sort_order_by_site
        .get(&site_id)
        .copied()
        .unwrap_or(0);
    tx.execute(
        "INSERT INTO denomination_templates (
            id, tenant_id, site_id, register_name, label, opening_float,
            denominations, sort_order, is_active, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 1, ?9, ?9)",
        params![
            template_id,
            tenant_id,
            site_id,
            row.register_name,
            row.register_name,
            row.opening_float,
            denoms_json,
            sort_order,
            now,
        ],
    )?;
    state
        .next_sort_order_by_site
        .insert(site_id.clone(), sort_order + 1);
    state.templates_by_register.insert(
        key,
        vec![RegisterTemplateState {
            id: template_id.clone(),
            site_id,
            register_name: row.register_name.clone(),
            opening_float: row.opening_float,
            denominations: row.denominations.clone(),
            sort_order,
        }],
    );
    Ok(OpeningCashCommitRowResult::Imported(template_id))
}

pub fn commit_launch_opening_cash_import(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    actor: &LaunchImportActor<'_>,
    input: &CommitOpeningCashImportInput,
) -> Result<OpeningCashImportReport, LaunchMigrationError> {
    if input.preview.data_mode != LaunchImportDataMode::Real || !input.confirmed_real_data {
        return Err(LaunchMigrationError::BadRequest(
            "Demo imports are preview-only. Confirm real data before importing.".to_string(),
        ));
    }
    let preview = preview_launch_opening_cash_import(conn, actor.tenant_id, &input.preview)?;
    assert_preview_hash_matches(&preview.preview_hash, &input.preview_hash)?;

    let import_id = nanoid_21();
    let mut imported_rows = Vec::new();
    let mut skipped_rows: Vec<OpeningCashIssueRow> = preview
        .rows
        .iter()
        .filter(|r| r.status == PreviewRowStatus::Duplicate)
        .map(|r| OpeningCashIssueRow {
            row_number: r.row_number,
            issues: r.issues.clone(),
        })
        .collect();
    let invalid_rows: Vec<OpeningCashIssueRow> = preview
        .rows
        .iter()
        .filter(|r| r.status == PreviewRowStatus::Invalid)
        .map(|r| OpeningCashIssueRow {
            row_number: r.row_number,
            issues: r.issues.clone(),
        })
        .collect();
    let mut failed_rows = Vec::new();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ready_norms: Vec<NormalizedLaunchOpeningCash> = preview
        .rows
        .iter()
        .filter(|r| r.status == PreviewRowStatus::Ready)
        .map(|r| r.normalized.clone())
        .collect();
    let mut commit_state = load_opening_cash_resolution_state(&tx, actor.tenant_id, &ready_norms)?;

    for row in &preview.rows {
        if row.status != PreviewRowStatus::Ready {
            continue;
        }
        match commit_opening_cash_row_in_tx(
            &tx,
            actor.tenant_id,
            &row.normalized,
            &mut commit_state,
        ) {
            Ok(OpeningCashCommitRowResult::Imported(template_id)) => {
                imported_rows.push(OpeningCashImportedRow {
                    row_number: row.row_number,
                    template_id,
                    issues: Vec::new(),
                });
            }
            Ok(OpeningCashCommitRowResult::Existing | OpeningCashCommitRowResult::Conflict) => {
                skipped_rows.push(OpeningCashIssueRow {
                    row_number: row.row_number,
                    issues: vec![OpeningCashImportIssue {
                        code: "concurrent_register_change",
                        field: "registerName",
                    }],
                });
            }
            Ok(OpeningCashCommitRowResult::Active) => {
                failed_rows.push(OpeningCashIssueRow {
                    row_number: row.row_number,
                    issues: vec![OpeningCashImportIssue {
                        code: "active_register",
                        field: "registerName",
                    }],
                });
            }
            Ok(OpeningCashCommitRowResult::SiteMissing) => {
                failed_rows.push(OpeningCashIssueRow {
                    row_number: row.row_number,
                    issues: vec![OpeningCashImportIssue {
                        code: "site_not_found",
                        field: "siteName",
                    }],
                });
            }
            Err(_) => {
                failed_rows.push(OpeningCashIssueRow {
                    row_number: row.row_number,
                    issues: vec![OpeningCashImportIssue {
                        code: "import_failed",
                        field: "openingFloat",
                    }],
                });
            }
        }
    }

    let after_val = json!({
        "imported": imported_rows.len(),
        "skipped": skipped_rows.len(),
        "invalid": invalid_rows.len(),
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
            action: "data_import.opening_cash",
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

    Ok(OpeningCashImportReport {
        data_mode: LaunchImportDataMode::Real,
        import_id,
        completed_at: now_iso_utc(),
        summary: PartyImportReportSummary {
            total: preview.summary.total,
            imported: imported_rows.len(),
            skipped: skipped_rows.len(),
            invalid: invalid_rows.len(),
            failed: failed_rows.len(),
            warnings: 0,
        },
        imported_rows,
        skipped_rows,
        invalid_rows,
        failed_rows,
    })
}

// ============================================================================
// 6. Fiscal Profiles (`previewFiscalProfiles`, `importFiscalProfiles`)
// ============================================================================

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalProfileImportRowValues {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tax_identifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub economic_activity_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issue_location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub administrative_area_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution_number: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolution_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub numbering_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub range_to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub valid_until: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalProfileImportRowInput {
    pub row_number: i64,
    pub values: FiscalProfileImportRowValues,
}

#[derive(Debug, Clone)]
pub struct PreviewFiscalProfileImportInput {
    pub data_mode: LaunchImportDataMode,
    pub source_name: String,
    pub rows: Vec<FiscalProfileImportRowInput>,
}

#[derive(Debug, Clone)]
pub struct CommitFiscalProfileImportInput {
    pub preview: PreviewFiscalProfileImportInput,
    pub confirmed_real_data: bool,
    pub preview_hash: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalProfileImportIssue {
    pub code: &'static str,
    pub field: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_digit: Option<u32>,
}

impl FiscalProfileImportIssue {
    fn plain(code: &'static str, field: &'static str) -> Self {
        Self {
            code,
            field,
            expected_digit: None,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedLaunchNumberingRange {
    pub site_name: Option<String>,
    pub resolution_number: String,
    pub resolution_date: String,
    pub prefix: String,
    pub from_number: i64,
    pub to_number: i64,
    pub valid_from: String,
    pub valid_until: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedLaunchFiscalProfile {
    pub country_code: Option<&'static str>,
    pub tax_identifier: String,
    pub economic_activity_code: Option<String>,
    pub issue_location: Option<String>,
    pub administrative_area_code: Option<i64>,
    pub environment: String,
    pub numbering: Option<NormalizedLaunchNumberingRange>,
    pub activation_required: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalProfileImportPreviewRow {
    pub row_number: i64,
    pub status: PreviewRowStatus,
    pub normalized: NormalizedLaunchFiscalProfile,
    pub issues: Vec<FiscalProfileImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalProfilePreviewResult {
    pub data_mode: LaunchImportDataMode,
    pub activation_required: bool,
    pub tenant_country_code: Option<&'static str>,
    pub preview_hash: String,
    pub summary: PreviewSummary,
    pub rows: Vec<FiscalProfileImportPreviewRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalProfileImportedRow {
    pub row_number: i64,
    pub country_code: &'static str,
    pub issues: Vec<FiscalProfileImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalProfileIssueRow {
    pub row_number: i64,
    pub issues: Vec<FiscalProfileImportIssue>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalProfileImportReport {
    pub import_id: String,
    pub data_mode: LaunchImportDataMode,
    pub completed_at: String,
    pub activation_required: bool,
    pub summary: PartyImportReportSummary,
    pub imported_rows: Vec<FiscalProfileImportedRow>,
    pub skipped_rows: Vec<FiscalProfileIssueRow>,
    pub invalid_rows: Vec<FiscalProfileIssueRow>,
    pub failed_rows: Vec<FiscalProfileIssueRow>,
}

fn is_fiscal_duplicate_issue(code: &str) -> bool {
    matches!(
        code,
        "duplicate_file_profile" | "duplicate_existing_profile"
    )
}

fn normalized_fiscal_token(value: &str) -> String {
    strip_diacritics(value.trim()).to_lowercase()
}

fn parse_country_code(value: Option<&str>) -> Option<&'static str> {
    match optional_text(value)?.to_ascii_uppercase().as_str() {
        "CO" => Some("CO"),
        "MX" => Some("MX"),
        "CL" => Some("CL"),
        _ => None,
    }
}

fn parse_positive_integer(value: Option<&str>) -> Option<i64> {
    let raw = optional_text(value)?;
    if !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let parsed: i64 = raw.parse().ok()?;
    (parsed > 0 && parsed <= 9_007_199_254_740_991).then_some(parsed)
}

fn normalize_fiscal_environment(
    country_code: Option<&'static str>,
    value: Option<&str>,
) -> Option<&'static str> {
    let token = normalized_fiscal_token(value.unwrap_or(""));
    match country_code {
        Some("MX") => {
            if token.is_empty()
                || matches!(token.as_str(), "sandbox" | "test" | "prueba" | "pruebas")
            {
                Some("sandbox")
            } else if matches!(token.as_str(), "production" | "produccion" | "live") {
                Some("production")
            } else {
                None
            }
        }
        Some("CL") => {
            if token.is_empty()
                || matches!(
                    token.as_str(),
                    "certificacion" | "test" | "prueba" | "pruebas" | "sandbox"
                )
            {
                Some("certificacion")
            } else if matches!(token.as_str(), "production" | "produccion" | "live") {
                Some("produccion")
            } else {
                None
            }
        }
        Some("CO") => {
            if token.is_empty()
                || matches!(
                    token.as_str(),
                    "habilitacion" | "test" | "prueba" | "pruebas" | "sandbox"
                )
            {
                Some("habilitacion")
            } else if matches!(token.as_str(), "production" | "produccion" | "live") {
                Some("produccion")
            } else {
                None
            }
        }
        _ => None,
    }
}

fn canonical_co_nit(value: Option<&str>) -> Option<String> {
    let raw = value?;
    let res = validate_nit(raw);
    if res.valid {
        res.verification_digit.map(|dv| format!("{}-{dv}", res.nit))
    } else {
        None
    }
}

fn co_nit_issue(value: &str) -> FiscalProfileImportIssue {
    let res = validate_nit(value);
    if res.reason == "dv_mismatch"
        && let Some(dv) = res.verification_digit
    {
        FiscalProfileImportIssue {
            code: "invalid_check_digit",
            field: "taxIdentifier",
            expected_digit: Some(dv),
        }
    } else {
        FiscalProfileImportIssue::plain("invalid_tax_identifier", "taxIdentifier")
    }
}

fn spreadsheet_day(value: Option<&str>) -> String {
    let trimmed = value.unwrap_or("").trim();
    if trimmed.len() == 20 && trimmed.ends_with("T00:00:00Z")
        || trimmed.len() == 24 && trimmed.ends_with("T00:00:00.000Z")
    {
        let date_part = &trimmed[..10];
        let b = date_part.as_bytes();
        if b[4] == b'-'
            && b[7] == b'-'
            && b[0..4].iter().all(u8::is_ascii_digit)
            && b[5..7].iter().all(u8::is_ascii_digit)
            && b[8..10].iter().all(u8::is_ascii_digit)
        {
            return date_part.to_string();
        }
    }
    trimmed.to_string()
}

fn is_valid_numbering_prefix(prefix: &str) -> bool {
    (1..=4).contains(&prefix.len())
        && prefix
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
}

fn normalize_numbering(
    values: &FiscalProfileImportRowValues,
    issues: &mut Vec<FiscalProfileImportIssue>,
) -> Option<NormalizedLaunchNumberingRange> {
    let any_present = [
        values.site_name.as_deref(),
        values.resolution_number.as_deref(),
        values.resolution_date.as_deref(),
        values.numbering_prefix.as_deref(),
        values.range_from.as_deref(),
        values.range_to.as_deref(),
        values.valid_from.as_deref(),
        values.valid_until.as_deref(),
    ]
    .into_iter()
    .any(|v| optional_text(v).is_some());
    if !any_present {
        return None;
    }

    let before = issues.len();
    let resolution_number = optional_text(values.resolution_number.as_deref());
    let prefix = optional_text(values.numbering_prefix.as_deref())
        .map(|s| s.to_ascii_uppercase())
        .unwrap_or_default();
    let from_number = parse_positive_integer(values.range_from.as_deref());
    let to_number = parse_positive_integer(values.range_to.as_deref());

    let res_day = spreadsheet_day(values.resolution_date.as_deref());
    let vf_day = spreadsheet_day(values.valid_from.as_deref());
    let vu_day = spreadsheet_day(values.valid_until.as_deref());
    let resolution_date = to_colombian_day_boundary(&res_day, false);
    let valid_from = to_colombian_day_boundary(&vf_day, false);
    let valid_until = to_colombian_day_boundary(&vu_day, true);

    if resolution_number.is_none() {
        issues.push(FiscalProfileImportIssue::plain(
            "required",
            "resolutionNumber",
        ));
    }
    if let Some(ref rn) = resolution_number
        && js_string_len(rn) > 40
    {
        issues.push(FiscalProfileImportIssue::plain(
            "too_long",
            "resolutionNumber",
        ));
    }
    if !prefix.is_empty() && !is_valid_numbering_prefix(&prefix) {
        issues.push(FiscalProfileImportIssue::plain(
            "invalid_prefix",
            "numberingPrefix",
        ));
    }
    for (raw, parsed, field) in [
        (values.range_from.as_deref(), from_number, "rangeFrom"),
        (values.range_to.as_deref(), to_number, "rangeTo"),
    ] {
        if optional_text(raw).is_none() {
            issues.push(FiscalProfileImportIssue::plain("required", field));
        } else if parsed.is_none() {
            issues.push(FiscalProfileImportIssue::plain("invalid_number", field));
        }
    }
    if let (Some(f), Some(t)) = (from_number, to_number)
        && f > t
    {
        issues.push(FiscalProfileImportIssue::plain("invalid_range", "rangeTo"));
    }
    for (raw, parsed, field) in [
        (
            values.resolution_date.as_deref(),
            resolution_date.as_deref(),
            "resolutionDate",
        ),
        (
            values.valid_from.as_deref(),
            valid_from.as_deref(),
            "validFrom",
        ),
        (
            values.valid_until.as_deref(),
            valid_until.as_deref(),
            "validUntil",
        ),
    ] {
        if optional_text(raw).is_none() {
            issues.push(FiscalProfileImportIssue::plain("required", field));
        } else if parsed.is_none() {
            issues.push(FiscalProfileImportIssue::plain("invalid_date", field));
        }
    }
    if let (Some(vf), Some(vu)) = (valid_from.as_deref(), valid_until.as_deref()) {
        let vf_ms = DateTime::parse_from_rfc3339(vf)
            .ok()
            .map(|d| d.timestamp_millis());
        let vu_ms = DateTime::parse_from_rfc3339(vu)
            .ok()
            .map(|d| d.timestamp_millis());
        if matches!((vf_ms, vu_ms), (Some(f), Some(u)) if u <= f) || !within_max_validity(vf, vu) {
            issues.push(FiscalProfileImportIssue::plain(
                "invalid_range",
                "validUntil",
            ));
        }
    }

    if issues.len() > before {
        return None;
    }

    Some(NormalizedLaunchNumberingRange {
        site_name: optional_text(values.site_name.as_deref()),
        resolution_number: resolution_number?,
        resolution_date: resolution_date?,
        prefix,
        from_number: from_number?,
        to_number: to_number?,
        valid_from: valid_from?,
        valid_until: valid_until?,
    })
}

fn resolve_numbering_site(
    conn: &Connection,
    tenant_id: &str,
    numbering: &NormalizedLaunchNumberingRange,
) -> Result<Result<String, FiscalProfileImportIssue>, DbError> {
    let mut stmt =
        conn.prepare("SELECT id, name FROM sites WHERE tenant_id = ?1 AND is_active = 1")?;
    let active_sites: Vec<(String, String)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let multi_site = active_sites.len() > 1;
    let Some(ref wanted_name) = numbering.site_name else {
        return Ok(if active_sites.len() == 1 {
            Ok(active_sites[0].0.clone())
        } else {
            Err(FiscalProfileImportIssue::plain("required", "siteName"))
        });
    };
    let wanted = normalized_fiscal_token(wanted_name);
    let Some((site_id, _)) = active_sites
        .iter()
        .find(|(_, name)| normalized_fiscal_token(name) == wanted)
    else {
        return Ok(Err(FiscalProfileImportIssue::plain(
            "unknown_site",
            "siteName",
        )));
    };
    if multi_site && numbering.prefix.is_empty() {
        return Ok(Err(FiscalProfileImportIssue::plain(
            "invalid_prefix",
            "numberingPrefix",
        )));
    }
    Ok(Ok(site_id.clone()))
}

pub fn hash_launch_fiscal_profile_import(input: &PreviewFiscalProfileImportInput) -> String {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Payload<'a> {
        data_mode: LaunchImportDataMode,
        source_name: &'a str,
        rows: &'a [FiscalProfileImportRowInput],
    }
    sha256_json_hex(&Payload {
        data_mode: input.data_mode,
        source_name: &input.source_name,
        rows: &input.rows,
    })
}

fn normalize_fiscal_profile_row(
    row: &FiscalProfileImportRowInput,
) -> (NormalizedLaunchFiscalProfile, Vec<FiscalProfileImportIssue>) {
    let country_code_raw = optional_text(row.values.country_code.as_deref()).unwrap_or_default();
    let country_code = parse_country_code(row.values.country_code.as_deref());
    let tax_identifier_raw =
        optional_text(row.values.tax_identifier.as_deref()).unwrap_or_default();
    let economic_activity_code = optional_text(row.values.economic_activity_code.as_deref());
    let issue_location = optional_text(row.values.issue_location.as_deref());
    let administrative_area_code =
        parse_positive_integer(row.values.administrative_area_code.as_deref());
    let environment = normalize_fiscal_environment(country_code, row.values.environment.as_deref());
    let mut issues = Vec::new();
    let mut numbering = None;

    if country_code_raw.is_empty() {
        issues.push(FiscalProfileImportIssue::plain("required", "countryCode"));
    }
    if tax_identifier_raw.is_empty() {
        issues.push(FiscalProfileImportIssue::plain("required", "taxIdentifier"));
    }
    if !country_code_raw.is_empty() && country_code.is_none() {
        issues.push(FiscalProfileImportIssue::plain(
            "unsupported_country",
            "countryCode",
        ));
    }
    if optional_text(row.values.environment.as_deref()).is_some() && environment.is_none() {
        issues.push(FiscalProfileImportIssue::plain(
            "invalid_environment",
            "environment",
        ));
    }

    if js_string_len(&tax_identifier_raw) > 20 {
        issues.push(FiscalProfileImportIssue::plain("too_long", "taxIdentifier"));
    }
    if let Some(ref eac) = economic_activity_code
        && js_string_len(eac) > 20
    {
        issues.push(FiscalProfileImportIssue::plain(
            "too_long",
            "economicActivityCode",
        ));
    }
    if let Some(ref loc) = issue_location
        && js_string_len(loc) > 200
    {
        issues.push(FiscalProfileImportIssue::plain("too_long", "issueLocation"));
    }

    let mut tax_identifier = tax_identifier_raw.clone();
    match country_code {
        Some("MX") => {
            if economic_activity_code.is_none() {
                issues.push(FiscalProfileImportIssue::plain(
                    "required",
                    "economicActivityCode",
                ));
            }
            if issue_location.is_none() {
                issues.push(FiscalProfileImportIssue::plain("required", "issueLocation"));
            }
            if !tax_identifier_raw.is_empty() {
                match validate_rfc(&tax_identifier_raw) {
                    RfcValidation::Ok { normalized } => tax_identifier = normalized,
                    RfcValidation::Err { .. } => issues.push(FiscalProfileImportIssue::plain(
                        "invalid_tax_identifier",
                        "taxIdentifier",
                    )),
                }
            }
            if let Some(ref eac) = economic_activity_code
                && !find_mx_regimen_fiscal(eac)
            {
                issues.push(FiscalProfileImportIssue::plain(
                    "invalid_activity_code",
                    "economicActivityCode",
                ));
            }
            if let Some(ref loc) = issue_location
                && !(loc.len() == 5 && loc.bytes().all(|b| b.is_ascii_digit()))
            {
                issues.push(FiscalProfileImportIssue::plain(
                    "invalid_issue_location",
                    "issueLocation",
                ));
            }
        }
        Some("CL") => {
            if economic_activity_code.is_none() {
                issues.push(FiscalProfileImportIssue::plain(
                    "required",
                    "economicActivityCode",
                ));
            }
            if issue_location.is_none() {
                issues.push(FiscalProfileImportIssue::plain("required", "issueLocation"));
            }
            if administrative_area_code.is_none() {
                issues.push(FiscalProfileImportIssue::plain(
                    "required",
                    "administrativeAreaCode",
                ));
            }
            if !tax_identifier_raw.is_empty() {
                match validate_rut(&tax_identifier_raw) {
                    RutValidation::Ok { normalized } => tax_identifier = normalized,
                    RutValidation::Err { .. } => issues.push(FiscalProfileImportIssue::plain(
                        "invalid_tax_identifier",
                        "taxIdentifier",
                    )),
                }
            }
            if let Some(ref eac) = economic_activity_code
                && !find_cl_giro_comercial(eac)
            {
                issues.push(FiscalProfileImportIssue::plain(
                    "invalid_activity_code",
                    "economicActivityCode",
                ));
            }
            if optional_text(row.values.administrative_area_code.as_deref()).is_some()
                && administrative_area_code.is_none()
            {
                issues.push(FiscalProfileImportIssue::plain(
                    "invalid_administrative_area",
                    "administrativeAreaCode",
                ));
            } else if let Some(code) = administrative_area_code
                && !find_cl_comuna(code)
            {
                issues.push(FiscalProfileImportIssue::plain(
                    "invalid_administrative_area",
                    "administrativeAreaCode",
                ));
            }
        }
        Some("CO") => {
            if !tax_identifier_raw.is_empty() {
                match canonical_co_nit(Some(&tax_identifier_raw)) {
                    Some(nit) => tax_identifier = nit,
                    None => issues.push(co_nit_issue(&tax_identifier_raw)),
                }
            }
            numbering = normalize_numbering(&row.values, &mut issues);
        }
        _ => {}
    }

    (
        NormalizedLaunchFiscalProfile {
            country_code,
            tax_identifier,
            economic_activity_code,
            issue_location,
            administrative_area_code,
            environment: environment.unwrap_or("").to_string(),
            numbering,
            activation_required: true,
        },
        issues,
    )
}

struct FiscalProfileState {
    country_code: Option<&'static str>,
    settings: Value,
}

fn load_fiscal_profile_state(
    conn: &Connection,
    tenant_id: &str,
) -> Result<FiscalProfileState, DbError> {
    let country_raw: Option<String> = conn
        .query_row(
            "SELECT country_code FROM tenant_locale_settings WHERE tenant_id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    Ok(FiscalProfileState {
        country_code: parse_country_code(country_raw.as_deref()),
        settings,
    })
}

fn is_pristine_profile(country_code: &str, settings: &Value) -> bool {
    match country_code {
        "MX" => {
            let v = read_mx_fiscal_settings(settings);
            !v.enabled
                && v.rfc.is_none()
                && v.regimen_fiscal_code.is_none()
                && v.lugar_expedicion.is_none()
                && v.environment == "sandbox"
        }
        "CL" => {
            let v = read_cl_fiscal_settings(settings);
            !v.enabled
                && v.rut.is_none()
                && v.giro_code.is_none()
                && v.comuna_code.is_none()
                && v.casa_matriz.is_none()
                && v.environment == "certificacion"
        }
        _ => {
            let v = read_co_fiscal_settings(settings);
            !v.enabled && v.nit.is_none() && v.environment == "habilitacion"
        }
    }
}

fn profile_equals(
    country_code: &str,
    settings: &Value,
    profile: &NormalizedLaunchFiscalProfile,
) -> bool {
    match country_code {
        "MX" => {
            let v = read_mx_fiscal_settings(settings);
            v.rfc.as_deref() == Some(profile.tax_identifier.as_str())
                && v.regimen_fiscal_code == profile.economic_activity_code
                && v.lugar_expedicion == profile.issue_location
                && v.environment == profile.environment
        }
        "CL" => {
            let v = read_cl_fiscal_settings(settings);
            v.rut.as_deref() == Some(profile.tax_identifier.as_str())
                && v.giro_code == profile.economic_activity_code
                && v.comuna_code == profile.administrative_area_code
                && v.casa_matriz == profile.issue_location
                && v.environment == profile.environment
        }
        _ => {
            let v = read_co_fiscal_settings(settings);
            canonical_co_nit(v.nit.as_deref()).as_deref() == Some(profile.tax_identifier.as_str())
                && v.environment == profile.environment
        }
    }
}

fn merge_imported_profile(settings: &Value, profile: &NormalizedLaunchFiscalProfile) -> Value {
    match profile.country_code {
        Some("MX") => {
            let mut patch = Map::new();
            patch.insert("enabled".to_string(), json!(false));
            patch.insert("rfc".to_string(), json!(profile.tax_identifier));
            patch.insert(
                "regimenFiscalCode".to_string(),
                json!(profile.economic_activity_code),
            );
            patch.insert("lugarExpedicion".to_string(), json!(profile.issue_location));
            patch.insert("environment".to_string(), json!(profile.environment));
            merge_country_branch(settings, "mx", &patch)
        }
        Some("CL") => {
            let mut patch = Map::new();
            patch.insert("enabled".to_string(), json!(false));
            patch.insert("rut".to_string(), json!(profile.tax_identifier));
            patch.insert(
                "giroCode".to_string(),
                json!(profile.economic_activity_code),
            );
            patch.insert(
                "comunaCode".to_string(),
                json!(profile.administrative_area_code),
            );
            patch.insert("casaMatriz".to_string(), json!(profile.issue_location));
            patch.insert("environment".to_string(), json!(profile.environment));
            merge_country_branch(settings, "cl", &patch)
        }
        _ => {
            let mut patch = Map::new();
            patch.insert("nit".to_string(), json!(profile.tax_identifier));
            patch.insert("environment".to_string(), json!(profile.environment));
            merge_co_settings_blob(settings, Some(false), &patch)
        }
    }
}

pub fn preview_launch_fiscal_profile_import(
    conn: &Connection,
    tenant_id: &str,
    input: &PreviewFiscalProfileImportInput,
) -> Result<FiscalProfilePreviewResult, LaunchMigrationError> {
    let state = load_fiscal_profile_state(conn, tenant_id)?;
    let mut seen_countries = HashSet::new();
    let mut rows = Vec::with_capacity(input.rows.len());

    for input_row in &input.rows {
        let (normalized, mut issues) = normalize_fiscal_profile_row(input_row);
        if let Some(ref numbering) = normalized.numbering
            && let Err(issue) = resolve_numbering_site(conn, tenant_id, numbering)?
        {
            issues.push(issue);
        }
        if let Some(cc) = normalized.country_code {
            if !seen_countries.insert(cc) {
                issues.push(FiscalProfileImportIssue::plain(
                    "duplicate_file_profile",
                    "countryCode",
                ));
            }
            if state.country_code != Some(cc) {
                issues.push(FiscalProfileImportIssue::plain(
                    "tenant_country_mismatch",
                    "countryCode",
                ));
            } else if issues.is_empty() {
                if profile_equals(cc, &state.settings, &normalized) {
                    issues.push(FiscalProfileImportIssue::plain(
                        "duplicate_existing_profile",
                        "taxIdentifier",
                    ));
                } else if !is_pristine_profile(cc, &state.settings) {
                    issues.push(FiscalProfileImportIssue::plain(
                        "existing_profile_conflict",
                        "taxIdentifier",
                    ));
                }
            }
        }

        let has_invalid = issues.iter().any(|i| !is_fiscal_duplicate_issue(i.code));
        let status = if has_invalid {
            PreviewRowStatus::Invalid
        } else if !issues.is_empty() {
            PreviewRowStatus::Duplicate
        } else {
            PreviewRowStatus::Ready
        };
        rows.push(FiscalProfileImportPreviewRow {
            row_number: input_row.row_number,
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

    Ok(FiscalProfilePreviewResult {
        data_mode: input.data_mode,
        activation_required: true,
        tenant_country_code: state.country_code,
        preview_hash: hash_launch_fiscal_profile_import(input),
        summary,
        rows,
    })
}

fn is_numbering_range_rejection(err: &FiscalNumberingError) -> bool {
    match err {
        FiscalNumberingError::BadRequest { error_code, .. }
        | FiscalNumberingError::Conflict { error_code, .. } => {
            error_code.starts_with("FISCAL_NUMBERING_RANGE_")
        }
        FiscalNumberingError::NotFound {
            error_code: Some(error_code),
            ..
        } => error_code.starts_with("FISCAL_NUMBERING_RANGE_"),
        _ => false,
    }
}

pub fn commit_launch_fiscal_profile_import(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    actor: &LaunchImportActor<'_>,
    input: &CommitFiscalProfileImportInput,
) -> Result<FiscalProfileImportReport, LaunchMigrationError> {
    if input.preview.data_mode != LaunchImportDataMode::Real || !input.confirmed_real_data {
        return Err(LaunchMigrationError::BadRequest(
            "Demo imports are preview-only. Confirm real data before importing.".to_string(),
        ));
    }
    let preview = preview_launch_fiscal_profile_import(conn, actor.tenant_id, &input.preview)?;
    assert_preview_hash_matches(&preview.preview_hash, &input.preview_hash)?;

    let import_id = nanoid_21();
    let mut imported_rows = Vec::new();
    let mut skipped_rows: Vec<FiscalProfileIssueRow> = preview
        .rows
        .iter()
        .filter(|r| r.status == PreviewRowStatus::Duplicate)
        .map(|r| FiscalProfileIssueRow {
            row_number: r.row_number,
            issues: r.issues.clone(),
        })
        .collect();
    let mut invalid_rows: Vec<FiscalProfileIssueRow> = preview
        .rows
        .iter()
        .filter(|r| r.status == PreviewRowStatus::Invalid)
        .map(|r| FiscalProfileIssueRow {
            row_number: r.row_number,
            issues: r.issues.clone(),
        })
        .collect();
    let mut failed_rows = Vec::new();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for row in &preview.rows {
        if row.status != PreviewRowStatus::Ready {
            continue;
        }
        let Some(row_cc) = row.normalized.country_code else {
            continue;
        };
        tx.execute_batch("SAVEPOINT launch_fiscal_profile_row")?;
        enum RowOutcome {
            Imported,
            Skipped(FiscalProfileImportIssue),
            Invalid(FiscalProfileImportIssue),
            Failed(FiscalProfileImportIssue),
        }
        let outcome = (|| -> RowOutcome {
            let state = match load_fiscal_profile_state(&tx, actor.tenant_id) {
                Ok(s) => s,
                Err(_) => {
                    return RowOutcome::Failed(FiscalProfileImportIssue::plain(
                        "import_failed",
                        "taxIdentifier",
                    ));
                }
            };
            if state.country_code != Some(row_cc) {
                return RowOutcome::Invalid(FiscalProfileImportIssue::plain(
                    "concurrent_profile_change",
                    "countryCode",
                ));
            }
            if profile_equals(row_cc, &state.settings, &row.normalized) {
                return RowOutcome::Skipped(FiscalProfileImportIssue::plain(
                    "duplicate_existing_profile",
                    "taxIdentifier",
                ));
            }
            if !is_pristine_profile(row_cc, &state.settings) {
                return RowOutcome::Invalid(FiscalProfileImportIssue::plain(
                    "concurrent_profile_change",
                    "taxIdentifier",
                ));
            }

            if let Some(ref numbering) = row.normalized.numbering {
                let site_id = match resolve_numbering_site(&tx, actor.tenant_id, numbering) {
                    Ok(Ok(sid)) => sid,
                    Ok(Err(issue)) => return RowOutcome::Invalid(issue),
                    Err(_) => {
                        return RowOutcome::Failed(FiscalProfileImportIssue::plain(
                            "import_failed",
                            "taxIdentifier",
                        ));
                    }
                };
                let range_res = create_numbering_range_tx(
                    &tx,
                    anchor_key,
                    &CreateNumberingRangeArgs {
                        tenant_id: actor.tenant_id,
                        actor_id: actor.user_id,
                        site_id: &site_id,
                        kind: "DEE",
                        resolution_number: &numbering.resolution_number,
                        resolution_date: &numbering.resolution_date,
                        prefix: &numbering.prefix,
                        from_number: numbering.from_number,
                        to_number: numbering.to_number,
                        valid_from: &numbering.valid_from,
                        valid_until: &numbering.valid_until,
                        technical_key: None,
                        environment: &row.normalized.environment,
                        last_issued_number: None,
                        opening_reason: None,
                        tenant_environment_override: Some(&row.normalized.environment),
                    },
                );
                if let Err(err) = range_res {
                    if is_numbering_range_rejection(&err) {
                        return RowOutcome::Invalid(FiscalProfileImportIssue::plain(
                            "numbering_range_rejected",
                            "rangeFrom",
                        ));
                    }
                    return RowOutcome::Failed(FiscalProfileImportIssue::plain(
                        "import_failed",
                        "taxIdentifier",
                    ));
                }
            }

            let next_settings = merge_imported_profile(&state.settings, &row.normalized);
            let encoded = match serde_json::to_string(&next_settings) {
                Ok(s) => s,
                Err(_) => {
                    return RowOutcome::Failed(FiscalProfileImportIssue::plain(
                        "import_failed",
                        "taxIdentifier",
                    ));
                }
            };
            if tx
                .execute(
                    "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
                    params![encoded, now_iso_utc(), actor.tenant_id],
                )
                .is_err()
            {
                return RowOutcome::Failed(FiscalProfileImportIssue::plain(
                    "import_failed",
                    "taxIdentifier",
                ));
            }
            RowOutcome::Imported
        })();

        match outcome {
            RowOutcome::Imported => {
                tx.execute_batch("RELEASE SAVEPOINT launch_fiscal_profile_row")?;
                imported_rows.push(FiscalProfileImportedRow {
                    row_number: row.row_number,
                    country_code: row_cc,
                    issues: Vec::new(),
                });
            }
            RowOutcome::Skipped(issue) => {
                tx.execute_batch(
                    "ROLLBACK TO SAVEPOINT launch_fiscal_profile_row; RELEASE SAVEPOINT launch_fiscal_profile_row;",
                )?;
                skipped_rows.push(FiscalProfileIssueRow {
                    row_number: row.row_number,
                    issues: vec![issue],
                });
            }
            RowOutcome::Invalid(issue) => {
                tx.execute_batch(
                    "ROLLBACK TO SAVEPOINT launch_fiscal_profile_row; RELEASE SAVEPOINT launch_fiscal_profile_row;",
                )?;
                invalid_rows.push(FiscalProfileIssueRow {
                    row_number: row.row_number,
                    issues: vec![issue],
                });
            }
            RowOutcome::Failed(issue) => {
                tx.execute_batch(
                    "ROLLBACK TO SAVEPOINT launch_fiscal_profile_row; RELEASE SAVEPOINT launch_fiscal_profile_row;",
                )?;
                failed_rows.push(FiscalProfileIssueRow {
                    row_number: row.row_number,
                    issues: vec![issue],
                });
            }
        }
    }

    let country_for_audit = imported_rows
        .first()
        .map(|r| r.country_code)
        .or(preview.tenant_country_code);
    let after_val = json!({
        "imported": imported_rows.len(),
        "skipped": skipped_rows.len(),
        "invalid": invalid_rows.len(),
        "failed": failed_rows.len(),
    });
    let meta_val = json!({
        "dataMode": "real",
        "sourceFormat": get_import_source_format(&input.preview.source_name),
        "previewHash": preview.preview_hash,
        "totalRows": preview.summary.total,
        "countryCode": country_for_audit,
        "activationRequired": true,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: actor.tenant_id,
            actor_id: actor.user_id,
            action: "data_import.fiscal_profile",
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

    Ok(FiscalProfileImportReport {
        import_id,
        data_mode: LaunchImportDataMode::Real,
        completed_at: now_iso_utc(),
        activation_required: true,
        summary: PartyImportReportSummary {
            total: preview.summary.total,
            imported: imported_rows.len(),
            skipped: skipped_rows.len(),
            invalid: invalid_rows.len(),
            failed: failed_rows.len(),
            warnings: 0,
        },
        imported_rows,
        skipped_rows,
        invalid_rows,
        failed_rows,
    })
}
