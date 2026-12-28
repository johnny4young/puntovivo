//! Supplier accounts payable (`providerPayables.*`):
//! - `overview`, `availablePurchases`
//! - `createInvoice`, `createOpeningBalance`, `recordPayment`, `recordCredit`
//! - Shared `find_linked_payable_invoice_id` & `compute_net_kept_goods`

use std::collections::{HashMap, HashSet};

use chrono::{Datelike, NaiveDate, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::cash_sessions::{assert_cash_session_still_open, insert_cash_movement_in_tx};
use crate::dashboard::parse_supported_timezone;
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::inventory_write::round_quantity;
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx, enqueue_sync_with_priority_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const AVAILABLE_PURCHASES_LIMIT: i64 = 100;
const PROVIDER_PAYABLE_PARENT_SYNC_PRIORITY: f64 = 5.1;
const PROVIDER_PAYABLE_INVOICE_LINK_SYNC_PRIORITY: f64 = 4.9;

#[derive(Debug)]
pub enum ProviderPayableError {
    NotFound {
        error_code: Option<&'static str>,
        message: String,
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
    Internal {
        error_code: Option<&'static str>,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for ProviderPayableError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for ProviderPayableError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

/// Finds a supplier invoice (open or paid) linked to a purchase via either the
/// M:N consolidation bridge or the legacy direct `purchase_id` FK.
pub fn find_linked_payable_invoice_id(
    conn: &Connection,
    tenant_id: &str,
    purchase_id: &str,
) -> Result<Option<String>, DbError> {
    let bridge: Option<String> = conn
        .query_row(
            "SELECT invoice_id
             FROM provider_payable_invoice_purchases
             WHERE tenant_id = ?1 AND purchase_id = ?2
             LIMIT 1",
            params![tenant_id, purchase_id],
            |r| r.get(0),
        )
        .optional()?;
    if bridge.is_some() {
        return Ok(bridge);
    }
    let direct: Option<String> = conn
        .query_row(
            "SELECT id
             FROM provider_payable_invoices
             WHERE tenant_id = ?1 AND purchase_id = ?2
             LIMIT 1",
            params![tenant_id, purchase_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(direct)
}

#[derive(Debug, Clone, Default)]
pub struct NetKeptProductSummary {
    pub net_quantity: f64,
    pub net_total: f64,
    pub returned_quantity: f64,
    pub returned_total: f64,
}

#[derive(Debug, Clone, Default)]
pub struct NetKeptGoodsResult {
    pub by_product: HashMap<String, NetKeptProductSummary>,
    pub total_by_purchase: HashMap<String, f64>,
    pub total: f64,
    pub has_items: bool,
}

/// Computes net kept goods across a set of purchases after supplier returns.
/// Shared single source of truth between the picker (`availablePurchases`) and
/// the invoice reconciliation validator (`createInvoice`).
pub fn compute_net_kept_goods(
    conn: &Connection,
    tenant_id: &str,
    linked_purchase_ids: &[String],
) -> Result<NetKeptGoodsResult, DbError> {
    if linked_purchase_ids.is_empty() {
        return Ok(NetKeptGoodsResult::default());
    }

    let ph_items: String = (0..linked_purchase_ids.len())
        .map(|i| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let item_params: Vec<SqlValue> = linked_purchase_ids
        .iter()
        .map(|id| SqlValue::Text(id.clone()))
        .collect();

    struct ReceivedRow {
        id: String,
        purchase_id: String,
        product_id: String,
        quantity: f64,
        unit_equivalence: f64,
        total: f64,
    }
    let mut recv_stmt = conn.prepare(&format!(
        "SELECT id, purchase_id, product_id, quantity, unit_equivalence, total
         FROM purchase_items
         WHERE purchase_id IN ({ph_items})"
    ))?;
    let received_items: Vec<ReceivedRow> = recv_stmt
        .query_map(params_from_iter(item_params.iter()), |r| {
            Ok(ReceivedRow {
                id: r.get(0)?,
                purchase_id: r.get(1)?,
                product_id: r.get(2)?,
                quantity: r.get(3)?,
                unit_equivalence: r.get(4)?,
                total: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(recv_stmt);

    let ph_ret: String = (0..linked_purchase_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut ret_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    for id in linked_purchase_ids {
        ret_params.push(SqlValue::Text(id.clone()));
    }
    let mut ret_stmt = conn.prepare(&format!(
        "SELECT pri.purchase_item_id,
                sum(pri.quantity * pri.unit_equivalence),
                sum(pri.total)
         FROM purchase_return_items pri
         INNER JOIN purchase_returns pr ON pri.purchase_return_id = pr.id
         WHERE pr.tenant_id = ?1 AND pr.purchase_id IN ({ph_ret})
         GROUP BY pri.purchase_item_id"
    ))?;
    let mut returned_by_item: HashMap<String, (f64, f64)> = HashMap::new();
    for row in ret_stmt.query_map(params_from_iter(ret_params.iter()), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, f64>(1)?,
            r.get::<_, f64>(2)?,
        ))
    })? {
        let (pi_id, base_qty, line_total) = row?;
        returned_by_item.insert(pi_id, (base_qty, line_total));
    }
    drop(ret_stmt);

    let mut by_product: HashMap<String, NetKeptProductSummary> = HashMap::new();
    let mut total_by_purchase: HashMap<String, f64> = HashMap::new();
    let mut total = 0.0_f64;

    for item in &received_items {
        let ret = returned_by_item.get(&item.id).copied();
        let received_qty = round_quantity(item.quantity * item.unit_equivalence, 12);
        let returned_qty = ret.map(|(q, _)| round_quantity(q, 12)).unwrap_or(0.0);
        let net_qty = round_quantity((received_qty - returned_qty).max(0.0), 12);
        let received_total = round_money(item.total);
        let fully_returned = net_qty <= 1e-9;
        let returned_total = if fully_returned {
            received_total
        } else {
            ret.map(|(_, t)| round_money(t)).unwrap_or(0.0)
        };
        let net_total = if fully_returned {
            0.0
        } else {
            round_money((received_total - returned_total).max(0.0))
        };

        let entry = by_product.entry(item.product_id.clone()).or_default();
        entry.net_quantity = round_quantity(entry.net_quantity + net_qty, 12);
        entry.net_total = round_money(entry.net_total + net_total);
        entry.returned_quantity = round_quantity(entry.returned_quantity + returned_qty, 12);
        entry.returned_total = round_money(entry.returned_total + returned_total);

        let pur_sum = total_by_purchase
            .get(&item.purchase_id)
            .copied()
            .unwrap_or(0.0);
        total_by_purchase.insert(item.purchase_id.clone(), round_money(pur_sum + net_total));
        total = round_money(total + net_total);
    }

    Ok(NetKeptGoodsResult {
        by_product,
        total_by_purchase,
        total,
        has_items: !received_items.is_empty(),
    })
}

fn assert_provider(
    conn: &Connection,
    tenant_id: &str,
    provider_id: &str,
) -> Result<(), ProviderPayableError> {
    let exists: Option<String> = conn
        .query_row(
            "SELECT id FROM providers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![provider_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(ProviderPayableError::NotFound {
            error_code: Some("PROVIDER_PAYABLE_PROVIDER_NOT_FOUND"),
            message: "Provider not found".to_string(),
        });
    }
    Ok(())
}

fn assert_document_available(
    conn: &Connection,
    tenant_id: &str,
    provider_id: &str,
    document_number: &str,
    table_name: &str,
) -> Result<(), ProviderPayableError> {
    let existing: Option<String> = conn
        .query_row(
            &format!(
                "SELECT id FROM {table_name}
                 WHERE tenant_id = ?1 AND provider_id = ?2 AND document_number = ?3
                 LIMIT 1"
            ),
            params![tenant_id, provider_id, document_number],
            |r| r.get(0),
        )
        .optional()?;
    if existing.is_some() {
        return Err(ProviderPayableError::Conflict {
            error_code: Some("PROVIDER_PAYABLE_DOCUMENT_DUPLICATE"),
            message: "The supplier document number is already registered".to_string(),
            details: None,
        });
    }
    Ok(())
}

fn require_site_id(site_id: Option<&str>) -> Result<&str, ProviderPayableError> {
    site_id
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ProviderPayableError::BadRequest {
            error_code: Some("PROVIDER_PAYABLE_SITE_REQUIRED"),
            message: "An active site is required".to_string(),
            details: None,
        })
}

// ============================================================================
// providerPayables.availablePurchases
// ============================================================================

#[derive(Debug, Clone)]
pub struct AvailableProviderPurchasesInput {
    pub provider_id: String,
    pub site_id: Option<String>,
    pub search: String,
    pub page: i64,
    pub per_page: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableProviderPurchaseItem {
    pub id: String,
    pub purchase_number: String,
    pub total: f64,
    pub site_id: String,
    pub site_name: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AvailableProviderPurchasesPage {
    pub items: Vec<AvailableProviderPurchaseItem>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
    pub page_count: i64,
}

fn read_available_provider_purchases_in_tx(
    conn: &Connection,
    tenant_id: &str,
    input: &AvailableProviderPurchasesInput,
) -> Result<AvailableProviderPurchasesPage, DbError> {
    let mut where_parts = vec![
        "p.tenant_id = ?1".to_string(),
        "p.provider_id = ?2".to_string(),
        "p.status IN ('completed', 'partial_returned')".to_string(),
        "s.tenant_id = ?1".to_string(),
        "inv.id IS NULL".to_string(),
        "br.id IS NULL".to_string(),
    ];
    let mut sql_params: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(input.provider_id.clone()),
    ];
    if let Some(ref sid) = input.site_id {
        sql_params.push(SqlValue::Text(sid.clone()));
        where_parts.push(format!("p.site_id = ?{}", sql_params.len()));
    }
    if !input.search.is_empty() {
        sql_params.push(SqlValue::Text(input.search.clone()));
        where_parts.push(format!(
            "instr(lower(p.purchase_number), lower(?{})) > 0",
            sql_params.len()
        ));
    }
    let where_sql = where_parts.join(" AND ");
    let from_sql = "FROM purchases p
         INNER JOIN sites s ON p.site_id = s.id
         LEFT JOIN provider_payable_invoices inv
           ON inv.tenant_id = ?1 AND inv.purchase_id = p.id
         LEFT JOIN provider_payable_invoice_purchases br
           ON br.tenant_id = ?1 AND br.purchase_id = p.id";

    let total: i64 = conn.query_row(
        &format!("SELECT count(*) {from_sql} WHERE {where_sql}"),
        params_from_iter(sql_params.iter()),
        |r| r.get(0),
    )?;
    let page_count = ((total + input.per_page - 1) / input.per_page).max(1);
    let page = input.page.min(page_count);
    let offset = (page - 1) * input.per_page;

    let mut rows_params = sql_params;
    rows_params.push(SqlValue::Integer(input.per_page));
    let lim_idx = rows_params.len();
    rows_params.push(SqlValue::Integer(offset));
    let off_idx = rows_params.len();

    let mut stmt = conn.prepare(&format!(
        "SELECT p.id, p.purchase_number, p.total, p.site_id, s.name, p.created_at
         {from_sql}
         WHERE {where_sql}
         ORDER BY p.created_at DESC, p.id DESC
         LIMIT ?{lim_idx} OFFSET ?{off_idx}"
    ))?;
    let raw_rows: Vec<AvailableProviderPurchaseItem> = stmt
        .query_map(params_from_iter(rows_params.iter()), |r| {
            Ok(AvailableProviderPurchaseItem {
                id: r.get(0)?,
                purchase_number: r.get(1)?,
                total: r.get(2)?,
                site_id: r.get(3)?,
                site_name: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let row_ids: Vec<String> = raw_rows.iter().map(|r| r.id.clone()).collect();
    let kept = if row_ids.is_empty() {
        HashMap::new()
    } else {
        compute_net_kept_goods(conn, tenant_id, &row_ids)?.total_by_purchase
    };

    let items = raw_rows
        .into_iter()
        .map(|mut row| {
            if let Some(&kept_total) = kept.get(&row.id) {
                row.total = kept_total;
            }
            row
        })
        .collect();

    Ok(AvailableProviderPurchasesPage {
        items,
        total,
        page,
        per_page: input.per_page,
        page_count,
    })
}

pub fn list_available_provider_purchases(
    conn: &mut Connection,
    tenant_id: &str,
    input: &AvailableProviderPurchasesInput,
) -> Result<AvailableProviderPurchasesPage, ProviderPayableError> {
    assert_provider(conn, tenant_id, &input.provider_id)?;
    let tx = conn.transaction()?;
    let page = read_available_provider_purchases_in_tx(&tx, tenant_id, input)?;
    tx.commit()?;
    Ok(page)
}

// ============================================================================
// providerPayables.overview
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPayableTotals {
    pub invoices: f64,
    pub payments: f64,
    pub credits: f64,
    pub balance: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPayableAging {
    pub current: f64,
    pub days1_to30: f64,
    pub days31_to60: f64,
    pub days61_to90: f64,
    pub days_over90: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPayableInvoiceView {
    pub id: String,
    pub kind: String,
    pub document_number: String,
    pub purchase_id: Option<String>,
    pub purchase_number: Option<String>,
    pub site_id: String,
    pub site_name: String,
    pub issued_at: String,
    pub due_at: String,
    pub amount: f64,
    pub tax_amount: f64,
    pub notes: Option<String>,
    pub created_at: String,
    pub purchase_ids: Vec<String>,
    pub purchase_numbers: Vec<String>,
    pub allocated: f64,
    pub outstanding: f64,
    pub status: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPayableStatementEntry {
    pub id: String,
    pub kind: &'static str,
    pub occurred_at: String,
    pub amount: f64,
    pub reference: String,
    pub note: Option<String>,
    pub balance_after: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderPayableOverview {
    pub totals: ProviderPayableTotals,
    pub aging: ProviderPayableAging,
    pub invoices: Vec<ProviderPayableInvoiceView>,
    pub open_invoices: Vec<ProviderPayableInvoiceView>,
    pub statement: Vec<ProviderPayableStatementEntry>,
    pub available_purchases: Vec<AvailableProviderPurchaseItem>,
    pub available_purchases_total: i64,
    pub available_purchases_truncated: bool,
}

pub fn business_day_number(value: &str) -> Option<i64> {
    let prefix = value.get(0..10)?;
    let bytes = prefix.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    let y: i32 = prefix.get(0..4)?.parse().ok()?;
    let m: u32 = prefix.get(5..7)?.parse().ok()?;
    let d: u32 = prefix.get(8..10)?.parse().ok()?;
    let date = NaiveDate::from_ymd_opt(y, m, d)?;
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1)?;
    Some((date - epoch).num_days())
}

fn current_business_day_number(timezone: &str) -> i64 {
    let now = Utc::now();
    let local_date = if let Some(tz) = parse_supported_timezone(timezone) {
        now.with_timezone(&tz).date_naive()
    } else {
        now.date_naive()
    };
    let epoch = NaiveDate::from_ymd_opt(1970, 1, 1).expect("unix epoch valid");
    (local_date - epoch).num_days()
}

pub fn get_provider_payable_overview(
    conn: &mut Connection,
    tenant_id: &str,
    provider_id: &str,
) -> Result<ProviderPayableOverview, ProviderPayableError> {
    assert_provider(conn, tenant_id, provider_id)?;
    let locale = resolve_tenant_locale(conn, tenant_id)?;

    struct RawInvoiceRow {
        id: String,
        kind: String,
        document_number: String,
        purchase_id: Option<String>,
        purchase_number: Option<String>,
        site_id: String,
        site_name: String,
        issued_at: String,
        due_at: String,
        amount: f64,
        tax_amount: f64,
        notes: Option<String>,
        created_at: String,
    }
    let mut inv_stmt = conn.prepare(
        "SELECT
            inv.id, inv.kind, inv.document_number, inv.purchase_id,
            p.purchase_number, inv.site_id, s.name, inv.issued_at,
            inv.due_at, inv.amount, inv.tax_amount, inv.notes, inv.created_at
         FROM provider_payable_invoices inv
         INNER JOIN sites s ON inv.site_id = s.id
         LEFT JOIN purchases p
           ON inv.purchase_id = p.id
          AND p.tenant_id = ?1
          AND p.provider_id = ?2
         WHERE inv.tenant_id = ?1
           AND inv.provider_id = ?2
           AND s.tenant_id = ?1
         ORDER BY inv.due_at ASC, inv.created_at ASC",
    )?;
    let invoices: Vec<RawInvoiceRow> = inv_stmt
        .query_map(params![tenant_id, provider_id], |r| {
            Ok(RawInvoiceRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                document_number: r.get(2)?,
                purchase_id: r.get(3)?,
                purchase_number: r.get(4)?,
                site_id: r.get(5)?,
                site_name: r.get(6)?,
                issued_at: r.get(7)?,
                due_at: r.get(8)?,
                amount: r.get(9)?,
                tax_amount: r.get(10)?,
                notes: r.get(11)?,
                created_at: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(inv_stmt);

    let mut link_stmt = conn.prepare(
        "SELECT br.invoice_id, p.id, p.purchase_number
         FROM provider_payable_invoice_purchases br
         INNER JOIN purchases p
           ON br.purchase_id = p.id
          AND p.tenant_id = ?1
          AND p.provider_id = ?2
         WHERE br.tenant_id = ?1
           AND br.invoice_id IN (
             SELECT id FROM provider_payable_invoices
             WHERE tenant_id = ?1 AND provider_id = ?2
           )
         ORDER BY p.purchase_number ASC, p.id ASC",
    )?;
    let mut links_by_invoice: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for row in link_stmt.query_map(params![tenant_id, provider_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })? {
        let (inv_id, pid, pnum) = row?;
        links_by_invoice
            .entry(inv_id)
            .or_default()
            .push((pid, pnum));
    }
    drop(link_stmt);

    let mut alloc_stmt = conn.prepare(
        "SELECT invoice_id, COALESCE(SUM(amount), 0)
         FROM provider_payable_allocations
         WHERE tenant_id = ?1
           AND provider_id = ?2
           AND invoice_id IN (
             SELECT id FROM provider_payable_invoices
             WHERE tenant_id = ?1 AND provider_id = ?2
           )
         GROUP BY invoice_id",
    )?;
    let mut allocated_by_invoice: HashMap<String, f64> = HashMap::new();
    for row in alloc_stmt.query_map(params![tenant_id, provider_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (inv_id, amt) = row?;
        allocated_by_invoice.insert(inv_id, round_money(amt));
    }
    drop(alloc_stmt);

    let mut enriched_invoices = Vec::with_capacity(invoices.len());
    let mut invoice_total = 0.0_f64;
    for inv in &invoices {
        invoice_total = round_money(invoice_total + inv.amount);
        let allocated = allocated_by_invoice.get(&inv.id).copied().unwrap_or(0.0);
        let outstanding = round_money(inv.amount - allocated);
        let (purchase_ids, purchase_numbers) = match links_by_invoice.get(&inv.id) {
            Some(links) if !links.is_empty() => (
                links.iter().map(|(id, _)| id.clone()).collect(),
                links.iter().map(|(_, num)| num.clone()).collect(),
            ),
            _ => (
                inv.purchase_id.clone().into_iter().collect(),
                inv.purchase_number.clone().into_iter().collect(),
            ),
        };
        let status = if outstanding <= 0.0 {
            "paid"
        } else if allocated > 0.0 {
            "partial"
        } else {
            "open"
        };
        enriched_invoices.push(ProviderPayableInvoiceView {
            id: inv.id.clone(),
            kind: inv.kind.clone(),
            document_number: inv.document_number.clone(),
            purchase_id: inv.purchase_id.clone(),
            purchase_number: inv.purchase_number.clone(),
            site_id: inv.site_id.clone(),
            site_name: inv.site_name.clone(),
            issued_at: inv.issued_at.clone(),
            due_at: inv.due_at.clone(),
            amount: inv.amount,
            tax_amount: inv.tax_amount,
            notes: inv.notes.clone(),
            created_at: inv.created_at.clone(),
            purchase_ids,
            purchase_numbers,
            allocated,
            outstanding,
            status,
        });
    }

    let open_invoices: Vec<ProviderPayableInvoiceView> = enriched_invoices
        .iter()
        .filter(|inv| inv.outstanding > 0.0)
        .cloned()
        .collect();

    let payment_total: f64 = conn.query_row(
        "SELECT COALESCE(SUM(amount), 0)
         FROM provider_payable_payments
         WHERE tenant_id = ?1 AND provider_id = ?2",
        params![tenant_id, provider_id],
        |r| r.get(0),
    )?;
    let credit_total: f64 = conn.query_row(
        "SELECT COALESCE(SUM(amount), 0)
         FROM provider_payable_credits
         WHERE tenant_id = ?1 AND provider_id = ?2",
        params![tenant_id, provider_id],
        |r| r.get(0),
    )?;

    let mut aging = ProviderPayableAging {
        current: 0.0,
        days1_to30: 0.0,
        days31_to60: 0.0,
        days61_to90: 0.0,
        days_over90: 0.0,
    };
    let today = current_business_day_number(&locale.timezone);
    for inv in &open_invoices {
        match business_day_number(&inv.due_at) {
            None => aging.current = round_money(aging.current + inv.outstanding),
            Some(due_day) if due_day >= today => {
                aging.current = round_money(aging.current + inv.outstanding);
            }
            Some(due_day) => {
                let days = (today - due_day).max(0);
                if days <= 30 {
                    aging.days1_to30 = round_money(aging.days1_to30 + inv.outstanding);
                } else if days <= 60 {
                    aging.days31_to60 = round_money(aging.days31_to60 + inv.outstanding);
                } else if days <= 90 {
                    aging.days61_to90 = round_money(aging.days61_to90 + inv.outstanding);
                } else {
                    aging.days_over90 = round_money(aging.days_over90 + inv.outstanding);
                }
            }
        }
    }

    struct ChronoRow {
        id: String,
        kind: &'static str,
        occurred_at: String,
        amount: f64,
        reference: String,
        note: Option<String>,
        recorded_at: String,
        sort_order: u8,
    }
    let mut chronological: Vec<ChronoRow> = Vec::new();
    for inv in &invoices {
        chronological.push(ChronoRow {
            id: inv.id.clone(),
            kind: if inv.kind == "opening_balance" {
                "opening_balance"
            } else {
                "invoice"
            },
            occurred_at: inv.issued_at.clone(),
            amount: inv.amount,
            reference: inv.document_number.clone(),
            note: inv.notes.clone(),
            recorded_at: inv.created_at.clone(),
            sort_order: 0,
        });
    }

    let mut pay_stmt = conn.prepare(
        "SELECT id, paid_at, amount, reference, notes, method, created_at
         FROM provider_payable_payments
         WHERE tenant_id = ?1 AND provider_id = ?2",
    )?;
    for row in pay_stmt.query_map(params![tenant_id, provider_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, Option<String>>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
        ))
    })? {
        let (id, occurred_at, amount, reference, notes, method, created_at) = row?;
        chronological.push(ChronoRow {
            id,
            kind: "payment",
            occurred_at,
            amount: -amount,
            reference: reference.unwrap_or(method),
            note: notes,
            recorded_at: created_at,
            sort_order: 2,
        });
    }
    drop(pay_stmt);

    let mut cred_stmt = conn.prepare(
        "SELECT id, credited_at, amount, document_number, reason, created_at
         FROM provider_payable_credits
         WHERE tenant_id = ?1 AND provider_id = ?2",
    )?;
    for row in cred_stmt.query_map(params![tenant_id, provider_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
        ))
    })? {
        let (id, occurred_at, amount, doc_num, reason, created_at) = row?;
        chronological.push(ChronoRow {
            id,
            kind: "credit",
            occurred_at,
            amount: -amount,
            reference: doc_num,
            note: Some(reason),
            recorded_at: created_at,
            sort_order: 1,
        });
    }
    drop(cred_stmt);

    chronological.sort_by(|a, b| {
        a.occurred_at
            .cmp(&b.occurred_at)
            .then_with(|| a.sort_order.cmp(&b.sort_order))
            .then_with(|| a.recorded_at.cmp(&b.recorded_at))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut running = 0.0_f64;
    let mut statement: Vec<ProviderPayableStatementEntry> = chronological
        .into_iter()
        .map(|entry| {
            running = round_money(running + entry.amount);
            ProviderPayableStatementEntry {
                id: entry.id,
                kind: entry.kind,
                occurred_at: entry.occurred_at,
                amount: entry.amount,
                reference: entry.reference,
                note: entry.note,
                balance_after: running,
            }
        })
        .collect();
    statement.reverse();

    let tx = conn.transaction()?;
    let purchase_page = read_available_provider_purchases_in_tx(
        &tx,
        tenant_id,
        &AvailableProviderPurchasesInput {
            provider_id: provider_id.to_string(),
            site_id: None,
            search: String::new(),
            page: 1,
            per_page: AVAILABLE_PURCHASES_LIMIT,
        },
    )?;
    tx.commit()?;

    let available_purchases_total = purchase_page.total;
    let available_purchases_truncated =
        available_purchases_total > (purchase_page.items.len() as i64);

    Ok(ProviderPayableOverview {
        totals: ProviderPayableTotals {
            invoices: invoice_total,
            payments: round_money(payment_total),
            credits: round_money(credit_total),
            balance: round_money(invoice_total - payment_total - credit_total),
        },
        aging,
        invoices: enriched_invoices,
        open_invoices,
        statement,
        available_purchases: purchase_page.items,
        available_purchases_total,
        available_purchases_truncated,
    })
}

// ============================================================================
// providerPayables.createInvoice
// ============================================================================

#[derive(Debug, Clone)]
pub struct ProviderInvoiceLineInput {
    pub product_id: String,
    pub quantity: f64,
    pub unit_cost: f64,
}

#[derive(Debug, Clone)]
pub struct CreateProviderInvoiceArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub site_id: Option<&'a str>,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub provider_id: &'a str,
    pub purchase_id: Option<&'a str>,
    pub purchase_ids: Option<&'a [String]>,
    pub lines: Option<&'a [ProviderInvoiceLineInput]>,
    pub document_number: &'a str,
    pub issued_at: &'a str,
    pub due_at: &'a str,
    pub amount: f64,
    pub tax_amount: Option<f64>,
    pub notes: Option<&'a str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreatedProviderInvoice {
    pub id: String,
    pub provider_id: String,
    pub amount: f64,
}

pub fn create_provider_invoice_tx(
    conn: &mut Connection,
    args: &CreateProviderInvoiceArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<CreatedProviderInvoice, ProviderPayableError> {
    let now = now_iso_utc();
    let invoice_id = nanoid_21();
    let amount = round_money(args.amount);
    let tax_amount = round_money(args.tax_amount.unwrap_or(0.0));

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_provider(&tx, args.tenant_id, args.provider_id)?;
    assert_document_available(
        &tx,
        args.tenant_id,
        args.provider_id,
        args.document_number,
        "provider_payable_invoices",
    )?;

    let linked_purchase_ids: Vec<String> = match args.purchase_ids {
        Some(list) if !list.is_empty() => list.to_vec(),
        _ => args
            .purchase_id
            .map(|id| vec![id.to_string()])
            .unwrap_or_default(),
    };

    let mut has_partial_returned_purchase = false;
    let site_id: String = if !linked_purchase_ids.is_empty() {
        let mut seen = HashSet::new();
        let mut linked_sites = HashSet::new();
        for pid in &linked_purchase_ids {
            if !seen.insert(pid.as_str()) {
                return Err(ProviderPayableError::Conflict {
                    error_code: Some("PROVIDER_PAYABLE_PURCHASE_DUPLICATED"),
                    message: "A purchase cannot be listed twice in one invoice".to_string(),
                    details: None,
                });
            }
            let pur: Option<(String, String, String)> = tx
                .query_row(
                    "SELECT provider_id, site_id, status
                     FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                    params![pid, args.tenant_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?;
            let Some((pur_provider, pur_site, pur_status)) = pur else {
                return Err(ProviderPayableError::Conflict {
                    error_code: Some("PROVIDER_PAYABLE_PURCHASE_MISMATCH"),
                    message: "Purchase does not belong to the selected provider".to_string(),
                    details: None,
                });
            };
            if pur_provider != args.provider_id {
                return Err(ProviderPayableError::Conflict {
                    error_code: Some("PROVIDER_PAYABLE_PURCHASE_MISMATCH"),
                    message: "Purchase does not belong to the selected provider".to_string(),
                    details: None,
                });
            }
            if !matches!(pur_status.as_str(), "completed" | "partial_returned") {
                return Err(ProviderPayableError::Conflict {
                    error_code: Some("PROVIDER_PAYABLE_PURCHASE_NOT_COMPLETED"),
                    message: "Only a completed or partially returned purchase can be linked to a supplier invoice".to_string(),
                    details: None,
                });
            }
            if pur_status == "partial_returned" {
                has_partial_returned_purchase = true;
            }
            if find_linked_payable_invoice_id(&tx, args.tenant_id, pid)?.is_some() {
                return Err(ProviderPayableError::Conflict {
                    error_code: Some("PROVIDER_PAYABLE_PURCHASE_ALREADY_INVOICED"),
                    message: "Purchase already has a supplier invoice".to_string(),
                    details: None,
                });
            }
            linked_sites.insert(pur_site);
        }
        if linked_sites.len() > 1 {
            return Err(ProviderPayableError::Conflict {
                error_code: Some("PROVIDER_PAYABLE_PURCHASE_SITE_MISMATCH"),
                message: "Purchases consolidated by one invoice must belong to the same site"
                    .to_string(),
                details: None,
            });
        }
        linked_sites.into_iter().next().expect("non-empty sites")
    } else {
        require_site_id(args.site_id)?.to_string()
    };

    if let Some(lines) = args.lines
        && !lines.is_empty()
    {
        let net_kept = compute_net_kept_goods(&tx, args.tenant_id, &linked_purchase_ids)?;
        let mut line_totals: HashMap<String, (f64, f64)> = HashMap::new();
        for line in lines {
            let entry = line_totals
                .entry(line.product_id.clone())
                .or_insert((0.0, 0.0));
            entry.0 += line.quantity;
            entry.1 = round_money(entry.1 + round_money(line.quantity * line.unit_cost));
        }

        let mut all_products: Vec<String> = net_kept
            .by_product
            .keys()
            .chain(line_totals.keys())
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        all_products.sort();

        let mut discrepancies = Vec::new();
        for pid in all_products {
            let kept = net_kept.by_product.get(&pid);
            let inv_row = line_totals.get(&pid).copied();
            let net_qty = kept.map(|k| k.net_quantity).unwrap_or(0.0);
            let ret_qty = kept.map(|k| k.returned_quantity).unwrap_or(0.0);
            let net_total = kept.map(|k| k.net_total).unwrap_or(0.0);
            let ret_total = kept.map(|k| k.returned_total).unwrap_or(0.0);
            let inv_qty = inv_row.map(|(q, _)| q).unwrap_or(0.0);
            let inv_total = inv_row.map(|(_, t)| round_money(t)).unwrap_or(0.0);
            if (net_qty - inv_qty).abs() > 1e-9 {
                discrepancies.push(format!(
                    "product {pid}: invoiced {inv_qty} but received {net_qty} base units after {ret_qty} returned"
                ));
            } else if (net_total - inv_total).abs() > 0.005 {
                discrepancies.push(format!(
                    "product {pid}: invoiced {inv_total:.2} but received {net_total:.2} after {ret_total:.2} returned"
                ));
            }
        }
        if !discrepancies.is_empty() {
            return Err(ProviderPayableError::Conflict {
                error_code: Some("PROVIDER_PAYABLE_INVOICE_LINES_MISMATCH"),
                message: format!(
                    "Invoice lines do not match the received goods: {}",
                    discrepancies.join("; ")
                ),
                details: None,
            });
        }

        let lines_total = round_money(line_totals.values().map(|(_, t)| *t).sum::<f64>());
        let expected_amount = round_money(lines_total + tax_amount);
        if (expected_amount - amount).abs() > 0.005 {
            return Err(ProviderPayableError::Conflict {
                error_code: Some("PROVIDER_PAYABLE_INVOICE_AMOUNT_MISMATCH"),
                message: format!(
                    "Invoice amount {amount:.2} does not match lines total {lines_total:.2} plus tax {tax_amount:.2} ({expected_amount:.2})"
                ),
                details: None,
            });
        }
    } else if has_partial_returned_purchase {
        let net_kept = compute_net_kept_goods(&tx, args.tenant_id, &linked_purchase_ids)?;
        if net_kept.has_items {
            let expected_amount = round_money(net_kept.total + tax_amount);
            if (expected_amount - amount).abs() > 0.005 {
                return Err(ProviderPayableError::Conflict {
                    error_code: Some("PROVIDER_PAYABLE_INVOICE_AMOUNT_MISMATCH"),
                    message: format!(
                        "Invoice amount {amount:.2} does not match net received total {:.2} plus tax {tax_amount:.2} ({expected_amount:.2})",
                        net_kept.total
                    ),
                    details: None,
                });
            }
        }
    }

    let single_purchase_id: Option<&str> = if linked_purchase_ids.len() == 1 {
        Some(linked_purchase_ids[0].as_str())
    } else {
        None
    };

    tx.execute(
        "INSERT INTO provider_payable_invoices (
            id, tenant_id, provider_id, site_id, purchase_id, kind,
            document_number, issued_at, due_at, amount, tax_amount, notes,
            created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'invoice', ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
        params![
            invoice_id,
            args.tenant_id,
            args.provider_id,
            site_id,
            single_purchase_id,
            args.document_number,
            args.issued_at,
            args.due_at,
            amount,
            tax_amount,
            args.notes,
            args.user_id,
            now,
        ],
    )?;

    let mut link_ids: Vec<(String, String)> = Vec::with_capacity(linked_purchase_ids.len());
    for pid in &linked_purchase_ids {
        let link_id = nanoid_21();
        tx.execute(
            "INSERT INTO provider_payable_invoice_purchases (
                id, tenant_id, invoice_id, purchase_id, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'pending', 1, ?5)",
            params![link_id, args.tenant_id, invoice_id, pid, now],
        )?;
        link_ids.push((pid.clone(), link_id));
    }

    let after_val = json!({
        "providerId": args.provider_id,
        "purchaseId": single_purchase_id,
        "purchaseIds": linked_purchase_ids,
        "documentNumber": args.document_number,
        "amount": amount,
        "taxAmount": tax_amount,
        "dueAt": args.due_at,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "provider_payable.invoice.create",
            resource_type: "provider_payable",
            resource_id: &invoice_id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "provider_payable_invoices",
            entity_id: &invoice_id,
            operation: "create",
            data: &json!({
                "id": invoice_id,
                "providerId": args.provider_id,
                "siteId": site_id,
                "amount": amount,
                "taxAmount": tax_amount,
                "purchaseIds": linked_purchase_ids,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    for (pid, link_id) in &link_ids {
        enqueue_sync_with_priority_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "provider_payable_invoice_purchases",
                entity_id: link_id,
                operation: "create",
                data: &json!({
                    "id": link_id,
                    "invoiceId": invoice_id,
                    "purchaseId": pid,
                }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
            Some(PROVIDER_PAYABLE_INVOICE_LINK_SYNC_PRIORITY),
        )?;
    }

    let result = CreatedProviderInvoice {
        id: invoice_id,
        provider_id: args.provider_id.to_string(),
        amount,
    };
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "providerPayables.createInvoice",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// providerPayables.createOpeningBalance
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateOpeningBalanceArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub site_id: Option<&'a str>,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub provider_id: &'a str,
    pub as_of: &'a str,
    pub due_at: &'a str,
    pub amount: f64,
    pub note: &'a str,
}

pub fn create_provider_opening_balance_tx(
    conn: &mut Connection,
    args: &CreateOpeningBalanceArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<CreatedProviderInvoice, ProviderPayableError> {
    let site_id = require_site_id(args.site_id)?;
    let now = now_iso_utc();
    let invoice_id = nanoid_21();
    let amount = round_money(args.amount);
    let date_prefix: String = args.as_of.chars().take(10).collect();
    let tail_len = invoice_id.len().saturating_sub(6);
    let suffix = invoice_id[tail_len..].to_ascii_uppercase();
    let document_number = format!("OPEN-{date_prefix}-{suffix}");

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_provider(&tx, args.tenant_id, args.provider_id)?;

    tx.execute(
        "INSERT INTO provider_payable_invoices (
            id, tenant_id, provider_id, site_id, purchase_id, kind,
            document_number, issued_at, due_at, amount, tax_amount, notes,
            created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, NULL, 'opening_balance', ?5, ?6, ?7, ?8, 0, ?9, ?10, 'pending', 1, ?11)",
        params![
            invoice_id,
            args.tenant_id,
            args.provider_id,
            site_id,
            document_number,
            args.as_of,
            args.due_at,
            amount,
            args.note,
            args.user_id,
            now,
        ],
    )?;

    let after_val = json!({
        "providerId": args.provider_id,
        "documentNumber": document_number,
        "amount": amount,
        "asOf": args.as_of,
    });
    let meta_val = json!({ "note": args.note });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "provider_payable.opening.create",
            resource_type: "provider_payable",
            resource_id: &invoice_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "provider_payable_invoices",
            entity_id: &invoice_id,
            operation: "create",
            data: &json!({
                "id": invoice_id,
                "providerId": args.provider_id,
                "siteId": site_id,
                "amount": amount,
                "kind": "opening_balance",
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = CreatedProviderInvoice {
        id: invoice_id,
        provider_id: args.provider_id.to_string(),
        amount,
    };
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "providerPayables.createOpeningBalance",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// Shared allocation insertion for payments & credits
// ============================================================================

#[derive(Debug, Clone)]
pub struct PayableAllocationInput {
    pub invoice_id: String,
    pub amount: f64,
}

#[allow(clippy::too_many_arguments)]
fn insert_allocations_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    provider_id: &str,
    actor_id: &str,
    source_type: &str,
    source_id: &str,
    source_amount: f64,
    allocations: &[PayableAllocationInput],
    now: &str,
    device_id: &str,
    idempotency_key: &str,
    operation_id: &str,
) -> Result<Vec<String>, ProviderPayableError> {
    let allocation_total = round_money(allocations.iter().map(|a| round_money(a.amount)).sum());
    if allocation_total != source_amount {
        return Err(ProviderPayableError::BadRequest {
            error_code: Some("PROVIDER_PAYABLE_ALLOCATION_TOTAL_MISMATCH"),
            message: "The allocations must equal the payment or credit amount".to_string(),
            details: Some(json!({ "amount": source_amount, "allocated": allocation_total })),
        });
    }

    let mut seen_ids = HashSet::new();
    let mut invoice_ids = Vec::with_capacity(allocations.len());
    for a in allocations {
        if !seen_ids.insert(a.invoice_id.as_str()) {
            return Err(ProviderPayableError::BadRequest {
                error_code: Some("PROVIDER_PAYABLE_ALLOCATION_DUPLICATE"),
                message: "Each invoice can be allocated only once per transaction".to_string(),
                details: None,
            });
        }
        invoice_ids.push(a.invoice_id.clone());
    }

    let ph_inv: String = (0..invoice_ids.len())
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(", ");
    let mut inv_params: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(provider_id.to_string()),
    ];
    for id in &invoice_ids {
        inv_params.push(SqlValue::Text(id.clone()));
    }
    let mut inv_stmt = tx.prepare(&format!(
        "SELECT id, amount
         FROM provider_payable_invoices
         WHERE tenant_id = ?1 AND provider_id = ?2 AND id IN ({ph_inv})"
    ))?;
    let mut invoice_by_id: HashMap<String, f64> = HashMap::new();
    for row in inv_stmt.query_map(params_from_iter(inv_params.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (id, amt) = row?;
        invoice_by_id.insert(id, amt);
    }
    drop(inv_stmt);
    if invoice_by_id.len() != invoice_ids.len() {
        return Err(ProviderPayableError::NotFound {
            error_code: Some("PROVIDER_PAYABLE_INVOICE_NOT_FOUND"),
            message: "One or more supplier invoices were not found".to_string(),
        });
    }

    let ph_alloc: String = (0..invoice_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut alloc_params: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    for id in &invoice_ids {
        alloc_params.push(SqlValue::Text(id.clone()));
    }
    let mut alloc_stmt = tx.prepare(&format!(
        "SELECT invoice_id, COALESCE(SUM(amount), 0)
         FROM provider_payable_allocations
         WHERE tenant_id = ?1 AND invoice_id IN ({ph_alloc})
         GROUP BY invoice_id"
    ))?;
    let mut already_allocated: HashMap<String, f64> = HashMap::new();
    for row in alloc_stmt.query_map(params_from_iter(alloc_params.iter()), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (id, amt) = row?;
        already_allocated.insert(id, round_money(amt));
    }
    drop(alloc_stmt);

    let mut allocation_ids = Vec::with_capacity(allocations.len());
    for a in allocations {
        let amount = round_money(a.amount);
        let invoice_amount = invoice_by_id[&a.invoice_id];
        let outstanding = round_money(
            invoice_amount - already_allocated.get(&a.invoice_id).copied().unwrap_or(0.0),
        );
        if amount > outstanding {
            return Err(ProviderPayableError::Conflict {
                error_code: Some("PROVIDER_PAYABLE_ALLOCATION_EXCEEDS_OUTSTANDING"),
                message: "Allocation exceeds the invoice outstanding amount".to_string(),
                details: Some(json!({
                    "invoiceId": a.invoice_id,
                    "outstanding": outstanding,
                    "amount": amount,
                })),
            });
        }
        let alloc_id = nanoid_21();
        let payment_id = if source_type == "payment" {
            Some(source_id)
        } else {
            None
        };
        let credit_id = if source_type == "credit" {
            Some(source_id)
        } else {
            None
        };
        tx.execute(
            "INSERT INTO provider_payable_allocations (
                id, tenant_id, provider_id, invoice_id, source_type,
                payment_id, credit_id, amount, created_by, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', 1, ?10)",
            params![
                alloc_id,
                tenant_id,
                provider_id,
                a.invoice_id,
                source_type,
                payment_id,
                credit_id,
                amount,
                actor_id,
                now,
            ],
        )?;
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "provider_payable_allocations",
                entity_id: &alloc_id,
                operation: "create",
                data: &json!({
                    "id": alloc_id,
                    "providerId": provider_id,
                    "invoiceId": a.invoice_id,
                    "sourceType": source_type,
                    "sourceId": source_id,
                    "amount": amount,
                }),
                device_id: Some(device_id),
                idempotency_key: Some(idempotency_key),
                operation_id: Some(operation_id),
            },
        )?;
        allocation_ids.push(alloc_id);
    }

    Ok(allocation_ids)
}

// ============================================================================
// providerPayables.recordPayment
// ============================================================================

#[derive(Debug, Clone)]
pub struct RecordProviderPaymentArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub site_id: Option<&'a str>,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub provider_id: &'a str,
    pub amount: f64,
    pub method: &'a str,
    pub reference: Option<&'a str>,
    pub paid_at: &'a str,
    pub notes: Option<&'a str>,
    pub allocations: &'a [PayableAllocationInput],
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedProviderPayment {
    pub id: String,
    pub provider_id: String,
    pub amount: f64,
    pub allocation_ids: Vec<String>,
    pub cash_movement_id: Option<String>,
}

pub fn record_provider_payment_tx(
    conn: &mut Connection,
    args: &RecordProviderPaymentArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<RecordedProviderPayment, ProviderPayableError> {
    let site_id = require_site_id(args.site_id)?;
    let now = now_iso_utc();
    let payment_id = nanoid_21();
    let amount = round_money(args.amount);

    let active_cash_session_id: Option<String> = if args.method == "cash" {
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM cash_sessions
                 WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
                 ORDER BY opened_at DESC
                 LIMIT 1",
                params![args.tenant_id, site_id, args.user_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(sid) = found else {
            return Err(ProviderPayableError::BadRequest {
                error_code: Some("CASH_SESSION_REQUIRED"),
                message: "An open cash session is required before completing sales".to_string(),
                details: None,
            });
        };
        Some(sid)
    } else {
        None
    };

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_provider(&tx, args.tenant_id, args.provider_id)?;

    tx.execute(
        "INSERT INTO provider_payable_payments (
            id, tenant_id, provider_id, site_id, amount, method,
            reference, paid_at, notes, created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11)",
        params![
            payment_id,
            args.tenant_id,
            args.provider_id,
            site_id,
            amount,
            args.method,
            args.reference,
            args.paid_at,
            args.notes,
            args.user_id,
            now,
        ],
    )?;

    enqueue_sync_with_priority_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "provider_payable_payments",
            entity_id: &payment_id,
            operation: "create",
            data: &json!({
                "id": payment_id,
                "providerId": args.provider_id,
                "siteId": site_id,
                "amount": amount,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
        Some(PROVIDER_PAYABLE_PARENT_SYNC_PRIORITY),
    )?;

    let allocation_ids = insert_allocations_in_tx(
        &tx,
        args.tenant_id,
        args.provider_id,
        args.user_id,
        "payment",
        &payment_id,
        amount,
        args.allocations,
        &now,
        args.device_id,
        args.idempotency_key,
        args.operation_id,
    )?;

    let mut cash_movement_id: Option<String> = None;
    if let Some(ref session_id) = active_cash_session_id {
        if !assert_cash_session_still_open(&tx, args.tenant_id, session_id)? {
            return Err(ProviderPayableError::BadRequest {
                error_code: Some("CASH_SESSION_REQUIRED"),
                message:
                    "Cash session was closed between the precondition check and the transaction body"
                        .to_string(),
                details: Some(json!({ "cashSessionId": session_id })),
            });
        }
        let note = format!("Supplier payment {}", args.reference.unwrap_or(&payment_id));
        cash_movement_id = insert_cash_movement_in_tx(
            &tx,
            args.tenant_id,
            session_id,
            "paid_out",
            amount,
            Some(&payment_id),
            &note,
            args.user_id,
            &now,
        )?;
        if cash_movement_id.is_none() {
            return Err(ProviderPayableError::Internal {
                error_code: Some("CASH_MOVEMENT_PERSIST_FAILED"),
                message: "Failed to persist the supplier cash payment movement".to_string(),
            });
        }
    }

    let invoice_ids: Vec<&str> = args
        .allocations
        .iter()
        .map(|a| a.invoice_id.as_str())
        .collect();
    let after_val = json!({
        "providerId": args.provider_id,
        "amount": amount,
        "method": args.method,
    });
    let meta_val = json!({
        "invoiceIds": invoice_ids,
        "cashMovementId": cash_movement_id,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "provider_payable.payment.create",
            resource_type: "provider_payable",
            resource_id: &payment_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    let result = RecordedProviderPayment {
        id: payment_id,
        provider_id: args.provider_id.to_string(),
        amount,
        allocation_ids,
        cash_movement_id,
    };
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "providerPayables.recordPayment",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// providerPayables.recordCredit
// ============================================================================

#[derive(Debug, Clone)]
pub struct RecordProviderCreditArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub site_id: Option<&'a str>,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub provider_id: &'a str,
    pub amount: f64,
    pub document_number: &'a str,
    pub credited_at: &'a str,
    pub reason: &'a str,
    pub allocations: &'a [PayableAllocationInput],
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RecordedProviderCredit {
    pub id: String,
    pub provider_id: String,
    pub amount: f64,
    pub allocation_ids: Vec<String>,
}

pub fn record_provider_credit_tx(
    conn: &mut Connection,
    args: &RecordProviderCreditArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<RecordedProviderCredit, ProviderPayableError> {
    let site_id = require_site_id(args.site_id)?;
    let now = now_iso_utc();
    let credit_id = nanoid_21();
    let amount = round_money(args.amount);

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_provider(&tx, args.tenant_id, args.provider_id)?;
    assert_document_available(
        &tx,
        args.tenant_id,
        args.provider_id,
        args.document_number,
        "provider_payable_credits",
    )?;

    tx.execute(
        "INSERT INTO provider_payable_credits (
            id, tenant_id, provider_id, site_id, amount, document_number,
            credited_at, reason, created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 'pending', 1, ?10)",
        params![
            credit_id,
            args.tenant_id,
            args.provider_id,
            site_id,
            amount,
            args.document_number,
            args.credited_at,
            args.reason,
            args.user_id,
            now,
        ],
    )?;

    enqueue_sync_with_priority_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "provider_payable_credits",
            entity_id: &credit_id,
            operation: "create",
            data: &json!({
                "id": credit_id,
                "providerId": args.provider_id,
                "siteId": site_id,
                "amount": amount,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
        Some(PROVIDER_PAYABLE_PARENT_SYNC_PRIORITY),
    )?;

    let allocation_ids = insert_allocations_in_tx(
        &tx,
        args.tenant_id,
        args.provider_id,
        args.user_id,
        "credit",
        &credit_id,
        amount,
        args.allocations,
        &now,
        args.device_id,
        args.idempotency_key,
        args.operation_id,
    )?;

    let invoice_ids: Vec<&str> = args
        .allocations
        .iter()
        .map(|a| a.invoice_id.as_str())
        .collect();
    let after_val = json!({
        "providerId": args.provider_id,
        "documentNumber": args.document_number,
        "amount": amount,
    });
    let meta_val = json!({ "invoiceIds": invoice_ids });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "provider_payable.credit.create",
            resource_type: "provider_payable",
            resource_id: &credit_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    let result = RecordedProviderCredit {
        id: credit_id,
        provider_id: args.provider_id.to_string(),
        amount,
        allocation_ids,
    };
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "providerPayables.recordCredit",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

/// Validates strict ISO calendar day `YYYY-MM-DD` matching Zod's `z.iso.date()`.
pub fn is_valid_calendar_day(value: &str) -> bool {
    if value.len() != 10 {
        return false;
    }
    let bytes = value.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return false;
    }
    let (Ok(y), Ok(m), Ok(d)) = (
        value[0..4].parse::<i32>(),
        value[5..7].parse::<u32>(),
        value[8..10].parse::<u32>(),
    ) else {
        return false;
    };
    NaiveDate::from_ymd_opt(y, m, d)
        .is_some_and(|dt| dt.year() == y && dt.month() == m && dt.day() == d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_iso_calendar_days_and_computes_day_deltas() {
        assert!(is_valid_calendar_day("2026-02-28"));
        assert!(!is_valid_calendar_day("2026-02-29"));
        assert!(is_valid_calendar_day("2024-02-29"));
        assert!(!is_valid_calendar_day("2026-13-01"));
        assert!(!is_valid_calendar_day("2026-02-28T00:00:00Z"));
        assert_eq!(
            business_day_number("2026-05-10").unwrap() - business_day_number("2026-05-01").unwrap(),
            9
        );
    }
}
