//! Product catalog mutations (`products.create`, `products.update`, `products.delete`)
//! mirroring `packages/server/src/application/products/{createProduct,updateProduct}.ts`
//! and `trpc/routers/products/mutations.ts`.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::is_url_scheme_blocked;
use crate::inventory_write::{
    InventoryWriteError, ProductValuationState, ValueDeltaCents,
    apply_inventory_balance_delta_in_tx, apply_product_value_delta, get_product_stock_total_in_tx,
    legacy_inventory_value_cents, read_product_valuation,
};
use crate::money::round_money;
use crate::pharmacy::normalize_sanitary_registration;
use crate::products::{ProductDetail, get_product_by_id};
use crate::sales_create::resolve_tenant_currency_code;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx, validated_payload};
use crate::{DbError, nanoid_21, now_iso_utc};

const FRACTION_EPSILON: f64 = 1e-9;
const STOCK_EPSILON: f64 = 1e-9;
const MAX_TAX_COMPONENTS_PER_LINE: usize = 4;

fn is_zero_stock(value: f64) -> bool {
    value.abs() <= STOCK_EPSILON
}

/// Validates 8-, 12-, and 13-digit GS1 check digits matching
/// `packages/shared/src/gs1.ts`. Non-numeric or other-length codes pass through.
pub fn has_invalid_gs1_check_digit(barcode: Option<&str>) -> bool {
    let code = barcode.map(str::trim).unwrap_or("");
    let len = code.len();
    if !(len == 8 || len == 12 || len == 13) || !code.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let bytes = code.as_bytes();
    let mut sum: u32 = 0;
    let mut weight: u32 = 3;
    for i in (0..len - 1).rev() {
        sum += u32::from(bytes[i] - b'0') * weight;
        weight = 4 - weight;
    }
    let expected = (10 - (sum % 10)) % 10;
    expected != u32::from(bytes[len - 1] - b'0')
}

