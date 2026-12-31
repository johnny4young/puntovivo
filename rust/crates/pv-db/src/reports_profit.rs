//! Profit / margin and valued inventory shrinkage report repository.
//! Mirrors `packages/server/src/services/reports/profit-margin.ts`,
//! `packages/server/src/services/reports/profit-shrinkage.ts`, and
//! `packages/server/src/trpc/routers/reports/profit.ts`.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, NaiveDate, SecondsFormat, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use serde::Serialize;
use serde_json::Value;

use crate::dashboard::{parse_supported_timezone, resolve_utc_day_window};
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::{DbError, DbPool, ensure_tenant_site};

fn round_quantity(value: f64) -> f64 {
    crate::inventory_write::round_quantity(value, 3)
}

pub const PROFIT_MARGIN_MAX_RANGE_DAYS: i64 = 366;
const SALE_BATCH_SIZE: usize = 500;
const TOP_SHRINKAGE_PRODUCTS_LIMIT: usize = 10;

const PAYMENT_METHOD_ORDER: &[&str] = &[
    "cash",
    "card",
    "transfer",
    "credit",
    "loyalty",
    "store_credit",
    "other",
];

#[derive(Debug)]
pub enum ProfitReportError {
    InvalidCalendarDay,
    TenantTimezoneInvalid,
    SiteNotFound,
    Db(DbError),
}

impl From<DbError> for ProfitReportError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for ProfitReportError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

/// Checks `tenants.settings.cashClose.allowManagersProfitInDayClose` (default false).
pub fn is_manager_profit_report_allowed(
    conn: &Connection,
    tenant_id: &str,
) -> Result<bool, DbError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let parsed: Value = raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null);
    Ok(parsed
        .get("cashClose")
        .and_then(|cc| cc.get("allowManagersProfitInDayClose"))
        .and_then(Value::as_bool)
        .unwrap_or(false))
}

