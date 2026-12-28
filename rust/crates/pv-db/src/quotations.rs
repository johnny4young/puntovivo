//! Pre-sale quotations (`quotations.*`):
//! - `create`, `list`, `getById`, `updateStatus`, `delete`

use std::collections::{HashMap, HashSet};

use chrono::DateTime;
use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::get_pricing_settings;
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::sales_create::split_line_tax;
use crate::{DbError, nanoid_21, now_iso_utc};

const RATE_EPSILON: f64 = 1e-9;
const MAX_TAX_COMPONENTS_PER_LINE: usize = 4;

#[derive(Debug)]
pub enum QuotationError {
    NotFound {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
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

impl From<DbError> for QuotationError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for QuotationError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

/// True when an accepted quotation is still within its validity window.
/// Fails closed on malformed or impossible timestamps.
pub fn is_quotation_convertible_at(status: &str, valid_until: Option<&str>, now_iso: &str) -> bool {
    if status != "accepted" {
        return false;
    }
    let Some(vu) = valid_until else {
        return true;
    };
    let (Ok(vu_dt), Ok(now_dt)) = (
        DateTime::parse_from_rfc3339(vu),
        DateTime::parse_from_rfc3339(now_iso),
    ) else {
        return false;
    };
    vu_dt.timestamp_millis() >= now_dt.timestamp_millis()
}

fn normalize_price_tier(tier: i64) -> i64 {
    if matches!(tier, 1..=3) { tier } else { 1 }
}

// ============================================================================
// Tax component resolution & calculation (mirrors services/tax-components.ts)
// ============================================================================

#[derive(Debug, Clone)]
struct TaxComponentDef {
    component_key: String,
    vat_rate_id: Option<String>,
    tax_kind: String,
    tax_rate: f64,
    position: i64,
}

#[derive(Debug, Clone)]
struct TaxComponentSnap {
    component_key: String,
    vat_rate_id: Option<String>,
    tax_kind: String,
    tax_rate: f64,
    taxable_amount: f64,
    tax_amount: f64,
    position: i64,
}

fn legacy_component(
    vat_rate_id: Option<String>,
    tax_kind: String,
    tax_rate: f64,
) -> TaxComponentDef {
    let component_key = match vat_rate_id {
        Some(ref id) => format!("vat:{id}"),
        None => format!("legacy:{tax_kind}:{tax_rate:.6}"),
    };
    TaxComponentDef {
        component_key,
        vat_rate_id,
        tax_kind,
        tax_rate,
        position: 0,
    }
}

fn assert_components_valid(components: &[TaxComponentDef]) -> Result<(), QuotationError> {
    if components.is_empty() || components.len() > MAX_TAX_COMPONENTS_PER_LINE {
        return Err(QuotationError::BadRequest {
            error_code: Some("TAX_COMPONENTS_INVALID"),
            message: format!(
                "A line requires between one and {MAX_TAX_COMPONENTS_PER_LINE} tax components"
            ),
            details: Some(json!({ "componentCount": components.len() })),
        });
    }
    let mut keys = HashSet::new();
    for c in components {
        if !c.tax_rate.is_finite()
            || c.tax_rate < 0.0
            || c.tax_rate > 100.0
            || !keys.insert(c.component_key.as_str())
        {
            return Err(QuotationError::BadRequest {
                error_code: Some("TAX_COMPONENTS_INVALID"),
                message: "Tax components must be unique and use rates between zero and one hundred"
                    .to_string(),
                details: Some(json!({
                    "componentKey": c.component_key,
                    "taxRate": c.tax_rate,
                })),
            });
        }
    }
    Ok(())
}

fn assert_components_representable(
    country_code: &str,
    components: &[TaxComponentDef],
) -> Result<(), QuotationError> {
    assert_components_valid(components)?;
    if country_code != "MX" && country_code != "CL" {
        return Ok(());
    }
    let effective: Vec<&TaxComponentDef> = components.iter().filter(|c| c.tax_rate > 0.0).collect();
    if effective.len() <= 1 && effective.iter().all(|c| c.tax_kind == "iva") {
        return Ok(());
    }
    Err(QuotationError::BadRequest {
        error_code: Some("TAX_COMPONENTS_UNREPRESENTABLE"),
        message: format!(
            "{country_code} fiscal output cannot represent this tax component combination"
        ),
        details: Some(json!({
            "countryCode": country_code,
            "components": effective
                .iter()
                .map(|c| json!({ "taxKind": c.tax_kind, "taxRate": c.tax_rate }))
                .collect::<Vec<_>>(),
        })),
    })
}

fn calculate_tax_component_snapshots(
    components: &[TaxComponentDef],
    unit_price: f64,
    quantity: f64,
    discount_percent: f64,
    price_includes_tax: bool,
) -> Result<(Vec<TaxComponentSnap>, f64, f64, f64, f64), QuotationError> {
    assert_components_valid(components)?;
    let total_rate: f64 = components.iter().map(|c| c.tax_rate).sum();
    let (line_base, line_tax, line_total, discount_amount) = split_line_tax(
        unit_price,
        quantity,
        discount_percent,
        total_rate,
        price_includes_tax,
    );

    let mut snaps: Vec<TaxComponentSnap> = components
        .iter()
        .map(|c| TaxComponentSnap {
            component_key: c.component_key.clone(),
            vat_rate_id: c.vat_rate_id.clone(),
            tax_kind: c.tax_kind.clone(),
            tax_rate: c.tax_rate,
            taxable_amount: line_base,
            tax_amount: round_money(line_base * (c.tax_rate / 100.0)),
            position: c.position,
        })
        .collect();

    let allocated = snaps
        .iter()
        .fold(0.0_f64, |acc, s| round_money(acc + s.tax_amount));
    let remainder = round_money(line_tax - allocated);
    if remainder != 0.0 {
        let mut target = 0usize;
        for i in 1..snaps.len() {
            if snaps[i].tax_rate > snaps[target].tax_rate {
                target = i;
            }
        }
        snaps[target].tax_amount = round_money(snaps[target].tax_amount + remainder);
    }

    if snaps.iter().any(|s| s.tax_amount < 0.0) {
        return Err(QuotationError::Conflict {
            error_code: Some("TAX_COMPONENTS_INVALID"),
            message: "Tax component rounding produced an invalid negative amount".to_string(),
            details: None,
        });
    }
    Ok((snaps, line_base, line_tax, line_total, discount_amount))
}

fn allocate_quotation_sequential_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    updated_at: &str,
) -> Result<String, QuotationError> {
    let seq: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT seq.id, seq.prefix, seq.current_value
             FROM sequentials seq
             INNER JOIN sites s ON seq.site_id = s.id
             WHERE seq.tenant_id = ?1
               AND seq.document_type = 'quotation'
               AND s.is_active = 1
               AND s.tenant_id = ?1
               AND seq.site_id = ?2
             LIMIT 1",
            params![tenant_id, site_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((seq_id, prefix, current_value)) = seq else {
        return Err(QuotationError::BadRequest {
            error_code: Some("QUOTATION_SEQUENTIAL_MISSING"),
            message: "No active quotation sequential is configured for the selected site"
                .to_string(),
            details: Some(json!({ "tenantId": tenant_id, "siteId": site_id })),
        });
    };
    let next_val = current_value + 1;
    let changed = tx.execute(
        "UPDATE sequentials
         SET current_value = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND current_value = ?5",
        params![next_val, updated_at, seq_id, tenant_id, current_value],
    )?;
    if changed != 1 {
        return Err(QuotationError::Conflict {
            error_code: Some("DOCUMENT_SEQUENTIAL_CHANGED"),
            message: "The document sequential changed while its number was being allocated"
                .to_string(),
            details: Some(json!({ "sequentialId": seq_id, "expectedValue": current_value })),
        });
    }
    Ok(format!("{prefix}{next_val:06}"))
}

// ============================================================================
// quotations.create
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateQuotationItemInput {
    pub product_id: String,
    pub quantity: f64,
    pub unit_price: f64,
    pub discount: f64,
    pub tax_rate: f64,
    pub tax_component_vat_rate_ids: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct CreateQuotationArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub user_id: &'a str,
    pub customer_id: Option<&'a str>,
    pub price_tier: i64,
    pub items: &'a [CreateQuotationItemInput],
    pub valid_until: Option<&'a str>,
    pub notes: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedQuotation {
    pub id: String,
    pub quotation_number: String,
    pub status: &'static str,
    pub from_site_id: String,
    pub customer_id: Option<String>,
    pub total: f64,
    pub created_at: String,
}

pub fn create_quotation_tx(
    conn: &mut Connection,
    args: &CreateQuotationArgs<'_>,
) -> Result<CreatedQuotation, QuotationError> {
    if args.items.is_empty() {
        return Err(QuotationError::BadRequest {
            error_code: Some("QUOTATION_ITEMS_REQUIRED"),
            message: "A quotation must include at least one product line".to_string(),
            details: None,
        });
    }
    for item in args.items {
        if !item.quantity.is_finite() || item.quantity <= 0.0 {
            return Err(QuotationError::BadRequest {
                error_code: Some("QUOTATION_QUANTITY_INVALID"),
                message: "Quotation quantity must be greater than zero".to_string(),
                details: Some(json!({
                    "productId": item.product_id,
                    "quantity": item.quantity,
                })),
            });
        }
    }

    let pricing = get_pricing_settings(conn, args.tenant_id)?;
    let locale = resolve_tenant_locale(conn, args.tenant_id)?;
    let now = now_iso_utc();
    let quotation_id = nanoid_21();
    let unique_product_ids: Vec<String> = args
        .items
        .iter()
        .map(|i| i.product_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let site_active: Option<bool> = tx
        .query_row(
            "SELECT coalesce(is_active, 1) FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.site_id, args.tenant_id],
            |r| Ok(r.get::<_, i64>(0)? != 0),
        )
        .optional()?;
    if site_active != Some(true) {
        return Err(QuotationError::NotFound {
            error_code: Some("QUOTATION_SITE_NOT_FOUND"),
            message: "Quotation site was not found or is inactive".to_string(),
            details: Some(json!({ "siteId": args.site_id })),
        });
    }

    if let Some(cid) = args.customer_id {
        let cust_active: Option<bool> = tx
            .query_row(
                "SELECT coalesce(is_active, 1) FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cid, args.tenant_id],
                |r| Ok(r.get::<_, i64>(0)? != 0),
            )
            .optional()?;
        if cust_active != Some(true) {
            return Err(QuotationError::NotFound {
                error_code: Some("QUOTATION_CUSTOMER_NOT_FOUND"),
                message: "Quotation customer was not found or is inactive".to_string(),
                details: Some(json!({ "customerId": cid })),
            });
        }
    }

    let ph: String = (0..unique_product_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut p_params: Vec<SqlValue> = vec![SqlValue::Text(args.tenant_id.to_string())];
    for pid in &unique_product_ids {
        p_params.push(SqlValue::Text(pid.clone()));
    }

    struct ProdRow {
        id: String,
        is_active: bool,
        tax_rate: f64,
        tax_kind: String,
        vat_rate_id: Option<String>,
    }
    let mut p_stmt = tx.prepare(&format!(
        "SELECT id, coalesce(is_active, 1), coalesce(tax_rate, 0), coalesce(tax_kind, 'iva'), vat_rate_id
         FROM products WHERE tenant_id = ?1 AND id IN ({ph})"
    ))?;
    let mut prod_map: HashMap<String, ProdRow> = HashMap::new();
    for row in p_stmt.query_map(params_from_iter(p_params.iter()), |r| {
        Ok(ProdRow {
            id: r.get(0)?,
            is_active: r.get::<_, i64>(1)? != 0,
            tax_rate: r.get(2)?,
            tax_kind: r.get(3)?,
            vat_rate_id: r.get(4)?,
        })
    })? {
        let pr = row?;
        prod_map.insert(pr.id.clone(), pr);
    }
    drop(p_stmt);

    let mut bu_stmt = tx.prepare(&format!(
        "SELECT uxp.product_id, uxp.unit_id, uxp.equivalence, coalesce(uxp.is_base, 0)
         FROM unit_x_product uxp
         INNER JOIN units u ON uxp.unit_id = u.id
         WHERE u.tenant_id = ?1 AND u.is_active = 1 AND uxp.product_id IN ({ph})"
    ))?;
    let mut base_units: HashMap<String, Vec<(String, f64)>> = HashMap::new();
    for row in bu_stmt.query_map(params_from_iter(p_params.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, i64>(3)? != 0,
        ))
    })? {
        let (pid, uid, eqv, is_base) = row?;
        if is_base {
            base_units.entry(pid).or_default().push((uid, eqv));
        }
    }
    drop(bu_stmt);

    for pid in &unique_product_ids {
        let Some(p) = prod_map.get(pid) else {
            return Err(QuotationError::NotFound {
                error_code: Some("QUOTATION_PRODUCT_NOT_FOUND"),
                message: "Quotation product was not found or is inactive".to_string(),
                details: Some(json!({ "productId": pid })),
            });
        };
        if !p.is_active {
            return Err(QuotationError::NotFound {
                error_code: Some("QUOTATION_PRODUCT_NOT_FOUND"),
                message: "Quotation product was not found or is inactive".to_string(),
                details: Some(json!({ "productId": pid })),
            });
        }
        if base_units.get(pid).map(Vec::len) != Some(1) {
            return Err(QuotationError::Conflict {
                error_code: Some("QUOTATION_BASE_UNIT_MISSING"),
                message: "Quotation product must have exactly one authoritative base unit"
                    .to_string(),
                details: Some(json!({ "productId": pid })),
            });
        }
    }

    let mut ptc_stmt = tx.prepare(&format!(
        "SELECT product_id, component_key, vat_rate_id, tax_kind, tax_rate, position
         FROM product_tax_components
         WHERE tenant_id = ?1 AND product_id IN ({ph})
         ORDER BY product_id ASC, position ASC"
    ))?;
    let mut stored_components: HashMap<String, Vec<TaxComponentDef>> = HashMap::new();
    for row in ptc_stmt.query_map(params_from_iter(p_params.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            TaxComponentDef {
                component_key: r.get(1)?,
                vat_rate_id: r.get(2)?,
                tax_kind: r.get(3)?,
                tax_rate: r.get(4)?,
                position: r.get(5)?,
            },
        ))
    })? {
        let (pid, def) = row?;
        stored_components.entry(pid).or_default().push(def);
    }
    drop(ptc_stmt);

    let mut profile_by_product: HashMap<String, Vec<TaxComponentDef>> = HashMap::new();
    for (pid, prod) in &prod_map {
        let comps = stored_components.remove(pid).unwrap_or_else(|| {
            vec![legacy_component(
                prod.vat_rate_id.clone(),
                prod.tax_kind.clone(),
                prod.tax_rate,
            )]
        });
        profile_by_product.insert(pid.clone(), comps);
    }

    let mut vr_stmt =
        tx.prepare("SELECT rate, kind FROM vat_rates WHERE tenant_id = ?1 AND is_active = 1")?;
    let mut allowed_iva: Vec<f64> = Vec::new();
    let mut allowed_inc: Vec<f64> = Vec::new();
    for row in vr_stmt.query_map(params![args.tenant_id], |r| {
        Ok((r.get::<_, f64>(0)?, r.get::<_, String>(1)?))
    })? {
        let (rate, kind) = row?;
        if kind == "inc" {
            allowed_inc.push(rate);
        } else {
            allowed_iva.push(rate);
        }
    }
    drop(vr_stmt);

    struct ResolvedRow {
        id: String,
        product_id: String,
        quantity: f64,
        unit_price: f64,
        discount: f64,
        tax_rate: f64,
        tax_kind: String,
        tax_amount: f64,
        total: f64,
        tax_components: Vec<TaxComponentSnap>,
    }

    let mut subtotal = 0.0_f64;
    let mut tax_amount = 0.0_f64;
    let mut discount_amount = 0.0_f64;
    let mut resolved_rows = Vec::with_capacity(args.items.len());

    for item in args.items {
        let profile = &profile_by_product[&item.product_id];
        assert_components_valid(profile)?;
        let summary_rate: f64 = profile.iter().map(|c| c.tax_rate).sum();
        let summary_kind = profile[0].tax_kind.as_str();

        if let Some(ref req_ids) = item.tax_component_vat_rate_ids {
            let matches = req_ids.len() == profile.len()
                && req_ids
                    .iter()
                    .zip(profile.iter())
                    .all(|(rid, comp)| comp.vat_rate_id.as_deref() == Some(rid.as_str()));
            if !matches {
                return Err(QuotationError::BadRequest {
                    error_code: Some("TAX_COMPONENTS_INVALID"),
                    message: "Submitted quotation tax components do not match the product catalog"
                        .to_string(),
                    details: Some(json!({ "productId": item.product_id })),
                });
            }
        }
        if item.tax_rate > 0.0
            && profile.len() > 1
            && (item.tax_rate - summary_rate).abs() > RATE_EPSILON
        {
            return Err(QuotationError::BadRequest {
                error_code: Some("TAX_COMPONENTS_INVALID"),
                message: "A legacy quotation rate cannot replace multiple tax components"
                    .to_string(),
                details: Some(json!({ "productId": item.product_id })),
            });
        }
        if item.tax_rate > 0.0 && (item.tax_rate - summary_rate).abs() > RATE_EPSILON {
            let allowed_list = if summary_kind == "inc" {
                &allowed_inc
            } else {
                &allowed_iva
            };
            if !allowed_list
                .iter()
                .any(|&r| (r - item.tax_rate).abs() <= RATE_EPSILON)
            {
                return Err(QuotationError::BadRequest {
                    error_code: Some("TAX_RATE_KIND_INVALID"),
                    message:
                        "The requested tax-rate override is not active for the product tax kind"
                            .to_string(),
                    details: Some(json!({
                        "productId": item.product_id,
                        "taxKind": summary_kind,
                        "requestedTaxRate": item.tax_rate,
                        "allowedTaxRates": allowed_list,
                    })),
                });
            }
        }
        assert_components_representable(&locale.country_code, profile)?;

        let effective_tax_rate = if item.tax_rate > 0.0 {
            item.tax_rate
        } else {
            summary_rate
        };
        let mut effective_comps = profile.clone();
        if item.tax_rate > 0.0 && effective_comps.len() == 1 {
            effective_comps[0].tax_rate = item.tax_rate;
        }
        let (snaps, line_base, line_tax, line_total, line_disc) =
            calculate_tax_component_snapshots(
                &effective_comps,
                item.unit_price,
                item.quantity,
                item.discount,
                pricing.price_includes_tax,
            )?;

        subtotal = round_money(subtotal + line_base);
        tax_amount = round_money(tax_amount + line_tax);
        discount_amount = round_money(discount_amount + line_disc);

        resolved_rows.push(ResolvedRow {
            id: nanoid_21(),
            product_id: item.product_id.clone(),
            quantity: item.quantity,
            unit_price: round_money(item.unit_price),
            discount: round_money(item.discount),
            tax_rate: effective_tax_rate,
            tax_kind: effective_comps[0].tax_kind.clone(),
            tax_amount: line_tax,
            total: line_total,
            tax_components: snaps,
        });
    }

    let total = round_money(subtotal + tax_amount);
    let quotation_number =
        allocate_quotation_sequential_in_tx(&tx, args.tenant_id, args.site_id, &now)?;
    let currency_code = locale.currency.clone();

    tx.execute(
        "INSERT INTO quotations (
            id, tenant_id, site_id, quotation_number, customer_id, price_tier,
            status, subtotal, tax_amount, discount_amount, total,
            currency_code, exchange_rate_at_sale, settle_currency_code,
            valid_until, notes, created_by, status_changed_at, status_changed_by,
            sync_status, sync_version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6,
            'draft', ?7, ?8, ?9, ?10,
            ?11, 1, NULL,
            ?12, ?13, ?14, ?15, ?14,
            'pending', 0, ?15, ?15
         )",
        params![
            quotation_id,
            args.tenant_id,
            args.site_id,
            quotation_number,
            args.customer_id,
            args.price_tier,
            subtotal,
            tax_amount,
            discount_amount,
            total,
            currency_code,
            args.valid_until,
            args.notes,
            args.user_id,
            now,
        ],
    )?;

