//! Accounting export settings & vouchers repository:
//! - `reports.accounting.settings`
//! - `reports.accounting.updateAccounts`
//! - `reports.accounting.rememberSite`
//! - `reports.accounting.vouchers`
//!
//! Reads sale-time frozen snapshots only; never joins `customers` or `products`.

use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::{DateTime, NaiveDate};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter, types::Value as SqlValue};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dashboard::{parse_supported_timezone, resolve_utc_day_window};
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::{DbError, ensure_tenant_site, now_iso_utc};

pub const ACCOUNTING_EXPORT_SETTINGS_VERSION: i64 = 3;
pub const ACCOUNTING_PUC_DEFAULTS_VERSION: i64 = 3;

const RESOLUTION_AUDIT_ACTION: &str = "sale_payment.transfer_reconciliation_resolved";

#[derive(Debug)]
pub enum AccountingReportError {
    InvalidCalendarDay,
    TenantTimezoneInvalid,
    SiteNotFound,
    Db(DbError),
}

impl From<DbError> for AccountingReportError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for AccountingReportError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccountingPaymentMethodPuc {
    pub cash: String,
    pub card: String,
    pub transfer: String,
    pub credit: String,
    pub other: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AccountingPucAccounts {
    pub payment_methods: AccountingPaymentMethodPuc,
    pub income: String,
    pub iva: String,
    pub inc: String,
    pub tips: String,
    pub receivable: String,
    pub store_credit: String,
    pub loyalty: String,
    pub refunds: String,
    pub rounding: String,
    pub transfer_shortfall: String,
    pub transfer_surplus: String,
}

pub fn default_accounting_puc_accounts() -> AccountingPucAccounts {
    AccountingPucAccounts {
        payment_methods: AccountingPaymentMethodPuc {
            cash: "110505".to_string(),
            card: "111005".to_string(),
            transfer: "111005".to_string(),
            credit: "130505".to_string(),
            other: "110505".to_string(),
        },
        income: "413595".to_string(),
        iva: "240802".to_string(),
        inc: "246205".to_string(),
        tips: "238095".to_string(),
        receivable: "130505".to_string(),
        store_credit: "280505".to_string(),
        loyalty: "280505".to_string(),
        refunds: "417595".to_string(),
        rounding: "429581".to_string(),
        transfer_shortfall: "539595".to_string(),
        transfer_surplus: "429505".to_string(),
    }
}

pub fn is_valid_puc_code(value: &str) -> bool {
    let bytes = value.as_bytes();
    (4..=12).contains(&bytes.len())
        && (b'1'..=b'9').contains(&bytes[0])
        && bytes[1..].iter().all(u8::is_ascii_digit)
}

fn valid_code_or(raw: Option<&Value>, fallback: &str) -> String {
    match raw.and_then(Value::as_str) {
        Some(s) if is_valid_puc_code(s) => s.to_string(),
        _ => fallback.to_string(),
    }
}

fn parse_accounts(raw: Option<&Value>) -> AccountingPucAccounts {
    let defaults = default_accounting_puc_accounts();
    let Some(obj) = raw.and_then(Value::as_object) else {
        return defaults;
    };
    let pm = obj.get("paymentMethods").and_then(Value::as_object);
    AccountingPucAccounts {
        payment_methods: AccountingPaymentMethodPuc {
            cash: valid_code_or(
                pm.and_then(|m| m.get("cash")),
                &defaults.payment_methods.cash,
            ),
            card: valid_code_or(
                pm.and_then(|m| m.get("card")),
                &defaults.payment_methods.card,
            ),
            transfer: valid_code_or(
                pm.and_then(|m| m.get("transfer")),
                &defaults.payment_methods.transfer,
            ),
            credit: valid_code_or(
                pm.and_then(|m| m.get("credit")),
                &defaults.payment_methods.credit,
            ),
            other: valid_code_or(
                pm.and_then(|m| m.get("other")),
                &defaults.payment_methods.other,
            ),
        },
        income: valid_code_or(obj.get("income"), &defaults.income),
        iva: valid_code_or(obj.get("iva"), &defaults.iva),
        inc: valid_code_or(obj.get("inc"), &defaults.inc),
        tips: valid_code_or(obj.get("tips"), &defaults.tips),
        receivable: valid_code_or(obj.get("receivable"), &defaults.receivable),
        store_credit: valid_code_or(obj.get("storeCredit"), &defaults.store_credit),
        loyalty: valid_code_or(obj.get("loyalty"), &defaults.loyalty),
        refunds: valid_code_or(obj.get("refunds"), &defaults.refunds),
        rounding: valid_code_or(obj.get("rounding"), &defaults.rounding),
        transfer_shortfall: valid_code_or(
            obj.get("transferShortfall"),
            &defaults.transfer_shortfall,
        ),
        transfer_surplus: valid_code_or(obj.get("transferSurplus"), &defaults.transfer_surplus),
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedAccountingSettings {
    pub schema_version: i64,
    pub puc_defaults_version: i64,
    pub accounts: AccountingPucAccounts,
    pub last_site_id: Option<String>,
}

pub fn resolve_accounting_export_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<ResolvedAccountingSettings, DbError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let root: Value = raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or(Value::Null);
    let ns = root.get("accountingExport").and_then(Value::as_object);
    let accounts = parse_accounts(ns.and_then(|m| m.get("accounts")));
    let last_site_id = ns
        .and_then(|m| m.get("lastSiteId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    Ok(ResolvedAccountingSettings {
        schema_version: ACCOUNTING_EXPORT_SETTINGS_VERSION,
        puc_defaults_version: ACCOUNTING_PUC_DEFAULTS_VERSION,
        accounts,
        last_site_id,
    })
}

fn patch_accounting_namespace(
    conn: &Connection,
    tenant_id: &str,
    patch: Value,
) -> Result<(), DbError> {
    let mut obj = patch.as_object().cloned().unwrap_or_default();
    obj.insert(
        "schemaVersion".to_string(),
        json!(ACCOUNTING_EXPORT_SETTINGS_VERSION),
    );
    obj.insert(
        "pucDefaultsVersion".to_string(),
        json!(ACCOUNTING_PUC_DEFAULTS_VERSION),
    );
    let encoded = serde_json::to_string(&Value::Object(obj)).unwrap_or_else(|_| "{}".to_string());
    let now = now_iso_utc();
    conn.execute(
        "UPDATE tenants
         SET settings = json_set(
             COALESCE(settings, '{}'),
             '$.accountingExport',
             json_patch(
                 COALESCE(json_extract(COALESCE(settings, '{}'), '$.accountingExport'), json('{}')),
                 json(?1)
             )
         ),
         updated_at = ?2
         WHERE id = ?3",
        params![encoded, now, tenant_id],
    )?;
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountingSettingsOutput {
    pub schema_version: i64,
    pub puc_defaults_version: i64,
    pub accounts: AccountingPucAccounts,
    pub defaults: AccountingPucAccounts,
    pub last_site_id: Option<String>,
}

pub fn get_accounting_settings(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
) -> Result<AccountingSettingsOutput, DbError> {
    let resolved = resolve_accounting_export_settings(conn, tenant_id)?;
    let valid_last_site = match resolved.last_site_id {
        Some(ref sid) if ensure_tenant_site(conn, tenant_id, sid)? => Some(sid.clone()),
        _ => None,
    };
    Ok(AccountingSettingsOutput {
        schema_version: ACCOUNTING_EXPORT_SETTINGS_VERSION,
        puc_defaults_version: ACCOUNTING_PUC_DEFAULTS_VERSION,
        accounts: resolved.accounts,
        defaults: default_accounting_puc_accounts(),
        last_site_id: paired_site_id.map(ToString::to_string).or(valid_last_site),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAccountingAccountsOutput {
    pub schema_version: i64,
    pub puc_defaults_version: i64,
    pub accounts: AccountingPucAccounts,
}

#[derive(Debug, Clone)]
pub struct UpdateAccountingAccountsInput {
    pub payment_methods: AccountingPaymentMethodPuc,
    pub income: String,
    pub iva: String,
    pub inc: String,
    pub tips: String,
    pub receivable: String,
    pub store_credit: String,
    pub loyalty: String,
    pub refunds: String,
    pub rounding: Option<String>,
    pub transfer_shortfall: Option<String>,
    pub transfer_surplus: Option<String>,
}

pub fn update_accounting_accounts(
    conn: &Connection,
    tenant_id: &str,
    input: UpdateAccountingAccountsInput,
) -> Result<UpdateAccountingAccountsOutput, DbError> {
    let stored = resolve_accounting_export_settings(conn, tenant_id)?.accounts;
    let merged = AccountingPucAccounts {
        payment_methods: input.payment_methods,
        income: input.income,
        iva: input.iva,
        inc: input.inc,
        tips: input.tips,
        receivable: input.receivable,
        store_credit: input.store_credit,
        loyalty: input.loyalty,
        refunds: input.refunds,
        rounding: input.rounding.unwrap_or(stored.rounding),
        transfer_shortfall: input
            .transfer_shortfall
            .unwrap_or(stored.transfer_shortfall),
        transfer_surplus: input.transfer_surplus.unwrap_or(stored.transfer_surplus),
    };
    let clean = parse_accounts(Some(&serde_json::to_value(&merged).unwrap_or(Value::Null)));
    patch_accounting_namespace(conn, tenant_id, json!({ "accounts": clean }))?;
    let updated = resolve_accounting_export_settings(conn, tenant_id)?;
    Ok(UpdateAccountingAccountsOutput {
        schema_version: updated.schema_version,
        puc_defaults_version: updated.puc_defaults_version,
        accounts: updated.accounts,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RememberAccountingSiteOutput {
    pub last_site_id: Option<String>,
}

pub fn remember_accounting_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
) -> Result<RememberAccountingSiteOutput, AccountingReportError> {
    if let Some(sid) = site_id
        && !ensure_tenant_site(conn, tenant_id, sid)?
    {
        return Err(AccountingReportError::SiteNotFound);
    }
    let normalized = site_id.map(str::trim).filter(|s| !s.is_empty());
    patch_accounting_namespace(conn, tenant_id, json!({ "lastSiteId": normalized }))?;
    let updated = resolve_accounting_export_settings(conn, tenant_id)?;
    Ok(RememberAccountingSiteOutput {
        last_site_id: updated.last_site_id,
    })
}

// ============================================================================
// reports.accounting.vouchers
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountingVoucherLine {
    pub product_name_snapshot: Option<String>,
    pub product_sku_snapshot: Option<String>,
    pub quantity: f64,
    pub unit_price: f64,
    pub discount: f64,
    pub tax_rate: f64,
    pub tax_kind: String,
    pub tax_amount: f64,
    pub total: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountingVoucherPayment {
    pub method: String,
    pub amount: f64,
    pub destination: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountingVoucher {
    pub kind: String,
    pub event_id: String,
    pub sale_number: String,
    pub created_at: String,
    pub local_date: String,
    pub site_name_snapshot: Option<String>,
    pub customer_name_snapshot: Option<String>,
    pub customer_tax_id_snapshot: Option<String>,
    pub currency_code: String,
    pub subtotal: f64,
    pub discount_amount: f64,
    pub tax_amount: f64,
    pub tip_amount: f64,
    pub service_charge_amount: f64,
    pub rounding_adjustment: f64,
    pub total: f64,
    pub iva_amount: f64,
    pub inc_amount: f64,
    pub lines: Vec<AccountingVoucherLine>,
    pub payments: Vec<AccountingVoucherPayment>,
    pub fiscal_document_number: Option<String>,
    pub fiscal_cufe: Option<String>,
    pub fiscal_status: Option<String>,
    pub refund_amount: f64,
    pub tax_reconciled: bool,
    pub payment_reconciled: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AccountingVouchersOutput {
    pub vouchers: Vec<AccountingVoucher>,
    pub truncated: bool,
    pub erased_transfer_resolutions: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ListAccountingVouchersInput {
    pub from: String,
    pub to: String,
    pub site_id: Option<String>,
    pub include_transfer_differences: bool,
    pub limit: usize,
}

fn calendar_day_in_tz(iso: &str, tz: Tz) -> String {
    if let Ok(dt) = DateTime::parse_from_rfc3339(iso) {
        return dt.with_timezone(&tz).format("%Y-%m-%d").to_string();
    }
    iso.chars().take(10).collect()
}

fn is_confirmed_fiscal_status(status: &str) -> bool {
    matches!(
        status,
        "accepted" | "sent" | "notified_correction" | "partial_send"
    )
}

#[derive(Debug)]
struct TransferDifference {
    sale_payment_id: String,
    kind: &'static str,
    amount: f64,
}

fn read_transfer_difference(after_raw: Option<&str>) -> Option<TransferDifference> {
    let parsed: Value = serde_json::from_str(after_raw?).ok()?;
    let obj = parsed.as_object()?;
    let sale_payment_id = obj
        .get("salePaymentId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?
        .to_string();
    let resolution = obj.get("resolution").and_then(Value::as_str)?;
    let new_status = obj.get("newStatus").and_then(Value::as_str)?;
    if !matches!(
        new_status,
        "pending"
            | "customer_reported"
            | "manual_confirmed"
            | "provider_confirmed"
            | "rejected"
            | "needs_reconciliation"
            | "cancelled"
    ) {
        return None;
    }
    match resolution {
        "accept_shortfall" => {
            let amt = obj.get("shortfallAcceptedAmount").and_then(Value::as_f64)?;
            let rounded = round_money(amt);
            if amt.is_finite() && rounded > 0.0 {
                Some(TransferDifference {
                    sale_payment_id,
                    kind: "shortfall",
                    amount: rounded,
                })
            } else {
                None
            }
        }
        "surplus_kept" => {
            let amt = obj.get("surplusResolvedAmount").and_then(Value::as_f64)?;
            let rounded = round_money(amt);
            if amt.is_finite() && rounded > 0.0 {
                Some(TransferDifference {
                    sale_payment_id,
                    kind: "surplus_kept",
                    amount: rounded,
                })
            } else {
                None
            }
        }
        _ => None,
    }
}

struct EventCandidate {
    kind: &'static str,
    event_id: String,
    sale_id: String,
    sale_number: String,
    created_at: String,
    site_name_snapshot: Option<String>,
    customer_name_snapshot: Option<String>,
    customer_tax_id_snapshot: Option<String>,
    currency_code: String,
    subtotal: f64,
    discount_amount: f64,
    tax_amount: f64,
    tip_amount: f64,
    service_charge_amount: f64,
    rounding_adjustment: f64,
    total: f64,
    refund_amount: f64,
    movement_amount: f64,
}

fn sql_in_placeholders(start_index: usize, count: usize) -> String {
    (0..count)
        .map(|i| format!("?{}", start_index + i))
        .collect::<Vec<_>>()
        .join(",")
}

pub fn list_accounting_vouchers(
    conn: &Connection,
    tenant_id: &str,
    input: &ListAccountingVouchersInput,
) -> Result<AccountingVouchersOutput, AccountingReportError> {
    let from_day = NaiveDate::parse_from_str(&input.from, "%Y-%m-%d")
        .map_err(|_| AccountingReportError::InvalidCalendarDay)?;
    let to_day = NaiveDate::parse_from_str(&input.to, "%Y-%m-%d")
        .map_err(|_| AccountingReportError::InvalidCalendarDay)?;

    if let Some(ref sid) = input.site_id
        && !ensure_tenant_site(conn, tenant_id, sid)?
    {
        return Err(AccountingReportError::SiteNotFound);
    }

    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let tz = parse_supported_timezone(&locale.timezone)
        .ok_or(AccountingReportError::TenantTimezoneInvalid)?;
    let start_iso = resolve_utc_day_window(from_day, tz)
        .ok_or(AccountingReportError::TenantTimezoneInvalid)?
        .start_iso;
    let end_exclusive_iso = resolve_utc_day_window(to_day, tz)
        .ok_or(AccountingReportError::TenantTimezoneInvalid)?
        .end_exclusive_iso;

    let limit_plus_one = (input.limit + 1) as i64;
    let completed_at_sql = "COALESCE(s.checkout_completed_at, s.created_at)";
    let voided_at_sql = "COALESCE((SELECT MIN(al.created_at) FROM audit_logs al WHERE al.tenant_id = s.tenant_id AND al.action = 'sale.void' AND al.resource_type = 'sale' AND al.resource_id = s.id), COALESCE(s.checkout_completed_at, s.created_at))";

    let mut candidates: Vec<EventCandidate> = Vec::new();

    // 1. Sales completed in window (including sales voided AFTER the window)
    {
        let mut p = vec![
            SqlValue::Text(tenant_id.to_string()),
            SqlValue::Text(start_iso.clone()),
            SqlValue::Text(end_exclusive_iso.clone()),
        ];
        let site_clause = if let Some(ref sid) = input.site_id {
            p.push(SqlValue::Text(sid.clone()));
            format!(" AND cs.site_id = ?{}", p.len())
        } else {
            String::new()
        };
        p.push(SqlValue::Integer(limit_plus_one));
        let lim_idx = p.len();

        let mut stmt = conn.prepare(&format!(
            "SELECT s.id, s.sale_number, s.site_name_snapshot, s.customer_name_snapshot,
                    s.customer_tax_id_snapshot, s.currency_code, s.subtotal, s.discount_amount,
                    s.tax_amount, s.tip_amount, s.service_charge_amount, s.rounding_adjustment,
                    s.total, {completed_at_sql} AS created_at
             FROM sales s
             INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id AND cs.tenant_id = ?1
             WHERE s.tenant_id = ?1
               AND (s.status = 'completed' OR (s.status = 'voided' AND {voided_at_sql} >= ?3))
               AND {completed_at_sql} >= ?2
               AND {completed_at_sql} < ?3
               {site_clause}
             ORDER BY created_at ASC, s.sale_number ASC
             LIMIT ?{lim_idx}"
        ))?;
        let rows = stmt
            .query_map(params_from_iter(p.iter()), |r| {
                let sale_id: String = r.get(0)?;
                Ok(EventCandidate {
                    kind: "sale",
                    event_id: sale_id.clone(),
                    sale_id,
                    sale_number: r.get(1)?,
                    site_name_snapshot: r.get(2)?,
                    customer_name_snapshot: r.get(3)?,
                    customer_tax_id_snapshot: r.get(4)?,
                    currency_code: r.get(5)?,
                    subtotal: r.get(6)?,
                    discount_amount: r.get(7)?,
                    tax_amount: r.get(8)?,
                    tip_amount: r.get(9)?,
                    service_charge_amount: r.get(10)?,
                    rounding_adjustment: r.get(11)?,
                    total: r.get(12)?,
                    created_at: r.get(13)?,
                    refund_amount: 0.0,
                    movement_amount: 0.0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        candidates.extend(rows);
    }

    // 2. Voids of sales completed BEFORE the window
    {
        let mut p = vec![
            SqlValue::Text(tenant_id.to_string()),
            SqlValue::Text(start_iso.clone()),
            SqlValue::Text(end_exclusive_iso.clone()),
        ];
        let site_clause = if let Some(ref sid) = input.site_id {
            p.push(SqlValue::Text(sid.clone()));
            format!(" AND cs.site_id = ?{}", p.len())
        } else {
            String::new()
        };
        p.push(SqlValue::Integer(limit_plus_one));
        let lim_idx = p.len();

        let mut stmt = conn.prepare(&format!(
            "SELECT s.id, s.sale_number, s.site_name_snapshot, s.customer_name_snapshot,
                    s.customer_tax_id_snapshot, s.currency_code, s.subtotal, s.discount_amount,
                    s.tax_amount, s.tip_amount, s.service_charge_amount, s.rounding_adjustment,
                    s.total, {voided_at_sql} AS created_at
             FROM sales s
             INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id AND cs.tenant_id = ?1
             WHERE s.tenant_id = ?1
               AND s.status = 'voided'
               AND {completed_at_sql} < ?2
               AND {voided_at_sql} >= ?2
               AND {voided_at_sql} < ?3
               {site_clause}
             ORDER BY created_at ASC, s.sale_number ASC
             LIMIT ?{lim_idx}"
        ))?;
        let rows = stmt
            .query_map(params_from_iter(p.iter()), |r| {
                let sale_id: String = r.get(0)?;
                Ok(EventCandidate {
                    kind: "void",
                    event_id: sale_id.clone(),
                    sale_id,
                    sale_number: r.get(1)?,
                    site_name_snapshot: r.get(2)?,
                    customer_name_snapshot: r.get(3)?,
                    customer_tax_id_snapshot: r.get(4)?,
                    currency_code: r.get(5)?,
                    subtotal: r.get(6)?,
                    discount_amount: r.get(7)?,
                    tax_amount: r.get(8)?,
                    tip_amount: r.get(9)?,
                    service_charge_amount: r.get(10)?,
                    rounding_adjustment: r.get(11)?,
                    total: r.get(12)?,
                    created_at: r.get(13)?,
                    refund_amount: 0.0,
                    movement_amount: 0.0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        candidates.extend(rows);
    }

    // 3. Refunds
    {
        let mut p = vec![
            SqlValue::Text(tenant_id.to_string()),
            SqlValue::Text(start_iso.clone()),
            SqlValue::Text(end_exclusive_iso.clone()),
        ];
        let site_clause = if let Some(ref sid) = input.site_id {
            p.push(SqlValue::Text(sid.clone()));
            format!(" AND cs.site_id = ?{}", p.len())
        } else {
            String::new()
        };
        p.push(SqlValue::Integer(limit_plus_one));
        let lim_idx = p.len();

        let mut stmt = conn.prepare(&format!(
            "SELECT sr.id, s.id, s.sale_number, sr.created_at, s.site_name_snapshot,
                    s.customer_name_snapshot, s.customer_tax_id_snapshot, sr.currency_code,
                    sr.subtotal, sr.discount_amount, sr.tax_amount, sr.tip_amount,
                    sr.service_charge_amount, sr.rounding_adjustment, sr.refund_amount
             FROM sale_returns sr
             INNER JOIN sales s ON sr.sale_id = s.id AND s.tenant_id = ?1
             INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id AND cs.tenant_id = ?1
             WHERE sr.tenant_id = ?1
               AND s.status = 'completed'
               AND sr.created_at >= ?2
               AND sr.created_at < ?3
               {site_clause}
             ORDER BY sr.created_at ASC, s.sale_number ASC
             LIMIT ?{lim_idx}"
        ))?;
        let rows = stmt
            .query_map(params_from_iter(p.iter()), |r| {
                let refund_amount: f64 = r.get(14)?;
                Ok(EventCandidate {
                    kind: "refund",
                    event_id: r.get(0)?,
                    sale_id: r.get(1)?,
                    sale_number: r.get(2)?,
                    created_at: r.get(3)?,
                    site_name_snapshot: r.get(4)?,
                    customer_name_snapshot: r.get(5)?,
                    customer_tax_id_snapshot: r.get(6)?,
                    currency_code: r.get(7)?,
                    subtotal: r.get(8)?,
                    discount_amount: r.get(9)?,
                    tax_amount: r.get(10)?,
                    tip_amount: r.get(11)?,
                    service_charge_amount: r.get(12)?,
                    rounding_adjustment: r.get(13)?,
                    total: refund_amount,
                    refund_amount,
                    movement_amount: 0.0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        candidates.extend(rows);
    }

    // 4. Void store credit movements
    {
        let mut p = vec![
            SqlValue::Text(tenant_id.to_string()),
            SqlValue::Text(start_iso.clone()),
            SqlValue::Text(end_exclusive_iso.clone()),
        ];
        let site_clause = if let Some(ref sid) = input.site_id {
            p.push(SqlValue::Text(sid.clone()));
            format!(" AND cs.site_id = ?{}", p.len())
        } else {
            String::new()
        };
        p.push(SqlValue::Integer(limit_plus_one));
        let lim_idx = p.len();

        let mut stmt = conn.prepare(&format!(
            "SELECT scm.id, s.id, s.sale_number, scm.created_at, s.site_name_snapshot,
                    s.customer_name_snapshot, s.customer_tax_id_snapshot, scm.currency_code,
                    scm.amount
             FROM store_credit_movements scm
             INNER JOIN sales s ON scm.sale_id = s.id AND s.tenant_id = ?1
             INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id AND cs.tenant_id = ?1
             WHERE scm.tenant_id = ?1
               AND scm.kind = 'issue'
               AND scm.sale_return_id IS NULL
               AND scm.created_at >= ?2
               AND scm.created_at < ?3
               {site_clause}
             ORDER BY scm.created_at ASC, s.sale_number ASC
             LIMIT ?{lim_idx}"
        ))?;
        let rows = stmt
            .query_map(params_from_iter(p.iter()), |r| {
                let amount: f64 = r.get(8)?;
                Ok(EventCandidate {
                    kind: "void_store_credit",
                    event_id: r.get(0)?,
                    sale_id: r.get(1)?,
                    sale_number: r.get(2)?,
                    created_at: r.get(3)?,
                    site_name_snapshot: r.get(4)?,
                    customer_name_snapshot: r.get(5)?,
                    customer_tax_id_snapshot: r.get(6)?,
                    currency_code: r.get(7)?,
                    subtotal: 0.0,
                    discount_amount: 0.0,
                    tax_amount: 0.0,
                    tip_amount: 0.0,
                    service_charge_amount: 0.0,
                    rounding_adjustment: 0.0,
                    total: 0.0,
                    refund_amount: 0.0,
                    movement_amount: round_money(amount),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        candidates.extend(rows);
    }

    // 5. Optional transfer differences
    let mut erased_set: BTreeSet<String> = BTreeSet::new();
    if input.include_transfer_differences {
        struct RawResolutionRow {
            sale_id: String,
            sale_number: String,
            site_name_snapshot: Option<String>,
            customer_name_snapshot: Option<String>,
            customer_tax_id_snapshot: Option<String>,
            currency_code: String,
            event_id: String,
            after: Option<String>,
            redacted_at: Option<String>,
            tender_id: String,
            status: String,
            voided_at: String,
            created_at: String,
        }

        let query_resolutions =
            |event_at_sql: &str, extra_where: &str| -> Result<Vec<RawResolutionRow>, DbError> {
                let mut p = vec![
                    SqlValue::Text(tenant_id.to_string()),
                    SqlValue::Text(start_iso.clone()),
                    SqlValue::Text(end_exclusive_iso.clone()),
                    SqlValue::Text(RESOLUTION_AUDIT_ACTION.to_string()),
                ];
                let site_clause = if let Some(ref sid) = input.site_id {
                    p.push(SqlValue::Text(sid.clone()));
                    format!(" AND cs.site_id = ?{}", p.len())
                } else {
                    String::new()
                };
                let mut stmt = conn.prepare(&format!(
                    "SELECT s.id, s.sale_number, s.site_name_snapshot, s.customer_name_snapshot,
                        s.customer_tax_id_snapshot, s.currency_code,
                        al.id, al.after, al.redacted_at, sp.id, s.status,
                        {voided_at_sql} AS voided_at, {event_at_sql} AS event_at
                 FROM audit_logs al
                 INNER JOIN sales s ON al.resource_id = s.id AND s.tenant_id = ?1
                 INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id AND cs.tenant_id = ?1
                 INNER JOIN sale_payments sp
                   ON sp.sale_id = s.id AND sp.tenant_id = ?1 AND sp.method = 'transfer'
                 WHERE al.tenant_id = ?1
                   AND al.action = ?4
                   AND al.resource_type = 'sale'
                   AND {extra_where}
                   {site_clause}"
                ))?;
                let rows = stmt
                    .query_map(params_from_iter(p.iter()), |r| {
                        Ok(RawResolutionRow {
                            sale_id: r.get(0)?,
                            sale_number: r.get(1)?,
                            site_name_snapshot: r.get(2)?,
                            customer_name_snapshot: r.get(3)?,
                            customer_tax_id_snapshot: r.get(4)?,
                            currency_code: r.get(5)?,
                            event_id: r.get(6)?,
                            after: r.get(7)?,
                            redacted_at: r.get(8)?,
                            tender_id: r.get(9)?,
                            status: r.get(10)?,
                            voided_at: r.get(11)?,
                            created_at: r.get(12)?,
                        })
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(rows)
            };

        let in_window = query_resolutions(
            "al.created_at",
            "s.status IN ('completed', 'voided') AND al.created_at >= ?2 AND al.created_at < ?3",
        )?;
        let voided_prior = query_resolutions(
            voided_at_sql,
            &format!(
                "s.status = 'voided' AND al.created_at < ?2 AND {voided_at_sql} >= ?2 AND {voided_at_sql} < ?3"
            ),
        )?;

        for row in &in_window {
            if row.redacted_at.is_some() {
                erased_set.insert(row.sale_number.clone());
            }
            if let Some(diff) = read_transfer_difference(row.after.as_deref())
                && diff.sale_payment_id == row.tender_id
            {
                let kind = if diff.kind == "shortfall" {
                    "transfer_shortfall"
                } else {
                    "transfer_surplus"
                };
                let cancelled = row.status == "voided" && row.voided_at < end_exclusive_iso;
                if !(kind == "transfer_shortfall" && cancelled) {
                    candidates.push(EventCandidate {
                        kind,
                        event_id: row.event_id.clone(),
                        sale_id: row.sale_id.clone(),
                        sale_number: row.sale_number.clone(),
                        created_at: row.created_at.clone(),
                        site_name_snapshot: row.site_name_snapshot.clone(),
                        customer_name_snapshot: row.customer_name_snapshot.clone(),
                        customer_tax_id_snapshot: row.customer_tax_id_snapshot.clone(),
                        currency_code: row.currency_code.clone(),
                        subtotal: 0.0,
                        discount_amount: 0.0,
                        tax_amount: 0.0,
                        tip_amount: 0.0,
                        service_charge_amount: 0.0,
                        rounding_adjustment: 0.0,
                        total: 0.0,
                        refund_amount: 0.0,
                        movement_amount: diff.amount,
                    });
                }
            }
        }
        for row in &voided_prior {
            if row.redacted_at.is_some() {
                erased_set.insert(row.sale_number.clone());
            }
            if let Some(diff) = read_transfer_difference(row.after.as_deref())
                && diff.sale_payment_id == row.tender_id
                && diff.kind == "shortfall"
            {
                candidates.push(EventCandidate {
                    kind: "transfer_shortfall_void",
                    event_id: row.event_id.clone(),
                    sale_id: row.sale_id.clone(),
                    sale_number: row.sale_number.clone(),
                    created_at: row.created_at.clone(),
                    site_name_snapshot: row.site_name_snapshot.clone(),
                    customer_name_snapshot: row.customer_name_snapshot.clone(),
                    customer_tax_id_snapshot: row.customer_tax_id_snapshot.clone(),
                    currency_code: row.currency_code.clone(),
                    subtotal: 0.0,
                    discount_amount: 0.0,
                    tax_amount: 0.0,
                    tip_amount: 0.0,
                    service_charge_amount: 0.0,
                    rounding_adjustment: 0.0,
                    total: 0.0,
                    refund_amount: 0.0,
                    movement_amount: diff.amount,
                });
            }
        }
    }

    candidates.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.sale_number.cmp(&b.sale_number))
            .then_with(|| a.kind.cmp(b.kind))
            .then_with(|| a.event_id.cmp(&b.event_id))
    });

    let truncated = candidates.len() > input.limit;
    candidates.truncate(input.limit);

    let sale_ids: Vec<String> = {
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for c in &candidates {
            if matches!(c.kind, "sale" | "void" | "refund") && seen.insert(c.sale_id.clone()) {
                ids.push(c.sale_id.clone());
            }
        }
        ids
    };
    let return_ids: Vec<String> = candidates
        .iter()
        .filter(|c| c.kind == "refund")
        .map(|c| c.event_id.clone())
        .collect();
    let void_sale_ids: Vec<String> = candidates
        .iter()
        .filter(|c| c.kind == "void")
        .map(|c| c.sale_id.clone())
        .collect();

    let mut lines_by_sale: HashMap<String, Vec<AccountingVoucherLine>> = HashMap::new();
    let mut payments_by_sale: HashMap<String, Vec<AccountingVoucherPayment>> = HashMap::new();
    let mut lines_by_return: HashMap<String, Vec<AccountingVoucherLine>> = HashMap::new();
    let mut payments_by_return: HashMap<String, Vec<AccountingVoucherPayment>> = HashMap::new();
    let mut legacy_return_ids: HashSet<String> = HashSet::new();
    let mut tax_by_sale: HashMap<String, (f64, f64)> = HashMap::new();
    let mut tax_by_return: HashMap<String, (f64, f64)> = HashMap::new();
    let mut fiscal_by_sale: HashMap<String, (String, Option<String>, String)> = HashMap::new();
    let mut fiscal_by_return: HashMap<String, (String, Option<String>, String)> = HashMap::new();
    let mut fiscal_by_void: HashMap<String, (String, Option<String>, String)> = HashMap::new();

    let add_tax = |map: &mut HashMap<String, (f64, f64)>, parent_id: &str, kind: &str, amt: f64| {
        let entry = map.entry(parent_id.to_string()).or_insert((0.0, 0.0));
        if kind == "inc" {
            entry.1 = round_money(entry.1 + amt);
        } else {
            entry.0 = round_money(entry.0 + amt);
        }
    };

    if !sale_ids.is_empty() {
        // Hydrate in chunks to stay below SQLite's bind parameter limit.
        const CHUNK: usize = 450;

        let mut sale_lines_with_components: HashSet<String> = HashSet::new();
        let mut raw_sale_lines: Vec<(String, String, String, f64)> = Vec::new();
        for chunk in sale_ids.chunks(CHUNK) {
            let ph = sql_in_placeholders(2, chunk.len());
            let mut p = Vec::with_capacity(chunk.len() + 1);
            p.push(SqlValue::Text(tenant_id.to_string()));
            for id in chunk {
                p.push(SqlValue::Text(id.clone()));
            }

            let mut stmt = conn.prepare(&format!(
                "SELECT si.id, si.sale_id, si.product_name_snapshot, si.product_sku_snapshot,
                        si.quantity, si.unit_price, si.discount, si.tax_rate, si.tax_kind,
                        si.tax_amount, si.total
                 FROM sale_items si
                 INNER JOIN sales s ON si.sale_id = s.id AND s.tenant_id = ?1
                 WHERE s.tenant_id = ?1 AND si.sale_id IN ({ph})
                 ORDER BY si.id ASC"
            ))?;
            let rows = stmt
                .query_map(params_from_iter(p.iter()), |r| {
                    let id: String = r.get(0)?;
                    let sale_id: String = r.get(1)?;
                    let tax_kind: String = r.get(8)?;
                    let tax_amount: f64 = r.get(9)?;
                    Ok((
                        id,
                        sale_id,
                        AccountingVoucherLine {
                            product_name_snapshot: r.get(2)?,
                            product_sku_snapshot: r.get(3)?,
                            quantity: r.get(4)?,
                            unit_price: r.get(5)?,
                            discount: r.get(6)?,
                            tax_rate: r.get(7)?,
                            tax_kind,
                            tax_amount,
                            total: r.get(10)?,
                        },
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, sale_id, line) in rows {
                raw_sale_lines.push((id, sale_id.clone(), line.tax_kind.clone(), line.tax_amount));
                lines_by_sale.entry(sale_id).or_default().push(line);
            }

            let mut p_stmt = conn.prepare(&format!(
                "SELECT sale_id, method, amount
                 FROM sale_payments
                 WHERE tenant_id = ?1 AND sale_id IN ({ph})
                 ORDER BY id ASC"
            ))?;
            let p_rows = p_stmt
                .query_map(params_from_iter(p.iter()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        AccountingVoucherPayment {
                            method: r.get(1)?,
                            amount: r.get(2)?,
                            destination: None,
                        },
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (sale_id, payment) in p_rows {
                payments_by_sale.entry(sale_id).or_default().push(payment);
            }

            let mut tc_stmt = conn.prepare(&format!(
                "SELECT si.sale_id, tc.sale_item_id, tc.tax_kind, tc.tax_amount
                 FROM sale_item_tax_components tc
                 INNER JOIN sale_items si ON tc.sale_item_id = si.id
                 INNER JOIN sales s ON si.sale_id = s.id AND s.tenant_id = ?1
                 WHERE tc.tenant_id = ?1 AND s.tenant_id = ?1 AND si.sale_id IN ({ph})
                 ORDER BY tc.sale_item_id ASC, tc.position ASC"
            ))?;
            let tc_rows = tc_stmt
                .query_map(params_from_iter(p.iter()), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, f64>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (sale_id, item_id, tax_kind, tax_amount) in tc_rows {
                sale_lines_with_components.insert(item_id);
                add_tax(&mut tax_by_sale, &sale_id, &tax_kind, tax_amount);
            }

            let mut f_stmt = conn.prepare(&format!(
                "SELECT source_id, document_number, cufe, status, emitted_at
                 FROM fiscal_documents
                 WHERE tenant_id = ?1 AND source = 'sale' AND source_id IN ({ph})
                 ORDER BY emitted_at ASC"
            ))?;
            let f_rows = f_stmt
                .query_map(params_from_iter(p.iter()), |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (src_id, doc_num, cufe, status) in f_rows {
                if let Some(sid) = src_id {
                    let visible_cufe = is_confirmed_fiscal_status(&status).then_some(cufe);
                    fiscal_by_sale.insert(sid, (doc_num, visible_cufe, status));
                }
            }
        }
        for (id, sale_id, tax_kind, tax_amount) in raw_sale_lines {
            if !sale_lines_with_components.contains(&id) {
                add_tax(&mut tax_by_sale, &sale_id, &tax_kind, tax_amount);
            }
        }

        if !return_ids.is_empty() {
            let mut return_lines_with_components: HashSet<String> = HashSet::new();
            let mut raw_return_lines: Vec<(String, String, String, f64)> = Vec::new();
            for chunk in return_ids.chunks(CHUNK) {
                let ph = sql_in_placeholders(2, chunk.len());
                let mut p = Vec::with_capacity(chunk.len() + 1);
                p.push(SqlValue::Text(tenant_id.to_string()));
                for id in chunk {
                    p.push(SqlValue::Text(id.clone()));
                }

                let mut stmt = conn.prepare(&format!(
                    "SELECT id, sale_return_id, product_name_snapshot, product_sku_snapshot,
                            quantity, unit_price, discount_rate, tax_rate, tax_kind,
                            tax_amount, total
                     FROM sale_return_items
                     WHERE tenant_id = ?1 AND sale_return_id IN ({ph})
                     ORDER BY id ASC"
                ))?;
                let rows = stmt
                    .query_map(params_from_iter(p.iter()), |r| {
                        let id: String = r.get(0)?;
                        let sr_id: String = r.get(1)?;
                        let tax_kind: String = r.get(8)?;
                        let tax_amount: f64 = r.get(9)?;
                        Ok((
                            id,
                            sr_id,
                            AccountingVoucherLine {
                                product_name_snapshot: r.get(2)?,
                                product_sku_snapshot: r.get(3)?,
                                quantity: r.get(4)?,
                                unit_price: r.get(5)?,
                                discount: r.get(6)?,
                                tax_rate: r.get(7)?,
                                tax_kind,
                                tax_amount,
                                total: r.get(10)?,
                            },
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for (id, sr_id, line) in rows {
                    if id.starts_with(&format!("legacy-return-item:{sr_id}:")) {
                        legacy_return_ids.insert(sr_id.clone());
                    }
                    raw_return_lines.push((
                        id,
                        sr_id.clone(),
                        line.tax_kind.clone(),
                        line.tax_amount,
                    ));
                    lines_by_return.entry(sr_id).or_default().push(line);
                }

                let mut p_stmt = conn.prepare(&format!(
                    "SELECT sale_return_id, original_method, destination, amount
                     FROM sale_return_payment_allocations
                     WHERE tenant_id = ?1 AND sale_return_id IN ({ph})
                     ORDER BY id ASC"
                ))?;
                let p_rows = p_stmt
                    .query_map(params_from_iter(p.iter()), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            AccountingVoucherPayment {
                                method: r.get(1)?,
                                destination: r.get(2)?,
                                amount: r.get(3)?,
                            },
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for (sr_id, payment) in p_rows {
                    payments_by_return.entry(sr_id).or_default().push(payment);
                }

                let mut tc_stmt = conn.prepare(&format!(
                    "SELECT sri.sale_return_id, tc.sale_return_item_id, tc.tax_kind, tc.tax_amount
                     FROM sale_return_item_tax_components tc
                     INNER JOIN sale_return_items sri
                       ON tc.sale_return_item_id = sri.id AND sri.tenant_id = ?1
                     WHERE tc.tenant_id = ?1 AND sri.tenant_id = ?1 AND sri.sale_return_id IN ({ph})
                     ORDER BY tc.sale_return_item_id ASC, tc.position ASC"
                ))?;
                let tc_rows = tc_stmt
                    .query_map(params_from_iter(p.iter()), |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, f64>(3)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for (sr_id, item_id, tax_kind, tax_amount) in tc_rows {
                    return_lines_with_components.insert(item_id);
                    add_tax(&mut tax_by_return, &sr_id, &tax_kind, tax_amount);
                }

                let mut f_stmt = conn.prepare(&format!(
                    "SELECT source_id, document_number, cufe, status, emitted_at
                     FROM fiscal_documents
                     WHERE tenant_id = ?1 AND source = 'return' AND source_id IN ({ph})
                     ORDER BY emitted_at ASC"
                ))?;
                let f_rows = f_stmt
                    .query_map(params_from_iter(p.iter()), |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for (src_id, doc_num, cufe, status) in f_rows {
                    if let Some(sid) = src_id {
                        let visible_cufe = is_confirmed_fiscal_status(&status).then_some(cufe);
                        fiscal_by_return.insert(sid, (doc_num, visible_cufe, status));
                    }
                }
            }
            for (id, sr_id, tax_kind, tax_amount) in raw_return_lines {
                if !return_lines_with_components.contains(&id) {
                    add_tax(&mut tax_by_return, &sr_id, &tax_kind, tax_amount);
                }
            }
        }

        if !void_sale_ids.is_empty() {
            for chunk in void_sale_ids.chunks(CHUNK) {
                let ph = sql_in_placeholders(2, chunk.len());
                let mut p = Vec::with_capacity(chunk.len() + 1);
                p.push(SqlValue::Text(tenant_id.to_string()));
                for id in chunk {
                    p.push(SqlValue::Text(id.clone()));
                }
                let mut f_stmt = conn.prepare(&format!(
                    "SELECT source_id, document_number, cufe, status, emitted_at
                     FROM fiscal_documents
                     WHERE tenant_id = ?1 AND source = 'void' AND source_id IN ({ph})
                     ORDER BY emitted_at ASC"
                ))?;
                let f_rows = f_stmt
                    .query_map(params_from_iter(p.iter()), |r| {
                        Ok((
                            r.get::<_, Option<String>>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                        ))
                    })?
                    .collect::<Result<Vec<_>, _>>()?;
                for (src_id, doc_num, cufe, status) in f_rows {
                    if let Some(sid) = src_id {
                        let visible_cufe = is_confirmed_fiscal_status(&status).then_some(cufe);
                        fiscal_by_void.insert(sid, (doc_num, visible_cufe, status));
                    }
                }
            }
        }
    }

    let vouchers = candidates
        .into_iter()
        .map(|row| {
            let sale_like = matches!(row.kind, "sale" | "void");
            let lines = if sale_like {
                lines_by_sale.get(&row.sale_id).cloned().unwrap_or_default()
            } else if row.kind == "refund" {
                lines_by_return
                    .get(&row.event_id)
                    .cloned()
                    .unwrap_or_default()
            } else {
                Vec::new()
            };
            let (iva_amount, inc_amount) = if sale_like {
                tax_by_sale.get(&row.sale_id).copied().unwrap_or((0.0, 0.0))
            } else if row.kind == "refund" {
                tax_by_return
                    .get(&row.event_id)
                    .copied()
                    .unwrap_or((0.0, 0.0))
            } else {
                (0.0, 0.0)
            };
            let fiscal = match row.kind {
                "sale" => fiscal_by_sale.get(&row.sale_id),
                "void" => fiscal_by_void.get(&row.sale_id),
                "refund" => fiscal_by_return.get(&row.event_id),
                _ => None,
            };
            let tax_reconciled =
                round_money(iva_amount + inc_amount) == round_money(row.tax_amount);
            let payments = if sale_like {
                payments_by_sale
                    .get(&row.sale_id)
                    .cloned()
                    .unwrap_or_default()
            } else if row.kind == "refund" {
                let mut list = payments_by_return
                    .get(&row.event_id)
                    .cloned()
                    .unwrap_or_default();
                if legacy_return_ids.contains(&row.event_id) {
                    let allocated: f64 = list.iter().fold(0.0, |sum, p| {
                        if p.amount > 0.0 {
                            round_money(sum + p.amount)
                        } else {
                            sum
                        }
                    });
                    let receivable = round_money(row.refund_amount - allocated);
                    if receivable > 0.0 {
                        list.push(AccountingVoucherPayment {
                            method: "credit".to_string(),
                            destination: Some("receivable".to_string()),
                            amount: receivable,
                        });
                    }
                }
                list
            } else if row.kind == "void_store_credit" {
                vec![AccountingVoucherPayment {
                    method: "credit".to_string(),
                    destination: Some("store_credit".to_string()),
                    amount: row.movement_amount,
                }]
            } else {
                vec![AccountingVoucherPayment {
                    method: "transfer".to_string(),
                    destination: None,
                    amount: row.movement_amount,
                }]
            };
            let allocated_refund = payments
                .iter()
                .fold(0.0, |sum, p| round_money(sum + p.amount));
            let payment_reconciled = sale_like
                || if row.kind == "refund" {
                    payments
                        .iter()
                        .all(|p| p.amount.is_finite() && p.amount >= 0.0)
                        && allocated_refund == round_money(row.refund_amount)
                } else {
                    row.movement_amount.is_finite() && row.movement_amount > 0.0
                };
            let local_date = calendar_day_in_tz(&row.created_at, tz);
            AccountingVoucher {
                kind: row.kind.to_string(),
                event_id: row.event_id,
                sale_number: row.sale_number,
                created_at: row.created_at,
                local_date,
                site_name_snapshot: row.site_name_snapshot,
                customer_name_snapshot: row.customer_name_snapshot,
                customer_tax_id_snapshot: row.customer_tax_id_snapshot,
                currency_code: row.currency_code,
                subtotal: row.subtotal,
                discount_amount: row.discount_amount,
                tax_amount: row.tax_amount,
                tip_amount: row.tip_amount,
                service_charge_amount: row.service_charge_amount,
                rounding_adjustment: row.rounding_adjustment,
                total: row.total,
                iva_amount,
                inc_amount,
                lines,
                payments,
                fiscal_document_number: fiscal.map(|f| f.0.clone()),
                fiscal_cufe: fiscal.and_then(|f| f.1.clone()),
                fiscal_status: fiscal.map(|f| f.2.clone()),
                refund_amount: row.refund_amount,
                tax_reconciled,
                payment_reconciled,
            }
        })
        .collect();

    Ok(AccountingVouchersOutput {
        vouchers,
        truncated,
        erased_transfer_resolutions: erased_set.into_iter().collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::read_transfer_difference;

    #[test]
    fn read_transfer_difference_rounds_before_positive_check() {
        let sub_cent = r#"{"salePaymentId":"sp-1","resolution":"accept_shortfall","newStatus":"manual_confirmed","shortfallAcceptedAmount":0.001}"#;
        assert!(read_transfer_difference(Some(sub_cent)).is_none());

        let half_cent = r#"{"salePaymentId":"sp-1","resolution":"surplus_kept","newStatus":"manual_confirmed","surplusResolvedAmount":0.005}"#;
        let diff = read_transfer_difference(Some(half_cent)).expect("0.005 rounds to 0.01");
        assert_eq!(diff.kind, "surplus_kept");
        assert_eq!(diff.amount, 0.01);
    }
}
