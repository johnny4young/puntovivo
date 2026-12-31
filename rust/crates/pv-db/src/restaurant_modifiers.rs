//! Site-local restaurant modifier catalog, modifier groups, product assignments,
//! and modifier recipe (BOM) components.
//!
//! Mirrors `packages/server/src/application/restaurant/modifier-catalog.ts`,
//! `packages/server/src/application/restaurant/modifier-groups.ts`, and
//! `packages/server/src/services/restaurant/modifier-bom.ts`.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::inventory_write::round_quantity;
use crate::modules::is_module_active_for_tenant;
use crate::money::round_money;
use crate::reports::fold_spanish_base;
use crate::{DbError, nanoid_21, now_iso_utc};

pub const MAX_ACTIVE_RESTAURANT_MODIFIERS: i64 = 500;
pub const MAX_ACTIVE_RESTAURANT_MODIFIER_GROUPS: i64 = 100;
pub const MAX_RESTAURANT_GROUP_OPTIONS: usize = 20;
pub const MAX_RESTAURANT_GROUP_PRODUCTS: usize = 500;
pub const MAX_RESTAURANT_GROUPS_PER_PRODUCT: i64 = 8;

#[derive(Debug)]
pub enum RestaurantModifierError {
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Forbidden {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    NotFound {
        error_code: &'static str,
        message: &'static str,
    },
    Conflict {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    Db(DbError),
}

impl From<DbError> for RestaurantModifierError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for RestaurantModifierError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

fn unavailable() -> RestaurantModifierError {
    RestaurantModifierError::NotFound {
        error_code: "RESTAURANT_MODIFIER_UNAVAILABLE",
        message: "Modifier is unavailable for this site",
    }
}

fn changed() -> RestaurantModifierError {
    RestaurantModifierError::Conflict {
        error_code: "RESTAURANT_MODIFIER_CHANGED",
        message: "Modifier configuration changed; refresh the selection",
        details: None,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModifierCatalogListItem {
    pub id: String,
    pub site_id: String,
    pub name: String,
    pub unit_price_delta: f64,
    pub max_quantity: i64,
    pub requires_manager: bool,
    pub is_active: bool,
    pub version: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListRestaurantModifiersResult {
    pub items: Vec<ModifierCatalogListItem>,
    pub next_offset: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantModifierCatalogRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub name: String,
    pub name_key: String,
    pub unit_price_delta: f64,
    pub max_quantity: i64,
    pub requires_manager: bool,
    pub is_active: bool,
    pub version: i64,
    pub created_by: String,
    pub updated_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModifierGroupOptionRow {
    pub group_id: String,
    pub position: i64,
    pub catalog_id: String,
    pub name: String,
    pub unit_price_delta: f64,
    pub max_quantity: i64,
    pub requires_manager: bool,
    pub is_active: bool,
    pub version: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductModifierGroupOption {
    pub position: i64,
    pub catalog_id: String,
    pub name: String,
    pub unit_price_delta: f64,
    pub max_quantity: i64,
    pub requires_manager: bool,
    pub version: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModifierGroupProductRef {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModifierGroupEditorItem {
    pub id: String,
    pub site_id: String,
    pub name: String,
    pub kind: String,
    pub selection: String,
    pub min_selections: i64,
    pub max_selections: i64,
    pub is_active: bool,
    pub version: i64,
    pub options: Vec<ModifierGroupOptionRow>,
    pub products: Vec<ModifierGroupProductRef>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductModifierGroupItem {
    pub id: String,
    pub site_id: String,
    pub name: String,
    pub kind: String,
    pub selection: String,
    pub min_selections: i64,
    pub max_selections: i64,
    pub is_active: bool,
    pub version: i64,
    pub options: Vec<ProductModifierGroupOption>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantModifierGroupRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub name: String,
    pub name_key: String,
    pub kind: String,
    pub selection: String,
    pub min_selections: i64,
    pub max_selections: i64,
    pub is_active: bool,
    pub version: i64,
    pub created_by: String,
    pub updated_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedModifierGroupResult {
    #[serde(flatten)]
    pub row: RestaurantModifierGroupRow,
    pub catalog_ids: Vec<String>,
    pub product_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModifierBomComponentItem {
    pub id: String,
    pub catalog_id: String,
    pub component_product_id: String,
    pub component_name: String,
    pub component_sku: String,
    pub quantity: f64,
    pub tracks_stock: bool,
    pub unit_cost: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct ModifierBomComponentInput {
    pub component_product_id: String,
    pub quantity: f64,
}

#[derive(Debug, Clone)]
pub struct SaveRestaurantModifierArgs {
    pub site_id: String,
    pub id: Option<String>,
    pub expected_version: i64,
    pub name: String,
    pub unit_price_delta: f64,
    pub max_quantity: i64,
    pub requires_manager: bool,
    pub is_active: bool,
    pub bom_components: Option<Vec<ModifierBomComponentInput>>,
}

#[derive(Debug, Clone)]
pub struct SaveRestaurantModifierGroupArgs {
    pub site_id: String,
    pub id: Option<String>,
    pub expected_version: i64,
    pub name: String,
    pub kind: String,
    pub selection: String,
    pub min_selections: i64,
    pub max_selections: i64,
    pub is_active: bool,
    pub catalog_ids: Vec<String>,
    pub product_ids: Vec<String>,
}

fn kind_rank(kind: &str) -> u8 {
    match kind {
        "choice" => 0,
        "without" => 1,
        "extra" => 2,
        _ => 3,
    }
}

fn cmp_sheet_order(kind_a: &str, name_a: &str, kind_b: &str, name_b: &str) -> Ordering {
    kind_rank(kind_a)
        .cmp(&kind_rank(kind_b))
        .then_with(|| fold_spanish_base(name_a).cmp(&fold_spanish_base(name_b)))
        .then_with(|| name_a.to_lowercase().cmp(&name_b.to_lowercase()))
        // `localeCompare` puts lowercase first on a full tie.
        .then_with(|| name_b.cmp(name_a))
}

fn escape_like_pattern(search: &str) -> String {
    let mut out = String::with_capacity(search.len() + 2);
    out.push('%');
    for ch in search.to_lowercase().chars() {
        if matches!(ch, '!' | '%' | '_') {
            out.push('!');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

fn require_active_site(
    tx: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), RestaurantModifierError> {
    let exists: Option<String> = tx
        .query_row(
            "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, site_id],
            |r| r.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(unavailable());
    }
    Ok(())
}

fn current_restaurant_actor_role(
    tx: &Connection,
    tenant_id: &str,
    actor_id: &str,
) -> Result<String, RestaurantModifierError> {
    let role: Option<String> = tx
        .query_row(
            "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, actor_id],
            |r| r.get(0),
        )
        .optional()?;
    match role {
        Some(r) if matches!(r.as_str(), "admin" | "manager" | "cashier") => Ok(r),
        _ => Err(RestaurantModifierError::Forbidden {
            error_code: "RESTAURANT_MODIFIER_APPROVAL_REQUIRED",
            message: "An authorized restaurant operator is required",
            details: None,
        }),
    }
}

fn assert_modifier_config_write(
    tx: &Connection,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
) -> Result<(), RestaurantModifierError> {
    require_active_site(tx, tenant_id, site_id)?;
    let role = current_restaurant_actor_role(tx, tenant_id, actor_id)?;
    if role == "cashier" {
        return Err(RestaurantModifierError::Forbidden {
            error_code: "RESTAURANT_MODIFIER_APPROVAL_REQUIRED",
            message: "Only managers may configure modifiers",
            details: None,
        });
    }
    if !is_module_active_for_tenant(tx, tenant_id, "dine-in")? {
        return Err(RestaurantModifierError::Forbidden {
            error_code: "MODULE_NOT_ACTIVATED",
            message: "Dine-in is not active",
            details: Some(json!({ "moduleId": "dine-in" })),
        });
    }
    Ok(())
}

pub fn list_restaurant_modifiers(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    include_archived: bool,
    search: &str,
    limit: i64,
    offset: i64,
) -> Result<ListRestaurantModifiersResult, DbError> {
    let pattern = escape_like_pattern(search);
    let has_search = !search.is_empty();
    let fetch_limit = limit + 1;

    let mut stmt = conn.prepare(
        "SELECT id, site_id, name, unit_price_delta, max_quantity,
                requires_manager, is_active, version
         FROM restaurant_modifier_catalog
         WHERE tenant_id = ?1
           AND site_id = ?2
           AND (?3 = 1 OR is_active = 1)
           AND (?4 = 0 OR name_key LIKE ?5 ESCAPE '!')
         ORDER BY name_key ASC, id ASC
         LIMIT ?6 OFFSET ?7",
    )?;
    let mut rows: Vec<ModifierCatalogListItem> = stmt
        .query_map(
            params![
                tenant_id,
                site_id,
                if include_archived { 1 } else { 0 },
                if has_search { 1 } else { 0 },
                pattern,
                fetch_limit,
                offset,
            ],
            |r| {
                Ok(ModifierCatalogListItem {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    name: r.get(2)?,
                    unit_price_delta: r.get(3)?,
                    max_quantity: r.get(4)?,
                    requires_manager: r.get::<_, i64>(5)? != 0,
                    is_active: r.get::<_, i64>(6)? != 0,
                    version: r.get(7)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > limit;
    if has_more {
        rows.truncate(limit as usize);
    }
    Ok(ListRestaurantModifiersResult {
        items: rows,
        next_offset: if has_more { Some(offset + limit) } else { None },
    })
}

fn load_options_by_group(
    conn: &Connection,
    tenant_id: &str,
    group_ids: &[String],
) -> Result<HashMap<String, Vec<ModifierGroupOptionRow>>, DbError> {
    let mut by_group: HashMap<String, Vec<ModifierGroupOptionRow>> = HashMap::new();
    if group_ids.is_empty() {
        return Ok(by_group);
    }
    let placeholders = (0..group_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!(
        "SELECT i.group_id, i.position, c.id, c.name, c.unit_price_delta,
                c.max_quantity, c.requires_manager, c.is_active, c.version
         FROM restaurant_modifier_group_items i
         INNER JOIN restaurant_modifier_catalog c
           ON c.id = i.catalog_id AND c.tenant_id = ?1
         WHERE i.tenant_id = ?1 AND i.group_id IN ({placeholders})
         ORDER BY i.position ASC"
    );
    let mut param_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(group_ids.len() + 1);
    param_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    for gid in group_ids {
        param_vals.push(rusqlite::types::Value::Text(gid.clone()));
    }
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(rusqlite::params_from_iter(param_vals), |r| {
        Ok(ModifierGroupOptionRow {
            group_id: r.get(0)?,
            position: r.get(1)?,
            catalog_id: r.get(2)?,
            name: r.get(3)?,
            unit_price_delta: r.get(4)?,
            max_quantity: r.get(5)?,
            requires_manager: r.get::<_, i64>(6)? != 0,
            is_active: r.get::<_, i64>(7)? != 0,
            version: r.get(8)?,
        })
    })?;
    for row in rows {
        let item = row?;
        by_group
            .entry(item.group_id.clone())
            .or_default()
            .push(item);
    }
    Ok(by_group)
}

pub fn list_restaurant_modifier_groups(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    include_archived: bool,
) -> Result<Vec<ModifierGroupEditorItem>, DbError> {
    struct RawGroup {
        id: String,
        site_id: String,
        name: String,
        kind: String,
        selection: String,
        min_selections: i64,
        max_selections: i64,
        is_active: bool,
        version: i64,
    }
    let mut stmt = conn.prepare(
        "SELECT id, site_id, name, kind, selection, min_selections, max_selections,
                is_active, version
         FROM restaurant_modifier_groups
         WHERE tenant_id = ?1 AND site_id = ?2
           AND (?3 = 1 OR is_active = 1)",
    )?;
    let groups: Vec<RawGroup> = stmt
        .query_map(
            params![tenant_id, site_id, if include_archived { 1 } else { 0 }],
            |r| {
                Ok(RawGroup {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    name: r.get(2)?,
                    kind: r.get(3)?,
                    selection: r.get(4)?,
                    min_selections: r.get(5)?,
                    max_selections: r.get(6)?,
                    is_active: r.get::<_, i64>(7)? != 0,
                    version: r.get(8)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let group_ids: Vec<String> = groups.iter().map(|g| g.id.clone()).collect();
    let mut options = load_options_by_group(conn, tenant_id, &group_ids)?;

    let mut products_by_group: HashMap<String, Vec<ModifierGroupProductRef>> = HashMap::new();
    if !group_ids.is_empty() {
        let placeholders = (0..group_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT pg.group_id, p.id, p.name
             FROM restaurant_product_modifier_groups pg
             INNER JOIN products p
               ON p.id = pg.product_id AND p.tenant_id = ?1
             WHERE pg.tenant_id = ?1 AND pg.group_id IN ({placeholders})
             ORDER BY p.name ASC"
        );
        let mut param_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(group_ids.len() + 1);
        param_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        for gid in &group_ids {
            param_vals.push(rusqlite::types::Value::Text(gid.clone()));
        }
        let mut p_stmt = conn.prepare(&sql)?;
        let p_rows = p_stmt.query_map(rusqlite::params_from_iter(param_vals), |r| {
            Ok((
                r.get::<_, String>(0)?,
                ModifierGroupProductRef {
                    id: r.get(1)?,
                    name: r.get(2)?,
                },
            ))
        })?;
        for row in p_rows {
            let (gid, pref) = row?;
            products_by_group.entry(gid).or_default().push(pref);
        }
    }

    let mut out: Vec<ModifierGroupEditorItem> = groups
        .into_iter()
        .map(|g| {
            let opts = options.remove(&g.id).unwrap_or_default();
            let prods = products_by_group.remove(&g.id).unwrap_or_default();
            ModifierGroupEditorItem {
                id: g.id,
                site_id: g.site_id,
                name: g.name,
                kind: g.kind,
                selection: g.selection,
                min_selections: g.min_selections,
                max_selections: g.max_selections,
                is_active: g.is_active,
                version: g.version,
                options: opts,
                products: prods,
            }
        })
        .collect();
    out.sort_by(|a, b| cmp_sheet_order(&a.kind, &a.name, &b.kind, &b.name));
    Ok(out)
}

pub fn product_modifier_groups(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
) -> Result<Vec<ProductModifierGroupItem>, DbError> {
    struct RawGroup {
        id: String,
        site_id: String,
        name: String,
        kind: String,
        selection: String,
        min_selections: i64,
        max_selections: i64,
        is_active: bool,
        version: i64,
    }
    let mut stmt = conn.prepare(
        "SELECT g.id, g.site_id, g.name, g.kind, g.selection, g.min_selections,
                g.max_selections, g.is_active, g.version
         FROM restaurant_product_modifier_groups pg
         INNER JOIN restaurant_modifier_groups g
           ON g.id = pg.group_id
         WHERE pg.tenant_id = ?1
           AND pg.product_id = ?2
           AND g.tenant_id = ?1
           AND g.site_id = ?3
           AND g.is_active = 1",
    )?;
    let mut groups: Vec<RawGroup> = stmt
        .query_map(params![tenant_id, product_id, site_id], |r| {
            Ok(RawGroup {
                id: r.get(0)?,
                site_id: r.get(1)?,
                name: r.get(2)?,
                kind: r.get(3)?,
                selection: r.get(4)?,
                min_selections: r.get(5)?,
                max_selections: r.get(6)?,
                is_active: r.get::<_, i64>(7)? != 0,
                version: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    groups.sort_by(|a, b| cmp_sheet_order(&a.kind, &a.name, &b.kind, &b.name));
    let group_ids: Vec<String> = groups.iter().map(|g| g.id.clone()).collect();
    let mut options = load_options_by_group(conn, tenant_id, &group_ids)?;

    let out = groups
        .into_iter()
        .map(|g| {
            let group_opts = options.remove(&g.id).unwrap_or_default();
            let active_count = group_opts.iter().filter(|o| o.is_active).count() as i64;
            let effective_min = g.min_selections.min(active_count);
            let selectable = group_opts
                .into_iter()
                .filter(|o| o.is_active)
                .map(|o| ProductModifierGroupOption {
                    position: o.position,
                    catalog_id: o.catalog_id,
                    name: o.name,
                    unit_price_delta: o.unit_price_delta,
                    max_quantity: o.max_quantity,
                    requires_manager: o.requires_manager,
                    version: o.version,
                })
                .collect();
            ProductModifierGroupItem {
                id: g.id,
                site_id: g.site_id,
                name: g.name,
                kind: g.kind,
                selection: g.selection,
                min_selections: effective_min,
                max_selections: g.max_selections,
                is_active: g.is_active,
                version: g.version,
                options: selectable,
            }
        })
        .collect();
    Ok(out)
}

pub fn get_modifier_bom_components(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    catalog_id: &str,
    can_view_cost: bool,
) -> Result<Vec<ModifierBomComponentItem>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT b.id, b.catalog_id, b.component_product_id,
                p.name, p.sku, b.quantity, p.tracks_stock, p.cost
         FROM restaurant_modifier_bom_components b
         INNER JOIN restaurant_modifier_catalog c
           ON c.id = b.catalog_id AND c.tenant_id = ?1 AND c.site_id = ?2
         INNER JOIN products p
           ON p.id = b.component_product_id AND p.tenant_id = ?1
         WHERE b.tenant_id = ?1 AND b.catalog_id = ?3
         ORDER BY p.name ASC, b.id ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id, catalog_id], |r| {
            let cost: f64 = r.get(7)?;
            Ok(ModifierBomComponentItem {
                id: r.get(0)?,
                catalog_id: r.get(1)?,
                component_product_id: r.get(2)?,
                component_name: r.get(3)?,
                component_sku: r.get(4)?,
                quantity: r.get(5)?,
                tracks_stock: r.get::<_, i64>(6)? != 0,
                unit_cost: if can_view_cost { Some(cost) } else { None },
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn read_catalog_row(
    tx: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<Option<RestaurantModifierCatalogRow>, DbError> {
    tx.query_row(
        "SELECT id, tenant_id, site_id, name, name_key, unit_price_delta,
                max_quantity, requires_manager, is_active, version,
                created_by, updated_by, created_at, updated_at
         FROM restaurant_modifier_catalog
         WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
         LIMIT 1",
        params![tenant_id, site_id, id],
        |r| {
            Ok(RestaurantModifierCatalogRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                name: r.get(3)?,
                name_key: r.get(4)?,
                unit_price_delta: r.get(5)?,
                max_quantity: r.get(6)?,
                requires_manager: r.get::<_, i64>(7)? != 0,
                is_active: r.get::<_, i64>(8)? != 0,
                version: r.get(9)?,
                created_by: r.get(10)?,
                updated_by: r.get(11)?,
                created_at: r.get(12)?,
                updated_at: r.get(13)?,
            })
        },
    )
    .optional()
    .map_err(DbError::from)
}

struct ReplaceModifierBomArgs<'a> {
    tenant_id: &'a str,
    site_id: &'a str,
    actor_id: &'a str,
    catalog_id: &'a str,
    catalog_name: &'a str,
    operation_id: &'a str,
}

fn replace_modifier_bom_in_tx(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    ctx: &ReplaceModifierBomArgs<'_>,
    components: &[ModifierBomComponentInput],
) -> Result<(), RestaurantModifierError> {
    let tenant_id = ctx.tenant_id;
    let site_id = ctx.site_id;
    let actor_id = ctx.actor_id;
    let catalog_id = ctx.catalog_id;
    let catalog_name = ctx.catalog_name;
    let operation_id = ctx.operation_id;
    let now = now_iso_utc();
    let mut seen: HashSet<&str> = HashSet::with_capacity(components.len());
    for comp in components {
        if !comp.quantity.is_finite() || comp.quantity <= 0.0 {
            return Err(RestaurantModifierError::BadRequest {
                error_code: None,
                message: "Modifier ingredient quantity must be positive".to_string(),
                details: None,
            });
        }
        if !seen.insert(comp.component_product_id.as_str()) {
            return Err(RestaurantModifierError::BadRequest {
                error_code: None,
                message: "Duplicate ingredient product in modifier recipe".to_string(),
                details: None,
            });
        }
    }

    let component_ids: Vec<&str> = seen.into_iter().collect();
    if !component_ids.is_empty() {
        let placeholders = (0..component_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, catalog_type, tracks_stock, tracks_lots, tracks_serials
             FROM products
             WHERE tenant_id = ?1 AND id IN ({placeholders})"
        );
        let mut p_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(component_ids.len() + 1);
        p_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        for cid in &component_ids {
            p_vals.push(rusqlite::types::Value::Text((*cid).to_string()));
        }
        let mut stmt = tx.prepare(&sql)?;
        let rows: Vec<(String, String, bool, bool, bool)> = stmt
            .query_map(rusqlite::params_from_iter(p_vals.clone()), |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, i64>(2)? != 0,
                    r.get::<_, i64>(3)? != 0,
                    r.get::<_, i64>(4)? != 0,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        if rows.len() != component_ids.len() {
            return Err(RestaurantModifierError::BadRequest {
                error_code: None,
                message: "One or more modifier ingredients do not belong to this business"
                    .to_string(),
                details: None,
            });
        }

        let b_sql = format!(
            "SELECT bundle_product_id FROM product_bundle_components
             WHERE tenant_id = ?1 AND bundle_product_id IN ({placeholders})"
        );
        let mut b_stmt = tx.prepare(&b_sql)?;
        let bundle_parents: HashSet<String> = b_stmt
            .query_map(rusqlite::params_from_iter(p_vals), |r| r.get(0))?
            .collect::<Result<HashSet<_>, _>>()?;

        for (id, catalog_type, tracks_stock, tracks_lots, tracks_serials) in rows {
            if !tracks_stock
                || catalog_type == "variant_parent"
                || tracks_lots
                || tracks_serials
                || bundle_parents.contains(&id)
            {
                return Err(RestaurantModifierError::BadRequest {
                    error_code: None,
                    message: "Modifier ingredients must be standard stock products without lot, serial, or bundle custody".to_string(),
                    details: None,
                });
            }
        }
    }

    let mut before_stmt = tx.prepare(
        "SELECT component_product_id, quantity
         FROM restaurant_modifier_bom_components
         WHERE tenant_id = ?1 AND catalog_id = ?2",
    )?;
    let before_entries: Vec<Value> = before_stmt
        .query_map(params![tenant_id, catalog_id], |r| {
            Ok(json!({
                "componentProductId": r.get::<_, String>(0)?,
                "quantity": r.get::<_, f64>(1)?,
            }))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(before_stmt);

    tx.execute(
        "DELETE FROM restaurant_modifier_bom_components
         WHERE tenant_id = ?1 AND catalog_id = ?2",
        params![tenant_id, catalog_id],
    )?;

    let mut after_entries: Vec<Value> = Vec::with_capacity(components.len());
    for comp in components {
        let rounded = round_quantity(comp.quantity, 6);
        tx.execute(
            "INSERT INTO restaurant_modifier_bom_components (
                id, tenant_id, catalog_id, component_product_id, quantity, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                nanoid_21(),
                tenant_id,
                catalog_id,
                comp.component_product_id,
                rounded,
                now,
                now,
            ],
        )?;
        after_entries.push(json!({
            "componentProductId": comp.component_product_id,
            "quantity": rounded,
        }));
    }

    let before_val = json!({ "bomComponents": before_entries });
    let after_val = json!({ "bomComponents": after_entries });
    let meta_val = json!({ "siteId": site_id, "modifierName": catalog_name });
    write_audit_log_in_tx(
        tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "restaurant_modifier.bom_updated",
            resource_type: "restaurant_modifier",
            resource_id: catalog_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;

    Ok(())
}

pub fn save_restaurant_modifier_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
    args: &SaveRestaurantModifierArgs,
) -> Result<RestaurantModifierCatalogRow, RestaurantModifierError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_modifier_config_write(&tx, tenant_id, &args.site_id, actor_id)?;

    let before = match args.id.as_deref() {
        Some(id) => {
            let existing = read_catalog_row(&tx, tenant_id, &args.site_id, id)?;
            if existing.is_none() {
                return Err(unavailable());
            }
            existing
        }
        None => None,
    };

    let current_version = before.as_ref().map(|r| r.version).unwrap_or(0);
    if current_version != args.expected_version {
        return Err(changed());
    }

    let was_active = before.as_ref().is_some_and(|r| r.is_active);
    if args.is_active && !was_active {
        let active_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM restaurant_modifier_catalog
             WHERE tenant_id = ?1 AND site_id = ?2 AND is_active = 1",
            params![tenant_id, args.site_id],
            |r| r.get(0),
        )?;
        if active_count >= MAX_ACTIVE_RESTAURANT_MODIFIERS {
            return Err(RestaurantModifierError::Conflict {
                error_code: "RESTAURANT_MODIFIER_LIMIT_REACHED",
                message: "The active modifier catalog limit has been reached",
                details: None,
            });
        }
    }

    let name_key = args.name.to_lowercase();
    if args.is_active {
        let duplicate: Option<String> = match before.as_ref() {
            Some(b) => tx
                .query_row(
                    "SELECT id FROM restaurant_modifier_catalog
                     WHERE tenant_id = ?1 AND site_id = ?2 AND name_key = ?3
                       AND is_active = 1 AND id != ?4
                     LIMIT 1",
                    params![tenant_id, args.site_id, name_key, b.id],
                    |r| r.get(0),
                )
                .optional()?,
            None => tx
                .query_row(
                    "SELECT id FROM restaurant_modifier_catalog
                     WHERE tenant_id = ?1 AND site_id = ?2 AND name_key = ?3 AND is_active = 1
                     LIMIT 1",
                    params![tenant_id, args.site_id, name_key],
                    |r| r.get(0),
                )
                .optional()?,
        };
        if duplicate.is_some() {
            return Err(RestaurantModifierError::Conflict {
                error_code: "RESTAURANT_MODIFIER_NAME_DUPLICATE",
                message: "An active modifier with this name already exists",
                details: None,
            });
        }
    }

    let now = now_iso_utc();
    let next_version = args.expected_version + 1;
    let unit_price_delta = round_money(args.unit_price_delta);
    let saved_id = match before.as_ref() {
        Some(b) => {
            let updated = tx.execute(
                "UPDATE restaurant_modifier_catalog
                 SET name = ?1, name_key = ?2, unit_price_delta = ?3, max_quantity = ?4,
                     requires_manager = ?5, is_active = ?6, version = ?7,
                     updated_by = ?8, updated_at = ?9
                 WHERE tenant_id = ?10 AND site_id = ?11 AND id = ?12 AND version = ?13",
                params![
                    args.name,
                    name_key,
                    unit_price_delta,
                    args.max_quantity,
                    if args.requires_manager { 1 } else { 0 },
                    if args.is_active { 1 } else { 0 },
                    next_version,
                    actor_id,
                    now,
                    tenant_id,
                    args.site_id,
                    b.id,
                    args.expected_version,
                ],
            )?;
            if updated == 0 {
                return Err(changed());
            }
            b.id.clone()
        }
        None => {
            let id = nanoid_21();
            tx.execute(
                "INSERT INTO restaurant_modifier_catalog (
                    id, tenant_id, site_id, name, name_key, unit_price_delta, max_quantity,
                    requires_manager, is_active, version, created_by, updated_by,
                    created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    id,
                    tenant_id,
                    args.site_id,
                    args.name,
                    name_key,
                    unit_price_delta,
                    args.max_quantity,
                    if args.requires_manager { 1 } else { 0 },
                    if args.is_active { 1 } else { 0 },
                    next_version,
                    actor_id,
                    actor_id,
                    now,
                    now,
                ],
            )?;
            id
        }
    };

    let row = read_catalog_row(&tx, tenant_id, &args.site_id, &saved_id)?.ok_or_else(changed)?;

    if let Some(ref bom_components) = args.bom_components {
        replace_modifier_bom_in_tx(
            &tx,
            anchor,
            &ReplaceModifierBomArgs {
                tenant_id,
                site_id: &args.site_id,
                actor_id,
                catalog_id: &row.id,
                catalog_name: &row.name,
                operation_id,
            },
            bom_components,
        )?;
    }

    let before_val = before
        .as_ref()
        .map(|b| serde_json::to_value(b).expect("ModifierCatalogRow serializes"));
    let after_val = serde_json::to_value(&row).expect("ModifierCatalogRow serializes");
    let meta_val = json!({ "siteId": args.site_id });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "restaurant_modifier.save",
            resource_type: "restaurant_modifier",
            resource_id: &row.id,
            before: before_val.as_ref(),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &after_val,
    )?;
    tx.commit()?;
    Ok(row)
}

fn read_group_row(
    tx: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<Option<RestaurantModifierGroupRow>, DbError> {
    tx.query_row(
        "SELECT id, tenant_id, site_id, name, name_key, kind, selection,
                min_selections, max_selections, is_active, version,
                created_by, updated_by, created_at, updated_at
         FROM restaurant_modifier_groups
         WHERE tenant_id = ?1 AND site_id = ?2 AND id = ?3
         LIMIT 1",
        params![tenant_id, site_id, id],
        |r| {
            Ok(RestaurantModifierGroupRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                name: r.get(3)?,
                name_key: r.get(4)?,
                kind: r.get(5)?,
                selection: r.get(6)?,
                min_selections: r.get(7)?,
                max_selections: r.get(8)?,
                is_active: r.get::<_, i64>(9)? != 0,
                version: r.get(10)?,
                created_by: r.get(11)?,
                updated_by: r.get(12)?,
                created_at: r.get(13)?,
                updated_at: r.get(14)?,
            })
        },
    )
    .optional()
    .map_err(DbError::from)
}

pub fn save_restaurant_modifier_group_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
    args: &SaveRestaurantModifierGroupArgs,
) -> Result<SavedModifierGroupResult, RestaurantModifierError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_modifier_config_write(&tx, tenant_id, &args.site_id, actor_id)?;

    let before = match args.id.as_deref() {
        Some(id) => {
            let existing = read_group_row(&tx, tenant_id, &args.site_id, id)?;
            if existing.is_none() {
                return Err(unavailable());
            }
            existing
        }
        None => None,
    };

    let current_version = before.as_ref().map(|r| r.version).unwrap_or(0);
    if current_version != args.expected_version {
        return Err(changed());
    }

    let was_active = before.as_ref().is_some_and(|r| r.is_active);
    if args.is_active && !was_active {
        let active_count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM restaurant_modifier_groups
             WHERE tenant_id = ?1 AND site_id = ?2 AND is_active = 1",
            params![tenant_id, args.site_id],
            |r| r.get(0),
        )?;
        if active_count >= MAX_ACTIVE_RESTAURANT_MODIFIER_GROUPS {
            return Err(RestaurantModifierError::Conflict {
                error_code: "RESTAURANT_MODIFIER_GROUP_LIMIT_REACHED",
                message: "The active modifier group limit has been reached",
                details: None,
            });
        }
    }

    let name_key = args.name.to_lowercase();
    if args.is_active {
        let duplicate: Option<String> = match before.as_ref() {
            Some(b) => tx
                .query_row(
                    "SELECT id FROM restaurant_modifier_groups
                     WHERE tenant_id = ?1 AND site_id = ?2 AND name_key = ?3
                       AND is_active = 1 AND id != ?4
                     LIMIT 1",
                    params![tenant_id, args.site_id, name_key, b.id],
                    |r| r.get(0),
                )
                .optional()?,
            None => tx
                .query_row(
                    "SELECT id FROM restaurant_modifier_groups
                     WHERE tenant_id = ?1 AND site_id = ?2 AND name_key = ?3 AND is_active = 1
                     LIMIT 1",
                    params![tenant_id, args.site_id, name_key],
                    |r| r.get(0),
                )
                .optional()?,
        };
        if duplicate.is_some() {
            return Err(RestaurantModifierError::Conflict {
                error_code: "RESTAURANT_MODIFIER_GROUP_NAME_DUPLICATE",
                message: "An active modifier group with this name already exists",
                details: None,
            });
        }
    }

    let kept_options_vec: Vec<String> = match before.as_ref() {
        Some(b) => {
            let mut stmt = tx.prepare(
                "SELECT catalog_id FROM restaurant_modifier_group_items
                 WHERE tenant_id = ?1 AND group_id = ?2
                 ORDER BY position ASC",
            )?;
            let v: Vec<String> = stmt
                .query_map(params![tenant_id, b.id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            v
        }
        None => Vec::new(),
    };
    let kept_options: HashSet<&str> = kept_options_vec.iter().map(String::as_str).collect();

    // Validate every referenced catalog option belongs to this site and is active (or kept).
    let mut catalog_active_by_id: HashMap<String, bool> = HashMap::new();
    {
        let placeholders = (0..args.catalog_ids.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, is_active FROM restaurant_modifier_catalog
             WHERE tenant_id = ?1 AND site_id = ?2 AND id IN ({placeholders})"
        );
        let mut p_vals: Vec<rusqlite::types::Value> =
            Vec::with_capacity(args.catalog_ids.len() + 2);
        p_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        p_vals.push(rusqlite::types::Value::Text(args.site_id.clone()));
        for cid in &args.catalog_ids {
            p_vals.push(rusqlite::types::Value::Text(cid.clone()));
        }
        let mut stmt = tx.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(p_vals), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? != 0))
        })?;
        for row in rows {
            let (id, active) = row?;
            catalog_active_by_id.insert(id, active);
        }
    }

    let mut selectable: i64 = 0;
    for cid in &args.catalog_ids {
        match catalog_active_by_id.get(cid) {
            Some(&true) => selectable += 1,
            Some(&false) if kept_options.contains(cid.as_str()) => {}
            _ => return Err(unavailable()),
        }
    }
    if args.is_active && args.min_selections > selectable {
        return Err(RestaurantModifierError::BadRequest {
            error_code: Some("RESTAURANT_MODIFIER_GROUP_INVALID"),
            message: "The minimum needs that many available options".to_string(),
            details: Some(json!({
                "minSelections": args.min_selections,
                "available": selectable,
            })),
        });
    }

    let kept_products_vec: Vec<String> = match before.as_ref() {
        Some(b) => {
            let mut stmt = tx.prepare(
                "SELECT product_id FROM restaurant_product_modifier_groups
                 WHERE tenant_id = ?1 AND group_id = ?2",
            )?;
            let v: Vec<String> = stmt
                .query_map(params![tenant_id, b.id], |r| r.get(0))?
                .collect::<Result<Vec<_>, _>>()?;
            v
        }
        None => Vec::new(),
    };
    let kept_products: HashSet<&str> = kept_products_vec.iter().map(String::as_str).collect();

    if !args.product_ids.is_empty() {
        let placeholders = (0..args.product_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, COALESCE(is_active, 1), catalog_type
             FROM products
             WHERE tenant_id = ?1 AND id IN ({placeholders})"
        );
        let mut p_vals: Vec<rusqlite::types::Value> =
            Vec::with_capacity(args.product_ids.len() + 1);
        p_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        for pid in &args.product_ids {
            p_vals.push(rusqlite::types::Value::Text(pid.clone()));
        }
        let mut stmt = tx.prepare(&sql)?;
        let mut dish_by_id: HashMap<String, (bool, String)> = HashMap::new();
        let rows = stmt.query_map(rusqlite::params_from_iter(p_vals), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)? != 0,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (id, active, ctype) = row?;
            dish_by_id.insert(id, (active, ctype));
        }

        for pid in &args.product_ids {
            match dish_by_id.get(pid) {
                Some((is_active, catalog_type))
                    if catalog_type != "variant_parent"
                        && (*is_active || kept_products.contains(pid.as_str())) => {}
                _ => {
                    return Err(RestaurantModifierError::NotFound {
                        error_code: "RESTAURANT_MODIFIER_GROUP_PRODUCT_UNAVAILABLE",
                        message: "A dish is unavailable for this group",
                    });
                }
            }
        }

        if args.is_active {
            let exclude_clause = if before.is_some() {
                format!(" AND g.id != ?{}", args.product_ids.len() + 3)
            } else {
                String::new()
            };
            let placeholders_c = (0..args.product_ids.len())
                .map(|i| format!("?{}", i + 3))
                .collect::<Vec<_>>()
                .join(", ");
            let c_sql = format!(
                "SELECT pg.product_id, COUNT(*), COALESCE(SUM(g.min_selections), 0)
                 FROM restaurant_product_modifier_groups pg
                 INNER JOIN restaurant_modifier_groups g ON g.id = pg.group_id
                 WHERE g.tenant_id = ?1 AND g.site_id = ?2 AND g.is_active = 1
                   AND pg.product_id IN ({placeholders_c}){exclude_clause}
                 GROUP BY pg.product_id"
            );
            let mut c_vals: Vec<rusqlite::types::Value> =
                Vec::with_capacity(args.product_ids.len() + 3);
            c_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
            c_vals.push(rusqlite::types::Value::Text(args.site_id.clone()));
            for pid in &args.product_ids {
                c_vals.push(rusqlite::types::Value::Text(pid.clone()));
            }
            if let Some(ref b) = before {
                c_vals.push(rusqlite::types::Value::Text(b.id.clone()));
            }
            let mut c_stmt = tx.prepare(&c_sql)?;
            let crowded: Vec<String> = c_stmt
                .query_map(rusqlite::params_from_iter(c_vals), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .filter(|(_, g_count, mins)| {
                    *g_count >= MAX_RESTAURANT_GROUPS_PER_PRODUCT
                        || (*mins + args.min_selections) > (MAX_RESTAURANT_GROUP_OPTIONS as i64)
                })
                .map(|(pid, _, _)| pid)
                .collect();
            if !crowded.is_empty() {
                return Err(RestaurantModifierError::Conflict {
                    error_code: "RESTAURANT_MODIFIER_GROUP_LIMIT_REACHED",
                    message: "A dish already shows the maximum number of groups or required choices",
                    details: Some(json!({
                        "productIds": crowded,
                        "maxGroups": MAX_RESTAURANT_GROUPS_PER_PRODUCT,
                        "maxRequired": MAX_RESTAURANT_GROUP_OPTIONS,
                    })),
                });
            }
        }
    }

    let now = now_iso_utc();
    let next_version = args.expected_version + 1;
    let saved_id = match before.as_ref() {
        Some(b) => {
            let updated = tx.execute(
                "UPDATE restaurant_modifier_groups
                 SET name = ?1, name_key = ?2, kind = ?3, selection = ?4,
                     min_selections = ?5, max_selections = ?6, is_active = ?7,
                     version = ?8, updated_by = ?9, updated_at = ?10
                 WHERE tenant_id = ?11 AND site_id = ?12 AND id = ?13 AND version = ?14",
                params![
                    args.name,
                    name_key,
                    args.kind,
                    args.selection,
                    args.min_selections,
                    args.max_selections,
                    if args.is_active { 1 } else { 0 },
                    next_version,
                    actor_id,
                    now,
                    tenant_id,
                    args.site_id,
                    b.id,
                    args.expected_version,
                ],
            )?;
            if updated == 0 {
                return Err(changed());
            }
            b.id.clone()
        }
        None => {
            let id = nanoid_21();
            tx.execute(
                "INSERT INTO restaurant_modifier_groups (
                    id, tenant_id, site_id, name, name_key, kind, selection,
                    min_selections, max_selections, is_active, version,
                    created_by, updated_by, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
                params![
                    id,
                    tenant_id,
                    args.site_id,
                    args.name,
                    name_key,
                    args.kind,
                    args.selection,
                    args.min_selections,
                    args.max_selections,
                    if args.is_active { 1 } else { 0 },
                    next_version,
                    actor_id,
                    actor_id,
                    now,
                    now,
                ],
            )?;
            id
        }
    };

    let row = read_group_row(&tx, tenant_id, &args.site_id, &saved_id)?.ok_or_else(changed)?;

    tx.execute(
        "DELETE FROM restaurant_modifier_group_items WHERE tenant_id = ?1 AND group_id = ?2",
        params![tenant_id, row.id],
    )?;
    for (position, catalog_id) in args.catalog_ids.iter().enumerate() {
        tx.execute(
            "INSERT INTO restaurant_modifier_group_items (
                id, tenant_id, group_id, catalog_id, position
             ) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![nanoid_21(), tenant_id, row.id, catalog_id, position as i64],
        )?;
    }

    tx.execute(
        "DELETE FROM restaurant_product_modifier_groups WHERE tenant_id = ?1 AND group_id = ?2",
        params![tenant_id, row.id],
    )?;
    for product_id in &args.product_ids {
        tx.execute(
            "INSERT INTO restaurant_product_modifier_groups (
                id, tenant_id, group_id, product_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![nanoid_21(), tenant_id, row.id, product_id, now],
        )?;
    }

    let result = SavedModifierGroupResult {
        row: row.clone(),
        catalog_ids: args.catalog_ids.clone(),
        product_ids: args.product_ids.clone(),
    };

    let before_val = before.as_ref().map(|b| {
        let mut obj = serde_json::to_value(b).expect("ModifierGroupRow serializes");
        if let Some(m) = obj.as_object_mut() {
            m.insert("catalogIds".to_string(), json!(kept_options_vec));
            m.insert("productIds".to_string(), json!(kept_products_vec));
        }
        obj
    });
    let after_val = serde_json::to_value(&result).expect("SavedModifierGroupResult serializes");
    let meta_val = json!({ "siteId": args.site_id });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "restaurant_modifier_group.save",
            resource_type: "restaurant_modifier_group",
            resource_id: &row.id,
            before: before_val.as_ref(),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &after_val,
    )?;
    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sheet_order_matches_locale_compare_for_spanish_names() {
        let mut rows = [
            ("extra", "Queso"),
            ("extra", "zumo"),
            ("extra", "Ácido"),
            ("extra", "Ñame"),
            ("extra", "Tocineta"),
            ("extra", "tocineta"),
            ("extra", "Aceite"),
            ("choice", "Término"),
        ];
        rows.sort_by(|a, b| cmp_sheet_order(a.0, a.1, b.0, b.1));
        let names: Vec<&str> = rows.iter().map(|r| r.1).collect();
        assert_eq!(
            names,
            [
                "Término", "Aceite", "Ácido", "Ñame", "Queso", "tocineta", "Tocineta", "zumo"
            ]
        );
    }
}
