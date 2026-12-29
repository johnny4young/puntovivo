//! Till register incidents (`register_incidents` table), matching
//! `packages/server/src/services/register-incidents.ts`.

use std::collections::{HashMap, HashSet};

use chrono::{SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use thiserror::Error;

use crate::dashboard::{parse_supported_timezone, resolve_utc_day_window};
use crate::locale::resolve_tenant_locale;
use crate::{DbError, nanoid_21, now_iso_utc};

pub const REGISTER_INCIDENT_KINDS: &[&str] =
    &["stockout", "price_mismatch", "no_barcode", "call_manager"];

pub const REGISTER_INCIDENT_REASONS: &[&str] = &["not_on_shelf", "system_zero", "expired"];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SiteStockDto {
    pub site_id: String,
    pub site_name: String,
    pub on_hand: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProductSiteStockDto {
    pub site_id: String,
    pub site_name: String,
    pub on_hand: f64,
    pub other_sites: Vec<SiteStockDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegisterIncidentRowDto {
    pub id: String,
    pub site_id: String,
    pub site_name: String,
    pub kind: String,
    pub reason: Option<String>,
    pub product_id: Option<String>,
    pub product_name: Option<String>,
    pub shelf_price: Option<f64>,
    pub system_price: Option<f64>,
    pub note: Option<String>,
    pub reported_by: String,
    pub reported_by_name: String,
    pub created_at: String,
    pub stock_by_site: Vec<SiteStockDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LatestRegisterIncidentDto {
    pub id: String,
    pub kind: String,
    pub product_name: Option<String>,
    pub note: Option<String>,
    pub created_at: String,
    pub register_name: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ReportRegisterIncidentInput {
    pub kind: String,
    pub product_id: Option<String>,
    pub reason: Option<String>,
    pub shelf_price: Option<f64>,
    pub note: Option<String>,
}

#[derive(Debug, Error)]
pub enum RegisterIncidentError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    BadRequest(String),
    #[error("{message}")]
    PreconditionFailed {
        error_code: &'static str,
        message: String,
    },
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for RegisterIncidentError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

fn business_day_window(
    conn: &Connection,
    tenant_id: &str,
) -> Result<(String, String), RegisterIncidentError> {
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let Some(tz) = parse_supported_timezone(&locale.timezone) else {
        return Err(RegisterIncidentError::PreconditionFailed {
            error_code: "TENANT_TIMEZONE_INVALID",
            message: format!("Unsupported tenant time zone: {}", locale.timezone),
        });
    };
    let now = Utc::now();
    let today = now.with_timezone(&tz).date_naive();
    if let Some(win) = resolve_utc_day_window(today, tz) {
        return Ok((win.start_iso, win.end_exclusive_iso));
    }
    let start = today
        .and_hms_opt(0, 0, 0)
        .expect("midnight")
        .and_utc()
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    let end = today
        .succ_opt()
        .unwrap_or(today)
        .and_hms_opt(0, 0, 0)
        .expect("midnight")
        .and_utc()
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    Ok((start, end))
}

fn find_tenant_product(
    conn: &Connection,
    tenant_id: &str,
    product_id: &str,
) -> Result<(String, String, f64), RegisterIncidentError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, name, price FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
    )?;
    let row: Option<(String, String, f64)> = stmt
        .query_row(params![product_id, tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    row.ok_or_else(|| RegisterIncidentError::NotFound("Product not found".to_string()))
}

fn select_site_balances(
    conn: &Connection,
    tenant_id: &str,
    product_ids: &[String],
) -> Result<HashMap<String, Vec<(SiteStockDto, bool)>>, DbError> {
    let mut result: HashMap<String, Vec<(SiteStockDto, bool)>> = HashMap::new();
    if product_ids.is_empty() {
        return Ok(result);
    }
    let unique: Vec<&String> = {
        let mut seen = HashSet::new();
        product_ids.iter().filter(|id| seen.insert(*id)).collect()
    };
    let ids_json = serde_json::to_string(&unique).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT ib.product_id, ib.site_id, s.name, COALESCE(s.is_active, 1), ib.on_hand
         FROM inventory_balances ib
         INNER JOIN sites s ON s.id = ib.site_id AND s.tenant_id = ?1
         WHERE ib.tenant_id = ?1
           AND ib.site_id IN (SELECT id FROM sites WHERE tenant_id = ?1)
           AND ib.product_id IN (SELECT value FROM json_each(?2))",
    )?;
    let mut rows: Vec<(String, SiteStockDto, bool)> = stmt
        .query_map(params![tenant_id, ids_json], |r| {
            Ok((
                r.get::<_, String>(0)?,
                SiteStockDto {
                    site_id: r.get(1)?,
                    site_name: r.get(2)?,
                    on_hand: r.get(4)?,
                },
                r.get::<_, i64>(3)? != 0,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    rows.sort_by(|a, b| {
        a.1.site_name
            .to_lowercase()
            .cmp(&b.1.site_name.to_lowercase())
    });
    for (pid, dto, active) in rows {
        result.entry(pid).or_default().push((dto, active));
    }
    Ok(result)
}

pub fn report_register_incident_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    input: &ReportRegisterIncidentInput,
) -> Result<String, RegisterIncidentError> {
    let is_call = input.kind == "call_manager";
    let product = if let Some(ref pid) = input.product_id
        && !is_call
    {
        Some(find_tenant_product(conn, tenant_id, pid)?)
    } else {
        None
    };

    if matches!(input.kind.as_str(), "stockout" | "price_mismatch") && product.is_none() {
        return Err(RegisterIncidentError::BadRequest(
            "This incident needs a product".to_string(),
        ));
    }

    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let reason = if input.kind == "stockout" {
        input.reason.clone()
    } else {
        None
    };
    let shelf_price = if input.kind == "price_mismatch" {
        input.shelf_price
    } else {
        None
    };

    let now_iso = now_iso_utc();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let matchable = input.kind != "no_barcode" || product.is_some() || note.is_some();

    if matchable {
        let (day_start, day_end) = business_day_window(&tx, tenant_id)?;
        let day_prefix = day_start.get(..10).unwrap_or(&day_start).to_string();
        let existing_id: Option<String> = match (product.as_ref(), input.kind.as_str()) {
            (Some((pid, _, _)), "no_barcode") => {
                if let Some(ref n) = note {
                    tx.query_row(
                        "SELECT id FROM register_incidents
                         WHERE tenant_id = ?1 AND site_id = ?2 AND kind = ?3 AND status = 'open'
                           AND created_at >= ?4 AND created_at < ?5
                           AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) >= ?6
                           AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) < ?5
                           AND product_id = ?7
                           AND lower(note) = lower(?8)
                         LIMIT 1",
                        params![tenant_id, site_id, input.kind, day_prefix, day_end, day_start, pid, n],
                        |r| r.get(0),
                    )
                    .optional()?
                } else {
                    tx.query_row(
                        "SELECT id FROM register_incidents
                         WHERE tenant_id = ?1 AND site_id = ?2 AND kind = ?3 AND status = 'open'
                           AND created_at >= ?4 AND created_at < ?5
                           AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) >= ?6
                           AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) < ?5
                           AND product_id = ?7
                           AND note IS NULL
                         LIMIT 1",
                        params![tenant_id, site_id, input.kind, day_prefix, day_end, day_start, pid],
                        |r| r.get(0),
                    )
                    .optional()?
                }
            }
            (None, "no_barcode") => {
                if let Some(ref n) = note {
                    tx.query_row(
                        "SELECT id FROM register_incidents
                         WHERE tenant_id = ?1 AND site_id = ?2 AND kind = ?3 AND status = 'open'
                           AND created_at >= ?4 AND created_at < ?5
                           AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) >= ?6
                           AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) < ?5
                           AND product_id IS NULL
                           AND lower(note) = lower(?7)
                         LIMIT 1",
                        params![tenant_id, site_id, input.kind, day_prefix, day_end, day_start, n],
                        |r| r.get(0),
                    )
                    .optional()?
                } else {
                    None
                }
            }
            (_, "call_manager") => tx
                .query_row(
                    "SELECT id FROM register_incidents
                     WHERE tenant_id = ?1 AND site_id = ?2 AND kind = 'call_manager' AND status = 'open'
                       AND created_at >= ?3 AND created_at < ?4
                       AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) >= ?5
                       AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) < ?4
                       AND product_id IS NULL
                       AND reported_by = ?6
                     LIMIT 1",
                    params![tenant_id, site_id, day_prefix, day_end, day_start, user_id],
                    |r| r.get(0),
                )
                .optional()?,
            (Some((pid, _, _)), _) => tx
                .query_row(
                    "SELECT id FROM register_incidents
                     WHERE tenant_id = ?1 AND site_id = ?2 AND kind = ?3 AND status = 'open'
                       AND created_at >= ?4 AND created_at < ?5
                       AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) >= ?6
                       AND strftime('%Y-%m-%dT%H:%M:%fZ', created_at) < ?5
                       AND product_id = ?7
                     LIMIT 1",
                    params![tenant_id, site_id, input.kind, day_prefix, day_end, day_start, pid],
                    |r| r.get(0),
                )
                .optional()?,
            (None, _) => None,
        };

        if let Some(eid) = existing_id {
            let system_price = product.as_ref().map(|(_, _, p)| *p);
            tx.execute(
                "UPDATE register_incidents
                 SET reason = COALESCE(?1, reason),
                     shelf_price = COALESCE(?2, shelf_price),
                     note = COALESCE(?3, note),
                     system_price = ?4,
                     updated_at = ?5
                 WHERE id = ?6",
                params![reason, shelf_price, note, system_price, now_iso, eid],
            )?;
            tx.commit()?;
            return Ok(eid);
        }
    }

    let cash_session_id: Option<String> = tx
        .query_row(
            "SELECT id FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
             ORDER BY opened_at DESC
             LIMIT 1",
            params![tenant_id, site_id, user_id],
            |r| r.get(0),
        )
        .optional()?;

    let id = nanoid_21();
    tx.execute(
        "INSERT INTO register_incidents (
            id, tenant_id, site_id, kind, reason, product_id, product_name,
            shelf_price, system_price, note, reported_by, cash_session_id,
            status, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'open', ?13, ?13)",
        params![
            id,
            tenant_id,
            site_id,
            input.kind,
            reason,
            product.as_ref().map(|(pid, _, _)| pid.as_str()),
            product.as_ref().map(|(_, name, _)| name.as_str()),
            shelf_price,
            product.as_ref().map(|(_, _, price)| *price),
            note,
            user_id,
            cash_session_id,
            now_iso,
        ],
    )?;

    tx.commit()?;
    Ok(id)
}

