//! Sites listing repository mirroring `packages/server/src/trpc/routers/sites.ts`.

use std::collections::HashMap;

use rusqlite::{Connection, params, types::Value as SqlValue};
use serde::Serialize;

use crate::DbError;

#[derive(Debug, Clone, Default)]
pub struct ListSitesInput {
    pub search: Option<String>,
    pub is_active: Option<bool>,
    pub include_inactive: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteListItem {
    pub id: String,
    pub tenant_id: String,
    pub company_id: String,
    pub name: String,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
    pub assigned_location_count: i64,
}

pub fn list_sites(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    input: &ListSitesInput,
) -> Result<Vec<SiteListItem>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(paired) = paired_site_id {
        conds.push("id = ?".to_string());
        values.push(SqlValue::Text(paired.to_string()));
    }
    if let Some(ref search) = input.search
        && !search.is_empty()
    {
        let pat = format!("%{search}%");
        conds.push("(name LIKE ? OR address LIKE ?)".to_string());
        values.push(SqlValue::Text(pat.clone()));
        values.push(SqlValue::Text(pat));
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        values.push(SqlValue::Integer(i64::from(active)));
    } else if !input.include_inactive {
        conds.push("is_active = 1".to_string());
    }

    let sql = format!(
        "SELECT id, tenant_id, company_id, name, address, phone, is_active, created_at, updated_at
         FROM sites
         WHERE {}
         ORDER BY name ASC",
        conds.join(" AND ")
    );

    let mut stmt = conn.prepare(&sql)?;
    let mut items: Vec<SiteListItem> = stmt
        .query_map(rusqlite::params_from_iter(values), |r| {
            let active_raw: Option<i64> = r.get(6)?;
            Ok(SiteListItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                company_id: r.get(2)?,
                name: r.get(3)?,
                address: r.get(4)?,
                phone: r.get(5)?,
                is_active: active_raw.map(|v| v != 0),
                created_at: r.get(7)?,
                updated_at: r.get(8)?,
                assigned_location_count: 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if items.is_empty() {
        return Ok(items);
    }

    let site_ids: Vec<String> = items.iter().map(|s| s.id.clone()).collect();
    let ids_json = serde_json::to_string(&site_ids).unwrap_or_else(|_| "[]".to_string());
    let mut count_stmt = conn.prepare(
        "SELECT site_id, COUNT(*)
         FROM location_x_site
         WHERE tenant_id = ?1
           AND site_id IN (SELECT value FROM json_each(?2))
         GROUP BY site_id",
    )?;
    let mut counts: HashMap<String, i64> = HashMap::new();
    let count_rows = count_stmt.query_map(params![tenant_id, ids_json], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in count_rows {
        let (sid, c) = row?;
        counts.insert(sid, c);
    }
    for item in &mut items {
        item.assigned_location_count = counts.get(&item.id).copied().unwrap_or(0);
    }

    Ok(items)
}