pub fn normalize_barcode(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedProductPricing {
    pub cost: f64,
    pub price: f64,
    pub price2: f64,
    pub price3: f64,
    pub margin_percent1: f64,
    pub margin_percent2: f64,
    pub margin_percent3: f64,
    pub margin_amount1: f64,
    pub margin_amount2: f64,
    pub margin_amount3: f64,
}

fn calculate_tier_pricing(
    cost_raw: f64,
    price: Option<f64>,
    margin_percent: Option<f64>,
    margin_amount: Option<f64>,
) -> (f64, f64, f64) {
    let cost = round_money(cost_raw.max(0.0));
    if let Some(p_raw) = price {
        let p = round_money(p_raw.max(0.0));
        let m_amt = round_money((p - cost).max(0.0));
        let m_pct = if cost == 0.0 {
            0.0
        } else {
            round_money((m_amt / cost) * 100.0)
        };
        return (p, m_pct, m_amt);
    }
    if let Some(mp_raw) = margin_percent {
        let m_pct = round_money(mp_raw.max(0.0));
        let m_amt = round_money((cost * m_pct) / 100.0);
        let p = round_money(cost + m_amt);
        return (p, m_pct, m_amt);
    }
    if let Some(ma_raw) = margin_amount {
        let m_amt = round_money(ma_raw.max(0.0));
        let p = round_money(cost + m_amt);
        let m_pct = if cost == 0.0 {
            0.0
        } else {
            round_money((m_amt / cost) * 100.0)
        };
        return (p, m_pct, m_amt);
    }
    (cost, 0.0, 0.0)
}

#[allow(clippy::too_many_arguments)]
pub fn normalize_product_pricing(
    cost: f64,
    price: f64,
    price2: f64,
    price3: f64,
    margin_percent1: Option<f64>,
    margin_percent2: Option<f64>,
    margin_percent3: Option<f64>,
    margin_amount1: Option<f64>,
    margin_amount2: Option<f64>,
    margin_amount3: Option<f64>,
) -> NormalizedProductPricing {
    let (p1, mp1, ma1) = calculate_tier_pricing(cost, Some(price), margin_percent1, margin_amount1);
    let (p2, mp2, ma2) =
        calculate_tier_pricing(cost, Some(price2), margin_percent2, margin_amount2);
    let (p3, mp3, ma3) =
        calculate_tier_pricing(cost, Some(price3), margin_percent3, margin_amount3);
    NormalizedProductPricing {
        cost: round_money(cost.max(0.0)),
        price: p1,
        price2: p2,
        price3: p3,
        margin_percent1: mp1,
        margin_percent2: mp2,
        margin_percent3: mp3,
        margin_amount1: ma1,
        margin_amount2: ma2,
        margin_amount3: ma3,
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FractionPolicy {
    pub sell_by_fraction: bool,
    pub fraction_step: Option<f64>,
    pub fraction_minimum: Option<f64>,
}

fn is_positive_finite(v: Option<f64>) -> bool {
    v.is_some_and(|x| x.is_finite() && x > 0.0)
}

fn is_step_aligned(quantity: f64, step: f64) -> bool {
    let ratio = quantity / step;
    (ratio - ratio.round()).abs() < FRACTION_EPSILON
}

pub fn resolve_fraction_policy(
    sell_by_fraction: Option<bool>,
    fraction_step: Option<Option<f64>>,
    fraction_minimum: Option<Option<f64>>,
    existing: FractionPolicy,
) -> Result<FractionPolicy, ProductWriteError> {
    let sbf = sell_by_fraction.unwrap_or(existing.sell_by_fraction);
    let step = fraction_step.unwrap_or(existing.fraction_step);
    let min = fraction_minimum.unwrap_or(existing.fraction_minimum);

    if !sbf {
        return Ok(FractionPolicy {
            sell_by_fraction: false,
            fraction_step: None,
            fraction_minimum: None,
        });
    }
    if !is_positive_finite(step) {
        return Err(ProductWriteError::FractionStepRequired);
    }
    if !is_positive_finite(min) {
        return Err(ProductWriteError::FractionMinimumRequired);
    }
    let step_v = step.expect("checked positive");
    let min_v = min.expect("checked positive");
    if min_v < step_v {
        return Err(ProductWriteError::FractionMinimumBelowStep {
            fraction_step: step_v,
            fraction_minimum: min_v,
        });
    }
    if !is_step_aligned(min_v, step_v) {
        return Err(ProductWriteError::FractionMinimumNotAligned {
            fraction_step: step_v,
            fraction_minimum: min_v,
        });
    }
    Ok(FractionPolicy {
        sell_by_fraction: true,
        fraction_step: Some(step_v),
        fraction_minimum: Some(min_v),
    })
}

fn default_true() -> bool {
    true
}

fn default_classification() -> String {
    "otc".to_string()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductUnitAssignmentInput {
    pub unit_id: String,
    pub equivalence: f64,
    pub price: f64,
    #[serde(default)]
    pub price2: f64,
    #[serde(default)]
    pub price3: f64,
    #[serde(default)]
    pub is_base: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub barcode: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductProviderAssignmentInput {
    pub provider_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ProductTaxComponentInput {
    pub vat_rate_id: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PharmacyProductProfileInput {
    #[serde(default)]
    pub active_ingredient: Option<String>,
    #[serde(default)]
    pub generic_name: Option<String>,
    #[serde(default)]
    pub concentration: Option<String>,
    #[serde(default)]
    pub dosage_form: Option<String>,
    #[serde(default)]
    pub administration_route: Option<String>,
    #[serde(default)]
    pub presentation: Option<String>,
    #[serde(default)]
    pub doses_per_pack: Option<i64>,
    #[serde(default)]
    pub cum_code: Option<String>,
    #[serde(default)]
    pub manufacturer: Option<String>,
    #[serde(default)]
    pub authorization_holder: Option<String>,
    #[serde(default)]
    pub sanitary_registration: Option<String>,
    #[serde(default)]
    pub registration_expires_at: Option<String>,
    #[serde(default = "default_classification")]
    pub classification: String,
    #[serde(default)]
    pub storage_conditions: Option<String>,
    #[serde(default)]
    pub requires_cold_chain: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ProductMutationMeta<'a> {
    pub device_id: Option<&'a str>,
    pub operation_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateProductInput {
    pub name: String,
    pub sku: String,
    pub description: Option<String>,
    pub category_id: Option<String>,
    #[serde(default)]
    pub price: f64,
    #[serde(default)]
    pub price2: f64,
    #[serde(default)]
    pub price3: f64,
    #[serde(default)]
    pub cost: f64,
    #[serde(default)]
    pub margin_percent1: f64,
    #[serde(default)]
    pub margin_percent2: f64,
    #[serde(default)]
    pub margin_percent3: f64,
    #[serde(default)]
    pub margin_amount1: f64,
    #[serde(default)]
    pub margin_amount2: f64,
    #[serde(default)]
    pub margin_amount3: f64,
    #[serde(default)]
    pub tax_rate: f64,
    pub vat_rate_id: Option<String>,
    pub tax_components: Option<Vec<ProductTaxComponentInput>>,
    pub provider_id: Option<String>,
    pub provider_assignments: Option<Vec<ProductProviderAssignmentInput>>,
    pub location_id: Option<String>,
    #[serde(default)]
    pub initial_cost: f64,
    #[serde(default)]
    pub stock: f64,
    #[serde(default)]
    pub min_stock: f64,
    #[serde(default)]
    pub sell_by_fraction: bool,
    pub fraction_step: Option<f64>,
    pub fraction_minimum: Option<f64>,
    #[serde(default = "default_true")]
    pub tracks_stock: bool,
    #[serde(default)]
    pub tracks_lots: bool,
    #[serde(default)]
    pub tracks_serials: bool,
    #[serde(default)]
    pub is_returnable_container: bool,
    #[serde(default)]
    pub returnable_deposit_amount: f64,
    #[serde(default = "default_true")]
    pub is_active: bool,
    pub barcode: Option<String>,
    pub image_url: Option<String>,
    pub unit_assignments: Option<Vec<ProductUnitAssignmentInput>>,
    pub pharmacy: Option<PharmacyProductProfileInput>,
    pub site_id: Option<String>,
}

fn deserialize_tri_str<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn deserialize_tri_f64<'de, D>(deserializer: D) -> Result<Option<Option<f64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn deserialize_tri_pharmacy<'de, D>(
    deserializer: D,
) -> Result<Option<Option<PharmacyProductProfileInput>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateProductInput {
    pub id: String,
    pub version: i64,
    pub name: Option<String>,
    pub sku: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub description: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub category_id: Option<Option<String>>,
    pub price: Option<f64>,
    pub price2: Option<f64>,
    pub price3: Option<f64>,
    pub cost: Option<f64>,
    pub margin_percent1: Option<f64>,
    pub margin_percent2: Option<f64>,
    pub margin_percent3: Option<f64>,
    pub margin_amount1: Option<f64>,
    pub margin_amount2: Option<f64>,
    pub margin_amount3: Option<f64>,
    pub tax_rate: Option<f64>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub vat_rate_id: Option<Option<String>>,
    pub tax_components: Option<Vec<ProductTaxComponentInput>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub provider_id: Option<Option<String>>,
    pub provider_assignments: Option<Vec<ProductProviderAssignmentInput>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub location_id: Option<Option<String>>,
    pub initial_cost: Option<f64>,
    pub stock: Option<f64>,
    pub min_stock: Option<f64>,
    pub sell_by_fraction: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_tri_f64")]
    pub fraction_step: Option<Option<f64>>,
    #[serde(default, deserialize_with = "deserialize_tri_f64")]
    pub fraction_minimum: Option<Option<f64>>,
    pub tracks_stock: Option<bool>,
    pub tracks_lots: Option<bool>,
    pub tracks_serials: Option<bool>,
    pub is_returnable_container: Option<bool>,
    pub returnable_deposit_amount: Option<f64>,
    pub is_active: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub barcode: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub image_url: Option<Option<String>>,
    pub unit_assignments: Option<Vec<ProductUnitAssignmentInput>>,
    #[serde(default, deserialize_with = "deserialize_tri_pharmacy")]
    pub pharmacy: Option<Option<PharmacyProductProfileInput>>,
}

#[derive(Debug)]
pub enum ProductWriteError {
    NotFound,
    StaleVersion {
        expected: i64,
    },
    SkuConflict,
    BarcodeCheckDigitInvalid,
    BarcodeConflict {
        barcode: String,
    },
    ServiceRequiresZeroStock,
    VatRateNotFound,
    CategoryNotFound,
    LocationNotFound,
    SiteNotFound,
    SiteInactive,
    OpeningStockSiteRequired,
    FractionStepRequired,
    FractionMinimumRequired,
    FractionMinimumBelowStep {
        fraction_step: f64,
        fraction_minimum: f64,
    },
    FractionMinimumNotAligned {
        fraction_step: f64,
        fraction_minimum: f64,
    },
    InventoryValueChanged,
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Db(DbError),
}

impl From<DbError> for ProductWriteError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for ProductWriteError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

impl From<InventoryWriteError> for ProductWriteError {
    fn from(e: InventoryWriteError) -> Self {
        match e {
            InventoryWriteError::NotFound(_) => Self::NotFound,
            InventoryWriteError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code,
                message,
                details,
            },
            InventoryWriteError::Forbidden {
                error_code,
                message,
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details: None,
            },
            InventoryWriteError::Conflict {
                error_code,
                message,
            } => Self::Conflict {
                error_code: Some(error_code),
                message,
                details: None,
            },
            InventoryWriteError::ValueInvalid(_) => Self::Conflict {
                error_code: Some("INVENTORY_VALUE_INVALID"),
                message: "Inventory carrying value is outside the exact supported range"
                    .to_string(),
                details: None,
            },
            InventoryWriteError::Db(db_err) => Self::Db(db_err),
        }
    }
}

pub(crate) fn assert_unique_product_barcode_in_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    exclude_product_id: Option<&str>,
    barcode: Option<&str>,
) -> Result<(), ProductWriteError> {
    let Some(code) = normalize_barcode(barcode) else {
        return Ok(());
    };
    let prod_conflict: Option<String> = if let Some(excl) = exclude_product_id {
        tx.query_row(
            "SELECT barcode FROM products
             WHERE tenant_id = ?1 AND is_active = 1 AND id != ?2 AND barcode = ?3
             LIMIT 1",
            params![tenant_id, excl, code],
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT barcode FROM products
             WHERE tenant_id = ?1 AND is_active = 1 AND barcode = ?2
             LIMIT 1",
            params![tenant_id, code],
            |r| r.get(0),
        )
        .optional()?
    };
    if let Some(bc) = prod_conflict {
        return Err(ProductWriteError::BarcodeConflict { barcode: bc });
    }

    let pkg_conflict: Option<String> = if let Some(excl) = exclude_product_id {
        tx.query_row(
            "SELECT uxp.barcode
             FROM unit_x_product uxp
             INNER JOIN products p ON p.id = uxp.product_id
             WHERE p.tenant_id = ?1 AND p.is_active = 1 AND p.id != ?2 AND uxp.barcode = ?3
             LIMIT 1",
            params![tenant_id, excl, code],
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT uxp.barcode
             FROM unit_x_product uxp
             INNER JOIN products p ON p.id = uxp.product_id
             WHERE p.tenant_id = ?1 AND p.is_active = 1 AND uxp.barcode = ?2
             LIMIT 1",
            params![tenant_id, code],
            |r| r.get(0),
        )
        .optional()?
    };
    if let Some(bc) = pkg_conflict {
        return Err(ProductWriteError::BarcodeConflict { barcode: bc });
    }
    Ok(())
}

fn assert_unique_product_barcodes_in_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    exclude_product_id: Option<&str>,
    product_barcode: Option<&str>,
    unit_assignments: &[ProductUnitAssignmentInput],
) -> Result<(), ProductWriteError> {
    let mut seen = HashSet::new();
    let mut codes = Vec::new();
    if let Some(bc) = normalize_barcode(product_barcode)
        && seen.insert(bc.clone())
    {
        codes.push(bc);
    }
    for assignment in unit_assignments {
        if let Some(bc) = normalize_barcode(assignment.barcode.as_deref())
            && seen.insert(bc.clone())
        {
            codes.push(bc);
        }
    }
    for code in &codes {
        assert_unique_product_barcode_in_tx(
            tx,
            tenant_id,
            exclude_product_id,
            Some(code.as_str()),
        )?;
    }
    Ok(())
}

fn resolve_tax_rate(
    conn: &Connection,
    tenant_id: &str,
    vat_rate_id: Option<&str>,
    fallback_tax_rate: f64,
    fallback_tax_kind: &str,
) -> Result<(Option<String>, f64, String), ProductWriteError> {
    let Some(vid) = vat_rate_id.filter(|s| !s.is_empty()) else {
        return Ok((None, fallback_tax_rate, fallback_tax_kind.to_string()));
    };
    let row: Option<(String, f64, String)> = conn
        .query_row(
            "SELECT id, rate, kind FROM vat_rates WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![vid, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, rate, kind)) = row else {
        return Err(ProductWriteError::VatRateNotFound);
    };
    Ok((Some(id), rate, kind))
}

fn resolve_category_id(
    conn: &Connection,
    tenant_id: &str,
    category_id: Option<&str>,
) -> Result<Option<String>, ProductWriteError> {
    let Some(cid) = category_id.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM categories WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![cid, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    found.ok_or(ProductWriteError::CategoryNotFound).map(Some)
}

fn resolve_location_id(
    conn: &Connection,
    tenant_id: &str,
    location_id: Option<&str>,
) -> Result<Option<String>, ProductWriteError> {
    let Some(lid) = location_id.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let found: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT id, is_active FROM locations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![lid, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match found {
        Some((id, is_active)) if is_active != Some(0) => Ok(Some(id)),
        _ => Err(ProductWriteError::LocationNotFound),
    }
}

pub(crate) fn get_or_create_default_unit_id_in_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    now: &str,
) -> Result<String, ProductWriteError> {
    let mut stmt =
        tx.prepare("SELECT id, abbreviation, is_active FROM units WHERE tenant_id = ?1")?;
    let units: Vec<(String, String, Option<i64>)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if let Some((id, _, _)) = units
        .iter()
        .find(|(_, abbr, act)| abbr == "UND" && *act != Some(0))
    {
        return Ok(id.clone());
    }
    if let Some((id, _, _)) = units.iter().find(|(_, _, act)| *act != Some(0)) {
        return Ok(id.clone());
    }

    let created_id = nanoid_21();
    tx.execute(
        "INSERT INTO units (id, tenant_id, name, abbreviation, is_active, created_at, updated_at)
         VALUES (?1, ?2, 'Unidad', 'UND', 1, ?3, ?3)",
        params![created_id, tenant_id, now],
    )?;
    Ok(created_id)
}

fn find_default_unit_id(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Option<String>, ProductWriteError> {
    let mut stmt =
        conn.prepare("SELECT id, abbreviation, is_active FROM units WHERE tenant_id = ?1")?;
    let units: Vec<(String, String, Option<i64>)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if let Some((id, _, _)) = units
        .iter()
        .find(|(_, abbr, act)| abbr == "UND" && *act != Some(0))
    {
        return Ok(Some(id.clone()));
    }
    if let Some((id, _, _)) = units.iter().find(|(_, _, act)| *act != Some(0)) {
        return Ok(Some(id.clone()));
    }
    Ok(None)
}

fn get_primary_site_id_in_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
) -> Result<Option<String>, ProductWriteError> {
    Ok(tx
        .query_row(
            "SELECT id FROM sites
             WHERE tenant_id = ?1 AND is_active = 1
             ORDER BY created_at ASC, id ASC
             LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?)
}

pub(crate) fn legacy_component_key(
    vat_rate_id: Option<&str>,
    tax_kind: &str,
    tax_rate: f64,
) -> String {
    match vat_rate_id {
        Some(vid) => format!("vat:{vid}"),
        None => format!("legacy:{tax_kind}:{tax_rate:.6}"),
    }
}

// ============================================================================
// Units, Providers, Tax Components, and Pharmacy helpers
// ============================================================================

fn validate_unit_assignments(
    input: &[ProductUnitAssignmentInput],
    product_barcode: Option<&str>,
    previous_barcodes: Option<&HashSet<String>>,
) -> Result<(), ProductWriteError> {
    let base_assignments: Vec<&ProductUnitAssignmentInput> =
        input.iter().filter(|a| a.is_base).collect();
    if base_assignments.len() != 1 {
        return Err(ProductWriteError::BadRequest {
            error_code: None,
            message: "Exactly one product unit must be marked as base".to_string(),
            details: None,
        });
    }
    if (base_assignments[0].equivalence - 1.0).abs() > f64::EPSILON {
        return Err(ProductWriteError::BadRequest {
            error_code: None,
            message: "The base unit must use an equivalence of 1".to_string(),
            details: None,
        });
    }

    let mut unit_ids = HashSet::with_capacity(input.len());
    for assignment in input {
        if !unit_ids.insert(assignment.unit_id.as_str()) {
            return Err(ProductWriteError::Conflict {
                error_code: None,
                message: "Each unit can only be assigned once per product".to_string(),
                details: None,
            });
        }
    }

    let product_bc_trimmed = product_barcode.map(str::trim);
    let mut assigned_barcodes = HashSet::new();
    for assignment in input {
        let Some(bc) = assignment
            .barcode
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        if !previous_barcodes.is_some_and(|prev| prev.contains(bc))
            && has_invalid_gs1_check_digit(Some(bc))
        {
            return Err(ProductWriteError::BarcodeCheckDigitInvalid);
        }
        if !assigned_barcodes.insert(bc.to_string()) {
            return Err(ProductWriteError::Conflict {
                error_code: None,
                message: "Each packaging barcode must be unique within a product".to_string(),
                details: None,
            });
        }
        if !assignment.is_base && product_bc_trimmed == Some(bc) {
            return Err(ProductWriteError::Conflict {
                error_code: None,
                message: "A packaging barcode cannot equal the product barcode".to_string(),
                details: None,
            });
        }
    }
    Ok(())
}

fn resolve_unit_assignments(
    conn: &Connection,
    tenant_id: &str,
    input: &[ProductUnitAssignmentInput],
    product_barcode: Option<&str>,
    previous_barcodes: Option<&HashSet<String>>,
) -> Result<Vec<ProductUnitAssignmentInput>, ProductWriteError> {
    validate_unit_assignments(input, product_barcode, previous_barcodes)?;

    let mut stmt = conn.prepare("SELECT id, is_active FROM units WHERE tenant_id = ?1")?;
    let unit_map: HashMap<String, Option<i64>> = stmt
        .query_map(params![tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<HashMap<_, _>, _>>()?;

    for assignment in input {
        match unit_map.get(&assignment.unit_id) {
            Some(is_active) if *is_active != Some(0) => {}
            _ => {
                return Err(ProductWriteError::BadRequest {
                    error_code: None,
                    message: "One of the selected units was not found or is inactive".to_string(),
                    details: None,
                });
            }
        }
    }

    Ok(input
        .iter()
        .map(|a| ProductUnitAssignmentInput {
            unit_id: a.unit_id.clone(),
            equivalence: a.equivalence,
            price: round_money(a.price),
            price2: round_money(a.price2),
            price3: round_money(a.price3),
            is_base: a.is_base,
            barcode: a.barcode.clone(),
        })
        .collect())
}

fn get_existing_unit_assignments(
    conn: &Connection,
    product_id: &str,
) -> Result<Vec<ProductUnitAssignmentInput>, ProductWriteError> {
    let mut stmt = conn.prepare(
        "SELECT unit_id, equivalence, price, price2, price3, is_base, barcode
         FROM unit_x_product
         WHERE product_id = ?1",
    )?;
    let rows = stmt
        .query_map(params![product_id], |r| {
            Ok(ProductUnitAssignmentInput {
                unit_id: r.get(0)?,
                equivalence: r.get(1)?,
                price: r.get(2)?,
                price2: r.get(3)?,
                price3: r.get(4)?,
                is_base: r.get::<_, i64>(5)? != 0,
                barcode: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn replace_unit_assignments_in_tx(
    tx: &Transaction<'_>,
    product_id: &str,
    assignments: &[ProductUnitAssignmentInput],
    now: &str,
    skip_delete: bool,
) -> Result<(), ProductWriteError> {
    if !skip_delete {
        tx.execute(
            "DELETE FROM unit_x_product WHERE product_id = ?1",
            params![product_id],
        )?;
    }
    for assignment in assignments {
        let barcode = normalize_barcode(assignment.barcode.as_deref());
        tx.execute(
            "INSERT INTO unit_x_product (
                id, product_id, unit_id, equivalence, price, price2, price3,
                is_base, barcode, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
            params![
                nanoid_21(),
                product_id,
                assignment.unit_id,
                assignment.equivalence,
                assignment.price,
                assignment.price2,
                assignment.price3,
                i64::from(assignment.is_base),
                barcode,
                now,
            ],
        )?;
    }
    Ok(())
}

struct NormalizedProviderState {
    provider_id: Option<String>,
    provider_assignments: Vec<ProductProviderAssignmentInput>,
}

fn dedup_preserve_order(ids: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in ids {
        if seen.insert(id.clone()) {
            out.push(id);
        }
    }
    out
}

fn normalize_provider_state(
    provider_id: Option<Option<&str>>,
    provider_assignments: Option<&[ProductProviderAssignmentInput]>,
    existing_provider_ids: &[String],
) -> Option<NormalizedProviderState> {
    if provider_assignments.is_none() && provider_id.is_none() {
        return None;
    }

    if let Some(assignments) = provider_assignments {
        let submitted: Vec<String> = assignments.iter().map(|a| a.provider_id.clone()).collect();
        let pid = provider_id.flatten().filter(|s| !s.is_empty());
        let normalized: Vec<String> = if let Some(primary) = pid {
            let mut v = Vec::with_capacity(submitted.len() + 1);
            v.push(primary.to_string());
            for candidate in submitted {
                if candidate != primary {
                    v.push(candidate);
                }
            }
            v
        } else {
            submitted
        };
        let unique = dedup_preserve_order(normalized);
        return Some(NormalizedProviderState {
            provider_id: unique.first().cloned(),
            provider_assignments: unique
                .into_iter()
                .map(|id| ProductProviderAssignmentInput { provider_id: id })
                .collect(),
        });
    }

    let pid = provider_id.flatten().filter(|s| !s.is_empty());
    let Some(primary) = pid else {
        return Some(NormalizedProviderState {
            provider_id: None,
            provider_assignments: Vec::new(),
        });
    };

    let mut combined = Vec::with_capacity(existing_provider_ids.len() + 1);
    combined.push(primary.to_string());
    for candidate in existing_provider_ids {
        if candidate != primary {
            combined.push(candidate.clone());
        }
    }
    let unique = dedup_preserve_order(combined);
    Some(NormalizedProviderState {
        provider_id: unique.first().cloned(),
        provider_assignments: unique
            .into_iter()
            .map(|id| ProductProviderAssignmentInput { provider_id: id })
            .collect(),
    })
}

fn resolve_provider_assignments(
    conn: &Connection,
    tenant_id: &str,
    input: &[ProductProviderAssignmentInput],
) -> Result<Vec<ProductProviderAssignmentInput>, ProductWriteError> {
    let mut seen = HashSet::with_capacity(input.len());
    for assignment in input {
        if !seen.insert(assignment.provider_id.as_str()) {
            return Err(ProductWriteError::Conflict {
                error_code: None,
                message: "Each provider can only be assigned once per product".to_string(),
                details: None,
            });
        }
    }

    let mut stmt = conn.prepare("SELECT id, is_active FROM providers WHERE tenant_id = ?1")?;
    let provider_map: HashMap<String, Option<i64>> = stmt
        .query_map(params![tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<HashMap<_, _>, _>>()?;

    for assignment in input {
        match provider_map.get(&assignment.provider_id) {
            Some(is_active) if *is_active != Some(0) => {}
            _ => {
                return Err(ProductWriteError::BadRequest {
                    error_code: None,
                    message: "One of the selected providers was not found or is inactive"
                        .to_string(),
                    details: None,
                });
            }
        }
    }

    Ok(input.to_vec())
}

fn get_existing_provider_assignments(
    conn: &Connection,
    product_id: &str,
) -> Result<Vec<String>, ProductWriteError> {
    let mut stmt =
        conn.prepare("SELECT provider_id FROM product_x_provider WHERE product_id = ?1")?;
    let rows = stmt
        .query_map(params![product_id], |r| r.get(0))?
        .collect::<Result<Vec<String>, _>>()?;
    Ok(rows)
}

fn replace_provider_assignments_in_tx(
    tx: &Transaction<'_>,
    product_id: &str,
    assignments: &[ProductProviderAssignmentInput],
    now: &str,
) -> Result<(), ProductWriteError> {
    tx.execute(
        "DELETE FROM product_x_provider WHERE product_id = ?1",
        params![product_id],
    )?;
    for assignment in assignments {
        tx.execute(
            "INSERT INTO product_x_provider (
                id, product_id, provider_id, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![nanoid_21(), product_id, assignment.provider_id, now],
        )?;
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct TaxComponentDef {
    #[serde(skip_serializing_if = "Option::is_none")]
    product_id: Option<String>,
    component_key: String,
    vat_rate_id: Option<String>,
    tax_kind: String,
    tax_rate: f64,
    position: i64,
}

fn legacy_tax_component(
    vat_rate_id: Option<String>,
    tax_kind: String,
    tax_rate: f64,
) -> TaxComponentDef {
    let component_key = legacy_component_key(vat_rate_id.as_deref(), &tax_kind, tax_rate);
    TaxComponentDef {
        product_id: None,
        component_key,
        vat_rate_id,
        tax_kind,
        tax_rate,
        position: 0,
    }
}

fn assert_component_count_and_uniqueness(
    components: &[TaxComponentDef],
) -> Result<(), ProductWriteError> {
    if components.is_empty() || components.len() > MAX_TAX_COMPONENTS_PER_LINE {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("TAX_COMPONENTS_INVALID"),
            message: format!(
                "A line requires between one and {MAX_TAX_COMPONENTS_PER_LINE} tax components"
            ),
            details: Some(json!({ "componentCount": components.len() })),
        });
    }
    let mut keys = HashSet::with_capacity(components.len());
    for comp in components {
        if !comp.tax_rate.is_finite()
            || !(0.0..=100.0).contains(&comp.tax_rate)
            || !keys.insert(comp.component_key.as_str())
        {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("TAX_COMPONENTS_INVALID"),
                message: "Tax components must be unique and use rates between zero and one hundred"
                    .to_string(),
                details: Some(json!({
                    "componentKey": comp.component_key,
                    "taxRate": comp.tax_rate,
                })),
            });
        }
    }
    Ok(())
}

fn summarize_tax_components(
    components: &[TaxComponentDef],
) -> Result<(Option<String>, String, f64), ProductWriteError> {
    assert_component_count_and_uniqueness(components)?;
    let primary = &components[0];
    let total_rate: f64 = components.iter().map(|c| c.tax_rate).sum();
    Ok((
        primary.vat_rate_id.clone(),
        primary.tax_kind.clone(),
        total_rate,
    ))
}

fn resolve_tax_component_inputs(
    conn: &Connection,
    tenant_id: &str,
    inputs: &[ProductTaxComponentInput],
) -> Result<Vec<TaxComponentDef>, ProductWriteError> {
    if inputs.is_empty() || inputs.len() > MAX_TAX_COMPONENTS_PER_LINE {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("TAX_COMPONENTS_INVALID"),
            message: format!(
                "A line requires between one and {MAX_TAX_COMPONENTS_PER_LINE} tax components"
            ),
            details: Some(json!({ "componentCount": inputs.len() })),
        });
    }
    let mut seen = HashSet::with_capacity(inputs.len());
    for inp in inputs {
        if !seen.insert(inp.vat_rate_id.as_str()) {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("TAX_COMPONENTS_INVALID"),
                message: "Tax components must be unique".to_string(),
                details: None,
            });
        }
    }

    let mut stmt =
        conn.prepare("SELECT id, kind, rate, is_active FROM vat_rates WHERE tenant_id = ?1")?;
    let by_id: HashMap<String, (String, f64, Option<i64>)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))
        })?
        .collect::<Result<HashMap<_, _>, _>>()?;

    let mut resolved = Vec::with_capacity(inputs.len());
    for (idx, inp) in inputs.iter().enumerate() {
        let Some((kind, rate, is_active)) = by_id.get(&inp.vat_rate_id) else {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("TAX_COMPONENTS_INVALID"),
                message: "Selected tax component was not found or is inactive".to_string(),
                details: Some(json!({ "vatRateId": inp.vat_rate_id })),
            });
        };
        if *is_active == Some(0) {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("TAX_COMPONENTS_INVALID"),
                message: "Selected tax component was not found or is inactive".to_string(),
                details: Some(json!({ "vatRateId": inp.vat_rate_id })),
            });
        }
        resolved.push(TaxComponentDef {
            product_id: None,
            component_key: format!("vat:{}", inp.vat_rate_id),
            vat_rate_id: Some(inp.vat_rate_id.clone()),
            tax_kind: kind.clone(),
            tax_rate: *rate,
            position: idx as i64,
        });
    }
    assert_component_count_and_uniqueness(&resolved)?;
    Ok(resolved)
}

fn get_existing_tax_components(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
) -> Result<Vec<TaxComponentDef>, ProductWriteError> {
    let mut stmt = conn.prepare(
        "SELECT component_key, vat_rate_id, tax_kind, tax_rate, position
         FROM product_tax_components
         WHERE tenant_id = ?1 AND product_id = ?2
         ORDER BY position ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, product_id], |r| {
            Ok(TaxComponentDef {
                product_id: Some(product_id.to_string()),
                component_key: r.get(0)?,
                vat_rate_id: r.get(1)?,
                tax_kind: r.get(2)?,
                tax_rate: r.get(3)?,
                position: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn replace_product_tax_components_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    product_id: &str,
    components: &[TaxComponentDef],
    now: &str,
    skip_delete: bool,
) -> Result<(), ProductWriteError> {
    assert_component_count_and_uniqueness(components)?;
    if !skip_delete {
        tx.execute(
            "DELETE FROM product_tax_components WHERE tenant_id = ?1 AND product_id = ?2",
            params![tenant_id, product_id],
        )?;
    }
    for (position, comp) in components.iter().enumerate() {
        tx.execute(
            "INSERT INTO product_tax_components (
                id, tenant_id, product_id, component_key, vat_rate_id,
                tax_kind, tax_rate, position, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
            params![
                nanoid_21(),
                tenant_id,
                product_id,
                comp.component_key,
                comp.vat_rate_id,
                comp.tax_kind,
                comp.tax_rate,
                position as i64,
                now,
            ],
        )?;
    }
    Ok(())
}

// ============================================================================
// Pharmacy profile persistence & transition guards
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredPharmacyProfile {
    product_id: String,
    tenant_id: String,
    active_ingredient: Option<String>,
    generic_name: Option<String>,
    concentration: Option<String>,
    dosage_form: Option<String>,
    administration_route: Option<String>,
    presentation: Option<String>,
    doses_per_pack: Option<i64>,
    cum_code: Option<String>,
    manufacturer: Option<String>,
    authorization_holder: Option<String>,
    sanitary_registration: Option<String>,
    sanitary_registration_normalized: Option<String>,
    registration_expires_at: Option<String>,
    classification: String,
    storage_conditions: Option<String>,
    requires_cold_chain: bool,
    created_at: String,
    updated_at: String,
}

fn read_pharmacy_profile(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
) -> Result<Option<StoredPharmacyProfile>, ProductWriteError> {
    Ok(conn
        .query_row(
            "SELECT product_id, tenant_id, active_ingredient, generic_name, concentration,
                    dosage_form, administration_route, presentation, doses_per_pack, cum_code,
                    manufacturer, authorization_holder, sanitary_registration,
                    sanitary_registration_normalized, registration_expires_at,
                    classification, storage_conditions, requires_cold_chain,
                    created_at, updated_at
             FROM pharmacy_product_profiles
             WHERE tenant_id = ?1 AND product_id = ?2
             LIMIT 1",
            params![tenant_id, product_id],
            |r| {
                Ok(StoredPharmacyProfile {
                    product_id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    active_ingredient: r.get(2)?,
                    generic_name: r.get(3)?,
                    concentration: r.get(4)?,
                    dosage_form: r.get(5)?,
                    administration_route: r.get(6)?,
                    presentation: r.get(7)?,
                    doses_per_pack: r.get(8)?,
                    cum_code: r.get(9)?,
                    manufacturer: r.get(10)?,
                    authorization_holder: r.get(11)?,
                    sanitary_registration: r.get(12)?,
                    sanitary_registration_normalized: r.get(13)?,
                    registration_expires_at: r.get(14)?,
                    classification: r.get(15)?,
                    storage_conditions: r.get(16)?,
                    requires_cold_chain: r.get::<_, i64>(17)? != 0,
                    created_at: r.get(18)?,
                    updated_at: r.get(19)?,
                })
            },
        )
        .optional()?)
}

fn pharmacy_profile_matches(
    existing: Option<&StoredPharmacyProfile>,
    next: Option<&PharmacyProductProfileInput>,
) -> bool {
    match (existing, next) {
        (None, None) => true,
        (Some(ex), Some(nx)) => {
            let next_norm_reg = nx
                .sanitary_registration
                .as_deref()
                .map(normalize_sanitary_registration);
            ex.active_ingredient == nx.active_ingredient
                && ex.generic_name == nx.generic_name
                && ex.concentration == nx.concentration
                && ex.dosage_form == nx.dosage_form
                && ex.administration_route == nx.administration_route
                && ex.presentation == nx.presentation
                && ex.doses_per_pack == nx.doses_per_pack
                && ex.cum_code == nx.cum_code
                && ex.manufacturer == nx.manufacturer
                && ex.authorization_holder == nx.authorization_holder
                && ex.sanitary_registration == nx.sanitary_registration
                && ex.sanitary_registration_normalized == next_norm_reg
                && ex.registration_expires_at == nx.registration_expires_at
                && ex.classification == nx.classification
                && ex.storage_conditions == nx.storage_conditions
                && ex.requires_cold_chain == nx.requires_cold_chain
        }
        _ => false,
    }
}

fn classification_rank(classification: &str) -> i32 {
    match classification {
        "otc" => 0,
        "prescription" => 1,
        "controlled" => 2,
        _ => -1,
    }
}

fn assert_pharmacy_inventory_policy(
    has_profile: bool,
    tracks_stock: bool,
    tracks_lots: bool,
    tracks_serials: bool,
) -> Result<(), ProductWriteError> {
    if !has_profile {
        return Ok(());
    }
    if !tracks_stock || !tracks_lots || tracks_serials {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PHARMACY_PRODUCT_LOT_TRACKING_REQUIRED"),
            message: "A pharmacy medicine must use stock and lot tracking without serial tracking"
                .to_string(),
            details: None,
        });
    }
    Ok(())
}

struct PharmacyTransitionState {
    has_open_draft: bool,
    has_lot_history: bool,
    has_evidence_history: bool,
    active_recall_scopes: Vec<String>,
}

fn get_pharmacy_transition_state(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    sanitary_registration: Option<&str>,
) -> Result<PharmacyTransitionState, ProductWriteError> {
    let has_open_draft: Option<String> = conn
        .query_row(
            "SELECT si.id FROM sale_items si
             INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
             WHERE si.product_id = ?2 AND s.status = 'draft'
             LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    let has_lot_history: Option<String> = conn
        .query_row(
            "SELECT id FROM inventory_lots
             WHERE tenant_id = ?1 AND product_id = ?2
             LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    let has_evidence_history: Option<String> = conn
        .query_row(
            "SELECT id FROM pharmacy_prescription_evidence
             WHERE tenant_id = ?1 AND product_id = ?2
             LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;

    let norm_reg = sanitary_registration
        .filter(|s| !s.trim().is_empty())
        .map(normalize_sanitary_registration);
    let active_recall_scopes: Vec<String> = if let Some(ref reg) = norm_reg {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT scope_type FROM pharmacy_recalls
             WHERE tenant_id = ?1 AND status = 'active'
               AND ((scope_type = 'product' AND product_id = ?2)
                 OR (scope_type = 'sanitary_registration' AND sanitary_registration = ?3))
             LIMIT 2",
        )?;
        stmt.query_map(params![tenant_id, product_id, reg], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    } else {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT scope_type FROM pharmacy_recalls
             WHERE tenant_id = ?1 AND status = 'active'
               AND scope_type = 'product' AND product_id = ?2
             LIMIT 2",
        )?;
        stmt.query_map(params![tenant_id, product_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };

    Ok(PharmacyTransitionState {
        has_open_draft: has_open_draft.is_some(),
        has_lot_history: has_lot_history.is_some(),
        has_evidence_history: has_evidence_history.is_some(),
        active_recall_scopes,
    })
}

struct PharmacyIdentitySummary<'a> {
    classification: &'a str,
    sanitary_registration: Option<&'a str>,
    requires_cold_chain: bool,
}

fn assert_pharmacy_profile_transition_allowed(
    existing: Option<PharmacyIdentitySummary<'_>>,
    next: Option<PharmacyIdentitySummary<'_>>,
    current_stock: f64,
    state: &PharmacyTransitionState,
) -> Result<(), ProductWriteError> {
    let stock_not_empty = !current_stock.is_finite() || current_stock.abs() > STOCK_EPSILON;
    let Some(ex) = existing else {
        if next.is_some()
            && (stock_not_empty
                || state.has_open_draft
                || state.has_lot_history
                || state.has_evidence_history)
        {
            return Err(ProductWriteError::Conflict {
                error_code: Some("PHARMACY_PRODUCT_PROFILE_LOCKED"),
                message:
                    "Existing inventory requires an explicit regulated pharmacy adoption workflow"
                        .to_string(),
                details: Some(json!({
                    "reason": "pharmacy_profile_adoption_required",
                    "currentStock": current_stock,
                    "hasOpenDraft": state.has_open_draft,
                    "hasLotHistory": state.has_lot_history,
                    "hasEvidenceHistory": state.has_evidence_history,
                })),
            });
        }
        return Ok(());
    };

    let prev_rank = classification_rank(ex.classification);
    let next_rank = next
        .as_ref()
        .map_or(-1, |n| classification_rank(n.classification));
    if next_rank < prev_rank && (stock_not_empty || state.has_open_draft) {
        return Err(ProductWriteError::Conflict {
            error_code: Some("PHARMACY_PRODUCT_PROFILE_LOCKED"),
            message:
                "A medicine with stock or an open draft cannot remove or relax its classification"
                    .to_string(),
            details: Some(json!({
                "reason": "classification_in_use",
                "previousClassification": ex.classification,
                "nextClassification": next.as_ref().map(|n| n.classification),
                "currentStock": current_stock,
                "hasOpenDraft": state.has_open_draft,
            })),
        });
    }

    if ex.requires_cold_chain
        && next.as_ref().is_some_and(|n| !n.requires_cold_chain)
        && (stock_not_empty || state.has_open_draft)
    {
        return Err(ProductWriteError::Conflict {
            error_code: Some("PHARMACY_PRODUCT_PROFILE_LOCKED"),
            message: "A medicine with stock or an open draft cannot remove cold-chain handling"
                .to_string(),
            details: Some(json!({
                "reason": "cold_chain_in_use",
                "currentStock": current_stock,
                "hasOpenDraft": state.has_open_draft,
            })),
        });
    }

    if !ex.requires_cold_chain
        && next.as_ref().is_some_and(|n| n.requires_cold_chain)
        && (stock_not_empty || state.has_open_draft)
    {
        return Err(ProductWriteError::Conflict {
            error_code: Some("PHARMACY_PRODUCT_PROFILE_LOCKED"),
            message: "Existing stock cannot acquire a cold-chain claim without an explicit regulated adoption workflow".to_string(),
            details: Some(json!({
                "reason": "cold_chain_adoption_required",
                "currentStock": current_stock,
                "hasOpenDraft": state.has_open_draft,
            })),
        });
    }

    let prev_reg = ex
        .sanitary_registration
        .filter(|s| !s.trim().is_empty())
        .map(normalize_sanitary_registration);
    let next_reg = next
        .as_ref()
        .and_then(|n| n.sanitary_registration)
        .filter(|s| !s.trim().is_empty())
        .map(normalize_sanitary_registration);

    if next.is_none() && state.has_lot_history {
        return Err(ProductWriteError::Conflict {
            error_code: Some("PHARMACY_PRODUCT_PROFILE_LOCKED"),
            message: "A medicine profile associated with lot history cannot be removed".to_string(),
            details: Some(json!({ "reason": "pharmacy_profile_has_lot_history" })),
        });
    }
    if next.is_none() && state.has_evidence_history {
        return Err(ProductWriteError::Conflict {
            error_code: Some("PHARMACY_PRODUCT_PROFILE_LOCKED"),
            message: "A medicine profile associated with prescription evidence cannot be removed"
                .to_string(),
            details: Some(json!({ "reason": "pharmacy_profile_has_evidence_history" })),
        });
    }

    if prev_reg.is_some()
        && prev_reg != next_reg
        && (state.has_lot_history || state.has_evidence_history)
    {
        let reason = if state.has_lot_history {
            "sanitary_registration_has_lot_history"
        } else {
            "sanitary_registration_has_evidence_history"
        };
        return Err(ProductWriteError::Conflict {
            error_code: Some("PHARMACY_PRODUCT_PROFILE_LOCKED"),
            message: "A sanitary registration associated with regulated history cannot be changed or removed".to_string(),
            details: Some(json!({
                "reason": reason,
                "previousSanitaryRegistration": prev_reg,
                "nextSanitaryRegistration": next_reg,
            })),
        });
    }

    let removes_under_recall = next.is_none() && !state.active_recall_scopes.is_empty();
    let changes_recalled_reg = prev_reg != next_reg
        && state
            .active_recall_scopes
            .iter()
            .any(|s| s == "sanitary_registration");
    if removes_under_recall || changes_recalled_reg {
        return Err(ProductWriteError::Conflict {
            error_code: Some("PHARMACY_PRODUCT_PROFILE_LOCKED"),
            message: "An active recall prevents changing the pharmacy identity it targets"
                .to_string(),
            details: Some(json!({
                "reason": "active_recall",
                "activeRecallScopes": state.active_recall_scopes,
                "previousSanitaryRegistration": prev_reg,
                "nextSanitaryRegistration": next_reg,
            })),
        });
    }

    Ok(())
}

fn replace_pharmacy_product_profile_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    product_id: &str,
    profile: Option<&PharmacyProductProfileInput>,
    now: &str,
) -> Result<(), ProductWriteError> {
    let existing: Option<String> = tx
        .query_row(
            "SELECT product_id FROM pharmacy_product_profiles
             WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;

    let Some(p) = profile else {
        if existing.is_some() {
            tx.execute(
                "DELETE FROM pharmacy_product_profiles
                 WHERE tenant_id = ?1 AND product_id = ?2",
                params![tenant_id, product_id],
            )?;
        }
        return Ok(());
    };

    let norm_reg = p
        .sanitary_registration
        .as_deref()
        .map(normalize_sanitary_registration);
    if existing.is_some() {
        tx.execute(
            "UPDATE pharmacy_product_profiles
             SET active_ingredient = ?1, generic_name = ?2, concentration = ?3,
                 dosage_form = ?4, administration_route = ?5, presentation = ?6,
                 doses_per_pack = ?7, cum_code = ?8, manufacturer = ?9,
                 authorization_holder = ?10, sanitary_registration = ?11,
                 sanitary_registration_normalized = ?12, registration_expires_at = ?13,
                 classification = ?14, storage_conditions = ?15,
                 requires_cold_chain = ?16, updated_at = ?17
             WHERE tenant_id = ?18 AND product_id = ?19",
            params![
                p.active_ingredient,
                p.generic_name,
                p.concentration,
                p.dosage_form,
                p.administration_route,
                p.presentation,
                p.doses_per_pack,
                p.cum_code,
                p.manufacturer,
                p.authorization_holder,
                p.sanitary_registration,
                norm_reg,
                p.registration_expires_at,
                p.classification,
                p.storage_conditions,
                i64::from(p.requires_cold_chain),
                now,
                tenant_id,
                product_id,
            ],
        )?;
    } else {
        tx.execute(
            "INSERT INTO pharmacy_product_profiles (
                product_id, tenant_id, active_ingredient, generic_name, concentration,
                dosage_form, administration_route, presentation, doses_per_pack, cum_code,
                manufacturer, authorization_holder, sanitary_registration,
                sanitary_registration_normalized, registration_expires_at,
                classification, storage_conditions, requires_cold_chain,
                created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9, ?10,
                ?11, ?12, ?13,
                ?14, ?15,
                ?16, ?17, ?18,
                ?19, ?19
             )",
            params![
                product_id,
                tenant_id,
                p.active_ingredient,
                p.generic_name,
                p.concentration,
                p.dosage_form,
                p.administration_route,
                p.presentation,
                p.doses_per_pack,
                p.cum_code,
                p.manufacturer,
                p.authorization_holder,
                p.sanitary_registration,
                norm_reg,
                p.registration_expires_at,
                p.classification,
                p.storage_conditions,
                i64::from(p.requires_cold_chain),
                now,
            ],
        )?;
    }
    Ok(())
}

// ============================================================================
// Tracking, bundle, BOM, and valuation rebase guards
// ============================================================================

fn assert_create_lot_tracking_policy(
    tracks_lots: bool,
    stock: f64,
) -> Result<(), ProductWriteError> {
    if tracks_lots && !is_zero_stock(stock) {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_LOT_TRACKING_REQUIRES_ZERO_STOCK"),
            message: "Lot tracking can only be enabled when product stock is zero".to_string(),
            details: None,
        });
    }
    Ok(())
}

fn assert_create_stock_tracking_policy(
    tracks_stock: bool,
    tracks_lots: bool,
    tracks_serials: bool,
    stock: f64,
) -> Result<(), ProductWriteError> {
    if tracks_stock {
        return Ok(());
    }
    if tracks_lots || tracks_serials {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_SERVICE_TRACKING_CONFLICT"),
            message: "A service item cannot track lots or serial numbers".to_string(),
            details: None,
        });
    }
    if !is_zero_stock(stock) {
        return Err(ProductWriteError::ServiceRequiresZeroStock);
    }
    Ok(())
}

fn assert_create_serial_tracking_policy(
    tracks_serials: bool,
    tracks_lots: bool,
    sell_by_fraction: bool,
    unit_equivalences: &[f64],
    stock: f64,
) -> Result<(), ProductWriteError> {
    if !tracks_serials {
        return Ok(());
    }
    if !is_zero_stock(stock) {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_TRACKING_REQUIRES_ZERO_STOCK"),
            message: "Serial tracking can only be enabled when product stock is zero".to_string(),
            details: None,
        });
    }
    if tracks_lots || sell_by_fraction {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_TRACKING_CONFLICT"),
            message: "Serial tracking cannot be combined with lot or fractional tracking"
                .to_string(),
            details: None,
        });
    }
    if unit_equivalences.iter().any(|eq| !is_zero_stock(*eq - 1.0)) {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_UNIT_EQUIVALENCE_REQUIRED"),
            message:
                "Every sale unit for a serialized product must represent exactly one base unit"
                    .to_string(),
            details: None,
        });
    }
    Ok(())
}

