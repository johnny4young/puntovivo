//! Catalog reference read repository mirroring `vatRates`, `units`, and `locations`
//! list and getById procedures.

use rusqlite::{Connection, OptionalExtension, params, types::Value as SqlValue};
use serde::Serialize;

use crate::DbError;

#[derive(Debug, Clone)]
pub struct ReferenceListInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaginatedList<T> {
    pub items: Vec<T>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VatRateRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub rate: f64,
    pub kind: String,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub abbreviation: String,
    pub dimension: Option<String>,
    pub standard_code: Option<String>,
    pub reference_factor: Option<f64>,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationRow {
    pub id: String,
    pub tenant_id: String,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

fn calc_total_pages(total_items: i64, per_page: i64) -> i64 {
    if total_items == 0 {
        0
    } else {
        (total_items + per_page - 1) / per_page
    }
}

fn map_vat_rate(r: &rusqlite::Row<'_>) -> rusqlite::Result<VatRateRow> {
    let active: Option<i64> = r.get(5)?;
    Ok(VatRateRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        rate: r.get(3)?,
        kind: r.get(4)?,
        is_active: active.map(|v| v != 0),
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

pub fn list_vat_rates(
    conn: &Connection,
    tenant_id: &str,
    input: &ReferenceListInput,
) -> Result<PaginatedList<VatRateRow>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        conds.push("name LIKE ?".to_string());
        vals.push(SqlValue::Text(format!("%{s}%")));
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    let where_sql = conds.join(" AND ");
    let total_items: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM vat_rates WHERE {where_sql}"),
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, name, rate, kind, is_active, created_at, updated_at
         FROM vat_rates WHERE {where_sql} LIMIT ? OFFSET ?"
    ))?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), map_vat_rate)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PaginatedList {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages: calc_total_pages(total_items, input.per_page),
    })
}

pub fn get_vat_rate_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<VatRateRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, name, rate, kind, is_active, created_at, updated_at
             FROM vat_rates WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            map_vat_rate,
        )
        .optional()?)
}

fn map_unit(r: &rusqlite::Row<'_>) -> rusqlite::Result<UnitRow> {
    let active: Option<i64> = r.get(7)?;
    Ok(UnitRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        abbreviation: r.get(3)?,
        dimension: r.get(4)?,
        standard_code: r.get(5)?,
        reference_factor: r.get(6)?,
        is_active: active.map(|v| v != 0),
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

pub fn list_units(
    conn: &Connection,
    tenant_id: &str,
    input: &ReferenceListInput,
) -> Result<PaginatedList<UnitRow>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(name LIKE ? OR abbreviation LIKE ?)".to_string());
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat));
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    let where_sql = conds.join(" AND ");
    let total_items: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM units WHERE {where_sql}"),
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, name, abbreviation, dimension, standard_code,
                reference_factor, is_active, created_at, updated_at
         FROM units WHERE {where_sql} LIMIT ? OFFSET ?"
    ))?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), map_unit)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PaginatedList {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages: calc_total_pages(total_items, input.per_page),
    })
}

pub fn get_unit_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<UnitRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, name, abbreviation, dimension, standard_code,
                    reference_factor, is_active, created_at, updated_at
             FROM units WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            map_unit,
        )
        .optional()?)
}

fn map_location(r: &rusqlite::Row<'_>) -> rusqlite::Result<LocationRow> {
    let active: Option<i64> = r.get(5)?;
    Ok(LocationRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        code: r.get(2)?,
        name: r.get(3)?,
        description: r.get(4)?,
        is_active: active.map(|v| v != 0),
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

pub fn list_locations(
    conn: &Connection,
    tenant_id: &str,
    input: &ReferenceListInput,
) -> Result<PaginatedList<LocationRow>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(code LIKE ? OR name LIKE ? OR description LIKE ?)".to_string());
        for _ in 0..3 {
            vals.push(SqlValue::Text(pat.clone()));
        }
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    let where_sql = conds.join(" AND ");
    let total_items: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM locations WHERE {where_sql}"),
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, code, name, description, is_active, created_at, updated_at
         FROM locations WHERE {where_sql} LIMIT ? OFFSET ?"
    ))?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), map_location)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PaginatedList {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages: calc_total_pages(total_items, input.per_page),
    })
}

pub fn get_location_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<LocationRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, code, name, description, is_active, created_at, updated_at
             FROM locations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            map_location,
        )
        .optional()?)
}