#[derive(Debug, Clone)]
pub struct ProfitMarginQueryInput {
    pub from_date: Option<String>,
    pub to_date: Option<String>,
    pub from_day: Option<String>,
    pub to_day: Option<String>,
    pub site_id: Option<String>,
    pub payment_method: Option<String>,
    pub limit: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfitMarginReportSummary {
    pub revenue: f64,
    pub cogs: f64,
    pub cogs_from_lots: f64,
    pub cogs_from_snapshot: f64,
    pub gross_profit: f64,
    pub gross_margin_pct: f64,
    pub fees: f64,
    pub net_profit: f64,
    pub net_margin_pct: f64,
    pub sales_count: usize,
    pub line_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfitMarginProductRow {
    pub product_id: String,
    pub name: String,
    pub sku: String,
    pub quantity: f64,
    pub revenue: f64,
    pub cogs: f64,
    pub gross_profit: f64,
    pub gross_margin_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfitMarginPaymentMethodRow {
    pub method: String,
    pub sales_count: usize,
    pub revenue: f64,
    pub cogs: f64,
    pub gross_profit: f64,
    pub gross_margin_pct: f64,
    pub fees: f64,
    pub net_profit: f64,
    pub net_margin_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfitMarginPaymentChannelRow {
    pub channel_key: String,
    pub method: String,
    pub channel_label: Option<String>,
    pub transfer_destination_id: Option<String>,
    pub sales_count: usize,
    pub revenue: f64,
    pub cogs: f64,
    pub gross_profit: f64,
    pub gross_margin_pct: f64,
    pub fees: f64,
    pub net_profit: f64,
    pub net_margin_pct: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryShrinkageReasonRow {
    pub reason: &'static str,
    pub movement_count: usize,
    pub unvalued_movement_count: usize,
    pub quantity: f64,
    pub cost: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryShrinkageProductRow {
    pub product_id: String,
    pub name: String,
    pub sku: String,
    pub unit_abbreviation: Option<String>,
    pub movement_count: usize,
    pub unvalued_movement_count: usize,
    pub quantity: f64,
    pub cost: f64,
    pub primary_reason: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfitMarginInventoryShrinkage {
    pub total_cost: f64,
    pub total_movements: usize,
    pub unvalued_movement_count: usize,
    pub commercial_gross_profit: f64,
    pub commercial_gross_margin_pct: f64,
    pub net_merchandise_profit: f64,
    pub net_merchandise_margin_pct: f64,
    pub by_reason: Vec<InventoryShrinkageReasonRow>,
    pub top_products: Vec<InventoryShrinkageProductRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfitMarginReport {
    pub summary: ProfitMarginReportSummary,
    pub products: Vec<ProfitMarginProductRow>,
    pub product_count: usize,
    pub losing_products: Vec<ProfitMarginProductRow>,
    pub losing_product_count: usize,
    pub by_payment_method: Vec<ProfitMarginPaymentMethodRow>,
    pub by_payment_channel: Vec<ProfitMarginPaymentChannelRow>,
    pub inventory_shrinkage: ProfitMarginInventoryShrinkage,
}

fn margin_pct(profit: f64, revenue: f64) -> f64 {
    if revenue <= 0.0 {
        0.0
    } else {
        round_money((profit / revenue) * 100.0)
    }
}

fn method_rank(method: &str) -> usize {
    PAYMENT_METHOD_ORDER
        .iter()
        .position(|&m| m == method)
        .unwrap_or(99)
}

#[derive(Debug, Clone)]
struct ChannelMeta {
    channel_key: String,
    method: String,
    channel_label: Option<String>,
    transfer_destination_id: Option<String>,
}

#[derive(Debug, Clone)]
struct ChannelWeight {
    meta: ChannelMeta,
    weight: f64,
}

#[derive(Debug, Clone)]
struct SaleChannelBase {
    meta: ChannelMeta,
    amount: f64,
    fee_amount: f64,
}

fn resolve_channel_meta(
    method: &str,
    transfer_destination_id: Option<&str>,
    transfer_destination_label: Option<&str>,
) -> ChannelMeta {
    let trimmed_label = transfer_destination_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let dest_id = transfer_destination_id
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    if method == "transfer" && (dest_id.is_some() || trimmed_label.is_some()) {
        let channel_key = if let Some(ref did) = dest_id {
            format!("transfer:dest:{did}")
        } else {
            format!("transfer:label:{}", trimmed_label.as_deref().unwrap_or(""))
        };
        return ChannelMeta {
            channel_key,
            method: "transfer".to_string(),
            channel_label: trimmed_label,
            transfer_destination_id: dest_id,
        };
    }
    ChannelMeta {
        channel_key: method.to_string(),
        method: method.to_string(),
        channel_label: None,
        transfer_destination_id: None,
    }
}

fn allocate_amount(total_amount: f64, entries: &[(String, f64)]) -> HashMap<String, f64> {
    let mut result = HashMap::new();
    if entries.is_empty() || total_amount == 0.0 {
        return result;
    }
    let total_weight = entries
        .iter()
        .fold(0.0, |sum, (_, w)| round_money(sum + *w));
    if total_weight <= 0.0 {
        return result;
    }
    let mut cumulative_weight = 0.0;
    let mut allocated = 0.0;
    let last_idx = entries.len() - 1;
    for (i, (key, weight)) in entries.iter().enumerate() {
        cumulative_weight = round_money(cumulative_weight + *weight);
        let target = if i == last_idx {
            total_amount
        } else {
            round_money((total_amount * cumulative_weight) / total_weight)
        };
        let share = round_money(target - allocated);
        if share != 0.0 {
            let cur = result.get(key).copied().unwrap_or(0.0);
            result.insert(key.clone(), round_money(cur + share));
        }
        allocated = target;
    }
    result
}

fn allocate_quantity(total_qty: f64, entries: &[(String, f64)]) -> HashMap<String, f64> {
    let mut result = HashMap::new();
    if entries.is_empty() || total_qty == 0.0 {
        return result;
    }
    let total_weight = entries
        .iter()
        .fold(0.0, |sum, (_, w)| round_money(sum + *w));
    if total_weight <= 0.0 {
        return result;
    }
    let mut cumulative_weight = 0.0;
    let mut allocated = 0.0;
    let last_idx = entries.len() - 1;
    for (i, (key, weight)) in entries.iter().enumerate() {
        cumulative_weight = round_money(cumulative_weight + *weight);
        let target = if i == last_idx {
            total_qty
        } else {
            round_quantity((total_qty * cumulative_weight) / total_weight)
        };
        let share = round_quantity(target - allocated);
        if share != 0.0 {
            let cur = result.get(key).copied().unwrap_or(0.0);
            result.insert(key.clone(), round_quantity(cur + share));
        }
        allocated = target;
    }
    result
}

#[derive(Default)]
struct ReturnAllocBucket {
    by_channel: HashMap<String, f64>,
    by_method_fallback: HashMap<String, f64>,
}

fn compute_remaining_channels(
    base_channels: &[SaleChannelBase],
    allocations: Option<&ReturnAllocBucket>,
) -> (Vec<ChannelWeight>, HashMap<String, f64>) {
    let mut remaining_by_key: HashMap<String, f64> = HashMap::new();
    for ch in base_channels {
        remaining_by_key.insert(ch.meta.channel_key.clone(), ch.amount);
    }

    if let Some(alloc) = allocations {
        for (channel_key, refunded) in &alloc.by_channel {
            let cur = remaining_by_key.get(channel_key).copied().unwrap_or(0.0);
            let next = round_money(cur - *refunded);
            remaining_by_key.insert(channel_key.clone(), if next > 0.0 { next } else { 0.0 });
        }
        for (method, refunded) in &alloc.by_method_fallback {
            if *refunded <= 0.0 {
                continue;
            }
            let method_channels: Vec<(String, f64)> = base_channels
                .iter()
                .filter(|ch| ch.meta.method == *method)
                .filter_map(|ch| {
                    let w = remaining_by_key
                        .get(&ch.meta.channel_key)
                        .copied()
                        .unwrap_or(0.0);
                    (w > 0.0).then_some((ch.meta.channel_key.clone(), w))
                })
                .collect();
            let splits = allocate_amount(*refunded, &method_channels);
            for (channel_key, share) in splits {
                let cur = remaining_by_key.get(&channel_key).copied().unwrap_or(0.0);
                let next = round_money(cur - share);
                remaining_by_key.insert(channel_key, if next > 0.0 { next } else { 0.0 });
            }
        }
    }

    let mut weights = Vec::new();
    let mut fees_by_channel = HashMap::new();
    for ch in base_channels {
        let remaining = round_money(
            remaining_by_key
                .get(&ch.meta.channel_key)
                .copied()
                .unwrap_or(0.0),
        );
        if remaining > 0.0 {
            weights.push(ChannelWeight {
                meta: ch.meta.clone(),
                weight: remaining,
            });
        }
        if ch.fee_amount > 0.0 && ch.amount > 0.0 && remaining > 0.0 {
            let scaled_fee = if remaining >= ch.amount {
                ch.fee_amount
            } else {
                round_money((ch.fee_amount * remaining) / ch.amount)
            };
            if scaled_fee > 0.0 {
                fees_by_channel.insert(ch.meta.channel_key.clone(), scaled_fee);
            }
        }
    }

    if weights.is_empty() {
        weights = base_channels
            .iter()
            .map(|ch| ChannelWeight {
                meta: ch.meta.clone(),
                weight: ch.amount,
            })
            .collect();
    }
    (weights, fees_by_channel)
}

struct EventSlice {
    from: String,
    to: String,
    exclusive: bool,
}

fn split_into_monthly_slices(from_iso: &str, to_iso: &str, exclusive: bool) -> Vec<EventSlice> {
    let Ok(to_dt) = DateTime::parse_from_rfc3339(to_iso) else {
        return vec![EventSlice {
            from: from_iso.to_string(),
            to: to_iso.to_string(),
            exclusive,
        }];
    };
    let to_utc = to_dt.with_timezone(&Utc);
    let mut slices = Vec::new();
    let mut cur_from = from_iso.to_string();
    for _ in 0..24 {
        let Ok(start_dt) = DateTime::parse_from_rfc3339(&cur_from) else {
            break;
        };
        let start_utc = start_dt.with_timezone(&Utc);
        let (next_year, next_month) = if start_utc.month() == 12 {
            (start_utc.year() + 1, 1)
        } else {
            (start_utc.year(), start_utc.month() + 1)
        };
        let Some(next_dt) = Utc
            .with_ymd_and_hms(next_year, next_month, 1, 0, 0, 0)
            .single()
        else {
            break;
        };
        if !(next_dt < to_utc) {
            slices.push(EventSlice {
                from: cur_from,
                to: to_iso.to_string(),
                exclusive,
            });
            return slices;
        }
        let next_iso = next_dt.to_rfc3339_opts(SecondsFormat::Millis, true);
        slices.push(EventSlice {
            from: cur_from,
            to: next_iso.clone(),
            exclusive: true,
        });
        cur_from = next_iso;
    }
    slices.push(EventSlice {
        from: cur_from,
        to: to_iso.to_string(),
        exclusive,
    });
    slices
}

struct ChannelAccumulator {
    meta: ChannelMeta,
    sales_ids: HashSet<String>,
    revenue: f64,
    cogs: f64,
    fees: f64,
}

#[derive(Default)]
struct ProfitAccumulator {
    per_channel: HashMap<String, ChannelAccumulator>,
    per_product: HashMap<String, ProfitMarginProductRow>,
    summary_sale_ids: HashSet<String>,
    total_revenue: f64,
    total_cogs_from_lots: f64,
    total_cogs_from_snapshot: f64,
    total_fees: f64,
    remaining_line_count: usize,
}

fn find_eligible_sale_ids(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    as_of: &str,
    slice: &EventSlice,
) -> Result<Vec<String>, DbError> {
    let op = if slice.exclusive { "<" } else { "<=" };
    let completed_at = "COALESCE(s.checkout_completed_at, s.created_at)";
    let sale_in_force = "(s.status = 'completed' OR (s.status = 'voided' AND EXISTS (
        SELECT 1 FROM audit_logs vl
        WHERE vl.tenant_id = s.tenant_id
          AND vl.action = 'sale.void'
          AND vl.resource_type = 'sale'
          AND vl.resource_id = s.id
          AND vl.created_at > ?4
    )))";

    let mut p = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(slice.from.clone()),
        SqlValue::Text(slice.to.clone()),
        SqlValue::Text(as_of.to_string()),
    ];
    let site_clause = if let Some(sid) = site_id {
        p.push(SqlValue::Text(sid.to_string()));
        format!(
            " AND EXISTS (SELECT 1 FROM cash_sessions cs WHERE cs.id = s.cash_session_id AND cs.tenant_id = ?1 AND cs.site_id = ?{})",
            p.len()
        )
    } else {
        String::new()
    };

    let mut ids = HashSet::new();

    let mut stmt1 = conn.prepare(&format!(
        "SELECT s.id FROM sales s
         WHERE s.tenant_id = ?1
           AND {sale_in_force}
           AND {completed_at} >= ?2
           AND {completed_at} {op} ?3
           {site_clause}"
    ))?;
    let rows1 = stmt1
        .query_map(params_from_iter(p.iter()), |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    ids.extend(rows1);

    let mut stmt2 = conn.prepare(&format!(
        "SELECT s.id FROM sale_returns sr
         INNER JOIN sales s ON sr.sale_id = s.id
         WHERE s.tenant_id = ?1
           AND {sale_in_force}
           AND {completed_at} {op} ?3
           AND sr.tenant_id = ?1
           AND sr.created_at >= ?2
           AND sr.created_at {op} ?3
           {site_clause}"
    ))?;
    let rows2 = stmt2
        .query_map(params_from_iter(p.iter()), |r| r.get::<_, String>(0))?
        .collect::<Result<Vec<_>, _>>()?;
    ids.extend(rows2);

    let mut sorted: Vec<String> = ids.into_iter().collect();
    sorted.sort();
    Ok(sorted)
}

#[allow(clippy::too_many_arguments)]
fn accumulate_sales_batch(
    conn: &Connection,
    tenant_id: &str,
    from_date: &str,
    to_date: &str,
    to_date_exclusive: bool,
    as_of: &str,
    payment_method: Option<&str>,
    sale_ids: &[String],
    acc: &mut ProfitAccumulator,
) -> Result<(), DbError> {
    if sale_ids.is_empty() {
        return Ok(());
    }
    let batch_json = serde_json::to_string(sale_ids).unwrap_or_else(|_| "[]".to_string());
    let upper_op = if to_date_exclusive { "<" } else { "<=" };
    let sale_in_force = "(s.status = 'completed' OR (s.status = 'voided' AND EXISTS (
        SELECT 1 FROM audit_logs vl
        WHERE vl.tenant_id = s.tenant_id
          AND vl.action = 'sale.void'
          AND vl.resource_type = 'sale'
          AND vl.resource_id = s.id
          AND vl.created_at > ?3
    )))";

    struct RawLine {
        sale_item_id: String,
        sale_id: String,
        product_id: String,
        name: String,
        sku: String,
        original_quantity: f64,
        unit_equivalence: f64,
        total: f64,
        tax_amount: f64,
        discount_amount: f64,
        sale_total: f64,
        sale_payment_method: String,
        sale_payment_status: String,
        completed_at: String,
        cost_at_sale: f64,
        cogs_cost_cents: Option<i64>,
    }

    let mut line_stmt = conn.prepare(&format!(
        "SELECT si.id, si.sale_id, si.product_id, p.name, p.sku,
                si.quantity, si.unit_equivalence, si.total, si.tax_amount,
                COALESCE(s.discount_amount, 0), s.total, s.payment_method, s.payment_status,
                COALESCE(s.checkout_completed_at, s.created_at) AS completed_at,
                si.cost_at_sale, si.cogs_cost_cents
         FROM (SELECT value AS id FROM json_each(?1)) AS batch_sale
         CROSS JOIN sales s
         CROSS JOIN sale_items si
         INNER JOIN products p ON si.product_id = p.id AND p.tenant_id = ?2
         WHERE s.id = batch_sale.id
           AND s.tenant_id = ?2
           AND {sale_in_force}
           AND si.sale_id = s.id
         ORDER BY s.id ASC, si.id ASC"
    ))?;
    let lines: Vec<RawLine> = line_stmt
        .query_map(params![&batch_json, tenant_id, as_of], |r| {
            Ok(RawLine {
                sale_item_id: r.get(0)?,
                sale_id: r.get(1)?,
                product_id: r.get(2)?,
                name: r.get(3)?,
                sku: r.get(4)?,
                original_quantity: r.get(5)?,
                unit_equivalence: r.get(6)?,
                total: r.get(7)?,
                tax_amount: r.get(8)?,
                discount_amount: r.get(9)?,
                sale_total: r.get(10)?,
                sale_payment_method: r.get(11)?,
                sale_payment_status: r.get(12)?,
                completed_at: r.get(13)?,
                cost_at_sale: r.get(14)?,
                cogs_cost_cents: r.get(15)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut lot_stmt = conn.prepare(&format!(
        "SELECT sil.sale_item_id,
                COALESCE(SUM(COALESCE(sil.total_cost_cents / 100.0, sil.quantity * sil.unit_cost)), 0)
         FROM (SELECT value AS id FROM json_each(?1)) AS batch_sale
         CROSS JOIN sales s
         CROSS JOIN sale_items si
         CROSS JOIN sale_item_lots sil
         WHERE s.id = batch_sale.id
           AND s.tenant_id = ?2
           AND {sale_in_force}
           AND si.sale_id = s.id
           AND sil.sale_item_id = si.id
           AND +sil.tenant_id = ?2
         GROUP BY sil.sale_item_id"
    ))?;
    let mut lot_cost_by_item: HashMap<String, f64> = HashMap::new();
    for row in lot_stmt.query_map(params![&batch_json, tenant_id, as_of], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (id, cost) = row?;
        lot_cost_by_item.insert(id, cost);
    }

    struct RawReturn {
        id: String,
        sale_id: String,
        sale_item_id: String,
        created_at: String,
        discount_amount: f64,
        base_quantity: f64,
        total: f64,
        tax_amount: f64,
        cost_amount: f64,
    }
    let mut ret_stmt = conn.prepare(&format!(
        "SELECT sr.id, sr.sale_id, sri.sale_item_id, sr.created_at,
                sr.discount_amount, sri.base_quantity, sri.total, sri.tax_amount, sri.cost_amount
         FROM (SELECT value AS id FROM json_each(?1)) AS batch_sale
         CROSS JOIN sales s
         CROSS JOIN sale_returns sr
         CROSS JOIN sale_return_items sri
         INNER JOIN sale_items si
           ON sri.sale_item_id = si.id
          AND si.sale_id = sr.sale_id
          AND si.product_id = sri.product_id
         WHERE s.id = batch_sale.id
           AND s.tenant_id = ?2
           AND {sale_in_force}
           AND sr.sale_id = s.id
           AND +sr.tenant_id = ?2
           AND sr.created_at {upper_op} ?4
           AND sri.sale_return_id = sr.id
           AND sri.tenant_id = ?2"
    ))?;
    let returns: Vec<RawReturn> = ret_stmt
        .query_map(params![&batch_json, tenant_id, as_of, to_date], |r| {
            Ok(RawReturn {
                id: r.get(0)?,
                sale_id: r.get(1)?,
                sale_item_id: r.get(2)?,
                created_at: r.get(3)?,
                discount_amount: r.get(4)?,
                base_quantity: r.get(5)?,
                total: r.get(6)?,
                tax_amount: r.get(7)?,
                cost_amount: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    struct RawPayment {
        id: String,
        sale_id: String,
        method: String,
        amount: f64,
        transfer_destination_id: Option<String>,
        transfer_destination_label: Option<String>,
        destination_snapshot: Option<String>,
        fee_amount: Option<f64>,
    }
    let mut pay_stmt = conn.prepare(&format!(
        "SELECT sp.id, sp.sale_id, sp.method, sp.amount,
                sp.transfer_destination_id, sp.transfer_destination_label,
                sp.destination_snapshot, sp.fee_amount
         FROM (SELECT value AS id FROM json_each(?1)) AS batch_sale
         CROSS JOIN sales s
         CROSS JOIN sale_payments sp
         WHERE s.id = batch_sale.id
           AND s.tenant_id = ?2
           AND {sale_in_force}
           AND sp.sale_id = s.id
           AND +sp.tenant_id = ?2"
    ))?;
    let payment_rows: Vec<RawPayment> = pay_stmt
        .query_map(params![&batch_json, tenant_id, as_of], |r| {
            Ok(RawPayment {
                id: r.get(0)?,
                sale_id: r.get(1)?,
                method: r.get(2)?,
                amount: r.get(3)?,
                transfer_destination_id: r.get(4)?,
                transfer_destination_label: r.get(5)?,
                destination_snapshot: r.get(6)?,
                fee_amount: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    struct RawReturnAlloc {
        sale_id: String,
        sale_payment_id: Option<String>,
        created_at: String,
        original_method: String,
        amount: f64,
    }
    let mut alloc_stmt = conn.prepare(&format!(
        "SELECT sr.sale_id, a.sale_payment_id, sr.created_at, a.original_method, a.amount
         FROM (SELECT value AS id FROM json_each(?1)) AS batch_sale
         CROSS JOIN sales s
         CROSS JOIN sale_returns sr
         CROSS JOIN sale_return_payment_allocations a
         WHERE s.id = batch_sale.id
           AND s.tenant_id = ?2
           AND {sale_in_force}
           AND sr.sale_id = s.id
           AND +sr.tenant_id = ?2
           AND sr.created_at {upper_op} ?4
           AND a.sale_return_id = sr.id
           AND a.tenant_id = ?2"
    ))?;
    let return_allocations: Vec<RawReturnAlloc> = alloc_stmt
        .query_map(params![&batch_json, tenant_id, as_of, to_date], |r| {
            Ok(RawReturnAlloc {
                sale_id: r.get(0)?,
                sale_payment_id: r.get(1)?,
                created_at: r.get(2)?,
                original_method: r.get(3)?,
                amount: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    #[derive(Clone, Copy, Default)]
    struct Position {
        quantity: f64,
        gross: f64,
        revenue: f64,
        cogs: f64,
    }
    struct Ticket {
        sale_id: String,
        completed_at: String,
        sale_total: f64,
        sale_payment_method: String,
        sale_payment_status: String,
        line_indices: Vec<usize>,
        opening_discount: f64,
        closing_discount: f64,
    }

    let mut positions: HashMap<String, (Position, Position)> = HashMap::new();
    let mut tickets: HashMap<String, Ticket> = HashMap::new();
    let mut ticket_order: Vec<String> = Vec::new();

    for (idx, line) in lines.iter().enumerate() {
        let quantity = round_quantity(line.original_quantity * line.unit_equivalence);
        let cogs = if let Some(cents) = line.cogs_cost_cents {
            cents as f64 / 100.0
        } else if let Some(&lot_cost) = lot_cost_by_item.get(&line.sale_item_id) {
            round_money(lot_cost)
        } else {
            round_money(line.cost_at_sale * quantity)
        };
        let closing = Position {
            quantity,
            gross: line.total,
            revenue: round_money(line.total - line.tax_amount),
            cogs,
        };
        let existed_at_opening = line.completed_at.as_str() < from_date;
        let opening = if existed_at_opening {
            closing
        } else {
            Position::default()
        };
        positions.insert(line.sale_item_id.clone(), (opening, closing));
        if let Some(ticket) = tickets.get_mut(&line.sale_id) {
            ticket.line_indices.push(idx);
        } else {
            ticket_order.push(line.sale_id.clone());
            tickets.insert(
                line.sale_id.clone(),
                Ticket {
                    sale_id: line.sale_id.clone(),
                    completed_at: line.completed_at.clone(),
                    sale_total: line.sale_total,
                    sale_payment_method: line.sale_payment_method.clone(),
                    sale_payment_status: line.sale_payment_status.clone(),
                    line_indices: vec![idx],
                    opening_discount: if existed_at_opening {
                        line.discount_amount
                    } else {
                        0.0
                    },
                    closing_discount: line.discount_amount,
                },
            );
        }
    }

    let mut seen_returns: HashSet<String> = HashSet::new();
    for ret in &returns {
        let (Some(pos), Some(ticket)) = (
            positions.get_mut(&ret.sale_item_id),
            tickets.get_mut(&ret.sale_id),
        ) else {
            continue;
        };
        let sub = |v: &mut Position| {
            v.quantity = round_quantity(v.quantity - ret.base_quantity);
            v.gross = round_money(v.gross - ret.total);
            v.revenue = round_money(v.revenue - round_money(ret.total - ret.tax_amount));
            v.cogs = round_money(v.cogs - ret.cost_amount);
        };
        sub(&mut pos.1);
        if ret.created_at.as_str() < from_date {
            sub(&mut pos.0);
        }
        if seen_returns.insert(ret.id.clone()) {
            ticket.closing_discount = round_money(ticket.closing_discount - ret.discount_amount);
            if ret.created_at.as_str() < from_date {
                ticket.opening_discount =
                    round_money(ticket.opening_discount - ret.discount_amount);
            }
        }
    }

    for sale_id in &ticket_order {
        let ticket = &tickets[sale_id];
        for is_opening in [true, false] {
            let discount = if is_opening {
                ticket.opening_discount
            } else {
                ticket.closing_discount
            };
            let gross = ticket.line_indices.iter().fold(0.0, |sum, &li| {
                let id = &lines[li].sale_item_id;
                let g = positions
                    .get(id)
                    .map(|p| if is_opening { p.0.gross } else { p.1.gross })
                    .unwrap_or(0.0);
                round_money(sum + g)
            });
            let mut cumulative_gross = 0.0;
            let mut allocated_discount = 0.0;
            for &li in &ticket.line_indices {
                let id = &lines[li].sale_item_id;
                if let Some(pair) = positions.get_mut(id) {
                    let pos = if is_opening { &mut pair.0 } else { &mut pair.1 };
                    cumulative_gross = round_money(cumulative_gross + pos.gross);
                    let target_discount = if gross > 0.0 {
                        round_money((discount * cumulative_gross) / gross)
                    } else {
                        0.0
                    };
                    pos.revenue = round_money(
                        pos.revenue - round_money(target_discount - allocated_discount),
                    );
                    allocated_discount = target_discount;
                }
            }
        }
    }

    let mut payment_channel_by_payment_id: HashMap<String, String> = HashMap::new();
    let mut channels_by_sale: HashMap<String, HashMap<String, SaleChannelBase>> = HashMap::new();
    for row in &payment_rows {
        let snap_label = row
            .destination_snapshot
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .and_then(|v| {
                v.get("label")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            });
        let label = row
            .transfer_destination_label
            .as_deref()
            .or(snap_label.as_deref());
        let meta = resolve_channel_meta(&row.method, row.transfer_destination_id.as_deref(), label);
        payment_channel_by_payment_id.insert(row.id.clone(), meta.channel_key.clone());
        let sale_map = channels_by_sale.entry(row.sale_id.clone()).or_default();
        if let Some(existing) = sale_map.get_mut(&meta.channel_key) {
            existing.amount = round_money(existing.amount + row.amount);
            existing.fee_amount = round_money(existing.fee_amount + row.fee_amount.unwrap_or(0.0));
        } else {
            sale_map.insert(
                meta.channel_key.clone(),
                SaleChannelBase {
                    meta,
                    amount: round_money(row.amount),
                    fee_amount: round_money(row.fee_amount.unwrap_or(0.0)),
                },
            );
        }
    }

    let mut opening_alloc_by_sale: HashMap<String, ReturnAllocBucket> = HashMap::new();
    let mut closing_alloc_by_sale: HashMap<String, ReturnAllocBucket> = HashMap::new();
    for row in &return_allocations {
        let mapped = row
            .sale_payment_id
            .as_deref()
            .and_then(|pid| payment_channel_by_payment_id.get(pid));
        let apply = |target: &mut HashMap<String, ReturnAllocBucket>| {
            let bucket = target.entry(row.sale_id.clone()).or_default();
            if let Some(ck) = mapped {
                let cur = bucket.by_channel.get(ck).copied().unwrap_or(0.0);
                bucket
                    .by_channel
                    .insert(ck.clone(), round_money(cur + row.amount));
            } else {
                let cur = bucket
                    .by_method_fallback
                    .get(&row.original_method)
                    .copied()
                    .unwrap_or(0.0);
                bucket
                    .by_method_fallback
                    .insert(row.original_method.clone(), round_money(cur + row.amount));
            }
        };
        apply(&mut closing_alloc_by_sale);
        if row.created_at.as_str() < from_date {
            apply(&mut opening_alloc_by_sale);
        }
    }

    for sale_id in &ticket_order {
        let ticket = &tickets[sale_id];
        let mut sale_channel_map: HashMap<String, SaleChannelBase> = channels_by_sale
            .get(&ticket.sale_id)
            .cloned()
            .unwrap_or_default();
        if !sale_channel_map.is_empty() {
            let paid_total = sale_channel_map
                .values()
                .filter(|ch| ch.amount > 0.0)
                .fold(0.0, |sum, ch| round_money(sum + ch.amount));
            let unpaid_credit = round_money(ticket.sale_total - paid_total);
            if matches!(ticket.sale_payment_status.as_str(), "partial" | "pending")
                && unpaid_credit > 0.009
            {
                if let Some(credit_ch) = sale_channel_map.get_mut("credit") {
                    credit_ch.amount = round_money(credit_ch.amount + unpaid_credit);
                } else {
                    sale_channel_map.insert(
                        "credit".to_string(),
                        SaleChannelBase {
                            meta: ChannelMeta {
                                channel_key: "credit".to_string(),
                                method: "credit".to_string(),
                                channel_label: None,
                                transfer_destination_id: None,
                            },
                            amount: unpaid_credit,
                            fee_amount: 0.0,
                        },
                    );
                }
            }
        }

        let mut base_channels: Vec<SaleChannelBase> = sale_channel_map
            .into_values()
            .filter(|ch| ch.amount > 0.0)
            .collect();
        base_channels.sort_by(|a, b| {
            method_rank(&a.meta.method)
                .cmp(&method_rank(&b.meta.method))
                .then_with(|| a.meta.channel_key.cmp(&b.meta.channel_key))
        });
        if base_channels.is_empty() {
            base_channels.push(SaleChannelBase {
                meta: ChannelMeta {
                    channel_key: ticket.sale_payment_method.clone(),
                    method: ticket.sale_payment_method.clone(),
                    channel_label: None,
                    transfer_destination_id: None,
                },
                amount: if ticket.sale_total > 0.0 {
                    ticket.sale_total
                } else {
                    1.0
                },
                fee_amount: 0.0,
            });
        }

        let (opening_weights, opening_fees) = if ticket.completed_at.as_str() < from_date {
            compute_remaining_channels(&base_channels, opening_alloc_by_sale.get(&ticket.sale_id))
        } else {
            (Vec::new(), HashMap::new())
        };
        let (closing_weights, closing_fees) =
            compute_remaining_channels(&base_channels, closing_alloc_by_sale.get(&ticket.sale_id));

        let mut opening_revenue = 0.0;
        let mut opening_cogs = 0.0;
        let mut closing_revenue = 0.0;
        let mut closing_cogs = 0.0;
        let mut has_opening_qty = false;
        let mut has_remaining_qty = false;
        for &li in &ticket.line_indices {
            if let Some((o, c)) = positions.get(&lines[li].sale_item_id) {
                if o.quantity > 0.0 {
                    has_opening_qty = true;
                }
                opening_revenue = round_money(opening_revenue + o.revenue);
                opening_cogs = round_money(opening_cogs + o.cogs);
                closing_revenue = round_money(closing_revenue + c.revenue);
                closing_cogs = round_money(closing_cogs + c.cogs);
                if c.quantity > 0.0 {
                    has_remaining_qty = true;
                }
            }
        }

        let o_w_pairs: Vec<(String, f64)> = opening_weights
            .iter()
            .map(|w| (w.meta.channel_key.clone(), w.weight))
            .collect();
        let c_w_pairs: Vec<(String, f64)> = closing_weights
            .iter()
            .map(|w| (w.meta.channel_key.clone(), w.weight))
            .collect();

        let opening_rev_map = allocate_amount(opening_revenue, &o_w_pairs);
        let opening_cogs_map = allocate_amount(opening_cogs, &o_w_pairs);
        let closing_rev_map = allocate_amount(closing_revenue, &c_w_pairs);
        let closing_cogs_map = allocate_amount(closing_cogs, &c_w_pairs);

        let meta_by_key: HashMap<String, ChannelMeta> = base_channels
            .iter()
            .map(|ch| (ch.meta.channel_key.clone(), ch.meta.clone()))
            .collect();

        let mut touched_keys: HashSet<String> = HashSet::new();
        touched_keys.extend(opening_rev_map.keys().cloned());
        touched_keys.extend(opening_cogs_map.keys().cloned());
        touched_keys.extend(closing_rev_map.keys().cloned());
        touched_keys.extend(closing_cogs_map.keys().cloned());
        touched_keys.extend(opening_fees.keys().cloned());
        touched_keys.extend(closing_fees.keys().cloned());

        let mut ticket_method_opening_rev = 0.0;
        let mut ticket_method_closing_rev = 0.0;
        let mut ticket_method_opening_cogs = 0.0;
        let mut ticket_method_closing_cogs = 0.0;
        let mut ticket_method_fees_delta = 0.0;
        let mut ticket_all_fees_delta = 0.0;

        for channel_key in touched_keys {
            let Some(meta) = meta_by_key.get(&channel_key) else {
                continue;
            };
            let o_rev = opening_rev_map.get(&channel_key).copied().unwrap_or(0.0);
            let c_rev = closing_rev_map.get(&channel_key).copied().unwrap_or(0.0);
            let o_cogs = opening_cogs_map.get(&channel_key).copied().unwrap_or(0.0);
            let c_cogs = closing_cogs_map.get(&channel_key).copied().unwrap_or(0.0);
            let o_fee = if !has_opening_qty && opening_revenue == 0.0 && opening_cogs == 0.0 {
                0.0
            } else {
                opening_fees.get(&channel_key).copied().unwrap_or(0.0)
            };
            let c_fee = if !has_remaining_qty && closing_revenue == 0.0 && closing_cogs == 0.0 {
                0.0
            } else {
                closing_fees.get(&channel_key).copied().unwrap_or(0.0)
            };

            let rev_delta = round_money(c_rev - o_rev);
            let cogs_delta = round_money(c_cogs - o_cogs);
            let fee_delta = round_money(c_fee - o_fee);
            ticket_all_fees_delta = round_money(ticket_all_fees_delta + fee_delta);

            if rev_delta != 0.0 || cogs_delta != 0.0 || fee_delta != 0.0 {
                let bucket = acc
                    .per_channel
                    .entry(meta.channel_key.clone())
                    .or_insert_with(|| ChannelAccumulator {
                        meta: meta.clone(),
                        sales_ids: HashSet::new(),
                        revenue: 0.0,
                        cogs: 0.0,
                        fees: 0.0,
                    });
                bucket.revenue = round_money(bucket.revenue + rev_delta);
                bucket.cogs = round_money(bucket.cogs + cogs_delta);
                bucket.fees = round_money(bucket.fees + fee_delta);
            }

            if payment_method == Some(meta.method.as_str()) {
                ticket_method_opening_rev = round_money(ticket_method_opening_rev + o_rev);
                ticket_method_closing_rev = round_money(ticket_method_closing_rev + c_rev);
                ticket_method_opening_cogs = round_money(ticket_method_opening_cogs + o_cogs);
                ticket_method_closing_cogs = round_money(ticket_method_closing_cogs + c_cogs);
                ticket_method_fees_delta = round_money(ticket_method_fees_delta + fee_delta);
            }
        }

        let closing_has_filtered_method = match payment_method {
            None => true,
            Some(pm) => closing_weights.iter().any(|w| w.meta.method == pm),
        };

        if ticket.completed_at.as_str() >= from_date && has_remaining_qty {
            for entry in &closing_weights {
                acc.per_channel
                    .entry(entry.meta.channel_key.clone())
                    .or_insert_with(|| ChannelAccumulator {
                        meta: entry.meta.clone(),
                        sales_ids: HashSet::new(),
                        revenue: 0.0,
                        cogs: 0.0,
                        fees: 0.0,
                    })
                    .sales_ids
                    .insert(ticket.sale_id.clone());
            }
        }

        if let Some(pm) = payment_method {
            acc.total_fees = round_money(acc.total_fees + ticket_method_fees_delta);
            let build_weights = |f: fn(&(Position, Position)) -> f64| -> Vec<(String, f64)> {
                let weighted: Vec<(String, f64)> = ticket
                    .line_indices
                    .iter()
                    .map(|&li| {
                        let id = &lines[li].sale_item_id;
                        let w = positions.get(id).map(f).unwrap_or(0.0).abs();
                        (id.clone(), w)
                    })
                    .collect();
                if weighted.iter().any(|(_, w)| *w > 0.0) {
                    weighted
                } else {
                    weighted.into_iter().map(|(k, _)| (k, 1.0)).collect()
                }
            };
            let opening_line_rev =
                allocate_amount(ticket_method_opening_rev, &build_weights(|p| p.0.revenue));
            let closing_line_rev =
                allocate_amount(ticket_method_closing_rev, &build_weights(|p| p.1.revenue));
            let opening_line_cogs =
                allocate_amount(ticket_method_opening_cogs, &build_weights(|p| p.0.cogs));
            let closing_line_cogs =
                allocate_amount(ticket_method_closing_cogs, &build_weights(|p| p.1.cogs));

            let o_total_w = opening_weights
                .iter()
                .fold(0.0, |s, w| round_money(s + w.weight));
            let o_method_w = opening_weights
                .iter()
                .filter(|w| w.meta.method == pm)
                .fold(0.0, |s, w| round_money(s + w.weight));
            let c_total_w = closing_weights
                .iter()
                .fold(0.0, |s, w| round_money(s + w.weight));
            let c_method_w = closing_weights
                .iter()
                .filter(|w| w.meta.method == pm)
                .fold(0.0, |s, w| round_money(s + w.weight));

            let o_qty_sum = ticket.line_indices.iter().fold(0.0, |s, &li| {
                round_quantity(
                    s + positions
                        .get(&lines[li].sale_item_id)
                        .map(|p| p.0.quantity)
                        .unwrap_or(0.0),
                )
            });
            let c_qty_sum = ticket.line_indices.iter().fold(0.0, |s, &li| {
                round_quantity(
                    s + positions
                        .get(&lines[li].sale_item_id)
                        .map(|p| p.1.quantity)
                        .unwrap_or(0.0),
                )
            });
            let o_qty_total = if o_total_w > 0.0 {
                round_quantity((o_qty_sum * o_method_w) / o_total_w)
            } else {
                0.0
            };
            let c_qty_total = if c_total_w > 0.0 {
                round_quantity((c_qty_sum * c_method_w) / c_total_w)
            } else {
                0.0
            };
            let o_qty_weights: Vec<(String, f64)> = ticket
                .line_indices
                .iter()
                .map(|&li| {
                    let id = &lines[li].sale_item_id;
                    (
                        id.clone(),
                        positions.get(id).map(|p| p.0.quantity).unwrap_or(0.0),
                    )
                })
                .collect();
            let c_qty_weights: Vec<(String, f64)> = ticket
                .line_indices
                .iter()
                .map(|&li| {
                    let id = &lines[li].sale_item_id;
                    (
                        id.clone(),
                        positions.get(id).map(|p| p.1.quantity).unwrap_or(0.0),
                    )
                })
                .collect();
            let opening_line_qty = allocate_quantity(o_qty_total, &o_qty_weights);
            let closing_line_qty = allocate_quantity(c_qty_total, &c_qty_weights);

            for &li in &ticket.line_indices {
                let line = &lines[li];
                let Some((_, c_pos)) = positions.get(&line.sale_item_id) else {
                    continue;
                };
                let line_revenue = round_money(
                    closing_line_rev
                        .get(&line.sale_item_id)
                        .copied()
                        .unwrap_or(0.0)
                        - opening_line_rev
                            .get(&line.sale_item_id)
                            .copied()
                            .unwrap_or(0.0),
                );
                let line_cogs = round_money(
                    closing_line_cogs
                        .get(&line.sale_item_id)
                        .copied()
                        .unwrap_or(0.0)
                        - opening_line_cogs
                            .get(&line.sale_item_id)
                            .copied()
                            .unwrap_or(0.0),
                );
                let base_quantity = round_quantity(
                    closing_line_qty
                        .get(&line.sale_item_id)
                        .copied()
                        .unwrap_or(0.0)
                        - opening_line_qty
                            .get(&line.sale_item_id)
                            .copied()
                            .unwrap_or(0.0),
                );
                if closing_has_filtered_method
                    && line.completed_at.as_str() >= from_date
                    && c_pos.quantity > 0.0
                {
                    acc.summary_sale_ids.insert(line.sale_id.clone());
                    acc.remaining_line_count += 1;
                }
                if line_revenue == 0.0 && line_cogs == 0.0 && base_quantity == 0.0 {
                    continue;
                }
                acc.total_revenue = round_money(acc.total_revenue + line_revenue);
                if lot_cost_by_item.contains_key(&line.sale_item_id) {
                    acc.total_cogs_from_lots = round_money(acc.total_cogs_from_lots + line_cogs);
                } else {
                    acc.total_cogs_from_snapshot =
                        round_money(acc.total_cogs_from_snapshot + line_cogs);
                }
                let entry = acc
                    .per_product
                    .entry(line.product_id.clone())
                    .or_insert_with(|| ProfitMarginProductRow {
                        product_id: line.product_id.clone(),
                        name: line.name.clone(),
                        sku: line.sku.clone(),
                        quantity: 0.0,
                        revenue: 0.0,
                        cogs: 0.0,
                        gross_profit: 0.0,
                        gross_margin_pct: 0.0,
                    });
                entry.quantity = round_quantity(entry.quantity + base_quantity);
                entry.revenue = round_money(entry.revenue + line_revenue);
                entry.cogs = round_money(entry.cogs + line_cogs);
            }
        } else {
            acc.total_fees = round_money(acc.total_fees + ticket_all_fees_delta);
            for &li in &ticket.line_indices {
                let line = &lines[li];
                let Some((o_pos, c_pos)) = positions.get(&line.sale_item_id) else {
                    continue;
                };
                let line_revenue = round_money(c_pos.revenue - o_pos.revenue);
                let base_quantity = round_quantity(c_pos.quantity - o_pos.quantity);
                if line.completed_at.as_str() >= from_date && c_pos.quantity > 0.0 {
                    acc.summary_sale_ids.insert(line.sale_id.clone());
                    acc.remaining_line_count += 1;
                }
                let line_cogs = round_money(c_pos.cogs - o_pos.cogs);
                acc.total_revenue = round_money(acc.total_revenue + line_revenue);
                if lot_cost_by_item.contains_key(&line.sale_item_id) {
                    acc.total_cogs_from_lots = round_money(acc.total_cogs_from_lots + line_cogs);
                } else {
                    acc.total_cogs_from_snapshot =
                        round_money(acc.total_cogs_from_snapshot + line_cogs);
                }
                let entry = acc
                    .per_product
                    .entry(line.product_id.clone())
                    .or_insert_with(|| ProfitMarginProductRow {
                        product_id: line.product_id.clone(),
                        name: line.name.clone(),
                        sku: line.sku.clone(),
                        quantity: 0.0,
                        revenue: 0.0,
                        cogs: 0.0,
                        gross_profit: 0.0,
                        gross_margin_pct: 0.0,
                    });
                entry.quantity = round_quantity(entry.quantity + base_quantity);
                entry.revenue = round_money(entry.revenue + line_revenue);
                entry.cogs = round_money(entry.cogs + line_cogs);
            }
        }
    }

    Ok(())
}

// ============================================================================
// Valued inventory shrinkage
// ============================================================================

fn words_lower(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if ch.is_alphanumeric() || ch == '_' {
            for lc in ch.to_lowercase() {
                cur.push(lc);
            }
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn classify_shrinkage_reason(reference: Option<&str>, notes: Option<&str>) -> &'static str {
    if reference
        .is_some_and(|r| r.starts_with("inventory-count:") || r.starts_with("sale-discard:"))
    {
        return "shrinkage";
    }
    let words = words_lower(notes.unwrap_or(""));
    for w in &words {
        if w.starts_with("vencid")
            || w.starts_with("vencim")
            || w.starts_with("caducad")
            || w.starts_with("caducid")
            || w.starts_with("expir")
        {
            return "expiry";
        }
    }
    for w in &words {
        if matches!(w.as_str(), "roto" | "rota" | "rotos" | "rotas" | "dano")
            || w.starts_with("rotura")
            || w.starts_with("dañ")
            || w.starts_with("danad")
            || w.starts_with("quebr")
            || w.starts_with("quiebr")
            || w.starts_with("averí")
            || w.starts_with("averia")
            || w.starts_with("deterior")
            || w.starts_with("damage")
            || w.starts_with("broken")
            || w.starts_with("breakage")
            || w.starts_with("spoil")
            || w.starts_with("defectuos")
            || w.starts_with("defective")
        {
            return "damage";
        }
    }
    if reference.is_some_and(|r| r.starts_with("pharmacy-destruction:")) {
        return "expiry";
    }
    "shrinkage"
}

#[allow(clippy::too_many_arguments)]
fn compute_profit_inventory_shrinkage(
    conn: &Connection,
    tenant_id: &str,
    from_date: &str,
    to_date: &str,
    to_date_exclusive: bool,
    site_id: Option<&str>,
    commercial_revenue: f64,
    commercial_gross_profit: f64,
) -> Result<ProfitMarginInventoryShrinkage, DbError> {
    let op = if to_date_exclusive { "<" } else { "<=" };
    let mut p = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(from_date.to_string()),
        SqlValue::Text(to_date.to_string()),
    ];
    let site_clause = if let Some(sid) = site_id {
        p.push(SqlValue::Text(sid.to_string()));
        format!(" AND im.site_id = ?{}", p.len())
    } else {
        String::new()
    };

    struct ShrinkRow {
        product_id: String,
        product_name: String,
        product_sku: String,
        previous_stock: f64,
        new_stock: f64,
        cogs_value_delta_cents: Option<i64>,
        reference: Option<String>,
        notes: Option<String>,
        initial_mode: Option<String>,
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT im.product_id, p.name, p.sku, im.previous_stock, im.new_stock,
                im.cogs_value_delta_cents, im.reference, im.notes, ii.mode
         FROM inventory_movements im
         INNER JOIN products p ON p.id = im.product_id AND p.tenant_id = ?1
         LEFT JOIN initial_inventory ii ON ii.id = im.reference AND ii.tenant_id = ?1
         WHERE im.tenant_id = ?1
           {site_clause}
           AND im.created_at >= ?2
           AND im.created_at {op} ?3
           AND im.type = 'adjustment'
           AND im.new_stock < im.previous_stock"
    ))?;
    let rows: Vec<ShrinkRow> = stmt
        .query_map(params_from_iter(p.iter()), |r| {
            Ok(ShrinkRow {
                product_id: r.get(0)?,
                product_name: r.get(1)?,
                product_sku: r.get(2)?,
                previous_stock: r.get(3)?,
                new_stock: r.get(4)?,
                cogs_value_delta_cents: r.get(5)?,
                reference: r.get(6)?,
                notes: r.get(7)?,
                initial_mode: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    #[derive(Default)]
    struct ReasonBucket {
        movement_count: usize,
        unvalued_movement_count: usize,
        quantity: f64,
        cost_cents: i64,
    }
    struct ProductBucket {
        product_id: String,
        name: String,
        sku: String,
        movement_count: usize,
        unvalued_movement_count: usize,
        quantity: f64,
        cost_cents: i64,
        reason_cost: HashMap<&'static str, i64>,
        reason_count: HashMap<&'static str, usize>,
    }

    let mut reason_buckets: HashMap<&'static str, ReasonBucket> = HashMap::new();
    let mut product_buckets: HashMap<String, ProductBucket> = HashMap::new();
    let mut total_cost_cents = 0_i64;
    let mut total_movements = 0_usize;
    let mut unvalued_movement_count = 0_usize;

    for row in rows {
        if row.initial_mode.as_deref() == Some("initial")
            || row.reference.as_deref() == Some("product-update")
        {
            continue;
        }
        let lost_qty = round_quantity(row.previous_stock - row.new_stock);
        if lost_qty <= 0.0 {
            continue;
        }
        let reason = classify_shrinkage_reason(row.reference.as_deref(), row.notes.as_deref());
        let is_unvalued = row.cogs_value_delta_cents.is_none();
        let loss_cents = row
            .cogs_value_delta_cents
            .filter(|&c| c < 0)
            .map(|c| -c)
            .unwrap_or(0);

        total_movements += 1;
        total_cost_cents += loss_cents;
        if is_unvalued {
            unvalued_movement_count += 1;
        }

        let rb = reason_buckets.entry(reason).or_default();
        rb.movement_count += 1;
        if is_unvalued {
            rb.unvalued_movement_count += 1;
        }
        rb.quantity = round_quantity(rb.quantity + lost_qty);
        rb.cost_cents += loss_cents;

        let pb = product_buckets
            .entry(row.product_id.clone())
            .or_insert_with(|| ProductBucket {
                product_id: row.product_id.clone(),
                name: row.product_name.clone(),
                sku: row.product_sku.clone(),
                movement_count: 0,
                unvalued_movement_count: 0,
                quantity: 0.0,
                cost_cents: 0,
                reason_cost: HashMap::new(),
                reason_count: HashMap::new(),
            });
        pb.movement_count += 1;
        if is_unvalued {
            pb.unvalued_movement_count += 1;
        }
        pb.quantity = round_quantity(pb.quantity + lost_qty);
        pb.cost_cents += loss_cents;
        *pb.reason_cost.entry(reason).or_insert(0) += loss_cents;
        *pb.reason_count.entry(reason).or_insert(0) += 1;
    }

    let reason_order = ["expiry", "damage", "shrinkage"];
    let mut by_reason = Vec::new();
    for reason in reason_order {
        if let Some(b) = reason_buckets.get(reason)
            && b.movement_count > 0
        {
            by_reason.push(InventoryShrinkageReasonRow {
                reason,
                movement_count: b.movement_count,
                unvalued_movement_count: b.unvalued_movement_count,
                quantity: b.quantity,
                cost: round_money(b.cost_cents as f64 / 100.0),
            });
        }
    }

    let mut ranked: Vec<ProductBucket> = product_buckets.into_values().collect();
    ranked.sort_by(|a, b| {
        b.cost_cents
            .cmp(&a.cost_cents)
            .then_with(|| b.movement_count.cmp(&a.movement_count))
            .then_with(|| a.sku.cmp(&b.sku))
    });
    ranked.truncate(TOP_SHRINKAGE_PRODUCTS_LIMIT);

    let mut unit_abbr_by_product: HashMap<String, String> = HashMap::new();
    if !ranked.is_empty() {
        let ph: Vec<String> = (0..ranked.len()).map(|i| format!("?{}", i + 2)).collect();
        let mut up = Vec::with_capacity(ranked.len() + 1);
        up.push(SqlValue::Text(tenant_id.to_string()));
        for item in &ranked {
            up.push(SqlValue::Text(item.product_id.clone()));
        }
        let mut u_stmt = conn.prepare(&format!(
            "SELECT uxp.product_id, u.abbreviation
             FROM unit_x_product uxp
             INNER JOIN units u ON u.id = uxp.unit_id AND u.tenant_id = ?1
             WHERE uxp.product_id IN ({}) AND uxp.is_base = 1",
            ph.join(",")
        ))?;
        for row in u_stmt.query_map(params_from_iter(up.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
        })? {
            let (pid, abbr) = row?;
            if let Some(a) = abbr
                && !a.is_empty()
            {
                unit_abbr_by_product.insert(pid, a);
            }
        }
    }

    let top_products = ranked
        .into_iter()
        .map(|b| {
            let mut primary_reason = "shrinkage";
            let mut best_cost: i64 = -1;
            let mut best_count: i64 = -1;
            for reason in reason_order {
                let rc = b.reason_count.get(reason).copied().unwrap_or(0) as i64;
                if rc == 0 {
                    continue;
                }
                let r_cost = b.reason_cost.get(reason).copied().unwrap_or(0);
                if r_cost > best_cost || (r_cost == best_cost && rc > best_count) {
                    best_cost = r_cost;
                    best_count = rc;
                    primary_reason = reason;
                }
            }
            let unit_abbreviation = unit_abbr_by_product.get(&b.product_id).cloned();
            InventoryShrinkageProductRow {
                product_id: b.product_id,
                name: b.name,
                sku: b.sku,
                unit_abbreviation,
                movement_count: b.movement_count,
                unvalued_movement_count: b.unvalued_movement_count,
                quantity: b.quantity,
                cost: round_money(b.cost_cents as f64 / 100.0),
                primary_reason,
            }
        })
        .collect();

    let total_cost = round_money(total_cost_cents as f64 / 100.0);
    let net_merchandise_profit = round_money(commercial_gross_profit - total_cost);

    Ok(ProfitMarginInventoryShrinkage {
        total_cost,
        total_movements,
        unvalued_movement_count,
        commercial_gross_profit,
        commercial_gross_margin_pct: margin_pct(commercial_gross_profit, commercial_revenue),
        net_merchandise_profit,
        net_merchandise_margin_pct: margin_pct(net_merchandise_profit, commercial_revenue),
        by_reason,
        top_products,
    })
}

pub fn compute_profit_margin_report(
    pool: &DbPool,
    tenant_id: &str,
    input: &ProfitMarginQueryInput,
) -> Result<ProfitMarginReport, ProfitReportError> {
    let (from_date, mut to_date, mut to_date_exclusive) = pool.with_conn(|conn| {
        if let Some(ref sid) = input.site_id
            && !ensure_tenant_site(conn, tenant_id, sid)?
        {
            return Err(ProfitReportError::SiteNotFound);
        }

        if let (Some(fd), Some(td)) = (&input.from_day, &input.to_day) {
            let from_day = NaiveDate::parse_from_str(fd, "%Y-%m-%d")
                .map_err(|_| ProfitReportError::InvalidCalendarDay)?;
            let to_day = NaiveDate::parse_from_str(td, "%Y-%m-%d")
                .map_err(|_| ProfitReportError::InvalidCalendarDay)?;
            let locale = resolve_tenant_locale(conn, tenant_id)?;
            let tz = parse_supported_timezone(&locale.timezone)
                .ok_or(ProfitReportError::TenantTimezoneInvalid)?;
            let start = resolve_utc_day_window(from_day, tz)
                .ok_or(ProfitReportError::TenantTimezoneInvalid)?
                .start_iso;
            let end = resolve_utc_day_window(to_day, tz)
                .ok_or(ProfitReportError::TenantTimezoneInvalid)?
                .end_exclusive_iso;
            Ok((start, end, true))
        } else {
            let fd = input
                .from_date
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| {
                    dt.with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Millis, true)
                })
                .ok_or(ProfitReportError::InvalidCalendarDay)?;
            let td = input
                .to_date
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|dt| {
                    dt.with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Millis, true)
                })
                .ok_or(ProfitReportError::InvalidCalendarDay)?;
            Ok((fd, td, false))
        }
    })?;

    let now_iso = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    if to_date > now_iso {
        to_date = now_iso.clone();
        to_date_exclusive = false;
    }

    let mut acc = ProfitAccumulator::default();
    let mut seen_sale_ids: HashSet<String> = HashSet::new();

    for slice in split_into_monthly_slices(&from_date, &to_date, to_date_exclusive) {
        let mut sale_ids = pool.with_conn(|conn| {
            find_eligible_sale_ids(conn, tenant_id, input.site_id.as_deref(), &now_iso, &slice)
        })?;
        sale_ids.retain(|id| !seen_sale_ids.contains(id));
        for batch in sale_ids.chunks(SALE_BATCH_SIZE) {
            for id in batch {
                seen_sale_ids.insert(id.clone());
            }
            pool.with_conn(|conn| {
                accumulate_sales_batch(
                    conn,
                    tenant_id,
                    &from_date,
                    &to_date,
                    to_date_exclusive,
                    &now_iso,
                    input.payment_method.as_deref(),
                    batch,
                    &mut acc,
                )
            })?;
        }
    }

    let mut product_rows: Vec<ProfitMarginProductRow> = acc
        .per_product
        .into_values()
        .filter(|r| r.quantity != 0.0 || r.revenue != 0.0 || r.cogs != 0.0)
        .map(|mut r| {
            r.gross_profit = round_money(r.revenue - r.cogs);
            r.gross_margin_pct = margin_pct(r.gross_profit, r.revenue);
            r
        })
        .collect();
    product_rows.sort_by(|a, b| {
        b.gross_profit
            .partial_cmp(&a.gross_profit)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    let mut losing_rows: Vec<ProfitMarginProductRow> = product_rows
        .iter()
        .filter(|r| r.gross_profit < 0.0)
        .cloned()
        .collect();
    losing_rows.sort_by(|a, b| {
        a.gross_profit
            .partial_cmp(&b.gross_profit)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.name.cmp(&b.name))
    });
    let product_count = product_rows.len();
    let losing_product_count = losing_rows.len();
    product_rows.truncate(input.limit);
    losing_rows.truncate(input.limit);

    let mut by_payment_channel: Vec<ProfitMarginPaymentChannelRow> = Vec::new();
    let mut method_rollup: HashMap<String, (HashSet<String>, f64, f64, f64)> = HashMap::new();
    for bucket in acc.per_channel.into_values() {
        if bucket.sales_ids.is_empty()
            && bucket.revenue == 0.0
            && bucket.cogs == 0.0
            && bucket.fees == 0.0
        {
            continue;
        }
        let gross_profit = round_money(bucket.revenue - bucket.cogs);
        let net_profit = round_money(gross_profit - bucket.fees);
        by_payment_channel.push(ProfitMarginPaymentChannelRow {
            channel_key: bucket.meta.channel_key,
            method: bucket.meta.method.clone(),
            channel_label: bucket.meta.channel_label,
            transfer_destination_id: bucket.meta.transfer_destination_id,
            sales_count: bucket.sales_ids.len(),
            revenue: bucket.revenue,
            cogs: bucket.cogs,
            gross_profit,
            gross_margin_pct: margin_pct(gross_profit, bucket.revenue),
            fees: bucket.fees,
            net_profit,
            net_margin_pct: margin_pct(net_profit, bucket.revenue),
        });

        let entry = method_rollup
            .entry(bucket.meta.method)
            .or_insert_with(|| (HashSet::new(), 0.0, 0.0, 0.0));
        entry.0.extend(bucket.sales_ids);
        entry.1 = round_money(entry.1 + bucket.revenue);
        entry.2 = round_money(entry.2 + bucket.cogs);
        entry.3 = round_money(entry.3 + bucket.fees);
    }
    by_payment_channel.sort_by(|a, b| {
        b.net_profit
            .partial_cmp(&a.net_profit)
            .unwrap_or(Ordering::Equal)
            .then_with(|| {
                b.gross_profit
                    .partial_cmp(&a.gross_profit)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| b.revenue.partial_cmp(&a.revenue).unwrap_or(Ordering::Equal))
            .then_with(|| a.channel_key.cmp(&b.channel_key))
    });

    let mut by_payment_method: Vec<ProfitMarginPaymentMethodRow> = Vec::new();
    for (method, (sales_ids, revenue, cogs, fees)) in method_rollup {
        if sales_ids.is_empty() && revenue == 0.0 && cogs == 0.0 && fees == 0.0 {
            continue;
        }
        let gross_profit = round_money(revenue - cogs);
        let net_profit = round_money(gross_profit - fees);
        by_payment_method.push(ProfitMarginPaymentMethodRow {
            method,
            sales_count: sales_ids.len(),
            revenue,
            cogs,
            gross_profit,
            gross_margin_pct: margin_pct(gross_profit, revenue),
            fees,
            net_profit,
            net_margin_pct: margin_pct(net_profit, revenue),
        });
    }
    by_payment_method.sort_by(|a, b| {
        b.net_profit
            .partial_cmp(&a.net_profit)
            .unwrap_or(Ordering::Equal)
            .then_with(|| {
                b.gross_profit
                    .partial_cmp(&a.gross_profit)
                    .unwrap_or(Ordering::Equal)
            })
            .then_with(|| b.revenue.partial_cmp(&a.revenue).unwrap_or(Ordering::Equal))
            .then_with(|| a.method.cmp(&b.method))
    });

    let total_cogs = round_money(acc.total_cogs_from_lots + acc.total_cogs_from_snapshot);
    let gross_profit = round_money(acc.total_revenue - total_cogs);
    let net_profit = round_money(gross_profit - acc.total_fees);

    let (commercial_revenue, commercial_gross_profit) = if input.payment_method.is_some() {
        (
            by_payment_method
                .iter()
                .fold(0.0, |sum, r| round_money(sum + r.revenue)),
            by_payment_method
                .iter()
                .fold(0.0, |sum, r| round_money(sum + r.gross_profit)),
        )
    } else {
        (acc.total_revenue, gross_profit)
    };

    let inventory_shrinkage = pool.with_conn(|conn| {
        compute_profit_inventory_shrinkage(
            conn,
            tenant_id,
            &from_date,
            &to_date,
            to_date_exclusive,
            input.site_id.as_deref(),
            commercial_revenue,
            commercial_gross_profit,
        )
    })?;

    Ok(ProfitMarginReport {
        summary: ProfitMarginReportSummary {
            revenue: acc.total_revenue,
            cogs: total_cogs,
            cogs_from_lots: acc.total_cogs_from_lots,
            cogs_from_snapshot: acc.total_cogs_from_snapshot,
            gross_profit,
            gross_margin_pct: margin_pct(gross_profit, acc.total_revenue),
            fees: acc.total_fees,
            net_profit,
            net_margin_pct: margin_pct(net_profit, acc.total_revenue),
            sales_count: acc.summary_sale_ids.len(),
            line_count: acc.remaining_line_count,
        },
        products: product_rows,
        product_count,
        losing_products: losing_rows,
        losing_product_count,
        by_payment_method,
        by_payment_channel,
        inventory_shrinkage,
    })
}