fn assert_bundle_inventory_policy(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    next_tracks_stock: bool,
    next_tracks_lots: bool,
    next_tracks_serials: bool,
) -> Result<(), ProductWriteError> {
    if next_tracks_stock || next_tracks_lots || next_tracks_serials {
        let is_bundle: Option<String> = conn
            .query_row(
                "SELECT id FROM product_bundle_components
                 WHERE tenant_id = ?1 AND bundle_product_id = ?2 LIMIT 1",
                params![tenant_id, product_id],
                |r| r.get(0),
            )
            .optional()?;
        if is_bundle.is_some() {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("PRODUCT_BUNDLE_TRACKS_STOCK"),
                message: "A combo sells through its components and cannot track its own stock"
                    .to_string(),
                details: Some(json!({ "productId": product_id })),
            });
        }
    }
    if next_tracks_lots || next_tracks_serials {
        let is_component: Option<String> = conn
            .query_row(
                "SELECT id FROM product_bundle_components
                 WHERE tenant_id = ?1 AND component_product_id = ?2 LIMIT 1",
                params![tenant_id, product_id],
                |r| r.get(0),
            )
            .optional()?;
        if is_component.is_some() {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("PRODUCT_BUNDLE_COMPONENT_CUSTODY"),
                message: "A combo component cannot track lots or serials".to_string(),
                details: Some(json!({ "productId": product_id })),
            });
        }
    }
    Ok(())
}

