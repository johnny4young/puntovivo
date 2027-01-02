//! Kitchen Display System (KDS) stations, routing rules, board projection,
//! legacy ticket adoption, and order/line state transitions.
//!
//! Mirrors `packages/server/src/application/kds/{common,configuration,events,legacy,line-state,read,snapshot,transitionOrder}.ts`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use chrono_tz::Tz;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::modules::is_module_active_for_tenant;
use crate::peripherals::{ReceiptDocument, ReceiptLine, build_escpos_bytes};
use crate::{DbError, nanoid_21, now_iso_utc};

pub const KDS_MAX_LINES: usize = 200;
pub const KDS_READY_TTL_MINUTES: i64 = 5;
const KDS_MAX_SNAPSHOT_BYTES: usize = 512 * 1024;
const KDS_MAX_MODIFIERS_BYTES: usize = 32 * 1024;

#[derive(Debug)]
pub enum KdsError {
    BadRequest {
        error_code: &'static str,
        message: &'static str,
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
    },
    Db(DbError),
}

impl From<DbError> for KdsError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for KdsError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

fn stale_version(message: &'static str) -> KdsError {
    KdsError::Conflict {
        error_code: "STALE_VERSION",
        message,
    }
}

fn invalid_config() -> KdsError {
    KdsError::BadRequest {
        error_code: "KDS_CONFIGURATION_INVALID",
        message: "Kitchen configuration is not valid in this site",
    }
}

