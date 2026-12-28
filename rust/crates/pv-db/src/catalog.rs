//! Catalog read repositories (`categories.list`, `categories.getById`,
//! `products.categoryCounts`, `products.topSelling`).

use rusqlite::{Connection, OptionalExtension, params, types::Value as SqlValue};
use serde::Serialize;

use crate::{DbError, epoch_ms_to_iso_utc, now_epoch_ms};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub description: Option<String>,
    pub parent_id: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaginatedCategories {
    pub items: Vec<CategoryRow>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone)]
pub struct ListCategoriesInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub parent_id: Option<Option<String>>,
}

pub fn list_categories(
    conn: &Connection,
    tenant_id: &str,
    input: &ListCategoriesInput,
) -> Result<PaginatedCategories, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        conds.push("name LIKE ?".to_string());
        vals.push(SqlValue::Text(format!("%{s}%")));
    }
    if let Some(ref parent_opt) = input.parent_id {
        match parent_opt {
            None => conds.push("parent_id IS NULL".to_string()),
            Some(pid) if pid.is_empty() => conds.push("parent_id IS NULL".to_string()),
            Some(pid) => {
                conds.push("parent_id = ?".to_string());
                vals.push(SqlValue::Text(pid.clone()));
            }
        }
    }

    let where_sql = conds.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM categories WHERE {where_sql}");
    let total_items: i64 = conn.query_row(
        &count_sql,
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;

    let offset = (input.page - 1) * input.per_page;
    let items_sql = format!(
        "SELECT id, tenant_id, name, description, parent_id, version, created_at, updated_at
         FROM categories
         WHERE {where_sql}
         LIMIT ? OFFSET ?"
    );
    let mut item_vals = vals;
    item_vals.push(SqlValue::Integer(input.per_page));
    item_vals.push(SqlValue::Integer(offset));

    let mut stmt = conn.prepare(&items_sql)?;
    let items: Vec<CategoryRow> = stmt
        .query_map(rusqlite::params_from_iter(item_vals), |r| {
            Ok(CategoryRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                name: r.get(2)?,
                description: r.get(3)?,
                parent_id: r.get(4)?,
                version: r.get(5)?,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(PaginatedCategories {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

pub fn get_category_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<CategoryRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, name, description, parent_id, version, created_at, updated_at
             FROM categories
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![id, tenant_id],
            |r| {
                Ok(CategoryRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    name: r.get(2)?,
                    description: r.get(3)?,
                    parent_id: r.get(4)?,
                    version: r.get(5)?,
                    created_at: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()?)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CategoryCountItem {
    pub category_id: String,
    pub count: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductCategoryCounts {
    pub total: i64,
    pub categories: Vec<CategoryCountItem>,
}

pub fn product_category_counts(
    conn: &Connection,
    tenant_id: &str,
) -> Result<ProductCategoryCounts, DbError> {
    let mut stmt = conn.prepare(
        "SELECT category_id, COUNT(*)
         FROM products
         WHERE tenant_id = ?1
           AND is_active = 1
           AND catalog_type <> 'variant_parent'
         GROUP BY category_id",
    )?;
    let mut total = 0i64;
    let mut categories = Vec::new();
    let rows = stmt.query_map(params![tenant_id], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?))
    })?;
    for row in rows {
        let (cat_id, count) = row?;
        total += count;
        if let Some(cid) = cat_id
            && !cid.is_empty()
        {
            categories.push(CategoryCountItem {
                category_id: cid,
                count,
            });
        }
    }
    Ok(ProductCategoryCounts { total, categories })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TopSellingProductRow {
    pub product_id: String,
    pub name: String,
    pub sku: String,
    pub price: f64,
    pub category_id: Option<String>,
    pub quantity: f64,
}

pub fn top_selling_products(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    days: i64,
    limit: i64,
) -> Result<Vec<TopSellingProductRow>, DbError> {
    let since_ms = now_epoch_ms() - days * 86_400_000;
    let since_iso = epoch_ms_to_iso_utc(since_ms);

    let mut stmt = conn.prepare(
        "SELECT p.id, p.name, p.sku, p.price, p.category_id,
                SUM(si.quantity * COALESCE(si.unit_equivalence, 1)) AS qty
         FROM sale_items si
         INNER JOIN sales s ON si.sale_id = s.id
         INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id
         INNER JOIN products p ON si.product_id = p.id AND p.tenant_id = ?1
         WHERE s.tenant_id = ?1
           AND cs.tenant_id = ?1
           AND cs.site_id = ?2
           AND s.status = 'completed'
           AND (s.return_state IS NULL OR s.return_state <> 'refunded')
           AND s.created_at >= ?3
           AND p.is_active = 1
         GROUP BY p.id
         HAVING qty >= 1
         ORDER BY qty DESC
         LIMIT ?4",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id, since_iso, limit], |r| {
            Ok(TopSellingProductRow {
                product_id: r.get(0)?,
                name: r.get(1)?,
                sku: r.get(2)?,
                price: r.get(3)?,
                category_id: r.get(4)?,
                quantity: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}