fn assert_modifier_bom_inventory_policy(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    next_tracks_stock: bool,
    next_tracks_lots: bool,
    next_tracks_serials: bool,
) -> Result<(), ProductWriteError> {
    if !next_tracks_stock || next_tracks_lots || next_tracks_serials {
        let used_in_bom: Option<String> = conn
            .query_row(
                "SELECT id FROM restaurant_modifier_bom_components
                 WHERE tenant_id = ?1 AND component_product_id = ?2 LIMIT 1",
                params![tenant_id, product_id],
                |r| r.get(0),
            )
            .optional()?;
        if used_in_bom.is_some() {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("PRODUCT_BUNDLE_COMPONENT_CUSTODY"),
                message: "A modifier recipe ingredient must remain a standard stock-tracked product without lot or serial custody".to_string(),
                details: Some(json!({ "productId": product_id })),
            });
        }
    }
    Ok(())
}

struct InventoryTransitionCheck<'a> {
    tenant_id: &'a str,
    product_id: &'a str,
    previous_tracks_stock: bool,
    next_tracks_stock: bool,
    previous_tracks_lots: bool,
    next_tracks_lots: bool,
    previous_tracks_serials: bool,
    next_tracks_serials: bool,
    requested_stock: Option<f64>,
}

impl InventoryTransitionCheck<'_> {
    fn identity_changed(&self) -> bool {
        self.previous_tracks_stock != self.next_tracks_stock
            || self.previous_tracks_lots != self.next_tracks_lots
            || self.previous_tracks_serials != self.next_tracks_serials
    }
}

fn assert_update_inventory_identity_policy(
    conn: &Connection,
    check: &InventoryTransitionCheck<'_>,
) -> Result<(), ProductWriteError> {
    if !check.identity_changed() {
        return Ok(());
    }
    let pending_transfer: Option<String> = conn
        .query_row(
            "SELECT toi.id FROM transfer_order_items toi
             INNER JOIN transfer_orders t
               ON toi.transfer_order_id = t.id AND t.tenant_id = ?1
             WHERE toi.product_id = ?2 AND t.status = 'in_transit'
             LIMIT 1",
            params![check.tenant_id, check.product_id],
            |r| r.get(0),
        )
        .optional()?;
    if pending_transfer.is_some() {
        return Err(ProductWriteError::Conflict {
            error_code: Some("PRODUCT_TRACKING_HAS_IN_TRANSIT_TRANSFER"),
            message: "Inventory tracking cannot change while product stock is in transit"
                .to_string(),
            details: None,
        });
    }

    let reversible_transformation: Option<String> = conn
        .query_row(
            "SELECT it.id FROM inventory_transformations it
             WHERE it.tenant_id = ?1 AND it.status = 'completed'
               AND (
                 EXISTS (
                   SELECT 1 FROM inventory_transformation_inputs iti
                   WHERE iti.tenant_id = ?1
                     AND iti.transformation_id = it.id
                     AND iti.product_id = ?2
                 )
                 OR EXISTS (
                   SELECT 1 FROM inventory_transformation_outputs ito
                   WHERE ito.tenant_id = ?1
                     AND ito.transformation_id = it.id
                     AND ito.product_id = ?2
                 )
               )
             LIMIT 1",
            params![check.tenant_id, check.product_id],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(transformation_id) = reversible_transformation {
        return Err(ProductWriteError::Conflict {
            error_code: Some("PRODUCT_TRACKING_HAS_REVERSIBLE_TRANSFORMATION"),
            message:
                "Inventory tracking cannot change while a completed transformation can still be voided"
                    .to_string(),
            details: Some(json!({ "transformationId": transformation_id })),
        });
    }
    Ok(())
}

fn assert_update_lot_tracking_policy(
    conn: &Connection,
    check: &InventoryTransitionCheck<'_>,
    current_stock: f64,
) -> Result<(), ProductWriteError> {
    if !check.previous_tracks_lots && check.next_tracks_lots {
        let non_zero_balance: Option<String> = conn
            .query_row(
                "SELECT id FROM inventory_balances
                 WHERE tenant_id = ?1 AND product_id = ?2 AND abs(on_hand) > ?3
                 LIMIT 1",
                params![check.tenant_id, check.product_id, STOCK_EPSILON],
                |r| r.get(0),
            )
            .optional()?;
        if non_zero_balance.is_some() || check.requested_stock.is_some_and(|s| !is_zero_stock(s)) {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("PRODUCT_LOT_TRACKING_REQUIRES_ZERO_STOCK"),
                message: "Lot tracking can only be enabled when product stock is zero".to_string(),
                details: None,
            });
        }
    }

    if check.previous_tracks_lots
        && check.next_tracks_lots
        && check
            .requested_stock
            .is_some_and(|req| !is_zero_stock(req - current_stock))
    {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_LOT_TRACKING_STOCK_MANAGED"),
            message: "Lot-tracked stock must be changed through lot-aware inventory operations"
                .to_string(),
            details: None,
        });
    }

    if check.previous_tracks_lots && !check.next_tracks_lots {
        let active_lot: Option<String> = conn
            .query_row(
                "SELECT id FROM inventory_lots
                 WHERE tenant_id = ?1 AND product_id = ?2 AND abs(on_hand) > ?3
                 LIMIT 1",
                params![check.tenant_id, check.product_id, STOCK_EPSILON],
                |r| r.get(0),
            )
            .optional()?;
        if active_lot.is_some() {
            return Err(ProductWriteError::Conflict {
                error_code: Some("PRODUCT_LOT_TRACKING_HAS_ACTIVE_LOTS"),
                message: "Lot tracking cannot be disabled while a lot has non-zero stock"
                    .to_string(),
                details: None,
            });
        }
    }
    Ok(())
}