pub fn list_open_register_incidents(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
) -> Result<Vec<RegisterIncidentRowDto>, DbError> {
    let mut rows: Vec<RegisterIncidentRowDto> = if let Some(sid) = site_id {
        let mut stmt = conn.prepare_cached(
            "SELECT ri.id, ri.site_id, s.name, ri.kind, ri.reason,
                    ri.product_id, ri.product_name, ri.shelf_price, ri.system_price,
                    ri.note, ri.reported_by, u.name,
                    strftime('%Y-%m-%dT%H:%M:%fZ', ri.created_at) AS created_instant
             FROM register_incidents ri
             INNER JOIN sites s ON s.id = ri.site_id
             INNER JOIN users u ON u.id = ri.reported_by
             WHERE ri.tenant_id = ?1 AND ri.status = 'open' AND ri.site_id = ?2
             ORDER BY created_instant DESC",
        )?;
        stmt.query_map(params![tenant_id, sid], map_incident_row)?
            .collect::<Result<Vec<_>, _>>()?
    } else {
        let mut stmt = conn.prepare_cached(
            "SELECT ri.id, ri.site_id, s.name, ri.kind, ri.reason,
                    ri.product_id, ri.product_name, ri.shelf_price, ri.system_price,
                    ri.note, ri.reported_by, u.name,
                    strftime('%Y-%m-%dT%H:%M:%fZ', ri.created_at) AS created_instant
             FROM register_incidents ri
             INNER JOIN sites s ON s.id = ri.site_id
             INNER JOIN users u ON u.id = ri.reported_by
             WHERE ri.tenant_id = ?1 AND ri.status = 'open'
             ORDER BY created_instant DESC",
        )?;
        stmt.query_map(params![tenant_id], map_incident_row)?
            .collect::<Result<Vec<_>, _>>()?
    };

    let product_ids: Vec<String> = rows.iter().filter_map(|r| r.product_id.clone()).collect();
    let balances = select_site_balances(conn, tenant_id, &product_ids)?;
    for row in &mut rows {
        if let Some(ref pid) = row.product_id
            && let Some(entries) = balances.get(pid)
        {
            row.stock_by_site = entries
                .iter()
                .filter(|(_, active)| *active)
                .map(|(dto, _)| dto.clone())
                .collect();
        }
    }
    Ok(rows)
}

