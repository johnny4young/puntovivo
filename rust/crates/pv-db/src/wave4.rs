//! Wave 4 database queries:
//! - `dashboard.summary` (30-day IANA calendar revenue trend, low stock, recent sales, 7-day top products, customers)
//! - `inventory.listStock` (per-site / tenant-wide stock & inventory valuation)
//! - `inventory.listMovements` (paginated stock ledger with site/product/category joins)
//! - `inventory.getMovement` (single movement with tenant-site ownership guard)
//! - `inventory.productStock` (single product stock + low-stock indicator)
//! - `inventory.listBalancesBySite` (lazy 0-on-hand site balance seeding + per-site list & summary)

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::{DateTime, Duration, NaiveDate, Offset, SecondsFormat, Utc};
use chrono_tz::Tz;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::Serialize;

use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::{DbError, DbPool, nanoid_21, now_iso_utc};

// ============================================================================
// Shared SQL fragments for derived stock & inventory valuation
// ============================================================================

const PRODUCT_STOCK_TOTAL_SQL: &str = "coalesce((select product_stock_totals.total from product_stock_totals where product_stock_totals.product_id = products.id and product_stock_totals.tenant_id = products.tenant_id), 0)";

fn product_stock_sql(paired_site_id: Option<&str>, params_out: &mut Vec<SqlValue>) -> String {
    match paired_site_id {
        Some(site_id) => {
            params_out.push(SqlValue::Text(site_id.to_string()));
            let idx = params_out.len();
            format!(
                "coalesce((select sum(inventory_balances.on_hand) from inventory_balances where inventory_balances.product_id = products.id and inventory_balances.tenant_id = products.tenant_id and inventory_balances.site_id = ?{idx}), 0)"
            )
        }
        None => PRODUCT_STOCK_TOTAL_SQL.to_string(),
    }
}

/// Mirrors `productInventoryValueAt(siteId)` from `services/inventory-balances/derive.ts`.
fn product_inventory_value_sql(
    paired_site_id: Option<&str>,
    params_out: &mut Vec<SqlValue>,
) -> String {
    let serial_site = match paired_site_id {
        Some(site_id) => {
            params_out.push(SqlValue::Text(site_id.to_string()));
            format!(
                " and product_serials.current_site_id = ?{}",
                params_out.len()
            )
        }
        None => String::new(),
    };
    let lot_site = match paired_site_id {
        Some(site_id) => {
            params_out.push(SqlValue::Text(site_id.to_string()));
            format!(" and inventory_lots.site_id = ?{}", params_out.len())
        }
        None => String::new(),
    };
    let stock_for_lot = product_stock_sql(paired_site_id, params_out);
    let pool = match paired_site_id {
        Some(_) => {
            let stock_check = product_stock_sql(paired_site_id, params_out);
            let stock_mul = product_stock_sql(paired_site_id, params_out);
            format!(
                "case when {PRODUCT_STOCK_TOTAL_SQL} <= 0 or {stock_check} not between 0 and {PRODUCT_STOCK_TOTAL_SQL} then null else products.inventory_value_cents / 100.0 * {stock_mul} / {PRODUCT_STOCK_TOTAL_SQL} end"
            )
        }
        None => "products.inventory_value_cents / 100.0".to_string(),
    };
    let stock_fallback = product_stock_sql(paired_site_id, params_out);

    format!(
        "case \
         when products.tracks_serials = 1 then coalesce((select sum(cast(round(product_serials.unit_cost * 100) as integer)) / 100.0 from product_serials where product_serials.tenant_id = products.tenant_id and product_serials.product_id = products.id and product_serials.status in ('in_stock', 'returned'){serial_site}), 0) \
         when products.tracks_lots = 1 then case \
           when exists (select 1 from inventory_lots where inventory_lots.tenant_id = products.tenant_id and inventory_lots.product_id = products.id and inventory_lots.carrying_value_cents is not null) \
           then coalesce((select sum(coalesce(inventory_lots.carrying_value_cents / 100.0, round(inventory_lots.on_hand * inventory_lots.unit_cost, 2))) from inventory_lots where inventory_lots.tenant_id = products.tenant_id and inventory_lots.product_id = products.id{lot_site}), 0) \
           else {stock_for_lot} * products.initial_cost end \
         else coalesce({pool}, {stock_fallback} * products.initial_cost) end"
    )
}

fn escape_literal_like(value: &str) -> String {
    let escaped = value
        .replace('!', "!!")
        .replace('%', "!%")
        .replace('_', "!_");
    format!("%{escaped}%")
}

// ============================================================================
// IANA timezone & tenant-local calendar day boundaries
// ============================================================================

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevenueDayWindow {
    pub date: String,
    pub start_iso: String,
    pub end_exclusive_iso: String,
}

/// Parses a named IANA time zone (rejecting bare numeric offsets like `-05:00`),
/// matching `canonicalTimeZone` in `packages/server/src/lib/time-zone.ts`.
pub fn parse_supported_timezone(raw: &str) -> Option<Tz> {
    if raw.starts_with('+') || raw.starts_with('-') {
        return None;
    }
    Tz::from_str(raw)
        .ok()
        .or_else(|| Tz::from_str_insensitive(raw).ok())
}