fn assert_update_stock_tracking_policy(
    check: &InventoryTransitionCheck<'_>,
    current_stock: f64,
) -> Result<(), ProductWriteError> {
    if check.next_tracks_stock {
        return Ok(());
    }
    if check.next_tracks_lots || check.next_tracks_serials {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_SERVICE_TRACKING_CONFLICT"),
            message: "A service item cannot track lots or serial numbers".to_string(),
            details: None,
        });
    }
    if !is_zero_stock(current_stock) || check.requested_stock.is_some_and(|s| !is_zero_stock(s)) {
        return Err(ProductWriteError::ServiceRequiresZeroStock);
    }
    Ok(())
}

fn assert_update_serial_tracking_policy(
    conn: &Connection,
    check: &InventoryTransitionCheck<'_>,
    next_sell_by_fraction: bool,
    unit_equivalences: &[f64],
    current_stock: f64,
) -> Result<(), ProductWriteError> {
    if check.next_tracks_serials {
        if check.next_tracks_lots || next_sell_by_fraction {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("PRODUCT_SERIAL_TRACKING_CONFLICT"),
                message: "Serial tracking cannot be combined with lot or fractional tracking"
                    .to_string(),
                details: None,
            });
        }
        if unit_equivalences.iter().any(|eq| !is_zero_stock(*eq - 1.0)) {
            return Err(ProductWriteError::BadRequest {
                error_code: Some("PRODUCT_SERIAL_UNIT_EQUIVALENCE_REQUIRED"),
                message:
                    "Every sale unit for a serialized product must represent exactly one base unit"
                        .to_string(),
                details: None,
            });
        }
    }

    if !check.previous_tracks_serials
        && check.next_tracks_serials
        && (!is_zero_stock(current_stock)
            || check.requested_stock.is_some_and(|s| !is_zero_stock(s)))
    {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_TRACKING_REQUIRES_ZERO_STOCK"),
            message: "Serial tracking can only be enabled when product stock is zero".to_string(),
            details: None,
        });
    }

    if check.previous_tracks_serials
        && check.next_tracks_serials
        && check
            .requested_stock
            .is_some_and(|req| !is_zero_stock(req - current_stock))
    {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_TRACKING_STOCK_MANAGED"),
            message: "Serialized stock must be changed through serial-aware inventory operations"
                .to_string(),
            details: None,
        });
    }

    if check.previous_tracks_serials && !check.next_tracks_serials {
        let serial: Option<String> = conn
            .query_row(
                "SELECT id FROM product_serials
                 WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                params![check.tenant_id, check.product_id],
                |r| r.get(0),
            )
            .optional()?;
        if serial.is_some() {
            return Err(ProductWriteError::Conflict {
                error_code: Some("PRODUCT_SERIAL_TRACKING_HAS_SERIALS"),
                message: "Serial tracking cannot be disabled after serial units have been recorded"
                    .to_string(),
                details: None,
            });
        }
    }
    Ok(())
}

fn assert_update_tracking_value_policy(
    conn: &Connection,
    check: &InventoryTransitionCheck<'_>,
) -> Result<(), ProductWriteError> {
    if !check.identity_changed() {
        return Ok(());
    }
    let pending_balance: Option<String> = conn
        .query_row(
            "SELECT id FROM inventory_balances
             WHERE tenant_id = ?1 AND product_id = ?2 AND (on_hand <> 0 OR reserved <> 0)
             LIMIT 1",
            params![check.tenant_id, check.product_id],
            |r| r.get(0),
        )
        .optional()?;
    let pending_lot: Option<String> = if pending_balance.is_some() {
        pending_balance
    } else {
        conn.query_row(
            "SELECT id FROM inventory_lots
             WHERE tenant_id = ?1 AND product_id = ?2
               AND (on_hand <> 0 OR carrying_value_cents <> 0 OR valuation_quantity <> 0)
             LIMIT 1",
            params![check.tenant_id, check.product_id],
            |r| r.get(0),
        )
        .optional()?
    };
    let pending_product: Option<String> = if pending_lot.is_some() {
        pending_lot
    } else {
        conn.query_row(
            "SELECT id FROM products
             WHERE tenant_id = ?1 AND id = ?2
               AND (inventory_value_cents <> 0 OR cogs_value_cents <> 0 OR valuation_quantity <> 0)
             LIMIT 1",
            params![check.tenant_id, check.product_id],
            |r| r.get(0),
        )
        .optional()?
    };
    let introduces_anonymous_stock =
        (!check.next_tracks_stock || check.next_tracks_lots || check.next_tracks_serials)
            && check.requested_stock.is_some_and(|s| s != 0.0);

    if pending_product.is_some() || introduces_anonymous_stock {
        return Err(ProductWriteError::Conflict {
            error_code: Some("PRODUCT_TRACKING_REQUIRES_EMPTY_INVENTORY"),
            message: "Tracking changes require empty site balances, reservations and value-owning identities; identity-tracked products require a separate receipt".to_string(),
            details: None,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn rebase_product_valuation_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    before: Option<&ProductValuationState>,
    tenant_id: &str,
    product_id: &str,
    next_initial_cost: f64,
    next_cost: f64,
    actor_id: &str,
    operation_id: Option<&str>,
    now: &str,
) -> Result<(), ProductWriteError> {
    let Some(before) = before else {
        return Ok(());
    };
    let replace_inventory = (next_initial_cost - before.initial_cost).abs() > f64::EPSILON;
    let replace_cogs = (next_cost - before.cost).abs() > f64::EPSILON;
    if !replace_inventory && !replace_cogs {
        return Ok(());
    }

    let target_inv = if replace_inventory {
        legacy_inventory_value_cents(before.quantity, next_initial_cost)?
    } else {
        before.inventory_value_cents
    };
    let target_cogs = if replace_cogs {
        legacy_inventory_value_cents(before.quantity, next_cost)?
    } else {
        before.cogs_value_cents
    };

    let delta = ValueDeltaCents {
        inventory_cents: target_inv - before.inventory_value_cents,
        cogs_cents: target_cogs - before.cogs_value_cents,
    };
    apply_product_value_delta(tx, before, 0.0, delta)?;

    if delta.inventory_cents == 0 && delta.cogs_cents == 0 {
        return Ok(());
    }

    let before_val = json!({
        "quantity": before.quantity,
        "initialCost": before.initial_cost,
        "cost": before.cost,
        "inventoryValueCents": before.inventory_value_cents as i64,
        "cogsValueCents": before.cogs_value_cents as i64,
    });
    let after_val = json!({
        "quantity": before.quantity,
        "initialCost": next_initial_cost,
        "cost": next_cost,
        "inventoryValueCents": target_inv as i64,
        "cogsValueCents": target_cogs as i64,
    });
    let meta_val = json!({
        "source": "product_update",
        "referenceId": product_id,
        "inventoryDeltaCents": delta.inventory_cents as i64,
        "cogsDeltaCents": delta.cogs_cents as i64,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "inventory.revalue",
            resource_type: "product",
            resource_id: product_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id,
            id: None,
            created_at: Some(now),
        },
    )?;
    Ok(())
}

// ============================================================================
// Create Product
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn create_product_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    ctx_site_id: Option<&str>,
    meta: &ProductMutationMeta<'_>,
    input: &CreateProductInput,
    raw_input: &Value,
) -> Result<ProductDetail, ProductWriteError> {
    if input
        .image_url
        .as_deref()
        .is_some_and(is_url_scheme_blocked)
    {
        return Err(ProductWriteError::BadRequest {
            error_code: None,
            message: "URL scheme not permitted".to_string(),
            details: None,
        });
    }

    assert_create_lot_tracking_policy(input.tracks_lots, input.stock)?;
    assert_create_stock_tracking_policy(
        input.tracks_stock,
        input.tracks_lots,
        input.tracks_serials,
        input.stock,
    )?;
    assert_pharmacy_inventory_policy(
        input.pharmacy.is_some(),
        input.tracks_stock,
        input.tracks_lots,
        input.tracks_serials,
    )?;
    if has_invalid_gs1_check_digit(input.barcode.as_deref()) {
        return Err(ProductWriteError::BarcodeCheckDigitInvalid);
    }

    let existing_sku: Option<String> = conn
        .query_row(
            "SELECT id FROM products WHERE tenant_id = ?1 AND sku = ?2 LIMIT 1",
            params![tenant_id, input.sku],
            |r| r.get(0),
        )
        .optional()?;
    if existing_sku.is_some() {
        return Err(ProductWriteError::SkuConflict);
    }

    let pricing = normalize_product_pricing(
        input.cost,
        input.price,
        input.price2,
        input.price3,
        Some(input.margin_percent1),
        Some(input.margin_percent2),
        Some(input.margin_percent3),
        Some(input.margin_amount1),
        Some(input.margin_amount2),
        Some(input.margin_amount3),
    );

    let mut needs_default_unit_creation = false;
    let mut resolved_unit_assignments = if let Some(ref explicit_units) = input.unit_assignments {
        resolve_unit_assignments(
            conn,
            tenant_id,
            explicit_units,
            input.barcode.as_deref(),
            None,
        )?
    } else if let Some(default_uid) = find_default_unit_id(conn, tenant_id)? {
        vec![ProductUnitAssignmentInput {
            unit_id: default_uid,
            equivalence: 1.0,
            price: pricing.price,
            price2: 0.0,
            price3: 0.0,
            is_base: true,
            barcode: None,
        }]
    } else {
        needs_default_unit_creation = true;
        Vec::new()
    };

    let unit_equivalences: Vec<f64> = if needs_default_unit_creation {
        vec![1.0]
    } else {
        resolved_unit_assignments
            .iter()
            .map(|a| a.equivalence)
            .collect()
    };
    assert_create_serial_tracking_policy(
        input.tracks_serials,
        input.tracks_lots,
        input.sell_by_fraction,
        &unit_equivalences,
        input.stock,
    )?;

    let normalized_provider_state = normalize_provider_state(
        input.provider_id.as_deref().map(Some),
        input.provider_assignments.as_deref(),
        &[],
    );
    let resolved_provider_assignments = if let Some(ref state) = normalized_provider_state {
        resolve_provider_assignments(conn, tenant_id, &state.provider_assignments)?
    } else {
        Vec::new()
    };

    let (vat_rate_id, tax_rate, tax_kind) = resolve_tax_rate(
        conn,
        tenant_id,
        input.vat_rate_id.as_deref(),
        input.tax_rate,
        "iva",
    )?;
    let resolved_tax_components = if let Some(ref comps) = input.tax_components {
        resolve_tax_component_inputs(conn, tenant_id, comps)?
    } else {
        vec![legacy_tax_component(vat_rate_id, tax_kind, tax_rate)]
    };
    let (summary_vat_rate_id, summary_tax_kind, summary_tax_rate) =
        summarize_tax_components(&resolved_tax_components)?;

    let resolved_location_id = resolve_location_id(conn, tenant_id, input.location_id.as_deref())?;
    let resolved_category_id = resolve_category_id(conn, tenant_id, input.category_id.as_deref())?;
    let fraction = resolve_fraction_policy(
        Some(input.sell_by_fraction),
        Some(input.fraction_step),
        Some(input.fraction_minimum),
        FractionPolicy {
            sell_by_fraction: false,
            fraction_step: None,
            fraction_minimum: None,
        },
    )?;

    let product_currency_code = resolve_tenant_currency_code(conn, tenant_id)?;
    let opening_initial_cost = if input.initial_cost > 0.0 || input.stock <= 0.0 {
        round_money(input.initial_cost)
    } else {
        pricing.cost
    };
    let returnable_deposit = if input.is_returnable_container {
        round_money(input.returnable_deposit_amount)
    } else {
        0.0
    };
    let normalized_barcode = normalize_barcode(input.barcode.as_deref());
    let now = now_iso_utc();
    let id = nanoid_21();
    let opening_movement_id = if input.stock > 0.0 {
        Some(nanoid_21())
    } else {
        None
    };
    let primary_provider_id = normalized_provider_state
        .as_ref()
        .and_then(|s| s.provider_id.clone());

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let existing_sku_in_tx: Option<String> = tx
        .query_row(
            "SELECT id FROM products WHERE tenant_id = ?1 AND sku = ?2 LIMIT 1",
            params![tenant_id, input.sku],
            |r| r.get(0),
        )
        .optional()?;
    if existing_sku_in_tx.is_some() {
        return Err(ProductWriteError::SkuConflict);
    }

    if needs_default_unit_creation {
        let created_uid = get_or_create_default_unit_id_in_tx(&tx, tenant_id, &now)?;
        resolved_unit_assignments.push(ProductUnitAssignmentInput {
            unit_id: created_uid,
            equivalence: 1.0,
            price: pricing.price,
            price2: 0.0,
            price3: 0.0,
            is_base: true,
            barcode: None,
        });
    }

    if input.is_active {
        assert_unique_product_barcodes_in_tx(
            &tx,
            tenant_id,
            None,
            normalized_barcode.as_deref(),
            &resolved_unit_assignments,
        )?;
    }

    tx.execute(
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
            ?1, ?2, ?3, ?4, ?5, ?6,
            ?7, ?8, ?9, ?10,
            ?11, ?12, ?13,
            ?14, ?15, ?16,
            ?17, ?18, ?19, ?20, ?21,
            ?22, ?23, ?24,
            ?25, ?26, ?27,
            ?28, ?29, ?30,
            ?31, ?32,
            ?33, ?34, ?35,
            'pending', 1, ?36, ?36
         )",
        params![
            id,
            tenant_id,
            input.name,
            input.sku,
            input.description,
            resolved_category_id,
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
            summary_tax_rate,
            summary_tax_kind,
            summary_vat_rate_id,
            primary_provider_id,
            resolved_location_id,
            opening_initial_cost,
            product_currency_code,
            input.min_stock,
            i64::from(fraction.sell_by_fraction),
            fraction.fraction_step,
            fraction.fraction_minimum,
            i64::from(input.tracks_stock),
            i64::from(input.tracks_lots),
            i64::from(input.tracks_serials),
            i64::from(input.is_returnable_container),
            returnable_deposit,
            i64::from(input.is_active),
            normalized_barcode,
            input.image_url,
            now,
        ],
    )?;

    let create_audit_after = json!({
        "name": input.name,
        "sku": input.sku,
        "barcode": normalized_barcode,
        "categoryId": resolved_category_id,
        "price": pricing.price,
        "price2": pricing.price2,
        "price3": pricing.price3,
        "cost": pricing.cost,
        "initialCost": opening_initial_cost,
        "taxRate": summary_tax_rate,
        "taxKind": summary_tax_kind,
        "vatRateId": summary_vat_rate_id,
        "isActive": input.is_active,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "product.create",
            resource_type: "product",
            resource_id: &id,
            before: None,
            after: Some(&create_audit_after),
            metadata: None,
            operation_id: meta.operation_id,
            id: None,
            created_at: Some(&now),
        },
    )?;

    replace_unit_assignments_in_tx(&tx, &id, &resolved_unit_assignments, &now, true)?;
    replace_product_tax_components_in_tx(
        &tx,
        tenant_id,
        &id,
        &resolved_tax_components,
        &now,
        true,
    )?;

    if let Some(ref profile) = input.pharmacy {
        replace_pharmacy_product_profile_in_tx(&tx, tenant_id, &id, Some(profile), &now)?;
        let profile_val = serde_json::to_value(profile).unwrap_or(Value::Null);
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "pharmacy.product.profile.update",
                resource_type: "pharmacy_product_profile",
                resource_id: &id,
                before: None,
                after: Some(&profile_val),
                metadata: None,
                operation_id: meta.operation_id,
                id: None,
                created_at: Some(&now),
            },
        )?;
        let mut pharm_sync = profile_val.as_object().cloned().unwrap_or_default();
        pharm_sync.insert("productId".to_string(), json!(id));
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "pharmacy_product_profiles",
                entity_id: &id,
                operation: "create",
                data: &Value::Object(pharm_sync),
                device_id: meta.device_id,
                idempotency_key: meta.idempotency_key,
                operation_id: meta.operation_id,
            },
        )?;
    }

    if normalized_provider_state.is_some() {
        replace_provider_assignments_in_tx(&tx, &id, &resolved_provider_assignments, &now)?;
    }

    if let Some(ref req_site_id) = input.site_id {
        let site_row: Option<Option<i64>> = tx
            .query_row(
                "SELECT is_active FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![req_site_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        match site_row {
            None => return Err(ProductWriteError::SiteNotFound),
            Some(Some(0)) => return Err(ProductWriteError::SiteInactive),
            Some(_) => {}
        }
    }

    if input.stock > 0.0
        && let Some(ref mv_id) = opening_movement_id
    {
        let opening_site_id = match input.site_id.as_deref().or(ctx_site_id) {
            Some(sid) => sid.to_string(),
            None => get_primary_site_id_in_tx(&tx, tenant_id)?
                .ok_or(ProductWriteError::OpeningStockSiteRequired)?,
        };

        let (inv_delta_cents, cogs_delta_cents) = apply_inventory_balance_delta_in_tx(
            &tx,
            tenant_id,
            &opening_site_id,
            &id,
            input.stock,
            0.0,
            None,
            &now,
        )?;

        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type,
                inventory_value_delta_cents, cogs_value_delta_cents,
                quantity, previous_stock, new_stock, reference, notes,
                created_by, sync_status, sync_version, created_at
             ) VALUES (
                ?1, ?2, ?3, ?4, 'adjustment',
                ?5, ?6,
                ?7, 0, ?7, 'product-create', 'Opening stock from product creation',
                ?8, 'pending', 1, ?9
             )",
            params![
                mv_id,
                tenant_id,
                id,
                opening_site_id,
                inv_delta_cents,
                cogs_delta_cents,
                input.stock,
                actor_id,
                now,
            ],
        )?;

        let before_stock = json!({ "stock": 0 });
        let after_stock = json!({ "stock": input.stock });
        let stock_meta = json!({
            "delta": input.stock,
            "siteId": opening_site_id,
            "movementId": mv_id,
            "source": "product_create",
        });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "inventory.adjust_stock",
                resource_type: "product",
                resource_id: &id,
                before: Some(&before_stock),
                after: Some(&after_stock),
                metadata: Some(&stock_meta),
                operation_id: None,
                id: None,
                created_at: Some(&now),
            },
        )?;

        let mv_sync = json!({
            "inventoryValueDeltaCents": inv_delta_cents,
            "cogsValueDeltaCents": cogs_delta_cents,
            "siteId": opening_site_id,
            "id": mv_id,
            "productId": id,
            "quantity": input.stock,
            "newStock": input.stock,
        });
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "inventory_movements",
                entity_id: mv_id,
                operation: "create",
                data: &mv_sync,
                device_id: meta.device_id,
                idempotency_key: meta.idempotency_key,
                operation_id: meta.operation_id,
            },
        )?;
    }

    let mut sync_obj = validated_payload(input, raw_input)?;
    sync_obj.remove("pharmacy");
    sync_obj.remove("siteId");
    sync_obj.insert("id".to_string(), json!(id));
    sync_obj.insert("barcode".to_string(), json!(normalized_barcode));
    sync_obj.insert("cost".to_string(), json!(pricing.cost));
    sync_obj.insert("price".to_string(), json!(pricing.price));
    sync_obj.insert("price2".to_string(), json!(pricing.price2));
    sync_obj.insert("price3".to_string(), json!(pricing.price3));
    sync_obj.insert("marginPercent1".to_string(), json!(pricing.margin_percent1));
    sync_obj.insert("marginPercent2".to_string(), json!(pricing.margin_percent2));
    sync_obj.insert("marginPercent3".to_string(), json!(pricing.margin_percent3));
    sync_obj.insert("marginAmount1".to_string(), json!(pricing.margin_amount1));
    sync_obj.insert("marginAmount2".to_string(), json!(pricing.margin_amount2));
    sync_obj.insert("marginAmount3".to_string(), json!(pricing.margin_amount3));
    sync_obj.insert("taxRate".to_string(), json!(summary_tax_rate));
    sync_obj.insert("taxKind".to_string(), json!(summary_tax_kind));
    sync_obj.insert("vatRateId".to_string(), json!(summary_vat_rate_id));
    sync_obj.insert("providerId".to_string(), json!(primary_provider_id));
    sync_obj.insert("locationId".to_string(), json!(resolved_location_id));
    sync_obj.insert(
        "sellByFraction".to_string(),
        json!(fraction.sell_by_fraction),
    );
    sync_obj.insert("fractionStep".to_string(), json!(fraction.fraction_step));
    sync_obj.insert(
        "fractionMinimum".to_string(),
        json!(fraction.fraction_minimum),
    );
    sync_obj.insert(
        "providerAssignments".to_string(),
        json!(resolved_provider_assignments),
    );
    sync_obj.insert(
        "unitAssignments".to_string(),
        json!(resolved_unit_assignments),
    );
    sync_obj.insert("taxComponents".to_string(), json!(resolved_tax_components));
    let sync_payload = Value::Object(sync_obj);
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "products",
            entity_id: &id,
            operation: "create",
            data: &sync_payload,
            device_id: meta.device_id,
            idempotency_key: meta.idempotency_key,
            operation_id: meta.operation_id,
        },
    )?;

    tx.commit()?;

    get_product_by_id(conn, tenant_id, Some("admin"), &id, None)?.ok_or(ProductWriteError::NotFound)
}