fn snapshot_invalid(message: &'static str) -> KdsError {
    KdsError::Conflict {
        error_code: "KDS_SNAPSHOT_INVALID",
        message,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KdsStationPrinterConfig {
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paper_width: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub character_set: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copies: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KdsStationRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub code: String,
    pub name: String,
    pub is_active: bool,
    pub position: i64,
    pub printer_config: Option<KdsStationPrinterConfig>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KdsRoutingRuleRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub target_kind: String,
    pub target_id: String,
    pub route: String,
    pub station_id: Option<String>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KdsRoutingRuleSummary {
    pub id: String,
    pub route: String,
    pub station_id: Option<String>,
    pub version: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KdsRoutingTargetItem {
    pub id: String,
    pub name: String,
    pub rule: Option<KdsRoutingRuleSummary>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KdsRoutingTargetsPage {
    pub items: Vec<KdsRoutingTargetItem>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone)]
pub enum PrinterConfigUpdate {
    Keep,
    Clear,
    Set(KdsStationPrinterConfig),
}

#[derive(Debug, Clone)]
pub struct SaveKdsStationArgs {
    pub site_id: String,
    pub code: String,
    pub name: String,
    pub is_active: bool,
    pub position: i64,
    pub printer_config: PrinterConfigUpdate,
    pub expected_version: i64,
}

#[derive(Debug, Clone)]
pub struct SaveKdsRoutingRuleArgs {
    pub site_id: String,
    pub target_kind: String,
    pub target_id: String,
    pub route: String,
    pub station_id: Option<String>,
    pub expected_rule_id: Option<String>,
    pub expected_version: i64,
}

#[derive(Debug, Clone)]
pub struct RemoveKdsRoutingRuleArgs {
    pub site_id: String,
    pub target_kind: String,
    pub target_id: String,
    pub expected_rule_id: Option<String>,
    pub expected_version: i64,
}

fn required_nullable<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    Option::deserialize(d)
}

fn deserialize_non_null_option<'de, T, D>(d: D) -> Result<Option<T>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    T::deserialize(d).map(Some)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KdsModifierSnapshot {
    pub name: String,
    pub quantity: f64,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_non_null_option"
    )]
    pub kind: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct KitchenItemSnapshot {
    pub sale_item_id: String,
    pub product_id: String,
    pub product_name: String,
    pub quantity: f64,
    #[serde(deserialize_with = "required_nullable")]
    pub unit_label: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub notes: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub round_id: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub round_label: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub course_key: Option<String>,
    #[serde(deserialize_with = "required_nullable")]
    pub diner_label: Option<String>,
    pub modifiers: Vec<KdsModifierSnapshot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KitchenBoardLine {
    #[serde(flatten)]
    pub snapshot: KitchenItemSnapshot,
    pub id: Option<String>,
    pub version: Option<i64>,
    pub status: String,
    pub current_sale_id: String,
    pub current_sale_number: Option<String>,
    pub current_table_id: Option<String>,
    pub current_table_label: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KdsOrderResponse {
    pub id: String,
    pub version: i64,
    pub sale_id: String,
    pub sale_number: String,
    pub table_id: Option<String>,
    pub table_label: Option<String>,
    pub multiple_destinations: bool,
    pub station: String,
    pub station_name: Option<String>,
    pub items: Vec<KitchenBoardLine>,
    pub integrity: &'static str,
    pub notes: Option<String>,
    pub status: String,
    pub created_at: String,
    pub ready_at: Option<String>,
    pub ready_by_user_id: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct KdsListResponse {
    pub items: Vec<KdsOrderResponse>,
    pub has_more: bool,
    pub ready_ttl_minutes: i64,
}

#[derive(Debug, Clone)]
struct KdsOrderRow {
    id: String,
    tenant_id: String,
    site_id: String,
    sale_id: String,
    table_id: Option<String>,
    table_label: Option<String>,
    sale_number: String,
    station: String,
    station_name: Option<String>,
    dispatch_key: String,
    snapshot_version: i64,
    version: i64,
    items_json: String,
    notes: Option<String>,
    status: String,
    created_at: String,
    ready_at: Option<String>,
    ready_by_user_id: Option<String>,
    updated_at: String,
}

#[derive(Debug, Clone)]
struct KdsOrderLineRow {
    id: String,
    tenant_id: String,
    order_id: String,
    source_sale_item_id: String,
    product_id: String,
    product_name: String,
    quantity: f64,
    unit_label: Option<String>,
    notes: Option<String>,
    round_id: Option<String>,
    round_label: Option<String>,
    course_key: Option<String>,
    diner_label: Option<String>,
    modifiers_raw: String,
    current_sale_id: String,
    current_table_id: Option<String>,
    current_table_label: Option<String>,
    status: String,
    version: i64,
    ready_at: Option<String>,
    ready_by_user_id: Option<String>,
    updated_at: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyKitchenItem {
    sale_item_id: String,
    product_id: String,
    product_name: String,
    quantity: f64,
    #[serde(default)]
    notes: Option<String>,
}

fn require_kds_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
) -> Result<String, KdsError> {
    let Some(sid) = site_id else {
        return Err(KdsError::NotFound {
            error_code: "KDS_ORDER_NOT_FOUND",
            message: "No active kitchen in the current scope",
        });
    };
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![sid, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    match found {
        Some(id) => Ok(id),
        None => Err(KdsError::NotFound {
            error_code: "KDS_ORDER_NOT_FOUND",
            message: "No active kitchen in the current scope",
        }),
    }
}

fn require_kds_active_in_tx(
    tx: &Connection,
    tenant_id: &str,
    message: &'static str,
) -> Result<(), KdsError> {
    if !is_module_active_for_tenant(tx, tenant_id, "kds")? {
        return Err(KdsError::Forbidden {
            error_code: "MODULE_NOT_ACTIVATED",
            message,
            details: Some(json!({ "moduleId": "kds" })),
        });
    }
    Ok(())
}

fn parse_station_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<KdsStationRow> {
    let raw_printer: Option<String> = r.get(7)?;
    let printer_config = raw_printer.and_then(|s| serde_json::from_str(&s).ok());
    Ok(KdsStationRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        code: r.get(3)?,
        name: r.get(4)?,
        is_active: r.get::<_, i64>(5)? != 0,
        position: r.get(6)?,
        printer_config,
        version: r.get(8)?,
        created_at: r.get(9)?,
        updated_at: r.get(10)?,
    })
}

fn read_station_by_code(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    code: &str,
) -> Result<Option<KdsStationRow>, DbError> {
    conn.query_row(
        "SELECT id, tenant_id, site_id, code, name, is_active, position,
                printer_config_json, version, created_at, updated_at
         FROM kds_stations
         WHERE tenant_id = ?1 AND site_id = ?2 AND code = ?3
         LIMIT 1",
        params![tenant_id, site_id, code],
        parse_station_row,
    )
    .optional()
    .map_err(DbError::from)
}

fn read_routing_rule(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    target_kind: &str,
    target_id: &str,
) -> Result<Option<KdsRoutingRuleRow>, DbError> {
    conn.query_row(
        "SELECT id, tenant_id, site_id, target_kind, target_id, route,
                station_id, version, created_at, updated_at
         FROM kds_routing_rules
         WHERE tenant_id = ?1 AND site_id = ?2 AND target_kind = ?3 AND target_id = ?4
         LIMIT 1",
        params![tenant_id, site_id, target_kind, target_id],
        |r| {
            Ok(KdsRoutingRuleRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                site_id: r.get(2)?,
                target_kind: r.get(3)?,
                target_id: r.get(4)?,
                route: r.get(5)?,
                station_id: r.get(6)?,
                version: r.get(7)?,
                created_at: r.get(8)?,
                updated_at: r.get(9)?,
            })
        },
    )
    .optional()
    .map_err(DbError::from)
}

fn parse_kds_order_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<KdsOrderRow> {
    Ok(KdsOrderRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        sale_id: r.get(3)?,
        table_id: r.get(4)?,
        table_label: r.get(5)?,
        sale_number: r.get(6)?,
        station: r.get(7)?,
        station_name: r.get(8)?,
        dispatch_key: r.get(9)?,
        snapshot_version: r.get(10)?,
        version: r.get(11)?,
        items_json: r.get(12)?,
        notes: r.get(13)?,
        status: r.get(14)?,
        created_at: r.get(15)?,
        ready_at: r.get(16)?,
        ready_by_user_id: r.get(17)?,
        updated_at: r.get(18)?,
    })
}

fn read_kds_order(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<Option<KdsOrderRow>, DbError> {
    conn.query_row(
        "SELECT id, tenant_id, site_id, sale_id, table_id, table_label, sale_number,
                station, station_name, dispatch_key, snapshot_version, version,
                items_json, notes, status, created_at, ready_at, ready_by_user_id, updated_at
         FROM kds_orders
         WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3
         LIMIT 1",
        params![id, tenant_id, site_id],
        parse_kds_order_row,
    )
    .optional()
    .map_err(DbError::from)
}

fn escape_like_preserve_case(search: &str) -> String {
    let mut out = String::with_capacity(search.len() + 2);
    out.push('%');
    for ch in search.chars() {
        if matches!(ch, '!' | '%' | '_') {
            out.push('!');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

pub fn list_kds_stations(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<KdsStationRow>, KdsError> {
    require_kds_site(conn, tenant_id, Some(site_id))?;
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, site_id, code, name, is_active, position,
                printer_config_json, version, created_at, updated_at
         FROM kds_stations
         WHERE tenant_id = ?1 AND site_id = ?2
         ORDER BY position ASC, code ASC
         LIMIT 64",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id], parse_station_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[derive(Debug, Clone, Copy)]
pub struct KdsActorScope<'a> {
    pub tenant_id: &'a str,
    pub site_id: Option<&'a str>,
    pub actor_id: &'a str,
}

#[derive(Debug, Clone)]
pub struct ListKdsRoutingTargetsArgs<'a> {
    pub site_id: &'a str,
    pub target_kind: &'a str,
    pub search: &'a str,
    pub configured_only: bool,
    pub cursor: Option<&'a str>,
    pub limit: i64,
}

pub fn list_kds_routing_targets(
    conn: &Connection,
    tenant_id: &str,
    args: &ListKdsRoutingTargetsArgs<'_>,
) -> Result<KdsRoutingTargetsPage, KdsError> {
    let site_id = args.site_id;
    let target_kind = args.target_kind;
    let search = args.search;
    let configured_only = args.configured_only;
    let cursor = args.cursor;
    let limit = args.limit;
    require_kds_site(conn, tenant_id, Some(site_id))?;
    let is_product = target_kind == "product";
    let table = if is_product { "products" } else { "categories" };
    let search_clause = if is_product {
        " AND (?5 = 0 OR c.name LIKE ?6 ESCAPE '!' OR c.sku LIKE ?6 ESCAPE '!')"
    } else {
        " AND (?5 = 0 OR c.name LIKE ?6 ESCAPE '!')"
    };
    let sql = format!(
        "SELECT c.id, c.name, r.id, r.route, r.station_id, r.version
         FROM {table} c
         LEFT JOIN kds_routing_rules r
           ON r.tenant_id = ?1
          AND r.site_id = ?2
          AND r.target_kind = ?3
          AND r.target_id = c.id
         WHERE c.tenant_id = ?1
           AND (?7 = 0 OR r.id IS NOT NULL)
           {search_clause}
           AND (?8 = 0 OR c.id > ?9)
         ORDER BY c.id ASC
         LIMIT ?4"
    );
    let pattern = escape_like_preserve_case(search);
    let fetch_limit = limit + 1;
    let has_search = if search.is_empty() { 0 } else { 1 };
    let has_configured = if configured_only { 1 } else { 0 };
    let has_cursor = if cursor.is_some() { 1 } else { 0 };
    let cursor_str = cursor.unwrap_or("");

    let mut stmt = conn.prepare(&sql)?;
    let mut rows: Vec<KdsRoutingTargetItem> = stmt
        .query_map(
            params![
                tenant_id,
                site_id,
                target_kind,
                fetch_limit,
                has_search,
                pattern,
                has_configured,
                has_cursor,
                cursor_str
            ],
            |r| {
                let rule_id: Option<String> = r.get(2)?;
                let rule = match rule_id {
                    Some(id) => Some(KdsRoutingRuleSummary {
                        id,
                        route: r.get(3)?,
                        station_id: r.get(4)?,
                        version: r.get(5)?,
                    }),
                    None => None,
                };
                Ok(KdsRoutingTargetItem {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    rule,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > limit;
    if has_more {
        rows.truncate(limit as usize);
    }
    let next_cursor = if has_more {
        rows.last().map(|item| item.id.clone())
    } else {
        None
    };
    Ok(KdsRoutingTargetsPage {
        items: rows,
        next_cursor,
    })
}

pub fn save_kds_station_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    args: &SaveKdsStationArgs,
) -> Result<KdsStationRow, KdsError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_kds_site(&tx, tenant_id, Some(&args.site_id))?;
    require_kds_active_in_tx(&tx, tenant_id, "Kitchen display is not active")?;

    let before = read_station_by_code(&tx, tenant_id, &args.site_id, &args.code)?;
    let current_ver = before.as_ref().map(|s| s.version).unwrap_or(0);
    if current_ver != args.expected_version {
        return Err(stale_version(
            "Kitchen configuration changed; refresh before saving",
        ));
    }

    if !args.is_active {
        let referenced = match before.as_ref() {
            Some(b) => tx
                .query_row(
                    "SELECT id FROM kds_routing_rules
                     WHERE tenant_id = ?1 AND site_id = ?2 AND station_id = ?3
                     LIMIT 1",
                    params![tenant_id, args.site_id, b.id],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .is_some(),
            None => false,
        };
        let pending = tx
            .query_row(
                "SELECT id FROM kds_orders
                 WHERE tenant_id = ?1 AND site_id = ?2 AND station = ?3 AND status = 'pending'
                 LIMIT 1",
                params![tenant_id, args.site_id, args.code],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .is_some();
        if args.code == "main" || referenced || pending {
            return Err(KdsError::Conflict {
                error_code: "KDS_STATION_IN_USE",
                message: "Kitchen station has active work or routing",
            });
        }
    }

    if before.is_none() {
        let count: i64 = tx.query_row(
            "SELECT COUNT(*) FROM kds_stations WHERE tenant_id = ?1 AND site_id = ?2",
            params![tenant_id, args.site_id],
            |r| r.get(0),
        )?;
        let main_exists = tx
            .query_row(
                "SELECT id FROM kds_stations
                 WHERE tenant_id = ?1 AND site_id = ?2 AND code = 'main'
                 LIMIT 1",
                params![tenant_id, args.site_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .is_some();
        let max_allowed = if args.code == "main" || main_exists {
            64
        } else {
            63
        };
        if count >= max_allowed {
            return Err(invalid_config());
        }
    }

    let next_printer_config: Option<KdsStationPrinterConfig> = match &args.printer_config {
        PrinterConfigUpdate::Keep => before.as_ref().and_then(|b| b.printer_config.clone()),
        PrinterConfigUpdate::Clear => None,
        PrinterConfigUpdate::Set(cfg) => {
            if cfg.mode == "none" {
                None
            } else {
                Some(KdsStationPrinterConfig {
                    mode: cfg.mode.clone(),
                    host: if cfg.mode == "tcp" {
                        cfg.host.as_deref().map(|h| h.trim().to_string())
                    } else {
                        None
                    },
                    port: if cfg.mode == "tcp" {
                        Some(cfg.port.unwrap_or(9100))
                    } else {
                        None
                    },
                    paper_width: Some(
                        cfg.paper_width
                            .clone()
                            .unwrap_or_else(|| "80mm".to_string()),
                    ),
                    character_set: Some(
                        cfg.character_set
                            .clone()
                            .unwrap_or_else(|| "cp858".to_string()),
                    ),
                    copies: Some(cfg.copies.unwrap_or(1)),
                })
            }
        }
    };
    let printer_json = next_printer_config
        .as_ref()
        .map(|cfg| serde_json::to_string(cfg).expect("KdsStationPrinterConfig serializes"));

    let now = now_iso_utc();
    let next_version = current_ver + 1;
    if let Some(ref b) = before {
        let updated = tx.execute(
            "UPDATE kds_stations
             SET name = ?1, is_active = ?2, position = ?3, printer_config_json = ?4,
                 version = ?5, updated_at = ?6
             WHERE tenant_id = ?7 AND site_id = ?8 AND code = ?9 AND version = ?10",
            params![
                args.name,
                if args.is_active { 1 } else { 0 },
                args.position,
                printer_json,
                next_version,
                now,
                tenant_id,
                args.site_id,
                b.code,
                args.expected_version,
            ],
        )?;
        if updated != 1 {
            return Err(stale_version(
                "Kitchen configuration changed; refresh before saving",
            ));
        }
    } else {
        tx.execute(
            "INSERT INTO kds_stations (
                id, tenant_id, site_id, code, name, is_active, position,
                printer_config_json, version, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                nanoid_21(),
                tenant_id,
                args.site_id,
                args.code,
                args.name,
                if args.is_active { 1 } else { 0 },
                args.position,
                printer_json,
                next_version,
                now,
                now,
            ],
        )?;
    }

    let after = read_station_by_code(&tx, tenant_id, &args.site_id, &args.code)?
        .ok_or_else(|| stale_version("Kitchen configuration changed; refresh before saving"))?;
    let before_val = before
        .as_ref()
        .map(|b| serde_json::to_value(b).expect("KdsStationRow serializes"));
    let after_val = serde_json::to_value(&after).expect("KdsStationRow serializes");
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "kds.station.saved",
            resource_type: "kds_configuration",
            resource_id: &after.id,
            before: before_val.as_ref(),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(after)
}

pub fn save_kds_routing_rule_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    args: &SaveKdsRoutingRuleArgs,
) -> Result<KdsRoutingRuleRow, KdsError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_kds_site(&tx, tenant_id, Some(&args.site_id))?;
    require_kds_active_in_tx(&tx, tenant_id, "Kitchen display is not active")?;

    let target_table = if args.target_kind == "product" {
        "products"
    } else {
        "categories"
    };
    let target_exists = tx
        .query_row(
            &format!("SELECT id FROM {target_table} WHERE id = ?1 AND tenant_id = ?2 LIMIT 1"),
            params![args.target_id, tenant_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    if !target_exists {
        return Err(invalid_config());
    }

    if args.route == "station" {
        let Some(ref sid) = args.station_id else {
            return Err(invalid_config());
        };
        let station_ok = tx
            .query_row(
                "SELECT id FROM kds_stations
                 WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3 AND is_active = 1
                 LIMIT 1",
                params![sid, tenant_id, args.site_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
            .is_some();
        if !station_ok {
            return Err(invalid_config());
        }
    }

    let before = read_routing_rule(
        &tx,
        tenant_id,
        &args.site_id,
        &args.target_kind,
        &args.target_id,
    )?;
    if before.as_ref().map(|r| r.id.as_str()) != args.expected_rule_id.as_deref() {
        return Err(stale_version(
            "Kitchen configuration changed; refresh before saving",
        ));
    }
    let current_ver = before.as_ref().map(|r| r.version).unwrap_or(0);
    if current_ver != args.expected_version {
        return Err(stale_version(
            "Kitchen configuration changed; refresh before saving",
        ));
    }

    let now = now_iso_utc();
    let next_version = current_ver + 1;
    if before.is_some() {
        let updated = tx.execute(
            "UPDATE kds_routing_rules
             SET route = ?1, station_id = ?2, version = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND site_id = ?6 AND target_kind = ?7
               AND target_id = ?8 AND version = ?9",
            params![
                args.route,
                args.station_id,
                next_version,
                now,
                tenant_id,
                args.site_id,
                args.target_kind,
                args.target_id,
                args.expected_version,
            ],
        )?;
        if updated != 1 {
            return Err(stale_version(
                "Kitchen configuration changed; refresh before saving",
            ));
        }
    } else {
        tx.execute(
            "INSERT INTO kds_routing_rules (
                id, tenant_id, site_id, target_kind, target_id, route,
                station_id, version, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                nanoid_21(),
                tenant_id,
                args.site_id,
                args.target_kind,
                args.target_id,
                args.route,
                args.station_id,
                next_version,
                now,
                now,
            ],
        )?;
    }

    let after = read_routing_rule(
        &tx,
        tenant_id,
        &args.site_id,
        &args.target_kind,
        &args.target_id,
    )?
    .ok_or_else(|| stale_version("Kitchen configuration changed; refresh before saving"))?;

    let before_val = before
        .as_ref()
        .map(|b| serde_json::to_value(b).expect("KdsRoutingRuleRow serializes"));
    let after_val = serde_json::to_value(&after).expect("KdsRoutingRuleRow serializes");
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "kds.routing.saved",
            resource_type: "kds_configuration",
            resource_id: &after.id,
            before: before_val.as_ref(),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(after)
}

pub fn remove_kds_routing_rule_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    args: &RemoveKdsRoutingRuleArgs,
) -> Result<bool, KdsError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_kds_site(&tx, tenant_id, Some(&args.site_id))?;
    require_kds_active_in_tx(&tx, tenant_id, "Kitchen display is not active")?;

    let before = read_routing_rule(
        &tx,
        tenant_id,
        &args.site_id,
        &args.target_kind,
        &args.target_id,
    )?;
    if before.as_ref().map(|r| r.id.as_str()) != args.expected_rule_id.as_deref() {
        return Err(stale_version(
            "Kitchen configuration changed; refresh before saving",
        ));
    }
    let current_ver = before.as_ref().map(|r| r.version).unwrap_or(0);
    if current_ver != args.expected_version {
        return Err(stale_version(
            "Kitchen configuration changed; refresh before saving",
        ));
    }

    let Some(existing) = before else {
        tx.commit()?;
        return Ok(false);
    };

    let deleted = tx.execute(
        "DELETE FROM kds_routing_rules
         WHERE tenant_id = ?1 AND site_id = ?2 AND target_kind = ?3
           AND target_id = ?4 AND version = ?5",
        params![
            tenant_id,
            args.site_id,
            args.target_kind,
            args.target_id,
            args.expected_version,
        ],
    )?;
    if deleted != 1 {
        return Err(stale_version(
            "Kitchen configuration changed; refresh before saving",
        ));
    }

    let before_val = serde_json::to_value(&existing).expect("KdsRoutingRuleRow serializes");
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "kds.routing.removed",
            resource_type: "kds_configuration",
            resource_id: &existing.id,
            before: Some(&before_val),
            after: None,
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(true)
}

fn validate_label(s: &str) -> bool {
    let len = s.encode_utf16().count();
    (1..=500).contains(&len) && !s.trim().is_empty()
}

fn validate_id_str(s: &str) -> bool {
    let len = s.encode_utf16().count();
    (1..=128).contains(&len)
}

fn validate_qty(q: f64) -> bool {
    q.is_finite() && q > 0.0 && q <= 1_000_000_000.0
}

fn validate_kitchen_snapshots(items: &[KitchenItemSnapshot]) -> Result<(), KdsError> {
    if items.is_empty() || items.len() > KDS_MAX_LINES {
        return Err(snapshot_invalid(
            "Kitchen submission contains invalid or oversized preparation data",
        ));
    }
    let mut seen: HashSet<&str> = HashSet::with_capacity(items.len());
    for item in items {
        if !validate_id_str(&item.sale_item_id)
            || !validate_id_str(&item.product_id)
            || !validate_label(&item.product_name)
            || !validate_qty(item.quantity)
            || !seen.insert(item.sale_item_id.as_str())
        {
            return Err(snapshot_invalid(
                "Kitchen submission contains invalid or oversized preparation data",
            ));
        }
        if let Some(ref ul) = item.unit_label
            && ul.encode_utf16().count() > 80
        {
            return Err(snapshot_invalid(
                "Kitchen submission contains invalid or oversized preparation data",
            ));
        }
        if let Some(ref n) = item.notes
            && n.encode_utf16().count() > 8_192
        {
            return Err(snapshot_invalid(
                "Kitchen submission contains invalid or oversized preparation data",
            ));
        }
        if let Some(ref rid) = item.round_id
            && !validate_id_str(rid)
        {
            return Err(snapshot_invalid(
                "Kitchen submission contains invalid or oversized preparation data",
            ));
        }
        if let Some(ref rl) = item.round_label
            && !validate_label(rl)
        {
            return Err(snapshot_invalid(
                "Kitchen submission contains invalid or oversized preparation data",
            ));
        }
        if let Some(ref ck) = item.course_key
            && ck.encode_utf16().count() > 80
        {
            return Err(snapshot_invalid(
                "Kitchen submission contains invalid or oversized preparation data",
            ));
        }
        if let Some(ref dl) = item.diner_label
            && !validate_label(dl)
        {
            return Err(snapshot_invalid(
                "Kitchen submission contains invalid or oversized preparation data",
            ));
        }
        if item.modifiers.len() > 20 {
            return Err(snapshot_invalid(
                "Kitchen submission contains invalid or oversized preparation data",
            ));
        }
        for m in &item.modifiers {
            if !validate_label(&m.name) || !validate_qty(m.quantity) {
                return Err(snapshot_invalid(
                    "Kitchen submission contains invalid or oversized preparation data",
                ));
            }
            if let Some(ref k) = m.kind
                && !matches!(k.as_str(), "choice" | "without" | "extra")
            {
                return Err(snapshot_invalid(
                    "Kitchen submission contains invalid or oversized preparation data",
                ));
            }
        }
    }
    let normalized =
        crate::audit::normalize_js_json(&serde_json::to_value(items).unwrap_or(Value::Null));
    let serialized = serde_json::to_string(&normalized).unwrap_or_default();
    if serialized.len() > KDS_MAX_SNAPSHOT_BYTES {
        return Err(snapshot_invalid(
            "Kitchen submission contains invalid or oversized preparation data",
        ));
    }
    Ok(())
}

fn parse_legacy_kitchen_items(blob: &str) -> Result<Vec<LegacyKitchenItem>, KdsError> {
    if blob.len() > KDS_MAX_SNAPSHOT_BYTES {
        return Err(snapshot_invalid("Kitchen snapshot cannot be decoded"));
    }
    let items: Vec<LegacyKitchenItem> = serde_json::from_str(blob)
        .map_err(|_| snapshot_invalid("Kitchen snapshot cannot be decoded"))?;
    if items.is_empty() || items.len() > KDS_MAX_LINES {
        return Err(snapshot_invalid(
            "Kitchen snapshot is incomplete or duplicated",
        ));
    }
    let mut seen: HashSet<&str> = HashSet::with_capacity(items.len());
    for item in &items {
        if !validate_id_str(&item.sale_item_id)
            || !validate_id_str(&item.product_id)
            || !validate_label(&item.product_name)
            || !validate_qty(item.quantity)
            || !seen.insert(item.sale_item_id.as_str())
        {
            return Err(snapshot_invalid(
                "Kitchen snapshot is incomplete or duplicated",
            ));
        }
        if let Some(ref n) = item.notes
            && n.encode_utf16().count() > 8_192
        {
            return Err(snapshot_invalid(
                "Kitchen snapshot is incomplete or duplicated",
            ));
        }
    }
    Ok(items)
}

fn insert_kitchen_event(
    tx: &Transaction<'_>,
    order: &KdsOrderRow,
    kind: &str,
    actor_id: Option<&str>,
    facts: &Value,
    notify: bool,
) -> Result<String, DbError> {
    let event_id = nanoid_21();
    let now = now_iso_utc();
    let facts_json = serde_json::to_string(facts).unwrap_or_else(|_| "{}".to_string());
    tx.execute(
        "INSERT INTO kds_order_events (
            id, tenant_id, site_id, order_id, sequence, kind, actor_id, facts, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
        params![
            event_id,
            order.tenant_id,
            order.site_id,
            order.id,
            order.version,
            kind,
            actor_id,
            facts_json,
            now,
        ],
    )?;
    if notify {
        let payload = json!({
            "eventId": event_id,
            "orderId": order.id,
            "siteId": order.site_id,
        })
        .to_string();
        tx.execute(
            "INSERT INTO kds_outbox (
                id, tenant_id, event_id, payload, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![nanoid_21(), order.tenant_id, event_id, payload, now, now],
        )?;
    }
    Ok(event_id)
}

struct OrderStatusPatch {
    status: String,
    ready_at: Option<String>,
    ready_by_user_id: Option<String>,
}

fn append_kitchen_event(
    tx: &Transaction<'_>,
    order: &KdsOrderRow,
    kind: &str,
    actor_id: Option<&str>,
    facts: &Value,
    patch: Option<OrderStatusPatch>,
) -> Result<KdsOrderRow, KdsError> {
    let now = now_iso_utc();
    let next_version = order.version + 1;
    let mut next = order.clone();
    next.version = next_version;
    next.updated_at = now.clone();
    if let Some(p) = patch {
        next.status = p.status;
        next.ready_at = p.ready_at;
        next.ready_by_user_id = p.ready_by_user_id;
    }

    let updated = tx.execute(
        "UPDATE kds_orders
         SET status = ?1, ready_at = ?2, ready_by_user_id = ?3,
             version = ?4, updated_at = ?5
         WHERE id = ?6 AND tenant_id = ?7 AND site_id = ?8 AND version = ?9",
        params![
            next.status,
            next.ready_at,
            next.ready_by_user_id,
            next.version,
            next.updated_at,
            order.id,
            order.tenant_id,
            order.site_id,
            order.version,
        ],
    )?;
    if updated != 1 {
        return Err(stale_version("Kitchen ticket version changed"));
    }
    insert_kitchen_event(tx, &next, kind, actor_id, facts, true)?;
    Ok(next)
}

fn adopt_legacy_kitchen_order(
    tx: &Transaction<'_>,
    order: KdsOrderRow,
) -> Result<KdsOrderRow, KdsError> {
    if order.snapshot_version == 2 {
        return Ok(order);
    }
    if order.snapshot_version != 1 {
        return Err(snapshot_invalid("Unknown kitchen snapshot version"));
    }
    let items = parse_legacy_kitchen_items(&order.items_json)?;

    let placeholders = (0..items.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut p_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(items.len() + 1);
    p_vals.push(rusqlite::types::Value::Text(order.tenant_id.clone()));
    for item in &items {
        p_vals.push(rusqlite::types::Value::Text(item.sale_item_id.clone()));
    }
    let overlap_line = tx
        .query_row(
            &format!(
                "SELECT id FROM kds_order_lines
                 WHERE tenant_id = ?1 AND source_sale_item_id IN ({placeholders})
                 LIMIT 1"
            ),
            rusqlite::params_from_iter(p_vals.clone()),
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    let overlap_dispatch = tx
        .query_row(
            &format!(
                "SELECT id FROM kds_line_dispatches
                 WHERE tenant_id = ?1 AND source_sale_item_id IN ({placeholders})
                 LIMIT 1"
            ),
            rusqlite::params_from_iter(p_vals),
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    if overlap_line || overlap_dispatch {
        return Err(snapshot_invalid(
            "Legacy preparation overlaps another ticket",
        ));
    }

    let line_status = if order.status == "cancelled" {
        "voided"
    } else {
        order.status.as_str()
    };
    for item in &items {
        let line_id = nanoid_21();
        tx.execute(
            "INSERT INTO kds_order_lines (
                id, tenant_id, order_id, source_sale_item_id, product_id, product_name,
                quantity, notes, modifiers, current_sale_id, current_table_id,
                current_table_label, status, ready_at, ready_by_user_id,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, '[]', ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                line_id,
                order.tenant_id,
                order.id,
                item.sale_item_id,
                item.product_id,
                item.product_name,
                item.quantity,
                item.notes,
                order.sale_id,
                order.table_id,
                order.table_label,
                line_status,
                order.ready_at,
                order.ready_by_user_id,
                order.created_at,
                order.updated_at,
            ],
        )?;
        tx.execute(
            "INSERT INTO kds_line_dispatches (
                id, tenant_id, site_id, source_sale_item_id, route,
                station_code, order_line_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'station', ?5, ?6, ?7)",
            params![
                nanoid_21(),
                order.tenant_id,
                order.site_id,
                item.sale_item_id,
                order.station,
                line_id,
                order.created_at,
            ],
        )?;
    }

    tx.execute(
        "UPDATE kds_orders SET snapshot_version = 2
         WHERE id = ?1 AND tenant_id = ?2 AND snapshot_version = 1",
        params![order.id, order.tenant_id],
    )?;
    let mut adopted = order;
    adopted.snapshot_version = 2;
    let facts = json!({ "source": "legacy", "lineCount": items.len() });
    insert_kitchen_event(tx, &adopted, "adopted", None, &facts, false)?;
    Ok(adopted)
}

fn project_kitchen_orders(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    orders: &[KdsOrderRow],
) -> Result<Vec<KdsOrderResponse>, DbError> {
    let owned: Vec<&KdsOrderRow> = orders
        .iter()
        .filter(|o| o.tenant_id == tenant_id && o.site_id == site_id)
        .collect();
    if owned.is_empty() {
        return Ok(Vec::new());
    }

    // Count at most KDS_MAX_LINES + 1 entries per ticket so an oversized ticket cannot
    // exhaust the read budget for healthy tickets on the same board.
    let mut bounded_ids: Vec<String> = Vec::new();
    {
        let placeholders = (0..owned.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let max_plus_one = (KDS_MAX_LINES + 1) as i64;
        let sql = format!(
            "SELECT kds_orders.id, (
                SELECT COUNT(*) FROM (
                    SELECT 1 FROM kds_order_lines
                    WHERE tenant_id = ?1 AND order_id = kds_orders.id
                    LIMIT {max_plus_one}
                )
             )
             FROM kds_orders
             WHERE tenant_id = ?1 AND site_id = ?2 AND id IN ({placeholders})"
        );
        let mut p_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(owned.len() + 2);
        p_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        p_vals.push(rusqlite::types::Value::Text(site_id.to_string()));
        for o in &owned {
            p_vals.push(rusqlite::types::Value::Text(o.id.clone()));
        }
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(p_vals), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (id, sz) = row?;
            if (sz as usize) <= KDS_MAX_LINES {
                bounded_ids.push(id);
            }
        }
    }

    struct ProjectedLineRow {
        line: KdsOrderLineRow,
        current_sale_number: Option<String>,
        live_table_name: Option<String>,
    }
    let mut by_order: HashMap<String, Vec<ProjectedLineRow>> = HashMap::new();
    if !bounded_ids.is_empty() {
        let placeholders = (0..bounded_ids.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let row_limit = (bounded_ids.len() * KDS_MAX_LINES + 1) as i64;
        let sql = format!(
            "SELECT l.id, l.tenant_id, l.order_id, l.source_sale_item_id, l.product_id,
                    l.product_name, l.quantity, l.unit_label, l.notes, l.round_id,
                    l.round_label, l.course_key, l.diner_label, l.modifiers,
                    l.current_sale_id, l.current_table_id, l.current_table_label,
                    l.status, l.version, l.ready_at, l.ready_by_user_id, l.updated_at,
                    s.sale_number, t.name
             FROM kds_order_lines l
             LEFT JOIN sales s
               ON s.id = l.current_sale_id AND s.tenant_id = ?1
             LEFT JOIN restaurant_tables t
               ON t.id = l.current_table_id AND t.tenant_id = ?1 AND t.site_id = ?2
             WHERE l.tenant_id = ?1 AND l.order_id IN ({placeholders})
             ORDER BY l.created_at ASC, l.id ASC
             LIMIT {row_limit}"
        );
        let mut p_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(bounded_ids.len() + 2);
        p_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        p_vals.push(rusqlite::types::Value::Text(site_id.to_string()));
        for id in &bounded_ids {
            p_vals.push(rusqlite::types::Value::Text(id.clone()));
        }
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(p_vals), |r| {
            Ok(ProjectedLineRow {
                line: KdsOrderLineRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    order_id: r.get(2)?,
                    source_sale_item_id: r.get(3)?,
                    product_id: r.get(4)?,
                    product_name: r.get(5)?,
                    quantity: r.get(6)?,
                    unit_label: r.get(7)?,
                    notes: r.get(8)?,
                    round_id: r.get(9)?,
                    round_label: r.get(10)?,
                    course_key: r.get(11)?,
                    diner_label: r.get(12)?,
                    modifiers_raw: r.get(13)?,
                    current_sale_id: r.get(14)?,
                    current_table_id: r.get(15)?,
                    current_table_label: r.get(16)?,
                    status: r.get(17)?,
                    version: r.get(18)?,
                    ready_at: r.get(19)?,
                    ready_by_user_id: r.get(20)?,
                    updated_at: r.get(21)?,
                },
                current_sale_number: r.get(22)?,
                live_table_name: r.get(23)?,
            })
        })?;
        for row in rows {
            let item = row?;
            by_order
                .entry(item.line.order_id.clone())
                .or_default()
                .push(item);
        }
    }

    let mut out = Vec::with_capacity(owned.len());
    for order in owned {
        let mut response = KdsOrderResponse {
            id: order.id.clone(),
            version: order.version,
            sale_id: order.sale_id.clone(),
            sale_number: order.sale_number.clone(),
            table_id: order.table_id.clone(),
            table_label: order.table_label.clone(),
            multiple_destinations: false,
            station: order.station.clone(),
            station_name: order.station_name.clone(),
            items: Vec::new(),
            integrity: "valid",
            notes: order.notes.clone(),
            status: order.status.clone(),
            created_at: order.created_at.clone(),
            ready_at: order.ready_at.clone(),
            ready_by_user_id: order.ready_by_user_id.clone(),
            updated_at: order.updated_at.clone(),
        };

        let projected: Result<Vec<KitchenBoardLine>, ()> = (|| {
            if order.snapshot_version == 1 {
                let legacy = parse_legacy_kitchen_items(&order.items_json).map_err(|_| ())?;
                let line_status = if order.status == "cancelled" {
                    "voided".to_string()
                } else {
                    order.status.clone()
                };
                return Ok(legacy
                    .into_iter()
                    .map(|item| KitchenBoardLine {
                        snapshot: KitchenItemSnapshot {
                            sale_item_id: item.sale_item_id,
                            product_id: item.product_id,
                            product_name: item.product_name,
                            quantity: item.quantity,
                            unit_label: None,
                            notes: item.notes,
                            round_id: None,
                            round_label: None,
                            course_key: None,
                            diner_label: None,
                            modifiers: Vec::new(),
                        },
                        id: None,
                        version: None,
                        status: line_status.clone(),
                        current_sale_id: order.sale_id.clone(),
                        current_sale_number: Some(order.sale_number.clone()),
                        current_table_id: order.table_id.clone(),
                        current_table_label: order.table_label.clone(),
                    })
                    .collect());
            }

            if order.snapshot_version != 2 || order.items_json.len() > KDS_MAX_SNAPSHOT_BYTES {
                return Err(());
            }
            let snapshots: Vec<KitchenItemSnapshot> = if order.dispatch_key == "legacy" {
                let legacy = parse_legacy_kitchen_items(&order.items_json).map_err(|_| ())?;
                let mapped: Vec<KitchenItemSnapshot> = legacy
                    .into_iter()
                    .map(|item| KitchenItemSnapshot {
                        sale_item_id: item.sale_item_id,
                        product_id: item.product_id,
                        product_name: item.product_name,
                        quantity: item.quantity,
                        unit_label: None,
                        notes: item.notes,
                        round_id: None,
                        round_label: None,
                        course_key: None,
                        diner_label: None,
                        modifiers: Vec::new(),
                    })
                    .collect();
                validate_kitchen_snapshots(&mapped).map_err(|_| ())?;
                mapped
            } else {
                let parsed: Vec<KitchenItemSnapshot> =
                    serde_json::from_str(&order.items_json).map_err(|_| ())?;
                validate_kitchen_snapshots(&parsed).map_err(|_| ())?;
                parsed
            };

            let current = by_order.get(&order.id).map(Vec::as_slice).unwrap_or(&[]);
            if current.len() != snapshots.len() {
                return Err(());
            }
            let by_source: HashMap<&str, &ProjectedLineRow> = current
                .iter()
                .map(|r| (r.line.source_sale_item_id.as_str(), r))
                .collect();

            let mut board_lines = Vec::with_capacity(snapshots.len());
            for snap in snapshots {
                let proj_row = *by_source.get(snap.sale_item_id.as_str()).ok_or(())?;
                let line = &proj_row.line;
                if line.version < 1
                    || !matches!(
                        line.status.as_str(),
                        "pending" | "preparing" | "ready" | "voided"
                    )
                    || proj_row.current_sale_number.is_none()
                    || (line.current_table_id.is_some() && proj_row.live_table_name.is_none())
                    || line.modifiers_raw.len() > KDS_MAX_MODIFIERS_BYTES
                {
                    return Err(());
                }
                let parsed_mods: Vec<KdsModifierSnapshot> =
                    serde_json::from_str(&line.modifiers_raw).map_err(|_| ())?;
                let reconstructed = KitchenItemSnapshot {
                    sale_item_id: line.source_sale_item_id.clone(),
                    product_id: line.product_id.clone(),
                    product_name: line.product_name.clone(),
                    quantity: line.quantity,
                    unit_label: line.unit_label.clone(),
                    notes: line.notes.clone(),
                    round_id: line.round_id.clone(),
                    round_label: line.round_label.clone(),
                    course_key: line.course_key.clone(),
                    diner_label: line.diner_label.clone(),
                    modifiers: parsed_mods,
                };
                validate_kitchen_snapshots(std::slice::from_ref(&reconstructed)).map_err(|_| ())?;
                if reconstructed != snap {
                    return Err(());
                }
                board_lines.push(KitchenBoardLine {
                    snapshot: snap,
                    id: Some(line.id.clone()),
                    version: Some(line.version),
                    status: line.status.clone(),
                    current_sale_id: line.current_sale_id.clone(),
                    current_sale_number: proj_row.current_sale_number.clone(),
                    current_table_id: line.current_table_id.clone(),
                    current_table_label: proj_row
                        .live_table_name
                        .clone()
                        .or_else(|| line.current_table_label.clone()),
                });
            }
            Ok(board_lines)
        })();

        match projected {
            Ok(items) => {
                let live: Vec<&KitchenBoardLine> =
                    items.iter().filter(|l| l.status != "voided").collect();
                let dests: HashSet<Option<&str>> =
                    live.iter().map(|l| l.current_table_id.as_deref()).collect();
                response.multiple_destinations = dests.len() > 1;
                if !live.is_empty() {
                    if dests.len() == 1 {
                        response.table_id = live[0].current_table_id.clone();
                        response.table_label = live[0].current_table_label.clone();
                    } else {
                        response.table_id = None;
                        response.table_label = None;
                    }
                }
                response.items = items;
            }
            Err(()) => {
                response.integrity = "invalid";
                response.items.clear();
            }
        }
        out.push(response);
    }

    Ok(out)
}

pub fn list_kds_orders(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    station: Option<&str>,
    limit: i64,
) -> Result<KdsListResponse, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let cutoff = (Utc::now() - Duration::minutes(KDS_READY_TTL_MINUTES))
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    let fetch_limit = limit + 1;
    let has_station = station.is_some();
    let station_val = station.unwrap_or("");

    let mut stmt = tx.prepare(
        "SELECT id, tenant_id, site_id, sale_id, table_id, table_label, sale_number,
                station, station_name, dispatch_key, snapshot_version, version,
                items_json, notes, status, created_at, ready_at, ready_by_user_id, updated_at
         FROM kds_orders
         WHERE tenant_id = ?1
           AND site_id = ?2
           AND (?3 = 0 OR station = ?4)
           AND (
             status = 'pending'
             OR (status = 'ready' AND ready_at >= ?5)
             OR (status = 'cancelled' AND updated_at >= ?5)
           )
         ORDER BY CASE WHEN status = 'pending' THEN 0 ELSE 1 END ASC,
                  created_at ASC,
                  id ASC
         LIMIT ?6",
    )?;
    let mut rows: Vec<KdsOrderRow> = stmt
        .query_map(
            params![
                tenant_id,
                site_id,
                if has_station { 1 } else { 0 },
                station_val,
                cutoff,
                fetch_limit,
            ],
            parse_kds_order_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;
    drop(stmt);

    let has_more = (rows.len() as i64) > limit;
    if has_more {
        rows.truncate(limit as usize);
    }
    let items = project_kitchen_orders(&tx, tenant_id, site_id, &rows)?;
    tx.commit()?;
    Ok(KdsListResponse {
        items,
        has_more,
        ready_ttl_minutes: KDS_READY_TTL_MINUTES,
    })
}

fn load_kitchen_order_lines(
    tx: &Connection,
    order: &KdsOrderRow,
) -> Result<Vec<KdsOrderLineRow>, KdsError> {
    let max_plus_one = (KDS_MAX_LINES + 1) as i64;
    let mut stmt = tx.prepare(
        "SELECT id, tenant_id, order_id, source_sale_item_id, product_id, product_name,
                quantity, unit_label, notes, round_id, round_label, course_key, diner_label,
                modifiers, current_sale_id, current_table_id, current_table_label,
                status, version, ready_at, ready_by_user_id, updated_at
         FROM kds_order_lines
         WHERE tenant_id = ?1 AND order_id = ?2
         LIMIT ?3",
    )?;
    let lines: Vec<KdsOrderLineRow> = stmt
        .query_map(params![order.tenant_id, order.id, max_plus_one], |r| {
            Ok(KdsOrderLineRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                order_id: r.get(2)?,
                source_sale_item_id: r.get(3)?,
                product_id: r.get(4)?,
                product_name: r.get(5)?,
                quantity: r.get(6)?,
                unit_label: r.get(7)?,
                notes: r.get(8)?,
                round_id: r.get(9)?,
                round_label: r.get(10)?,
                course_key: r.get(11)?,
                diner_label: r.get(12)?,
                modifiers_raw: r.get(13)?,
                current_sale_id: r.get(14)?,
                current_table_id: r.get(15)?,
                current_table_label: r.get(16)?,
                status: r.get(17)?,
                version: r.get(18)?,
                ready_at: r.get(19)?,
                ready_by_user_id: r.get(20)?,
                updated_at: r.get(21)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if lines.is_empty() || lines.len() > KDS_MAX_LINES {
        return Err(snapshot_invalid(
            "Kitchen line projection is incomplete or exceeds its bound",
        ));
    }
    Ok(lines)
}

fn update_line_status(
    tx: &Transaction<'_>,
    actor_id: &str,
    line: &KdsOrderLineRow,
    target: &str,
) -> Result<KdsOrderLineRow, KdsError> {
    if line.status == "voided"
        || (target == "pending" && line.status != "ready")
        || (target == "preparing" && line.status != "pending")
    {
        return Err(KdsError::BadRequest {
            error_code: "KDS_LINE_STATE_INVALID",
            message: "Kitchen line cannot enter the requested state",
        });
    }
    let now = now_iso_utc();
    let ready_at = if target == "ready" {
        Some(now.clone())
    } else {
        None
    };
    let ready_by = if target == "ready" {
        Some(actor_id.to_string())
    } else {
        None
    };
    let next_ver = line.version + 1;
    let updated = tx.execute(
        "UPDATE kds_order_lines
         SET status = ?1, ready_at = ?2, ready_by_user_id = ?3,
             version = ?4, updated_at = ?5
         WHERE id = ?6 AND tenant_id = ?7 AND order_id = ?8 AND version = ?9",
        params![
            target,
            ready_at,
            ready_by,
            next_ver,
            now,
            line.id,
            line.tenant_id,
            line.order_id,
            line.version,
        ],
    )?;
    if updated != 1 {
        return Err(stale_version(
            "Kitchen line changed before the action committed",
        ));
    }
    let mut next = line.clone();
    next.status = target.to_string();
    next.ready_at = ready_at;
    next.ready_by_user_id = ready_by;
    next.version = next_ver;
    next.updated_at = now;
    Ok(next)
}

fn compute_kitchen_order_state(lines: &[KdsOrderLineRow], actor_id: &str) -> OrderStatusPatch {
    let live: Vec<&KdsOrderLineRow> = lines.iter().filter(|l| l.status != "voided").collect();
    if live.is_empty() {
        return OrderStatusPatch {
            status: "cancelled".to_string(),
            ready_at: None,
            ready_by_user_id: None,
        };
    }
    if live.iter().all(|l| l.status == "ready") {
        let latest = live
            .iter()
            .max_by(|a, b| {
                a.ready_at
                    .as_deref()
                    .unwrap_or("")
                    .cmp(b.ready_at.as_deref().unwrap_or(""))
            })
            .copied()
            .unwrap();
        return OrderStatusPatch {
            status: "ready".to_string(),
            ready_at: Some(latest.ready_at.clone().unwrap_or_else(now_iso_utc)),
            ready_by_user_id: Some(
                latest
                    .ready_by_user_id
                    .clone()
                    .unwrap_or_else(|| actor_id.to_string()),
            ),
        };
    }
    OrderStatusPatch {
        status: "pending".to_string(),
        ready_at: None,
        ready_by_user_id: None,
    }
}

fn audit_kds_transition(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    before: &KdsOrderRow,
    after: &KdsOrderRow,
    action_suffix: &str,
) -> Result<(), DbError> {
    let action = format!("kds.order.{action_suffix}");
    let before_val = json!({
        "status": before.status,
        "version": before.version,
        "readyAt": before.ready_at,
        "readyByUserId": before.ready_by_user_id,
    });
    let after_val = json!({
        "status": after.status,
        "version": after.version,
        "readyAt": after.ready_at,
        "readyByUserId": after.ready_by_user_id,
    });
    let meta_val = json!({ "siteId": before.site_id, "station": before.station });
    write_audit_log_in_tx(
        tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: &action,
            resource_type: "kds_order",
            resource_id: &before.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    Ok(())
}

fn prepare_order_for_write(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: Option<&str>,
    order_id: &str,
) -> Result<(String, KdsOrderRow), KdsError> {
    require_kds_active_in_tx(
        tx,
        tenant_id,
        "Kitchen display is not active for this tenant",
    )?;
    let resolved_site = require_kds_site(tx, tenant_id, site_id)?;
    let raw_order =
        read_kds_order(tx, tenant_id, &resolved_site, order_id)?.ok_or(KdsError::NotFound {
            error_code: "KDS_ORDER_NOT_FOUND",
            message: "KDS order not found",
        })?;
    let order = adopt_legacy_kitchen_order(tx, raw_order)?;
    let projected =
        project_kitchen_orders(tx, tenant_id, &resolved_site, std::slice::from_ref(&order))?;
    if projected.first().map(|p| p.integrity) != Some("valid") {
        return Err(snapshot_invalid("Kitchen preparation cannot be verified"));
    }
    Ok((resolved_site, order))
}

pub fn transition_kds_order_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    scope: &KdsActorScope<'_>,
    order_id: &str,
    target: &str,
    expected_version: i64,
) -> Result<KdsOrderResponse, KdsError> {
    let tenant_id = scope.tenant_id;
    let site_id = scope.site_id;
    let actor_id = scope.actor_id;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (resolved_site, order) = prepare_order_for_write(&tx, tenant_id, site_id, order_id)?;

    if order.version != expected_version {
        return Err(stale_version(
            "Kitchen work changed; refresh before applying the action",
        ));
    }
    if order.status == "cancelled" {
        return Err(KdsError::BadRequest {
            error_code: "KDS_LINE_STATE_INVALID",
            message: "Cancelled kitchen tickets cannot be prepared",
        });
    }
    let final_order = if target == "ready" && order.status == "ready" {
        order
    } else {
        if target == "pending" && order.status != "ready" {
            return Err(KdsError::BadRequest {
                error_code: "KDS_ORDER_NOT_READY",
                message: "Only ready cards can be recalled",
            });
        }
        let lines = load_kitchen_order_lines(&tx, &order)?;
        let mut next_lines = Vec::with_capacity(lines.len());
        for line in &lines {
            if line.status == "voided" || line.status == target {
                next_lines.push(line.clone());
            } else {
                next_lines.push(update_line_status(&tx, actor_id, line, target)?);
            }
        }
        let line_ids: Vec<&str> = next_lines
            .iter()
            .filter(|l| l.status != "voided")
            .map(|l| l.id.as_str())
            .collect();
        let kind = if target == "ready" {
            "ready"
        } else {
            "recalled"
        };
        let state_patch = compute_kitchen_order_state(&next_lines, actor_id);
        let facts = json!({ "lineIds": line_ids, "fromVersion": expected_version });
        let after =
            append_kitchen_event(&tx, &order, kind, Some(actor_id), &facts, Some(state_patch))?;
        audit_kds_transition(&tx, anchor, tenant_id, actor_id, &order, &after, kind)?;
        after
    };

    let projected = project_kitchen_orders(
        &tx,
        tenant_id,
        &resolved_site,
        std::slice::from_ref(&final_order),
    )?;
    tx.commit()?;
    Ok(projected.into_iter().next().expect("order projects"))
}

#[derive(Debug, Clone)]
pub struct TransitionKdsLineArgs<'a> {
    pub order_id: &'a str,
    pub line_id: &'a str,
    pub expected_version: i64,
    pub status: &'a str,
}

pub fn transition_kds_line_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    scope: &KdsActorScope<'_>,
    args: &TransitionKdsLineArgs<'_>,
) -> Result<KdsOrderResponse, KdsError> {
    let tenant_id = scope.tenant_id;
    let site_id = scope.site_id;
    let actor_id = scope.actor_id;
    let order_id = args.order_id;
    let line_id = args.line_id;
    let expected_version = args.expected_version;
    let status = args.status;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (resolved_site, order) = prepare_order_for_write(&tx, tenant_id, site_id, order_id)?;

    let lines = load_kitchen_order_lines(&tx, &order)?;
    let Some(target_line) = lines.iter().find(|l| l.id == line_id) else {
        return Err(KdsError::NotFound {
            error_code: "KDS_LINE_NOT_FOUND",
            message: "Kitchen line not found",
        });
    };
    if target_line.version != expected_version {
        return Err(stale_version(
            "Kitchen work changed; refresh before applying the action",
        ));
    }

    let final_order = if target_line.status == status {
        order
    } else {
        let updated_line = update_line_status(&tx, actor_id, target_line, status)?;
        let next_lines: Vec<KdsOrderLineRow> = lines
            .iter()
            .map(|l| {
                if l.id == target_line.id {
                    updated_line.clone()
                } else {
                    l.clone()
                }
            })
            .collect();
        let kind = if status == "pending" {
            "recalled"
        } else {
            status
        };
        let state_patch = compute_kitchen_order_state(&next_lines, actor_id);
        let facts = json!({ "lineIds": [target_line.id], "fromVersion": target_line.version });
        let after =
            append_kitchen_event(&tx, &order, kind, Some(actor_id), &facts, Some(state_patch))?;
        audit_kds_transition(&tx, anchor, tenant_id, actor_id, &order, &after, kind)?;
        after
    };

    let projected = project_kitchen_orders(
        &tx,
        tenant_id,
        &resolved_site,
        std::slice::from_ref(&final_order),
    )?;
    tx.commit()?;
    Ok(projected.into_iter().next().expect("order projects"))
}

pub fn resend_kds_order_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    scope: &KdsActorScope<'_>,
    order_id: &str,
    expected_version: i64,
) -> Result<KdsOrderResponse, KdsError> {
    let tenant_id = scope.tenant_id;
    let site_id = scope.site_id;
    let actor_id = scope.actor_id;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (resolved_site, order) = prepare_order_for_write(&tx, tenant_id, site_id, order_id)?;

    if order.version != expected_version {
        return Err(stale_version(
            "Kitchen work changed; refresh before applying the action",
        ));
    }
    let facts = json!({ "fromVersion": expected_version });
    let after = append_kitchen_event(&tx, &order, "resent", Some(actor_id), &facts, None)?;
    audit_kds_transition(&tx, anchor, tenant_id, actor_id, &order, &after, "resent")?;

    let projected = project_kitchen_orders(&tx, tenant_id, &resolved_site, &[after])?;
    tx.commit()?;
    Ok(projected.into_iter().next().expect("order projects"))
}

struct KitchenSaleScopeInfo {
    status: String,
    sale_number: String,
    table_id: Option<String>,
    table_label: Option<String>,
    notes: Option<String>,
}

fn load_kitchen_sale_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    sale_id: &str,
) -> Result<KitchenSaleScopeInfo, KdsError> {
    struct RawRow {
        status: String,
        sale_number: String,
        cash_session_id: Option<String>,
        session_site_id: Option<String>,
        table_id: Option<String>,
        table_name: Option<String>,
        suspended_label: Option<String>,
        notes: Option<String>,
    }
    let row: Option<RawRow> = tx
        .query_row(
            "SELECT s.status, s.sale_number, s.cash_session_id, cs.site_id,
                    s.table_id, t.name, s.suspended_label, s.notes
             FROM sales s
             LEFT JOIN cash_sessions cs
               ON cs.id = s.cash_session_id AND cs.tenant_id = ?1 AND cs.site_id = ?2
             LEFT JOIN restaurant_tables t
               ON t.id = s.table_id AND t.tenant_id = ?1 AND t.site_id = ?2
             WHERE s.id = ?3 AND s.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, site_id, sale_id],
            |r| {
                Ok(RawRow {
                    status: r.get(0)?,
                    sale_number: r.get(1)?,
                    cash_session_id: r.get(2)?,
                    session_site_id: r.get(3)?,
                    table_id: r.get(4)?,
                    table_name: r.get(5)?,
                    suspended_label: r.get(6)?,
                    notes: r.get(7)?,
                })
            },
        )
        .optional()?;
    let Some(sale) = row else {
        return Err(snapshot_invalid(
            "Sale scope cannot be verified for kitchen submission",
        ));
    };
    if (sale.cash_session_id.is_some() && sale.session_site_id.as_deref() != Some(site_id))
        || (sale.table_id.is_some() && sale.table_name.is_none())
        || (sale.cash_session_id.is_none() && sale.table_id.is_none())
    {
        return Err(snapshot_invalid(
            "Sale scope cannot be verified for kitchen submission",
        ));
    }
    let table_label = sale.table_name.or(sale.suspended_label);
    Ok(KitchenSaleScopeInfo {
        status: sale.status,
        sale_number: sale.sale_number,
        table_id: sale.table_id,
        table_label,
        notes: sale.notes,
    })
}

pub fn adopt_legacy_kitchen_sale_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    sale_id: &str,
) -> Result<(), KdsError> {
    let limit = (KDS_MAX_LINES + 1) as i64;
    let rows: Vec<KdsOrderRow> = {
        let mut stmt = tx.prepare(
            "SELECT id, tenant_id, site_id, sale_id, table_id, table_label, sale_number,
                    station, station_name, dispatch_key, snapshot_version, version,
                    items_json, notes, status, created_at, ready_at, ready_by_user_id, updated_at
             FROM kds_orders
             WHERE tenant_id = ?1 AND site_id = ?2 AND sale_id = ?3 AND snapshot_version = 1
             LIMIT ?4",
        )?;
        stmt.query_map(
            params![tenant_id, site_id, sale_id, limit],
            parse_kds_order_row,
        )?
        .collect::<Result<Vec<_>, _>>()?
    };
    if rows.len() > KDS_MAX_LINES {
        return Err(KdsError::Conflict {
            error_code: "KDS_ORDER_LIMIT_EXCEEDED",
            message: "Too many legacy kitchen tickets for one sale",
        });
    }
    for row in rows {
        adopt_legacy_kitchen_order(tx, row)?;
    }
    Ok(())
}

/// Relocates active kitchen lines owned by `sale_id` to match the sale's current
/// table and label inside an existing write transaction.
///
/// Mirrors `reconcileKitchenSaleInTransaction` (non-void relocation path) in
/// `packages/server/src/application/kds/sale-lifecycle.ts`.
pub fn reconcile_kitchen_sale_relocation_in_tx(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    sale_id: &str,
) -> Result<Vec<String>, KdsError> {
    adopt_legacy_kitchen_sale_in_tx(tx, tenant_id, site_id, sale_id)?;
    let limit = (KDS_MAX_LINES + 1) as i64;
    let source_ids: Vec<String> = {
        let mut stmt = tx.prepare(
            "SELECT si.id
             FROM sale_items si
             INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
             WHERE si.sale_id = ?2
             LIMIT ?3",
        )?;
        stmt.query_map(params![tenant_id, sale_id, limit], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };

    let affected: Vec<(String, String)> = if source_ids.is_empty() {
        let mut stmt = tx.prepare(
            "SELECT id, order_id
             FROM kds_order_lines
             WHERE tenant_id = ?1 AND current_sale_id = ?2
             LIMIT ?3",
        )?;
        stmt.query_map(params![tenant_id, sale_id, limit], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    } else {
        let placeholders = (0..source_ids.len())
            .map(|i| format!("?{}", i + 4))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT id, order_id
             FROM kds_order_lines
             WHERE tenant_id = ?1
               AND (current_sale_id = ?2 OR source_sale_item_id IN ({placeholders}))
             LIMIT ?3"
        );
        let mut p_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(source_ids.len() + 3);
        p_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        p_vals.push(rusqlite::types::Value::Text(sale_id.to_string()));
        p_vals.push(rusqlite::types::Value::Integer(limit));
        for sid in &source_ids {
            p_vals.push(rusqlite::types::Value::Text(sid.clone()));
        }
        let mut stmt = tx.prepare(&sql)?;
        stmt.query_map(rusqlite::params_from_iter(p_vals), |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    if affected.is_empty() {
        return Ok(Vec::new());
    }
    if source_ids.len() > KDS_MAX_LINES || affected.len() > KDS_MAX_LINES {
        return Err(KdsError::Conflict {
            error_code: "KDS_ORDER_LIMIT_EXCEEDED",
            message: "Kitchen sale reconciliation exceeds its bound",
        });
    }

    let sale = load_kitchen_sale_in_tx(tx, tenant_id, site_id, sale_id)?;
    let mut order_ids: Vec<String> = Vec::new();
    let mut ids_by_order: HashMap<String, HashSet<String>> = HashMap::new();
    for (line_id, order_id) in affected {
        if !ids_by_order.contains_key(&order_id) {
            order_ids.push(order_id.clone());
        }
        ids_by_order.entry(order_id).or_default().insert(line_id);
    }

    let mut changed_line_ids: Vec<String> = Vec::new();
    for order_id in order_ids {
        let Some(ids) = ids_by_order.get(&order_id) else {
            continue;
        };
        let order =
            read_kds_order(tx, tenant_id, site_id, &order_id)?.ok_or(KdsError::NotFound {
                error_code: "KDS_ORDER_NOT_FOUND",
                message: "KDS order not found",
            })?;
        let before = load_kitchen_order_lines(tx, &order)?;
        let mut changes: Vec<Value> = Vec::new();
        let mut next_lines: Vec<KdsOrderLineRow> = Vec::with_capacity(before.len());
        let now = now_iso_utc();
        for line in before {
            if !ids.contains(&line.id) || line.status == "voided" {
                next_lines.push(line);
                continue;
            }
            if line.current_sale_id == sale_id
                && line.current_table_id == sale.table_id
                && line.current_table_label == sale.table_label
            {
                next_lines.push(line);
                continue;
            }
            changes.push(json!({
                "id": line.id,
                "fromSaleId": line.current_sale_id,
                "fromTableId": line.current_table_id,
                "version": line.version,
            }));
            let next_ver = line.version + 1;
            let updated = tx.execute(
                "UPDATE kds_order_lines
                 SET current_sale_id = ?1, current_table_id = ?2, current_table_label = ?3,
                     version = ?4, updated_at = ?5
                 WHERE id = ?6 AND tenant_id = ?7 AND order_id = ?8 AND version = ?9",
                params![
                    sale_id,
                    sale.table_id,
                    sale.table_label,
                    next_ver,
                    now,
                    line.id,
                    line.tenant_id,
                    line.order_id,
                    line.version,
                ],
            )?;
            if updated != 1 {
                return Err(stale_version(
                    "Kitchen line changed before the action committed",
                ));
            }
            let mut moved = line;
            moved.current_sale_id = sale_id.to_string();
            moved.current_table_id = sale.table_id.clone();
            moved.current_table_label = sale.table_label.clone();
            moved.version = next_ver;
            moved.updated_at = now.clone();
            next_lines.push(moved);
        }

        if changes.is_empty() {
            continue;
        }
        let moved_ids: Vec<String> = changes
            .iter()
            .filter_map(|c| c.get("id").and_then(Value::as_str).map(String::from))
            .collect();
        let state_patch = compute_kitchen_order_state(&next_lines, actor_id);
        let facts = json!({
            "changes": changes,
            "saleId": sale_id,
            "tableId": sale.table_id,
            "reason": Value::Null,
        });
        let after = append_kitchen_event(
            tx,
            &order,
            "relocated",
            Some(actor_id),
            &facts,
            Some(state_patch),
        )?;
        changed_line_ids.extend(moved_ids.iter().cloned());
        let before_audit = json!({ "version": order.version, "status": order.status });
        let after_audit = json!({ "version": after.version, "status": after.status });
        let meta = json!({
            "lineIds": moved_ids,
            "saleId": sale_id,
            "reason": Value::Null,
        });
        write_audit_log_in_tx(
            tx,
            anchor,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "kds.order.relocated",
                resource_type: "kds_order",
                resource_id: &order_id,
                before: Some(&before_audit),
                after: Some(&after_audit),
                metadata: Some(&meta),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
    }

    Ok(changed_line_ids)
}

/// Voids active kitchen lines currently owned by `sale_id` (e.g. a cancelled
/// draft after regrouping), appending `voided` events, outbox rows, and audit
/// entries inside the caller's write transaction.
pub fn reconcile_kitchen_sale_void_in_tx(
    tx: &Transaction<'_>,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    sale_id: &str,
    void_reason: &str,
) -> Result<Vec<String>, KdsError> {
    adopt_legacy_kitchen_sale_in_tx(tx, tenant_id, site_id, sale_id)?;
    let limit = (KDS_MAX_LINES + 1) as i64;
    let affected: Vec<(String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, order_id
             FROM kds_order_lines
             WHERE tenant_id = ?1 AND current_sale_id = ?2
             LIMIT ?3",
        )?;
        stmt.query_map(params![tenant_id, sale_id, limit], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    if affected.is_empty() {
        return Ok(Vec::new());
    }
    if affected.len() > KDS_MAX_LINES {
        return Err(KdsError::Conflict {
            error_code: "KDS_ORDER_LIMIT_EXCEEDED",
            message: "Kitchen sale reconciliation exceeds its bound",
        });
    }
    let sale = load_kitchen_sale_in_tx(tx, tenant_id, site_id, sale_id)?;
    let mut order_ids: Vec<String> = Vec::new();
    let mut ids_by_order: HashMap<String, HashSet<String>> = HashMap::new();
    for (line_id, order_id) in affected {
        if !ids_by_order.contains_key(&order_id) {
            order_ids.push(order_id.clone());
        }
        ids_by_order.entry(order_id).or_default().insert(line_id);
    }

    let mut changed_line_ids: Vec<String> = Vec::new();
    for order_id in order_ids {
        let Some(ids) = ids_by_order.get(&order_id) else {
            continue;
        };
        let order =
            read_kds_order(tx, tenant_id, site_id, &order_id)?.ok_or(KdsError::NotFound {
                error_code: "KDS_ORDER_NOT_FOUND",
                message: "KDS order not found",
            })?;
        let before = load_kitchen_order_lines(tx, &order)?;
        let mut changes: Vec<Value> = Vec::new();
        let mut next_lines: Vec<KdsOrderLineRow> = Vec::with_capacity(before.len());
        let now = now_iso_utc();
        for line in before {
            if !ids.contains(&line.id) || line.status == "voided" {
                next_lines.push(line);
                continue;
            }
            changes.push(json!({
                "id": line.id,
                "fromSaleId": line.current_sale_id,
                "fromTableId": line.current_table_id,
                "version": line.version,
            }));
            let next_ver = line.version + 1;
            let updated = tx.execute(
                "UPDATE kds_order_lines
                 SET status = 'voided', voided_at = ?1, void_reason = ?2,
                     version = ?3, updated_at = ?1
                 WHERE id = ?4 AND tenant_id = ?5 AND order_id = ?6 AND version = ?7",
                params![
                    now,
                    void_reason,
                    next_ver,
                    line.id,
                    line.tenant_id,
                    line.order_id,
                    line.version,
                ],
            )?;
            if updated != 1 {
                return Err(stale_version(
                    "Kitchen line changed before the action committed",
                ));
            }
            let mut voided = line;
            voided.status = "voided".to_string();
            voided.version = next_ver;
            voided.updated_at = now.clone();
            next_lines.push(voided);
        }
        if changes.is_empty() {
            continue;
        }
        let voided_ids: Vec<String> = changes
            .iter()
            .filter_map(|c| c.get("id").and_then(Value::as_str).map(String::from))
            .collect();
        let state_patch = compute_kitchen_order_state(&next_lines, actor_id);
        let facts = json!({
            "changes": changes,
            "saleId": sale_id,
            "tableId": sale.table_id,
            "reason": void_reason,
        });
        let after = append_kitchen_event(
            tx,
            &order,
            "voided",
            Some(actor_id),
            &facts,
            Some(state_patch),
        )?;
        changed_line_ids.extend(voided_ids.iter().cloned());
        let before_audit = json!({ "version": order.version, "status": order.status });
        let after_audit = json!({ "version": after.version, "status": after.status });
        let meta = json!({
            "lineIds": voided_ids,
            "saleId": sale_id,
            "reason": void_reason,
        });
        write_audit_log_in_tx(
            tx,
            anchor,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "kds.order.voided",
                resource_type: "kds_order",
                resource_id: &order_id,
                before: Some(&before_audit),
                after: Some(&after_audit),
                metadata: Some(&meta),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;

        let voided_lines: Vec<KdsOrderLineRow> = next_lines
            .iter()
            .filter(|line| voided_ids.iter().any(|vid| vid == &line.id))
            .cloned()
            .collect();
        let all_order_voided =
            !next_lines.is_empty() && next_lines.iter().all(|l| l.status == "voided");
        settle_comanda_and_enqueue_void_ticket_in_tx(
            tx,
            tenant_id,
            site_id,
            actor_id,
            sale_id,
            &sale.sale_number,
            sale.table_label.as_deref(),
            &order,
            void_reason,
            &voided_lines,
            all_order_voided,
            &now,
        )?;
    }

    Ok(changed_line_ids)
}

fn comanda_may_have_printed(status: &str, payload_raw: &str, last_error_raw: Option<&str>) -> bool {
    if matches!(status, "submitting" | "printed") {
        return true;
    }
    if let Ok(payload) = serde_json::from_str::<Value>(payload_raw)
        && payload.get("mayHavePrinted").and_then(Value::as_bool) == Some(true)
    {
        return true;
    }
    let Some(err_str) = last_error_raw else {
        return false;
    };
    let Ok(err_val) = serde_json::from_str::<Value>(err_str) else {
        return true;
    };
    if err_val.is_null() {
        return false;
    }
    !matches!(
        err_val.get("errorCode").and_then(Value::as_str),
        Some("DEVICE_OFFLINE" | "DEVICE_TIMEOUT" | "INVALID_CONFIG" | "DRIVER_NOT_IMPLEMENTED")
    )
}

#[allow(clippy::too_many_arguments)]
fn build_kitchen_void_document(
    station_name: &str,
    table_label: Option<&str>,
    sale_number: &str,
    actor_name: Option<&str>,
    reason: &str,
    timestamp_iso: &str,
    timezone: Option<&str>,
    voided_lines: &[KdsOrderLineRow],
) -> ReceiptDocument {
    let table = table_label
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Para llevar");
    let time = format_kitchen_time(timestamp_iso, timezone);
    let reason_label = if reason == "discard" {
        "Cuenta descartada"
    } else {
        "Venta anulada"
    };
    let mut lines = vec![
        comanda_line("*** ANULACION ***", Some("center"), true, true),
        comanda_line("NO PREPARAR", Some("center"), true, false),
        comanda_line(station_name.to_uppercase(), Some("center"), true, false),
        comanda_line("--------------------------------", None, false, false),
        comanda_line(format!("Mesa: {table}"), None, true, false),
        comanda_line(
            format!("Cuenta: {sale_number}   Hora: {time}"),
            None,
            false,
            false,
        ),
        comanda_line(format!("Motivo: {reason_label}"), None, false, false),
    ];
    if let Some(actor) = actor_name.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(comanda_line(
            format!("Responsable: {actor}"),
            None,
            false,
            false,
        ));
    }
    lines.push(comanda_line(
        "--------------------------------",
        None,
        false,
        false,
    ));
    for item in voided_lines {
        let diner_suffix = item
            .diner_label
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|d| format!(" ({d})"))
            .unwrap_or_default();
        lines.push(comanda_line(
            format!(
                "ANULAR {} x {}{diner_suffix}",
                item.quantity, item.product_name
            ),
            None,
            true,
            false,
        ));
    }
    lines.push(comanda_line("", None, false, false));
    ReceiptDocument {
        lines,
        cut: Some(true),
        kick_drawer: Some(false),
    }
}

/// Looks only at the lines just voided. Before a sale void or discard uses it, it needs
/// `readDishDemand`: a split dish may still be wanted by another check.
#[allow(clippy::too_many_arguments)]
fn settle_comanda_and_enqueue_void_ticket_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    sale_id: &str,
    sale_number: &str,
    table_label: Option<&str>,
    order: &KdsOrderRow,
    reason: &str,
    voided_lines: &[KdsOrderLineRow],
    all_order_voided: bool,
    now: &str,
) -> Result<(), DbError> {
    if voided_lines.is_empty() {
        return Ok(());
    }
    let comanda_keys: Vec<String> = (1..=MAX_TICKET_COPIES)
        .map(|c| format!("kds-comanda:{}:c{c}", order.id))
        .collect();
    let keys_json = serde_json::to_string(&comanda_keys).unwrap_or_else(|_| "[]".into());
    struct ComandaJobRow {
        status: String,
        payload: String,
        payload_version: i64,
        last_error: Option<String>,
    }
    let jobs: Vec<ComandaJobRow> = {
        let mut stmt = tx.prepare(
            "SELECT status, payload, payload_version, last_error
             FROM hardware_outbox
             WHERE tenant_id = ?1
               AND kind = 'print-kitchen-ticket'
               AND idempotency_key IN (SELECT value FROM json_each(?2))",
        )?;
        stmt.query_map(params![tenant_id, keys_json], |r| {
            Ok(ComandaJobRow {
                status: r.get(0)?,
                payload: r.get(1)?,
                payload_version: r.get(2)?,
                last_error: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    if all_order_voided {
        tx.execute(
            "UPDATE hardware_outbox
             SET status = 'cancelled', next_retry_at = NULL, updated_at = ?1
             WHERE tenant_id = ?2
               AND kind = 'print-kitchen-ticket'
               AND idempotency_key IN (SELECT value FROM json_each(?3))
               AND status IN ('queued', 'retrying', 'failed', 'dead_letter')",
            params![now, tenant_id, keys_json],
        )?;
    }

    let may_be_on_paper = jobs.is_empty()
        || jobs.iter().any(|job| {
            job.payload_version < PAPER_MARK_VERSION
                || comanda_may_have_printed(&job.status, &job.payload, job.last_error.as_deref())
        });
    if !may_be_on_paper {
        return Ok(());
    }

    let station_cfg_raw: Option<String> = tx
        .query_row(
            "SELECT printer_config_json
             FROM kds_stations
             WHERE tenant_id = ?1 AND site_id = ?2 AND code = ?3
             LIMIT 1",
            params![tenant_id, site_id, order.station],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let Some(printer_cfg) = station_cfg_raw
        .as_deref()
        .and_then(|raw| serde_json::from_str::<KdsStationPrinterConfig>(raw).ok())
        .filter(|cfg| matches!(cfg.mode.as_str(), "site_printer" | "tcp"))
    else {
        return Ok(());
    };

    let actor_name: Option<String> = tx
        .query_row(
            "SELECT name FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![actor_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let tz = resolve_tenant_timezone_in_tx(tx, tenant_id)?;
    let station_name = order.station_name.as_deref().unwrap_or(&order.station);
    let document = build_kitchen_void_document(
        station_name,
        table_label,
        sale_number,
        actor_name.as_deref(),
        reason,
        now,
        tz.as_deref(),
        voided_lines,
    );

    let site_peripheral: Option<(String, Option<String>, Option<String>)> =
        if printer_cfg.mode == "site_printer" {
            tx.query_row(
                "SELECT id, config_json FROM site_peripherals
                 WHERE tenant_id = ?1 AND site_id = ?2 AND kind = 'printer' AND is_active = 1
                 LIMIT 1",
                params![tenant_id, site_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?
            .map(|(id, cfg_raw)| {
                let cfg = cfg_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or(Value::Null);
                let pw = match cfg.get("paperWidth").and_then(Value::as_str) {
                    Some("58mm") => Some("58mm".to_string()),
                    Some("80mm") => Some("80mm".to_string()),
                    _ => None,
                };
                let cs = cfg
                    .get("characterSet")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                (id, pw, cs)
            })
        } else {
            None
        };

    let paper_width = site_peripheral
        .as_ref()
        .and_then(|(_, pw, _)| pw.as_deref())
        .or(printer_cfg.paper_width.as_deref())
        .unwrap_or("80mm");
    let character_set = site_peripheral
        .as_ref()
        .and_then(|(_, _, cs)| cs.as_deref())
        .or(printer_cfg.character_set.as_deref())
        .unwrap_or("cp858");
    let copies = printer_cfg.copies.unwrap_or(1).clamp(1, MAX_TICKET_COPIES);
    let bytes = build_escpos_bytes(&document, paper_width, character_set);
    let peripheral_id = site_peripheral.as_ref().map(|(id, _, _)| id.as_str());

    let payload = json!({
        "kind": "print-kitchen-ticket",
        "document": document,
        "escposBytes": bytes,
        "saleId": sale_id,
        "siteId": site_id,
        "stationCode": order.station,
        "stationName": station_name,
        "orderId": order.id,
        "ticketKind": "void",
        "stationPrinterConfig": printer_cfg,
        "ticketFormat": {
            "paperWidth": paper_width,
            "characterSet": character_set,
        },
    });
    let payload_str = serde_json::to_string(&payload).expect("void comanda payload serializes");

    for copy in 1..=copies {
        let idempotency_key = format!("kds-void:{}:sale-{sale_id}:c{copy}", order.id);
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM hardware_outbox
                 WHERE tenant_id = ?1 AND kind = 'print-kitchen-ticket' AND idempotency_key = ?2
                 LIMIT 1",
                params![tenant_id, idempotency_key],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_some() {
            continue;
        }
        tx.execute(
            "INSERT INTO hardware_outbox (
                id, tenant_id, status, kind, peripheral_id, payload, payload_version,
                attempts, priority, idempotency_key, created_at, updated_at
             ) VALUES (?1, ?2, 'queued', 'print-kitchen-ticket', ?3, ?4, ?5, 0, 10, ?6, ?7, ?7)",
            params![
                nanoid_21(),
                tenant_id,
                peripheral_id,
                payload_str,
                PAPER_MARK_VERSION,
                idempotency_key,
                now,
            ],
        )?;
    }

    Ok(())
}

fn ensure_main_kitchen_station_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
) -> Result<KdsStationRow, KdsError> {
    let existing = read_station_by_code(tx, tenant_id, site_id, "main")?;
    let station = match existing {
        Some(s) => s,
        None => {
            let now = now_iso_utc();
            let id = format!("kds-main:{site_id}");
            tx.execute(
                "INSERT INTO kds_stations (
                    id, tenant_id, site_id, code, name, is_active, position,
                    printer_config_json, version, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, 'main', 'main', 1, 0, NULL, 1, ?4, ?4)",
                params![id, tenant_id, site_id, now],
            )?;
            read_station_by_code(tx, tenant_id, site_id, "main")?.ok_or_else(invalid_config)?
        }
    };
    if !station.is_active {
        return Err(KdsError::Conflict {
            error_code: "KDS_CONFIGURATION_INVALID",
            message: "The main kitchen station is unavailable",
        });
    }
    Ok(station)
}

const MAX_TICKET_COPIES: i64 = 3;
const PAPER_MARK_VERSION: i64 = 2;

fn format_kitchen_time(iso: &str, timezone: Option<&str>) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(iso) else {
        return iso.get(11..16).unwrap_or(iso).to_string();
    };
    let utc = parsed.with_timezone(&Utc);
    if let Some(tz_str) = timezone
        && let Ok(tz) = tz_str.parse::<Tz>()
    {
        return utc.with_timezone(&tz).format("%H:%M").to_string();
    }
    utc.format("%H:%M").to_string()
}

fn resolve_tenant_timezone_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
) -> Result<Option<String>, DbError> {
    let raw: Option<String> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let tz = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| {
            v.get("timezone")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(ToString::to_string)
        })
        .filter(|s| !s.is_empty());
    Ok(tz)
}

fn format_comanda_modifier(modifier: &KdsModifierSnapshot) -> String {
    let qty = if modifier.quantity > 1.0 {
        format!("{}x ", modifier.quantity)
    } else {
        String::new()
    };
    match modifier.kind.as_deref() {
        Some("without") => format!("  - SIN {}", modifier.name.to_uppercase()),
        Some("extra") => format!("  + {qty}{}", modifier.name),
        _ => format!("  * {qty}{}", modifier.name),
    }
}

fn comanda_line(
    text: impl Into<String>,
    align: Option<&str>,
    bold: bool,
    dbl: bool,
) -> ReceiptLine {
    ReceiptLine {
        text: text.into(),
        align: align.map(ToString::to_string),
        bold: bold.then_some(true),
        double_height: dbl.then_some(true),
        qr_data: None,
    }
}

#[allow(clippy::too_many_arguments)]
fn build_kitchen_comanda_document(
    station_name: &str,
    table_label: Option<&str>,
    sale_number: &str,
    round_label: Option<&str>,
    waiter_name: Option<&str>,
    timestamp_iso: &str,
    timezone: Option<&str>,
    snapshots: &[KitchenItemSnapshot],
    order_notes: Option<&str>,
) -> ReceiptDocument {
    const COURSE_ORDER: [(&str, &str); 5] = [
        ("starter", "ENTRADAS"),
        ("main", "FUERTES"),
        ("dessert", "POSTRES"),
        ("drink", "BEBIDAS"),
        ("other", "OTROS"),
    ];

    let mut lines: Vec<ReceiptLine> = vec![
        comanda_line(station_name.to_uppercase(), Some("center"), true, true),
        comanda_line("COMANDA DE COCINA", Some("center"), true, false),
        comanda_line("--------------------------------", None, false, false),
        comanda_line(
            format!(
                "Mesa: {}",
                table_label
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Para llevar")
            ),
            None,
            true,
            true,
        ),
        comanda_line(
            format!(
                "Cuenta: {sale_number}   Hora: {}",
                format_kitchen_time(timestamp_iso, timezone)
            ),
            None,
            false,
            false,
        ),
    ];
    if let Some(rl) = round_label.filter(|s| !s.is_empty()) {
        lines.push(comanda_line(format!("Ronda: {rl}"), None, true, false));
    }
    if let Some(wn) = waiter_name.filter(|s| !s.is_empty()) {
        lines.push(comanda_line(format!("Mesero: {wn}"), None, false, false));
    }
    lines.push(comanda_line(
        "--------------------------------",
        None,
        false,
        false,
    ));

    let mut grouped: HashMap<&str, Vec<&KitchenItemSnapshot>> = HashMap::new();
    for item in snapshots {
        let key = match item.course_key.as_deref() {
            Some("starter") => "starter",
            Some("main") => "main",
            Some("dessert") => "dessert",
            Some("drink") => "drink",
            _ => "other",
        };
        grouped.entry(key).or_default().push(item);
    }

    let active_course_count = COURSE_ORDER
        .iter()
        .filter(|(k, _)| grouped.contains_key(k))
        .count();
    for (course_key, label) in COURSE_ORDER {
        let Some(course_lines) = grouped.get(course_key) else {
            continue;
        };
        if active_course_count > 1 || course_key != "other" {
            lines.push(comanda_line(format!("[ {label} ]"), None, true, false));
        }
        for item in course_lines {
            let unit_suffix = item
                .unit_label
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|u| format!(" {u}"))
                .unwrap_or_default();
            let diner_suffix = item
                .diner_label
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|d| format!(" ({d})"))
                .unwrap_or_default();
            lines.push(comanda_line(
                format!(
                    "{}{unit_suffix} x {}{diner_suffix}",
                    item.quantity, item.product_name
                ),
                None,
                true,
                false,
            ));
            for m in &item.modifiers {
                lines.push(comanda_line(format_comanda_modifier(m), None, false, false));
            }
            if let Some(note) = item
                .notes
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                lines.push(comanda_line(format!("  Nota: {note}"), None, false, false));
            }
        }
        lines.push(comanda_line("", None, false, false));
    }

    if let Some(note) = order_notes.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(comanda_line(
            "--------------------------------",
            None,
            false,
            false,
        ));
        lines.push(comanda_line(
            format!("Nota general: {note}"),
            None,
            true,
            false,
        ));
    }
    lines.push(comanda_line("", None, false, false));

    ReceiptDocument {
        lines,
        cut: Some(true),
        kick_drawer: Some(false),
    }
}

/// Mirrors `enqueueStationComandaInTransaction` in `services/kds/comanda-printer.ts`.
#[allow(clippy::too_many_arguments)]
fn enqueue_station_comanda_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    sale_id: &str,
    sale_number: &str,
    table_label: Option<&str>,
    order_id: &str,
    station: &KdsStationRow,
    round_label: Option<&str>,
    order_notes: Option<&str>,
    snapshots: &[KitchenItemSnapshot],
    now: &str,
) -> Result<(), DbError> {
    let Some(ref printer_cfg) = station.printer_config else {
        return Ok(());
    };
    if !matches!(printer_cfg.mode.as_str(), "site_printer" | "tcp") || snapshots.is_empty() {
        return Ok(());
    }

    let waiter_name: Option<String> = tx
        .query_row(
            "SELECT name FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![actor_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let tz = resolve_tenant_timezone_in_tx(tx, tenant_id)?;
    let document = build_kitchen_comanda_document(
        &station.name,
        table_label,
        sale_number,
        round_label,
        waiter_name.as_deref(),
        now,
        tz.as_deref(),
        snapshots,
        order_notes,
    );

    let site_peripheral: Option<(String, Option<String>, Option<String>)> =
        if printer_cfg.mode == "site_printer" {
            tx.query_row(
                "SELECT id, config_json FROM site_peripherals
                 WHERE tenant_id = ?1 AND site_id = ?2 AND kind = 'printer' AND is_active = 1
                 LIMIT 1",
                params![tenant_id, site_id],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?)),
            )
            .optional()?
            .map(|(id, cfg_raw)| {
                let cfg = cfg_raw
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or(Value::Null);
                let pw = match cfg.get("paperWidth").and_then(Value::as_str) {
                    Some("58mm") => Some("58mm".to_string()),
                    Some("80mm") => Some("80mm".to_string()),
                    _ => None,
                };
                let cs = cfg
                    .get("characterSet")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                (id, pw, cs)
            })
        } else {
            None
        };

    let paper_width = site_peripheral
        .as_ref()
        .and_then(|(_, pw, _)| pw.as_deref())
        .or(printer_cfg.paper_width.as_deref())
        .unwrap_or("80mm");
    let character_set = site_peripheral
        .as_ref()
        .and_then(|(_, _, cs)| cs.as_deref())
        .or(printer_cfg.character_set.as_deref())
        .unwrap_or("cp858");
    let copies = printer_cfg.copies.unwrap_or(1).clamp(1, MAX_TICKET_COPIES);
    let bytes = build_escpos_bytes(&document, paper_width, character_set);
    let peripheral_id = site_peripheral.as_ref().map(|(id, _, _)| id.as_str());

    let payload = json!({
        "kind": "print-kitchen-ticket",
        "document": document,
        "escposBytes": bytes,
        "saleId": sale_id,
        "siteId": site_id,
        "stationCode": station.code,
        "stationName": station.name,
        "orderId": order_id,
        "ticketKind": "order",
        "stationPrinterConfig": printer_cfg,
        "ticketFormat": {
            "paperWidth": paper_width,
            "characterSet": character_set,
        },
    });
    let payload_str = serde_json::to_string(&payload).expect("comanda payload serializes");

    for copy in 1..=copies {
        let idempotency_key = format!("kds-comanda:{order_id}:c{copy}");
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM hardware_outbox
                 WHERE tenant_id = ?1 AND kind = 'print-kitchen-ticket' AND idempotency_key = ?2
                 LIMIT 1",
                params![tenant_id, idempotency_key],
                |r| r.get(0),
            )
            .optional()?;
        if existing.is_some() {
            continue;
        }
        tx.execute(
            "INSERT INTO hardware_outbox (
                id, tenant_id, status, kind, peripheral_id, payload, payload_version,
                attempts, priority, idempotency_key, created_at, updated_at
             ) VALUES (?1, ?2, 'queued', 'print-kitchen-ticket', ?3, ?4, ?5, 0, 5, ?6, ?7, ?7)",
            params![
                nanoid_21(),
                tenant_id,
                peripheral_id,
                payload_str,
                PAPER_MARK_VERSION,
                idempotency_key,
                now,
            ],
        )?;
    }

    Ok(())
}

/// Submits any not-yet-dispatched lines of `sale_id` to KDS stations inside the
/// caller's IMMEDIATE write transaction.
///
/// Mirrors `submitKitchenSaleInTransaction` in `packages/server/src/application/kds/submit.ts`.
pub fn submit_kitchen_sale_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    sale_id: &str,
) -> Result<Vec<String>, KdsError> {
    if !is_module_active_for_tenant(tx, tenant_id, "kds")? {
        return Ok(Vec::new());
    }
    require_kds_site(tx, tenant_id, Some(site_id))?;
    let sale = load_kitchen_sale_in_tx(tx, tenant_id, site_id, sale_id)?;
    if sale.status != "draft" && sale.status != "completed" {
        return Ok(Vec::new());
    }
    adopt_legacy_kitchen_sale_in_tx(tx, tenant_id, site_id, sale_id)?;

    struct LoadLine {
        sale_item_id: String,
        product_id: String,
        frozen_name: Option<String>,
        catalog_name: String,
        category_id: Option<String>,
        quantity: f64,
        notes: Option<String>,
        unit_label: Option<String>,
        check_line_id: Option<String>,
        round_id: Option<String>,
        round_label: Option<String>,
        round_sequence: Option<i64>,
        course_key: Option<String>,
        diner_label: Option<String>,
        diner_seat_number: Option<i64>,
    }
    let limit = (KDS_MAX_LINES + 1) as i64;
    let rows: Vec<LoadLine> = {
        let mut stmt = tx.prepare(
            "SELECT si.id, si.product_id, si.product_name_snapshot, p.name, p.category_id,
                    si.quantity, si.notes, u.abbreviation,
                    cl.id, cl.round_id, rr.label, rr.sequence,
                    rc.course_key, rd.label, rd.seat_number
             FROM sale_items si
             INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
             INNER JOIN products p ON p.id = si.product_id AND p.tenant_id = ?1
             LEFT JOIN units u ON u.id = si.unit_id AND u.tenant_id = ?1
             LEFT JOIN restaurant_check_lines cl
               ON cl.sale_item_id = si.id AND cl.tenant_id = ?1
             LEFT JOIN restaurant_rounds rr
               ON rr.id = cl.round_id AND rr.tenant_id = ?1
             LEFT JOIN restaurant_courses rc
               ON rc.id = cl.course_id AND rc.tenant_id = ?1
             LEFT JOIN restaurant_diners rd
               ON rd.id = cl.diner_id AND rd.tenant_id = ?1
             WHERE si.sale_id = ?2
             LIMIT ?3",
        )?;
        stmt.query_map(params![tenant_id, sale_id, limit], |r| {
            Ok(LoadLine {
                sale_item_id: r.get(0)?,
                product_id: r.get(1)?,
                frozen_name: r.get(2)?,
                catalog_name: r.get(3)?,
                category_id: r.get(4)?,
                quantity: r.get(5)?,
                notes: r.get(6)?,
                unit_label: r.get(7)?,
                check_line_id: r.get(8)?,
                round_id: r.get(9)?,
                round_label: r.get(10)?,
                round_sequence: r.get(11)?,
                course_key: r.get(12)?,
                diner_label: r.get(13)?,
                diner_seat_number: r.get(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    if rows.len() > KDS_MAX_LINES {
        return Err(KdsError::BadRequest {
            error_code: "KDS_ORDER_LIMIT_EXCEEDED",
            message: "Kitchen submission exceeds its line bound",
        });
    }
    let expected: i64 = tx.query_row(
        "SELECT COUNT(*) FROM sale_items si
         INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
         WHERE si.sale_id = ?2",
        params![tenant_id, sale_id],
        |r| r.get(0),
    )?;
    let distinct_items: HashSet<&str> = rows.iter().map(|r| r.sale_item_id.as_str()).collect();
    if expected != (rows.len() as i64) || distinct_items.len() != rows.len() {
        return Err(snapshot_invalid("Kitchen catalog projection is incomplete"));
    }

    let ph_si = (0..rows.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut si_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(rows.len() + 1);
    si_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    for r in &rows {
        si_vals.push(rusqlite::types::Value::Text(r.sale_item_id.clone()));
    }
    let decided: Vec<(String, String)> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT source_sale_item_id, site_id
             FROM kds_line_dispatches
             WHERE tenant_id = ?1 AND source_sale_item_id IN ({ph_si})"
        ))?;
        stmt.query_map(rusqlite::params_from_iter(si_vals), |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    if decided.iter().any(|(_, ds)| ds != site_id) {
        return Err(snapshot_invalid(
            "Kitchen dispatch belongs to a different site",
        ));
    }
    let decided_ids: HashSet<&str> = decided.iter().map(|(id, _)| id.as_str()).collect();
    let pending: Vec<&LoadLine> = rows
        .iter()
        .filter(|r| !decided_ids.contains(r.sale_item_id.as_str()))
        .collect();
    if pending.is_empty() {
        return Ok(Vec::new());
    }

    // Resolve routing rules for products & categories.
    let product_ids: Vec<String> = pending
        .iter()
        .map(|r| r.product_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let category_ids: Vec<String> = pending
        .iter()
        .filter_map(|r| r.category_id.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut rule_by_target: HashMap<(String, String), (String, Option<String>)> = HashMap::new();
    {
        let mut stmt = tx.prepare(
            "SELECT target_kind, target_id, route, station_id
             FROM kds_routing_rules
             WHERE tenant_id = ?1 AND site_id = ?2",
        )?;
        let prod_set: HashSet<&str> = product_ids.iter().map(String::as_str).collect();
        let cat_set: HashSet<&str> = category_ids.iter().map(String::as_str).collect();
        let rule_rows = stmt.query_map(params![tenant_id, site_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for rr in rule_rows {
            let (kind, tid, route, sid) = rr?;
            if (kind == "product" && prod_set.contains(tid.as_str()))
                || (kind == "category" && cat_set.contains(tid.as_str()))
            {
                rule_by_target.insert((kind, tid), (route, sid));
            }
        }
    }
    let active_stations: HashMap<String, KdsStationRow> = {
        let mut stmt = tx.prepare(
            "SELECT id, tenant_id, site_id, code, name, is_active, position,
                    printer_config_json, version, created_at, updated_at
             FROM kds_stations
             WHERE tenant_id = ?1 AND site_id = ?2 AND is_active = 1",
        )?;
        stmt.query_map(params![tenant_id, site_id], parse_station_row)?
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .map(|s| (s.id.clone(), s))
            .collect()
    };

    let mut fallback_station: Option<KdsStationRow> = None;
    let mut routes: HashMap<&str, Option<KdsStationRow>> = HashMap::new();
    for r in &pending {
        if routes.contains_key(r.product_id.as_str()) {
            continue;
        }
        let rule = rule_by_target
            .get(&("product".to_string(), r.product_id.clone()))
            .or_else(|| {
                r.category_id
                    .as_ref()
                    .and_then(|cid| rule_by_target.get(&("category".to_string(), cid.clone())))
            });
        match rule {
            None => {
                if fallback_station.is_none() {
                    fallback_station =
                        Some(ensure_main_kitchen_station_in_tx(tx, tenant_id, site_id)?);
                }
                routes.insert(r.product_id.as_str(), fallback_station.clone());
            }
            Some((route, _)) if route == "exclude" => {
                routes.insert(r.product_id.as_str(), None);
            }
            Some((_, Some(sid))) => {
                let st = active_stations
                    .get(sid)
                    .cloned()
                    .ok_or(KdsError::Conflict {
                        error_code: "KDS_CONFIGURATION_INVALID",
                        message: "Kitchen routing points to an unavailable station",
                    })?;
                routes.insert(r.product_id.as_str(), Some(st));
            }
            Some((_, None)) => {
                return Err(KdsError::Conflict {
                    error_code: "KDS_CONFIGURATION_INVALID",
                    message: "Kitchen routing points to an unavailable station",
                });
            }
        }
    }

    // Load modifiers for pending check lines.
    let check_line_ids: Vec<String> = pending
        .iter()
        .filter_map(|r| r.check_line_id.clone())
        .collect();
    let mut mods_by_line: HashMap<String, Vec<KdsModifierSnapshot>> = HashMap::new();
    if !check_line_ids.is_empty() {
        let ph_cl = (0..check_line_ids.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mod_limit = (KDS_MAX_LINES * 20 + 1) as i64;
        let mut cl_vals: Vec<rusqlite::types::Value> = Vec::with_capacity(check_line_ids.len() + 1);
        cl_vals.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        for id in &check_line_ids {
            cl_vals.push(rusqlite::types::Value::Text(id.clone()));
        }
        let mut stmt = tx.prepare(&format!(
            "SELECT check_line_id, name, quantity, group_kind
             FROM restaurant_line_modifiers
             WHERE tenant_id = ?1 AND check_line_id IN ({ph_cl})
             ORDER BY position ASC
             LIMIT {mod_limit}"
        ))?;
        let mut count = 0usize;
        let mod_rows = stmt.query_map(rusqlite::params_from_iter(cl_vals), |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for mr in mod_rows {
            count += 1;
            if count > KDS_MAX_LINES * 20 {
                return Err(KdsError::Conflict {
                    error_code: "KDS_ORDER_LIMIT_EXCEEDED",
                    message: "Kitchen modifier projection exceeds its bound",
                });
            }
            let (clid, name, quantity, kind) = mr?;
            mods_by_line
                .entry(clid)
                .or_default()
                .push(KdsModifierSnapshot {
                    name,
                    quantity,
                    kind,
                });
        }
    }

    let mut group_order: Vec<String> = Vec::new();
    let mut groups: HashMap<String, (KdsStationRow, Vec<&LoadLine>)> = HashMap::new();
    for r in pending {
        let station_opt = routes
            .get(r.product_id.as_str())
            .ok_or(KdsError::Conflict {
                error_code: "KDS_CONFIGURATION_INVALID",
                message: "Kitchen route was not resolved",
            })?;
        let Some(station) = station_opt else {
            tx.execute(
                "INSERT INTO kds_line_dispatches (
                    id, tenant_id, site_id, source_sale_item_id, route, created_at
                 ) VALUES (?1, ?2, ?3, ?4, 'exclude', ?5)",
                params![
                    nanoid_21(),
                    tenant_id,
                    site_id,
                    r.sale_item_id,
                    now_iso_utc()
                ],
            )?;
            continue;
        };
        let key = format!(
            "{}:{}",
            station.id,
            r.round_id.as_deref().unwrap_or("unstructured")
        );
        if !groups.contains_key(&key) {
            group_order.push(key.clone());
            groups.insert(key.clone(), (station.clone(), Vec::new()));
        }
        groups.get_mut(&key).unwrap().1.push(r);
    }

    let mut created_order_ids: Vec<String> = Vec::new();
    for key in group_order {
        let (station, group_rows) = &groups[&key];
        let now = now_iso_utc();
        let order_id = nanoid_21();
        let snapshots: Vec<KitchenItemSnapshot> = group_rows
            .iter()
            .map(|r| {
                let round_label = r.round_label.clone().or_else(|| {
                    r.round_sequence
                        .filter(|&seq| seq > 1)
                        .map(|seq| seq.to_string())
                });
                let diner_label = r
                    .diner_label
                    .clone()
                    .or_else(|| r.diner_seat_number.map(|s| format!("C{s}")));
                let modifiers = r
                    .check_line_id
                    .as_deref()
                    .and_then(|cid| mods_by_line.get(cid))
                    .cloned()
                    .unwrap_or_default();
                KitchenItemSnapshot {
                    sale_item_id: r.sale_item_id.clone(),
                    product_id: r.product_id.clone(),
                    product_name: r
                        .frozen_name
                        .clone()
                        .unwrap_or_else(|| r.catalog_name.clone()),
                    quantity: r.quantity,
                    unit_label: r.unit_label.clone(),
                    notes: r.notes.clone(),
                    round_id: r.round_id.clone(),
                    round_label,
                    course_key: r.course_key.clone(),
                    diner_label,
                    modifiers,
                }
            })
            .collect();
        validate_kitchen_snapshots(&snapshots)?;
        let items_json =
            serde_json::to_string(&snapshots).expect("KitchenItemSnapshot vec serializes");
        let dispatch_key = nanoid_21();
        tx.execute(
            "INSERT INTO kds_orders (
                id, tenant_id, site_id, sale_id, sale_number, table_id, table_label,
                station, station_name, dispatch_key, snapshot_version, version,
                items_json, notes, status, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, ?10, 2, 1,
                ?11, ?12, 'pending', ?13, ?13
             )",
            params![
                order_id,
                tenant_id,
                site_id,
                sale_id,
                sale.sale_number,
                sale.table_id,
                sale.table_label,
                station.code,
                station.name,
                dispatch_key,
                items_json,
                sale.notes,
                now,
            ],
        )?;
        for snap in &snapshots {
            let line_id = nanoid_21();
            let mods_json =
                serde_json::to_string(&snap.modifiers).expect("KdsModifierSnapshot vec serializes");
            tx.execute(
                "INSERT INTO kds_order_lines (
                    id, tenant_id, order_id, source_sale_item_id, product_id, product_name,
                    quantity, unit_label, notes, round_id, round_label, course_key, diner_label,
                    modifiers, current_sale_id, current_table_id, current_table_label,
                    status, version, created_at, updated_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6,
                    ?7, ?8, ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17,
                    'pending', 1, ?18, ?18
                 )",
                params![
                    line_id,
                    tenant_id,
                    order_id,
                    snap.sale_item_id,
                    snap.product_id,
                    snap.product_name,
                    snap.quantity,
                    snap.unit_label,
                    snap.notes,
                    snap.round_id,
                    snap.round_label,
                    snap.course_key,
                    snap.diner_label,
                    mods_json,
                    sale_id,
                    sale.table_id,
                    sale.table_label,
                    now,
                ],
            )?;
            tx.execute(
                "INSERT INTO kds_line_dispatches (
                    id, tenant_id, site_id, source_sale_item_id, route,
                    station_code, order_line_id, created_at
                 ) VALUES (?1, ?2, ?3, ?4, 'station', ?5, ?6, ?7)",
                params![
                    nanoid_21(),
                    tenant_id,
                    site_id,
                    snap.sale_item_id,
                    station.code,
                    line_id,
                    now,
                ],
            )?;
        }

        let order_row = KdsOrderRow {
            id: order_id.clone(),
            tenant_id: tenant_id.to_string(),
            site_id: site_id.to_string(),
            sale_id: sale_id.to_string(),
            table_id: sale.table_id.clone(),
            table_label: sale.table_label.clone(),
            sale_number: sale.sale_number.clone(),
            station: station.code.clone(),
            station_name: Some(station.name.clone()),
            dispatch_key,
            snapshot_version: 2,
            version: 1,
            items_json,
            notes: sale.notes.clone(),
            status: "pending".to_string(),
            created_at: now.clone(),
            ready_at: None,
            ready_by_user_id: None,
            updated_at: now,
        };
        let facts = json!({ "lineCount": snapshots.len(), "sourceSaleId": sale_id });
        insert_kitchen_event(tx, &order_row, "submitted", Some(actor_id), &facts, true)?;
        let round_label = snapshots.first().and_then(|s| s.round_label.as_deref());
        enqueue_station_comanda_in_tx(
            tx,
            tenant_id,
            site_id,
            actor_id,
            sale_id,
            &sale.sale_number,
            sale.table_label.as_deref(),
            &order_id,
            station,
            round_label,
            sale.notes.as_deref(),
            &snapshots,
            &order_row.created_at,
        )?;
        created_order_ids.push(order_id);
    }

    Ok(created_order_ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_rejects_missing_nullable_keys_and_null_modifier_kind() {
        let missing_unit_label = json!([{
            "saleItemId": "si-1",
            "productId": "p-1",
            "productName": "Burger",
            "quantity": 1,
            "notes": null,
            "roundId": null,
            "roundLabel": null,
            "courseKey": null,
            "dinerLabel": null,
            "modifiers": []
        }]);
        assert!(serde_json::from_value::<Vec<KitchenItemSnapshot>>(missing_unit_label).is_err());

        let null_mod_kind = json!([{
            "saleItemId": "si-1",
            "productId": "p-1",
            "productName": "Burger",
            "quantity": 1,
            "unitLabel": null,
            "notes": null,
            "roundId": null,
            "roundLabel": null,
            "courseKey": null,
            "dinerLabel": null,
            "modifiers": [{ "name": "Queso", "quantity": 1, "kind": null }]
        }]);
        assert!(serde_json::from_value::<Vec<KitchenItemSnapshot>>(null_mod_kind).is_err());

        let omitted_mod_kind = json!([{
            "saleItemId": "si-1",
            "productId": "p-1",
            "productName": "Burger",
            "quantity": 1.0,
            "unitLabel": null,
            "notes": null,
            "roundId": null,
            "roundLabel": null,
            "courseKey": null,
            "dinerLabel": null,
            "modifiers": [{ "name": "Queso", "quantity": 1.0 }]
        }]);
        let parsed: Vec<KitchenItemSnapshot> = serde_json::from_value(omitted_mod_kind).unwrap();
        assert_eq!(parsed[0].modifiers[0].kind, None);
        assert!(validate_kitchen_snapshots(&parsed).is_ok());
    }

    #[test]
    fn snapshot_size_limit_uses_js_number_formatting() {
        // Build 200 items with 20 modifiers each whose JS JSON size sits right under 512 KiB
        // (with integer `f64` quantities that serde_json alone formats as `1.0`, adding >8 KiB).
        let base_items: Vec<KitchenItemSnapshot> = (0..200)
            .map(|i| KitchenItemSnapshot {
                sale_item_id: format!("si-{i:03}"),
                product_id: format!("p-{i:03}"),
                product_name: "Plato".to_string(),
                quantity: 1.0,
                unit_label: None,
                notes: Some(String::new()),
                round_id: None,
                round_label: None,
                course_key: None,
                diner_label: None,
                modifiers: (0..20)
                    .map(|j| KdsModifierSnapshot {
                        name: format!("Mod-{j:02}"),
                        quantity: 1.0,
                        kind: Some("extra".to_string()),
                    })
                    .collect(),
            })
            .collect();
        let raw_len = serde_json::to_string(&base_items).unwrap().len();
        let js_len = serde_json::to_string(&crate::audit::normalize_js_json(
            &serde_json::to_value(&base_items).unwrap(),
        ))
        .unwrap()
        .len();
        assert!(raw_len > js_len + 4_000);
        // Pad notes so JS size is <= 512 KiB while raw serde_json size exceeds 512 KiB.
        let pad_total = KDS_MAX_SNAPSHOT_BYTES - js_len - 500;
        let per_item = pad_total / 200;
        let mut padded = base_items;
        for item in &mut padded {
            item.notes = Some("x".repeat(per_item));
        }
        let padded_raw_len = serde_json::to_string(&padded).unwrap().len();
        let padded_js_len = serde_json::to_string(&crate::audit::normalize_js_json(
            &serde_json::to_value(&padded).unwrap(),
        ))
        .unwrap()
        .len();
        assert!(padded_js_len <= KDS_MAX_SNAPSHOT_BYTES);
        assert!(padded_raw_len > KDS_MAX_SNAPSHOT_BYTES);
        assert!(validate_kitchen_snapshots(&padded).is_ok());
    }
}