/// Returns the UTC start instant of a local calendar day in `tz`, including DST
/// spring-forward days that skip 00:00 (e.g. `America/Santiago` 2026-09-06).
pub fn local_day_start_to_utc(day: NaiveDate, tz: Tz) -> Option<DateTime<Utc>> {
    let target_as_utc = day.and_hms_opt(0, 0, 0)?.and_utc();
    let mut offsets = BTreeSet::new();
    for hours in [-36_i64, -12, 0, 12, 36] {
        let probe = target_as_utc + Duration::hours(hours);
        let offset_secs = i64::from(probe.with_timezone(&tz).offset().fix().local_minus_utc());
        offsets.insert(offset_secs);
    }

    let mut candidates: Vec<DateTime<Utc>> = offsets
        .into_iter()
        .map(|offset_secs| target_as_utc - Duration::seconds(offset_secs))
        .filter(|candidate| candidate.with_timezone(&tz).date_naive() == day)
        .collect();
    candidates.sort();
    candidates.into_iter().next()
}

pub fn resolve_utc_day_window(day: NaiveDate, tz: Tz) -> Option<RevenueDayWindow> {
    let start = local_day_start_to_utc(day, tz)?;
    let next_day = day.succ_opt()?;
    let end = local_day_start_to_utc(next_day, tz)?;
    Some(RevenueDayWindow {
        date: day.format("%Y-%m-%d").to_string(),
        start_iso: start.to_rfc3339_opts(SecondsFormat::Millis, true),
        end_exclusive_iso: end.to_rfc3339_opts(SecondsFormat::Millis, true),
    })
}

pub fn build_thirty_day_windows(now: DateTime<Utc>, tz: Tz) -> Option<Vec<RevenueDayWindow>> {
    let today = now.with_timezone(&tz).date_naive();
    let mut windows = Vec::with_capacity(30);
    for offset in 0..30_i64 {
        let day = today + Duration::days(offset - 29);
        windows.push(resolve_utc_day_window(day, tz)?);
    }
    Some(windows)
}

// ============================================================================
// dashboard.summary
// ============================================================================

#[derive(Debug)]
pub enum DashboardError {
    TenantTimezoneInvalid,
    Db(DbError),
}

