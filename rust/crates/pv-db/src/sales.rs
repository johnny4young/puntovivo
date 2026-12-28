//! Sales read repository mirroring `packages/server/src/trpc/routers/sales/queries.ts`
//! (`sales.list`, `sales.summary`, `sales.findByReceipt`).

use chrono::{Duration, Local, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, params, types::Value as SqlValue};
use serde::Serialize;

use crate::DbError;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SalesSummary {
    pub today_sales_total: f64,
    pub transaction_count: i64,
    pub average_order: f64,
    pub pending_payments_total: f64,
}

#[derive(Debug, Clone)]
pub struct ListSalesInput {
    pub page: i64,
    pub per_page: i64,
    pub customer_id: Option<String>,
    pub status: Option<String>,
    pub payment_status: Option<String>,
    pub from_date: Option<String>,
    pub to_date: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleListItem {
    pub id: String,
    pub tenant_id: String,
    pub sale_number: String,
    pub currency_code: Option<String>,
    pub customer_id: Option<String>,
    pub customer_name: Option<String>,
    pub customer_name_snapshot: Option<String>,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub discount_amount: f64,
    pub total: f64,
    pub payment_method: String,
    pub payment_status: String,
    pub return_state: Option<String>,
    pub status: String,
    pub notes: Option<String>,
    pub created_by: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub return_id: Option<String>,
    pub return_reason: Option<String>,
    pub refund_amount: f64,
    pub returned_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSalesResult {
    pub items: Vec<SaleListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptSaleMatch {
    pub id: String,
    pub sale_number: String,
    pub total: f64,
    pub completed_at: String,
    pub register_name: Option<String>,
    #[serde(skip_serializing)]
    pub site_id: Option<String>,
}

/// Extracts the sale number from a raw receipt scan or URL (matching
/// `receiptCodeToSaleNumber` in `sales/queries.ts`).
pub fn receipt_code_to_sale_number(code: &str) -> String {
    let trimmed = code.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return trimmed.to_string();
    }
    let Ok(parsed) = url::Url::parse(trimmed) else {
        return trimmed.to_string();
    };
    if let Some((_, val)) = parsed.query_pairs().find(|(k, _)| k == "sale") {
        let v = val.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    if let Some(last) = parsed
        .path_segments()
        .and_then(|mut segs| segs.rfind(|s| !s.is_empty()))
    {
        return percent_decode_utf8(last).trim().to_string();
    }
    String::new()
}

fn percent_decode_utf8(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub fn get_sales_summary(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
) -> Result<SalesSummary, DbError> {
    // Match JS `new Date(); startOfToday.setHours(0, 0, 0, 0);` in host local timezone.
    let now_local = Local::now();
    let naive_start = now_local
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("midnight is valid");
    let start_local = Local
        .from_local_datetime(&naive_start)
        .earliest()
        .unwrap_or(now_local);
    let end_local = start_local + Duration::days(1);
    let today_from = start_local
        .with_timezone(&Utc)
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    let today_to = end_local
        .with_timezone(&Utc)
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();

    let (site_cond_sales, site_cond_s2, site_param) = match paired_site_id {
        Some(sid) => (
            "AND sales.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?1 AND cs.site_id = ?4)",
            "AND s2.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?1 AND cs.site_id = ?4)",
            Some(sid.to_string()),
        ),
        None => ("", "", None),
    };

    let today_sql = format!(
        "SELECT ROUND(
            COALESCE(SUM(sales.total), 0) - COALESCE((
                SELECT SUM(sr.refund_amount)
                FROM sale_returns sr
                JOIN sales s2 ON s2.id = sr.sale_id AND s2.tenant_id = sr.tenant_id
                WHERE sr.tenant_id = ?1
                  AND s2.status = 'completed'
                  AND sr.created_at >= ?2
                  AND sr.created_at < ?3
                  {site_cond_s2}
            ), 0),
            2
         )
         FROM sales
         WHERE sales.tenant_id = ?1
           AND sales.status = 'completed'
           {site_cond_sales}
           AND sales.created_at >= ?2
           AND sales.created_at <= ?3"
    );
    let today_sales_total: f64 = if let Some(ref sid) = site_param {
        conn.query_row(
            &today_sql,
            params![tenant_id, today_from, today_to, sid],
            |r| r.get(0),
        )?
    } else {
        conn.query_row(&today_sql, params![tenant_id, today_from, today_to], |r| {
            r.get(0)
        })?
    };

    let site_cond_totals = match paired_site_id {
        Some(_) => {
            "AND sales.cash_session_id IN (SELECT cs.id FROM cash_sessions cs WHERE cs.tenant_id = ?1 AND cs.site_id = ?2)"
        }
        None => "",
    };

    let totals_sql = format!(
        "SELECT
            COUNT(*),
            ROUND(COALESCE(SUM(MAX(0, ROUND(sales.total - COALESCE((
                SELECT SUM(sr.refund_amount) FROM sale_returns sr
                WHERE sr.tenant_id = ?1 AND sr.sale_id = sales.id
            ), 0), 2))), 0), 2)
         FROM sales
         WHERE sales.tenant_id = ?1
           AND sales.status = 'completed'
           AND (sales.return_state IS NULL OR sales.return_state != 'refunded')
           {site_cond_totals}"
    );
    let (transaction_count, gross_total): (i64, f64) = if let Some(ref sid) = site_param {
        conn.query_row(&totals_sql, params![tenant_id, sid], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
    } else {
        conn.query_row(&totals_sql, params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
    };

    let pending_sql = format!(
        "SELECT ROUND(COALESCE(SUM(MAX(0, ROUND(sales.total - COALESCE((
                SELECT SUM(sr.refund_amount) FROM sale_returns sr
                WHERE sr.tenant_id = ?1 AND sr.sale_id = sales.id
            ), 0), 2))), 0), 2)
         FROM sales
         WHERE sales.tenant_id = ?1
           AND sales.status = 'completed'
           AND (sales.return_state IS NULL OR sales.return_state != 'refunded')
           AND sales.payment_status = 'pending'
           {site_cond_totals}"
    );
    let pending_payments_total: f64 = if let Some(ref sid) = site_param {
        conn.query_row(&pending_sql, params![tenant_id, sid], |r| r.get(0))?
    } else {
        conn.query_row(&pending_sql, params![tenant_id], |r| r.get(0))?
    };

    let average_order = if transaction_count > 0 {
        gross_total / (transaction_count as f64)
    } else {
        0.0
    };

    Ok(SalesSummary {
        today_sales_total,
        transaction_count,
        average_order,
        pending_payments_total,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn list_sales(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    user_role: &str,
    paired_site_id: Option<&str>,
    input: &ListSalesInput,
) -> Result<ListSalesResult, DbError> {
    let mut conds = vec!["sales.tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(sid) = paired_site_id {
        conds.push(
            "((sales.cash_session_id IS NULL OR sales.cash_session_id IN (
                  SELECT id FROM cash_sessions WHERE site_id = ? AND tenant_id = ?
              )) AND (sales.table_id IS NULL OR sales.table_id IN (
                  SELECT id FROM restaurant_tables WHERE site_id = ? AND tenant_id = ?
              )))"
            .to_string(),
        );
        vals.push(SqlValue::Text(sid.to_string()));
        vals.push(SqlValue::Text(tenant_id.to_string()));
        vals.push(SqlValue::Text(sid.to_string()));
        vals.push(SqlValue::Text(tenant_id.to_string()));
    }

    if let Some(ref cid) = input.customer_id {
        conds.push("sales.customer_id = ?".to_string());
        vals.push(SqlValue::Text(cid.clone()));
    }

    if let Some(ref status) = input.status {
        conds.push("sales.status = ?".to_string());
        vals.push(SqlValue::Text(status.clone()));
        if status == "draft" {
            match user_role {
                "cashier" => {
                    conds.push(
                        "((sales.suspended_at IS NULL AND sales.resumed_by = ?)
                          OR (sales.suspended_at IS NOT NULL AND (
                              sales.suspended_by = ? OR (sales.suspended_by IS NULL AND sales.created_by = ?)
                          )))"
                        .to_string(),
                    );
                    vals.push(SqlValue::Text(user_id.to_string()));
                    vals.push(SqlValue::Text(user_id.to_string()));
                    vals.push(SqlValue::Text(user_id.to_string()));
                }
                "admin" | "manager" => {
                    conds.push(
                        "(sales.suspended_at IS NOT NULL OR (sales.suspended_at IS NULL AND sales.resumed_by = ?))"
                            .to_string(),
                    );
                    vals.push(SqlValue::Text(user_id.to_string()));
                }
                _ => {
                    conds.push("1 = 0".to_string());
                }
            }
        }
    } else {
        conds.push("sales.status <> 'draft'".to_string());
    }

    if let Some(ref ps) = input.payment_status {
        conds.push("sales.payment_status = ?".to_string());
        vals.push(SqlValue::Text(ps.clone()));
    }
    if let Some(ref from) = input.from_date {
        conds.push("sales.created_at >= ?".to_string());
        vals.push(SqlValue::Text(from.clone()));
    }
    if let Some(ref to) = input.to_date {
        conds.push("sales.created_at <= ?".to_string());
        vals.push(SqlValue::Text(to.clone()));
    }

    let where_sql = conds.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM sales WHERE {where_sql}");
    let total_items: i64 = conn.query_row(
        &count_sql,
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;

    let offset = (input.page - 1) * input.per_page;
    let mut query_vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
    ];
    query_vals.extend(vals);
    query_vals.push(SqlValue::Integer(input.per_page));
    query_vals.push(SqlValue::Integer(offset));

    let list_sql = format!(
        "SELECT
            sales.id, sales.tenant_id, sales.sale_number, sales.currency_code,
            sales.customer_id, COALESCE(sales.customer_name_snapshot, customers.name),
            sales.customer_name_snapshot, sales.subtotal, sales.tax_amount,
            sales.discount_amount, sales.total, sales.payment_method,
            sales.payment_status, sales.return_state, sales.status, sales.notes,
            sales.created_by, sales.sync_status, sales.sync_version,
            sales.created_at, sales.updated_at,
            (SELECT sr.id FROM sale_returns sr
             WHERE sr.sale_id = sales.id AND sr.tenant_id = ?
             ORDER BY sr.created_at DESC, sr.id DESC LIMIT 1),
            (SELECT sr.reason FROM sale_returns sr
             WHERE sr.sale_id = sales.id AND sr.tenant_id = ?
             ORDER BY sr.created_at DESC, sr.id DESC LIMIT 1),
            COALESCE((SELECT SUM(sr.refund_amount) FROM sale_returns sr
             WHERE sr.sale_id = sales.id AND sr.tenant_id = ?), 0),
            (SELECT sr.created_at FROM sale_returns sr
             WHERE sr.sale_id = sales.id AND sr.tenant_id = ?
             ORDER BY sr.created_at DESC, sr.id DESC LIMIT 1)
         FROM sales
         LEFT JOIN customers
           ON sales.customer_id = customers.id AND customers.tenant_id = ?
         WHERE {where_sql}
         ORDER BY sales.created_at DESC, sales.id DESC
         LIMIT ? OFFSET ?"
    );
    let mut stmt = conn.prepare(&list_sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(query_vals), |r| {
            Ok(SaleListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                sale_number: r.get(2)?,
                currency_code: r.get(3)?,
                customer_id: r.get(4)?,
                customer_name: r.get(5)?,
                customer_name_snapshot: r.get(6)?,
                subtotal: r.get(7)?,
                tax_amount: r.get(8)?,
                discount_amount: r.get(9)?,
                total: r.get(10)?,
                payment_method: r.get(11)?,
                payment_status: r.get(12)?,
                return_state: r.get(13)?,
                status: r.get(14)?,
                notes: r.get(15)?,
                created_by: r.get(16)?,
                sync_status: r.get(17)?,
                sync_version: r.get(18)?,
                created_at: r.get(19)?,
                updated_at: r.get(20)?,
                return_id: r.get(21)?,
                return_reason: r.get(22)?,
                refund_amount: r.get(23)?,
                returned_at: r.get(24)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListSalesResult {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

pub fn find_sale_by_receipt(
    conn: &Connection,
    tenant_id: &str,
    raw_code: &str,
) -> Result<Option<ReceiptSaleMatch>, DbError> {
    let sale_number = receipt_code_to_sale_number(raw_code);
    let upper = sale_number.to_uppercase();
    let row = conn
        .query_row(
            "SELECT
                s.id, s.sale_number, s.total,
                strftime('%Y-%m-%dT%H:%M:%fZ', COALESCE(s.checkout_completed_at, s.created_at)),
                cs.register_name, cs.site_id
             FROM sales s
             LEFT JOIN cash_sessions cs
               ON cs.id = s.cash_session_id AND cs.tenant_id = ?1
             WHERE s.tenant_id = ?1
               AND s.status = 'completed'
               AND s.sale_number IN (?2, ?3)
             LIMIT 1",
            params![tenant_id, sale_number, upper],
            |r| {
                Ok(ReceiptSaleMatch {
                    id: r.get(0)?,
                    sale_number: r.get(1)?,
                    total: r.get(2)?,
                    completed_at: r.get(3)?,
                    register_name: r.get(4)?,
                    site_id: r.get(5)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_sale_number_from_plain_code_and_urls() {
        assert_eq!(receipt_code_to_sale_number("  VTA-0001  "), "VTA-0001");
        assert_eq!(
            receipt_code_to_sale_number("https://pos.example.com/r?sale=VTA-0042"),
            "VTA-0042"
        );
        assert_eq!(
            receipt_code_to_sale_number("https://pos.example.com/receipts/VTA-0099/"),
            "VTA-0099"
        );
    }
}
