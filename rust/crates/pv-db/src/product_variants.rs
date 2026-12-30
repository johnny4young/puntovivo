//! Product variant matrices and combo/kit bundle component management matching:
//! - `packages/server/src/application/products/createVariantMatrix.ts`
//! - `packages/server/src/services/product-bundles.ts`
//! - `packages/server/src/trpc/routers/products/queries.ts` (`getVariantMatrix`, `getBundleComponents`)

use std::collections::{HashMap, HashSet};

use icu_properties::{CodePointSetData, props::Diacritic};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::inventory_write::round_quantity;
use crate::products::{
    PRODUCT_SELECT_COLS, ProductBaseRow, ProductDetail, can_view_product_cost, get_product_by_id,
    map_product_base_row,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const STOCK_EPSILON: f64 = 1e-9;
const MAX_VARIANTS: usize = 100;
const MAX_SKU_LENGTH: usize = 100;
const MAX_PRODUCT_NAME_LENGTH: usize = 255;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProductVariantAxis {
    pub name: String,
    pub values: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VariantMatrixResponse {
    pub parent: ProductDetail,
    pub axes: Vec<ProductVariantAxis>,
    pub variants: Vec<ProductBaseRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedVariantSummary {
    pub id: String,
    pub name: String,
    pub sku: String,
    pub signature: String,
    pub values: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateVariantMatrixResponse {
    pub parent_product_id: String,
    pub axes: Vec<ProductVariantAxis>,
    pub variants: Vec<CreatedVariantSummary>,
}

#[derive(Debug, Clone)]
pub struct BundleComponentEntry {
    pub component_product_id: String,
    pub quantity: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleComponentDetail {
    pub id: String,
    pub bundle_product_id: String,
    pub component_product_id: String,
    pub component_name: String,
    pub component_sku: String,
    pub quantity: f64,
    pub tracks_stock: bool,
    pub unit_cost: Option<f64>,
}

#[derive(Debug)]
pub enum ProductVariantError {
    NotFound {
        error_code: Option<&'static str>,
        message: &'static str,
    },
    BadRequest {
        error_code: Option<&'static str>,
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

impl From<DbError> for ProductVariantError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for ProductVariantError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

fn sku_token(value: &str) -> String {
    let mut cleaned = String::new();
    let mut prev_hyphen = true;
    let diacritics = CodePointSetData::new::<Diacritic>();
    for ch in value.nfd() {
        if diacritics.contains(ch) {
            continue;
        }
        for up in ch.to_uppercase() {
            if up.is_ascii_alphanumeric() {
                cleaned.push(up);
                prev_hyphen = false;
            } else if !prev_hyphen {
                cleaned.push('-');
                prev_hyphen = true;
            }
        }
    }
    let trimmed = cleaned.trim_matches('-');
    trimmed.chars().take(20).collect()
}

fn tokens_for_axis(axis: &ProductVariantAxis) -> Vec<String> {
    let base_tokens: Vec<String> = axis
        .values
        .iter()
        .enumerate()
        .map(|(idx, v)| {
            let tok = sku_token(v);
            if tok.is_empty() {
                format!("OPT{}", idx + 1)
            } else {
                tok
            }
        })
        .collect();
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for tok in &base_tokens {
        *counts.entry(tok.as_str()).or_insert(0) += 1;
    }
    base_tokens
        .iter()
        .enumerate()
        .map(|(idx, tok)| {
            if counts.get(tok.as_str()).copied().unwrap_or(0) > 1 {
                format!("{tok}-{}", idx + 1)
            } else {
                tok.clone()
            }
        })
        .collect()
}

fn truncate_at_code_point_boundary(value: &str, max_utf16_units: usize) -> String {
    let mut out = String::new();
    let mut units = 0usize;
    for ch in value.chars() {
        let len = ch.len_utf16();
        if units + len > max_utf16_units {
            break;
        }
        out.push(ch);
        units += len;
    }
    out
}

fn build_variant_sku(parent_sku: &str, suffix: &str) -> Result<String, ProductVariantError> {
    let suffix_len = suffix.encode_utf16().count();
    if suffix_len + 1 >= MAX_SKU_LENGTH {
        return Err(ProductVariantError::BadRequest {
            error_code: Some("PRODUCT_VARIANT_SKU_CONFLICT"),
            message: "Variant option values leave no room for a SKU prefix".to_string(),
            details: None,
        });
    }
    let avail = MAX_SKU_LENGTH - suffix_len - 1;
    let prefix = truncate_at_code_point_boundary(parent_sku, avail);
    let prefix = prefix.trim_end_matches('-');
    Ok(format!("{prefix}-{suffix}"))
}

fn build_variant_name(parent_name: &str, value_label: &str) -> String {
    let suffix = format!(" · {value_label}");
    let suffix_len = suffix.encode_utf16().count();
    let max_prefix = MAX_PRODUCT_NAME_LENGTH.saturating_sub(suffix_len);
    let prefix = truncate_at_code_point_boundary(parent_name, max_prefix);
    format!("{}{suffix}", prefix.trim_end())
}

/// Serializes an ordered list of `(axis_name, value)` pairs as a compact JSON object
/// preserving axis insertion order (matching JS `JSON.stringify(Object.fromEntries(...))`).
fn serialize_ordered_values(pairs: &[(&str, &str)]) -> String {
    let mut out = String::from("{");
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(k).expect("key json"));
        out.push(':');
        out.push_str(&serde_json::to_string(v).expect("val json"));
    }
    out.push('}');
    out
}

struct VariantPreviewItem {
    name: String,
    sku: String,
    signature: String,
    values: Value,
}

fn build_variant_preview(
    parent_name: &str,
    parent_sku: &str,
    axes: &[ProductVariantAxis],
) -> Result<Vec<VariantPreviewItem>, ProductVariantError> {
    let axis_tokens: Vec<Vec<String>> = axes.iter().map(tokens_for_axis).collect();
    let mut combinations: Vec<Vec<(&str, &str)>> = vec![Vec::new()];

    for (axis_idx, axis) in axes.iter().enumerate() {
        let mut next = Vec::with_capacity(combinations.len() * axis.values.len());
        for combo in &combinations {
            for (val_idx, val) in axis.values.iter().enumerate() {
                let mut entry = combo.clone();
                entry.push((val.as_str(), axis_tokens[axis_idx][val_idx].as_str()));
                next.push(entry);
            }
        }
        combinations = next;
    }

    if combinations.is_empty() || combinations.len() > MAX_VARIANTS {
        return Err(ProductVariantError::BadRequest {
            error_code: Some("PRODUCT_VARIANT_MATRIX_EXISTS"),
            message: format!(
                "A variant matrix must contain between 1 and {MAX_VARIANTS} combinations"
            ),
            details: None,
        });
    }

    let mut used_suffixes: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(combinations.len());
    for combo in combinations {
        let ordered_pairs: Vec<(&str, &str)> = axes
            .iter()
            .enumerate()
            .map(|(i, ax)| (ax.name.as_str(), combo[i].0))
            .collect();
        let signature = serialize_ordered_values(&ordered_pairs);
        let mut val_map = Map::new();
        for (k, v) in &ordered_pairs {
            val_map.insert((*k).to_string(), Value::String((*v).to_string()));
        }
        let value_label = combo
            .iter()
            .map(|(v, _)| *v)
            .collect::<Vec<_>>()
            .join(" / ");
        let name = build_variant_name(parent_name, &value_label);
        let base_suffix = combo.iter().map(|(_, t)| *t).collect::<Vec<_>>().join("-");
        let mut suffix = base_suffix.clone();
        let mut disc = 2usize;
        while used_suffixes.contains(&suffix) {
            suffix = format!("{base_suffix}-{disc}");
            disc += 1;
        }
        used_suffixes.insert(suffix.clone());
        let sku = build_variant_sku(parent_sku, &suffix)?;
        out.push(VariantPreviewItem {
            name,
            sku,
            signature,
            values: Value::Object(val_map),
        });
    }
    Ok(out)
}

pub fn get_variant_matrix(
    conn: &Connection,
    tenant_id: &str,
    user_role: Option<&str>,
    parent_product_id: &str,
) -> Result<VariantMatrixResponse, ProductVariantError> {
    let parent = get_product_by_id(conn, tenant_id, user_role, parent_product_id, None)?;
    let Some(parent) = parent.filter(|p| p.base.catalog_type == "variant_parent") else {
        return Err(ProductVariantError::NotFound {
            error_code: None,
            message: "Variant matrix was not found",
        });
    };

    let sql = format!(
        "SELECT {PRODUCT_SELECT_COLS}
         FROM products
         LEFT JOIN categories ON products.category_id = categories.id
         LEFT JOIN locations ON products.location_id = locations.id
         LEFT JOIN providers ON products.provider_id = providers.id
         LEFT JOIN vat_rates ON products.vat_rate_id = vat_rates.id
         LEFT JOIN pharmacy_product_profiles
           ON pharmacy_product_profiles.product_id = products.id
          AND pharmacy_product_profiles.tenant_id = ?1
         WHERE products.tenant_id = ?1
           AND products.variant_parent_id = ?2
           AND products.catalog_type = 'variant'"
    );
    let mut stmt = conn.prepare(&sql)?;
    let mut variants: Vec<ProductBaseRow> = stmt
        .query_map(params![tenant_id, parent_product_id], map_product_base_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let axes: Vec<ProductVariantAxis> = parent
        .base
        .variant_axes
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .unwrap_or_default();

    variants.sort_by(|left, right| {
        for axis in &axes {
            let lv = left
                .variant_values
                .as_ref()
                .and_then(|m| m.get(&axis.name))
                .and_then(Value::as_str)
                .unwrap_or("");
            let rv = right
                .variant_values
                .as_ref()
                .and_then(|m| m.get(&axis.name))
                .and_then(Value::as_str)
                .unwrap_or("");
            let li = axis
                .values
                .iter()
                .position(|v| v == lv)
                .map(|i| i as isize)
                .unwrap_or(-1);
            let ri = axis
                .values
                .iter()
                .position(|v| v == rv)
                .map(|i| i as isize)
                .unwrap_or(-1);
            if li != ri {
                return li.cmp(&ri);
            }
        }
        left.sku.cmp(&right.sku)
    });

    for v in &mut variants {
        v.mask_cost_if_needed(user_role);
    }

    Ok(VariantMatrixResponse {
        parent,
        axes,
        variants,
    })
}

pub fn create_variant_matrix_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    parent_product_id: &str,
    raw_axes: &[ProductVariantAxis],
) -> Result<CreateVariantMatrixResponse, ProductVariantError> {
    let now_iso = now_iso_utc();
    let axes: Vec<ProductVariantAxis> = raw_axes
        .iter()
        .map(|a| ProductVariantAxis {
            name: a.name.trim().to_string(),
            values: a.values.iter().map(|v| v.trim().to_string()).collect(),
        })
        .collect();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    struct ParentRow {
        id: String,
        tenant_id: String,
        name: String,
        sku: String,
        description: Option<String>,
        category_id: Option<String>,
        price: f64,
        price2: f64,
        price3: f64,
        cost: f64,
        margin_percent1: f64,
        margin_percent2: f64,
        margin_percent3: f64,
        margin_amount1: f64,
        margin_amount2: f64,
        margin_amount3: f64,
        tax_rate: f64,
        tax_kind: String,
        vat_rate_id: Option<String>,
        provider_id: Option<String>,
        location_id: Option<String>,
        initial_cost: f64,
        currency_code: String,
        min_stock: f64,
        sell_by_fraction: bool,
        fraction_step: Option<f64>,
        fraction_minimum: Option<f64>,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
        is_active: bool,
        barcode: Option<String>,
        image_url: Option<String>,
        version: i64,
        sync_version: i64,
        created_at: String,
    }

    let parent: Option<ParentRow> = tx
        .query_row(
            "SELECT id, tenant_id, name, sku, description, category_id,
                    price, price2, price3, cost,
                    margin_percent1, margin_percent2, margin_percent3,
                    margin_amount1, margin_amount2, margin_amount3,
                    tax_rate, tax_kind, vat_rate_id, provider_id, location_id,
                    initial_cost, currency_code, min_stock,
                    sell_by_fraction, fraction_step, fraction_minimum,
                    tracks_stock, tracks_lots, tracks_serials,
                    catalog_type, COALESCE(is_active, 1), barcode, image_url,
                    version, COALESCE(sync_version, 0), created_at
             FROM products
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![parent_product_id, tenant_id],
            |r| {
                Ok(ParentRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    name: r.get(2)?,
                    sku: r.get(3)?,
                    description: r.get(4)?,
                    category_id: r.get(5)?,
                    price: r.get(6)?,
                    price2: r.get(7)?,
                    price3: r.get(8)?,
                    cost: r.get(9)?,
                    margin_percent1: r.get(10)?,
                    margin_percent2: r.get(11)?,
                    margin_percent3: r.get(12)?,
                    margin_amount1: r.get(13)?,
                    margin_amount2: r.get(14)?,
                    margin_amount3: r.get(15)?,
                    tax_rate: r.get(16)?,
                    tax_kind: r.get(17)?,
                    vat_rate_id: r.get(18)?,
                    provider_id: r.get(19)?,
                    location_id: r.get(20)?,
                    initial_cost: r.get(21)?,
                    currency_code: r.get(22)?,
                    min_stock: r.get(23)?,
                    sell_by_fraction: r.get::<_, i64>(24)? != 0,
                    fraction_step: r.get(25)?,
                    fraction_minimum: r.get(26)?,
                    tracks_stock: r.get::<_, i64>(27)? != 0,
                    tracks_lots: r.get::<_, i64>(28)? != 0,
                    tracks_serials: r.get::<_, i64>(29)? != 0,
                    catalog_type: r.get(30)?,
                    is_active: r.get::<_, i64>(31)? != 0,
                    barcode: r.get(32)?,
                    image_url: r.get(33)?,
                    version: r.get(34)?,
                    sync_version: r.get(35)?,
                    created_at: r.get(36)?,
                })
            },
        )
        .optional()?;

    let Some(parent) = parent else {
        return Err(ProductVariantError::NotFound {
            error_code: Some("PRODUCT_VARIANT_PARENT_NOT_FOUND"),
            message: "Variant parent product was not found for this tenant",
        });
    };
    if parent.catalog_type != "standard" {
        return Err(ProductVariantError::Conflict {
            error_code: "PRODUCT_VARIANT_MATRIX_EXISTS",
            message: "This product already belongs to a variant matrix".to_string(),
            details: Some(json!({
                "parentProductId": parent.id,
                "catalogType": parent.catalog_type,
            })),
        });
    }
    if parent.tracks_serials {
        return Err(ProductVariantError::Conflict {
            error_code: "PRODUCT_SERIAL_VARIANT_PARENT_UNSUPPORTED",
            message: "A serial-tracked product cannot become a variant matrix parent".to_string(),
            details: Some(json!({ "parentProductId": parent.id })),
        });
    }

    let has_history: bool = tx.query_row(
        "SELECT
            EXISTS(SELECT 1 FROM sale_items si INNER JOIN products p ON si.product_id = p.id WHERE p.tenant_id = ?1 AND si.product_id = ?2)
            OR EXISTS(SELECT 1 FROM purchase_items pi INNER JOIN products p ON pi.product_id = p.id WHERE p.tenant_id = ?1 AND pi.product_id = ?2)
            OR EXISTS(SELECT 1 FROM order_items oi INNER JOIN products p ON oi.product_id = p.id WHERE p.tenant_id = ?1 AND oi.product_id = ?2)
            OR EXISTS(SELECT 1 FROM transfer_order_items ti INNER JOIN products p ON ti.product_id = p.id WHERE p.tenant_id = ?1 AND ti.product_id = ?2)",
        params![tenant_id, parent.id],
        |r| r.get(0),
    )?;
    if has_history {
        return Err(ProductVariantError::Conflict {
            error_code: "PRODUCT_VARIANT_PARENT_HAS_HISTORY",
            message:
                "A product referenced by an operational document cannot become a matrix parent"
                    .to_string(),
            details: Some(json!({ "parentProductId": parent.id })),
        });
    }

    let non_zero: Option<String> = tx
        .query_row(
            "SELECT id FROM inventory_balances
             WHERE tenant_id = ?1 AND product_id = ?2 AND ABS(on_hand) > ?3
             LIMIT 1",
            params![tenant_id, parent.id, STOCK_EPSILON],
            |r| r.get(0),
        )
        .optional()?;
    if non_zero.is_some() {
        return Err(ProductVariantError::Conflict {
            error_code: "PRODUCT_VARIANT_PARENT_REQUIRES_ZERO_STOCK",
            message: "A product must have zero stock at every site before creating variants"
                .to_string(),
            details: Some(json!({ "parentProductId": parent.id })),
        });
    }

    let preview = build_variant_preview(&parent.name, &parent.sku, &axes)?;
    let generated_skus: Vec<&str> = preview.iter().map(|v| v.sku.as_str()).collect();
    let unique_skus: HashSet<&str> = generated_skus.iter().copied().collect();
    if unique_skus.len() != generated_skus.len() {
        return Err(ProductVariantError::Conflict {
            error_code: "PRODUCT_VARIANT_SKU_CONFLICT",
            message: "The generated variant SKUs are not unique".to_string(),
            details: None,
        });
    }
    let skus_json = serde_json::to_string(&generated_skus).unwrap_or_else(|_| "[]".to_string());
    let conflict_sku: Option<String> = tx
        .query_row(
            "SELECT sku FROM products
             WHERE tenant_id = ?1 AND sku IN (SELECT value FROM json_each(?2))
             LIMIT 1",
            params![tenant_id, skus_json],
            |r| r.get(0),
        )
        .optional()?;
    if let Some(sku) = conflict_sku {
        return Err(ProductVariantError::Conflict {
            error_code: "PRODUCT_VARIANT_SKU_CONFLICT",
            message: format!("Generated SKU {sku} already exists"),
            details: Some(json!({ "sku": sku })),
        });
    }

    struct SourceUnit {
        unit_id: String,
        equivalence: f64,
        price: f64,
        price2: f64,
        price3: f64,
        is_base: bool,
        barcode: Option<String>,
    }
    let source_units: Vec<SourceUnit> = {
        let mut stmt = tx.prepare(
            "SELECT unit_id, equivalence, price, price2, price3, is_base, barcode
             FROM unit_x_product WHERE product_id = ?1",
        )?;
        stmt.query_map(params![parent.id], |r| {
            Ok(SourceUnit {
                unit_id: r.get(0)?,
                equivalence: r.get(1)?,
                price: r.get(2)?,
                price2: r.get(3)?,
                price3: r.get(4)?,
                is_base: r.get::<_, i64>(5)? != 0,
                barcode: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let source_providers: Vec<String> = {
        let mut stmt =
            tx.prepare("SELECT provider_id FROM product_x_provider WHERE product_id = ?1")?;
        stmt.query_map(params![parent.id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };

    struct SourceTaxComponent {
        component_key: String,
        vat_rate_id: Option<String>,
        tax_kind: String,
        tax_rate: f64,
        position: i64,
    }
    let mut source_taxes: Vec<SourceTaxComponent> = {
        let mut stmt = tx.prepare(
            "SELECT component_key, vat_rate_id, tax_kind, tax_rate, position
             FROM product_tax_components
             WHERE tenant_id = ?1 AND product_id = ?2
             ORDER BY position ASC",
        )?;
        stmt.query_map(params![tenant_id, parent.id], |r| {
            Ok(SourceTaxComponent {
                component_key: r.get(0)?,
                vat_rate_id: r.get(1)?,
                tax_kind: r.get(2)?,
                tax_rate: r.get(3)?,
                position: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    if source_taxes.is_empty() {
        let component_key = match &parent.vat_rate_id {
            Some(vid) => format!("vat:{vid}"),
            None => format!("legacy:{}:{:.6}", parent.tax_kind, parent.tax_rate),
        };
        source_taxes.push(SourceTaxComponent {
            component_key,
            vat_rate_id: parent.vat_rate_id.clone(),
            tax_kind: parent.tax_kind.clone(),
            tax_rate: parent.tax_rate,
            position: 0,
        });
    }

    let axes_json = serde_json::to_string(&axes).unwrap_or_else(|_| "[]".to_string());
    let next_parent_version = parent.version + 1;
    let next_parent_sync_version = parent.sync_version + 1;

    tx.execute(
        "UPDATE products
         SET catalog_type = 'variant_parent',
             variant_axes = ?1,
             is_active = 0,
             version = ?2,
             sync_status = 'pending',
             sync_version = ?3,
             updated_at = ?4
         WHERE id = ?5 AND tenant_id = ?6",
        params![
            axes_json,
            next_parent_version,
            next_parent_sync_version,
            now_iso,
            parent.id,
            tenant_id,
        ],
    )?;

    let parent_unit_sync: Vec<Value> = source_units
        .iter()
        .map(|u| {
            json!({
                "unitId": u.unit_id,
                "equivalence": u.equivalence,
                "price": u.price,
                "price2": u.price2,
                "price3": u.price3,
                "isBase": u.is_base,
                "barcode": u.barcode,
            })
        })
        .collect();
    let child_unit_sync: Vec<Value> = source_units
        .iter()
        .map(|u| {
            json!({
                "unitId": u.unit_id,
                "equivalence": u.equivalence,
                "price": u.price,
                "price2": u.price2,
                "price3": u.price3,
                "isBase": u.is_base,
                "barcode": Value::Null,
            })
        })
        .collect();
    let provider_sync: Vec<Value> = source_providers
        .iter()
        .map(|pid| json!({ "providerId": pid }))
        .collect();

    let build_product_sync_payload = |id: &str,
                                      name: &str,
                                      sku: &str,
                                      catalog_type: &str,
                                      variant_parent_id: Option<&str>,
                                      variant_axes: Value,
                                      variant_values: Value,
                                      variant_signature: Option<&str>,
                                      is_active: bool,
                                      barcode: Option<&str>,
                                      version: i64,
                                      sync_version: i64,
                                      created_at: &str,
                                      unit_assignments: &[Value]|
     -> Value {
        let mut m = Map::new();
        m.insert("id".into(), json!(id));
        m.insert("tenantId".into(), json!(parent.tenant_id));
        m.insert("name".into(), json!(name));
        m.insert("sku".into(), json!(sku));
        m.insert("description".into(), json!(parent.description));
        m.insert("categoryId".into(), json!(parent.category_id));
        m.insert("price".into(), json!(parent.price));
        m.insert("price2".into(), json!(parent.price2));
        m.insert("price3".into(), json!(parent.price3));
        m.insert("cost".into(), json!(parent.cost));
        m.insert("marginPercent1".into(), json!(parent.margin_percent1));
        m.insert("marginPercent2".into(), json!(parent.margin_percent2));
        m.insert("marginPercent3".into(), json!(parent.margin_percent3));
        m.insert("marginAmount1".into(), json!(parent.margin_amount1));
        m.insert("marginAmount2".into(), json!(parent.margin_amount2));
        m.insert("marginAmount3".into(), json!(parent.margin_amount3));
        m.insert("taxRate".into(), json!(parent.tax_rate));
        m.insert("taxKind".into(), json!(parent.tax_kind));
        m.insert("vatRateId".into(), json!(parent.vat_rate_id));
        m.insert("providerId".into(), json!(parent.provider_id));
        m.insert("locationId".into(), json!(parent.location_id));
        m.insert("initialCost".into(), json!(parent.initial_cost));
        m.insert("currencyCode".into(), json!(parent.currency_code));
        m.insert("minStock".into(), json!(parent.min_stock));
        m.insert("sellByFraction".into(), json!(parent.sell_by_fraction));
        m.insert("fractionStep".into(), json!(parent.fraction_step));
        m.insert("fractionMinimum".into(), json!(parent.fraction_minimum));
        m.insert("tracksStock".into(), json!(parent.tracks_stock));
        m.insert("tracksLots".into(), json!(parent.tracks_lots));
        m.insert("tracksSerials".into(), json!(parent.tracks_serials));
        m.insert("catalogType".into(), json!(catalog_type));
        m.insert("variantParentId".into(), json!(variant_parent_id));
        m.insert("variantAxes".into(), variant_axes);
        m.insert("variantValues".into(), variant_values);
        m.insert("variantSignature".into(), json!(variant_signature));
        m.insert("isActive".into(), json!(is_active));
        m.insert("barcode".into(), json!(barcode));
        m.insert("imageUrl".into(), json!(parent.image_url));
        m.insert("version".into(), json!(version));
        m.insert("syncStatus".into(), json!("pending"));
        m.insert("syncVersion".into(), json!(sync_version));
        m.insert("createdAt".into(), json!(created_at));
        m.insert("updatedAt".into(), json!(now_iso));
        m.insert("stock".into(), json!(0));
        m.insert("unitAssignments".into(), json!(unit_assignments));
        m.insert("providerAssignments".into(), json!(provider_sync));
        Value::Object(m)
    };

    let parent_sync_payload = build_product_sync_payload(
        &parent.id,
        &parent.name,
        &parent.sku,
        "variant_parent",
        None,
        json!(axes),
        Value::Null,
        None,
        false,
        parent.barcode.as_deref(),
        next_parent_version,
        next_parent_sync_version,
        &parent.created_at,
        &parent_unit_sync,
    );
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "products",
            entity_id: &parent.id,
            operation: "update",
            data: &parent_sync_payload,
            device_id: None,
            operation_id: None,
            idempotency_key: None,
        },
    )?;

    let mut created_variants = Vec::with_capacity(preview.len());
    for item in preview {
        let vid = nanoid_21();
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
                catalog_type, variant_parent_id, variant_axes, variant_values, variant_signature,
                is_active, barcode, image_url,
                embedding, embedding_blob, embedding_model, embedded_at,
                version, sync_status, sync_version, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9, ?10,
                ?11, ?12, ?13,
                ?14, ?15, ?16,
                ?17, ?18, ?19, ?20, ?21,
                ?22, ?23, ?24,
                ?25, ?26, ?27,
                ?28, ?29, ?30,
                'variant', ?31, NULL, ?32, ?33,
                ?34, NULL, ?35,
                NULL, NULL, NULL, NULL,
                0, 'pending', 1, ?36, ?36
             )",
            params![
                vid,
                parent.tenant_id,
                item.name,
                item.sku,
                parent.description,
                parent.category_id,
                parent.price,
                parent.price2,
                parent.price3,
                parent.cost,
                parent.margin_percent1,
                parent.margin_percent2,
                parent.margin_percent3,
                parent.margin_amount1,
                parent.margin_amount2,
                parent.margin_amount3,
                parent.tax_rate,
                parent.tax_kind,
                parent.vat_rate_id,
                parent.provider_id,
                parent.location_id,
                parent.initial_cost,
                parent.currency_code,
                parent.min_stock,
                i64::from(parent.sell_by_fraction),
                parent.fraction_step,
                parent.fraction_minimum,
                i64::from(parent.tracks_stock),
                i64::from(parent.tracks_lots),
                i64::from(parent.tracks_serials),
                parent.id,
                item.signature,
                item.signature,
                i64::from(parent.is_active),
                parent.image_url,
                now_iso,
            ],
        )?;

        for tc in &source_taxes {
            tx.execute(
                "INSERT INTO product_tax_components (
                    id, tenant_id, product_id, component_key, vat_rate_id,
                    tax_kind, tax_rate, position, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
                params![
                    nanoid_21(),
                    tenant_id,
                    vid,
                    tc.component_key,
                    tc.vat_rate_id,
                    tc.tax_kind,
                    tc.tax_rate,
                    tc.position,
                    now_iso,
                ],
            )?;
        }

        for u in &source_units {
            tx.execute(
                "INSERT INTO unit_x_product (
                    id, product_id, unit_id, equivalence, price, price2, price3,
                    is_base, barcode, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, NULL, ?9, ?9)",
                params![
                    nanoid_21(),
                    vid,
                    u.unit_id,
                    u.equivalence,
                    u.price,
                    u.price2,
                    u.price3,
                    i64::from(u.is_base),
                    now_iso,
                ],
            )?;
        }

        for pid in &source_providers {
            tx.execute(
                "INSERT INTO product_x_provider (id, product_id, provider_id, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![nanoid_21(), vid, pid, now_iso],
            )?;
        }

        let variant_sync_payload = build_product_sync_payload(
            &vid,
            &item.name,
            &item.sku,
            "variant",
            Some(&parent.id),
            Value::Null,
            item.values.clone(),
            Some(&item.signature),
            parent.is_active,
            None,
            0,
            1,
            &now_iso,
            &child_unit_sync,
        );
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "products",
                entity_id: &vid,
                operation: "create",
                data: &variant_sync_payload,
                device_id: None,
                operation_id: None,
                idempotency_key: None,
            },
        )?;

        created_variants.push(CreatedVariantSummary {
            id: vid,
            name: item.name,
            sku: item.sku,
            signature: item.signature,
            values: item.values,
        });
    }

    let axis_names: Vec<&str> = axes.iter().map(|a| a.name.as_str()).collect();
    let audit_after = json!({
        "parentProductId": parent.id,
        "variantCount": created_variants.len(),
        "axes": axis_names,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "product.variant_matrix.create",
            resource_type: "product",
            resource_id: &parent.id,
            before: None,
            after: Some(&audit_after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(CreateVariantMatrixResponse {
        parent_product_id: parent.id,
        axes,
        variants: created_variants,
    })
}

pub fn get_bundle_components(
    conn: &Connection,
    tenant_id: &str,
    user_role: Option<&str>,
    bundle_product_id: &str,
) -> Result<Vec<BundleComponentDetail>, DbError> {
    let show_cost = can_view_product_cost(user_role);
    let mut stmt = conn.prepare(
        "SELECT pbc.id, pbc.bundle_product_id, pbc.component_product_id,
                p.name, p.sku, pbc.quantity, p.tracks_stock, p.cost
         FROM product_bundle_components pbc
         INNER JOIN products p
           ON p.id = pbc.component_product_id AND p.tenant_id = ?1
         WHERE pbc.tenant_id = ?1 AND pbc.bundle_product_id = ?2
         ORDER BY p.name ASC, pbc.id ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, bundle_product_id], |r| {
            let cost: f64 = r.get(7)?;
            Ok(BundleComponentDetail {
                id: r.get(0)?,
                bundle_product_id: r.get(1)?,
                component_product_id: r.get(2)?,
                component_name: r.get(3)?,
                component_sku: r.get(4)?,
                quantity: r.get(5)?,
                tracks_stock: r.get::<_, i64>(6)? != 0,
                unit_cost: if show_cost { Some(cost) } else { None },
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn set_bundle_components_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    user_role: Option<&str>,
    bundle_product_id: &str,
    components: &[BundleComponentEntry],
) -> Result<Vec<BundleComponentDetail>, ProductVariantError> {
    let now_iso = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let bundle: Option<(String, String, bool, bool, bool)> = tx
        .query_row(
            "SELECT id, catalog_type, tracks_stock, tracks_lots, tracks_serials
             FROM products
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, bundle_product_id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, i64>(4)? != 0,
                ))
            },
        )
        .optional()?;
    let Some((_, catalog_type, tracks_stock, tracks_lots, tracks_serials)) = bundle else {
        return Err(ProductVariantError::NotFound {
            error_code: None,
            message: "Bundle product not found",
        });
    };
    if catalog_type == "variant_parent" {
        return Err(ProductVariantError::NotFound {
            error_code: None,
            message: "Bundle product not found",
        });
    }
    if !components.is_empty() && (tracks_stock || tracks_lots || tracks_serials) {
        return Err(ProductVariantError::BadRequest {
            error_code: Some("PRODUCT_BUNDLE_TRACKS_STOCK"),
            message: "A combo sells through its components and cannot track its own stock"
                .to_string(),
            details: Some(json!({ "productId": bundle_product_id })),
        });
    }

    let mut seen: HashSet<&str> = HashSet::new();
    for c in components {
        if c.component_product_id == bundle_product_id {
            return Err(ProductVariantError::BadRequest {
                error_code: None,
                message: "A bundle cannot include itself as a component".to_string(),
                details: None,
            });
        }
        if !c.quantity.is_finite() || round_quantity(c.quantity, 6) <= 0.0 {
            return Err(ProductVariantError::BadRequest {
                error_code: None,
                message: "Component quantity must be positive".to_string(),
                details: None,
            });
        }
        if !seen.insert(c.component_product_id.as_str()) {
            return Err(ProductVariantError::BadRequest {
                error_code: None,
                message: "Duplicate component product in bundle".to_string(),
                details: None,
            });
        }
    }

    if !seen.is_empty() {
        let existing_parent: Option<String> = tx
            .query_row(
                "SELECT id FROM product_bundle_components
                 WHERE tenant_id = ?1 AND component_product_id = ?2
                 LIMIT 1",
                params![tenant_id, bundle_product_id],
                |r| r.get(0),
            )
            .optional()?;
        if existing_parent.is_some() {
            return Err(ProductVariantError::BadRequest {
                error_code: None,
                message: "A product used inside another bundle cannot define nested components"
                    .to_string(),
                details: None,
            });
        }

        let ids_vec: Vec<&str> = seen.iter().copied().collect();
        let ids_json = serde_json::to_string(&ids_vec).unwrap_or_else(|_| "[]".to_string());

        let nested_bundle: Option<String> = tx
            .query_row(
                "SELECT bundle_product_id FROM product_bundle_components
                 WHERE tenant_id = ?1 AND bundle_product_id IN (SELECT value FROM json_each(?2))
                 LIMIT 1",
                params![tenant_id, ids_json],
                |r| r.get(0),
            )
            .optional()?;
        if nested_bundle.is_some() {
            return Err(ProductVariantError::BadRequest {
                error_code: None,
                message: "Bundle components cannot themselves be bundles".to_string(),
                details: None,
            });
        }

        let comp_rows: Vec<(String, String, bool, bool)> = {
            let mut stmt = tx.prepare(
                "SELECT id, catalog_type, tracks_lots, tracks_serials
                 FROM products
                 WHERE tenant_id = ?1 AND id IN (SELECT value FROM json_each(?2))",
            )?;
            stmt.query_map(params![tenant_id, ids_json], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)? != 0,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?
        };
        if comp_rows.len() != ids_vec.len() {
            return Err(ProductVariantError::BadRequest {
                error_code: None,
                message: "One or more bundle components do not belong to this business".to_string(),
                details: None,
            });
        }
        for (_, ct, tl, ts) in comp_rows {
            if ct == "variant_parent" || tl || ts {
                return Err(ProductVariantError::BadRequest {
                    error_code: None,
                    message: "Bundle components must be standard stock products without lot or serial custody"
                        .to_string(),
                    details: None,
                });
            }
        }
    }

    let before_entries: Vec<Value> = {
        let mut stmt = tx.prepare(
            "SELECT component_product_id, quantity
             FROM product_bundle_components
             WHERE tenant_id = ?1 AND bundle_product_id = ?2",
        )?;
        stmt.query_map(params![tenant_id, bundle_product_id], |r| {
            Ok(json!({
                "componentProductId": r.get::<_, String>(0)?,
                "quantity": r.get::<_, f64>(1)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    tx.execute(
        "DELETE FROM product_bundle_components
         WHERE tenant_id = ?1 AND bundle_product_id = ?2",
        params![tenant_id, bundle_product_id],
    )?;

    let mut after_entries = Vec::with_capacity(components.len());
    for c in components {
        let qty = round_quantity(c.quantity, 6);
        tx.execute(
            "INSERT INTO product_bundle_components (
                id, tenant_id, bundle_product_id, component_product_id, quantity, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)",
            params![
                nanoid_21(),
                tenant_id,
                bundle_product_id,
                c.component_product_id,
                qty,
                now_iso,
            ],
        )?;
        after_entries.push(json!({
            "componentProductId": c.component_product_id,
            "quantity": qty,
        }));
    }

    let before_val = json!({ "bundleComponents": before_entries });
    let after_val = json!({ "bundleComponents": after_entries });
    let metadata = json!({ "kind": "bundle_components" });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "product.update",
            resource_type: "product",
            resource_id: bundle_product_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&metadata),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(get_bundle_components(
        conn,
        tenant_id,
        user_role,
        bundle_product_id,
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_preview_generates_deterministic_skus_and_axis_order_signatures() {
        let axes = vec![
            ProductVariantAxis {
                name: "Talla".to_string(),
                values: vec!["M".to_string(), "L".to_string()],
            },
            ProductVariantAxis {
                name: "Color".to_string(),
                values: vec!["Café".to_string(), "Azul".to_string()],
            },
        ];
        let preview = build_variant_preview("Camiseta Básica", "CAM-01", &axes).unwrap();
        assert_eq!(preview.len(), 4);
        assert_eq!(preview[0].sku, "CAM-01-M-CAFE");
        assert_eq!(preview[0].signature, r#"{"Talla":"M","Color":"Café"}"#);
        assert_eq!(preview[0].name, "Camiseta Básica · M / Café");
    }

    #[test]
    fn sku_token_matches_js_nfd_and_unicode_uppercase() {
        assert_eq!(sku_token("1º"), "1");
        assert_eq!(sku_token("2ª"), "2");
        assert_eq!(sku_token("Nº 1"), "N-1");
        assert_eq!(sku_token("10m²"), "10M");
        assert_eq!(sku_token("½ Litro"), "LITRO");
        assert_eq!(sku_token("Café™"), "CAFE");
        assert_eq!(sku_token("Maß"), "MASS");
        assert_eq!(sku_token("3´x2´"), "3X2");
        assert_eq!(sku_token("Col·lecció"), "COLLECCIO");
        assert_eq!(sku_token("A^B`C¨D¯E¸F"), "ABCDEF");
        // An enclosing circle is a combining mark, but JS does not class it as a diacritic.
        assert_eq!(sku_token("A\u{20DD}B"), "A-B");
    }
}