fn map_incident_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RegisterIncidentRowDto> {
    Ok(RegisterIncidentRowDto {
        id: r.get(0)?,
        site_id: r.get(1)?,
        site_name: r.get(2)?,
        kind: r.get(3)?,
        reason: r.get(4)?,
        product_id: r.get(5)?,
        product_name: r.get(6)?,
        shelf_price: r.get(7)?,
        system_price: r.get(8)?,
        note: r.get(9)?,
        reported_by: r.get(10)?,
        reported_by_name: r.get(11)?,
        created_at: r.get(12)?,
        stock_by_site: Vec::new(),
    })
}

pub fn resolve_register_incident_tx(
    conn: &mut Connection,
    tenant_id: &str,
    user_id: &str,
    id: &str,
    note: Option<&str>,
) -> Result<String, RegisterIncidentError> {
    let now_iso = now_iso_utc();
    let clean_note = note
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let updated = tx.execute(
        "UPDATE register_incidents
         SET status = 'resolved',
             resolved_at = ?1,
             resolved_by = ?2,
             resolution_note = ?3,
             updated_at = ?1
         WHERE id = ?4 AND tenant_id = ?5 AND status = 'open'",
        params![now_iso, user_id, clean_note, id, tenant_id],
    )?;
    if updated == 0 {
        return Err(RegisterIncidentError::NotFound(
            "Incident not found or already resolved".to_string(),
        ));
    }
    tx.commit()?;
    Ok(id.to_string())
}

