//! Product search repository: exact code lookup, FTS5 BM25 ranking, literal
//! fallback, relation hydration, site stock breakdown, unit assignments, and
//! FEFO next-lot hints.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::{Connection, OptionalExtension, params, types::Value as SqlValue};
use serde::Serialize;
use serde_json::Value;
use unicode_normalization::UnicodeNormalization;

use crate::dashboard::parse_supported_timezone;
use crate::locale::resolve_tenant_locale;
use crate::{DbError, now_iso_utc};

const MAX_QUERY_TOKENS: usize = 8;
const MAX_TOKEN_LENGTH: usize = 48;
const SELECTIVE_MATCH_LIMIT: usize = 64;
const EMPTY_MATCH: &str = r#"tenant_scope:"empty" NOT tenant_scope:"empty""#;

#[derive(Debug, Clone, Default)]
pub struct ProductSearchInput {
    pub q: String,
    pub limit: i64,
    pub category_id: Option<String>,
    pub provider_id: Option<String>,
    pub is_active: Option<bool>,
    pub tracks_stock: Option<bool>,
    pub pharmacy_only: Option<bool>,
    pub site_id: Option<String>,
    pub include_next_lot: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PharmacyProfileDto {
    pub active_ingredient: Option<String>,
    pub generic_name: Option<String>,
    pub concentration: Option<String>,
    pub dosage_form: Option<String>,
    pub administration_route: Option<String>,
    pub presentation: Option<String>,
    pub doses_per_pack: Option<i64>,
    pub cum_code: Option<String>,
    pub manufacturer: Option<String>,
    pub authorization_holder: Option<String>,
    pub sanitary_registration: Option<String>,
    pub registration_expires_at: Option<String>,
    pub classification: Option<String>,
    pub storage_conditions: Option<String>,
    pub requires_cold_chain: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitAssignmentDto {
    pub id: String,
    pub product_id: String,
    pub unit_id: String,
    pub unit_name: Option<String>,
    pub unit_abbreviation: Option<String>,
    pub unit_dimension: Option<String>,
    pub unit_reference_factor: Option<f64>,
    pub unit_is_active: Option<bool>,
    pub equivalence: f64,
    pub price: f64,
    pub price2: f64,
    pub price3: f64,
    pub is_base: bool,
    pub barcode: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteStockDto {
    pub site_id: String,
    pub site_name: String,
    pub on_hand: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NextLotHintDto {
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub days_to_expiry: Option<i64>,
    pub near_expiry: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductBaseRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub sku: String,
    pub description: Option<String>,
    pub category_id: Option<String>,
    pub price: f64,
    pub price2: f64,
    pub price3: f64,
    pub cost: Option<f64>,
    pub margin_percent1: Option<f64>,
    pub margin_percent2: Option<f64>,
    pub margin_percent3: Option<f64>,
    pub margin_amount1: Option<f64>,
    pub margin_amount2: Option<f64>,
    pub margin_amount3: Option<f64>,
    pub tax_rate: f64,
    pub tax_kind: String,
    pub vat_rate_id: Option<String>,
    pub provider_id: Option<String>,
    pub location_id: Option<String>,
    pub initial_cost: Option<f64>,
    pub stock: f64,
    pub min_stock: f64,
    pub sell_by_fraction: bool,
    pub fraction_step: Option<f64>,
    pub fraction_minimum: Option<f64>,
    pub tracks_stock: bool,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub is_returnable_container: bool,
    pub returnable_deposit_amount: f64,
    pub catalog_type: String,
    pub variant_parent_id: Option<String>,
    pub variant_axes: Option<Value>,
    pub variant_values: Option<Value>,
    pub variant_signature: Option<String>,
    pub is_active: Option<bool>,
    pub barcode: Option<String>,
    pub image_url: Option<String>,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
    pub category_name: Option<String>,
    pub location_code: Option<String>,
    pub location_name: Option<String>,
    pub provider_name: Option<String>,
    pub vat_rate_name: Option<String>,
    pub pharmacy: Option<PharmacyProfileDto>,
}

impl ProductBaseRow {
    pub fn mask_cost_if_needed(&mut self, role: Option<&str>) {
        if !can_view_product_cost(role) {
            self.cost = None;
            self.initial_cost = None;
            self.margin_percent1 = None;
            self.margin_percent2 = None;
            self.margin_percent3 = None;
            self.margin_amount1 = None;
            self.margin_amount2 = None;
            self.margin_amount3 = None;
        }
    }
}

const PRODUCT_SELECT_COLS: &str = "
    products.id, products.tenant_id, products.name, products.sku, products.description,
    products.category_id, products.price, products.price2, products.price3, products.cost,
    products.margin_percent1, products.margin_percent2, products.margin_percent3,
    products.margin_amount1, products.margin_amount2, products.margin_amount3,
    products.tax_rate, products.tax_kind, products.vat_rate_id, products.provider_id,
    products.location_id, products.initial_cost,
    COALESCE((
        SELECT product_stock_totals.total FROM product_stock_totals
        WHERE product_stock_totals.product_id = products.id
          AND product_stock_totals.tenant_id = products.tenant_id
    ), 0) AS stock,
    products.min_stock, products.sell_by_fraction, products.fraction_step,
    products.fraction_minimum, products.tracks_stock, products.tracks_lots,
    products.tracks_serials, products.is_returnable_container,
    products.returnable_deposit_amount, products.catalog_type, products.variant_parent_id,
    products.variant_axes, products.variant_values, products.variant_signature,
    products.is_active, products.barcode, products.image_url, products.sync_status,
    products.sync_version, products.version, products.created_at, products.updated_at,
    categories.name, locations.code, locations.name, providers.name, vat_rates.name,
    pharmacy_product_profiles.product_id,
    pharmacy_product_profiles.active_ingredient,
    pharmacy_product_profiles.generic_name,
    pharmacy_product_profiles.concentration,
    pharmacy_product_profiles.dosage_form,
    pharmacy_product_profiles.administration_route,
    pharmacy_product_profiles.presentation,
    pharmacy_product_profiles.doses_per_pack,
    pharmacy_product_profiles.cum_code,
    pharmacy_product_profiles.manufacturer,
    pharmacy_product_profiles.authorization_holder,
    pharmacy_product_profiles.sanitary_registration,
    pharmacy_product_profiles.registration_expires_at,
    pharmacy_product_profiles.classification,
    pharmacy_product_profiles.storage_conditions,
    pharmacy_product_profiles.requires_cold_chain
";

fn map_product_base_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProductBaseRow> {
    let variant_axes: Option<String> = r.get(34)?;
    let variant_values: Option<String> = r.get(35)?;
    let is_active_raw: Option<i64> = r.get(37)?;
    let pharm_marker: Option<String> = r.get(50)?;
    let pharmacy = if pharm_marker.is_some() {
        let cold: Option<i64> = r.get(65)?;
        Some(PharmacyProfileDto {
            active_ingredient: r.get(51)?,
            generic_name: r.get(52)?,
            concentration: r.get(53)?,
            dosage_form: r.get(54)?,
            administration_route: r.get(55)?,
            presentation: r.get(56)?,
            doses_per_pack: r.get(57)?,
            cum_code: r.get(58)?,
            manufacturer: r.get(59)?,
            authorization_holder: r.get(60)?,
            sanitary_registration: r.get(61)?,
            registration_expires_at: r.get(62)?,
            classification: r.get(63)?,
            storage_conditions: r.get(64)?,
            requires_cold_chain: cold.map(|v| v != 0),
        })
    } else {
        None
    };
    Ok(ProductBaseRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        sku: r.get(3)?,
        description: r.get(4)?,
        category_id: r.get(5)?,
        price: r.get(6)?,
        price2: r.get(7)?,
        price3: r.get(8)?,
        cost: Some(r.get(9)?),
        margin_percent1: Some(r.get(10)?),
        margin_percent2: Some(r.get(11)?),
        margin_percent3: Some(r.get(12)?),
        margin_amount1: Some(r.get(13)?),
        margin_amount2: Some(r.get(14)?),
        margin_amount3: Some(r.get(15)?),
        tax_rate: r.get(16)?,
        tax_kind: r.get(17)?,
        vat_rate_id: r.get(18)?,
        provider_id: r.get(19)?,
        location_id: r.get(20)?,
        initial_cost: Some(r.get(21)?),
        stock: r.get(22)?,
        min_stock: r.get(23)?,
        sell_by_fraction: r.get::<_, i64>(24)? != 0,
        fraction_step: r.get(25)?,
        fraction_minimum: r.get(26)?,
        tracks_stock: r.get::<_, i64>(27)? != 0,
        tracks_lots: r.get::<_, i64>(28)? != 0,
        tracks_serials: r.get::<_, i64>(29)? != 0,
        is_returnable_container: r.get::<_, i64>(30)? != 0,
        returnable_deposit_amount: r.get(31)?,
        catalog_type: r.get(32)?,
        variant_parent_id: r.get(33)?,
        variant_axes: variant_axes.and_then(|s| serde_json::from_str(&s).ok()),
        variant_values: variant_values.and_then(|s| serde_json::from_str(&s).ok()),
        variant_signature: r.get(36)?,
        is_active: is_active_raw.map(|v| v != 0),
        barcode: r.get(38)?,
        image_url: r.get(39)?,
        sync_status: r.get(40)?,
        sync_version: r.get(41)?,
        version: r.get(42)?,
        created_at: r.get(43)?,
        updated_at: r.get(44)?,
        category_name: r.get(45)?,
        location_code: r.get(46)?,
        location_name: r.get(47)?,
        provider_name: r.get(48)?,
        vat_rate_name: r.get(49)?,
        pharmacy,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchProductItem {
    #[serde(flatten)]
    pub base: ProductBaseRow,
    pub site_stock: Option<f64>,
    pub other_sites: Option<Vec<SiteStockDto>>,
    pub unit_assignments: Vec<UnitAssignmentDto>,
    pub base_unit_id: Option<String>,
    pub base_unit_name: Option<String>,
    pub base_unit_abbreviation: Option<String>,
    pub base_unit_price: f64,
    pub next_lot: Option<NextLotHintDto>,
}

pub fn can_view_product_cost(role: Option<&str>) -> bool {
    matches!(role, Some("admin" | "manager"))
}

pub fn is_sales_role(role: Option<&str>) -> bool {
    matches!(role, Some("admin" | "manager" | "cashier"))
}

pub fn normalize_sanitary_registration(value: &str) -> String {
    let nfkc: String = value.nfkc().collect();
    let collapsed = nfkc.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.to_uppercase()
}

pub fn product_search_tenant_scope(tenant_id: &str) -> String {
    format!("t{}", hex::encode(tenant_id.as_bytes()))
}

/// Converts untrusted operator text to quoted FTS5 prefix phrases matching
/// `services/products/fts-search.ts`.
pub fn build_product_text_query(query: &str) -> Option<String> {
    let nfc: String = query.nfc().collect();
    let mut tokens: Vec<String> = Vec::new();
    let mut current = String::new();
    for ch in nfc.chars() {
        if ch.is_alphanumeric() {
            current.push(ch);
        } else if !current.is_empty() {
            let truncated: String = current.chars().take(MAX_TOKEN_LENGTH).collect();
            tokens.push(truncated);
            current.clear();
            if tokens.len() == MAX_QUERY_TOKENS {
                break;
            }
        }
    }
    if !current.is_empty() && tokens.len() < MAX_QUERY_TOKENS {
        let truncated: String = current.chars().take(MAX_TOKEN_LENGTH).collect();
        tokens.push(truncated);
    }
    if tokens.is_empty() {
        return None;
    }
    let terms = tokens
        .into_iter()
        .map(|t| format!("\"{}\"*", t.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" AND ");
    Some(format!(
        "{{name sku barcode description active_ingredient generic_name manufacturer sanitary_registration}}:({terms})"
    ))
}

fn escape_like_literal(value: &str) -> String {
    let escaped = value
        .replace('!', "!!")
        .replace('%', "!%")
        .replace('_', "!_");
    format!("%{escaped}%")
}

fn has_pharmacy_product_profiles(conn: &Connection, tenant_id: &str) -> Result<bool, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT product_id FROM pharmacy_product_profiles WHERE tenant_id = ?1 LIMIT 1",
    )?;
    let found: Option<String> = stmt
        .query_row(params![tenant_id], |r| r.get(0))
        .optional()?;
    Ok(found.is_some())
}

fn find_exact_product_matches(
    conn: &Connection,
    tenant_id: &str,
    input: &ProductSearchInput,
) -> Result<Vec<String>, DbError> {
    let mut conds = vec![
        "products.tenant_id = ?1".to_string(),
        "products.catalog_type <> 'variant_parent'".to_string(),
    ];
    let mut bind_vals: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(input.q.clone()),
        SqlValue::Text(normalize_sanitary_registration(&input.q)),
        SqlValue::Integer(input.limit),
    ];
    let mut next_idx = 5usize;

    if let Some(ref cat) = input.category_id {
        conds.push(format!("products.category_id = ?{next_idx}"));
        bind_vals.push(SqlValue::Text(cat.clone()));
        next_idx += 1;
    }
    if let Some(ref prov) = input.provider_id {
        conds.push(format!("products.provider_id = ?{next_idx}"));
        bind_vals.push(SqlValue::Text(prov.clone()));
        next_idx += 1;
    }
    if let Some(active) = input.is_active {
        conds.push(format!("products.is_active = ?{next_idx}"));
        bind_vals.push(SqlValue::Integer(i64::from(active)));
        next_idx += 1;
    }
    if let Some(tracks) = input.tracks_stock {
        conds.push(format!("products.tracks_stock = ?{next_idx}"));
        bind_vals.push(SqlValue::Integer(i64::from(tracks)));
    }
    if input.pharmacy_only == Some(true) {
        conds.push(
            "EXISTS (
                SELECT 1 FROM pharmacy_product_profiles pharmacy_scope
                WHERE pharmacy_scope.product_id = products.id
                  AND pharmacy_scope.tenant_id = ?1
             )"
            .to_string(),
        );
    }

    let where_sql = conds.join(" AND ");
    let lane = |priority: u8, from: &str, code: &str| {
        format!(
            "SELECT productId, {priority} AS priority FROM (
                SELECT products.id AS productId FROM {from}
                WHERE {where_sql} AND {code}
                ORDER BY products.id LIMIT ?4
             )"
        )
    };
    let sql = format!(
        "{} UNION ALL {} UNION ALL {} UNION ALL {} ORDER BY priority, productId",
        lane(0, "products", "products.sku = ?2"),
        lane(1, "products", "products.barcode = ?2"),
        lane(
            2,
            "unit_x_product INNER JOIN products ON unit_x_product.product_id = products.id",
            "unit_x_product.barcode = ?2"
        ),
        lane(
            3,
            "pharmacy_product_profiles INNER JOIN products ON pharmacy_product_profiles.product_id = products.id",
            "pharmacy_product_profiles.tenant_id = ?1 AND pharmacy_product_profiles.sanitary_registration_normalized = ?3"
        ),
    );

    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind_vals), |r| {
            r.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for id in rows {
        if seen.insert(id.clone()) {
            out.push(id);
            if out.len() as i64 >= input.limit {
                break;
            }
        }
    }
    Ok(out)
}

fn find_fts_product_matches(
    conn: &Connection,
    tenant_id: &str,
    input: &ProductSearchInput,
) -> Result<Vec<String>, DbError> {
    let Some(text_query) = build_product_text_query(&input.q) else {
        return Ok(Vec::new());
    };
    let match_query = format!(
        "tenant_scope:\"{}\" AND {text_query}",
        product_search_tenant_scope(tenant_id)
    );

    let mut filter_preds = vec![
        "`products`.`tenant_id` = ?".to_string(),
        "`products`.`catalog_type` <> 'variant_parent'".to_string(),
    ];
    let mut filter_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref cat) = input.category_id {
        filter_preds.push("`products`.`category_id` = ?".to_string());
        filter_params.push(SqlValue::Text(cat.clone()));
    }
    if let Some(ref prov) = input.provider_id {
        filter_preds.push("`products`.`provider_id` = ?".to_string());
        filter_params.push(SqlValue::Text(prov.clone()));
    }
    if let Some(active) = input.is_active {
        filter_preds.push("`products`.`is_active` = ?".to_string());
        filter_params.push(SqlValue::Integer(i64::from(active)));
    }
    if let Some(tracks) = input.tracks_stock {
        filter_preds.push("`products`.`tracks_stock` = ?".to_string());
        filter_params.push(SqlValue::Integer(i64::from(tracks)));
    }
    if input.pharmacy_only == Some(true) {
        filter_preds.push(
            "EXISTS (SELECT 1 FROM `pharmacy_product_profiles` WHERE `pharmacy_product_profiles`.`product_id` = `products`.`id` AND `pharmacy_product_profiles`.`tenant_id` = ?)".to_string(),
        );
        filter_params.push(SqlValue::Text(tenant_id.to_string()));
    }

    let filters_sql = filter_preds.join(" AND ");
    let score_sql =
        "bm25(product_search_fts, 0.0, 0.0, 0.0, 10.0, 8.0, 8.0, 2.0, 9.0, 9.0, 4.0, 9.0)";
    let selection = format!(
        "SELECT products.id AS productId, products.name AS productName,
                product_search_fts.rowid AS ftsRowid, {score_sql} AS score
         FROM product_search_fts
         INNER JOIN products ON products.rowid = product_search_fts.rowid"
    );

    let probe_limit = SELECTIVE_MATCH_LIMIT + 1;
    let fast_sql = format!(
        "WITH scope_probe AS MATERIALIZED (
            SELECT rowid FROM product_search_fts WHERE product_search_fts MATCH ?
            LIMIT {probe_limit}
         ), candidates AS MATERIALIZED (
            {selection}
            WHERE `product_search_fts` MATCH ? AND {filters_sql}
              AND product_search_fts.rowid IN (
                  SELECT rowid FROM scope_probe
                  WHERE (SELECT count(*) FROM scope_probe) <= {SELECTIVE_MATCH_LIMIT}
              )
            UNION ALL
            {selection}
            WHERE product_search_fts MATCH (
                CASE WHEN (SELECT count(*) FROM scope_probe) > {SELECTIVE_MATCH_LIMIT}
                     THEN ? ELSE '{EMPTY_MATCH}' END
            ) AND {filters_sql}
            ORDER BY score ASC, productName COLLATE NOCASE ASC, productId ASC
            LIMIT ?
         )
         SELECT product_search_fts.product_id AS productId,
                CASE WHEN candidates.productId = product_search_fts.product_id
                      AND product_search_fts.tenant_id = ? THEN 1 ELSE 0 END AS identityValid
         FROM candidates
         LEFT JOIN product_search_fts ON product_search_fts.rowid = candidates.ftsRowid
         ORDER BY candidates.score ASC, candidates.productName COLLATE NOCASE ASC,
                  candidates.productId ASC"
    );