impl From<DbError> for DashboardError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for DashboardError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatMetric {
    pub value: f64,
    pub label: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatCountMetric {
    pub value: i64,
    pub label: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardStats {
    pub today_revenue: StatMetric,
    pub today_orders: StatCountMetric,
    pub low_stock_count: StatCountMetric,
    pub revenue_thirty_days: StatMetric,
    pub customers: StatCountMetric,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyRevenuePoint {
    pub date: String,
    pub revenue: f64,
    pub orders: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardRecentSale {
    pub id: String,
    pub sale_number: String,
    pub customer_name: String,
    pub customer_email: String,
    pub total: f64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardTopProduct {
    pub product_id: String,
    pub name: String,
    pub sales: f64,
    pub revenue: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardLowStockItem {
    pub product_id: String,
    pub name: String,
    pub sku: String,
    pub stock: f64,
    pub min_stock: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DashboardSummaryResponse {
    pub generated_at: String,
    pub stats: DashboardStats,
    pub revenue_chart: Vec<DailyRevenuePoint>,
    pub recent_sales: Vec<DashboardRecentSale>,
    pub top_products: Vec<DashboardTopProduct>,
    pub low_stock_items: Vec<DashboardLowStockItem>,
}

fn query_daily_dated_revenue(
    conn: &Connection,
    tenant_id: &str,
    windows: &[RevenueDayWindow],
    paired_site_id: Option<&str>,
) -> Result<HashMap<String, DailyRevenuePoint>, DbError> {
    let first = &windows[0];
    let last = &windows[windows.len() - 1];
    let mut sql_params: Vec<SqlValue> = Vec::with_capacity(windows.len() * 3 + 12);

    let mut case_clauses = String::from("CASE ");
    for w in windows {
        sql_params.push(SqlValue::Text(w.start_iso.clone()));
        let s_idx = sql_params.len();
        sql_params.push(SqlValue::Text(w.end_exclusive_iso.clone()));
        let e_idx = sql_params.len();
        sql_params.push(SqlValue::Text(w.date.clone()));
        let d_idx = sql_params.len();
        case_clauses.push_str(&format!(
            "WHEN e.event_at >= ?{s_idx} AND e.event_at < ?{e_idx} THEN ?{d_idx} "
        ));
    }
    case_clauses.push_str("END");

    sql_params.push(SqlValue::Text(tenant_id.to_string()));
    let s_tenant_idx = sql_params.len();
    sql_params.push(SqlValue::Text(first.start_iso.clone()));
    let s_from_idx = sql_params.len();
    sql_params.push(SqlValue::Text(last.end_exclusive_iso.clone()));
    let s_to_idx = sql_params.len();
    let s_site_filter = match paired_site_id {
        Some(site_id) => {
            sql_params.push(SqlValue::Text(tenant_id.to_string()));
            let cs_t = sql_params.len();
            sql_params.push(SqlValue::Text(site_id.to_string()));
            let cs_s = sql_params.len();
            format!(
                " AND s.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?{cs_t} AND cs.site_id = ?{cs_s})"
            )
        }
        None => String::new(),
    };

    sql_params.push(SqlValue::Text(tenant_id.to_string()));
    let sr_tenant_idx = sql_params.len();
    sql_params.push(SqlValue::Text(first.start_iso.clone()));
    let sr_from_idx = sql_params.len();
    sql_params.push(SqlValue::Text(last.end_exclusive_iso.clone()));
    let sr_to_idx = sql_params.len();
    let sr_site_filter = match paired_site_id {
        Some(site_id) => {
            sql_params.push(SqlValue::Text(tenant_id.to_string()));
            let cs_t = sql_params.len();
            sql_params.push(SqlValue::Text(site_id.to_string()));
            let cs_s = sql_params.len();
            format!(
                " AND s2.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?{cs_t} AND cs.site_id = ?{cs_s})"
            )
        }
        None => String::new(),
    };

    let sql = format!(
        "SELECT
            {case_clauses} AS date,
            round(coalesce(sum(e.amount), 0), 2) AS revenue,
            coalesce(sum(e.orders), 0) AS orders
         FROM (
            SELECT
                coalesce(s.checkout_completed_at, s.created_at) AS event_at,
                s.total AS amount,
                CASE WHEN s.return_state IS NULL OR s.return_state != 'refunded' THEN 1 ELSE 0 END AS orders
            FROM sales s
            WHERE s.tenant_id = ?{s_tenant_idx}
              AND s.status = 'completed'
              AND coalesce(s.checkout_completed_at, s.created_at) >= ?{s_from_idx}
              AND coalesce(s.checkout_completed_at, s.created_at) < ?{s_to_idx}
              {s_site_filter}
            UNION ALL
            SELECT
                sr.created_at AS event_at,
                -sr.refund_amount AS amount,
                0 AS orders
            FROM sale_returns sr
            JOIN sales s2 ON s2.id = sr.sale_id AND s2.tenant_id = sr.tenant_id
            WHERE sr.tenant_id = ?{sr_tenant_idx}
              AND s2.status = 'completed'
              AND sr.created_at >= ?{sr_from_idx}
              AND sr.created_at < ?{sr_to_idx}
              {sr_site_filter}
         ) e
         GROUP BY date
         ORDER BY date ASC"
    );

    let mut stmt = conn.prepare(&sql)?;
    let mut map = HashMap::new();
    let rows = stmt.query_map(params_from_iter(sql_params.iter()), |r| {
        let date: Option<String> = r.get(0)?;
        let revenue: f64 = r.get(1)?;
        let orders: i64 = r.get(2)?;
        Ok((date, revenue, orders))
    })?;
    for row in rows {
        let (date_opt, revenue, orders) = row?;
        if let Some(date) = date_opt {
            map.insert(
                date.clone(),
                DailyRevenuePoint {
                    date,
                    revenue,
                    orders,
                },
            );
        }
    }
    Ok(map)
}

fn query_top_products_windowed(
    conn: &Connection,
    tenant_id: &str,
    from_iso: &str,
    to_exclusive_iso: &str,
    limit: i64,
    paired_site_id: Option<&str>,
) -> Result<Vec<DashboardTopProduct>, DbError> {
    let mut sql_params: Vec<SqlValue> = Vec::with_capacity(14);

    sql_params.push(SqlValue::Text(tenant_id.to_string()));
    let si_t = sql_params.len();
    sql_params.push(SqlValue::Text(from_iso.to_string()));
    let si_from = sql_params.len();
    sql_params.push(SqlValue::Text(to_exclusive_iso.to_string()));
    let si_to = sql_params.len();
    let si_site_filter = match paired_site_id {
        Some(site_id) => {
            sql_params.push(SqlValue::Text(tenant_id.to_string()));
            let cs_t = sql_params.len();
            sql_params.push(SqlValue::Text(site_id.to_string()));
            let cs_s = sql_params.len();
            format!(
                " AND s.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?{cs_t} AND cs.site_id = ?{cs_s})"
            )
        }
        None => String::new(),
    };

    sql_params.push(SqlValue::Text(tenant_id.to_string()));
    let sri_t = sql_params.len();
    sql_params.push(SqlValue::Text(from_iso.to_string()));
    let sri_from = sql_params.len();
    sql_params.push(SqlValue::Text(to_exclusive_iso.to_string()));
    let sri_to = sql_params.len();
    let sri_site_filter = match paired_site_id {
        Some(site_id) => {
            sql_params.push(SqlValue::Text(tenant_id.to_string()));
            let cs_t = sql_params.len();
            sql_params.push(SqlValue::Text(site_id.to_string()));
            let cs_s = sql_params.len();
            format!(
                " AND s2.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?{cs_t} AND cs.site_id = ?{cs_s})"
            )
        }
        None => String::new(),
    };

    sql_params.push(SqlValue::Text(tenant_id.to_string()));
    let p_t = sql_params.len();
    sql_params.push(SqlValue::Integer(limit));
    let lim_idx = sql_params.len();

    let sql = format!(
        "SELECT
            p.id AS productId,
            p.name AS productName,
            round(coalesce(sum(e.quantity), 0), 3) AS totalQuantity,
            round(coalesce(sum(e.amount), 0), 2) AS totalRevenue
         FROM (
            SELECT
                si.product_id AS product_id,
                si.quantity AS quantity,
                si.total AS amount
            FROM sale_items si
            JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?{si_t}
            WHERE s.status = 'completed'
              AND coalesce(s.checkout_completed_at, s.created_at) >= ?{si_from}
              AND coalesce(s.checkout_completed_at, s.created_at) < ?{si_to}
              {si_site_filter}
            UNION ALL
            SELECT
                sri.product_id AS product_id,
                -sri.quantity AS quantity,
                -sri.total AS amount
            FROM sale_return_items sri
            JOIN sale_returns sr ON sr.id = sri.sale_return_id AND sr.tenant_id = sri.tenant_id
            JOIN sales s2 ON s2.id = sr.sale_id AND s2.tenant_id = sr.tenant_id
            WHERE sri.tenant_id = ?{sri_t}
              AND s2.status = 'completed'
              AND sr.created_at >= ?{sri_from}
              AND sr.created_at < ?{sri_to}
              {sri_site_filter}
         ) e
         JOIN products p ON p.id = e.product_id AND p.tenant_id = ?{p_t}
         GROUP BY p.id, p.name
         HAVING round(coalesce(sum(e.quantity), 0), 3) > 0
         ORDER BY totalRevenue DESC
         LIMIT ?{lim_idx}"
    );

    let mut stmt = conn.prepare(&sql)?;
    let items = stmt
        .query_map(params_from_iter(sql_params.iter()), |r| {
            Ok(DashboardTopProduct {
                product_id: r.get(0)?,
                name: r.get(1)?,
                sales: r.get(2)?,
                revenue: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

pub fn get_dashboard_summary(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
) -> Result<DashboardSummaryResponse, DashboardError> {
    let now = Utc::now();
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let tz =
        parse_supported_timezone(&locale.timezone).ok_or(DashboardError::TenantTimezoneInvalid)?;
    let windows = build_thirty_day_windows(now, tz).ok_or(DashboardError::TenantTimezoneInvalid)?;

    let end_exclusive_iso = &windows[29].end_exclusive_iso;
    let last_seven_days_start = &windows[23].start_iso;

    let rows_by_day = query_daily_dated_revenue(conn, tenant_id, &windows, paired_site_id)?;
    let revenue_series: Vec<DailyRevenuePoint> = windows
        .iter()
        .map(|w| {
            rows_by_day
                .get(&w.date)
                .cloned()
                .unwrap_or(DailyRevenuePoint {
                    date: w.date.clone(),
                    revenue: 0.0,
                    orders: 0,
                })
        })
        .collect();

    let today_stats = revenue_series.last();
    let today_revenue = today_stats.map_or(0.0, |p| p.revenue);
    let today_orders = today_stats.map_or(0, |p| p.orders);
    let revenue_thirty_day_total: f64 = revenue_series.iter().map(|p| p.revenue).sum();

    // Low stock count
    let mut low_count_params: Vec<SqlValue> = Vec::new();
    let stock_expr_count = product_stock_sql(paired_site_id, &mut low_count_params);
    low_count_params.push(SqlValue::Text(tenant_id.to_string()));
    let tenant_idx = low_count_params.len();
    let low_stock_count: i64 = conn.query_row(
        &format!(
            "SELECT count(*) FROM products
             WHERE products.tenant_id = ?{tenant_idx}
               AND products.is_active = 1
               AND products.tracks_stock = 1
               AND {stock_expr_count} <= products.min_stock"
        ),
        params_from_iter(low_count_params.iter()),
        |r| r.get(0),
    )?;

    // Low stock top 5 items
    let mut low_items_params: Vec<SqlValue> = Vec::new();
    let stock_sel = product_stock_sql(paired_site_id, &mut low_items_params);
    let stock_where = product_stock_sql(paired_site_id, &mut low_items_params);
    let stock_order = product_stock_sql(paired_site_id, &mut low_items_params);
    low_items_params.push(SqlValue::Text(tenant_id.to_string()));
    let li_tenant_idx = low_items_params.len();
    let mut low_stmt = conn.prepare(&format!(
        "SELECT products.id, products.name, products.sku, {stock_sel} AS stock, products.min_stock
         FROM products
         WHERE products.tenant_id = ?{li_tenant_idx}
           AND products.is_active = 1
           AND products.tracks_stock = 1
           AND {stock_where} <= products.min_stock
         ORDER BY {stock_order} ASC, products.updated_at DESC
         LIMIT 5"
    ))?;
    let low_stock_items = low_stmt
        .query_map(params_from_iter(low_items_params.iter()), |r| {
            Ok(DashboardLowStockItem {
                product_id: r.get(0)?,
                name: r.get(1)?,
                sku: r.get(2)?,
                stock: r.get(3)?,
                min_stock: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // Recent completed non-refunded sales (top 5)
    let mut recent_params: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
    ];
    let recent_site_clause = match paired_site_id {
        Some(site_id) => {
            recent_params.push(SqlValue::Text(tenant_id.to_string()));
            let cs_t = recent_params.len();
            recent_params.push(SqlValue::Text(site_id.to_string()));
            let cs_s = recent_params.len();
            format!(
                " AND sales.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?{cs_t} AND cs.site_id = ?{cs_s})"
            )
        }
        None => String::new(),
    };
    let mut recent_stmt = conn.prepare(&format!(
        "SELECT
            sales.id,
            sales.sale_number,
            max(0, round(sales.total - coalesce((
                SELECT sum(sr.refund_amount)
                FROM sale_returns sr
                WHERE sr.tenant_id = ?1 AND sr.sale_id = sales.id
            ), 0), 2)) AS total,
            coalesce(sales.checkout_completed_at, sales.created_at) AS completed_at,
            customers.name,
            customers.email
         FROM sales
         LEFT JOIN customers ON sales.customer_id = customers.id AND customers.tenant_id = ?2
         WHERE sales.tenant_id = ?3
           AND sales.status = 'completed'
           AND (sales.return_state IS NULL OR sales.return_state != 'refunded')
           {recent_site_clause}
         ORDER BY completed_at DESC
         LIMIT 5"
    ))?;
    let recent_sales = recent_stmt
        .query_map(params_from_iter(recent_params.iter()), |r| {
            let customer_name: Option<String> = r.get(4)?;
            let customer_email: Option<String> = r.get(5)?;
            Ok(DashboardRecentSale {
                id: r.get(0)?,
                sale_number: r.get(1)?,
                total: r.get(2)?,
                created_at: r.get(3)?,
                customer_name: customer_name.unwrap_or_else(|| "Walk-in customer".to_string()),
                customer_email: customer_email.unwrap_or_else(|| "No email".to_string()),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // Top 5 products over last 7 days
    let top_products = query_top_products_windowed(
        conn,
        tenant_id,
        last_seven_days_start,
        end_exclusive_iso,
        5,
        paired_site_id,
    )?;

    // Active customer count
    let customer_count: i64 = conn.query_row(
        "SELECT count(*) FROM customers WHERE tenant_id = ?1 AND is_active = 1",
        params![tenant_id],
        |r| r.get(0),
    )?;

    Ok(DashboardSummaryResponse {
        generated_at: now.to_rfc3339_opts(SecondsFormat::Millis, true),
        stats: DashboardStats {
            today_revenue: StatMetric {
                value: today_revenue,
                label: "completed sales today",
            },
            today_orders: StatCountMetric {
                value: today_orders,
                label: "completed orders today",
            },
            low_stock_count: StatCountMetric {
                value: low_stock_count,
                label: "products at or below min stock",
            },
            revenue_thirty_days: StatMetric {
                value: revenue_thirty_day_total,
                label: "completed sales over the last 30 days",
            },
            customers: StatCountMetric {
                value: customer_count,
                label: "active customer records",
            },
        },
        revenue_chart: revenue_series,
        recent_sales,
        top_products,
        low_stock_items,
    })
}

// ============================================================================
// inventory.listStock
// ============================================================================

#[derive(Debug, Clone)]
pub struct ListStockInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub category_id: Option<String>,
    pub low_stock_only: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StockListItem {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub sku: String,
    pub category_id: Option<String>,
    pub category_name: Option<String>,
    pub stock: f64,
    pub min_stock: f64,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub initial_cost: f64,
    pub price: f64,
    pub is_low_stock: bool,
    pub inventory_value: f64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StockListSummary {
    pub total_units: f64,
    pub total_value: f64,
    pub low_stock_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListStockResponse {
    pub items: Vec<StockListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
    pub summary: StockListSummary,
}

fn append_stock_where_clauses(
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListStockInput,
    params_out: &mut Vec<SqlValue>,
) -> String {
    params_out.push(SqlValue::Text(tenant_id.to_string()));
    let t_idx = params_out.len();
    let mut clauses = vec![
        format!("products.tenant_id = ?{t_idx}"),
        "products.is_active = 1".to_string(),
        "products.tracks_stock = 1".to_string(),
    ];

    if let Some(ref search) = input.search {
        let pattern = escape_literal_like(search);
        params_out.push(SqlValue::Text(pattern.clone()));
        let n_idx = params_out.len();
        params_out.push(SqlValue::Text(pattern.clone()));
        let s_idx = params_out.len();
        params_out.push(SqlValue::Text(pattern));
        let b_idx = params_out.len();
        clauses.push(format!(
            "(products.name LIKE ?{n_idx} ESCAPE '!' OR products.sku LIKE ?{s_idx} ESCAPE '!' OR products.barcode LIKE ?{b_idx} ESCAPE '!')"
        ));
    }

    if let Some(ref category_id) = input.category_id {
        params_out.push(SqlValue::Text(category_id.clone()));
        let c_idx = params_out.len();
        clauses.push(format!("products.category_id = ?{c_idx}"));
    }

    if input.low_stock_only.unwrap_or(false) {
        let stock_cond = product_stock_sql(paired_site_id, params_out);
        clauses.push(format!("{stock_cond} <= products.min_stock"));
    }

    clauses.join(" AND ")
}

pub fn list_inventory_stock(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListStockInput,
) -> Result<ListStockResponse, DbError> {
    let offset = (input.page - 1) * input.per_page;

    // 1. Items query
    let mut item_params: Vec<SqlValue> = Vec::new();
    let stock_sel = product_stock_sql(paired_site_id, &mut item_params);
    let low_sel = product_stock_sql(paired_site_id, &mut item_params);
    let val_expr = product_inventory_value_sql(paired_site_id, &mut item_params);
    let where_items =
        append_stock_where_clauses(tenant_id, paired_site_id, input, &mut item_params);
    item_params.push(SqlValue::Integer(input.per_page));
    let lim_idx = item_params.len();
    item_params.push(SqlValue::Integer(offset));
    let off_idx = item_params.len();

    let mut items_stmt = conn.prepare(&format!(
        "SELECT
            products.id,
            products.tenant_id,
            products.name,
            products.sku,
            products.category_id,
            categories.name,
            {stock_sel} AS stock,
            products.min_stock,
            products.tracks_lots,
            products.tracks_serials,
            products.initial_cost,
            products.price,
            ({low_sel} <= products.min_stock) AS is_low_stock,
            round({val_expr}, 2) AS inventory_value,
            products.updated_at
         FROM products
         LEFT JOIN categories ON products.category_id = categories.id
         WHERE {where_items}
         ORDER BY products.name ASC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;

    let items = items_stmt
        .query_map(params_from_iter(item_params.iter()), |r| {
            let inv_val: f64 = r.get(13)?;
            Ok(StockListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                name: r.get(2)?,
                sku: r.get(3)?,
                category_id: r.get(4)?,
                category_name: r.get(5)?,
                stock: r.get(6)?,
                min_stock: r.get(7)?,
                tracks_lots: r.get::<_, i64>(8)? != 0,
                tracks_serials: r.get::<_, i64>(9)? != 0,
                initial_cost: r.get(10)?,
                price: r.get(11)?,
                is_low_stock: r.get::<_, i64>(12)? != 0,
                inventory_value: round_money(inv_val),
                updated_at: r.get(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    // 2. Count + Summary query
    let mut sum_params: Vec<SqlValue> = Vec::new();
    let stock_sum = product_stock_sql(paired_site_id, &mut sum_params);
    let val_sum = product_inventory_value_sql(paired_site_id, &mut sum_params);
    let stock_low_sum = product_stock_sql(paired_site_id, &mut sum_params);
    let where_sum = append_stock_where_clauses(tenant_id, paired_site_id, input, &mut sum_params);

    let (total_items, total_units, raw_total_value, low_stock_count): (i64, f64, f64, i64) = conn
        .query_row(
            &format!(
                "SELECT
                    count(*),
                    coalesce(sum({stock_sum}), 0),
                    coalesce(sum(round({val_sum}, 2)), 0),
                    coalesce(sum(case when {stock_low_sum} <= products.min_stock then 1 else 0 end), 0)
                 FROM products
                 WHERE {where_sum}"
            ),
            params_from_iter(sum_params.iter()),
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListStockResponse {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
        summary: StockListSummary {
            total_units,
            total_value: round_money(raw_total_value),
            low_stock_count,
        },
    })
}

// ============================================================================
// inventory.listMovements & inventory.getMovement
// ============================================================================

#[derive(Debug, Clone)]
pub struct ListMovementsInput {
    pub page: i64,
    pub per_page: i64,
    pub product_id: Option<String>,
    pub site_id: Option<String>,
    pub movement_type: Option<String>,
    pub from_date: Option<String>,
    pub to_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryMovementListItem {
    pub id: String,
    pub tenant_id: String,
    pub product_id: String,
    pub site_id: Option<String>,
    #[serde(rename = "type")]
    pub movement_type: String,
    pub quantity: f64,
    pub previous_stock: f64,
    pub new_stock: f64,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub product_name: String,
    pub product_sku: String,
    pub category_name: Option<String>,
    pub site_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListMovementsResponse {
    pub items: Vec<InventoryMovementListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

fn append_movements_where_clauses(
    tenant_id: &str,
    input: &ListMovementsInput,
    params_out: &mut Vec<SqlValue>,
) -> String {
    params_out.push(SqlValue::Text(tenant_id.to_string()));
    let t_idx = params_out.len();
    let mut clauses = vec![format!("im.tenant_id = ?{t_idx}")];

    if let Some(ref product_id) = input.product_id {
        params_out.push(SqlValue::Text(product_id.clone()));
        clauses.push(format!("im.product_id = ?{}", params_out.len()));
    }
    if let Some(ref site_id) = input.site_id {
        params_out.push(SqlValue::Text(site_id.clone()));
        clauses.push(format!("im.site_id = ?{}", params_out.len()));
    }
    if let Some(ref movement_type) = input.movement_type {
        params_out.push(SqlValue::Text(movement_type.clone()));
        clauses.push(format!("im.type = ?{}", params_out.len()));
    }
    if let Some(ref from_date) = input.from_date {
        params_out.push(SqlValue::Text(from_date.clone()));
        clauses.push(format!("im.created_at >= ?{}", params_out.len()));
    }
    if let Some(ref to_date) = input.to_date {
        params_out.push(SqlValue::Text(to_date.clone()));
        clauses.push(format!("im.created_at <= ?{}", params_out.len()));
    }
    clauses.join(" AND ")
}

pub fn list_inventory_movements(
    conn: &Connection,
    tenant_id: &str,
    input: &ListMovementsInput,
) -> Result<ListMovementsResponse, DbError> {
    let offset = (input.page - 1) * input.per_page;

    let mut item_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    let where_items = append_movements_where_clauses(tenant_id, input, &mut item_params);
    item_params.push(SqlValue::Integer(input.per_page));
    let lim_idx = item_params.len();
    item_params.push(SqlValue::Integer(offset));
    let off_idx = item_params.len();

    let mut stmt = conn.prepare(&format!(
        "SELECT
            im.id,
            im.tenant_id,
            im.product_id,
            sites.id,
            im.type,
            im.quantity,
            im.previous_stock,
            im.new_stock,
            im.reference,
            im.notes,
            im.created_by,
            im.created_at,
            im.sync_status,
            im.sync_version,
            products.name,
            products.sku,
            categories.name,
            sites.name
         FROM inventory_movements im
         INNER JOIN products ON im.product_id = products.id
         LEFT JOIN categories ON products.category_id = categories.id
         LEFT JOIN sites ON im.site_id = sites.id AND sites.tenant_id = ?1
         WHERE {where_items}
         ORDER BY im.created_at DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;

    let items = stmt
        .query_map(params_from_iter(item_params.iter()), |r| {
            Ok(InventoryMovementListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                product_id: r.get(2)?,
                site_id: r.get(3)?,
                movement_type: r.get(4)?,
                quantity: r.get(5)?,
                previous_stock: r.get(6)?,
                new_stock: r.get(7)?,
                reference: r.get(8)?,
                notes: r.get(9)?,
                created_by: r.get(10)?,
                created_at: r.get(11)?,
                sync_status: r.get(12)?,
                sync_version: r.get(13)?,
                product_name: r.get(14)?,
                product_sku: r.get(15)?,
                category_name: r.get(16)?,
                site_name: r.get(17)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut count_params: Vec<SqlValue> = Vec::new();
    let where_count = append_movements_where_clauses(tenant_id, input, &mut count_params);
    let total_items: i64 = conn.query_row(
        &format!("SELECT count(*) FROM inventory_movements im WHERE {where_count}"),
        params_from_iter(count_params.iter()),
        |r| r.get(0),
    )?;
    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListMovementsResponse {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryMovementDetail {
    pub id: String,
    pub tenant_id: String,
    pub product_id: String,
    pub site_id: Option<String>,
    #[serde(rename = "type")]
    pub movement_type: String,
    pub quantity: f64,
    pub previous_stock: f64,
    pub new_stock: f64,
    pub inventory_value_delta_cents: Option<i64>,
    pub cogs_value_delta_cents: Option<i64>,
    pub reference: Option<String>,
    pub notes: Option<String>,
    pub created_by: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
}

pub fn get_inventory_movement(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<InventoryMovementDetail>, DbError> {
    let mut row = conn
        .query_row(
            "SELECT
                id,
                tenant_id,
                product_id,
                site_id,
                type,
                quantity,
                previous_stock,
                new_stock,
                inventory_value_delta_cents,
                cogs_value_delta_cents,
                reference,
                notes,
                created_by,
                sync_status,
                sync_version,
                created_at
             FROM inventory_movements
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, tenant_id],
            |r| {
                Ok(InventoryMovementDetail {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    product_id: r.get(2)?,
                    site_id: r.get(3)?,
                    movement_type: r.get(4)?,
                    quantity: r.get(5)?,
                    previous_stock: r.get(6)?,
                    new_stock: r.get(7)?,
                    inventory_value_delta_cents: r.get(8)?,
                    cogs_value_delta_cents: r.get(9)?,
                    reference: r.get(10)?,
                    notes: r.get(11)?,
                    created_by: r.get(12)?,
                    sync_status: r.get(13)?,
                    sync_version: r.get(14)?,
                    created_at: r.get(15)?,
                })
            },
        )
        .optional()?;

    if let Some(ref mut movement) = row
        && let Some(ref sid) = movement.site_id
    {
        let owned: Option<String> = conn
            .query_row(
                "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![sid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        movement.site_id = owned;
    }

    Ok(row)
}

// ============================================================================
// inventory.productStock
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductStockResponse {
    pub product_id: String,
    pub name: String,
    pub stock: f64,
    pub min_stock: f64,
    pub is_low_stock: bool,
}

pub fn get_product_stock(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    product_id: &str,
) -> Result<Option<ProductStockResponse>, DbError> {
    let mut sql_params: Vec<SqlValue> = Vec::new();
    let stock_sel = product_stock_sql(paired_site_id, &mut sql_params);
    sql_params.push(SqlValue::Text(product_id.to_string()));
    let p_idx = sql_params.len();
    sql_params.push(SqlValue::Text(tenant_id.to_string()));
    let t_idx = sql_params.len();

    let row = conn
        .query_row(
            &format!(
                "SELECT products.id, products.name, {stock_sel} AS stock, products.min_stock
                 FROM products
                 WHERE products.id = ?{p_idx} AND products.tenant_id = ?{t_idx}
                 LIMIT 1"
            ),
            params_from_iter(sql_params.iter()),
            |r| {
                let stock: f64 = r.get(2)?;
                let min_stock: f64 = r.get(3)?;
                Ok(ProductStockResponse {
                    product_id: r.get(0)?,
                    name: r.get(1)?,
                    stock,
                    min_stock,
                    is_low_stock: stock <= min_stock,
                })
            },
        )
        .optional()?;
    Ok(row)
}

// ============================================================================
// inventory.listBalancesBySite
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryBalanceListItem {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub tracks_lots: bool,
    pub tracks_serials: bool,
    pub catalog_type: String,
    pub on_hand: f64,
    pub reserved: f64,
    pub available: f64,
    pub min_stock: f64,
    pub is_low_stock: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryBalancesSummary {
    pub total_on_hand: f64,
    pub total_reserved: f64,
    pub total_available: f64,
    pub low_stock_count: i64,
    pub products_tracked: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListBalancesBySiteResponse {
    pub items: Vec<InventoryBalanceListItem>,
    pub summary: InventoryBalancesSummary,
    pub site_id: String,
}

pub fn ensure_inventory_balances_for_site(
    pool: &DbPool,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), DbError> {
    let has_missing: bool = pool.with_conn(|conn| {
        let row: Option<i64> = conn
            .query_row(
                "SELECT 1
                 FROM products p
                 WHERE p.tenant_id = ?1
                   AND p.is_active = 1
                   AND p.tracks_stock = 1
                   AND NOT EXISTS (
                       SELECT 1
                       FROM inventory_balances ib
                       WHERE ib.tenant_id = ?1
                         AND ib.site_id = ?2
                         AND ib.product_id = p.id
                   )
                 LIMIT 1",
                params![tenant_id, site_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok::<bool, DbError>(row.is_some())
    })?;

    if !has_missing {
        return Ok(());
    }

    let now = now_iso_utc();
    pool.with_immediate_tx(|tx| -> Result<(), DbError> {
        let mut select_stmt = tx.prepare(
            "SELECT id FROM products WHERE tenant_id = ?1 AND is_active = 1 AND tracks_stock = 1",
        )?;
        let product_ids: Vec<String> = select_stmt
            .query_map(params![tenant_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(select_stmt);

        if product_ids.is_empty() {
            return Ok(());
        }

        let mut insert_stmt = tx.prepare(
            "INSERT INTO inventory_balances
                (id, tenant_id, site_id, product_id, on_hand, reserved, version, sync_status, sync_version, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, 0, 0, 0, 'pending', 0, ?5, ?5)
             ON CONFLICT(tenant_id, site_id, product_id) DO NOTHING",
        )?;
        for pid in product_ids {
            let id = nanoid_21();
            insert_stmt.execute(params![id, tenant_id, site_id, pid, now])?;
        }
        Ok(())
    })
}

pub fn list_inventory_balances_by_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<ListBalancesBySiteResponse, DbError> {
    let mut stmt = conn.prepare(
        "SELECT
            ib.id,
            ib.tenant_id,
            ib.site_id,
            ib.product_id,
            p.name,
            p.sku,
            p.tracks_lots,
            p.tracks_serials,
            p.catalog_type,
            ib.on_hand,
            ib.reserved,
            p.min_stock,
            ib.updated_at
         FROM inventory_balances ib
         INNER JOIN products p ON ib.product_id = p.id AND p.tenant_id = ?1
         WHERE ib.tenant_id = ?1
           AND ib.site_id = ?2
           AND p.is_active = 1
           AND p.tracks_stock = 1
         ORDER BY p.name ASC",
    )?;

    let items = stmt
        .query_map(params![tenant_id, site_id], |r| {
            let on_hand: f64 = r.get(9)?;
            let reserved: f64 = r.get(10)?;
            let min_stock: f64 = r.get(11)?;
            let available = (on_hand - reserved).max(0.0);
            Ok(InventoryBalanceListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                product_id: r.get(3)?,
                product_name: r.get(4)?,
                product_sku: r.get(5)?,
                tracks_lots: r.get::<_, i64>(6)? != 0,
                tracks_serials: r.get::<_, i64>(7)? != 0,
                catalog_type: r.get(8)?,
                on_hand,
                reserved,
                available,
                min_stock,
                is_low_stock: on_hand <= min_stock,
                updated_at: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let (total_on_hand, total_reserved, low_stock_count, products_tracked): (f64, f64, i64, i64) =
        conn.query_row(
            "SELECT
                coalesce(sum(ib.on_hand), 0),
                coalesce(sum(ib.reserved), 0),
                coalesce(sum(case when ib.on_hand <= p.min_stock then 1 else 0 end), 0),
                count(*)
             FROM inventory_balances ib
             INNER JOIN products p ON ib.product_id = p.id AND p.tenant_id = ?1
             WHERE ib.tenant_id = ?1
               AND ib.site_id = ?2
               AND p.is_active = 1
               AND p.tracks_stock = 1",
            params![tenant_id, site_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;

    Ok(ListBalancesBySiteResponse {
        items,
        summary: InventoryBalancesSummary {
            total_on_hand,
            total_reserved,
            total_available: (total_on_hand - total_reserved).max(0.0),
            low_stock_count,
            products_tracked,
        },
        site_id: site_id.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_fixed_and_dst_day_windows_like_intl() {
        let bogota = parse_supported_timezone("America/Bogota").expect("bogota tz");
        let w = resolve_utc_day_window(NaiveDate::from_ymd_opt(2026, 5, 10).unwrap(), bogota)
            .expect("bogota window");
        assert_eq!(w.date, "2026-05-10");
        assert_eq!(w.start_iso, "2026-05-10T05:00:00.000Z");
        assert_eq!(w.end_exclusive_iso, "2026-05-11T05:00:00.000Z");

        // America/Santiago skips 00:00 on 2026-09-06 (jumps 00:00-04 -> 01:00-03 = 04:00Z)
        let santiago = parse_supported_timezone("America/Santiago").expect("santiago tz");
        let spring = resolve_utc_day_window(NaiveDate::from_ymd_opt(2026, 9, 6).unwrap(), santiago)
            .expect("santiago spring-forward");
        assert_eq!(spring.start_iso, "2026-09-06T04:00:00.000Z");
        assert_eq!(spring.end_exclusive_iso, "2026-09-07T03:00:00.000Z");

        // Bare numeric offsets are rejected
        assert!(parse_supported_timezone("-05:00").is_none());
        assert!(parse_supported_timezone("+00:00").is_none());
        assert!(parse_supported_timezone("Mars/Olympus").is_none());
        // Case-insensitive IANA lookup matches Intl
        assert!(parse_supported_timezone("america/bogota").is_some());
    }

    #[test]
    fn literal_like_escapes_wildcards_and_escape_char() {
        assert_eq!(escape_literal_like("100%_a!b"), "%100!%!_a!!b%");
    }
}
