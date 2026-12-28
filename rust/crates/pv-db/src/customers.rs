//! Customer read repository mirroring `packages/server/src/trpc/routers/customers.ts`
//! (`customers.list`, `customers.search`, `customers.getById`).

use rusqlite::{Connection, OptionalExtension, params, types::Value as SqlValue};
use serde::Serialize;

use crate::DbError;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
    pub tax_id: Option<String>,
    pub identification_type_id: Option<String>,
    pub person_type_id: Option<String>,
    pub regime_type_id: Option<String>,
    pub client_type_id: Option<String>,
    pub commercial_activity_id: Option<String>,
    pub notes: Option<String>,
    pub credit_limit: f64,
    pub credit_limit_currency_code: Option<String>,
    pub default_credit_term_days: Option<i64>,
    pub price_tier: i64,
    pub is_active: Option<bool>,
    pub privacy_status: String,
    pub privacy_disposed_at: Option<String>,
    pub version: i64,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct ListCustomersInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListCustomersResult {
    pub items: Vec<CustomerRow>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

const CUSTOMER_SELECT: &str = "
    SELECT id, tenant_id, name, email, phone, address, city, state, postal_code,
           country, tax_id, identification_type_id, person_type_id, regime_type_id,
           client_type_id, commercial_activity_id, notes, credit_limit,
           credit_limit_currency_code, default_credit_term_days, price_tier,
           is_active, privacy_status, privacy_disposed_at, version,
           sync_status, sync_version, created_at, updated_at
    FROM customers
";

fn map_customer_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CustomerRow> {
    let is_active_raw: Option<i64> = r.get(21)?;
    Ok(CustomerRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        email: r.get(3)?,
        phone: r.get(4)?,
        address: r.get(5)?,
        city: r.get(6)?,
        state: r.get(7)?,
        postal_code: r.get(8)?,
        country: r.get(9)?,
        tax_id: r.get(10)?,
        identification_type_id: r.get(11)?,
        person_type_id: r.get(12)?,
        regime_type_id: r.get(13)?,
        client_type_id: r.get(14)?,
        commercial_activity_id: r.get(15)?,
        notes: r.get(16)?,
        credit_limit: r.get(17)?,
        credit_limit_currency_code: r.get(18)?,
        default_credit_term_days: r.get(19)?,
        price_tier: r.get(20)?,
        is_active: is_active_raw.map(|v| v != 0),
        privacy_status: r.get(22)?,
        privacy_disposed_at: r.get(23)?,
        version: r.get(24)?,
        sync_status: r.get(25)?,
        sync_version: r.get(26)?,
        created_at: r.get(27)?,
        updated_at: r.get(28)?,
    })
}

pub fn list_customers(
    conn: &Connection,
    tenant_id: &str,
    input: &ListCustomersInput,
) -> Result<ListCustomersResult, DbError> {
    let mut conds = vec![
        "tenant_id = ?".to_string(),
        "privacy_status = 'active'".to_string(),
    ];
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(name LIKE ? OR email LIKE ? OR phone LIKE ? OR tax_id LIKE ?)".to_string());
        for _ in 0..4 {
            values.push(SqlValue::Text(pat.clone()));
        }
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        values.push(SqlValue::Integer(i64::from(active)));
    }

    let where_sql = conds.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM customers WHERE {where_sql}");
    let total_items: i64 = conn.query_row(
        &count_sql,
        rusqlite::params_from_iter(values.iter().cloned()),
        |r| r.get(0),
    )?;

    let offset = (input.page - 1) * input.per_page;
    let mut page_values = values;
    page_values.push(SqlValue::Integer(input.per_page));
    page_values.push(SqlValue::Integer(offset));

    let list_sql = format!("{CUSTOMER_SELECT} WHERE {where_sql} LIMIT ? OFFSET ?");
    let mut stmt = conn.prepare(&list_sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(page_values), map_customer_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListCustomersResult {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

pub fn get_customer_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<CustomerRow>, DbError> {
    let sql = format!("{CUSTOMER_SELECT} WHERE id = ?1 AND tenant_id = ?2 LIMIT 1");
    Ok(conn
        .query_row(&sql, params![id, tenant_id], map_customer_row)
        .optional()?)
}

pub fn search_customers(
    conn: &Connection,
    tenant_id: &str,
    q: &str,
    limit: i64,
    is_active: Option<bool>,
) -> Result<Vec<CustomerRow>, DbError> {
    let pat = format!("%{q}%");
    let mut conds = vec![
        "tenant_id = ?".to_string(),
        "privacy_status = 'active'".to_string(),
        "(name LIKE ? OR email LIKE ? OR phone LIKE ? OR tax_id LIKE ?)".to_string(),
    ];
    let mut values: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(pat.clone()),
        SqlValue::Text(pat.clone()),
        SqlValue::Text(pat.clone()),
        SqlValue::Text(pat),
    ];
    if let Some(active) = is_active {
        conds.push("is_active = ?".to_string());
        values.push(SqlValue::Integer(i64::from(active)));
    }
    values.push(SqlValue::Integer(limit));

    let sql = format!(
        "{CUSTOMER_SELECT} WHERE {} ORDER BY name ASC LIMIT ?",
        conds.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(values), map_customer_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}