    let mut params_fast: Vec<SqlValue> = Vec::with_capacity(filter_params.len() * 2 + 5);
    params_fast.push(SqlValue::Text(match_query.clone()));
    params_fast.push(SqlValue::Text(text_query));
    params_fast.extend(filter_params.iter().cloned());
    params_fast.push(SqlValue::Text(match_query.clone()));
    params_fast.extend(filter_params.iter().cloned());
    params_fast.push(SqlValue::Integer(input.limit));
    params_fast.push(SqlValue::Text(tenant_id.to_string()));

    let mut stmt = conn.prepare_cached(&fast_sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(params_fast), |r| {
            Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if rows.iter().all(|(_, valid)| *valid == 1) {
        return Ok(rows.into_iter().filter_map(|(id, _)| id).collect());
    }

    // Fallback full guarded query if rowid alignment diverged.
    let guarded_sql = format!(
        "SELECT product_search_fts.product_id AS productId
         FROM product_search_fts
         INNER JOIN products ON products.rowid = product_search_fts.rowid
           AND products.id = product_search_fts.product_id
         WHERE `product_search_fts` MATCH ? AND {filters_sql} AND product_search_fts.tenant_id = ?
         ORDER BY {score_sql} ASC, products.name COLLATE NOCASE ASC, products.id ASC
         LIMIT ?"
    );
    let mut params_guarded: Vec<SqlValue> = Vec::with_capacity(filter_params.len() + 3);
    params_guarded.push(SqlValue::Text(match_query));
    params_guarded.extend(filter_params);
    params_guarded.push(SqlValue::Text(tenant_id.to_string()));
    params_guarded.push(SqlValue::Integer(input.limit));

    let mut stmt2 = conn.prepare_cached(&guarded_sql)?;
    let ids = stmt2
        .query_map(rusqlite::params_from_iter(params_guarded), |r| {
            r.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ids)
}

fn find_literal_matches(
    conn: &Connection,
    tenant_id: &str,
    input: &ProductSearchInput,
    pharmacy_lane: bool,
) -> Result<Vec<String>, DbError> {
    let pattern = escape_like_literal(&input.q);
    let mut conds = vec![
        "products.tenant_id = ?".to_string(),
        "products.catalog_type <> 'variant_parent'".to_string(),
    ];
    let mut values: Vec<SqlValue> = Vec::new();
    let needs_join = pharmacy_lane || input.pharmacy_only == Some(true);
    if needs_join {
        values.push(SqlValue::Text(tenant_id.to_string()));
    }
    values.push(SqlValue::Text(tenant_id.to_string()));

    if let Some(ref cat) = input.category_id {
        conds.push("products.category_id = ?".to_string());
        values.push(SqlValue::Text(cat.clone()));
    }
    if let Some(ref prov) = input.provider_id {
        conds.push("products.provider_id = ?".to_string());
        values.push(SqlValue::Text(prov.clone()));
    }
    if let Some(active) = input.is_active {
        conds.push("products.is_active = ?".to_string());
        values.push(SqlValue::Integer(i64::from(active)));
    }
    if let Some(tracks) = input.tracks_stock {
        conds.push("products.tracks_stock = ?".to_string());
        values.push(SqlValue::Integer(i64::from(tracks)));
    }

    if pharmacy_lane {
        conds.push(
            "(pharmacy_product_profiles.active_ingredient LIKE ? ESCAPE '!'
              OR pharmacy_product_profiles.generic_name LIKE ? ESCAPE '!'
              OR pharmacy_product_profiles.sanitary_registration LIKE ? ESCAPE '!'
              OR pharmacy_product_profiles.manufacturer LIKE ? ESCAPE '!')"
                .to_string(),
        );
        for _ in 0..4 {
            values.push(SqlValue::Text(pattern.clone()));
        }
    } else {
        conds.push(
            "(products.name LIKE ? ESCAPE '!'
              OR products.sku LIKE ? ESCAPE '!'
              OR products.barcode LIKE ? ESCAPE '!')"
                .to_string(),
        );
        for _ in 0..3 {
            values.push(SqlValue::Text(pattern.clone()));
        }
    }
    values.push(SqlValue::Integer(input.limit));

    let join_sql = if needs_join {
        "INNER JOIN pharmacy_product_profiles
           ON pharmacy_product_profiles.product_id = products.id
          AND pharmacy_product_profiles.tenant_id = ?"
    } else {
        ""
    };
    let sql = format!(
        "SELECT products.id FROM products {join_sql} WHERE {} LIMIT ?",
        conds.join(" AND ")
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let ids = stmt
        .query_map(rusqlite::params_from_iter(values), |r| {
            r.get::<_, String>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(ids)
}

fn hydrate_products(
    conn: &Connection,
    tenant_id: &str,
    product_ids: &[String],
    input: &ProductSearchInput,
) -> Result<Vec<SearchProductItem>, DbError> {
    if product_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids_json = serde_json::to_string(product_ids).unwrap_or_else(|_| "[]".to_string());

    let mut conds = vec![
        "products.tenant_id = ?".to_string(),
        "products.catalog_type <> 'variant_parent'".to_string(),
        "products.id = search_ids.id".to_string(),
    ];
    let mut values: Vec<SqlValue> = vec![
        SqlValue::Text(ids_json),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
    ];
    if let Some(ref cat) = input.category_id {
        conds.push("products.category_id = ?".to_string());
        values.push(SqlValue::Text(cat.clone()));
    }
    if let Some(ref prov) = input.provider_id {
        conds.push("products.provider_id = ?".to_string());
        values.push(SqlValue::Text(prov.clone()));
    }
    if let Some(active) = input.is_active {
        conds.push("products.is_active = ?".to_string());
        values.push(SqlValue::Integer(i64::from(active)));
    }
    if let Some(tracks) = input.tracks_stock {
        conds.push("products.tracks_stock = ?".to_string());
        values.push(SqlValue::Integer(i64::from(tracks)));
    }
    if input.pharmacy_only == Some(true) {
        conds.push("pharmacy_product_profiles.product_id IS NOT NULL".to_string());
    }

    let sql = format!(
        "SELECT {PRODUCT_SELECT_COLS}
         FROM (SELECT DISTINCT value AS id FROM json_each(?)) AS search_ids
         CROSS JOIN products
         LEFT JOIN categories ON products.category_id = categories.id
         LEFT JOIN locations ON products.location_id = locations.id
         LEFT JOIN providers ON products.provider_id = providers.id
         LEFT JOIN vat_rates ON products.vat_rate_id = vat_rates.id
         LEFT JOIN pharmacy_product_profiles
           ON pharmacy_product_profiles.product_id = products.id
          AND pharmacy_product_profiles.tenant_id = ?
         WHERE {}",
        conds.join(" AND ")
    );

    let mut stmt = conn.prepare_cached(&sql)?;
    let mut by_id: HashMap<String, SearchProductItem> = HashMap::new();
    let rows = stmt.query_map(rusqlite::params_from_iter(values), |r| {
        let base = map_product_base_row(r)?;
        let price = base.price;
        Ok(SearchProductItem {
            base,
            site_stock: None,
            other_sites: None,
            unit_assignments: Vec::new(),
            base_unit_id: None,
            base_unit_name: None,
            base_unit_abbreviation: None,
            base_unit_price: price,
            next_lot: None,
        })
    })?;
    for row in rows {
        let item = row?;
        by_id.insert(item.base.id.clone(), item);
    }

    let mut ordered = Vec::with_capacity(product_ids.len());
    for id in product_ids {
        if let Some(item) = by_id.remove(id) {
            ordered.push(item);
        }
    }
    Ok(ordered)
}

fn load_unit_assignments(
    conn: &Connection,
    product_ids: &[String],
) -> Result<HashMap<String, Vec<UnitAssignmentDto>>, DbError> {
    let mut map: HashMap<String, Vec<UnitAssignmentDto>> = HashMap::new();
    if product_ids.is_empty() {
        return Ok(map);
    }
    let ids_json = serde_json::to_string(product_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT
            uxp.id, uxp.product_id, uxp.unit_id,
            u.name, u.abbreviation, u.dimension, u.reference_factor, u.is_active,
            uxp.equivalence, uxp.price, uxp.price2, uxp.price3, uxp.is_base,
            uxp.barcode, uxp.created_at, uxp.updated_at
         FROM unit_x_product uxp
         INNER JOIN units u ON uxp.unit_id = u.id
         WHERE uxp.product_id IN (SELECT value FROM json_each(?1))",
    )?;
    let rows = stmt.query_map(params![ids_json], |r| {
        let unit_active: Option<i64> = r.get(7)?;
        Ok(UnitAssignmentDto {
            id: r.get(0)?,
            product_id: r.get(1)?,
            unit_id: r.get(2)?,
            unit_name: r.get(3)?,
            unit_abbreviation: r.get(4)?,
            unit_dimension: r.get(5)?,
            unit_reference_factor: r.get(6)?,
            unit_is_active: unit_active.map(|v| v != 0),
            equivalence: r.get(8)?,
            price: r.get(9)?,
            price2: r.get(10)?,
            price3: r.get(11)?,
            is_base: r.get::<_, i64>(12)? != 0,
            barcode: r.get(13)?,
            created_at: r.get(14)?,
            updated_at: r.get(15)?,
        })
    })?;
    for row in rows {
        let rec = row?;
        map.entry(rec.product_id.clone()).or_default().push(rec);
    }
    Ok(map)
}

fn load_site_balances(
    conn: &Connection,
    tenant_id: &str,
    product_ids: &[String],
) -> Result<HashMap<String, Vec<(SiteStockDto, bool)>>, DbError> {
    let mut map: HashMap<String, Vec<(SiteStockDto, bool)>> = HashMap::new();
    if product_ids.is_empty() {
        return Ok(map);
    }
    let ids_json = serde_json::to_string(product_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT ib.product_id, ib.site_id, s.name, COALESCE(s.is_active, 1), ib.on_hand
         FROM inventory_balances ib
         INNER JOIN sites s ON s.id = ib.site_id AND s.tenant_id = ?1
         WHERE ib.tenant_id = ?1
           AND ib.site_id IN (SELECT id FROM sites WHERE tenant_id = ?1)
           AND ib.product_id IN (SELECT value FROM json_each(?2))",
    )?;
    let mut rows: Vec<(String, SiteStockDto, bool)> = stmt
        .query_map(params![tenant_id, ids_json], |r| {
            Ok((
                r.get::<_, String>(0)?,
                SiteStockDto {
                    site_id: r.get(1)?,
                    site_name: r.get(2)?,
                    on_hand: r.get(4)?,
                },
                r.get::<_, i64>(3)? != 0,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.sort_by(|a, b| {
        a.1.site_name
            .to_lowercase()
            .cmp(&b.1.site_name.to_lowercase())
    });
    for (product_id, dto, active) in rows {
        map.entry(product_id).or_default().push((dto, active));
    }
    Ok(map)
}

fn resolve_near_expiry_days(conn: &Connection, tenant_id: &str) -> i64 {
    let raw: Option<String> = conn
        .prepare_cached("SELECT settings FROM tenants WHERE id = ?1 LIMIT 1")
        .ok()
        .and_then(|mut s| {
            s.query_row(params![tenant_id], |r| r.get(0))
                .optional()
                .ok()
        })
        .flatten();
    let Some(raw) = raw else {
        return 30;
    };
    let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(&raw) else {
        return 30;
    };
    let Some(tiers) = obj
        .get("discount")
        .and_then(|d| d.get("expiryTiers"))
        .and_then(Value::as_array)
    else {
        return 30;
    };
    tiers
        .iter()
        .filter_map(|t| t.get("maxDays").and_then(Value::as_i64))
        .max()
        .unwrap_or(0)
}

fn days_until_lot_expiry(
    expires_at: Option<&str>,
    now_utc: DateTime<Utc>,
    business_date: NaiveDate,
) -> Option<i64> {
    let exp = expires_at?;
    if exp.len() == 10
        && let Ok(date) = NaiveDate::parse_from_str(exp, "%Y-%m-%d")
    {
        let diff = (date - business_date).num_days();
        return if diff < 0 { None } else { Some(diff) };
    }
    let dt = DateTime::parse_from_rfc3339(exp).ok()?.with_timezone(&Utc);
    let diff_ms = (dt - now_utc).num_milliseconds();
    if diff_ms <= 0 {
        return None;
    }
    Some((diff_ms + 86_399_999) / 86_400_000)
}

fn is_lot_expired(
    expires_at: Option<&str>,
    now_utc: DateTime<Utc>,
    business_date: NaiveDate,
) -> bool {
    let Some(exp) = expires_at else {
        return false;
    };
    if exp.len() == 10 {
        return match NaiveDate::parse_from_str(exp, "%Y-%m-%d") {
            Ok(date) => date < business_date,
            Err(_) => true,
        };
    }
    match DateTime::parse_from_rfc3339(exp) {
        Ok(dt) => dt.with_timezone(&Utc) <= now_utc,
        Err(_) => true,
    }
}

fn resolve_next_lot_hints(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_ids: &[String],
) -> Result<HashMap<String, NextLotHintDto>, DbError> {
    let mut hints = HashMap::new();
    if product_ids.is_empty() {
        return Ok(hints);
    }
    let now_utc = Utc::now();
    // A broken tenant time zone drops the hint, it never fails the search that carries it.
    let Some(tz) = resolve_tenant_locale(conn, tenant_id)
        .ok()
        .and_then(|locale| parse_supported_timezone(&locale.timezone))
    else {
        return Ok(hints);
    };
    let business_date = now_utc.with_timezone(&tz).date_naive();
    let near_expiry_days = resolve_near_expiry_days(conn, tenant_id);
    let ids_json = serde_json::to_string(product_ids).unwrap_or_else(|_| "[]".to_string());

    let mut stmt = conn.prepare_cached(
        "SELECT product_id, lot_number, expires_at, received_at, id
         FROM inventory_lots
         WHERE tenant_id = ?1
           AND site_id = ?2
           AND product_id IN (SELECT value FROM json_each(?3))
           AND status = 'active'
           AND on_hand > 0",
    )?;
    let mut lots: Vec<(String, String, Option<String>, String, String)> = stmt
        .query_map(params![tenant_id, site_id, ids_json], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    lots.retain(|(_, _, exp, _, _)| !is_lot_expired(exp.as_deref(), now_utc, business_date));
    // FEFO ordering: dated lots first (earliest expiry), non-expiring last, tie-break by received_at then id.
    lots.sort_by(|a, b| match (&a.2, &b.2) {
        (Some(ea), Some(eb)) => ea.cmp(eb).then(a.3.cmp(&b.3)).then(a.4.cmp(&b.4)),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.3.cmp(&b.3).then(a.4.cmp(&b.4)),
    });

    for (product_id, lot_number, expires_at, _, _) in lots {
        if hints.contains_key(&product_id) {
            continue;
        }
        let days = days_until_lot_expiry(expires_at.as_deref(), now_utc, business_date);
        let near_expiry = days.is_some_and(|d| d <= near_expiry_days);
        hints.insert(
            product_id,
            NextLotHintDto {
                lot_number,
                expires_at,
                days_to_expiry: days,
                near_expiry,
            },
        );
    }
    let _ = now_iso_utc();
    Ok(hints)
}

/// Full `products.search` execution mirroring `trpc/routers/products/queries.ts`.
pub fn search_products(
    conn: &Connection,
    tenant_id: &str,
    user_role: Option<&str>,
    input: &ProductSearchInput,
) -> Result<Vec<SearchProductItem>, DbError> {
    let exact_ids = find_exact_product_matches(conn, tenant_id, input)?;
    let candidate_ids = if !exact_ids.is_empty() {
        exact_ids
    } else {
        let fts_ids = find_fts_product_matches(conn, tenant_id, input)?;
        if !fts_ids.is_empty() {
            fts_ids
        } else {
            let pharmacy_only = input.pharmacy_only == Some(true);
            let preferred = find_literal_matches(conn, tenant_id, input, pharmacy_only)?;
            if !preferred.is_empty() {
                preferred
            } else if pharmacy_only {
                find_literal_matches(conn, tenant_id, input, false)?
            } else if has_pharmacy_product_profiles(conn, tenant_id)? {
                find_literal_matches(conn, tenant_id, input, true)?
            } else {
                Vec::new()
            }
        }
    };

    let mut items = hydrate_products(conn, tenant_id, &candidate_ids, input)?;
    if items.is_empty() {
        return Ok(items);
    }

    let hydrated_ids: Vec<String> = items.iter().map(|i| i.base.id.clone()).collect();
    let mut assignments_map = load_unit_assignments(conn, &hydrated_ids)?;

    let sales_role = is_sales_role(user_role);

    let next_lots = if input.include_next_lot
        && sales_role
        && let Some(ref site_id) = input.site_id
    {
        let lot_ids: Vec<String> = items
            .iter()
            .filter(|i| i.base.tracks_lots)
            .map(|i| i.base.id.clone())
            .collect();
        resolve_next_lot_hints(conn, tenant_id, site_id, &lot_ids)?
    } else {
        HashMap::new()
    };

    if let Some(ref site_id) = input.site_id {
        let balances_map = load_site_balances(conn, tenant_id, &hydrated_ids)?;
        for item in &mut items {
            let balances = balances_map
                .get(&item.base.id)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let on_hand = balances
                .iter()
                .find(|(b, _)| b.site_id == *site_id)
                .map_or(0.0, |(b, _)| b.on_hand);
            item.site_stock = Some(on_hand);
            if sales_role {
                let mut others: Vec<SiteStockDto> = balances
                    .iter()
                    .filter(|(b, active)| *active && b.site_id != *site_id && b.on_hand > 0.0)
                    .map(|(b, _)| b.clone())
                    .collect();
                others.sort_by(|a, b| {
                    b.on_hand
                        .partial_cmp(&a.on_hand)
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                item.other_sites = Some(others);
            } else {
                item.other_sites = None;
            }
        }
    }

    for item in &mut items {
        let assignments = assignments_map.remove(&item.base.id).unwrap_or_default();
        let base_unit = assignments
            .iter()
            .find(|a| a.is_base)
            .or_else(|| assignments.first());
        item.base_unit_id = base_unit.map(|u| u.unit_id.clone());
        item.base_unit_name = base_unit.and_then(|u| u.unit_name.clone());
        item.base_unit_abbreviation = base_unit.and_then(|u| u.unit_abbreviation.clone());
        item.base_unit_price = base_unit.map_or(item.base.price, |u| u.price);
        item.unit_assignments = assignments;
        item.next_lot = next_lots.get(&item.base.id).cloned();
        item.base.mask_cost_if_needed(user_role);
    }

    Ok(items)
}

#[derive(Debug, Clone)]
pub struct ProductListInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub category_id: Option<String>,
    pub is_active: Option<bool>,
    pub include_variant_parents: bool,
    pub pharmacy_only: Option<bool>,
    pub site_id: Option<String>,
    pub low_stock: Option<bool>,
    pub max_margin_percent: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductListItem {
    #[serde(flatten)]
    pub base: ProductBaseRow,
    pub site_stock: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductListResult {
    pub items: Vec<ProductListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

pub fn list_products(
    conn: &Connection,
    tenant_id: &str,
    user_role: Option<&str>,
    input: &ProductListInput,
) -> Result<ProductListResult, DbError> {
    let searches_pharmacy = input.search.as_deref().is_some_and(|s| !s.is_empty())
        && has_pharmacy_product_profiles(conn, tenant_id)?;

    let mut conds = vec!["products.tenant_id = ?".to_string()];
    let mut filter_vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if !input.include_variant_parents {
        conds.push("products.catalog_type <> 'variant_parent'".to_string());
    }
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = escape_like_literal(s);
        if searches_pharmacy {
            conds.push(
                "(products.name LIKE ? ESCAPE '!'
                  OR products.sku LIKE ? ESCAPE '!'
                  OR pharmacy_product_profiles.active_ingredient LIKE ? ESCAPE '!'
                  OR pharmacy_product_profiles.generic_name LIKE ? ESCAPE '!'
                  OR pharmacy_product_profiles.sanitary_registration LIKE ? ESCAPE '!'
                  OR pharmacy_product_profiles.manufacturer LIKE ? ESCAPE '!')"
                    .to_string(),
            );
            for _ in 0..6 {
                filter_vals.push(SqlValue::Text(pat.clone()));
            }
        } else {
            conds.push(
                "(products.name LIKE ? ESCAPE '!' OR products.sku LIKE ? ESCAPE '!')".to_string(),
            );
            filter_vals.push(SqlValue::Text(pat.clone()));
            filter_vals.push(SqlValue::Text(pat));
        }
    }
    if let Some(ref cat) = input.category_id {
        conds.push("products.category_id = ?".to_string());
        filter_vals.push(SqlValue::Text(cat.clone()));
    }
    if let Some(active) = input.is_active {
        conds.push("products.is_active = ?".to_string());
        filter_vals.push(SqlValue::Integer(i64::from(active)));
    }
    if input.pharmacy_only == Some(true) {
        conds.push("pharmacy_product_profiles.product_id IS NOT NULL".to_string());
    }
    if input.low_stock == Some(true) {
        conds.push("products.tracks_stock = 1".to_string());
        conds.push(
            "COALESCE((
                SELECT product_stock_totals.total FROM product_stock_totals
                WHERE product_stock_totals.product_id = products.id
                  AND product_stock_totals.tenant_id = products.tenant_id
            ), 0) <= products.min_stock"
                .to_string(),
        );
    }
    if let Some(max_margin) = input.max_margin_percent
        && can_view_product_cost(user_role)
    {
        conds.push(
            "products.price > 0 AND (products.price - products.cost) * 100.0 / products.price < ?"
                .to_string(),
        );
        filter_vals.push(SqlValue::Real(max_margin));
    }

    let where_sql = conds.join(" AND ");
    let counts_through_pharmacy = input.pharmacy_only == Some(true) || searches_pharmacy;
    let total_items: i64 = if counts_through_pharmacy {
        let mut count_vals = vec![SqlValue::Text(tenant_id.to_string())];
        count_vals.extend(filter_vals.iter().cloned());
        let count_sql = format!(
            "SELECT COUNT(*) FROM products
             LEFT JOIN pharmacy_product_profiles
               ON pharmacy_product_profiles.product_id = products.id
              AND pharmacy_product_profiles.tenant_id = ?
             WHERE {where_sql}"
        );
        let mut count_stmt = conn.prepare_cached(&count_sql)?;
        count_stmt.query_row(rusqlite::params_from_iter(count_vals), |r| r.get(0))?
    } else {
        let count_sql = format!("SELECT COUNT(*) FROM products WHERE {where_sql}");
        let mut count_stmt = conn.prepare_cached(&count_sql)?;
        count_stmt.query_row(
            rusqlite::params_from_iter(filter_vals.iter().cloned()),
            |r| r.get(0),
        )?
    };

    let (site_stock_expr, mut query_vals): (&str, Vec<SqlValue>) =
        if let Some(ref sid) = input.site_id {
            (
                "COALESCE((
                SELECT inventory_balances.on_hand FROM inventory_balances
                WHERE inventory_balances.tenant_id = ?
                  AND inventory_balances.site_id = ?
                  AND inventory_balances.product_id = products.id
            ), 0)",
                vec![
                    SqlValue::Text(tenant_id.to_string()),
                    SqlValue::Text(sid.clone()),
                ],
            )
        } else {
            ("NULL", Vec::new())
        };
    query_vals.push(SqlValue::Text(tenant_id.to_string()));
    query_vals.extend(filter_vals);
    query_vals.push(SqlValue::Integer(input.per_page));
    query_vals.push(SqlValue::Integer((input.page - 1) * input.per_page));

    let list_sql = format!(
        "SELECT {PRODUCT_SELECT_COLS}, {site_stock_expr} AS site_stock
         FROM products
         LEFT JOIN categories ON products.category_id = categories.id
         LEFT JOIN locations ON products.location_id = locations.id
         LEFT JOIN providers ON products.provider_id = providers.id
         LEFT JOIN vat_rates ON products.vat_rate_id = vat_rates.id
         LEFT JOIN pharmacy_product_profiles
           ON pharmacy_product_profiles.product_id = products.id
          AND pharmacy_product_profiles.tenant_id = ?
         WHERE {where_sql}
         ORDER BY products.rowid
         LIMIT ? OFFSET ?"
    );
    let mut stmt = conn.prepare_cached(&list_sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(query_vals), |r| {
            let mut base = map_product_base_row(r)?;
            base.mask_cost_if_needed(user_role);
            let site_stock: Option<f64> = r.get(66)?;
            Ok(ProductListItem { base, site_stock })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ProductListResult {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderAssignmentDto {
    pub id: String,
    pub product_id: String,
    pub provider_id: String,
    pub provider_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaxComponentDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_id: Option<String>,
    pub component_key: String,
    pub vat_rate_id: Option<String>,
    pub tax_kind: String,
    pub tax_rate: f64,
    pub position: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductDetail {
    #[serde(flatten)]
    pub base: ProductBaseRow,
    pub unit_assignments: Vec<UnitAssignmentDto>,
    pub provider_assignments: Vec<ProviderAssignmentDto>,
    pub tax_components: Vec<TaxComponentDto>,
    pub pharmacy_profile_locks: Vec<String>,
    pub site_stock: Option<f64>,
}

fn load_single_product_base(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
) -> Result<Option<ProductBaseRow>, DbError> {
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
         WHERE products.id = ?2 AND products.tenant_id = ?1
         LIMIT 1"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    Ok(stmt
        .query_row(params![tenant_id, product_id], map_product_base_row)
        .optional()?)
}

fn load_site_stock_for_one(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    product_id: &str,
) -> Result<Option<f64>, DbError> {
    let Some(sid) = site_id else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT on_hand FROM inventory_balances
         WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3
         LIMIT 1",
    )?;
    let on_hand: Option<f64> = stmt
        .query_row(params![tenant_id, sid, product_id], |r| r.get(0))
        .optional()?;
    Ok(Some(on_hand.unwrap_or(0.0)))
}

fn resolve_pharmacy_profile_locks(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    current_stock: f64,
    sanitary_registration: Option<&str>,
) -> Result<Vec<String>, DbError> {
    let mut reasons = Vec::new();
    if !current_stock.is_finite() || current_stock.abs() > 1e-9 {
        reasons.push("stock".to_string());
    }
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
    if has_open_draft.is_some() {
        reasons.push("open_draft".to_string());
    }
    let has_lot_history: Option<String> = conn
        .query_row(
            "SELECT id FROM inventory_lots
             WHERE tenant_id = ?1 AND product_id = ?2
             LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    if has_lot_history.is_some() {
        reasons.push("lot_history".to_string());
    }
    let has_evidence: Option<String> = conn
        .query_row(
            "SELECT id FROM pharmacy_prescription_evidence
             WHERE tenant_id = ?1 AND product_id = ?2
             LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    if has_evidence.is_some() {
        reasons.push("evidence_history".to_string());
    }

    let norm_reg = sanitary_registration
        .filter(|s| !s.trim().is_empty())
        .map(normalize_sanitary_registration);
    let scopes: Vec<String> = if let Some(ref reg) = norm_reg {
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
    if scopes.iter().any(|s| s == "product") {
        reasons.push("active_product_recall".to_string());
    }
    if scopes.iter().any(|s| s == "sanitary_registration") {
        reasons.push("active_registration_recall".to_string());
    }
    Ok(reasons)
}

pub fn get_product_by_id(
    conn: &Connection,
    tenant_id: &str,
    user_role: Option<&str>,
    product_id: &str,
    site_id: Option<&str>,
) -> Result<Option<ProductDetail>, DbError> {
    let Some(mut base) = load_single_product_base(conn, tenant_id, product_id)? else {
        return Ok(None);
    };

    let unit_assignments = load_unit_assignments(conn, &[product_id.to_string()])?
        .remove(product_id)
        .unwrap_or_default();

    let mut prov_stmt = conn.prepare_cached(
        "SELECT pxp.id, pxp.product_id, pxp.provider_id, p.name, pxp.created_at, pxp.updated_at
         FROM product_x_provider pxp
         INNER JOIN providers p ON pxp.provider_id = p.id
         WHERE pxp.product_id = ?1",
    )?;
    let provider_assignments = prov_stmt
        .query_map(params![product_id], |r| {
            Ok(ProviderAssignmentDto {
                id: r.get(0)?,
                product_id: r.get(1)?,
                provider_id: r.get(2)?,
                provider_name: r.get(3)?,
                created_at: r.get(4)?,
                updated_at: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut tax_stmt = conn.prepare_cached(
        "SELECT product_id, component_key, vat_rate_id, tax_kind, tax_rate, position
         FROM product_tax_components
         WHERE tenant_id = ?1 AND product_id = ?2
         ORDER BY position ASC",
    )?;
    let mut tax_components = tax_stmt
        .query_map(params![tenant_id, product_id], |r| {
            Ok(TaxComponentDto {
                product_id: Some(r.get(0)?),
                component_key: r.get(1)?,
                vat_rate_id: r.get(2)?,
                tax_kind: r.get(3)?,
                tax_rate: r.get(4)?,
                position: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if tax_components.is_empty() {
        let component_key = match &base.vat_rate_id {
            Some(vid) => format!("vat:{vid}"),
            None => format!("legacy:{}:{:.6}", base.tax_kind, base.tax_rate),
        };
        tax_components.push(TaxComponentDto {
            product_id: None,
            component_key,
            vat_rate_id: base.vat_rate_id.clone(),
            tax_kind: base.tax_kind.clone(),
            tax_rate: base.tax_rate,
            position: 0,
        });
    }

    let pharmacy_profile_locks = if let Some(ref pharm) = base.pharmacy {
        resolve_pharmacy_profile_locks(
            conn,
            tenant_id,
            product_id,
            base.stock,
            pharm.sanitary_registration.as_deref(),
        )?
    } else {
        Vec::new()
    };

    let site_stock = load_site_stock_for_one(conn, tenant_id, site_id, product_id)?;
    base.mask_cost_if_needed(user_role);

    Ok(Some(ProductDetail {
        base,
        unit_assignments,
        provider_assignments,
        tax_components,
        pharmacy_profile_locks,
        site_stock,
    }))
}

// =============================================================================
// GS1 barcode parser & lookupByBarcode
// =============================================================================

#[derive(Debug, Clone)]
pub struct Gs1PrefixConfig {
    pub weight: Vec<String>,
    pub price: Vec<String>,
}

impl Default for Gs1PrefixConfig {
    fn default() -> Self {
        Self {
            weight: ["20", "22", "24", "26", "28"]
                .into_iter()
                .map(String::from)
                .collect(),
            price: ["21", "23", "25", "27", "29"]
                .into_iter()
                .map(String::from)
                .collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SiteGs1ParseOptions {
    pub gs1_scheme: String,
    pub gs1_prefixes: Option<Gs1PrefixConfig>,
    pub gs1_price_divisor: f64,
}

impl Default for SiteGs1ParseOptions {
    fn default() -> Self {
        Self {
            gs1_scheme: "generic".to_string(),
            gs1_prefixes: None,
            gs1_price_divisor: 100.0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedScan {
    pub kind: String,
    pub code: String,
    pub lookup_code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weight_kg: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_major: Option<f64>,
    pub checksum_valid: bool,
}

fn validate_ean13_checksum(code: &str) -> bool {
    let bytes = code.as_bytes();
    if bytes.len() != 13 || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let mut sum: u32 = 0;
    for (i, &b) in bytes[..12].iter().enumerate() {
        let d = u32::from(b - b'0');
        sum += if i % 2 == 0 { d } else { d * 3 };
    }
    let check = (10 - (sum % 10)) % 10;
    check == u32::from(bytes[12] - b'0')
}

fn validate_ean8_checksum(code: &str) -> bool {
    let bytes = code.as_bytes();
    if bytes.len() != 8 || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let mut sum: u32 = 0;
    for (i, &b) in bytes[..7].iter().enumerate() {
        let d = u32::from(b - b'0');
        sum += if i % 2 == 0 { d * 3 } else { d };
    }
    let check = (10 - (sum % 10)) % 10;
    check == u32::from(bytes[7] - b'0')
}

fn validate_upca_checksum(code: &str) -> bool {
    let bytes = code.as_bytes();
    if bytes.len() != 12 || !bytes.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let mut sum: u32 = 0;
    for (i, &b) in bytes[..11].iter().enumerate() {
        let d = u32::from(b - b'0');
        sum += if i % 2 == 0 { d * 3 } else { d };
    }
    let check = (10 - (sum % 10)) % 10;
    check == u32::from(bytes[11] - b'0')
}

pub fn parse_scan(raw_code: &str, options: Option<&SiteGs1ParseOptions>) -> ParsedScan {
    let code = raw_code.trim().to_string();
    let scheme = options.map(|o| o.gs1_scheme.as_str()).unwrap_or("generic");

    if code.is_empty() || !code.bytes().all(|b| b.is_ascii_digit()) {
        return ParsedScan {
            kind: "unknown".to_string(),
            code: code.clone(),
            lookup_code: code,
            weight_kg: None,
            price_major: None,
            checksum_valid: false,
        };
    }

    match code.len() {
        8 => {
            let ok = validate_ean8_checksum(&code);
            ParsedScan {
                kind: if ok { "ean8" } else { "unknown" }.to_string(),
                code: code.clone(),
                lookup_code: code,
                weight_kg: None,
                price_major: None,
                checksum_valid: ok,
            }
        }
        12 => {
            let ok = validate_upca_checksum(&code);
            ParsedScan {
                kind: if ok { "upc-a" } else { "unknown" }.to_string(),
                code: code.clone(),
                lookup_code: code,
                weight_kg: None,
                price_major: None,
                checksum_valid: ok,
            }
        }
        13 => {
            let ean13_ok = validate_ean13_checksum(&code);
            if code.starts_with('2') && matches!(scheme, "generic" | "co" | "mx" | "cl") {
                let default_cfg = Gs1PrefixConfig::default();
                let cfg = options
                    .and_then(|o| o.gs1_prefixes.as_ref())
                    .unwrap_or(&default_cfg);
                let prefix = &code[0..2];
                let is_weight = cfg.weight.iter().any(|p| p == prefix);
                let is_price = cfg.price.iter().any(|p| p == prefix);
                if is_weight != is_price
                    && let Ok(payload) = code[7..12].parse::<f64>()
                {
                    let sku = code[2..7].to_string();
                    if is_weight {
                        let weight_kg = ((payload / 1000.0) * 1000.0).round() / 1000.0;
                        return ParsedScan {
                            kind: "gs1-weight".to_string(),
                            code,
                            lookup_code: sku,
                            weight_kg: Some(weight_kg),
                            price_major: None,
                            checksum_valid: ean13_ok,
                        };
                    }
                    let divisor = options.map(|o| o.gs1_price_divisor).unwrap_or(100.0);
                    let price_major = ((payload / divisor) * 100.0).round() / 100.0;
                    return ParsedScan {
                        kind: "gs1-price".to_string(),
                        code,
                        lookup_code: sku,
                        weight_kg: None,
                        price_major: Some(price_major),
                        checksum_valid: ean13_ok,
                    };
                }
            }
            ParsedScan {
                kind: if ean13_ok { "ean13" } else { "unknown" }.to_string(),
                code: code.clone(),
                lookup_code: code,
                weight_kg: None,
                price_major: None,
                checksum_valid: ean13_ok,
            }
        }
        _ => ParsedScan {
            kind: "unknown".to_string(),
            code: code.clone(),
            lookup_code: code,
            weight_kg: None,
            price_major: None,
            checksum_valid: false,
        },
    }
}

fn parse_valid_gs1_prefix_config(val: &Value) -> Option<Gs1PrefixConfig> {
    let obj = val.as_object()?;
    if obj.len() != 2 || !obj.contains_key("weight") || !obj.contains_key("price") {
        return None;
    }
    let valid_prefixes = ["20", "21", "22", "23", "24", "25", "26", "27", "28", "29"];
    let mut seen = HashSet::new();
    let parse_arr = |key: &str, seen: &mut HashSet<String>| -> Option<Vec<String>> {
        let arr = obj.get(key)?.as_array()?;
        if arr.len() > 10 {
            return None;
        }
        let mut out = Vec::with_capacity(arr.len());
        for v in arr {
            let s = v.as_str()?;
            if !valid_prefixes.contains(&s) || !seen.insert(s.to_string()) {
                return None;
            }
            out.push(s.to_string());
        }
        Some(out)
    };
    let weight = parse_arr("weight", &mut seen)?;
    let price = parse_arr("price", &mut seen)?;
    if seen.is_empty() {
        return None;
    }
    Some(Gs1PrefixConfig { weight, price })
}

fn resolve_site_gs1_parse_options(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
) -> Result<SiteGs1ParseOptions, DbError> {
    let Some(sid) = site_id else {
        return Ok(SiteGs1ParseOptions {
            gs1_scheme: "none".to_string(),
            gs1_prefixes: None,
            gs1_price_divisor: 100.0,
        });
    };
    let config_raw: Option<String> = conn
        .query_row(
            "SELECT config_json FROM site_peripherals
             WHERE tenant_id = ?1 AND site_id = ?2
               AND kind = 'scanner' AND driver = 'wedge' AND is_active = 1
             LIMIT 1",
            params![tenant_id, sid],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(raw) = config_raw else {
        return Ok(SiteGs1ParseOptions::default());
    };
    let Ok(val) = serde_json::from_str::<Value>(&raw) else {
        return Ok(SiteGs1ParseOptions {
            gs1_scheme: "none".to_string(),
            gs1_prefixes: None,
            gs1_price_divisor: 100.0,
        });
    };
    let Some(obj) = val.as_object() else {
        return Ok(SiteGs1ParseOptions {
            gs1_scheme: "none".to_string(),
            gs1_prefixes: None,
            gs1_price_divisor: 100.0,
        });
    };
    let gs1_scheme = match obj.get("gs1Scheme") {
        None => "generic".to_string(),
        Some(Value::String(s)) if matches!(s.as_str(), "none" | "generic" | "co" | "mx" | "cl") => {
            s.clone()
        }
        _ => {
            return Ok(SiteGs1ParseOptions {
                gs1_scheme: "none".to_string(),
                gs1_prefixes: None,
                gs1_price_divisor: 100.0,
            });
        }
    };
    let gs1_prefixes = match obj.get("gs1Prefixes") {
        None | Some(Value::Null) => None,
        Some(v) => match parse_valid_gs1_prefix_config(v) {
            Some(cfg) => Some(cfg),
            None => {
                return Ok(SiteGs1ParseOptions {
                    gs1_scheme: "none".to_string(),
                    gs1_prefixes: None,
                    gs1_price_divisor: 100.0,
                });
            }
        },
    };
    let gs1_price_divisor = match obj.get("gs1PriceDivisor") {
        None => 100.0,
        Some(v) => match v.as_f64() {
            Some(1.0) => 1.0,
            Some(100.0) => 100.0,
            _ => {
                return Ok(SiteGs1ParseOptions {
                    gs1_scheme: "none".to_string(),
                    gs1_prefixes: None,
                    gs1_price_divisor: 100.0,
                });
            }
        },
    };
    Ok(SiteGs1ParseOptions {
        gs1_scheme,
        gs1_prefixes,
        gs1_price_divisor,
    })
}

fn round_quantity_12(val: f64) -> f64 {
    let factor = 1e12_f64;
    (val * factor).round() / factor
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BarcodeProductDto {
    #[serde(flatten)]
    pub base: ProductBaseRow,
    pub site_stock: Option<f64>,
    pub unit_assignments: Vec<UnitAssignmentDto>,
    pub base_unit_id: Option<String>,
    pub base_unit_name: Option<String>,
    pub base_unit_abbreviation: Option<String>,
    pub base_unit_price: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BarcodeLookupResult {
    pub product: BarcodeProductDto,
    pub parsed: ParsedScan,
    pub resolved_unit_id: Option<String>,
    pub resolved_unit_price: Option<f64>,
    pub suggested_quantity: Option<f64>,
    pub suggested_price: Option<f64>,
}

#[derive(Debug)]
pub enum BarcodeLookupError {
    CheckDigitInvalid,
    PriceFractionalUnsupported {
        product: String,
    },
    WeightUnitUnsupported {
        product: String,
    },
    QuantityInvalid {
        product: String,
        quantity: f64,
    },
    QuantityNotWhole {
        product: String,
        quantity: f64,
    },
    FractionPolicyMissing {
        product: String,
    },
    QuantityBelowMinimum {
        product: String,
        fraction_minimum: f64,
        quantity: f64,
    },
    QuantityNotAligned {
        product: String,
        fraction_step: f64,
        quantity: f64,
    },
    Db(DbError),
}

impl From<DbError> for BarcodeLookupError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for BarcodeLookupError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

fn validate_sale_quantity_for_product(
    quantity: f64,
    product: &ProductBaseRow,
) -> Result<(), BarcodeLookupError> {
    const FRACTION_EPSILON: f64 = 1e-9;
    if !quantity.is_finite() || quantity <= 0.0 {
        return Err(BarcodeLookupError::QuantityInvalid {
            product: product.name.clone(),
            quantity,
        });
    }
    if !product.sell_by_fraction {
        if (quantity - quantity.round()).abs() >= FRACTION_EPSILON {
            return Err(BarcodeLookupError::QuantityNotWhole {
                product: product.name.clone(),
                quantity,
            });
        }
        return Ok(());
    }
    let (Some(step), Some(minimum)) = (product.fraction_step, product.fraction_minimum) else {
        return Err(BarcodeLookupError::FractionPolicyMissing {
            product: product.name.clone(),
        });
    };
    if quantity + FRACTION_EPSILON < minimum {
        return Err(BarcodeLookupError::QuantityBelowMinimum {
            product: product.name.clone(),
            fraction_minimum: minimum,
            quantity,
        });
    }
    let ratio = quantity / step;
    if (ratio - ratio.round()).abs() >= FRACTION_EPSILON {
        return Err(BarcodeLookupError::QuantityNotAligned {
            product: product.name.clone(),
            fraction_step: step,
            quantity,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn lookup_product_by_barcode(
    conn: &Connection,
    tenant_id: &str,
    user_role: Option<&str>,
    raw_barcode: &str,
    parse_policy: &str,
    explicit_site_id: Option<&str>,
    context_site_id: Option<&str>,
) -> Result<Option<BarcodeLookupResult>, BarcodeLookupError> {
    let trimmed = raw_barcode.trim();
    let is_gs1_prefix2 = trimmed.len() == 13
        && trimmed.starts_with('2')
        && trimmed.bytes().all(|b| b.is_ascii_digit());
    let scanner_opts = if is_gs1_prefix2 {
        Some(resolve_site_gs1_parse_options(
            conn,
            tenant_id,
            explicit_site_id.or(context_site_id),
        )?)
    } else {
        None
    };
    let parsed = parse_scan(raw_barcode, scanner_opts.as_ref());

    let failed_known_checksum = !parsed.checksum_valid
        && !parsed.code.is_empty()
        && parsed.code.bytes().all(|b| b.is_ascii_digit())
        && matches!(parsed.code.len(), 8 | 12 | 13);
    if parse_policy == "strict" && failed_known_checksum {
        return Err(BarcodeLookupError::CheckDigitInvalid);
    }

    let lookup_code = &parsed.lookup_code;
    let base_sql = format!(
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
           AND products.is_active = 1
           AND products.catalog_type <> 'variant_parent'
           AND products.barcode = ?2
         LIMIT 1"
    );
    let mut item: Option<ProductBaseRow> = conn
        .query_row(
            &base_sql,
            params![tenant_id, lookup_code],
            map_product_base_row,
        )
        .optional()?;

    let mut resolved_unit_id: Option<String> = None;
    if item.is_none() && parsed.kind != "gs1-weight" && parsed.kind != "gs1-price" {
        let packaging: Option<(String, String)> = conn
            .query_row(
                "SELECT uxp.product_id, uxp.unit_id
                 FROM unit_x_product uxp
                 INNER JOIN products p ON uxp.product_id = p.id
                 WHERE p.tenant_id = ?1
                   AND p.is_active = 1
                   AND p.catalog_type <> 'variant_parent'
                   AND uxp.barcode = ?2
                 ORDER BY uxp.is_base DESC, uxp.unit_id ASC, uxp.product_id ASC
                 LIMIT 1",
                params![tenant_id, lookup_code],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((product_id, unit_id)) = packaging {
            resolved_unit_id = Some(unit_id);
            item = load_single_product_base(conn, tenant_id, &product_id)?;
        }
    }

    let Some(mut base) = item else {
        return Ok(None);
    };

    if parsed.kind == "gs1-price" && base.sell_by_fraction {
        return Err(BarcodeLookupError::PriceFractionalUnsupported { product: base.name });
    }

    let unit_assignments = load_unit_assignments(conn, &[base.id.clone()])?
        .remove(&base.id)
        .unwrap_or_default();
    let base_unit = unit_assignments
        .iter()
        .find(|a| a.is_base)
        .or_else(|| unit_assignments.first());
    let explicit_base_unit = unit_assignments.iter().find(|a| a.is_base);

    let mut suggested_quantity: Option<f64> = None;
    if parsed.kind == "gs1-weight"
        && let Some(weight_kg) = parsed.weight_kg
    {
        let valid_mass_unit = explicit_base_unit.filter(|u| {
            u.unit_dimension.as_deref() == Some("mass")
                && u.unit_is_active != Some(false)
                && u.unit_reference_factor
                    .is_some_and(|f| f.is_finite() && f > 0.0)
        });
        let Some(mass_unit) = valid_mass_unit else {
            return Err(BarcodeLookupError::WeightUnitUnsupported { product: base.name });
        };
        let factor = mass_unit.unit_reference_factor.unwrap_or(1000.0);
        let qty = round_quantity_12((weight_kg * 1000.0) / factor);
        validate_sale_quantity_for_product(qty, &base)?;
        suggested_quantity = Some(qty);
    }

    let resolved_unit_price = resolved_unit_id.as_deref().and_then(|uid| {
        unit_assignments
            .iter()
            .find(|a| a.unit_id == uid)
            .map(|a| a.price)
    });
    let site_stock = load_site_stock_for_one(conn, tenant_id, explicit_site_id, &base.id)?;
    let base_unit_id = base_unit.map(|u| u.unit_id.clone());
    let base_unit_name = base_unit.and_then(|u| u.unit_name.clone());
    let base_unit_abbreviation = base_unit.and_then(|u| u.unit_abbreviation.clone());
    let base_unit_price = base_unit.map_or(base.price, |u| u.price);
    base.mask_cost_if_needed(user_role);

    let suggested_price = parsed.price_major;
    Ok(Some(BarcodeLookupResult {
        product: BarcodeProductDto {
            base,
            site_stock,
            unit_assignments,
            base_unit_id,
            base_unit_name,
            base_unit_abbreviation,
            base_unit_price,
        },
        parsed,
        resolved_unit_id,
        resolved_unit_price,
        suggested_quantity,
        suggested_price,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_fts_query_safely_with_spanish_accents() {
        assert_eq!(
            build_product_text_query("Café \"OR\" 500g!"),
            Some(
                "{name sku barcode description active_ingredient generic_name manufacturer sanitary_registration}:(\"Café\"* AND \"OR\"* AND \"500g\"*)".to_string()
            )
        );
        assert_eq!(build_product_text_query("!!! ---"), None);
    }

    #[test]
    fn normalizes_sanitary_registration() {
        assert_eq!(
            normalize_sanitary_registration("  invima  2024m-001 "),
            "INVIMA 2024M-001"
        );
    }

    #[test]
    fn encodes_tenant_scope_hex() {
        assert_eq!(product_search_tenant_scope("t1"), "t7431");
    }

    #[test]
    fn parses_ean13_and_gs1_weight_and_price_labels() {
        let ean = parse_scan("7701234567897", None);
        assert_eq!(ean.kind, "ean13");
        assert!(ean.checksum_valid);
        assert_eq!(ean.lookup_code, "7701234567897");

        // Prefix 20 (weight): SKU 01234, 1250g -> 1.25 kg
        let w = parse_scan("2001234012507", None);
        assert_eq!(w.kind, "gs1-weight");
        assert_eq!(w.lookup_code, "01234");
        assert_eq!(w.weight_kg, Some(1.25));

        // Prefix 21 (price): SKU 01234, 15000 with divisor 1 -> 15000 COP
        let opts = SiteGs1ParseOptions {
            gs1_scheme: "co".to_string(),
            gs1_prefixes: None,
            gs1_price_divisor: 1.0,
        };
        let p = parse_scan("2101234150003", Some(&opts));
        assert_eq!(p.kind, "gs1-price");
        assert_eq!(p.lookup_code, "01234");
        assert_eq!(p.price_major, Some(15000.0));
    }
}