// ============================================================================
// Update Product
// ============================================================================

struct ExistingProductSnapshot {
    name: String,
    sku: String,
    description: Option<String>,
    category_id: Option<String>,
    price: f64,
    price2: f64,
    price3: f64,
    cost: f64,
    margin_percent1: Option<f64>,
    margin_percent2: Option<f64>,
    margin_percent3: Option<f64>,
    margin_amount1: Option<f64>,
    margin_amount2: Option<f64>,
    margin_amount3: Option<f64>,
    tax_rate: f64,
    tax_kind: String,
    vat_rate_id: Option<String>,
    provider_id: Option<String>,
    location_id: Option<String>,
    initial_cost: f64,
    min_stock: f64,
    sell_by_fraction: bool,
    fraction_step: Option<f64>,
    fraction_minimum: Option<f64>,
    tracks_stock: bool,
    tracks_lots: bool,
    tracks_serials: bool,
    is_returnable_container: bool,
    returnable_deposit_amount: f64,
    catalog_type: String,
    is_active: bool,
    barcode: Option<String>,
    image_url: Option<String>,
    version: i64,
    sync_version: i64,
}

fn read_existing_product(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<ExistingProductSnapshot>, DbError> {
    Ok(conn
        .query_row(
            "SELECT name, sku, description, category_id,
                    price, price2, price3, cost,
                    margin_percent1, margin_percent2, margin_percent3,
                    margin_amount1, margin_amount2, margin_amount3,
                    tax_rate, tax_kind, vat_rate_id, provider_id, location_id,
                    initial_cost, min_stock,
                    sell_by_fraction, fraction_step, fraction_minimum,
                    tracks_stock, tracks_lots, tracks_serials,
                    is_returnable_container, returnable_deposit_amount,
                    catalog_type, is_active, barcode, image_url, version, sync_version
             FROM products
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, tenant_id],
            |r| {
                Ok(ExistingProductSnapshot {
                    name: r.get(0)?,
                    sku: r.get(1)?,
                    description: r.get(2)?,
                    category_id: r.get(3)?,
                    price: r.get(4)?,
                    price2: r.get(5)?,
                    price3: r.get(6)?,
                    cost: r.get(7)?,
                    margin_percent1: r.get(8)?,
                    margin_percent2: r.get(9)?,
                    margin_percent3: r.get(10)?,
                    margin_amount1: r.get(11)?,
                    margin_amount2: r.get(12)?,
                    margin_amount3: r.get(13)?,
                    tax_rate: r.get(14)?,
                    tax_kind: r.get(15)?,
                    vat_rate_id: r.get(16)?,
                    provider_id: r.get(17)?,
                    location_id: r.get(18)?,
                    initial_cost: r.get::<_, Option<f64>>(19)?.unwrap_or(0.0),
                    min_stock: r.get(20)?,
                    sell_by_fraction: r.get::<_, i64>(21)? != 0,
                    fraction_step: r.get(22)?,
                    fraction_minimum: r.get(23)?,
                    tracks_stock: r.get::<_, i64>(24)? != 0,
                    tracks_lots: r.get::<_, i64>(25)? != 0,
                    tracks_serials: r.get::<_, i64>(26)? != 0,
                    is_returnable_container: r.get::<_, i64>(27)? != 0,
                    returnable_deposit_amount: r.get::<_, Option<f64>>(28)?.unwrap_or(0.0),
                    catalog_type: r.get(29)?,
                    is_active: r.get::<_, Option<i64>>(30)?.unwrap_or(1) != 0,
                    barcode: r.get(31)?,
                    image_url: r.get(32)?,
                    version: r.get(33)?,
                    sync_version: r.get::<_, Option<i64>>(34)?.unwrap_or(0),
                })
            },
        )
        .optional()?)
}

fn read_unit_assignments_payload(
    conn: &Connection,
    product_id: &str,
) -> Result<Vec<Value>, DbError> {
    Ok(conn
        .prepare(
            "SELECT unit_id, equivalence, price, price2, price3, is_base, barcode
             FROM unit_x_product WHERE product_id = ?1",
        )?
        .query_map(params![product_id], |r| {
            Ok(json!({
                "unitId": r.get::<_, String>(0)?,
                "equivalence": r.get::<_, f64>(1)?,
                "price": round_money(r.get(2)?),
                "price2": round_money(r.get(3)?),
                "price3": round_money(r.get(4)?),
                "isBase": r.get::<_, bool>(5)?,
                "barcode": r.get::<_, Option<String>>(6)?,
            }))
        })?
        .collect::<Result<_, _>>()?)
}

fn read_stored_tax_components(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
) -> Result<Vec<Value>, DbError> {
    Ok(conn
        .prepare(
            "SELECT component_key, vat_rate_id, tax_kind, tax_rate, position
             FROM product_tax_components
             WHERE tenant_id = ?1 AND product_id = ?2 ORDER BY position",
        )?
        .query_map(params![tenant_id, product_id], |r| {
            Ok(json!({
                "productId": product_id,
                "componentKey": r.get::<_, String>(0)?,
                "vatRateId": r.get::<_, Option<String>>(1)?,
                "taxKind": r.get::<_, String>(2)?,
                "taxRate": r.get::<_, f64>(3)?,
                "position": r.get::<_, i64>(4)?,
            }))
        })?
        .collect::<Result<_, _>>()?)
}

/// Queues the stored product with the fields a barcode edit sends.
pub(crate) fn enqueue_stored_product_update(
    tx: &Transaction<'_>,
    tenant_id: &str,
    product_id: &str,
) -> Result<(), DbError> {
    const NUMBERS: [&str; 14] = [
        "price",
        "price2",
        "price3",
        "cost",
        "marginPercent1",
        "marginPercent2",
        "marginPercent3",
        "marginAmount1",
        "marginAmount2",
        "marginAmount3",
        "taxRate",
        "fractionStep",
        "fractionMinimum",
        "syncVersion",
    ];
    let mut data = tx.query_row(
        "SELECT price, price2, price3, cost,
                margin_percent1, margin_percent2, margin_percent3,
                margin_amount1, margin_amount2, margin_amount3,
                tax_rate, fraction_step, fraction_minimum, sync_version,
                updated_at, sync_status, version, tax_kind, vat_rate_id, sell_by_fraction,
                tracks_stock, tracks_lots, tracks_serials, barcode
         FROM products WHERE id = ?1 AND tenant_id = ?2",
        params![product_id, tenant_id],
        |r| {
            let mut data = json!({
                "id": product_id,
                "updatedAt": r.get::<_, Option<String>>(14)?,
                "syncStatus": r.get::<_, Option<String>>(15)?,
                "version": r.get::<_, i64>(16)?,
                "taxKind": r.get::<_, String>(17)?,
                "vatRateId": r.get::<_, Option<String>>(18)?,
                "sellByFraction": r.get::<_, bool>(19)?,
                "tracksStock": r.get::<_, bool>(20)?,
                "tracksLots": r.get::<_, bool>(21)?,
                "tracksSerials": r.get::<_, bool>(22)?,
                "barcode": r.get::<_, Option<String>>(23)?,
            });
            for (index, name) in NUMBERS.into_iter().enumerate() {
                data[name] = json!(r.get::<_, Option<f64>>(index)?);
            }
            Ok(data)
        },
    )?;
    data["unitAssignments"] = json!(read_unit_assignments_payload(tx, product_id)?);
    data["taxComponents"] = json!(read_stored_tax_components(tx, tenant_id, product_id)?);
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "products",
            entity_id: product_id,
            operation: "update",
            data: &crate::audit::normalize_js_json(&data),
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    Ok(())
}