pub fn get_product_site_stock(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
) -> Result<ProductSiteStockDto, RegisterIncidentError> {
    find_tenant_product(conn, tenant_id, product_id)?;
    let balances = select_site_balances(conn, tenant_id, &[product_id.to_string()])?;
    let site_name: String = conn
        .prepare_cached("SELECT name FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1")?
        .query_row(params![site_id, tenant_id], |r| r.get(0))
        .optional()?
        .unwrap_or_default();

    let entries = balances.get(product_id).map(Vec::as_slice).unwrap_or(&[]);
    let on_hand = entries
        .iter()
        .find(|(b, _)| b.site_id == site_id)
        .map_or(0.0, |(b, _)| b.on_hand);
    let mut other_sites: Vec<SiteStockDto> = entries
        .iter()
        .filter(|(b, active)| *active && b.site_id != site_id && b.on_hand > 0.0)
        .map(|(b, _)| b.clone())
        .collect();
    other_sites.sort_by(|a, b| {
        b.on_hand
            .partial_cmp(&a.on_hand)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    Ok(ProductSiteStockDto {
        site_id: site_id.to_string(),
        site_name,
        on_hand,
        other_sites,
    })
}

pub fn get_latest_register_incident_today(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Option<LatestRegisterIncidentDto>, RegisterIncidentError> {
    let (day_start, day_end) = business_day_window(conn, tenant_id)?;
    let day_prefix = day_start.get(..10).unwrap_or(&day_start);
    let mut stmt = conn.prepare_cached(
        "SELECT ri.id, ri.kind, ri.product_name, ri.note,
                strftime('%Y-%m-%dT%H:%M:%fZ', ri.created_at) AS created_instant,
                cs.register_name
         FROM register_incidents ri
         LEFT JOIN cash_sessions cs ON cs.id = ri.cash_session_id
         WHERE ri.tenant_id = ?1
           AND ri.site_id = ?2
           AND ri.created_at >= ?3
           AND ri.created_at < ?4
           AND strftime('%Y-%m-%dT%H:%M:%fZ', ri.created_at) >= ?5
           AND strftime('%Y-%m-%dT%H:%M:%fZ', ri.created_at) < ?4
         ORDER BY created_instant DESC, ri.rowid DESC
         LIMIT 1",
    )?;
    let row = stmt
        .query_row(
            params![tenant_id, site_id, day_prefix, day_end, day_start],
            |r| {
                Ok(LatestRegisterIncidentDto {
                    id: r.get(0)?,
                    kind: r.get(1)?,
                    product_name: r.get(2)?,
                    note: r.get(3)?,
                    created_at: r.get(4)?,
                    register_name: r.get(5)?,
                })
            },
        )
        .optional()?;
    Ok(row)
}
