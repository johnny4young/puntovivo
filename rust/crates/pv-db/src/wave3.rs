//! Wave 3 repositories:
//! - `companies.{getCurrent,getPricingSettings,acknowledgeSetup}`
//! - `discountSettings.get`
//! - `providers.{list,getById,search}`
//! - `sales.{listDrafts,electronicInvoiceAvailability,update}`

use std::collections::{HashMap, HashSet};

use rusqlite::{
    Connection, OptionalExtension, TransactionBehavior, params, types::Value as SqlValue,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::sales_void::{VoidedSaleRow, read_sale_row};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, now_iso_utc};

// ============================================================================
// Companies & Tenant Settings
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyCurrentDto {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub tax_id: Option<String>,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub logo_id: Option<String>,
    pub logo_url: Option<String>,
    pub logo_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub telemetry_opt_in: bool,
}

fn read_tenant_settings_json(conn: &Connection, tenant_id: &str) -> Result<Value, DbError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    Ok(raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_else(|| json!({})))
}

pub fn get_current_company(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Option<CompanyCurrentDto>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT c.id, c.tenant_id, c.name, c.tax_id, c.address, c.phone, c.email,
                c.logo_id, c.logo_url, l.name, c.created_at, c.updated_at
         FROM companies c
         LEFT JOIN logos l ON c.logo_id = l.id
         WHERE c.tenant_id = ?1
         LIMIT 1",
    )?;
    let row = stmt
        .query_row(params![tenant_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, String>(11)?,
            ))
        })
        .optional()?;
    let Some((
        id,
        tid,
        name,
        tax_id,
        address,
        phone,
        email,
        logo_id,
        logo_url,
        logo_name,
        created_at,
        updated_at,
    )) = row
    else {
        return Ok(None);
    };
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let telemetry_opt_in = settings.get("telemetryOptIn").and_then(Value::as_bool) == Some(true);
    Ok(Some(CompanyCurrentDto {
        id,
        tenant_id: tid,
        name,
        tax_id,
        address,
        phone,
        email,
        logo_id,
        logo_url,
        logo_name,
        created_at,
        updated_at,
        telemetry_opt_in,
    }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingSettingsDto {
    pub price_includes_tax: bool,
}

pub fn get_pricing_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<PricingSettingsDto, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let price_includes_tax = settings
        .get("pricing")
        .and_then(|p| p.get("priceIncludesTax"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    Ok(PricingSettingsDto { price_includes_tax })
}

pub fn acknowledge_setup(conn: &Connection, tenant_id: &str) -> Result<String, DbError> {
    let now = now_iso_utc();
    conn.execute(
        "UPDATE tenants
         SET settings = json_set(COALESCE(settings, '{}'), '$.setupAcknowledgedAt', ?1),
             updated_at = ?1
         WHERE id = ?2",
        params![now, tenant_id],
    )?;
    Ok(now)
}

// ============================================================================
// Discount Settings
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryDiscountTier {
    pub max_days: i64,
    pub pct: i64,
}

const DEFAULT_TIERS: &[ExpiryDiscountTier] = &[
    ExpiryDiscountTier {
        max_days: 7,
        pct: 30,
    },
    ExpiryDiscountTier {
        max_days: 15,
        pct: 20,
    },
    ExpiryDiscountTier {
        max_days: 30,
        pct: 10,
    },
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscountSettingsBlock {
    pub expiry_tiers: Vec<ExpiryDiscountTier>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscountSettingsResponse {
    pub expiry_tiers: Vec<ExpiryDiscountTier>,
    pub defaults: DiscountSettingsBlock,
}

pub fn normalize_expiry_tiers(raw: Option<&Value>) -> Vec<ExpiryDiscountTier> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return DEFAULT_TIERS.to_vec();
    };
    let mut seen = HashSet::new();
    let mut valid = Vec::new();
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(max_days) = obj.get("maxDays").and_then(Value::as_i64) else {
            continue;
        };
        let Some(pct) = obj.get("pct").and_then(Value::as_i64) else {
            continue;
        };
        if !(1..=365).contains(&max_days) || !(1..=99).contains(&pct) {
            continue;
        }
        if seen.insert(max_days) {
            valid.push(ExpiryDiscountTier { max_days, pct });
        }
    }
    if valid.is_empty() {
        return DEFAULT_TIERS.to_vec();
    }
    valid.sort_by_key(|t| t.max_days);
    valid.truncate(5);
    valid
}

pub fn get_discount_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<DiscountSettingsResponse, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let tiers = normalize_expiry_tiers(settings.get("discount").and_then(|d| d.get("expiryTiers")));
    Ok(DiscountSettingsResponse {
        expiry_tiers: tiers,
        defaults: DiscountSettingsBlock {
            expiry_tiers: DEFAULT_TIERS.to_vec(),
        },
    })
}

// ============================================================================
// Providers Read Repository
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDto {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub tax_id: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub address: Option<String>,
    pub city_id: Option<String>,
    pub city_name: Option<String>,
    pub department_name: Option<String>,
    pub country_name: Option<String>,
    pub contact_name: Option<String>,
    pub is_active: Option<bool>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderListItem {
    #[serde(flatten)]
    pub base: ProviderDto,
    pub assigned_category_count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListProvidersResult {
    pub items: Vec<ProviderListItem>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone)]
pub struct ListProvidersInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
}

const PROVIDER_SELECT: &str = "
    SELECT p.id, p.tenant_id, p.name, p.tax_id, p.phone, p.email, p.address,
           p.city_id, c.name, d.name, co.name, p.contact_name, p.is_active,
           p.version, p.created_at, p.updated_at
    FROM providers p
    LEFT JOIN cities c ON p.city_id = c.id
    LEFT JOIN departments d ON c.department_id = d.id
    LEFT JOIN countries co ON d.country_id = co.id
";

fn map_provider_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderDto> {
    let active_raw: Option<i64> = r.get(12)?;
    Ok(ProviderDto {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        tax_id: r.get(3)?,
        phone: r.get(4)?,
        email: r.get(5)?,
        address: r.get(6)?,
        city_id: r.get(7)?,
        city_name: r.get(8)?,
        department_name: r.get(9)?,
        country_name: r.get(10)?,
        contact_name: r.get(11)?,
        is_active: active_raw.map(|v| v != 0),
        version: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
    })
}

pub fn list_providers(
    conn: &Connection,
    tenant_id: &str,
    input: &ListProvidersInput,
) -> Result<ListProvidersResult, DbError> {
    let mut conds = vec!["p.tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push(
            "(p.name LIKE ? OR p.email LIKE ? OR p.phone LIKE ? OR p.contact_name LIKE ?)"
                .to_string(),
        );
        for _ in 0..4 {
            vals.push(SqlValue::Text(pat.clone()));
        }
    }
    if let Some(active) = input.is_active {
        conds.push("p.is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }

    let where_sql = conds.join(" AND ");
    let count_sql = format!(
        "SELECT COUNT(*) FROM providers p
         LEFT JOIN cities c ON p.city_id = c.id
         LEFT JOIN departments d ON c.department_id = d.id
         LEFT JOIN countries co ON d.country_id = co.id
         WHERE {where_sql}"
    );
    let total_items: i64 = conn.query_row(
        &count_sql,
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;

    let offset = (input.page - 1) * input.per_page;
    let mut page_vals = vals;
    page_vals.push(SqlValue::Integer(input.per_page));
    page_vals.push(SqlValue::Integer(offset));

    let list_sql = format!("{PROVIDER_SELECT} WHERE {where_sql} LIMIT ? OFFSET ?");
    let mut stmt = conn.prepare(&list_sql)?;
    let rows: Vec<ProviderDto> = stmt
        .query_map(rusqlite::params_from_iter(page_vals), map_provider_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let mut counts: HashMap<String, i64> = HashMap::new();
    if !rows.is_empty() {
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        let ids_json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into());
        let mut cstmt = conn.prepare_cached(
            "SELECT provider_id, COUNT(*)
             FROM category_x_provider
             WHERE tenant_id = ?1 AND provider_id IN (SELECT value FROM json_each(?2))
             GROUP BY provider_id",
        )?;
        let pairs = cstmt
            .query_map(params![tenant_id, ids_json], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (pid, cnt) in pairs {
            counts.insert(pid, cnt);
        }
    }

    let items = rows
        .into_iter()
        .map(|base| {
            let cnt = counts.get(&base.id).copied().unwrap_or(0);
            ProviderListItem {
                base,
                assigned_category_count: cnt,
            }
        })
        .collect();

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListProvidersResult {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

pub fn get_provider_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<ProviderDto>, DbError> {
    let sql = format!("{PROVIDER_SELECT} WHERE p.id = ?1 AND p.tenant_id = ?2 LIMIT 1");
    let mut stmt = conn.prepare_cached(&sql)?;
    Ok(stmt
        .query_row(params![id, tenant_id], map_provider_row)
        .optional()?)
}

pub fn search_providers(
    conn: &Connection,
    tenant_id: &str,
    q: &str,
    limit: i64,
) -> Result<Vec<ProviderDto>, DbError> {
    let pat = format!("%{q}%");
    let sql = format!(
        "{PROVIDER_SELECT}
         WHERE p.tenant_id = ?1
           AND (p.name LIKE ?2 OR p.email LIKE ?2 OR p.phone LIKE ?2
                OR p.tax_id LIKE ?2 OR p.contact_name LIKE ?2
                OR c.name LIKE ?2 OR d.name LIKE ?2 OR co.name LIKE ?2)
         LIMIT ?3"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let items = stmt
        .query_map(params![tenant_id, pat, limit], map_provider_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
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
    let settings = read_tenant_settings_json(conn, tenant_id)?;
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
    fn normalizes_discount_expiry_tiers_with_dedup_sort_and_fallback() {
        assert_eq!(normalize_expiry_tiers(None), DEFAULT_TIERS.to_vec());
        assert_eq!(
            normalize_expiry_tiers(Some(&json!([]))),
            DEFAULT_TIERS.to_vec()
        );
        let custom = normalize_expiry_tiers(Some(&json!([
            { "maxDays": 14, "pct": 25 },
            { "maxDays": 3, "pct": 50 },
            { "maxDays": 14, "pct": 10 },
            { "maxDays": 0, "pct": 99 }
        ])));
        assert_eq!(
            custom,
            vec![
                ExpiryDiscountTier {
                    max_days: 3,
                    pct: 50
                },
                ExpiryDiscountTier {
                    max_days: 14,
                    pct: 25
                },
            ]
        );
    }
}