pub fn update_product_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &ProductMutationMeta<'_>,
    input: &UpdateProductInput,
) -> Result<ProductDetail, ProductWriteError> {
    if input
        .image_url
        .as_ref()
        .and_then(|url| url.as_deref())
        .is_some_and(is_url_scheme_blocked)
    {
        return Err(ProductWriteError::BadRequest {
            error_code: None,
            message: "URL scheme not permitted".to_string(),
            details: None,
        });
    }
    if [
        input.margin_percent1,
        input.margin_percent2,
        input.margin_percent3,
        input.margin_amount1,
        input.margin_amount2,
        input.margin_amount3,
    ]
    .iter()
    .flatten()
    .any(|m| !m.is_finite() || *m < 0.0)
    {
        return Err(ProductWriteError::BadRequest {
            error_code: None,
            message: "Margins must be non-negative".to_string(),
            details: None,
        });
    }

    let existing =
        read_existing_product(conn, tenant_id, &input.id)?.ok_or(ProductWriteError::NotFound)?;

    if existing.catalog_type == "variant_parent"
        && (input.is_active == Some(true) || input.stock.is_some_and(|s| s.abs() > STOCK_EPSILON))
    {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
            message: "A variant matrix parent cannot be activated or hold stock".to_string(),
            details: Some(json!({ "productId": input.id })),
        });
    }

    if let Some(ref opt_bc) = input.barcode {
        let next_trim = opt_bc.as_deref().map(str::trim);
        let prev_trim = existing.barcode.as_deref().map(str::trim);
        if next_trim != prev_trim && has_invalid_gs1_check_digit(opt_bc.as_deref()) {
            return Err(ProductWriteError::BarcodeCheckDigitInvalid);
        }
    }

    if let Some(ref new_sku) = input.sku
        && new_sku != &existing.sku
    {
        let dup: Option<String> = conn
            .query_row(
                "SELECT id FROM products WHERE tenant_id = ?1 AND sku = ?2 LIMIT 1",
                params![tenant_id, new_sku],
                |r| r.get(0),
            )
            .optional()?;
        if dup.is_some() {
            return Err(ProductWriteError::SkuConflict);
        }
    }

    let existing_unit_assignments = get_existing_unit_assignments(conn, &input.id)?;
    let existing_provider_ids = get_existing_provider_assignments(conn, &input.id)?;
    let previous_barcodes: HashSet<String> = existing_unit_assignments
        .iter()
        .filter_map(|a| {
            a.barcode
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        })
        .collect();
    let effective_barcode = match &input.barcode {
        Some(opt) => opt.as_deref(),
        None => existing.barcode.as_deref(),
    };
    let resolved_unit_assignments = resolve_unit_assignments(
        conn,
        tenant_id,
        input
            .unit_assignments
            .as_deref()
            .unwrap_or(&existing_unit_assignments),
        effective_barcode,
        Some(&previous_barcodes),
    )?;

    let normalized_provider_state = normalize_provider_state(
        input.provider_id.as_ref().map(|opt| opt.as_deref()),
        input.provider_assignments.as_deref(),
        &existing_provider_ids,
    );
    let resolved_provider_assignments = if let Some(ref state) = normalized_provider_state {
        Some(resolve_provider_assignments(
            conn,
            tenant_id,
            &state.provider_assignments,
        )?)
    } else {
        None
    };

    let pricing = normalize_product_pricing(
        input.cost.unwrap_or(existing.cost),
        input.price.unwrap_or(existing.price),
        input.price2.unwrap_or(existing.price2),
        input.price3.unwrap_or(existing.price3),
        input.margin_percent1.or(existing.margin_percent1),
        input.margin_percent2.or(existing.margin_percent2),
        input.margin_percent3.or(existing.margin_percent3),
        input.margin_amount1.or(existing.margin_amount1),
        input.margin_amount2.or(existing.margin_amount2),
        input.margin_amount3.or(existing.margin_amount3),
    );

    let target_vid = match &input.vat_rate_id {
        Some(opt) => opt.as_deref(),
        None => existing.vat_rate_id.as_deref(),
    };
    let fallback_kind = if matches!(&input.vat_rate_id, Some(None)) {
        "iva"
    } else {
        &existing.tax_kind
    };
    let (resolved_vat_rate_id, resolved_tax_rate, resolved_tax_kind) = resolve_tax_rate(
        conn,
        tenant_id,
        target_vid,
        input.tax_rate.unwrap_or(existing.tax_rate),
        fallback_kind,
    )?;

    let stored_tax_components = get_existing_tax_components(conn, tenant_id, &input.id)?;
    let existing_tax_components = if stored_tax_components.is_empty() {
        vec![legacy_tax_component(
            existing.vat_rate_id.clone(),
            existing.tax_kind.clone(),
            existing.tax_rate,
        )]
    } else {
        stored_tax_components
    };
    let resolved_tax_components = if let Some(ref submitted) = input.tax_components {
        let unchanged = submitted.len() == existing_tax_components.len()
            && submitted.iter().enumerate().all(|(pos, c)| {
                existing_tax_components[pos].vat_rate_id.as_deref() == Some(c.vat_rate_id.as_str())
            });
        if unchanged {
            existing_tax_components
        } else {
            resolve_tax_component_inputs(conn, tenant_id, submitted)?
        }
    } else if input.vat_rate_id.is_some() || input.tax_rate.is_some() {
        vec![legacy_tax_component(
            resolved_vat_rate_id,
            resolved_tax_kind,
            resolved_tax_rate,
        )]
    } else {
        existing_tax_components
    };
    let (next_vat_rate_id, next_tax_kind, next_tax_rate) =
        summarize_tax_components(&resolved_tax_components)?;

    let next_location_id = match &input.location_id {
        Some(opt) => resolve_location_id(conn, tenant_id, opt.as_deref())?,
        None => existing.location_id.clone(),
    };
    let next_category_id = match &input.category_id {
        Some(opt) => resolve_category_id(conn, tenant_id, opt.as_deref())?,
        None => existing.category_id.clone(),
    };
    let fraction = resolve_fraction_policy(
        input.sell_by_fraction,
        input.fraction_step,
        input.fraction_minimum,
        FractionPolicy {
            sell_by_fraction: existing.sell_by_fraction,
            fraction_step: existing.fraction_step,
            fraction_minimum: existing.fraction_minimum,
        },
    )?;

    let current_stock = get_product_stock_total_in_tx(conn, tenant_id, &input.id)?;
    let next_tracks_lots = input.tracks_lots.unwrap_or(existing.tracks_lots);
    let next_tracks_serials = input.tracks_serials.unwrap_or(existing.tracks_serials);
    let next_tracks_stock = input.tracks_stock.unwrap_or(existing.tracks_stock);

    let existing_pharmacy = read_pharmacy_profile(conn, tenant_id, &input.id)?;
    let next_pharmacy_summary = match &input.pharmacy {
        None => existing_pharmacy.as_ref().map(|p| PharmacyIdentitySummary {
            classification: &p.classification,
            sanitary_registration: p.sanitary_registration.as_deref(),
            requires_cold_chain: p.requires_cold_chain,
        }),
        Some(None) => None,
        Some(Some(p)) => Some(PharmacyIdentitySummary {
            classification: &p.classification,
            sanitary_registration: p.sanitary_registration.as_deref(),
            requires_cold_chain: p.requires_cold_chain,
        }),
    };
    let pharmacy_transition_state = get_pharmacy_transition_state(
        conn,
        tenant_id,
        &input.id,
        existing_pharmacy
            .as_ref()
            .and_then(|p| p.sanitary_registration.as_deref()),
    )?;
    assert_pharmacy_inventory_policy(
        next_pharmacy_summary.is_some(),
        next_tracks_stock,
        next_tracks_lots,
        next_tracks_serials,
    )?;
    assert_bundle_inventory_policy(
        conn,
        tenant_id,
        &input.id,
        next_tracks_stock,
        next_tracks_lots,
        next_tracks_serials,
    )?;
    assert_modifier_bom_inventory_policy(
        conn,
        tenant_id,
        &input.id,
        next_tracks_stock,
        next_tracks_lots,
        next_tracks_serials,
    )?;
    assert_pharmacy_profile_transition_allowed(
        existing_pharmacy.as_ref().map(|p| PharmacyIdentitySummary {
            classification: &p.classification,
            sanitary_registration: p.sanitary_registration.as_deref(),
            requires_cold_chain: p.requires_cold_chain,
        }),
        next_pharmacy_summary,
        current_stock,
        &pharmacy_transition_state,
    )?;

    let unit_equivalences: Vec<f64> = resolved_unit_assignments
        .iter()
        .map(|a| a.equivalence)
        .collect();
    let pre_tx_transition = InventoryTransitionCheck {
        tenant_id,
        product_id: &input.id,
        previous_tracks_stock: existing.tracks_stock,
        next_tracks_stock,
        previous_tracks_lots: existing.tracks_lots,
        next_tracks_lots,
        previous_tracks_serials: existing.tracks_serials,
        next_tracks_serials,
        requested_stock: input.stock,
    };
    assert_update_inventory_identity_policy(conn, &pre_tx_transition)?;
    assert_update_lot_tracking_policy(conn, &pre_tx_transition, current_stock)?;
    assert_update_stock_tracking_policy(&pre_tx_transition, current_stock)?;
    assert_update_serial_tracking_policy(
        conn,
        &pre_tx_transition,
        fraction.sell_by_fraction,
        &unit_equivalences,
        current_stock,
    )?;
    assert_update_tracking_value_policy(conn, &pre_tx_transition)?;

    let next_name = input.name.clone().unwrap_or_else(|| existing.name.clone());
    let next_sku = input.sku.clone().unwrap_or_else(|| existing.sku.clone());
    let next_description = input
        .description
        .clone()
        .unwrap_or_else(|| existing.description.clone());
    let next_min_stock = input.min_stock.unwrap_or(existing.min_stock);
    let next_is_active = input.is_active.unwrap_or(existing.is_active);
    let next_barcode = match &input.barcode {
        Some(opt) => normalize_barcode(opt.as_deref()),
        None => existing.barcode.clone(),
    };
    let next_image_url = input
        .image_url
        .clone()
        .unwrap_or_else(|| existing.image_url.clone());
    let next_provider_id = match &normalized_provider_state {
        Some(state) => state.provider_id.clone(),
        None => existing.provider_id.clone(),
    };
    let next_is_returnable = input
        .is_returnable_container
        .unwrap_or(existing.is_returnable_container);
    let mut next_returnable_deposit = existing.returnable_deposit_amount;
    let mut returnable_deposit_in_update_data = false;
    if let Some(is_ret) = input.is_returnable_container
        && !is_ret
    {
        next_returnable_deposit = 0.0;
        returnable_deposit_in_update_data = true;
    }
    if let Some(amt) = input.returnable_deposit_amount {
        next_returnable_deposit = if next_is_returnable {
            round_money(amt)
        } else {
            0.0
        };
        returnable_deposit_in_update_data = true;
    }

    let now = now_iso_utc();
    let next_version = input.version + 1;
    let next_sync_version = existing.sync_version + 1;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current =
        read_existing_product(&tx, tenant_id, &input.id)?.ok_or(ProductWriteError::NotFound)?;

    if current.catalog_type == "variant_parent"
        && (input.is_active == Some(true) || input.stock.is_some_and(|s| s.abs() > STOCK_EPSILON))
    {
        return Err(ProductWriteError::BadRequest {
            error_code: Some("PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
            message: "A variant matrix parent cannot be activated or hold stock".to_string(),
            details: Some(json!({ "productId": input.id })),
        });
    }

    if (current.cost - existing.cost).abs() > 1e-9
        || (current.initial_cost - existing.initial_cost).abs() > 1e-9
    {
        return Err(ProductWriteError::InventoryValueChanged);
    }
    if current.version != input.version {
        return Err(ProductWriteError::StaleVersion {
            expected: input.version,
        });
    }

    if let Some(ref new_sku) = input.sku
        && new_sku != &current.sku
    {
        let dup: Option<String> = tx
            .query_row(
                "SELECT id FROM products WHERE tenant_id = ?1 AND sku = ?2 LIMIT 1",
                params![tenant_id, new_sku],
                |r| r.get(0),
            )
            .optional()?;
        if dup.is_some() {
            return Err(ProductWriteError::SkuConflict);
        }
    }

    let active_after = input.is_active.unwrap_or(current.is_active);
    if active_after {
        let barcode_for_check = match &input.barcode {
            Some(opt) => opt.as_deref(),
            None => current.barcode.as_deref(),
        };
        assert_unique_product_barcodes_in_tx(
            &tx,
            tenant_id,
            Some(&input.id),
            barcode_for_check,
            &resolved_unit_assignments,
        )?;
    }

    let current_total = get_product_stock_total_in_tx(&tx, tenant_id, &input.id)?;
    let current_pharmacy = read_pharmacy_profile(&tx, tenant_id, &input.id)?;
    let pharmacy_profile_changed = match &input.pharmacy {
        None => false,
        Some(next_opt) => !pharmacy_profile_matches(current_pharmacy.as_ref(), next_opt.as_ref()),
    };
    let current_pharmacy_state = get_pharmacy_transition_state(
        &tx,
        tenant_id,
        &input.id,
        current_pharmacy
            .as_ref()
            .and_then(|p| p.sanitary_registration.as_deref()),
    )?;
    let tx_next_pharmacy_summary = match &input.pharmacy {
        None => current_pharmacy.as_ref().map(|p| PharmacyIdentitySummary {
            classification: &p.classification,
            sanitary_registration: p.sanitary_registration.as_deref(),
            requires_cold_chain: p.requires_cold_chain,
        }),
        Some(None) => None,
        Some(Some(p)) => Some(PharmacyIdentitySummary {
            classification: &p.classification,
            sanitary_registration: p.sanitary_registration.as_deref(),
            requires_cold_chain: p.requires_cold_chain,
        }),
    };
    assert_pharmacy_profile_transition_allowed(
        current_pharmacy.as_ref().map(|p| PharmacyIdentitySummary {
            classification: &p.classification,
            sanitary_registration: p.sanitary_registration.as_deref(),
            requires_cold_chain: p.requires_cold_chain,
        }),
        tx_next_pharmacy_summary,
        current_total,
        &current_pharmacy_state,
    )?;

    let tx_transition = InventoryTransitionCheck {
        tenant_id,
        product_id: &input.id,
        previous_tracks_stock: current.tracks_stock,
        next_tracks_stock,
        previous_tracks_lots: current.tracks_lots,
        next_tracks_lots,
        previous_tracks_serials: current.tracks_serials,
        next_tracks_serials,
        requested_stock: input.stock,
    };
    assert_bundle_inventory_policy(
        &tx,
        tenant_id,
        &input.id,
        next_tracks_stock,
        next_tracks_lots,
        next_tracks_serials,
    )?;
    assert_modifier_bom_inventory_policy(
        &tx,
        tenant_id,
        &input.id,
        next_tracks_stock,
        next_tracks_lots,
        next_tracks_serials,
    )?;
    assert_update_inventory_identity_policy(&tx, &tx_transition)?;
    assert_update_lot_tracking_policy(&tx, &tx_transition, current_total)?;
    assert_update_stock_tracking_policy(&tx_transition, current_total)?;
    assert_update_serial_tracking_policy(
        &tx,
        &tx_transition,
        fraction.sell_by_fraction,
        &unit_equivalences,
        current_total,
    )?;
    assert_update_tracking_value_policy(&tx, &tx_transition)?;

    let mut primary_site_id: Option<String> = None;
    let mut stock_delta = 0.0;
    if let Some(req_stock) = input.stock {
        stock_delta = req_stock - current_total;
        if stock_delta != 0.0 {
            let psid = get_primary_site_id_in_tx(&tx, tenant_id)?.ok_or_else(|| {
                ProductWriteError::BadRequest {
                    error_code: None,
                    message: "An active primary site is required to update stock".to_string(),
                    details: None,
                }
            })?;
            let primary_on_hand: f64 = tx
                .query_row(
                    "SELECT on_hand FROM inventory_balances
                     WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3
                     LIMIT 1",
                    params![tenant_id, psid, input.id],
                    |r| r.get(0),
                )
                .optional()?
                .unwrap_or(0.0);
            if stock_delta < 0.0 && primary_on_hand < stock_delta.abs() {
                return Err(ProductWriteError::BadRequest {
                    error_code: Some("INVENTORY_ADJUSTMENT_SITE_STOCK_INSUFFICIENT"),
                    message: "The primary site cannot absorb this tenant-wide stock reduction"
                        .to_string(),
                    details: Some(json!({
                        "siteId": psid,
                        "available": primary_on_hand,
                        "requestedReduction": stock_delta.abs(),
                    })),
                });
            }
            primary_site_id = Some(psid);
        }
    }

    let next_initial_cost = input
        .initial_cost
        .map(round_money)
        .unwrap_or(current.initial_cost);
    let valuation_before = read_product_valuation(&tx, tenant_id, &input.id)?;

    let changed = tx.execute(
        "UPDATE products
         SET name = ?1, sku = ?2, description = ?3, category_id = ?4,
             price = ?5, price2 = ?6, price3 = ?7, cost = ?8,
             margin_percent1 = ?9, margin_percent2 = ?10, margin_percent3 = ?11,
             margin_amount1 = ?12, margin_amount2 = ?13, margin_amount3 = ?14,
             tax_rate = ?15, tax_kind = ?16, vat_rate_id = ?17,
             provider_id = ?18, location_id = ?19, initial_cost = ?20,
             min_stock = ?21, sell_by_fraction = ?22, fraction_step = ?23,
             fraction_minimum = ?24, tracks_stock = ?25, tracks_lots = ?26,
             tracks_serials = ?27, is_returnable_container = ?28,
             returnable_deposit_amount = ?29, is_active = ?30, barcode = ?31,
             image_url = ?32, updated_at = ?33, sync_status = 'pending',
             sync_version = ?34, version = ?35
         WHERE id = ?36 AND tenant_id = ?37 AND version = ?38",
        params![
            next_name,
            next_sku,
            next_description,
            next_category_id,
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
            next_tax_rate,
            next_tax_kind,
            next_vat_rate_id,
            next_provider_id,
            next_location_id,
            next_initial_cost,
            next_min_stock,
            i64::from(fraction.sell_by_fraction),
            fraction.fraction_step,
            fraction.fraction_minimum,
            i64::from(next_tracks_stock),
            i64::from(next_tracks_lots),
            i64::from(next_tracks_serials),
            i64::from(next_is_returnable),
            next_returnable_deposit,
            i64::from(next_is_active),
            next_barcode,
            next_image_url,
            now,
            next_sync_version,
            next_version,
            input.id,
            tenant_id,
            input.version,
        ],
    )?;
    if changed == 0 {
        return Err(ProductWriteError::StaleVersion {
            expected: input.version,
        });
    }

    // Build productAuditDiff (only changed audited fields)
    let mut before_diff = Map::new();
    let mut after_diff = Map::new();
    let mut diff_field = |k: &str, old_v: Value, new_v: Value| {
        if old_v != new_v {
            before_diff.insert(k.to_string(), old_v);
            after_diff.insert(k.to_string(), new_v);
        }
    };
    diff_field("name", json!(current.name), json!(next_name));
    diff_field("sku", json!(current.sku), json!(next_sku));
    diff_field("barcode", json!(current.barcode), json!(next_barcode));
    diff_field(
        "categoryId",
        json!(current.category_id),
        json!(next_category_id),
    );
    diff_field("price", json!(current.price), json!(pricing.price));
    diff_field("price2", json!(current.price2), json!(pricing.price2));
    diff_field("price3", json!(current.price3), json!(pricing.price3));
    diff_field("cost", json!(current.cost), json!(pricing.cost));
    if input.initial_cost.is_some() {
        diff_field(
            "initialCost",
            json!(current.initial_cost),
            json!(next_initial_cost),
        );
    }
    diff_field("taxRate", json!(current.tax_rate), json!(next_tax_rate));
    diff_field("taxKind", json!(current.tax_kind), json!(next_tax_kind));
    diff_field(
        "vatRateId",
        json!(current.vat_rate_id),
        json!(next_vat_rate_id),
    );
    diff_field("isActive", json!(current.is_active), json!(next_is_active));

    if !before_diff.is_empty() {
        let before_val = Value::Object(before_diff);
        let after_val = Value::Object(after_diff);
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "product.update",
                resource_type: "product",
                resource_id: &input.id,
                before: Some(&before_val),
                after: Some(&after_val),
                metadata: Some(&json!({ "name": next_name })),
                operation_id: meta.operation_id,
                id: None,
                created_at: Some(&now),
            },
        )?;
    }

    rebase_product_valuation_in_tx(
        &tx,
        anchor_key,
        valuation_before.as_ref(),
        tenant_id,
        &input.id,
        next_initial_cost,
        pricing.cost,
        actor_id,
        meta.operation_id,
        &now,
    )?;

    if let Some(req_stock) = input.stock
        && stock_delta != 0.0
        && let Some(ref psid) = primary_site_id
    {
        let (inv_delta_cents, cogs_delta_cents) = apply_inventory_balance_delta_in_tx(
            &tx,
            tenant_id,
            psid,
            &input.id,
            stock_delta,
            0.0,
            None,
            &now,
        )?;
        let stock_movement_id = nanoid_21();
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type,
                inventory_value_delta_cents, cogs_value_delta_cents,
                quantity, previous_stock, new_stock, reference, notes,
                created_by, sync_status, sync_version, created_at
             ) VALUES (
                ?1, ?2, ?3, ?4, 'adjustment',
                ?5, ?6,
                ?7, ?8, ?9, 'product-update', 'Stock changed from product edit',
                ?10, 'pending', 1, ?11
             )",
            params![
                stock_movement_id,
                tenant_id,
                input.id,
                psid,
                inv_delta_cents,
                cogs_delta_cents,
                stock_delta.abs(),
                current_total,
                req_stock,
                actor_id,
                now,
            ],
        )?;
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "inventory.adjust_stock",
                resource_type: "product",
                resource_id: &input.id,
                before: Some(&json!({ "stock": current_total })),
                after: Some(&json!({ "stock": req_stock })),
                metadata: Some(&json!({
                    "delta": stock_delta,
                    "siteId": psid,
                    "movementId": stock_movement_id,
                    "source": "product_update",
                })),
                operation_id: None,
                id: None,
                created_at: Some(&now),
            },
        )?;
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "inventory_movements",
                entity_id: &stock_movement_id,
                operation: "create",
                data: &json!({
                    "inventoryValueDeltaCents": inv_delta_cents,
                    "cogsValueDeltaCents": cogs_delta_cents,
                    "siteId": psid,
                    "id": stock_movement_id,
                    "productId": input.id,
                    "previousStock": current_total,
                    "newStock": req_stock,
                }),
                device_id: meta.device_id,
                idempotency_key: meta.idempotency_key,
                operation_id: meta.operation_id,
            },
        )?;
    }

    replace_unit_assignments_in_tx(&tx, &input.id, &resolved_unit_assignments, &now, false)?;
    replace_product_tax_components_in_tx(
        &tx,
        tenant_id,
        &input.id,
        &resolved_tax_components,
        &now,
        false,
    )?;

    if let Some(ref next_pharm_opt) = input.pharmacy
        && pharmacy_profile_changed
    {
        replace_pharmacy_product_profile_in_tx(
            &tx,
            tenant_id,
            &input.id,
            next_pharm_opt.as_ref(),
            &now,
        )?;
        let op = if next_pharm_opt.is_none() {
            "delete"
        } else if current_pharmacy.is_some() {
            "update"
        } else {
            "create"
        };
        let sync_data = match next_pharm_opt {
            None => json!({ "productId": input.id, "deleted": true }),
            Some(p) => {
                let mut m = serde_json::to_value(p)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                m.insert("productId".to_string(), json!(input.id));
                Value::Object(m)
            }
        };
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "pharmacy_product_profiles",
                entity_id: &input.id,
                operation: op,
                data: &sync_data,
                device_id: meta.device_id,
                idempotency_key: meta.idempotency_key,
                operation_id: meta.operation_id,
            },
        )?;
        let before_val = current_pharmacy
            .as_ref()
            .and_then(|p| serde_json::to_value(p).ok());
        let after_val = next_pharm_opt
            .as_ref()
            .and_then(|p| serde_json::to_value(p).ok());
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "pharmacy.product.profile.update",
                resource_type: "pharmacy_product_profile",
                resource_id: &input.id,
                before: before_val.as_ref(),
                after: after_val.as_ref(),
                metadata: None,
                operation_id: meta.operation_id,
                id: None,
                created_at: Some(&now),
            },
        )?;
    }

    if let Some(ref provs) = resolved_provider_assignments {
        replace_provider_assignments_in_tx(&tx, &input.id, provs, &now)?;
    }

    let mut sync_payload = json!({
        "id": input.id,
        "updatedAt": now,
        "syncStatus": "pending",
        "syncVersion": next_sync_version,
        "version": next_version,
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
        "taxRate": next_tax_rate,
        "taxKind": next_tax_kind,
        "vatRateId": next_vat_rate_id,
        "sellByFraction": fraction.sell_by_fraction,
        "fractionStep": fraction.fraction_step,
        "fractionMinimum": fraction.fraction_minimum,
        "tracksStock": next_tracks_stock,
        "tracksLots": next_tracks_lots,
        "tracksSerials": next_tracks_serials,
        "unitAssignments": resolved_unit_assignments,
        "taxComponents": resolved_tax_components,
    });
    if let Some(ref provs) = resolved_provider_assignments {
        sync_payload["providerAssignments"] = json!(provs);
    }
    for (sent, key, value) in [
        (input.name.is_some(), "name", json!(next_name)),
        (input.sku.is_some(), "sku", json!(next_sku)),
        (
            input.description.is_some(),
            "description",
            json!(next_description),
        ),
        (
            input.category_id.is_some(),
            "categoryId",
            json!(next_category_id),
        ),
        (
            normalized_provider_state.is_some(),
            "providerId",
            json!(next_provider_id),
        ),
        (
            input.location_id.is_some(),
            "locationId",
            json!(next_location_id),
        ),
        (
            input.initial_cost.is_some(),
            "initialCost",
            json!(next_initial_cost),
        ),
        (input.min_stock.is_some(), "minStock", json!(next_min_stock)),
        (
            input.is_returnable_container.is_some(),
            "isReturnableContainer",
            json!(next_is_returnable),
        ),
        (
            returnable_deposit_in_update_data,
            "returnableDepositAmount",
            json!(next_returnable_deposit),
        ),
        (input.is_active.is_some(), "isActive", json!(next_is_active)),
        (input.barcode.is_some(), "barcode", json!(next_barcode)),
        (input.image_url.is_some(), "imageUrl", json!(next_image_url)),
    ] {
        if sent {
            sync_payload[key] = value;
        }
    }
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "products",
            entity_id: &input.id,
            operation: "update",
            data: &sync_payload,
            device_id: meta.device_id,
            idempotency_key: meta.idempotency_key,
            operation_id: meta.operation_id,
        },
    )?;

    tx.commit()?;

    get_product_by_id(conn, tenant_id, Some("admin"), &input.id, None)?
        .ok_or(ProductWriteError::NotFound)
}

