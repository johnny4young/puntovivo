//! Dashboard summary queries and tenant-local IANA/DST calendar day windows.

use std::collections::{BTreeSet, HashMap};
use std::str::FromStr;

use chrono::{DateTime, Duration, NaiveDate, Offset, SecondsFormat, Utc};
use chrono_tz::Tz;
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params, params_from_iter};
use serde::Serialize;

use crate::DbError;
use crate::inventory::product_stock_sql;
use crate::locale::resolve_tenant_locale;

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
        .or_else(|| icu_only_time_zone(raw))
}

/// Zone ids that `Intl` accepts and the IANA database lacks, resolved as ICU does.
/// The `SystemV` ids with daylight saving are left out: no IANA zone keeps their old rules.
fn icu_only_time_zone(raw: &str) -> Option<Tz> {
    Some(match raw.to_ascii_uppercase().as_str() {
        "ACT" => Tz::Australia__Darwin,
        "AET" => Tz::Australia__Sydney,
        "AGT" => Tz::America__Argentina__Buenos_Aires,
        "ART" => Tz::Africa__Cairo,
        "AST" => Tz::America__Anchorage,
        "BET" => Tz::America__Sao_Paulo,
        "BST" => Tz::Asia__Dhaka,
        "CAT" => Tz::Africa__Maputo,
        "CNT" => Tz::America__St_Johns,
        "CST" => Tz::America__Chicago,
        "CTT" => Tz::Asia__Shanghai,
        "EAT" => Tz::Africa__Nairobi,
        "ECT" => Tz::Europe__Paris,
        "IET" => Tz::America__Indiana__Indianapolis,
        "IST" => Tz::Asia__Kolkata,
        "JST" => Tz::Asia__Tokyo,
        "MIT" => Tz::Pacific__Apia,
        "NET" => Tz::Asia__Yerevan,
        "NST" => Tz::Pacific__Auckland,
        "PLT" => Tz::Asia__Karachi,
        "PNT" | "SYSTEMV/MST7" => Tz::America__Phoenix,
        "PRT" | "SYSTEMV/AST4" => Tz::America__Puerto_Rico,
        "PST" | "US/PACIFIC-NEW" => Tz::America__Los_Angeles,
        "SST" => Tz::Pacific__Guadalcanal,
        "VST" => Tz::Asia__Ho_Chi_Minh,
        "CANADA/EAST-SASKATCHEWAN" | "SYSTEMV/CST6" => Tz::America__Regina,
        "SYSTEMV/EST5" => Tz::Etc__GMTPlus5,
        "SYSTEMV/HST10" => Tz::Pacific__Honolulu,
        "SYSTEMV/PST8" => Tz::Etc__GMTPlus8,
        "SYSTEMV/YST9" => Tz::Etc__GMTPlus9,
        _ => return None,
    })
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
        // ICU-only ids that Fastify also resolves
        assert_eq!(parse_supported_timezone("cst"), Some(Tz::America__Chicago));
        assert_eq!(
            parse_supported_timezone("US/Pacific-New"),
            Some(Tz::America__Los_Angeles)
        );
    }
}