    for row in &resolved_rows {
        let (unit_id, equivalence) = &base_units[&row.product_id][0];
        tx.execute(
            "INSERT INTO quotation_items (
                id, quotation_id, product_id, unit_id, unit_equivalence,
                quantity, unit_price, discount, tax_rate, tax_kind,
                tax_amount, total, currency_code, exchange_rate_at_sale,
                settle_currency_code, created_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, 1, NULL, ?14
             )",
            params![
                row.id,
                quotation_id,
                row.product_id,
                unit_id,
                equivalence,
                row.quantity,
                row.unit_price,
                row.discount,
                row.tax_rate,
                row.tax_kind,
                row.tax_amount,
                row.total,
                currency_code,
                now,
            ],
        )?;
        for comp in &row.tax_components {
            tx.execute(
                "INSERT INTO quotation_item_tax_components (
                    id, tenant_id, quotation_item_id, component_key, vat_rate_id,
                    tax_kind, tax_rate, taxable_amount, tax_amount, position, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    nanoid_21(),
                    args.tenant_id,
                    row.id,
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
    }

    tx.commit()?;
    Ok(CreatedQuotation {
        id: quotation_id,
        quotation_number,
        status: "draft",
        from_site_id: args.site_id.to_string(),
        customer_id: args.customer_id.map(ToString::to_string),
        total,
        created_at: now,
    })
}

// ============================================================================
// quotations.list
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotationListEntry {
    pub id: String,
    pub quotation_number: String,
    pub status: String,
    pub customer_id: Option<String>,
    pub customer_name: Option<String>,
    pub price_tier: i64,
    pub site_id: String,
    pub site_name: String,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub total: f64,
    pub valid_until: Option<String>,
    pub created_at: String,
    pub created_by: String,
    pub item_count: i64,
    pub convertible: bool,
}

pub fn list_quotations(
    conn: &Connection,
    tenant_id: &str,
    limit: Option<i64>,
    status: Option<&str>,
    customer_id: Option<&str>,
) -> Result<Vec<QuotationListEntry>, DbError> {
    let clamped = limit.unwrap_or(50).clamp(1, 200);
    let mut where_parts = vec!["q.tenant_id = ?1".to_string()];
    let mut sql_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(st) = status {
        sql_params.push(SqlValue::Text(st.to_string()));
        where_parts.push(format!("q.status = ?{}", sql_params.len()));
    }
    if let Some(cid) = customer_id {
        sql_params.push(SqlValue::Text(cid.to_string()));
        where_parts.push(format!("q.customer_id = ?{}", sql_params.len()));
    }
    sql_params.push(SqlValue::Integer(clamped));
    let lim_idx = sql_params.len();
    let where_sql = where_parts.join(" AND ");

    let mut stmt = conn.prepare(&format!(
        "SELECT q.id, q.quotation_number, q.status, q.customer_id, c.name,
                q.price_tier, q.site_id, s.name, q.subtotal, q.tax_amount,
                q.total, q.valid_until, q.created_at, q.created_by
         FROM quotations q
         LEFT JOIN customers c ON q.customer_id = c.id
         INNER JOIN sites s ON q.site_id = s.id
         WHERE {where_sql}
         ORDER BY q.created_at DESC
         LIMIT ?{lim_idx}"
    ))?;
    let mut rows: Vec<QuotationListEntry> = stmt
        .query_map(params_from_iter(sql_params.iter()), |r| {
            Ok(QuotationListEntry {
                id: r.get(0)?,
                quotation_number: r.get(1)?,
                status: r.get(2)?,
                customer_id: r.get(3)?,
                customer_name: r.get(4)?,
                price_tier: normalize_price_tier(r.get(5)?),
                site_id: r.get(6)?,
                site_name: r.get(7)?,
                subtotal: r.get(8)?,
                tax_amount: r.get(9)?,
                total: r.get(10)?,
                valid_until: r.get(11)?,
                created_at: r.get(12)?,
                created_by: r.get(13)?,
                item_count: 0,
                convertible: false,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    if rows.is_empty() {
        return Ok(rows);
    }

    let ph: String = (0..rows.len())
        .map(|i| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let id_params: Vec<SqlValue> = rows.iter().map(|r| SqlValue::Text(r.id.clone())).collect();
    let mut c_stmt = conn.prepare(&format!(
        "SELECT quotation_id, count(*) FROM quotation_items
         WHERE quotation_id IN ({ph})
         GROUP BY quotation_id"
    ))?;
    let mut count_map: HashMap<String, i64> = HashMap::new();
    for row in c_stmt.query_map(params_from_iter(id_params.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })? {
        let (qid, cnt) = row?;
        count_map.insert(qid, cnt);
    }
    drop(c_stmt);

    let now_iso = now_iso_utc();
    for row in &mut rows {
        row.item_count = count_map.get(&row.id).copied().unwrap_or(0);
        row.convertible =
            is_quotation_convertible_at(&row.status, row.valid_until.as_deref(), &now_iso);
    }
    Ok(rows)
}

// ============================================================================
// quotations.getById
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotationItemTaxComponentView {
    pub quotation_item_id: String,
    pub component_key: String,
    pub vat_rate_id: Option<String>,
    pub tax_kind: String,
    pub tax_rate: f64,
    pub taxable_amount: f64,
    pub tax_amount: f64,
    pub position: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotationDetailItem {
    pub id: String,
    pub product_id: String,
    pub unit_id: Option<String>,
    pub unit_equivalence: Option<f64>,
    pub unit_name: Option<String>,
    pub unit_abbreviation: Option<String>,
    pub quantity: f64,
    pub unit_price: f64,
    pub discount: f64,
    pub tax_rate: f64,
    pub tax_kind: String,
    pub tax_amount: f64,
    pub total: f64,
    pub product_name: String,
    pub product_sku: String,
    pub tracks_stock: bool,
    pub tracks_serials: bool,
    pub sell_by_fraction: bool,
    pub fraction_step: Option<f64>,
    pub fraction_minimum: Option<f64>,
    pub available_stock: f64,
    pub tax_components: Vec<QuotationItemTaxComponentView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotationDetail {
    pub id: String,
    pub quotation_number: String,
    pub status: String,
    pub customer_id: Option<String>,
    pub customer_name: Option<String>,
    pub price_tier: i64,
    pub customer_tax_id: Option<String>,
    pub customer_email: Option<String>,
    pub customer_phone: Option<String>,
    pub customer_credit_limit: Option<f64>,
    pub site_id: String,
    pub site_name: String,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub discount_amount: f64,
    pub total: f64,
    pub valid_until: Option<String>,
    pub notes: Option<String>,
    pub created_at: String,
    pub created_by: String,
    pub created_by_name: Option<String>,
    pub status_changed_at: Option<String>,
    pub status_changed_by: Option<String>,
    pub updated_at: String,
    pub convertible: bool,
    pub status_changed_by_name: Option<String>,
    pub converted_sale_id: Option<String>,
    pub converted_sale_number: Option<String>,
    pub converted_at: Option<String>,
    pub items: Vec<QuotationDetailItem>,
}

pub fn get_quotation_by_id(
    conn: &Connection,
    tenant_id: &str,
    quotation_id: &str,
) -> Result<Option<QuotationDetail>, DbError> {
    struct Header {
        id: String,
        quotation_number: String,
        status: String,
        customer_id: Option<String>,
        customer_name: Option<String>,
        price_tier: i64,
        customer_tax_id: Option<String>,
        customer_email: Option<String>,
        customer_phone: Option<String>,
        customer_credit_limit: Option<f64>,
        site_id: String,
        site_name: String,
        subtotal: f64,
        tax_amount: f64,
        discount_amount: f64,
        total: f64,
        valid_until: Option<String>,
        notes: Option<String>,
        created_at: String,
        created_by: String,
        created_by_name: Option<String>,
        status_changed_at: Option<String>,
        status_changed_by: Option<String>,
        updated_at: String,
    }
    let header = conn
        .query_row(
            "SELECT
                q.id, q.quotation_number, q.status, q.customer_id, c.name,
                q.price_tier, c.tax_id, c.email, c.phone, c.credit_limit,
                q.site_id, s.name, q.subtotal, q.tax_amount, q.discount_amount,
                q.total, q.valid_until, q.notes, q.created_at, q.created_by,
                u.name, q.status_changed_at, q.status_changed_by, q.updated_at
             FROM quotations q
             LEFT JOIN customers c ON q.customer_id = c.id
             INNER JOIN sites s ON q.site_id = s.id
             LEFT JOIN users u ON q.created_by = u.id
             WHERE q.id = ?1 AND q.tenant_id = ?2
             LIMIT 1",
            params![quotation_id, tenant_id],
            |r| {
                Ok(Header {
                    id: r.get(0)?,
                    quotation_number: r.get(1)?,
                    status: r.get(2)?,
                    customer_id: r.get(3)?,
                    customer_name: r.get(4)?,
                    price_tier: normalize_price_tier(r.get(5)?),
                    customer_tax_id: r.get(6)?,
                    customer_email: r.get(7)?,
                    customer_phone: r.get(8)?,
                    customer_credit_limit: r.get(9)?,
                    site_id: r.get(10)?,
                    site_name: r.get(11)?,
                    subtotal: r.get(12)?,
                    tax_amount: r.get(13)?,
                    discount_amount: r.get(14)?,
                    total: r.get(15)?,
                    valid_until: r.get(16)?,
                    notes: r.get(17)?,
                    created_at: r.get(18)?,
                    created_by: r.get(19)?,
                    created_by_name: r.get(20)?,
                    status_changed_at: r.get(21)?,
                    status_changed_by: r.get(22)?,
                    updated_at: r.get(23)?,
                })
            },
        )
        .optional()?;
    let Some(h) = header else {
        return Ok(None);
    };

    let status_changed_by_name: Option<String> = match h.status_changed_by.as_deref() {
        None => None,
        Some(actor_id) if actor_id == h.created_by => h.created_by_name.clone(),
        Some(actor_id) => conn
            .query_row(
                "SELECT name FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![actor_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?,
    };

    let mut i_stmt = conn.prepare(
        "SELECT
            qi.id, qi.product_id, qi.unit_id, qi.unit_equivalence,
            u.name, u.abbreviation, qi.quantity, qi.unit_price,
            qi.discount, qi.tax_rate, qi.tax_kind, qi.tax_amount, qi.total,
            p.name, p.sku, p.tracks_stock, p.tracks_serials,
            coalesce(p.sell_by_fraction, 0), p.fraction_step, p.fraction_minimum
         FROM quotation_items qi
         INNER JOIN products p ON qi.product_id = p.id AND p.tenant_id = ?2
         LEFT JOIN units u ON qi.unit_id = u.id AND u.tenant_id = ?2
         WHERE qi.quotation_id = ?1
         ORDER BY qi.created_at ASC, qi.id ASC",
    )?;
    let mut items: Vec<QuotationDetailItem> = i_stmt
        .query_map(params![quotation_id, tenant_id], |r| {
            Ok(QuotationDetailItem {
                id: r.get(0)?,
                product_id: r.get(1)?,
                unit_id: r.get(2)?,
                unit_equivalence: r.get(3)?,
                unit_name: r.get(4)?,
                unit_abbreviation: r.get(5)?,
                quantity: r.get(6)?,
                unit_price: r.get(7)?,
                discount: r.get(8)?,
                tax_rate: r.get(9)?,
                tax_kind: r.get(10)?,
                tax_amount: r.get(11)?,
                total: r.get(12)?,
                product_name: r.get(13)?,
                product_sku: r.get(14)?,
                tracks_stock: r.get::<_, i64>(15)? != 0,
                tracks_serials: r.get::<_, i64>(16)? != 0,
                sell_by_fraction: r.get::<_, i64>(17)? != 0,
                fraction_step: r.get(18)?,
                fraction_minimum: r.get(19)?,
                available_stock: 0.0,
                tax_components: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(i_stmt);

    if !items.is_empty() {
        let prod_ids: Vec<String> = items
            .iter()
            .map(|i| i.product_id.clone())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let p_ph: String = (0..prod_ids.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let mut s_params: Vec<SqlValue> = vec![
            SqlValue::Text(tenant_id.to_string()),
            SqlValue::Text(h.site_id.clone()),
        ];
        for pid in &prod_ids {
            s_params.push(SqlValue::Text(pid.clone()));
        }
        let mut s_stmt = conn.prepare(&format!(
            "SELECT product_id, on_hand, reserved
             FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id IN ({p_ph})"
        ))?;
        let mut avail_map: HashMap<String, f64> = HashMap::new();
        for row in s_stmt.query_map(params_from_iter(s_params.iter()), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, f64>(2)?,
            ))
        })? {
            let (pid, oh, res) = row?;
            avail_map.insert(pid, (oh - res).max(0.0));
        }
        drop(s_stmt);

        let item_ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        let i_ph: String = (0..item_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut c_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        for iid in &item_ids {
            c_params.push(SqlValue::Text(iid.clone()));
        }
        let mut c_stmt = conn.prepare(&format!(
            "SELECT quotation_item_id, component_key, vat_rate_id, tax_kind,
                    tax_rate, taxable_amount, tax_amount, position
             FROM quotation_item_tax_components
             WHERE tenant_id = ?1 AND quotation_item_id IN ({i_ph})
             ORDER BY quotation_item_id ASC, position ASC"
        ))?;
        let mut comps_by_item: HashMap<String, Vec<QuotationItemTaxComponentView>> = HashMap::new();
        for row in c_stmt.query_map(params_from_iter(c_params.iter()), |r| {
            Ok(QuotationItemTaxComponentView {
                quotation_item_id: r.get(0)?,
                component_key: r.get(1)?,
                vat_rate_id: r.get(2)?,
                tax_kind: r.get(3)?,
                tax_rate: r.get(4)?,
                taxable_amount: r.get(5)?,
                tax_amount: r.get(6)?,
                position: r.get(7)?,
            })
        })? {
            let c = row?;
            comps_by_item
                .entry(c.quotation_item_id.clone())
                .or_default()
                .push(c);
        }
        drop(c_stmt);

        for item in &mut items {
            item.available_stock = avail_map.get(&item.product_id).copied().unwrap_or(0.0);
            item.tax_components = comps_by_item.remove(&item.id).unwrap_or_else(|| {
                vec![QuotationItemTaxComponentView {
                    quotation_item_id: item.id.clone(),
                    component_key: format!("legacy:{}:{:.6}", item.tax_kind, item.tax_rate),
                    vat_rate_id: None,
                    tax_kind: item.tax_kind.clone(),
                    tax_rate: item.tax_rate,
                    taxable_amount: round_money(item.total - item.tax_amount),
                    tax_amount: item.tax_amount,
                    position: 0,
                }]
            });
        }
    }

    let sale_link: Option<(String, String, String)> = conn
        .query_row(
            "SELECT qsl.sale_id, s.sale_number, qsl.created_at
             FROM quotation_sale_links qsl
             INNER JOIN sales s ON qsl.sale_id = s.id
             WHERE qsl.tenant_id = ?1 AND qsl.quotation_id = ?2 AND s.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, quotation_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (converted_sale_id, converted_sale_number, converted_at) = match sale_link {
        Some((sid, snum, cat)) => (Some(sid), Some(snum), Some(cat)),
        None => (None, None, None),
    };

    let convertible =
        is_quotation_convertible_at(&h.status, h.valid_until.as_deref(), &now_iso_utc());

    Ok(Some(QuotationDetail {
        id: h.id,
        quotation_number: h.quotation_number,
        status: h.status,
        customer_id: h.customer_id,
        customer_name: h.customer_name,
        price_tier: h.price_tier,
        customer_tax_id: h.customer_tax_id,
        customer_email: h.customer_email,
        customer_phone: h.customer_phone,
        customer_credit_limit: h.customer_credit_limit,
        site_id: h.site_id,
        site_name: h.site_name,
        subtotal: h.subtotal,
        tax_amount: h.tax_amount,
        discount_amount: h.discount_amount,
        total: h.total,
        valid_until: h.valid_until,
        notes: h.notes,
        created_at: h.created_at,
        created_by: h.created_by,
        created_by_name: h.created_by_name,
        status_changed_at: h.status_changed_at,
        status_changed_by: h.status_changed_by,
        updated_at: h.updated_at,
        convertible,
        status_changed_by_name,
        converted_sale_id,
        converted_sale_number,
        converted_at,
        items,
    }))
}

// ============================================================================
// quotations.updateStatus & quotations.delete
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatedQuotationStatus {
    pub id: String,
    pub status: String,
    pub status_changed_at: String,
}

pub fn is_allowed_quotation_transition(from: &str, to: &str) -> bool {
    match from {
        "draft" => matches!(to, "sent" | "rejected" | "expired"),
        "sent" => matches!(to, "accepted" | "rejected" | "expired"),
        "accepted" => to == "expired",
        _ => false,
    }
}

pub fn update_quotation_status_tx(
    conn: &mut Connection,
    tenant_id: &str,
    quotation_id: &str,
    next_status: &str,
    actor_id: &str,
) -> Result<UpdatedQuotationStatus, QuotationError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current_status: Option<String> = tx
        .query_row(
            "SELECT status FROM quotations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![quotation_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(cur) = current_status else {
        return Err(QuotationError::NotFound {
            error_code: Some("QUOTATION_NOT_FOUND"),
            message: "Quotation not found".to_string(),
            details: Some(json!({ "quotationId": quotation_id })),
        });
    };
    if !is_allowed_quotation_transition(&cur, next_status) {
        return Err(QuotationError::BadRequest {
            error_code: Some("QUOTATION_INVALID_STATUS_TRANSITION"),
            message: format!("Cannot move quotation from {cur} to {next_status}"),
            details: Some(json!({ "from": cur, "to": next_status })),
        });
    }

    tx.execute(
        "UPDATE quotations
         SET status = ?1, status_changed_at = ?2, status_changed_by = ?3,
             sync_status = 'pending', updated_at = ?2
         WHERE id = ?4 AND tenant_id = ?5",
        params![next_status, now, actor_id, quotation_id, tenant_id],
    )?;
    tx.commit()?;

    Ok(UpdatedQuotationStatus {
        id: quotation_id.to_string(),
        status: next_status.to_string(),
        status_changed_at: now,
    })
}

pub fn delete_quotation_tx(
    conn: &mut Connection,
    tenant_id: &str,
    quotation_id: &str,
    actor_id: &str,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<String, QuotationError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: Option<(String, String, Option<String>, String, f64)> = tx
        .query_row(
            "SELECT quotation_number, status, customer_id, site_id, total
             FROM quotations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![quotation_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;
    let Some((q_num, status, customer_id, site_id, total)) = current else {
        return Err(QuotationError::NotFound {
            error_code: Some("QUOTATION_NOT_FOUND"),
            message: "Quotation not found".to_string(),
            details: Some(json!({ "quotationId": quotation_id })),
        });
    };
    if status != "draft" {
        return Err(QuotationError::BadRequest {
            error_code: Some("QUOTATION_DELETE_NOT_DRAFT"),
            message: "Only draft quotations can be deleted".to_string(),
            details: Some(json!({ "quotationId": quotation_id, "status": status })),
        });
    }

    tx.execute(
        "DELETE FROM quotations WHERE id = ?1 AND tenant_id = ?2",
        params![quotation_id, tenant_id],
    )?;

    let before_val = json!({
        "quotationNumber": q_num,
        "status": status,
        "customerId": customer_id,
        "siteId": site_id,
        "total": total,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "quotation.delete",
            resource_type: "quotation",
            resource_id: quotation_id,
            before: Some(&before_val),
            after: None,
            metadata: None,
            operation_id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(quotation_id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enforces_quotation_transitions_and_convertibility() {
        assert!(is_allowed_quotation_transition("draft", "sent"));
        assert!(is_allowed_quotation_transition("sent", "accepted"));
        assert!(is_allowed_quotation_transition("accepted", "expired"));
        assert!(!is_allowed_quotation_transition("draft", "accepted"));
        assert!(!is_allowed_quotation_transition("converted", "expired"));

        assert!(is_quotation_convertible_at(
            "accepted",
            Some("2026-12-31T23:59:59Z"),
            "2026-12-28T12:00:00Z"
        ));
        assert!(!is_quotation_convertible_at(
            "accepted",
            Some("2026-12-20T00:00:00Z"),
            "2026-12-28T12:00:00Z"
        ));
        assert!(!is_quotation_convertible_at(
            "accepted",
            Some("2026-02-30T00:00:00Z"),
            "2026-01-01T00:00:00Z"
        ));
        assert!(!is_quotation_convertible_at(
            "draft",
            None,
            "2026-12-28T12:00:00Z"
        ));
    }
}