pub fn delete_product_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    id: &str,
) -> Result<(), ProductWriteError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    type DeleteProductRow = (String, String, Option<i64>, i64, Option<i64>);
    let existing: Option<DeleteProductRow> = tx
        .query_row(
            "SELECT name, sku, is_active, version, sync_version
             FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((name, sku, is_active_raw, version, sync_version_raw)) = existing else {
        return Err(ProductWriteError::NotFound);
    };
    let is_active = is_active_raw.unwrap_or(1) != 0;
    if !is_active {
        tx.commit()?;
        return Ok(());
    }

    let now = now_iso_utc();
    let next_version = version + 1;
    let next_sync_version = sync_version_raw.unwrap_or(0) + 1;

    tx.execute(
        "UPDATE products
         SET is_active = 0, updated_at = ?1, version = ?2,
             sync_status = 'pending', sync_version = ?3
         WHERE id = ?4 AND tenant_id = ?5",
        params![now, next_version, next_sync_version, id, tenant_id],
    )?;

    let sync_payload = json!({
        "id": id,
        "isActive": false,
        "updatedAt": now,
        "version": next_version,
        "syncStatus": "pending",
        "syncVersion": next_sync_version,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "products",
            entity_id: id,
            operation: "update",
            data: &sync_payload,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let before = json!({ "name": name, "sku": sku, "isActive": is_active });
    let after = json!({ "isActive": false });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "product.delete",
            resource_type: "product",
            resource_id: id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: Some(&now),
        },
    )?;

    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gs1_check_digit_matches_shared_test_vectors() {
        for valid in [
            "7701234567897",
            "96385074",
            "036000291452",
            "10001",
            "ABC12345",
            "",
        ] {
            assert!(!has_invalid_gs1_check_digit(Some(valid)), "{valid}");
        }
        for invalid in [
            "7701234567890",
            "96385071",
            "036000291453",
            " 7701234567891 ",
        ] {
            assert!(has_invalid_gs1_check_digit(Some(invalid)), "{invalid}");
        }
    }

    #[test]
    fn pricing_normalization_matches_ts_margins() {
        let p = normalize_product_pricing(
            14_000.0, 22_500.0, 20_000.0, 0.0, None, None, None, None, None, None,
        );
        assert_eq!(p.cost, 14_000.0);
        assert_eq!(p.price, 22_500.0);
        assert_eq!(p.margin_amount1, 8_500.0);
        assert_eq!(p.margin_percent1, 60.71);
        assert_eq!(p.price2, 20_000.0);
        assert_eq!(p.margin_amount2, 6_000.0);
        assert_eq!(p.margin_percent2, 42.86);
        assert_eq!(p.price3, 0.0);
        assert_eq!(p.margin_amount3, 0.0);
        assert_eq!(p.margin_percent3, 0.0);
    }
}
