//! Server-authoritative promotion quoting (`sales.quotePromotions`).
//!
//! Mirrors `packages/server/src/application/sales/promotion-quote.ts` and
//! `packages/server/src/services/promotions.ts#quotePromotions` including
//! fresh-cart resolution, persisted-draft quoting, FEFO lot cursors,
//! recurring weekday/time-of-day windows, `percentage`/`fixed_amount`/`nxm`
//! stacking, tax component snapshots, and exact JS-compatible SHA-256 fingerprint.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Timelike, Utc, Weekday};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::audit::js_number;
use crate::companies::{get_pricing_settings, read_tenant_settings_json};
use crate::inventory_lots::{is_lot_expired_at, list_lots_for_product};
use crate::locale::{BusinessClockError, resolve_tenant_business_clock};
use crate::money::round_money;
use crate::sales_create::{
    CreateSaleError, round_quantity_12, split_line_tax, validate_fraction_policy,
};
use crate::{DbError, now_iso_utc};

pub const MAX_STACKED_PROMOTIONS: usize = 10;

#[derive(Debug)]
pub enum PromotionQuoteError {
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    NotFound {
        error_code: &'static str,
        message: String,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    /// A cart line the checkout itself would refuse.
    Cart(CreateSaleError),
    Db(DbError),
}

impl From<DbError> for PromotionQuoteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for PromotionQuoteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

impl From<CreateSaleError> for PromotionQuoteError {
    fn from(value: CreateSaleError) -> Self {
        Self::Cart(value)
    }
}

impl From<BusinessClockError> for PromotionQuoteError {
    fn from(value: BusinessClockError) -> Self {
        match value {
            BusinessClockError::Db(e) => Self::Db(e),
            BusinessClockError::InvalidTimezone => Self::BadRequest {
                error_code: "BUSINESS_CLOCK_INVALID_TIMEZONE",
                message: "Tenant timezone is invalid".to_string(),
                details: None,
            },
            BusinessClockError::StaleLocale | BusinessClockError::StaleBusinessDate => {
                Self::Conflict {
                    error_code: "BUSINESS_CLOCK_STALE",
                    message: "Business clock is out of sync".to_string(),
                    details: None,
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct QuoteFreshItemInput {
    pub product_id: String,
    pub unit_id: String,
    pub quantity: f64,
    pub unit_price: f64,
    pub discount: f64,
    pub tax_rate: Option<f64>,
    pub tax_components: Option<Vec<String>>,
    pub serial_ids: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct QuoteFreshArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub customer_id: Option<&'a str>,
    pub price_tier: Option<i64>,
    pub items: &'a [QuoteFreshItemInput],
    pub discount_amount: f64,
}

#[derive(Debug, Clone)]
pub struct QuoteDraftArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub sale_id: &'a str,
    pub customer_id: Option<Option<&'a str>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotedTaxComponent {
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
pub struct AppliedPromotionSnapshotDto {
    pub promotion_id: String,
    pub promotion_version: i64,
    pub name: String,
    pub discount_pct: f64,
    pub discount_amount: f64,
    pub priority: i64,
    pub combinable: bool,
    pub position: usize,
    pub source: String,
    pub source_lot_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromotionPricedLineDto {
    pub line_key: String,
    pub product_id: String,
    pub manual_discount_rate: f64,
    pub effective_discount_rate: f64,
    pub line_base: f64,
    pub line_tax: f64,
    pub line_total: f64,
    pub tax_components: Vec<QuotedTaxComponent>,
    pub promotion_discount_amount: f64,
    pub promotions: Vec<AppliedPromotionSnapshotDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromotionCheckoutQuoteDto {
    pub fingerprint: String,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub total: f64,
    pub promotion_discount_amount: f64,
    pub lines: Vec<PromotionPricedLineDto>,
}

#[derive(Debug, Clone)]
struct TaxCompDef {
    component_key: String,
    vat_rate_id: Option<String>,
    tax_kind: String,
    tax_rate: f64,
    position: i64,
}

#[derive(Debug, Clone)]
struct FrozenLotAlloc {
    lot_id: String,
    quantity: f64,
    sellable: bool,
}

#[derive(Debug, Clone)]
struct FrozenTotals {
    line_base: f64,
    line_tax: f64,
    line_total: f64,
    components: Vec<QuotedTaxComponent>,
}

#[derive(Debug, Clone)]
struct PricingLine {
    line_key: String,
    product_id: String,
    category_id: Option<String>,
    quantity: f64,
    normalized_quantity: f64,
    unit_price: f64,
    manual_discount_rate: f64,
    tax_components: Vec<TaxCompDef>,
    tracks_lots: bool,
    lot_allocations: Option<Vec<FrozenLotAlloc>>,
    frozen_draft_totals: Option<FrozenTotals>,
}

#[derive(Debug, Clone)]
struct ActivePromoRow {
    id: String,
    name: String,
    rule_kind: String,
    discount_pct: f64,
    discount_amount: Option<f64>,
    buy_quantity: Option<i64>,
    pay_quantity: Option<i64>,
    site_id: Option<String>,
    product_id: Option<String>,
    category_id: Option<String>,
    customer_id: Option<String>,
    min_quantity: f64,
    schedule_days: Option<Vec<u8>>,
    schedule_start_time: Option<String>,
    schedule_end_time: Option<String>,
    priority: i64,
    combinable: bool,
    source: String,
    source_lot_id: Option<String>,
    version: i64,
    created_at: String,
}

fn normalize_rate(rate: f64) -> f64 {
    if !rate.is_finite() || rate <= 0.0 {
        return 0.0;
    }
    if rate >= 100.0 {
        return 100.0;
    }
    let rounded = ((rate + f64::EPSILON) * 1_000_000.0).round() / 1_000_000.0;
    if rounded == 0.0 { 0.0 } else { rounded }
}

fn js_num(v: f64) -> String {
    serde_json::Number::from_f64(v).map_or_else(|| "null".to_string(), |n| js_number(&n))
}

fn fingerprint_quote(
    lines: &[PromotionPricedLineDto],
    subtotal: f64,
    tax_amount: f64,
    total: f64,
    promotion_discount_amount: f64,
) -> String {
    // Manually format in the exact key order of TS `fingerprintQuote` so SHA-256 matches byte-for-byte.
    let mut out = String::with_capacity(512);
    out.push_str("{\"subtotal\":");
    out.push_str(&js_num(subtotal));
    out.push_str(",\"taxAmount\":");
    out.push_str(&js_num(tax_amount));
    out.push_str(",\"total\":");
    out.push_str(&js_num(total));
    out.push_str(",\"promotionDiscountAmount\":");
    out.push_str(&js_num(promotion_discount_amount));
    out.push_str(",\"lines\":[");
    for (idx, line) in lines.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str("{\"lineKey\":");
        out.push_str(&json!(line.line_key).to_string());
        out.push_str(",\"productId\":");
        out.push_str(&json!(line.product_id).to_string());
        out.push_str(",\"manualDiscountRate\":");
        out.push_str(&js_num(line.manual_discount_rate));
        out.push_str(",\"effectiveDiscountRate\":");
        out.push_str(&js_num(line.effective_discount_rate));
        out.push_str(",\"lineBase\":");
        out.push_str(&js_num(line.line_base));
        out.push_str(",\"lineTax\":");
        out.push_str(&js_num(line.line_tax));
        out.push_str(",\"lineTotal\":");
        out.push_str(&js_num(line.line_total));
        out.push_str(",\"promotions\":[");
        for (p_idx, p) in line.promotions.iter().enumerate() {
            if p_idx > 0 {
                out.push(',');
            }
            out.push_str("{\"id\":");
            out.push_str(&json!(p.promotion_id).to_string());
            out.push_str(",\"version\":");
            out.push_str(&p.promotion_version.to_string());
            out.push_str(",\"amount\":");
            out.push_str(&js_num(p.discount_amount));
            out.push('}');
        }
        out.push_str("]}");
    }
    out.push_str("]}");
    let digest = Sha256::digest(out.as_bytes());
    hex::encode(digest)
}

fn legacy_component(vat_rate_id: Option<String>, tax_kind: &str, tax_rate: f64) -> TaxCompDef {
    let key = match &vat_rate_id {
        Some(id) if !id.is_empty() => format!("vat:{id}"),
        _ => format!("legacy:{tax_kind}:{tax_rate:.6}"),
    };
    TaxCompDef {
        component_key: key,
        vat_rate_id,
        tax_kind: tax_kind.to_string(),
        tax_rate,
        position: 0,
    }
}

fn calc_tax_snapshots(
    components: &[TaxCompDef],
    unit_price: f64,
    quantity: f64,
    discount_percent: f64,
    price_includes_tax: bool,
) -> FrozenTotals {
    let total_rate: f64 = components.iter().map(|c| c.tax_rate).sum();
    let (line_base, line_tax, line_total, _) = split_line_tax(
        unit_price,
        quantity,
        discount_percent,
        total_rate,
        price_includes_tax,
    );
    let mut snaps: Vec<QuotedTaxComponent> = components
        .iter()
        .enumerate()
        .map(|(i, c)| QuotedTaxComponent {
            component_key: c.component_key.clone(),
            vat_rate_id: c.vat_rate_id.clone(),
            tax_kind: c.tax_kind.clone(),
            tax_rate: c.tax_rate,
            taxable_amount: line_base,
            tax_amount: round_money(line_base * (c.tax_rate / 100.0)),
            position: if c.position > 0 { c.position } else { i as i64 },
        })
        .collect();
    if !snaps.is_empty() {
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
    }
    FrozenTotals {
        line_base,
        line_tax,
        line_total,
        components: snaps,
    }
}

fn weekday_to_js_index(wd: Weekday) -> u8 {
    match wd {
        Weekday::Sun => 0,
        Weekday::Mon => 1,
        Weekday::Tue => 2,
        Weekday::Wed => 3,
        Weekday::Thu => 4,
        Weekday::Fri => 5,
        Weekday::Sat => 6,
    }
}

fn is_promotion_scheduled_at(rule: &ActivePromoRow, now_iso: &str, timezone: &str) -> bool {
    let has_days = rule.schedule_days.as_ref().is_some_and(|d| !d.is_empty());
    let start = rule.schedule_start_time.as_deref();
    let end = rule.schedule_end_time.as_deref();
    if !has_days && start.is_none() && end.is_none() {
        return true;
    }
    let Ok(parsed) = DateTime::parse_from_rfc3339(now_iso) else {
        return false;
    };
    let utc = parsed.with_timezone(&Utc);
    let tz: Tz = timezone.parse().unwrap_or(chrono_tz::UTC);
    let local = utc.with_timezone(&tz);
    let weekday = weekday_to_js_index(local.weekday());
    let day_allowed = |d: u8| match &rule.schedule_days {
        None => true,
        Some(days) if days.is_empty() => true,
        Some(days) => days.contains(&d),
    };
    if let (Some(s), Some(e)) = (start, end) {
        let hhmm = format!("{:02}:{:02}", local.hour(), local.minute());
        if s < e {
            return day_allowed(weekday) && hhmm.as_str() >= s && hhmm.as_str() < e;
        }
        if hhmm.as_str() >= s {
            return day_allowed(weekday);
        }
        if hhmm.as_str() < e {
            return day_allowed((weekday + 6) % 7);
        }
        return false;
    }
    day_allowed(weekday)
}

fn specificity(rule: &ActivePromoRow) -> i64 {
    (if rule.source_lot_id.is_some() {
        1_000
    } else {
        0
    }) + if rule.product_id.is_some() {
        100
    } else if rule.category_id.is_some() {
        80
    } else {
        0
    } + if rule.customer_id.is_some() { 20 } else { 0 }
        + if rule.site_id.is_some() { 10 } else { 0 }
}

fn select_combination(mut candidates: Vec<&ActivePromoRow>) -> Vec<&ActivePromoRow> {
    candidates.sort_by(|a, b| {
        b.priority
            .cmp(&a.priority)
            .then_with(|| specificity(b).cmp(&specificity(a)))
            .then_with(|| a.created_at.cmp(&b.created_at))
            .then_with(|| a.id.cmp(&b.id))
    });
    let Some(&first) = candidates.first() else {
        return Vec::new();
    };
    if !first.combinable {
        return vec![first];
    }
    let mut selected = vec![first];
    for &cand in &candidates[1..] {
        if !cand.combinable || selected.len() >= MAX_STACKED_PROMOTIONS {
            break;
        }
        selected.push(cand);
    }
    selected
}

fn resolve_sale_customer(
    conn: &Connection,
    tenant_id: &str,
    customer_id: Option<&str>,
) -> Result<(Option<String>, i64), PromotionQuoteError> {
    let Some(cid) = customer_id else {
        return Ok((None, 1));
    };
    let row: Option<(String, bool, String, i64)> = conn
        .query_row(
            "SELECT id, COALESCE(is_active, 1), COALESCE(privacy_status, 'active'), COALESCE(price_tier, 1)
             FROM customers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![cid, tenant_id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let Some((id, is_active, privacy_status, tier)) = row else {
        return Err(PromotionQuoteError::BadRequest {
            error_code: "SALE_CUSTOMER_INVALID",
            message: "Selected customer was not found, is inactive, or is privacy-restricted"
                .to_string(),
            details: None,
        });
    };
    if !is_active || privacy_status != "active" {
        return Err(PromotionQuoteError::BadRequest {
            error_code: "SALE_CUSTOMER_INVALID",
            message: "Selected customer was not found, is inactive, or is privacy-restricted"
                .to_string(),
            details: None,
        });
    }
    let resolved_tier = if (1..=3).contains(&tier) { tier } else { 1 };
    Ok((Some(id), resolved_tier))
}

#[allow(clippy::too_many_arguments)]
fn quote_lines_core(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    customer_id: Option<&str>,
    lines: &[PricingLine],
    price_includes_tax: bool,
    header_discount_amount: f64,
    now_iso: &str,
    business_date: Option<&str>,
    timezone: &str,
) -> Result<PromotionCheckoutQuoteDto, PromotionQuoteError> {
    let product_ids: Vec<String> = {
        let mut seen = HashSet::new();
        lines
            .iter()
            .filter(|l| seen.insert(l.product_id.clone()))
            .map(|l| l.product_id.clone())
            .collect()
    };
    let category_ids: Vec<String> = {
        let mut seen = HashSet::new();
        lines
            .iter()
            .filter_map(|l| {
                l.category_id
                    .as_ref()
                    .filter(|c| seen.insert((*c).clone()))
                    .cloned()
            })
            .collect()
    };

    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let business_type = settings
        .get("businessType")
        .and_then(Value::as_str)
        .unwrap_or("");

    // Load active candidate promotions for tenant + site + customer + time window.
    let mut stmt = conn.prepare(
        "SELECT id, name, COALESCE(rule_kind, 'percentage'), discount_pct, discount_amount,
                buy_quantity, pay_quantity, site_id, product_id, category_id, customer_id,
                min_quantity, schedule_days, schedule_start_time, schedule_end_time,
                priority, combinable, COALESCE(source, 'manual'), source_lot_id, version, created_at
         FROM promotions
         WHERE tenant_id = ?1
           AND status = 'active'
           AND (starts_at IS NULL OR starts_at <= ?2)
           AND (ends_at IS NULL OR ends_at > ?2)
           AND (site_id IS NULL OR site_id = ?3)
           AND (customer_id IS NULL OR (?4 IS NOT NULL AND customer_id = ?4))
         ORDER BY priority DESC, created_at ASC, id ASC",
    )?;
    let product_set: HashSet<&str> = product_ids.iter().map(String::as_str).collect();
    let category_set: HashSet<&str> = category_ids.iter().map(String::as_str).collect();

    let all_rules: Vec<ActivePromoRow> = stmt
        .query_map(params![tenant_id, now_iso, site_id, customer_id], |r| {
            let days_raw: Option<String> = r.get(12)?;
            let schedule_days = days_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Vec<u8>>(s).ok());
            Ok(ActivePromoRow {
                id: r.get(0)?,
                name: r.get(1)?,
                rule_kind: r.get(2)?,
                discount_pct: r.get(3)?,
                discount_amount: r.get(4)?,
                buy_quantity: r.get(5)?,
                pay_quantity: r.get(6)?,
                site_id: r.get(7)?,
                product_id: r.get(8)?,
                category_id: r.get(9)?,
                customer_id: r.get(10)?,
                min_quantity: r.get(11)?,
                schedule_days,
                schedule_start_time: r.get(13)?,
                schedule_end_time: r.get(14)?,
                priority: r.get(15)?,
                combinable: r.get::<_, i64>(16)? != 0,
                source: r.get(17)?,
                source_lot_id: r.get(18)?,
                version: r.get(19)?,
                created_at: r.get(20)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .filter(|rule| {
            let target_ok = (rule.product_id.is_none() && rule.category_id.is_none())
                || rule
                    .product_id
                    .as_deref()
                    .is_some_and(|p| product_set.contains(p))
                || rule
                    .category_id
                    .as_deref()
                    .is_some_and(|c| category_set.contains(c));
            target_ok && is_promotion_scheduled_at(rule, now_iso, timezone)
        })
        .collect();
    drop(stmt);

    let has_expiry_rule = all_rules.iter().any(|r| r.source == "expiry");
    let pharmacy_product_ids: HashSet<String> = if business_type == "pharmacy" {
        product_ids.iter().cloned().collect()
    } else if has_expiry_rule && !product_ids.is_empty() {
        let mut set = HashSet::new();
        for pid in &product_ids {
            let found: Option<String> = conn
                .query_row(
                    "SELECT product_id FROM pharmacy_product_profiles
                     WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
                    params![tenant_id, pid],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(p) = found {
                set.insert(p);
            }
        }
        set
    } else {
        HashSet::new()
    };

    // Virtual FEFO lot cursors for fresh lines.
    let mut lot_remainders: HashMap<String, f64> = HashMap::new();
    let mut lots_by_product: HashMap<String, Vec<String>> = HashMap::new();
    for line in lines {
        if !line.tracks_lots
            || line.lot_allocations.is_some()
            || lots_by_product.contains_key(&line.product_id)
        {
            continue;
        }
        let lots = list_lots_for_product(conn, tenant_id, site_id, &line.product_id, true)?;
        let mut ids = Vec::new();
        for lot in lots {
            if !is_lot_expired_at(lot.expires_at.as_deref(), now_iso, business_date) {
                lot_remainders.insert(lot.id.clone(), lot.on_hand);
                ids.push(lot.id);
            }
        }
        lots_by_product.insert(line.product_id.clone(), ids);
    }

    let mut selections: Vec<(&PricingLine, Vec<&ActivePromoRow>)> = Vec::with_capacity(lines.len());
    for line in lines {
        let frozen_lot = line.lot_allocations.as_ref().and_then(|allocs| {
            if allocs.len() == 1
                && allocs[0].sellable
                && allocs[0].quantity + 1e-9 >= line.normalized_quantity
            {
                Some(allocs[0].lot_id.as_str())
            } else {
                None
            }
        });
        let fefo_lots: &[String] = if line.lot_allocations.is_some() {
            &[]
        } else {
            lots_by_product
                .get(&line.product_id)
                .map(Vec::as_slice)
                .unwrap_or(&[])
        };
        let first_fefo = fefo_lots
            .iter()
            .find(|id| lot_remainders.get(*id).copied().unwrap_or(0.0) > 1e-9)
            .map(String::as_str);
        let qualifying_lot_id = frozen_lot.or(first_fefo);
        let first_lot_covers = frozen_lot.is_some()
            || first_fefo.is_some_and(|id| {
                lot_remainders.get(id).copied().unwrap_or(0.0) + 1e-9 >= line.normalized_quantity
            });

        let eligible: Vec<&ActivePromoRow> = all_rules
            .iter()
            .filter(|rule| {
                if let Some(rp) = rule.product_id.as_deref()
                    && rp != line.product_id
                {
                    return false;
                }
                if let Some(rc) = rule.category_id.as_deref()
                    && line.category_id.as_deref() != Some(rc)
                {
                    return false;
                }
                if line.quantity + 1e-9 < rule.min_quantity {
                    return false;
                }
                if rule.rule_kind == "nxm" {
                    let (Some(buy), Some(pay)) = (rule.buy_quantity, rule.pay_quantity) else {
                        return false;
                    };
                    if buy <= pay || ((line.quantity + 1e-9).floor() as i64) < buy {
                        return false;
                    }
                }
                if rule.rule_kind == "fixed_amount"
                    && !rule.discount_amount.is_some_and(|a| a > 0.0)
                {
                    return false;
                }
                if rule.source == "expiry" {
                    if pharmacy_product_ids.contains(&line.product_id) {
                        return false;
                    }
                    if !line.tracks_lots || rule.source_lot_id.is_none() {
                        return false;
                    }
                    if !first_lot_covers || qualifying_lot_id != rule.source_lot_id.as_deref() {
                        return false;
                    }
                }
                true
            })
            .collect();
        let selected = select_combination(eligible);
        selections.push((line, selected));

        if line.lot_allocations.is_none() {
            let mut remaining = line.normalized_quantity;
            for lot_id in fefo_lots {
                if remaining <= 1e-9 {
                    break;
                }
                let avail = lot_remainders.get(lot_id).copied().unwrap_or(0.0);
                if avail <= 1e-9 {
                    continue;
                }
                let take = avail.min(remaining);
                lot_remainders.insert(lot_id.clone(), avail - take);
                remaining -= take;
            }
        }
    }

    // Proportional allocation of fixed_amount promotions across eligible lines.
    let mut fixed_shares: HashMap<&str, Vec<f64>> = HashMap::new();
    for rule in &all_rules {
        if rule.rule_kind != "fixed_amount" {
            continue;
        }
        let Some(amount_raw) = rule.discount_amount else {
            continue;
        };
        if amount_raw <= 0.0 {
            continue;
        }
        let weights: Vec<f64> = selections
            .iter()
            .map(|(line, selected)| {
                if selected.iter().any(|c| c.id == rule.id) {
                    calc_tax_snapshots(
                        &line.tax_components,
                        line.unit_price,
                        line.quantity,
                        normalize_rate(line.manual_discount_rate),
                        price_includes_tax,
                    )
                    .line_total
                    .max(0.0)
                } else {
                    0.0
                }
            })
            .collect();
        let weight_total: f64 = weights.iter().sum();
        if weight_total <= 0.0 {
            continue;
        }
        let amount = round_money(amount_raw);
        let last_idx = weights.iter().rposition(|&w| w > 0.0);
        let mut allocated = 0.0_f64;
        let shares: Vec<f64> = weights
            .iter()
            .enumerate()
            .map(|(idx, &w)| {
                if w <= 0.0 {
                    return 0.0;
                }
                let share = if Some(idx) == last_idx {
                    round_money(amount - allocated)
                } else {
                    round_money((amount * w) / weight_total)
                };
                allocated = round_money(allocated + share);
                share
            })
            .collect();
        fixed_shares.insert(rule.id.as_str(), shares);
    }

    let mut subtotal = 0.0_f64;
    let mut tax_amount = 0.0_f64;
    let mut promotion_discount_amount = 0.0_f64;
    let mut priced_lines = Vec::with_capacity(selections.len());

    for (line_idx, (line, selected)) in selections.iter().enumerate() {
        let mut effective_rate = normalize_rate(line.manual_discount_rate);
        let mut before = if selected.is_empty()
            && let Some(frozen) = &line.frozen_draft_totals
        {
            frozen.clone()
        } else {
            calc_tax_snapshots(
                &line.tax_components,
                line.unit_price,
                line.quantity,
                effective_rate,
                price_includes_tax,
            )
        };
        let mut applications = Vec::new();
        for (position, rule) in selected.iter().enumerate() {
            let rule_rate_pct = if rule.rule_kind == "nxm" {
                let (Some(buy), Some(pay)) = (rule.buy_quantity, rule.pay_quantity) else {
                    continue;
                };
                let cycles = ((line.quantity + 1e-9) / (buy as f64)).floor();
                let free_units = cycles * ((buy - pay) as f64);
                if free_units <= 0.0 || line.quantity <= 0.0 {
                    continue;
                }
                (free_units / line.quantity) * 100.0
            } else if rule.rule_kind == "fixed_amount" {
                if before.line_total <= 0.0 {
                    continue;
                }
                let share = fixed_shares
                    .get(rule.id.as_str())
                    .and_then(|v| v.get(line_idx))
                    .copied()
                    .unwrap_or(0.0);
                let target_off = before.line_total.min(share);
                if target_off <= 0.0 {
                    continue;
                }
                (target_off / before.line_total) * 100.0
            } else {
                rule.discount_pct
            };
            let next_rate = normalize_rate(
                100.0 - ((100.0 - effective_rate) * (100.0 - rule_rate_pct)) / 100.0,
            );
            let after = calc_tax_snapshots(
                &line.tax_components,
                line.unit_price,
                line.quantity,
                next_rate,
                price_includes_tax,
            );
            let disc_amt = round_money((before.line_total - after.line_total).max(0.0));
            if disc_amt > 0.0 {
                let snap_pct = if rule.rule_kind == "percentage" {
                    rule.discount_pct
                } else {
                    round_money(rule_rate_pct).clamp(0.01, 100.0)
                };
                applications.push(AppliedPromotionSnapshotDto {
                    promotion_id: rule.id.clone(),
                    promotion_version: rule.version,
                    name: rule.name.clone(),
                    discount_pct: snap_pct,
                    discount_amount: disc_amt,
                    priority: rule.priority,
                    combinable: rule.combinable,
                    position,
                    source: rule.source.clone(),
                    source_lot_id: rule.source_lot_id.clone(),
                });
            }
            effective_rate = next_rate;
            before = after;
        }
        subtotal = round_money(subtotal + before.line_base);
        tax_amount = round_money(tax_amount + before.line_tax);
        let line_promo_disc = applications
            .iter()
            .fold(0.0_f64, |acc, p| round_money(acc + p.discount_amount));
        promotion_discount_amount = round_money(promotion_discount_amount + line_promo_disc);
        priced_lines.push(PromotionPricedLineDto {
            line_key: line.line_key.clone(),
            product_id: line.product_id.clone(),
            manual_discount_rate: normalize_rate(line.manual_discount_rate),
            effective_discount_rate: effective_rate,
            line_base: before.line_base,
            line_tax: before.line_tax,
            line_total: before.line_total,
            tax_components: before.components,
            promotion_discount_amount: line_promo_disc,
            promotions: applications,
        });
    }

    let header_disc = round_money(header_discount_amount);
    let total = round_money(subtotal + tax_amount - header_disc);
    if total < 0.0 {
        return Err(PromotionQuoteError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "Discounts exceed the quoted checkout total".to_string(),
            details: None,
        });
    }
    let fingerprint = fingerprint_quote(
        &priced_lines,
        subtotal,
        tax_amount,
        total,
        promotion_discount_amount,
    );
    Ok(PromotionCheckoutQuoteDto {
        fingerprint,
        subtotal,
        tax_amount,
        total,
        promotion_discount_amount,
        lines: priced_lines,
    })
}

fn load_product_tax_components(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
    fallback_vat_rate_id: Option<&str>,
    fallback_tax_kind: &str,
    fallback_tax_rate: f64,
) -> Result<Vec<TaxCompDef>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT ptc.component_key, ptc.vat_rate_id, ptc.tax_kind, ptc.tax_rate, ptc.position
         FROM product_tax_components ptc
         WHERE ptc.tenant_id = ?1 AND ptc.product_id = ?2
         ORDER BY ptc.position ASC, ptc.id ASC",
    )?;
    let rows: Vec<TaxCompDef> = stmt
        .query_map(params![tenant_id, product_id], |r| {
            let component_key: String = r.get(0)?;
            let vat_id: Option<String> = r.get(1)?;
            let kind: String = r.get(2)?;
            let rate: f64 = r.get(3)?;
            let pos: i64 = r.get(4)?;
            Ok(TaxCompDef {
                component_key,
                vat_rate_id: vat_id,
                tax_kind: kind,
                tax_rate: rate,
                position: pos,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if rows.is_empty() {
        Ok(vec![legacy_component(
            fallback_vat_rate_id.map(ToString::to_string),
            fallback_tax_kind,
            fallback_tax_rate,
        )])
    } else {
        Ok(rows)
    }
}

pub fn quote_fresh_sale_promotions(
    conn: &Connection,
    args: &QuoteFreshArgs<'_>,
) -> Result<PromotionCheckoutQuoteDto, PromotionQuoteError> {
    let (customer_id, customer_tier) =
        resolve_sale_customer(conn, args.tenant_id, args.customer_id)?;
    let _effective_tier = args.price_tier.unwrap_or(customer_tier);
    let clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let pricing = get_pricing_settings(conn, args.tenant_id)?;

    struct FreshProdRow {
        id: String,
        name: String,
        category_id: Option<String>,
        tax_rate: f64,
        tax_kind: String,
        vat_rate_id: Option<String>,
        is_active: bool,
        sell_by_fraction: bool,
        fraction_step: Option<f64>,
        fraction_minimum: Option<f64>,
        tracks_lots: bool,
        tracks_stock: bool,
        tracks_serials: bool,
    }

    let mut remaining_stock: HashMap<String, f64> = HashMap::new();
    let mut lines = Vec::with_capacity(args.items.len());
    for (idx, item) in args.items.iter().enumerate() {
        let prod: Option<FreshProdRow> = conn
            .query_row(
                "SELECT id, name, category_id, COALESCE(tax_rate, 0), COALESCE(tax_kind, 'iva'), vat_rate_id,
                        COALESCE(is_active, 1), COALESCE(sell_by_fraction, 0),
                        fraction_step, fraction_minimum, COALESCE(tracks_lots, 0),
                        tracks_stock, tracks_serials
                 FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![item.product_id, args.tenant_id],
                |r| {
                    Ok(FreshProdRow {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        category_id: r.get(2)?,
                        tax_rate: r.get(3)?,
                        tax_kind: r.get(4)?,
                        vat_rate_id: r.get(5)?,
                        is_active: r.get::<_, i64>(6)? != 0,
                        sell_by_fraction: r.get::<_, i64>(7)? != 0,
                        fraction_step: r.get(8)?,
                        fraction_minimum: r.get(9)?,
                        tracks_lots: r.get::<_, i64>(10)? != 0,
                        tracks_stock: r.get(11)?,
                        tracks_serials: r.get(12)?,
                    })
                },
            )
            .optional()?;
        let product_name = prod
            .as_ref()
            .map_or_else(|| item.product_id.clone(), |p| p.name.clone());
        let Some(FreshProdRow {
            id: prod_id,
            name: prod_name,
            category_id,
            tax_rate: prod_tax_rate,
            tax_kind: prod_tax_kind,
            vat_rate_id: prod_vat_rate_id,
            sell_by_fraction,
            fraction_step,
            fraction_minimum,
            tracks_lots,
            tracks_stock,
            tracks_serials,
            ..
        }) = prod.filter(|p| p.is_active)
        else {
            return Err(CreateSaleError::ProductInvalid {
                product_id: item.product_id.clone(),
                product_name,
            }
            .into());
        };

        let uxp_equiv: Option<f64> = conn
            .query_row(
                "SELECT uxp.equivalence
                 FROM unit_x_product uxp
                 INNER JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?3
                 WHERE uxp.product_id = ?1 AND uxp.unit_id = ?2 AND COALESCE(u.is_active, 1) = 1
                 LIMIT 1",
                params![prod_id, item.unit_id, args.tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(equivalence) = uxp_equiv else {
            return Err(CreateSaleError::UnitInvalid {
                product_id: prod_id,
                product_name: prod_name,
                unit_id: item.unit_id.clone(),
            }
            .into());
        };
        validate_fraction_policy(
            item.quantity,
            &prod_name,
            sell_by_fraction,
            fraction_step,
            fraction_minimum,
        )?;

        let normalized_quantity = round_quantity_12(item.quantity * equivalence);
        let unique_serials = item.serial_ids.iter().collect::<HashSet<_>>().len();
        if tracks_serials {
            if (equivalence - 1.0).abs() > 1e-9
                || normalized_quantity.fract() != 0.0
                || item.serial_ids.len() as f64 != normalized_quantity
                || unique_serials != item.serial_ids.len()
            {
                return Err(PromotionQuoteError::BadRequest {
                    error_code: "PRODUCT_SERIAL_SELECTION_REQUIRED",
                    message: "Select exactly one unique serial number per serialized base unit"
                        .to_string(),
                    details: Some(json!({
                        "productId": prod_id,
                        "requiredCount": normalized_quantity,
                        "selectedCount": unique_serials,
                    })),
                });
            }
        } else if unique_serials > 0 {
            return Err(PromotionQuoteError::BadRequest {
                error_code: "PRODUCT_SERIAL_SELECTION_NOT_ALLOWED",
                message: "Serial numbers were supplied for a product that does not track serials"
                    .to_string(),
                details: Some(json!({ "productId": prod_id })),
            });
        }
        if tracks_stock {
            let available = match remaining_stock.get(&prod_id) {
                Some(left) => *left,
                None => conn
                    .query_row(
                        "SELECT on_hand FROM inventory_balances
                         WHERE tenant_id = ?1 AND site_id = ?2 AND product_id = ?3 LIMIT 1",
                        params![args.tenant_id, args.site_id, prod_id],
                        |r| r.get(0),
                    )
                    .optional()?
                    .unwrap_or(0.0),
            };
            let left = round_quantity_12(available - normalized_quantity);
            if left < 0.0 {
                return Err(CreateSaleError::InsufficientStock {
                    product_name: prod_name,
                    available,
                    requested: normalized_quantity,
                }
                .into());
            }
            remaining_stock.insert(prod_id.clone(), left);
        }

        let catalog_components = load_product_tax_components(
            conn,
            args.tenant_id,
            &prod_id,
            prod_vat_rate_id.as_deref(),
            &prod_tax_kind,
            prod_tax_rate,
        )?;
        if let Some(ref req_ids) = item.tax_components {
            let mut seen = HashSet::new();
            let unique_ok = req_ids.iter().all(|id| seen.insert(id.as_str()));
            let catalog_ids: Vec<Option<&str>> = catalog_components
                .iter()
                .map(|c| c.vat_rate_id.as_deref())
                .collect();
            let matches = unique_ok
                && req_ids.len() == catalog_ids.len()
                && req_ids
                    .iter()
                    .zip(catalog_ids.iter())
                    .all(|(req, cat)| *cat == Some(req.as_str()));
            if !matches {
                return Err(PromotionQuoteError::BadRequest {
                    error_code: "TAX_COMPONENTS_INVALID",
                    message: "Submitted tax components do not match the ordered product catalog"
                        .to_string(),
                    details: Some(json!({ "productId": prod_id })),
                });
            }
        }
        let catalog_tax_rate: f64 = catalog_components.iter().map(|c| c.tax_rate).sum();
        let catalog_tax_kind = catalog_components[0].tax_kind.clone();
        let mut tax_components = catalog_components;
        if let Some(requested_rate) = item.tax_rate {
            if tax_components.len() > 1 && requested_rate != catalog_tax_rate {
                return Err(PromotionQuoteError::BadRequest {
                    error_code: "TAX_COMPONENTS_INVALID",
                    message:
                        "A legacy numeric override cannot replace a multi-component tax snapshot"
                            .to_string(),
                    details: Some(json!({ "productId": prod_id })),
                });
            }
            if (requested_rate - catalog_tax_rate).abs() > 1e-9 {
                let mut stmt = conn.prepare(
                    "SELECT rate FROM vat_rates
                     WHERE tenant_id = ?1 AND kind = ?2 AND COALESCE(is_active, 1) = 1",
                )?;
                let allowed_rates: Vec<f64> = stmt
                    .query_map(params![args.tenant_id, catalog_tax_kind], |r| r.get(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                if !allowed_rates
                    .iter()
                    .any(|r| (r - requested_rate).abs() <= 1e-9)
                {
                    return Err(PromotionQuoteError::BadRequest {
                        error_code: "TAX_RATE_KIND_INVALID",
                        message:
                            "The requested tax-rate override is not active for the product tax kind"
                                .to_string(),
                        details: Some(json!({
                            "productId": prod_id,
                            "taxKind": catalog_tax_kind,
                            "requestedTaxRate": requested_rate,
                            "allowedTaxRates": allowed_rates,
                        })),
                    });
                }
            }
            if tax_components.len() == 1 {
                tax_components[0].tax_rate = requested_rate;
            }
        }
        if matches!(clock.country_code.as_str(), "MX" | "CL") {
            let effective: Vec<&TaxCompDef> =
                tax_components.iter().filter(|c| c.tax_rate > 0.0).collect();
            let supported = effective.len() <= 1 && effective.iter().all(|c| c.tax_kind == "iva");
            if !supported {
                return Err(PromotionQuoteError::BadRequest {
                    error_code: "TAX_COMPONENTS_UNREPRESENTABLE",
                    message: format!(
                        "{} fiscal output cannot represent this tax component combination",
                        clock.country_code
                    ),
                    details: Some(json!({
                        "countryCode": clock.country_code,
                        "components": effective.iter().map(|c| json!({
                            "taxKind": c.tax_kind,
                            "taxRate": c.tax_rate,
                        })).collect::<Vec<_>>(),
                    })),
                });
            }
        }

        let effective_unit_price = round_money(item.unit_price);
        lines.push(PricingLine {
            line_key: format!("fresh:{idx}"),
            product_id: prod_id,
            category_id,
            quantity: item.quantity,
            normalized_quantity,
            unit_price: effective_unit_price,
            manual_discount_rate: round_money(item.discount),
            tax_components,
            tracks_lots,
            lot_allocations: None,
            frozen_draft_totals: None,
        });
    }

    quote_lines_core(
        conn,
        args.tenant_id,
        args.site_id,
        customer_id.as_deref(),
        &lines,
        pricing.price_includes_tax,
        args.discount_amount,
        &clock.now_iso,
        Some(&clock.business_date),
        &clock.timezone,
    )
}

pub fn quote_draft_sale_promotions(
    conn: &Connection,
    args: &QuoteDraftArgs<'_>,
) -> Result<PromotionCheckoutQuoteDto, PromotionQuoteError> {
    struct DraftSaleRow {
        id: String,
        status: String,
        suspended_at: Option<String>,
        customer_id: Option<String>,
        cash_session_id: Option<String>,
        discount_amount: f64,
    }
    let sale_row: Option<DraftSaleRow> = conn
        .query_row(
            "SELECT id, status, suspended_at, customer_id, cash_session_id, COALESCE(discount_amount, 0)
             FROM sales WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![args.tenant_id, args.sale_id],
            |r| {
                Ok(DraftSaleRow {
                    id: r.get(0)?,
                    status: r.get(1)?,
                    suspended_at: r.get(2)?,
                    customer_id: r.get(3)?,
                    cash_session_id: r.get(4)?,
                    discount_amount: r.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(DraftSaleRow {
        id: sale_id,
        status,
        suspended_at,
        customer_id: sale_customer_id,
        cash_session_id,
        discount_amount: header_discount,
    }) = sale_row
    else {
        return Err(PromotionQuoteError::NotFound {
            error_code: "SALE_NOT_FOUND",
            message: "Sale not found".to_string(),
        });
    };
    if status != "draft" || suspended_at.is_some() {
        return Err(PromotionQuoteError::BadRequest {
            error_code: "SALE_DRAFT_REQUIRED",
            message: "Only a resumed draft can be quoted for completion".to_string(),
            details: None,
        });
    }

    let eff_customer_raw = match args.customer_id {
        None => sale_customer_id.as_deref(),
        Some(explicit) => explicit,
    };
    let (customer_id, _) = resolve_sale_customer(conn, args.tenant_id, eff_customer_raw)?;

    let source_site_id: Option<String> = match cash_session_id.as_deref() {
        Some(cs_id) => conn
            .query_row(
                "SELECT site_id FROM cash_sessions WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![args.tenant_id, cs_id],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };
    let site_id = source_site_id.as_deref().unwrap_or(args.site_id);
    if site_id != args.site_id {
        return Err(PromotionQuoteError::Conflict {
            error_code: "SALE_DRAFT_SITE_MISMATCH",
            message: "Complete the draft at the site where its inventory was reserved".to_string(),
            details: Some(json!({
                "expectedSiteId": site_id,
                "actualSiteId": args.site_id,
            })),
        });
    }

    let clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now_iso = if clock.now_iso.is_empty() {
        now_iso_utc()
    } else {
        clock.now_iso.clone()
    };

    struct DraftItemRow {
        id: String,
        product_id: String,
        category_id: Option<String>,
        quantity: f64,
        unit_price: f64,
        unit_equivalence: f64,
        discount: f64,
        manual_discount_rate: Option<f64>,
        tax_kind: String,
        tax_rate: f64,
        tax_amount: f64,
        total: f64,
        tracks_lots: bool,
    }

    let mut stmt = conn.prepare(
        "SELECT si.id, si.product_id, p.category_id, si.quantity, si.unit_price,
                COALESCE(si.unit_equivalence, 1), COALESCE(si.discount, 0),
                si.manual_discount_rate, COALESCE(si.tax_kind, 'iva'),
                COALESCE(si.tax_rate, 0), COALESCE(si.tax_amount, 0), si.total,
                COALESCE(p.tracks_lots, 0)
         FROM sale_items si
         INNER JOIN products p ON p.id = si.product_id AND p.tenant_id = ?1
         WHERE si.sale_id = ?2
         ORDER BY si.id ASC",
    )?;
    let rows: Vec<DraftItemRow> = stmt
        .query_map(params![args.tenant_id, sale_id], |r| {
            Ok(DraftItemRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                category_id: r.get(2)?,
                quantity: r.get(3)?,
                unit_price: r.get(4)?,
                unit_equivalence: r.get(5)?,
                discount: r.get(6)?,
                manual_discount_rate: r.get(7)?,
                tax_kind: r.get(8)?,
                tax_rate: r.get(9)?,
                tax_amount: r.get(10)?,
                total: r.get(11)?,
                tracks_lots: r.get::<_, i64>(12)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    if rows.is_empty() {
        return Err(PromotionQuoteError::BadRequest {
            error_code: "SALE_WITHOUT_ITEMS",
            message: "Cannot quote a draft without line items".to_string(),
            details: None,
        });
    }

    let mut lines = Vec::with_capacity(rows.len());
    for row in rows {
        let mut comp_stmt = conn.prepare(
            "SELECT component_key, vat_rate_id, tax_kind, tax_rate, taxable_amount, tax_amount, position
             FROM sale_item_tax_components
             WHERE tenant_id = ?1 AND sale_item_id = ?2
             ORDER BY position ASC, id ASC",
        )?;
        let persisted_comps: Vec<QuotedTaxComponent> = comp_stmt
            .query_map(params![args.tenant_id, row.id], |r| {
                Ok(QuotedTaxComponent {
                    component_key: r.get(0)?,
                    vat_rate_id: r.get(1)?,
                    tax_kind: r.get(2)?,
                    tax_rate: r.get(3)?,
                    taxable_amount: r.get(4)?,
                    tax_amount: r.get(5)?,
                    position: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(comp_stmt);

        let mut lot_stmt = conn.prepare(
            "SELECT sil.lot_id, sil.quantity, il.status, il.expires_at
             FROM sale_item_lots sil
             INNER JOIN inventory_lots il ON il.id = sil.lot_id AND il.tenant_id = ?1
             WHERE sil.tenant_id = ?1 AND sil.sale_item_id = ?2
             ORDER BY sil.id ASC",
        )?;
        let lot_allocs: Vec<FrozenLotAlloc> = lot_stmt
            .query_map(params![args.tenant_id, row.id], |r| {
                let lot_id: String = r.get(0)?;
                let quantity: f64 = r.get(1)?;
                let st: String = r.get(2)?;
                let expires_at: Option<String> = r.get(3)?;
                let sellable = (st == "active" || st == "depleted")
                    && !is_lot_expired_at(
                        expires_at.as_deref(),
                        &now_iso,
                        Some(&clock.business_date),
                    );
                Ok(FrozenLotAlloc {
                    lot_id,
                    quantity,
                    sellable,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        drop(lot_stmt);

        let line_base = round_money(row.total - row.tax_amount);
        let (tax_defs, frozen_comps) = if persisted_comps.is_empty() {
            let leg = legacy_component(None, &row.tax_kind, row.tax_rate);
            let snap = QuotedTaxComponent {
                component_key: leg.component_key.clone(),
                vat_rate_id: None,
                tax_kind: leg.tax_kind.clone(),
                tax_rate: leg.tax_rate,
                taxable_amount: line_base,
                tax_amount: row.tax_amount,
                position: 0,
            };
            (vec![leg], vec![snap])
        } else {
            let defs = persisted_comps
                .iter()
                .map(|c| TaxCompDef {
                    component_key: c.component_key.clone(),
                    vat_rate_id: c.vat_rate_id.clone(),
                    tax_kind: c.tax_kind.clone(),
                    tax_rate: c.tax_rate,
                    position: c.position,
                })
                .collect();
            (defs, persisted_comps)
        };

        lines.push(PricingLine {
            line_key: format!("draft:{}", row.id),
            product_id: row.product_id,
            category_id: row.category_id,
            quantity: row.quantity,
            normalized_quantity: round_quantity_12(row.quantity * row.unit_equivalence),
            unit_price: row.unit_price,
            manual_discount_rate: row.manual_discount_rate.unwrap_or(row.discount),
            tax_components: tax_defs,
            tracks_lots: row.tracks_lots,
            lot_allocations: Some(lot_allocs),
            frozen_draft_totals: Some(FrozenTotals {
                line_base,
                line_tax: row.tax_amount,
                line_total: row.total,
                components: frozen_comps,
            }),
        });
    }

    let pricing = get_pricing_settings(conn, args.tenant_id)?;
    quote_lines_core(
        conn,
        args.tenant_id,
        site_id,
        customer_id.as_deref(),
        &lines,
        pricing.price_includes_tax,
        header_discount,
        &now_iso,
        Some(&clock.business_date),
        &clock.timezone,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_formats_tiny_rates_like_json_stringify() {
        let line = PromotionPricedLineDto {
            line_key: "fresh:0".into(),
            product_id: "p1".into(),
            manual_discount_rate: 0.0,
            effective_discount_rate: 0.000005,
            line_base: 19_999_999.0,
            line_tax: 0.0,
            line_total: 19_999_999.0,
            tax_components: Vec::new(),
            promotion_discount_amount: 1.0,
            promotions: vec![AppliedPromotionSnapshotDto {
                promotion_id: "promo-1".into(),
                promotion_version: 1,
                name: "Promo".into(),
                discount_pct: 0.0,
                discount_amount: 1.0,
                priority: 0,
                combinable: false,
                position: 0,
                source: "manual".into(),
                source_lot_id: None,
            }],
        };
        // SHA-256 of the JSON.stringify payload Fastify's fingerprintQuote hashes.
        assert_eq!(
            fingerprint_quote(&[line], 19_999_999.0, 0.0, 19_999_999.0, 1.0),
            "2a773e3a924bc64a07c3c7fd096ac08c2278c0001c31d0d052a9fb26593eaa2b"
        );
    }
}
