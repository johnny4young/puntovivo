//! Restaurant physical table catalog and operational floor summary mirroring
//! `packages/server/src/trpc/routers/restaurantTables.ts`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::dashboard::{parse_supported_timezone, resolve_utc_day_window};
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::{DbError, ensure_tenant_site, nanoid_21, now_iso_utc};

pub const MAX_ACTIVE_RESTAURANT_TABLES_PER_SITE: i64 = 500;
pub const MAX_OPEN_CHECKS_PER_TABLE: usize = 100;
const TAKEAWAY_LIST_LIMIT: i64 = 50;
const PENDING_ROUND_TTL_MS: i64 = 5 * 60_000;

#[derive(Debug)]
pub enum RestaurantTableError {
    NotFound {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    PreconditionFailed {
        error_code: &'static str,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for RestaurantTableError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for RestaurantTableError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantTableDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub name: String,
    pub seat_count: Option<i64>,
    pub area: Option<String>,
    pub notes: Option<String>,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantTableListResponse {
    pub items: Vec<RestaurantTableDto>,
    pub offset: i64,
    pub limit: i64,
    pub total_items: i64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableOpenDraftDto {
    pub sale_id: String,
    pub sale_number: String,
    pub suspended_at: Option<String>,
    pub suspended_by: Option<String>,
    pub total: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantTableWithDraftStatusDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub name: String,
    pub seat_count: Option<i64>,
    pub area: Option<String>,
    pub notes: Option<String>,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
    pub open_drafts: Vec<TableOpenDraftDto>,
    pub open_draft: Option<TableOpenDraftDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantTableWithDraftStatusResponse {
    pub items: Vec<RestaurantTableWithDraftStatusDto>,
    pub offset: i64,
    pub limit: i64,
    pub total_items: i64,
    pub has_more: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeawayOrderDto {
    pub id: String,
    pub sale_number: String,
    pub label: Option<String>,
    pub opened_at: String,
    pub total: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakeawayOrdersSummaryDto {
    pub total_items: i64,
    pub items: Vec<TakeawayOrderDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRoundSummaryDto {
    pub item_count: i64,
    pub since: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NextReservationDto {
    pub id: String,
    pub status: String,
    pub guest_name: String,
    pub party_size: i64,
    pub starts_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantTableSummaryItemDto {
    pub id: String,
    pub name: String,
    pub seat_count: Option<i64>,
    pub area: Option<String>,
    pub notes: Option<String>,
    pub state: &'static str,
    pub opened_at: Option<String>,
    pub guest_count: Option<i64>,
    pub open_checks: i64,
    pub total: f64,
    pub bill_requested_at: Option<String>,
    pub pending_round: Option<PendingRoundSummaryDto>,
    pub next_reservation: Option<NextReservationDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantTableSummaryResponse {
    pub generated_at: String,
    pub offset: i64,
    pub limit: i64,
    pub total_items: i64,
    pub occupied_tables: usize,
    pub has_more: bool,
    pub takeaway: TakeawayOrdersSummaryDto,
    pub items: Vec<RestaurantTableSummaryItemDto>,
}

fn ensure_restaurant_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), RestaurantTableError> {
    if !ensure_tenant_site(conn, tenant_id, site_id)? {
        return Err(RestaurantTableError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Site not found for this tenant".to_string(),
            details: Some(json!({ "tenantId": tenant_id, "siteId": site_id })),
        });
    }
    Ok(())
}

fn literal_like_pattern(search: &str) -> String {
    let escaped = search
        .replace('!', "!!")
        .replace('%', "!%")
        .replace('_', "!_");
    format!("%{escaped}%")
}

fn map_table_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RestaurantTableDto> {
    Ok(RestaurantTableDto {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        name: r.get(3)?,
        seat_count: r.get(4)?,
        area: r.get(5)?,
        notes: r.get(6)?,
        is_active: r.get::<_, i64>(7)? != 0,
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

fn is_unique_violation(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(code, _)
            if code.code == rusqlite::ErrorCode::ConstraintViolation
                && (code.extended_code == 2067 || code.extended_code == 1555)
    )
}

fn assert_active_table_capacity(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), RestaurantTableError> {
    let active_count: i64 = tx.query_row(
        "SELECT count(*) FROM restaurant_tables
         WHERE tenant_id = ?1 AND site_id = ?2 AND is_active = 1",
        params![tenant_id, site_id],
        |r| r.get(0),
    )?;
    if active_count >= MAX_ACTIVE_RESTAURANT_TABLES_PER_SITE {
        return Err(RestaurantTableError::Conflict {
            error_code: "RESTAURANT_TABLE_LIMIT_REACHED",
            message: "The site has reached its active restaurant table limit".to_string(),
            details: Some(json!({
                "siteId": site_id,
                "maximumActiveTables": MAX_ACTIVE_RESTAURANT_TABLES_PER_SITE,
            })),
        });
    }
    Ok(())
}

fn summarize_pending_rounds(raw: Option<&str>, now_ms: i64) -> Option<PendingRoundSummaryDto> {
    let parsed: Value = serde_json::from_str(raw?).ok()?;
    let obj = parsed.as_object()?;
    let mut total_items: i64 = 0;
    let mut oldest_since: Option<String> = None;
    let mut live_count = 0usize;

    for entry in obj.values() {
        let Some(eobj) = entry.as_object() else {
            continue;
        };
        let Some(seen_at) = eobj.get("seenAt").and_then(Value::as_str) else {
            continue;
        };
        let Ok(seen_dt) = DateTime::parse_from_rfc3339(seen_at) else {
            continue;
        };
        if now_ms - seen_dt.timestamp_millis() >= PENDING_ROUND_TTL_MS {
            continue;
        }
        let items = eobj.get("items").and_then(Value::as_i64).unwrap_or(0);
        let since = eobj.get("since").and_then(Value::as_str).unwrap_or(seen_at);
        total_items += items;
        live_count += 1;
        match oldest_since {
            None => oldest_since = Some(since.to_string()),
            Some(ref cur) if since < cur.as_str() => oldest_since = Some(since.to_string()),
            _ => {}
        }
    }

    if live_count == 0 {
        None
    } else {
        Some(PendingRoundSummaryDto {
            item_count: total_items,
            since: oldest_since.unwrap_or_default(),
        })
    }
}

fn list_restaurant_tables_in_tx(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    include_archived: bool,
    search: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<RestaurantTableListResponse, RestaurantTableError> {
    ensure_restaurant_site(conn, tenant_id, site_id)?;

    let mut clauses = vec!["tenant_id = ?".to_string(), "site_id = ?".to_string()];
    let mut vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(site_id.to_string()),
    ];
    if !include_archived {
        clauses.push("is_active = 1".to_string());
    }
    if let Some(q) = search.filter(|s| !s.is_empty()) {
        clauses.push("name LIKE ? ESCAPE '!'".to_string());
        vals.push(SqlValue::Text(literal_like_pattern(q)));
    }
    let where_sql = clauses.join(" AND ");

    let total_items: i64 = conn.query_row(
        &format!("SELECT count(*) FROM restaurant_tables WHERE {where_sql}"),
        params_from_iter(vals.iter()),
        |r| r.get(0),
    )?;

    let mut row_vals = vals;
    row_vals.push(SqlValue::Integer(limit));
    row_vals.push(SqlValue::Integer(offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, site_id, name, seat_count, area, notes, is_active, created_at, updated_at
         FROM restaurant_tables
         WHERE {where_sql}
         ORDER BY name ASC, id ASC
         LIMIT ? OFFSET ?"
    ))?;
    let items = stmt
        .query_map(params_from_iter(row_vals.iter()), map_table_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = offset + (items.len() as i64) < total_items;

    Ok(RestaurantTableListResponse {
        items,
        offset,
        limit,
        total_items,
        has_more,
    })
}

pub fn list_restaurant_tables(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    include_archived: bool,
    search: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<RestaurantTableListResponse, RestaurantTableError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let out = list_restaurant_tables_in_tx(
        &tx,
        tenant_id,
        site_id,
        include_archived,
        search,
        limit,
        offset,
    )?;
    tx.commit()?;
    Ok(out)
}

pub fn list_restaurant_tables_with_draft_status(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    include_archived: bool,
    search: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<RestaurantTableWithDraftStatusResponse, RestaurantTableError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let conn: &Connection = &tx;
    let base = list_restaurant_tables_in_tx(
        conn,
        tenant_id,
        site_id,
        include_archived,
        search,
        limit,
        offset,
    )?;
    if base.items.is_empty() {
        return Ok(RestaurantTableWithDraftStatusResponse {
            items: Vec::new(),
            offset: base.offset,
            limit: base.limit,
            total_items: base.total_items,
            has_more: false,
        });
    }

    let projection_limit = base.items.len() * MAX_OPEN_CHECKS_PER_TABLE;
    let placeholders = std::iter::repeat_n("?", base.items.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut vals = Vec::with_capacity(base.items.len() + 3);
    vals.push(SqlValue::Text(tenant_id.to_string()));
    vals.push(SqlValue::Text(tenant_id.to_string()));
    for row in &base.items {
        vals.push(SqlValue::Text(row.id.clone()));
    }
    vals.push(SqlValue::Integer((projection_limit + 1) as i64));

    let mut stmt = conn.prepare(&format!(
        "SELECT s.table_id, s.id, s.sale_number, s.suspended_at, s.suspended_by, s.total,
                s.cash_session_id, cs.site_id
         FROM sales s
         LEFT JOIN cash_sessions cs ON cs.id = s.cash_session_id AND cs.tenant_id = ?
         WHERE s.tenant_id = ?
           AND s.table_id IN ({placeholders})
           AND s.status = 'draft'
         ORDER BY s.suspended_at DESC, s.created_at DESC, s.id DESC
         LIMIT ?"
    ))?;

    struct DraftRow {
        table_id: Option<String>,
        sale_id: String,
        sale_number: String,
        suspended_at: Option<String>,
        suspended_by: Option<String>,
        total: Option<f64>,
        cash_session_id: Option<String>,
        cash_session_site_id: Option<String>,
    }

    let draft_rows: Vec<DraftRow> = stmt
        .query_map(params_from_iter(vals.iter()), |r| {
            Ok(DraftRow {
                table_id: r.get(0)?,
                sale_id: r.get(1)?,
                sale_number: r.get(2)?,
                suspended_at: r.get(3)?,
                suspended_by: r.get(4)?,
                total: r.get(5)?,
                cash_session_id: r.get(6)?,
                cash_session_site_id: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if draft_rows.len() > projection_limit {
        return Err(RestaurantTableError::Conflict {
            error_code: "RESTAURANT_SERVICE_LIMIT_REACHED",
            message: "Restaurant table occupancy exceeds its safe projection limit".to_string(),
            details: None,
        });
    }

    let table_by_id: HashMap<&str, &RestaurantTableDto> =
        base.items.iter().map(|t| (t.id.as_str(), t)).collect();
    let mut drafts_by_table: HashMap<String, Vec<TableOpenDraftDto>> = HashMap::new();
    for draft in draft_rows {
        let Some(tid) = draft.table_id else {
            continue;
        };
        let Some(table) = table_by_id.get(tid.as_str()) else {
            return Err(RestaurantTableError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "Restaurant draft site does not match its physical table".to_string(),
                details: None,
            });
        };
        if draft.cash_session_id.is_some()
            && draft.cash_session_site_id.as_deref() != Some(table.site_id.as_str())
        {
            return Err(RestaurantTableError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "Restaurant draft site does not match its physical table".to_string(),
                details: None,
            });
        }
        let entry = drafts_by_table.entry(tid.clone()).or_default();
        entry.push(TableOpenDraftDto {
            sale_id: draft.sale_id,
            sale_number: draft.sale_number,
            suspended_at: draft.suspended_at,
            suspended_by: draft.suspended_by,
            total: draft.total.unwrap_or(0.0),
        });
        if entry.len() > MAX_OPEN_CHECKS_PER_TABLE {
            return Err(RestaurantTableError::Conflict {
                error_code: "RESTAURANT_SERVICE_LIMIT_REACHED",
                message: "A restaurant table has too many simultaneous open checks".to_string(),
                details: Some(json!({
                    "tableId": tid,
                    "maximumOpenChecks": MAX_OPEN_CHECKS_PER_TABLE,
                })),
            });
        }
    }

    let items = base
        .items
        .into_iter()
        .map(|row| {
            let open_drafts = drafts_by_table.remove(&row.id).unwrap_or_default();
            let open_draft = open_drafts.first().cloned();
            RestaurantTableWithDraftStatusDto {
                id: row.id,
                tenant_id: row.tenant_id,
                site_id: row.site_id,
                name: row.name,
                seat_count: row.seat_count,
                area: row.area,
                notes: row.notes,
                is_active: row.is_active,
                created_at: row.created_at,
                updated_at: row.updated_at,
                open_drafts,
                open_draft,
            }
        })
        .collect();

    Ok(RestaurantTableWithDraftStatusResponse {
        items,
        offset: base.offset,
        limit: base.limit,
        total_items: base.total_items,
        has_more: base.has_more,
    })
}

fn list_takeaway_orders(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    now_iso: &str,
    cashier_id: Option<&str>,
) -> Result<TakeawayOrdersSummaryDto, DbError> {
    let mut clauses = vec![
        "s.tenant_id = ?".to_string(),
        "s.status = 'draft'".to_string(),
        "s.suspended_at IS NOT NULL".to_string(),
        "s.table_id IS NULL".to_string(),
        "s.suspended_at < ?".to_string(),
        "s.cash_session_id IN (SELECT id FROM cash_sessions WHERE tenant_id = ? AND site_id = ?)"
            .to_string(),
    ];
    let mut vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(now_iso.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(site_id.to_string()),
    ];
    if let Some(uid) = cashier_id {
        clauses.push(
            "(s.suspended_by = ? OR (s.suspended_by IS NULL AND s.created_by = ?))".to_string(),
        );
        vals.push(SqlValue::Text(uid.to_string()));
        vals.push(SqlValue::Text(uid.to_string()));
    }
    let where_sql = clauses.join(" AND ");

    let total_items: i64 = conn.query_row(
        &format!("SELECT count(*) FROM sales s WHERE {where_sql}"),
        params_from_iter(vals.iter()),
        |r| r.get(0),
    )?;

    let mut row_vals = vals;
    row_vals.push(SqlValue::Integer(TAKEAWAY_LIST_LIMIT));
    let mut stmt = conn.prepare(&format!(
        "SELECT s.id, s.sale_number, s.suspended_label, s.created_at, s.total
         FROM sales s
         WHERE {where_sql}
         ORDER BY s.created_at ASC, s.id ASC
         LIMIT ?"
    ))?;
    let items = stmt
        .query_map(params_from_iter(row_vals.iter()), |r| {
            Ok(TakeawayOrderDto {
                id: r.get(0)?,
                sale_number: r.get(1)?,
                label: r.get(2)?,
                opened_at: r.get(3)?,
                total: round_money(r.get::<_, f64>(4)?),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    Ok(TakeawayOrdersSummaryDto { total_items, items })
}

#[allow(clippy::too_many_arguments)]
pub fn list_restaurant_table_summary(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    actor_role: &str,
    actor_id: &str,
    search: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<RestaurantTableSummaryResponse, RestaurantTableError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let conn: &Connection = &tx;
    ensure_restaurant_site(conn, tenant_id, site_id)?;
    let now = Utc::now();
    let now_iso = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let Some(tz) = parse_supported_timezone(&locale.timezone) else {
        return Err(RestaurantTableError::PreconditionFailed {
            error_code: "TENANT_TIMEZONE_INVALID",
            message: "Tenant business timezone is unsupported".to_string(),
        });
    };
    let business_date = now.with_timezone(&tz).date_naive();
    let Some(day_end_iso) = resolve_utc_day_window(business_date, tz).map(|w| w.end_exclusive_iso)
    else {
        return Err(RestaurantTableError::PreconditionFailed {
            error_code: "TENANT_TIMEZONE_INVALID",
            message: "Tenant business timezone is unsupported".to_string(),
        });
    };

    let mut clauses = vec![
        "tenant_id = ?".to_string(),
        "site_id = ?".to_string(),
        "is_active = 1".to_string(),
    ];
    let mut vals = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(site_id.to_string()),
    ];
    if let Some(q) = search.filter(|s| !s.is_empty()) {
        clauses.push("name LIKE ? ESCAPE '!'".to_string());
        vals.push(SqlValue::Text(literal_like_pattern(q)));
    }
    let where_sql = clauses.join(" AND ");

    let total_items: i64 = conn.query_row(
        &format!("SELECT count(*) FROM restaurant_tables WHERE {where_sql}"),
        params_from_iter(vals.iter()),
        |r| r.get(0),
    )?;

    // Open drafts grouped by table_id across all matching active tables.
    struct DraftAgg {
        open_checks: i64,
        total: f64,
        first_opened_at: Option<String>,
    }
    let mut draft_vals = vec![SqlValue::Text(tenant_id.to_string())];
    draft_vals.extend(vals.iter().cloned());
    let mut draft_stmt = conn.prepare(&format!(
        "SELECT table_id, count(*), COALESCE(sum(total), 0), min(created_at)
         FROM sales
         WHERE tenant_id = ? AND status = 'draft'
           AND table_id IN (SELECT id FROM restaurant_tables WHERE {where_sql})
         GROUP BY table_id"
    ))?;
    let mut draft_by_table: HashMap<String, DraftAgg> = HashMap::new();
    let draft_rows = draft_stmt.query_map(params_from_iter(draft_vals.iter()), |r| {
        Ok((
            r.get::<_, Option<String>>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, f64>(2)?,
            r.get::<_, Option<String>>(3)?,
        ))
    })?;
    for row in draft_rows {
        let (tid_opt, open_checks, total, first_opened_at) = row?;
        if let Some(tid) = tid_opt {
            draft_by_table.insert(
                tid,
                DraftAgg {
                    open_checks,
                    total,
                    first_opened_at,
                },
            );
        }
    }

    // Open restaurant services across all matching active tables.
    struct ServiceRow {
        table_id: String,
        site_id: String,
        opened_at: String,
        guest_count: Option<i64>,
        bill_requested_at: Option<String>,
        pending_rounds: Option<String>,
    }
    let mut svc_vals = vec![SqlValue::Text(tenant_id.to_string())];
    svc_vals.extend(vals.iter().cloned());
    let mut svc_stmt = conn.prepare(&format!(
        "SELECT table_id, site_id, opened_at, guest_count, bill_requested_at, pending_rounds
         FROM restaurant_services
         WHERE tenant_id = ? AND status = 'open'
           AND table_id IN (SELECT id FROM restaurant_tables WHERE {where_sql})"
    ))?;
    let service_rows: Vec<ServiceRow> = svc_stmt
        .query_map(params_from_iter(svc_vals.iter()), |r| {
            Ok(ServiceRow {
                table_id: r.get(0)?,
                site_id: r.get(1)?,
                opened_at: r.get(2)?,
                guest_count: r.get(3)?,
                bill_requested_at: r.get(4)?,
                pending_rounds: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if service_rows.iter().any(|s| s.site_id != site_id) {
        return Err(RestaurantTableError::Conflict {
            error_code: "RESTAURANT_SERVICE_STATE_INVALID",
            message: "Restaurant service site does not match its physical table".to_string(),
            details: None,
        });
    }

    let mut occupied_set: HashSet<&str> = draft_by_table.keys().map(String::as_str).collect();
    for svc in &service_rows {
        occupied_set.insert(svc.table_id.as_str());
    }
    let occupied_tables = occupied_set.len();

    let mut page_vals = vals;
    page_vals.push(SqlValue::Integer(limit));
    page_vals.push(SqlValue::Integer(offset));
    let mut page_stmt = conn.prepare(&format!(
        "SELECT id, name, seat_count, area, notes
         FROM restaurant_tables
         WHERE {where_sql}
         ORDER BY name ASC, id ASC
         LIMIT ? OFFSET ?"
    ))?;
    struct PageTableRow {
        id: String,
        name: String,
        seat_count: Option<i64>,
        area: Option<String>,
        notes: Option<String>,
    }
    let table_rows: Vec<PageTableRow> = page_stmt
        .query_map(params_from_iter(page_vals.iter()), |r| {
            Ok(PageTableRow {
                id: r.get(0)?,
                name: r.get(1)?,
                seat_count: r.get(2)?,
                area: r.get(3)?,
                notes: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = offset + (table_rows.len() as i64) < total_items;
    let cashier_filter = (actor_role == "cashier").then_some(actor_id);
    let takeaway = list_takeaway_orders(conn, tenant_id, site_id, &now_iso, cashier_filter)?;

    if table_rows.is_empty() {
        return Ok(RestaurantTableSummaryResponse {
            generated_at: now_iso,
            offset,
            limit,
            total_items,
            occupied_tables,
            has_more,
            takeaway,
            items: Vec::new(),
        });
    }

    let placeholders = std::iter::repeat_n("?", table_rows.len())
        .collect::<Vec<_>>()
        .join(", ");
    let mut res_vals = Vec::with_capacity(table_rows.len() + 4);
    res_vals.push(SqlValue::Text(tenant_id.to_string()));
    res_vals.push(SqlValue::Text(site_id.to_string()));
    for row in &table_rows {
        res_vals.push(SqlValue::Text(row.id.clone()));
    }
    res_vals.push(SqlValue::Text(now_iso.clone()));
    res_vals.push(SqlValue::Text(day_end_iso));

    let mut res_stmt = conn.prepare(&format!(
        "SELECT id, table_id, status, guest_name, party_size, starts_at
         FROM restaurant_reservations
         WHERE tenant_id = ?
           AND site_id = ?
           AND table_id IN ({placeholders})
           AND status IN ('booked', 'arrived')
           AND ends_at > ?
           AND starts_at < ?
         ORDER BY starts_at ASC, id ASC"
    ))?;
    let mut reservation_by_table: HashMap<String, NextReservationDto> = HashMap::new();
    let res_iter = res_stmt.query_map(params_from_iter(res_vals.iter()), |r| {
        Ok((
            r.get::<_, Option<String>>(1)?,
            NextReservationDto {
                id: r.get(0)?,
                status: r.get(2)?,
                guest_name: r.get(3)?,
                party_size: r.get(4)?,
                starts_at: r.get(5)?,
            },
        ))
    })?;
    for entry in res_iter {
        let (tid_opt, dto) = entry?;
        if let Some(tid) = tid_opt {
            reservation_by_table.entry(tid).or_insert(dto);
        }
    }

    let service_by_table: HashMap<&str, &ServiceRow> = service_rows
        .iter()
        .map(|s| (s.table_id.as_str(), s))
        .collect();
    let now_ms = now.timestamp_millis();

    let items = table_rows
        .into_iter()
        .map(|row| {
            let draft = draft_by_table.get(&row.id);
            let service = service_by_table.get(row.id.as_str()).copied();
            let reservation = reservation_by_table.remove(&row.id);
            let occupied = draft.is_some() || service.is_some();
            let state = if occupied {
                if service.and_then(|s| s.bill_requested_at.as_ref()).is_some() {
                    "billRequested"
                } else {
                    "occupied"
                }
            } else if reservation.is_some() {
                "reserved"
            } else {
                "free"
            };
            let opened_at = service
                .map(|s| s.opened_at.clone())
                .or_else(|| draft.and_then(|d| d.first_opened_at.clone()));
            let pending_round =
                summarize_pending_rounds(service.and_then(|s| s.pending_rounds.as_deref()), now_ms);

            RestaurantTableSummaryItemDto {
                id: row.id,
                name: row.name,
                seat_count: row.seat_count,
                area: row.area,
                notes: row.notes,
                state,
                opened_at,
                guest_count: service.and_then(|s| s.guest_count),
                open_checks: draft.map_or(0, |d| d.open_checks),
                total: round_money(draft.map_or(0.0, |d| d.total)),
                bill_requested_at: service.and_then(|s| s.bill_requested_at.clone()),
                pending_round,
                next_reservation: reservation,
            }
        })
        .collect();

    Ok(RestaurantTableSummaryResponse {
        generated_at: now_iso,
        offset,
        limit,
        total_items,
        occupied_tables,
        has_more,
        takeaway,
        items,
    })
}

pub fn get_restaurant_table_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<RestaurantTableDto, RestaurantTableError> {
    conn.query_row(
        "SELECT id, tenant_id, site_id, name, seat_count, area, notes, is_active, created_at, updated_at
         FROM restaurant_tables
         WHERE id = ?1 AND tenant_id = ?2
         LIMIT 1",
        params![id, tenant_id],
        map_table_row,
    )
    .optional()?
    .ok_or_else(|| RestaurantTableError::NotFound {
        error_code: "RESTAURANT_TABLE_NOT_FOUND",
        message: format!("Restaurant table {id} not found for this tenant"),
        details: Some(json!({ "tenantId": tenant_id, "id": id })),
    })
}

pub struct CreateRestaurantTableArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub name: &'a str,
    pub seat_count: Option<i64>,
    pub area: Option<&'a str>,
    pub notes: Option<&'a str>,
}

pub fn create_restaurant_table_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    args: &CreateRestaurantTableArgs<'_>,
) -> Result<RestaurantTableDto, RestaurantTableError> {
    ensure_restaurant_site(tx, args.tenant_id, args.site_id)?;
    assert_active_table_capacity(tx, args.tenant_id, args.site_id)?;

    let id = nanoid_21();
    let now_iso = now_iso_utc();
    let row = RestaurantTableDto {
        id: id.clone(),
        tenant_id: args.tenant_id.to_string(),
        site_id: args.site_id.to_string(),
        name: args.name.to_string(),
        seat_count: args.seat_count,
        area: args.area.map(ToString::to_string),
        notes: args.notes.map(ToString::to_string),
        is_active: true,
        created_at: now_iso.clone(),
        updated_at: now_iso,
    };

    if let Err(err) = tx.execute(
        "INSERT INTO restaurant_tables (
            id, tenant_id, site_id, name, seat_count, area, notes, is_active, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 1, ?8, ?9)",
        params![
            row.id,
            row.tenant_id,
            row.site_id,
            row.name,
            row.seat_count,
            row.area,
            row.notes,
            row.created_at,
            row.updated_at,
        ],
    ) {
        if is_unique_violation(&err) {
            return Err(RestaurantTableError::Conflict {
                error_code: "RESTAURANT_TABLE_NAME_DUPLICATE",
                message: format!(
                    "A restaurant table named '{}' already exists for this site",
                    args.name
                ),
                details: Some(json!({ "siteId": args.site_id, "name": args.name })),
            });
        }
        return Err(RestaurantTableError::from(err));
    }

    let after_val = serde_json::to_value(&row).unwrap_or_else(|_| json!({}));
    let meta = json!({ "siteId": args.site_id });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "restaurant_table.create",
            resource_type: "restaurant_table",
            resource_id: &id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(row)
}

pub struct UpdateRestaurantTableArgs<'a> {
    pub tenant_id: &'a str,
    pub actor_id: &'a str,
    pub id: &'a str,
    pub name: Option<&'a str>,
    pub seat_count: Option<Option<i64>>,
    pub area: Option<Option<&'a str>>,
    pub notes: Option<Option<&'a str>>,
    pub is_active: Option<bool>,
}

pub fn update_restaurant_table_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    args: &UpdateRestaurantTableArgs<'_>,
) -> Result<RestaurantTableDto, RestaurantTableError> {
    let existing = get_restaurant_table_by_id(tx, args.tenant_id, args.id)?;

    if !existing.is_active && args.is_active == Some(true) {
        assert_active_table_capacity(tx, args.tenant_id, &existing.site_id)?;
    }

    let open_service: Option<(String, Option<i64>)> = tx
        .query_row(
            "SELECT id, guest_count FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![args.tenant_id, args.id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let open_draft: Option<String> = tx
        .query_row(
            "SELECT id FROM sales
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'draft'
             LIMIT 1",
            params![args.tenant_id, args.id],
            |r| r.get(0),
        )
        .optional()?;

    if (open_service.is_some() || open_draft.is_some()) && args.is_active == Some(false) {
        return Err(RestaurantTableError::Conflict {
            error_code: "RESTAURANT_TABLE_HAS_OPEN_SERVICE",
            message: "Settle or cancel every open check or draft before deactivating this table"
                .to_string(),
            details: None,
        });
    }
    if let (Some((_, Some(guest_count))), Some(Some(seat_count))) = (&open_service, args.seat_count)
        && seat_count < *guest_count
    {
        return Err(RestaurantTableError::Conflict {
            error_code: "RESTAURANT_SERVICE_CAPACITY_EXCEEDED",
            message: "Table capacity cannot be lower than its current party size".to_string(),
            details: Some(json!({
                "guestCount": guest_count,
                "seatCount": seat_count,
            })),
        });
    }

    let now_iso = now_iso_utc();
    let next = RestaurantTableDto {
        id: existing.id.clone(),
        tenant_id: existing.tenant_id.clone(),
        site_id: existing.site_id.clone(),
        name: args
            .name
            .map(ToString::to_string)
            .unwrap_or_else(|| existing.name.clone()),
        seat_count: args.seat_count.unwrap_or(existing.seat_count),
        area: match args.area {
            Some(opt) => opt.map(ToString::to_string),
            None => existing.area.clone(),
        },
        notes: match args.notes {
            Some(opt) => opt.map(ToString::to_string),
            None => existing.notes.clone(),
        },
        is_active: args.is_active.unwrap_or(existing.is_active),
        created_at: existing.created_at.clone(),
        updated_at: now_iso,
    };

    if let Err(err) = tx.execute(
        "UPDATE restaurant_tables
         SET name = ?1, seat_count = ?2, area = ?3, notes = ?4, is_active = ?5, updated_at = ?6
         WHERE id = ?7 AND tenant_id = ?8",
        params![
            next.name,
            next.seat_count,
            next.area,
            next.notes,
            i64::from(next.is_active),
            next.updated_at,
            args.id,
            args.tenant_id,
        ],
    ) {
        if is_unique_violation(&err) {
            return Err(RestaurantTableError::Conflict {
                error_code: "RESTAURANT_TABLE_NAME_DUPLICATE",
                message: format!(
                    "A restaurant table named '{}' already exists for this site",
                    next.name
                ),
                details: Some(json!({ "siteId": existing.site_id, "name": next.name })),
            });
        }
        return Err(RestaurantTableError::from(err));
    }

    let before_val = serde_json::to_value(&existing).unwrap_or_else(|_| json!({}));
    let after_val = serde_json::to_value(&next).unwrap_or_else(|_| json!({}));
    let meta = json!({ "siteId": existing.site_id });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "restaurant_table.update",
            resource_type: "restaurant_table",
            resource_id: args.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(next)
}

pub fn archive_restaurant_table_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    id: &str,
) -> Result<RestaurantTableDto, RestaurantTableError> {
    let existing = get_restaurant_table_by_id(tx, tenant_id, id)?;

    let open_service: Option<String> = tx
        .query_row(
            "SELECT id FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![tenant_id, id],
            |r| r.get(0),
        )
        .optional()?;
    let open_draft: Option<String> = tx
        .query_row(
            "SELECT id FROM sales
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'draft'
             LIMIT 1",
            params![tenant_id, id],
            |r| r.get(0),
        )
        .optional()?;
    if open_service.is_some() || open_draft.is_some() {
        return Err(RestaurantTableError::Conflict {
            error_code: "RESTAURANT_TABLE_HAS_OPEN_SERVICE",
            message: "Settle or cancel every open check or draft before archiving this table"
                .to_string(),
            details: None,
        });
    }

    if !existing.is_active {
        return Ok(existing);
    }

    let now_iso = now_iso_utc();
    tx.execute(
        "UPDATE restaurant_tables
         SET is_active = 0, updated_at = ?1
         WHERE id = ?2 AND tenant_id = ?3 AND is_active = 1",
        params![now_iso, id, tenant_id],
    )?;

    let mut next = existing.clone();
    next.is_active = false;
    next.updated_at = now_iso;

    let before_val = serde_json::to_value(&existing).unwrap_or_else(|_| json!({}));
    let after_val = serde_json::to_value(&next).unwrap_or_else(|_| json!({}));
    let meta = json!({ "siteId": existing.site_id });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "restaurant_table.archive",
            resource_type: "restaurant_table",
            resource_id: id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(next)
}
