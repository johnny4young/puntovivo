//! Sales read repository mirroring `packages/server/src/trpc/routers/sales/queries.ts`
//! (`sales.list`, `sales.summary`, `sales.findByReceipt`).

use chrono::{Duration, Local, TimeZone, Utc};
use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, types::Value as SqlValue,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::now_iso_utc;
use crate::sales_void::{VoidedSaleRow, read_sale_row};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};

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

// ============================================================================
// Sales: listDrafts, electronicInvoiceAvailability, update
// ============================================================================

/// Returns `Ok(true)` when electronic invoicing is definitively unavailable
/// (DIAN disabled), so Rust answers `{ available: false, identificationTypes: [] }`
/// in sub-millisecond time. Returns `Ok(false)` when DIAN is enabled so Fastify
/// runs full CO numbering-range validation.
pub fn is_electronic_invoice_fast_unavailable(
    conn: &Connection,
    tenant_id: &str,
) -> Result<bool, DbError> {
    let settings = crate::companies::read_tenant_settings_json(conn, tenant_id)?;
    let flag = settings
        .get("fiscal_dian_enabled")
        .or_else(|| settings.get("fiscalDianEnabled"));
    let dian_on = match flag {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s == "true",
        Some(Value::Number(n)) => n.as_i64() == Some(1),
        _ => false,
    };
    Ok(!dian_on)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleDraftListItem {
    pub id: String,
    pub sale_number: String,
    pub customer_id: Option<String>,
    pub customer_name: Option<String>,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub total: f64,
    pub notes: Option<String>,
    pub suspended_at: Option<String>,
    pub suspended_by: Option<String>,
    pub resumed_by: Option<String>,
    pub resumed_device_id: Option<String>,
    pub suspended_label: Option<String>,
    pub carried_over: bool,
    pub restaurant_check_label: Option<String>,
    pub restaurant_check_id: Option<String>,
    pub table_id: Option<String>,
    pub table_name: Option<String>,
    pub created_by: String,
    pub cash_session_id: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub item_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListSaleDraftsResult {
    pub items: Vec<SaleDraftListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[allow(clippy::too_many_arguments)]
pub fn list_sale_drafts(
    conn: &Connection,
    tenant_id: &str,
    user_id: &str,
    user_role: &str,
    paired_site_id: Option<&str>,
    site_filter: Option<&str>,
    search: Option<&str>,
    page: i64,
    per_page: i64,
) -> Result<ListSaleDraftsResult, DbError> {
    let mut conds = vec![
        "s.tenant_id = ?".to_string(),
        "s.status = 'draft'".to_string(),
    ];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if user_role == "cashier" {
        if let Some(sf) = site_filter {
            conds.push(
                "((s.suspended_at IS NULL AND s.resumed_by = ?)
                  OR (s.suspended_at IS NOT NULL AND (
                    (s.suspended_by = ? OR (s.suspended_by IS NULL AND s.created_by = ?))
                    OR EXISTS (
                      SELECT 1 FROM restaurant_checks rc
                      INNER JOIN restaurant_services rs
                        ON rs.id = rc.service_id AND rs.tenant_id = ?
                      WHERE rc.tenant_id = ?
                        AND rc.sale_id = s.id
                        AND rc.status = 'open'
                        AND rs.status = 'open'
                        AND rs.site_id = ?
                        AND rs.table_id = s.table_id
                    )
                  )))"
                .to_string(),
            );
            vals.push(SqlValue::Text(user_id.to_string()));
            vals.push(SqlValue::Text(user_id.to_string()));
            vals.push(SqlValue::Text(user_id.to_string()));
            vals.push(SqlValue::Text(tenant_id.to_string()));
            vals.push(SqlValue::Text(tenant_id.to_string()));
            vals.push(SqlValue::Text(sf.to_string()));
        } else {
            conds.push(
                "((s.suspended_at IS NULL AND s.resumed_by = ?)
                  OR (s.suspended_at IS NOT NULL AND (
                    s.suspended_by = ? OR (s.suspended_by IS NULL AND s.created_by = ?)
                  )))"
                .to_string(),
            );
            vals.push(SqlValue::Text(user_id.to_string()));
            vals.push(SqlValue::Text(user_id.to_string()));
            vals.push(SqlValue::Text(user_id.to_string()));
        }
    } else {
        conds.push(
            "(s.suspended_at IS NOT NULL OR (s.suspended_at IS NULL AND s.resumed_by = ?))"
                .to_string(),
        );
        vals.push(SqlValue::Text(user_id.to_string()));
    }

    if let Some(reachable_site) = site_filter.or(paired_site_id) {
        conds.push(
            "(s.cash_session_id IS NULL OR s.cash_session_id IN (
                SELECT id FROM cash_sessions WHERE site_id = ? AND tenant_id = ?
             )) AND (s.table_id IS NULL OR s.table_id IN (
                SELECT id FROM restaurant_tables WHERE site_id = ? AND tenant_id = ?
             ))"
            .to_string(),
        );
        vals.push(SqlValue::Text(reachable_site.to_string()));
        vals.push(SqlValue::Text(tenant_id.to_string()));
        vals.push(SqlValue::Text(reachable_site.to_string()));
        vals.push(SqlValue::Text(tenant_id.to_string()));
    }

    if let Some(s) = search.filter(|q| !q.is_empty()) {
        let pat = format!("%{}%", s.to_lowercase());
        conds.push(
            "(lower(s.sale_number) LIKE ?
              OR lower(coalesce(s.suspended_label, '')) LIKE ?
              OR lower(coalesce((SELECT rc.label FROM restaurant_checks rc WHERE rc.tenant_id = ? AND rc.sale_id = s.id LIMIT 1), '')) LIKE ?)"
                .to_string(),
        );
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(tenant_id.to_string()));
        vals.push(SqlValue::Text(pat));
    }

    let where_sql = conds.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM sales s WHERE {where_sql}");
    let total_items: i64 = conn.query_row(
        &count_sql,
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;

    let offset = (page - 1) * per_page;
    let mut select_vals: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
    ];
    select_vals.extend(vals);
    select_vals.push(SqlValue::Integer(per_page));
    select_vals.push(SqlValue::Integer(offset));

    let sql = format!(
        "SELECT
            s.id, s.sale_number, s.customer_id, c.name,
            s.subtotal, s.tax_amount, s.total, s.notes,
            s.suspended_at, s.suspended_by, s.resumed_by, s.resumed_device_id,
            s.suspended_label,
            CASE WHEN s.carried_over_at IS NOT NULL AND s.carried_over_at >= s.suspended_at THEN 1 ELSE 0 END,
            (SELECT rc.label FROM restaurant_checks rc WHERE rc.tenant_id = ? AND rc.sale_id = s.id LIMIT 1),
            (SELECT rc.id FROM restaurant_checks rc WHERE rc.tenant_id = ? AND rc.sale_id = s.id LIMIT 1),
            s.table_id, rt.name, s.created_by, s.cash_session_id,
            s.created_at, s.updated_at,
            (SELECT COUNT(*) FROM sale_items si WHERE si.sale_id = s.id)
         FROM sales s
         LEFT JOIN customers c ON s.customer_id = c.id AND c.tenant_id = ?
         LEFT JOIN restaurant_tables rt ON s.table_id = rt.id AND rt.tenant_id = ?
         WHERE {where_sql}
         ORDER BY s.suspended_at DESC, s.id DESC
         LIMIT ? OFFSET ?"
    );
    let mut stmt = conn.prepare(&sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(select_vals), |r| {
            Ok(SaleDraftListItem {
                id: r.get(0)?,
                sale_number: r.get(1)?,
                customer_id: r.get(2)?,
                customer_name: r.get(3)?,
                subtotal: r.get(4)?,
                tax_amount: r.get(5)?,
                total: r.get(6)?,
                notes: r.get(7)?,
                suspended_at: r.get(8)?,
                suspended_by: r.get(9)?,
                resumed_by: r.get(10)?,
                resumed_device_id: r.get(11)?,
                suspended_label: r.get(12)?,
                carried_over: r.get::<_, i64>(13)? != 0,
                restaurant_check_label: r.get(14)?,
                restaurant_check_id: r.get(15)?,
                table_id: r.get(16)?,
                table_name: r.get(17)?,
                created_by: r.get(18)?,
                cash_session_id: r.get(19)?,
                created_at: r.get(20)?,
                updated_at: r.get(21)?,
                item_count: r.get(22)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + per_page - 1) / per_page
    };

    Ok(ListSaleDraftsResult {
        items,
        page,
        per_page,
        total_items,
        total_pages,
    })
}

fn deserialize_tri_str<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct UpdateSaleInput {
    pub id: String,
    pub payment_method: Option<String>,
    pub payment_status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_str")]
    pub notes: Option<Option<String>>,
}

#[derive(Debug)]
pub enum UpdateSaleError {
    NotFound,
    VoidedForbidden,
    PaymentStatusReturnManaged,
    Db(DbError),
}

impl From<DbError> for UpdateSaleError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for UpdateSaleError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

pub fn update_sale_tx(
    conn: &mut Connection,
    tenant_id: &str,
    input: &UpdateSaleInput,
) -> Result<VoidedSaleRow, UpdateSaleError> {
    let existing = read_sale_row(conn, tenant_id, &input.id)?.ok_or(UpdateSaleError::NotFound)?;
    if existing.status == "voided" {
        return Err(UpdateSaleError::VoidedForbidden);
    }
    if input.payment_status.is_some() && existing.return_state.is_some() {
        return Err(UpdateSaleError::PaymentStatusReturnManaged);
    }

    let now = now_iso_utc();
    let next_sync_version = existing.sync_version.unwrap_or(0) + 1;
    let next_method = input
        .payment_method
        .clone()
        .unwrap_or_else(|| existing.payment_method.clone());
    let next_pay_status = input
        .payment_status
        .clone()
        .unwrap_or_else(|| existing.payment_status.clone());
    let next_notes = input
        .notes
        .clone()
        .unwrap_or_else(|| existing.notes.clone());

    let mut sync_map = Map::new();
    sync_map.insert("id".to_string(), json!(input.id));
    sync_map.insert("updatedAt".to_string(), json!(now));
    sync_map.insert("syncStatus".to_string(), json!("pending"));
    sync_map.insert("syncVersion".to_string(), json!(next_sync_version));
    if let Some(ref m) = input.payment_method {
        sync_map.insert("paymentMethod".to_string(), json!(m));
    }
    if let Some(ref ps) = input.payment_status {
        sync_map.insert("paymentStatus".to_string(), json!(ps));
    }
    if let Some(ref n) = input.notes {
        sync_map.insert("notes".to_string(), json!(n));
    }
    let sync_payload = Value::Object(sync_map);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "UPDATE sales
         SET payment_method = ?1,
             payment_status = ?2,
             notes = ?3,
             updated_at = ?4,
             sync_status = 'pending',
             sync_version = ?5
         WHERE id = ?6 AND tenant_id = ?7",
        params![
            next_method,
            next_pay_status,
            next_notes,
            now,
            next_sync_version,
            input.id,
            tenant_id,
        ],
    )?;

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: &input.id,
            operation: "update",
            data: &sync_payload,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    tx.commit()?;

    read_sale_row(conn, tenant_id, &input.id)?.ok_or(UpdateSaleError::NotFound)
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
