//! Normalized restaurant table service state, waiter markers, and non-fiscal
//! precheck (precuenta) queries and commands.
//!
//! Mirrors `packages/server/src/trpc/routers/restaurantServices.ts`,
//! `packages/server/src/application/restaurant/service-lifecycle.ts`, and
//! `packages/server/src/services/restaurant/precheck.ts`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::money::round_money;
use crate::peripherals::{ReceiptDocument, ReceiptLine, build_escpos_bytes};
use crate::{DbError, nanoid_21, now_iso_utc};

pub const RESTAURANT_MAX_OPEN_CHECKS: i64 = 100;
pub const RESTAURANT_MAX_ACTIVE_DINERS: i64 = 200;
pub const RESTAURANT_MAX_OPEN_LINES: i64 = 1_000;
pub const RESTAURANT_MAX_OPEN_ROUNDS: i64 = 1_000;
pub const RESTAURANT_MAX_OPEN_MODIFIERS: i64 = 4_000;
pub const PENDING_ROUND_TTL_MS: i64 = 5 * 60_000;
pub const DEFAULT_PRECHECK_TIP_PERCENT: f64 = 10.0;

#[derive(Debug)]
pub enum RestaurantServiceError {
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

impl From<DbError> for RestaurantServiceError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for RestaurantServiceError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

fn deserialize_whole_i64<'de, D: Deserializer<'de>>(d: D) -> Result<i64, D::Error> {
    let val = Value::deserialize(d)?;
    match val {
        Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                return Ok(i);
            }
            if let Some(f) = n.as_f64()
                && f.is_finite()
                && f.fract() == 0.0
                && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&f)
            {
                return Ok(f as i64);
            }
            Err(serde::de::Error::custom("expected integer"))
        }
        _ => Err(serde::de::Error::custom("expected integer")),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRoundEntry {
    #[serde(deserialize_with = "deserialize_whole_i64")]
    pub items: i64,
    pub since: String,
    pub seen_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableProjectionSummary {
    pub id: String,
    pub site_id: String,
    pub name: String,
    pub seat_count: Option<i64>,
    pub is_active: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantServiceRow {
    pub id: String,
    pub tenant_id: String,
    pub site_id: String,
    pub table_id: String,
    pub status: String,
    pub guest_count: Option<i64>,
    pub opened_by: String,
    pub opened_at: String,
    pub closed_by: Option<String>,
    pub closed_at: Option<String>,
    pub bill_requested_at: Option<String>,
    pub bill_requested_by: Option<String>,
    pub pending_rounds: Option<HashMap<String, PendingRoundEntry>>,
    pub version: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableArrivedReservation {
    pub id: String,
    pub version: i64,
    pub guest_name: String,
    pub party_size: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantDinerRow {
    pub id: String,
    pub tenant_id: String,
    pub service_id: String,
    pub label: Option<String>,
    pub seat_number: Option<i64>,
    pub is_active: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantCourseRow {
    pub id: String,
    pub tenant_id: String,
    pub check_id: String,
    pub course_key: String,
    pub name: String,
    pub position: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantRoundRow {
    pub id: String,
    pub tenant_id: String,
    pub check_id: String,
    pub sequence: i64,
    pub label: Option<String>,
    pub status: String,
    pub submitted_by: String,
    pub submitted_at: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantLineModifierRow {
    pub id: String,
    pub tenant_id: String,
    pub check_line_id: String,
    pub name: String,
    pub quantity: i64,
    pub unit_price_delta: f64,
    pub position: i64,
    pub catalog_id: Option<String>,
    pub catalog_version: Option<i64>,
    pub group_id: Option<String>,
    pub group_kind: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableCheckLineProjection {
    pub id: String,
    pub check_id: String,
    pub sale_item_id: String,
    pub round_id: Option<String>,
    pub course_id: Option<String>,
    pub diner_id: Option<String>,
    pub product_id: String,
    pub product_name: String,
    pub quantity: f64,
    pub total: f64,
    pub notes: Option<String>,
    pub modifiers: Vec<RestaurantLineModifierRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableCheckProjection {
    pub id: String,
    pub sale_id: String,
    pub label: Option<String>,
    pub status: String,
    pub version: i64,
    pub opened_at: String,
    pub sale_number: String,
    pub total: f64,
    pub suspended_at: Option<String>,
    pub courses: Vec<RestaurantCourseRow>,
    pub rounds: Vec<RestaurantRoundRow>,
    pub lines: Vec<TableCheckLineProjection>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantTableStateResponse {
    pub table: TableProjectionSummary,
    pub service: Option<RestaurantServiceRow>,
    pub reservation: Option<TableArrivedReservation>,
    pub diners: Vec<RestaurantDinerRow>,
    pub checks: Vec<TableCheckProjection>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBillRequestedResult {
    pub service_id: String,
    pub bill_requested_at: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrecheckModifierItem {
    pub name: String,
    pub quantity: i64,
    pub unit_price_delta: f64,
    pub group_kind: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrecheckLineItem {
    pub sale_item_id: String,
    pub product_name: String,
    pub quantity: f64,
    pub unit_price: f64,
    pub total: f64,
    pub seat_number: Option<i64>,
    pub modifiers: Vec<PrecheckModifierItem>,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EscPosReceiptLine {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub align: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bold: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub double_height: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EscPosReceiptDocument {
    pub lines: Vec<EscPosReceiptLine>,
    pub cut: bool,
    pub kick_drawer: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantPrecheckDocument {
    pub is_fiscal_document: bool,
    pub tenant_name: String,
    pub site_name: String,
    pub table_id: String,
    pub table_name: String,
    pub check_id: Option<String>,
    pub check_label: Option<String>,
    pub sale_numbers: Vec<String>,
    pub waiter_name: Option<String>,
    pub currency_code: String,
    pub generated_at: String,
    pub items: Vec<PrecheckLineItem>,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub discount_amount: f64,
    pub service_charge_amount: f64,
    pub base_total: f64,
    pub tip_percent: f64,
    pub suggested_tip_amount: f64,
    pub total_with_tip: f64,
    pub voluntary_tip_notice_es: String,
    pub voluntary_tip_notice_en: String,
    pub escpos_document: EscPosReceiptDocument,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrintPrecheckResult {
    pub precheck: RestaurantPrecheckDocument,
    pub printed_via: &'static str,
    pub outbox_id: Option<String>,
}

fn parse_service_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RestaurantServiceRow> {
    let raw_pending: Option<String> = r.get(12)?;
    let pending_rounds = match raw_pending {
        Some(s) => Some(serde_json::from_str(&s).map_err(|err| {
            rusqlite::Error::FromSqlConversionFailure(
                12,
                rusqlite::types::Type::Text,
                Box::new(err),
            )
        })?),
        None => None,
    };
    Ok(RestaurantServiceRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        table_id: r.get(3)?,
        status: r.get(4)?,
        guest_count: r.get(5)?,
        opened_by: r.get(6)?,
        opened_at: r.get(7)?,
        closed_by: r.get(8)?,
        closed_at: r.get(9)?,
        bill_requested_at: r.get(10)?,
        bill_requested_by: r.get(11)?,
        pending_rounds,
        version: r.get(13)?,
        created_at: r.get(14)?,
        updated_at: r.get(15)?,
    })
}

fn find_open_service(
    conn: &Connection,
    tenant_id: &str,
    table_id: &str,
) -> Result<Option<RestaurantServiceRow>, DbError> {
    conn.query_row(
        "SELECT id, tenant_id, site_id, table_id, status, guest_count,
                opened_by, opened_at, closed_by, closed_at,
                bill_requested_at, bill_requested_by, pending_rounds,
                version, created_at, updated_at
         FROM restaurant_services
         WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
         LIMIT 1",
        params![tenant_id, table_id],
        parse_service_row,
    )
    .optional()
    .map_err(DbError::from)
}

fn find_active_table_and_open_service(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    table_id: &str,
) -> Result<(TableProjectionSummary, Option<RestaurantServiceRow>), RestaurantServiceError> {
    let has_site = site_id.is_some();
    let site_val = site_id.unwrap_or("");
    let table: Option<TableProjectionSummary> = conn
        .query_row(
            "SELECT id, site_id, name, seat_count, is_active
             FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1
               AND (?3 = 0 OR site_id = ?4)
             LIMIT 1",
            params![table_id, tenant_id, if has_site { 1 } else { 0 }, site_val],
            |r| {
                Ok(TableProjectionSummary {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    name: r.get(2)?,
                    seat_count: r.get(3)?,
                    is_active: r.get::<_, i64>(4)? != 0,
                })
            },
        )
        .optional()?;
    let Some(table) = table else {
        return Err(RestaurantServiceError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found for this tenant",
        });
    };
    let service = find_open_service(conn, tenant_id, &table.id)?;
    if let Some(ref svc) = service
        && svc.site_id != table.site_id
    {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_STATE_INVALID",
            message: "Restaurant service site does not match its physical table",
            details: None,
        });
    }
    Ok((table, service))
}

fn assert_no_unnormalized_drafts(
    conn: &Connection,
    tenant_id: &str,
    table_id: &str,
) -> Result<(), RestaurantServiceError> {
    let unnormalized: Option<String> = conn
        .query_row(
            "SELECT s.id
             FROM sales s
             LEFT JOIN restaurant_checks rc
               ON rc.sale_id = s.id AND rc.tenant_id = ?1
             WHERE s.tenant_id = ?1
               AND s.table_id = ?2
               AND s.status = 'draft'
               AND rc.id IS NULL
             LIMIT 1",
            params![tenant_id, table_id],
            |r| r.get(0),
        )
        .optional()?;
    if unnormalized.is_some() {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_STATE_INVALID",
            message: "A table draft is not represented by the restaurant service graph",
            details: Some(json!({ "tableId": table_id })),
        });
    }
    Ok(())
}

pub fn restaurant_modifier_amount(modifiers: &[RestaurantLineModifierRow]) -> f64 {
    modifiers.iter().fold(0.0, |sum, m| {
        round_money(sum + (m.quantity as f64) * round_money(m.unit_price_delta))
    })
}

pub fn get_table_state(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    table_id: &str,
) -> Result<RestaurantTableStateResponse, RestaurantServiceError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let (table, service_opt) =
        find_active_table_and_open_service(&tx, tenant_id, site_id, table_id)?;
    assert_no_unnormalized_drafts(&tx, tenant_id, &table.id)?;

    let reservation: Option<TableArrivedReservation> = tx
        .query_row(
            "SELECT id, version, guest_name, party_size
             FROM restaurant_reservations
             WHERE tenant_id = ?1 AND site_id = ?2 AND table_id = ?3 AND status = 'arrived'
             LIMIT 1",
            params![tenant_id, table.site_id, table.id],
            |r| {
                Ok(TableArrivedReservation {
                    id: r.get(0)?,
                    version: r.get(1)?,
                    guest_name: r.get(2)?,
                    party_size: r.get(3)?,
                })
            },
        )
        .optional()?;

    let Some(service) = service_opt else {
        tx.commit()?;
        return Ok(RestaurantTableStateResponse {
            table,
            service: None,
            reservation,
            diners: Vec::new(),
            checks: Vec::new(),
        });
    };

    let open_check_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_checks
         WHERE tenant_id = ?1 AND service_id = ?2 AND status = 'open'",
        params![tenant_id, service.id],
        |r| r.get(0),
    )?;
    if open_check_count > RESTAURANT_MAX_OPEN_CHECKS {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_LIMIT_REACHED",
            message: "Restaurant service exceeds the safe open-check projection limit",
            details: Some(json!({
                "openCheckCount": open_check_count,
                "maximumOpenChecks": RESTAURANT_MAX_OPEN_CHECKS,
            })),
        });
    }

    struct RawCheck {
        id: String,
        sale_id: String,
        label: Option<String>,
        status: String,
        version: i64,
        opened_at: String,
        sale_number: String,
        sale_status: String,
        sale_table_id: Option<String>,
        sale_cash_session_id: Option<String>,
        cash_session_site_id: Option<String>,
        total: f64,
        suspended_at: Option<String>,
    }
    let checks: Vec<RawCheck> = {
        let mut stmt = tx.prepare(
            "SELECT rc.id, rc.sale_id, rc.label, rc.status, rc.version, rc.opened_at,
                    s.sale_number, s.status, s.table_id, s.cash_session_id, cs.site_id,
                    s.total, s.suspended_at
             FROM restaurant_checks rc
             INNER JOIN sales s
               ON s.id = rc.sale_id AND s.tenant_id = ?1
             LEFT JOIN cash_sessions cs
               ON cs.id = s.cash_session_id AND cs.tenant_id = ?1
             WHERE rc.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'
             ORDER BY rc.opened_at ASC, rc.id ASC",
        )?;
        stmt.query_map(params![tenant_id, service.id], |r| {
            Ok(RawCheck {
                id: r.get(0)?,
                sale_id: r.get(1)?,
                label: r.get(2)?,
                status: r.get(3)?,
                version: r.get(4)?,
                opened_at: r.get(5)?,
                sale_number: r.get(6)?,
                sale_status: r.get(7)?,
                sale_table_id: r.get(8)?,
                sale_cash_session_id: r.get(9)?,
                cash_session_site_id: r.get(10)?,
                total: r.get(11)?,
                suspended_at: r.get(12)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let active_diner_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_diners
         WHERE tenant_id = ?1 AND service_id = ?2 AND is_active = 1",
        params![tenant_id, service.id],
        |r| r.get(0),
    )?;
    if active_diner_count > RESTAURANT_MAX_ACTIVE_DINERS {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_LIMIT_REACHED",
            message: "Restaurant service exceeds the safe active-diner projection limit",
            details: Some(json!({
                "activeDinerCount": active_diner_count,
                "maximumActiveDiners": RESTAURANT_MAX_ACTIVE_DINERS,
            })),
        });
    }

    let diners: Vec<RestaurantDinerRow> = {
        let mut stmt = tx.prepare(
            "SELECT id, tenant_id, service_id, label, seat_number, is_active, created_at, updated_at
             FROM restaurant_diners
             WHERE tenant_id = ?1 AND service_id = ?2 AND is_active = 1
             ORDER BY seat_number ASC, id ASC",
        )?;
        stmt.query_map(params![tenant_id, service.id], |r| {
            Ok(RestaurantDinerRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                service_id: r.get(2)?,
                label: r.get(3)?,
                seat_number: r.get(4)?,
                is_active: r.get::<_, i64>(5)? != 0,
                created_at: r.get(6)?,
                updated_at: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let invalid_checks = (checks.len() as i64) != open_check_count
        || checks.is_empty()
        || (diners.len() as i64) != active_diner_count
        || checks.iter().any(|c| {
            c.sale_status != "draft"
                || c.sale_table_id.as_deref() != Some(table.id.as_str())
                || (c.sale_cash_session_id.is_some()
                    && c.cash_session_site_id.as_deref() != Some(table.site_id.as_str()))
        })
        || service.guest_count.is_some_and(|gc| {
            (diners.len() as i64) > gc
                || diners.iter().any(|d| d.seat_number.is_some_and(|s| s > gc))
        });
    if invalid_checks {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_STATE_INVALID",
            message: "Restaurant service lifecycle does not match its sale and diner projection",
            details: None,
        });
    }

    let check_ids: Vec<String> = checks.iter().map(|c| c.id.clone()).collect();
    let check_sale_ids: Vec<String> = checks.iter().map(|c| c.sale_id.clone()).collect();
    let ph_checks = (0..check_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut check_params: Vec<rusqlite::types::Value> = Vec::with_capacity(check_ids.len() + 1);
    check_params.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    for cid in &check_ids {
        check_params.push(rusqlite::types::Value::Text(cid.clone()));
    }

    let ph_sales = (0..check_sale_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut sale_params: Vec<rusqlite::types::Value> = Vec::with_capacity(check_sale_ids.len() + 1);
    sale_params.push(rusqlite::types::Value::Text(tenant_id.to_string()));
    for sid in &check_sale_ids {
        sale_params.push(rusqlite::types::Value::Text(sid.clone()));
    }

    let expected_sale_item_count: i64 = tx.query_row(
        &format!(
            "SELECT COUNT(*) FROM sale_items si
             INNER JOIN sales s ON s.id = si.sale_id AND s.tenant_id = ?1
             WHERE si.sale_id IN ({ph_sales})"
        ),
        rusqlite::params_from_iter(sale_params),
        |r| r.get(0),
    )?;
    let expected_line_count: i64 = tx.query_row(
        &format!(
            "SELECT COUNT(*) FROM restaurant_check_lines
             WHERE tenant_id = ?1 AND check_id IN ({ph_checks})"
        ),
        rusqlite::params_from_iter(check_params.clone()),
        |r| r.get(0),
    )?;
    let expected_round_count: i64 = tx.query_row(
        &format!(
            "SELECT COUNT(*) FROM restaurant_rounds
             WHERE tenant_id = ?1 AND check_id IN ({ph_checks})"
        ),
        rusqlite::params_from_iter(check_params.clone()),
        |r| r.get(0),
    )?;
    let expected_modifier_count: i64 = tx.query_row(
        &format!(
            "SELECT COUNT(*) FROM restaurant_line_modifiers m
             INNER JOIN restaurant_check_lines cl
               ON cl.id = m.check_line_id AND cl.tenant_id = ?1
             WHERE m.tenant_id = ?1 AND cl.check_id IN ({ph_checks})"
        ),
        rusqlite::params_from_iter(check_params.clone()),
        |r| r.get(0),
    )?;
    if expected_line_count > RESTAURANT_MAX_OPEN_LINES
        || expected_round_count > RESTAURANT_MAX_OPEN_ROUNDS
        || expected_modifier_count > RESTAURANT_MAX_OPEN_MODIFIERS
    {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_LIMIT_REACHED",
            message: "Restaurant service exceeds its safe table-state projection limit",
            details: Some(json!({
                "openLineCount": expected_line_count,
                "maximumOpenLines": RESTAURANT_MAX_OPEN_LINES,
                "openRoundCount": expected_round_count,
                "maximumOpenRounds": RESTAURANT_MAX_OPEN_ROUNDS,
                "openModifierCount": expected_modifier_count,
                "maximumOpenModifiers": RESTAURANT_MAX_OPEN_MODIFIERS,
            })),
        });
    }

    let courses: Vec<RestaurantCourseRow> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT id, tenant_id, check_id, course_key, name, position, created_at
             FROM restaurant_courses
             WHERE tenant_id = ?1 AND check_id IN ({ph_checks})
             ORDER BY position ASC, id ASC"
        ))?;
        stmt.query_map(rusqlite::params_from_iter(check_params.clone()), |r| {
            Ok(RestaurantCourseRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                check_id: r.get(2)?,
                course_key: r.get(3)?,
                name: r.get(4)?,
                position: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let rounds: Vec<RestaurantRoundRow> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT id, tenant_id, check_id, sequence, label, status,
                    submitted_by, submitted_at, created_at
             FROM restaurant_rounds
             WHERE tenant_id = ?1 AND check_id IN ({ph_checks})
             ORDER BY sequence ASC, id ASC"
        ))?;
        stmt.query_map(rusqlite::params_from_iter(check_params.clone()), |r| {
            Ok(RestaurantRoundRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                check_id: r.get(2)?,
                sequence: r.get(3)?,
                label: r.get(4)?,
                status: r.get(5)?,
                submitted_by: r.get(6)?,
                submitted_at: r.get(7)?,
                created_at: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    struct RawLine {
        id: String,
        check_id: String,
        sale_item_id: String,
        round_id: Option<String>,
        course_id: Option<String>,
        diner_id: Option<String>,
        product_id: String,
        current_product_id: Option<String>,
        product_name_snapshot: Option<String>,
        current_product_name: Option<String>,
        quantity: f64,
        total: f64,
        notes: Option<String>,
        restaurant_modifier_amount: f64,
    }
    let lines: Vec<RawLine> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT cl.id, cl.check_id, cl.sale_item_id, cl.round_id, cl.course_id, cl.diner_id,
                    si.product_id, p.id, si.product_name_snapshot, p.name,
                    si.quantity, si.total, si.notes, si.restaurant_modifier_amount
             FROM restaurant_check_lines cl
             INNER JOIN restaurant_checks rc
               ON rc.id = cl.check_id AND rc.tenant_id = ?1
             INNER JOIN sale_items si
               ON si.id = cl.sale_item_id AND si.sale_id = rc.sale_id
             INNER JOIN sales s
               ON s.id = si.sale_id AND s.tenant_id = ?1
             LEFT JOIN products p
               ON p.id = si.product_id AND p.tenant_id = ?1
             WHERE cl.tenant_id = ?1 AND cl.check_id IN ({ph_checks})
             ORDER BY cl.created_at ASC, cl.id ASC"
        ))?;
        stmt.query_map(rusqlite::params_from_iter(check_params), |r| {
            Ok(RawLine {
                id: r.get(0)?,
                check_id: r.get(1)?,
                sale_item_id: r.get(2)?,
                round_id: r.get(3)?,
                course_id: r.get(4)?,
                diner_id: r.get(5)?,
                product_id: r.get(6)?,
                current_product_id: r.get(7)?,
                product_name_snapshot: r.get(8)?,
                current_product_name: r.get(9)?,
                quantity: r.get(10)?,
                total: r.get(11)?,
                notes: r.get(12)?,
                restaurant_modifier_amount: r.get::<_, Option<f64>>(13)?.unwrap_or(0.0),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    if expected_line_count != expected_sale_item_count
        || expected_line_count != (lines.len() as i64)
    {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_STATE_INVALID",
            message: "Restaurant line metadata does not cover its tenant-scoped check sale",
            details: None,
        });
    }

    let modifiers: Vec<RestaurantLineModifierRow> = if lines.is_empty() {
        Vec::new()
    } else {
        let ph_lines = (0..lines.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut line_params: Vec<rusqlite::types::Value> = Vec::with_capacity(lines.len() + 1);
        line_params.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        for l in &lines {
            line_params.push(rusqlite::types::Value::Text(l.id.clone()));
        }
        let mut stmt = tx.prepare(&format!(
            "SELECT id, tenant_id, check_line_id, name, quantity, unit_price_delta,
                    position, catalog_id, catalog_version, group_id, group_kind, created_at
             FROM restaurant_line_modifiers
             WHERE tenant_id = ?1 AND check_line_id IN ({ph_lines})
             ORDER BY position ASC, id ASC"
        ))?;
        stmt.query_map(rusqlite::params_from_iter(line_params), |r| {
            Ok(RestaurantLineModifierRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                check_line_id: r.get(2)?,
                name: r.get(3)?,
                quantity: r.get(4)?,
                unit_price_delta: r.get(5)?,
                position: r.get(6)?,
                catalog_id: r.get(7)?,
                catalog_version: r.get(8)?,
                group_id: r.get(9)?,
                group_kind: r.get(10)?,
                created_at: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    if expected_round_count != (rounds.len() as i64)
        || expected_modifier_count != (modifiers.len() as i64)
    {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_STATE_INVALID",
            message: "Restaurant round or modifier metadata is incomplete for this service",
            details: None,
        });
    }

    let course_check: HashMap<&str, &str> = courses
        .iter()
        .map(|c| (c.id.as_str(), c.check_id.as_str()))
        .collect();
    let round_check: HashMap<&str, &str> = rounds
        .iter()
        .map(|r| (r.id.as_str(), r.check_id.as_str()))
        .collect();
    let active_diner_ids: HashSet<&str> = diners.iter().map(|d| d.id.as_str()).collect();
    for line in &lines {
        if line.current_product_id.as_deref() != Some(line.product_id.as_str()) {
            return Err(RestaurantServiceError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "Restaurant line references metadata outside its tenant-scoped aggregate",
                details: None,
            });
        }
        if let Some(ref cid) = line.course_id
            && course_check.get(cid.as_str()).copied() != Some(line.check_id.as_str())
        {
            return Err(RestaurantServiceError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "Restaurant line references metadata outside its tenant-scoped aggregate",
                details: None,
            });
        }
        if let Some(ref rid) = line.round_id
            && round_check.get(rid.as_str()).copied() != Some(line.check_id.as_str())
        {
            return Err(RestaurantServiceError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "Restaurant line references metadata outside its tenant-scoped aggregate",
                details: None,
            });
        }
        if let Some(ref did) = line.diner_id
            && !active_diner_ids.contains(did.as_str())
        {
            return Err(RestaurantServiceError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "Restaurant line references metadata outside its tenant-scoped aggregate",
                details: None,
            });
        }
    }

    let mut mods_by_line: HashMap<String, Vec<RestaurantLineModifierRow>> = HashMap::new();
    for m in modifiers {
        mods_by_line
            .entry(m.check_line_id.clone())
            .or_default()
            .push(m);
    }
    for line in &lines {
        let line_mods = mods_by_line.get(&line.id).map(Vec::as_slice).unwrap_or(&[]);
        if round_money(line.restaurant_modifier_amount) != restaurant_modifier_amount(line_mods) {
            return Err(RestaurantServiceError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "Restaurant modifier snapshots do not match the frozen sale amounts",
                details: None,
            });
        }
    }

    let mut courses_by_check: HashMap<String, Vec<RestaurantCourseRow>> = HashMap::new();
    for c in courses {
        courses_by_check
            .entry(c.check_id.clone())
            .or_default()
            .push(c);
    }
    let mut rounds_by_check: HashMap<String, Vec<RestaurantRoundRow>> = HashMap::new();
    for r in rounds {
        rounds_by_check
            .entry(r.check_id.clone())
            .or_default()
            .push(r);
    }
    let mut lines_by_check: HashMap<String, Vec<TableCheckLineProjection>> = HashMap::new();
    for l in lines {
        let line_mods = mods_by_line.remove(&l.id).unwrap_or_default();
        let product_name = l
            .product_name_snapshot
            .or(l.current_product_name)
            .unwrap_or_else(|| l.product_id.clone());
        lines_by_check
            .entry(l.check_id.clone())
            .or_default()
            .push(TableCheckLineProjection {
                id: l.id,
                check_id: l.check_id,
                sale_item_id: l.sale_item_id,
                round_id: l.round_id,
                course_id: l.course_id,
                diner_id: l.diner_id,
                product_id: l.product_id,
                product_name,
                quantity: l.quantity,
                total: l.total,
                notes: l.notes,
                modifiers: line_mods,
            });
    }

    let check_projections: Vec<TableCheckProjection> = checks
        .into_iter()
        .map(|c| TableCheckProjection {
            courses: courses_by_check.remove(&c.id).unwrap_or_default(),
            rounds: rounds_by_check.remove(&c.id).unwrap_or_default(),
            lines: lines_by_check.remove(&c.id).unwrap_or_default(),
            id: c.id,
            sale_id: c.sale_id,
            label: c.label,
            status: c.status,
            version: c.version,
            opened_at: c.opened_at,
            sale_number: c.sale_number,
            total: c.total,
            suspended_at: c.suspended_at,
        })
        .collect();

    tx.commit()?;
    Ok(RestaurantTableStateResponse {
        table,
        service: Some(service),
        reservation,
        diners,
        checks: check_projections,
    })
}

pub fn set_bill_requested_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: Option<&str>,
    actor_id: &str,
    table_id: &str,
    requested: bool,
) -> Result<SetBillRequestedResult, RestaurantServiceError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (table, service_opt) =
        find_active_table_and_open_service(&tx, tenant_id, site_id, table_id)?;
    let Some(service) = service_opt else {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_NOT_OPEN",
            message: "The table has no open service to mark",
            details: None,
        });
    };
    if service.bill_requested_at.is_some() == requested {
        tx.commit()?;
        return Ok(SetBillRequestedResult {
            service_id: service.id,
            bill_requested_at: service.bill_requested_at,
        });
    }

    let now = now_iso_utc();
    let next_at = if requested { Some(now.clone()) } else { None };
    let next_by = if requested {
        Some(actor_id.to_string())
    } else {
        None
    };
    let changed = tx.execute(
        "UPDATE restaurant_services
         SET bill_requested_at = ?1, bill_requested_by = ?2,
             version = ?3, updated_at = ?4
         WHERE id = ?5 AND tenant_id = ?6 AND status = 'open' AND version = ?7",
        params![
            next_at,
            next_by,
            service.version + 1,
            now,
            service.id,
            tenant_id,
            service.version,
        ],
    )?;
    if changed != 1 {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_STATE_INVALID",
            message: "Restaurant service changed while its bill request was being saved",
            details: None,
        });
    }

    let before_val = json!({
        "billRequestedAt": service.bill_requested_at,
        "billRequestedBy": service.bill_requested_by,
    });
    let after_val = json!({
        "billRequestedAt": next_at,
        "billRequestedBy": next_by,
    });
    let meta_val = json!({ "siteId": table.site_id, "tableId": table.id });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: if requested {
                "restaurant_service.bill_requested"
            } else {
                "restaurant_service.bill_request_cleared"
            },
            resource_type: "restaurant_service",
            resource_id: &service.id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(SetBillRequestedResult {
        service_id: service.id,
        bill_requested_at: next_at,
    })
}

pub fn set_pending_round_tx(
    conn: &mut Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    actor_id: &str,
    table_id: &str,
    item_count: i64,
) -> Result<bool, RestaurantServiceError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let (_table, service_opt) =
        find_active_table_and_open_service(&tx, tenant_id, site_id, table_id)?;
    let Some(service) = service_opt else {
        tx.commit()?;
        return Ok(false);
    };

    let now_dt = Utc::now();
    let now_ms = now_dt.timestamp_millis();
    let now_iso = now_iso_utc();
    let mut next: HashMap<String, PendingRoundEntry> = service
        .pending_rounds
        .unwrap_or_default()
        .into_iter()
        .filter(|(_, entry)| {
            DateTime::parse_from_rfc3339(&entry.seen_at)
                .map(|dt| now_ms - dt.timestamp_millis() < PENDING_ROUND_TTL_MS)
                .unwrap_or(false)
        })
        .collect();
    let previous = next.remove(actor_id);
    if item_count > 0 {
        let since = previous.map(|p| p.since).unwrap_or_else(|| now_iso.clone());
        next.insert(
            actor_id.to_string(),
            PendingRoundEntry {
                items: item_count,
                since,
                seen_at: now_iso,
            },
        );
    }
    let remaining = !next.is_empty();
    let serialized = if remaining {
        Some(serde_json::to_string(&next).expect("pending_rounds serializes"))
    } else {
        None
    };
    tx.execute(
        "UPDATE restaurant_services SET pending_rounds = ?1
         WHERE id = ?2 AND tenant_id = ?3",
        params![serialized, service.id, tenant_id],
    )?;
    tx.commit()?;
    Ok(remaining)
}

fn format_money_simple(amount: f64, currency_code: &str) -> String {
    let rounded = round_money(amount);
    let zero_dec = matches!(currency_code, "COP" | "CLP" | "PYG");
    let negative = rounded < 0.0;
    let abs = rounded.abs();
    let (int_part, frac_part) = if zero_dec {
        (abs.round() as i64, None)
    } else {
        let total_cents = (abs * 100.0).round() as i64;
        (total_cents / 100, Some(total_cents % 100))
    };
    let digits = int_part.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (idx, ch) in digits.chars().rev().enumerate() {
        if idx > 0 && idx % 3 == 0 {
            grouped.push('.');
        }
        grouped.push(ch);
    }
    let grouped: String = grouped.chars().rev().collect();
    let sign = if negative { "-" } else { "" };
    match frac_part {
        Some(cents) => format!("$ {sign}{grouped},{cents:02}"),
        None => format!("$ {sign}{grouped}"),
    }
}

fn build_precheck_escpos_document(doc: &RestaurantPrecheckDocument) -> EscPosReceiptDocument {
    let fmt = |v: f64| format_money_simple(v, &doc.currency_code);
    let mut lines = vec![
        EscPosReceiptLine {
            text: doc.tenant_name.clone(),
            align: Some("center"),
            bold: Some(true),
            double_height: None,
        },
        EscPosReceiptLine {
            text: doc.site_name.clone(),
            align: Some("center"),
            bold: None,
            double_height: None,
        },
        EscPosReceiptLine {
            text: String::new(),
            align: None,
            bold: None,
            double_height: None,
        },
        EscPosReceiptLine {
            text: "PRECUENTA".to_string(),
            align: Some("center"),
            bold: Some(true),
            double_height: Some(true),
        },
        EscPosReceiptLine {
            text: "NO ES FACTURA DE VENTA".to_string(),
            align: Some("center"),
            bold: Some(true),
            double_height: None,
        },
        EscPosReceiptLine {
            text: "--------------------------------".to_string(),
            align: None,
            bold: None,
            double_height: None,
        },
        EscPosReceiptLine {
            text: format!("Mesa: {}", doc.table_name),
            align: None,
            bold: Some(true),
            double_height: None,
        },
        EscPosReceiptLine {
            text: format!("Cuenta: {}", doc.sale_numbers.join(", ")),
            align: None,
            bold: None,
            double_height: None,
        },
    ];
    if let Some(ref lbl) = doc.check_label {
        lines.push(EscPosReceiptLine {
            text: format!("Etiqueta: {lbl}"),
            align: None,
            bold: None,
            double_height: None,
        });
    }
    if let Some(ref w) = doc.waiter_name {
        lines.push(EscPosReceiptLine {
            text: format!("Atendido por: {w}"),
            align: None,
            bold: None,
            double_height: None,
        });
    }
    lines.push(EscPosReceiptLine {
        text: "--------------------------------".to_string(),
        align: None,
        bold: None,
        double_height: None,
    });
    for item in &doc.items {
        lines.push(EscPosReceiptLine {
            text: format!("{} x {}", item.quantity, item.product_name),
            align: None,
            bold: None,
            double_height: None,
        });
        for m in &item.modifiers {
            let prefix = if m.group_kind.as_deref() == Some("without") {
                "sin "
            } else {
                "+ "
            };
            let qty_prefix = if m.quantity > 1 {
                format!("{}x ", m.quantity)
            } else {
                String::new()
            };
            lines.push(EscPosReceiptLine {
                text: format!("  {prefix}{qty_prefix}{}", m.name),
                align: None,
                bold: None,
                double_height: None,
            });
        }
        lines.push(EscPosReceiptLine {
            text: fmt(item.total),
            align: Some("right"),
            bold: None,
            double_height: None,
        });
    }
    lines.push(EscPosReceiptLine {
        text: "--------------------------------".to_string(),
        align: None,
        bold: None,
        double_height: None,
    });
    lines.push(EscPosReceiptLine {
        text: format!("Subtotal: {}", fmt(doc.subtotal)),
        align: Some("right"),
        bold: None,
        double_height: None,
    });
    if doc.tax_amount > 0.0 {
        lines.push(EscPosReceiptLine {
            text: format!("Impuestos: {}", fmt(doc.tax_amount)),
            align: Some("right"),
            bold: None,
            double_height: None,
        });
    }
    if doc.discount_amount > 0.0 {
        lines.push(EscPosReceiptLine {
            text: format!("Descuento: -{}", fmt(doc.discount_amount)),
            align: Some("right"),
            bold: None,
            double_height: None,
        });
    }
    if doc.service_charge_amount > 0.0 {
        lines.push(EscPosReceiptLine {
            text: format!("Servicio: {}", fmt(doc.service_charge_amount)),
            align: Some("right"),
            bold: None,
            double_height: None,
        });
    }
    lines.push(EscPosReceiptLine {
        text: format!("Total consumo: {}", fmt(doc.base_total)),
        align: Some("right"),
        bold: Some(true),
        double_height: None,
    });
    lines.push(EscPosReceiptLine {
        text: format!(
            "Propina voluntaria ({}%): {}",
            doc.tip_percent,
            fmt(doc.suggested_tip_amount)
        ),
        align: Some("right"),
        bold: None,
        double_height: None,
    });
    lines.push(EscPosReceiptLine {
        text: format!("TOTAL SUGERIDO: {}", fmt(doc.total_with_tip)),
        align: Some("right"),
        bold: Some(true),
        double_height: Some(true),
    });
    lines.push(EscPosReceiptLine {
        text: String::new(),
        align: None,
        bold: None,
        double_height: None,
    });
    lines.push(EscPosReceiptLine {
        text: doc.voluntary_tip_notice_es.clone(),
        align: Some("center"),
        bold: None,
        double_height: None,
    });
    lines.push(EscPosReceiptLine {
        text: String::new(),
        align: None,
        bold: None,
        double_height: None,
    });
    lines.push(EscPosReceiptLine {
        text: "Documento informativo - sin validez fiscal".to_string(),
        align: Some("center"),
        bold: None,
        double_height: None,
    });
    lines.push(EscPosReceiptLine {
        text: String::new(),
        align: None,
        bold: None,
        double_height: None,
    });

    EscPosReceiptDocument {
        lines,
        cut: true,
        kick_drawer: false,
    }
}

pub struct PrecheckBuildArgs<'a> {
    pub tenant_id: &'a str,
    pub caller_site_id: Option<&'a str>,
    pub actor_id: &'a str,
    pub table_id: &'a str,
    pub check_id: Option<&'a str>,
    pub tip_percent: f64,
}

pub fn build_restaurant_precheck_snapshot(
    conn: &mut Connection,
    args: &PrecheckBuildArgs<'_>,
) -> Result<RestaurantPrecheckDocument, RestaurantServiceError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    build_restaurant_precheck(&tx, args)
}

pub fn build_restaurant_precheck(
    conn: &Connection,
    args: &PrecheckBuildArgs<'_>,
) -> Result<RestaurantPrecheckDocument, RestaurantServiceError> {
    if args.caller_site_id.is_none() {
        return Err(RestaurantServiceError::NotFound {
            error_code: "RESTAURANT_TABLE_NOT_FOUND",
            message: "Restaurant table was not found at the active site",
        });
    }
    let tip_percent = round_money(args.tip_percent);
    let (table, service_opt) = find_active_table_and_open_service(
        conn,
        args.tenant_id,
        args.caller_site_id,
        args.table_id,
    )?;
    let Some(service) = service_opt else {
        return Err(RestaurantServiceError::Conflict {
            error_code: "RESTAURANT_SERVICE_NOT_OPEN",
            message: "The table has no open service for a precheck",
            details: None,
        });
    };

    struct PrecheckCheckRow {
        id: String,
        label: Option<String>,
        sale_number: String,
        status: String,
        table_id: Option<String>,
        cash_session_id: Option<String>,
        cash_session_site_id: Option<String>,
        subtotal: f64,
        tax_amount: f64,
        discount_amount: f64,
        service_charge_amount: f64,
        currency_code: Option<String>,
    }
    let has_check_filter = args.check_id.is_some();
    let check_filter_val = args.check_id.unwrap_or("");
    let checks: Vec<PrecheckCheckRow> = {
        let mut stmt = conn.prepare(
            "SELECT rc.id, rc.label, s.sale_number, s.status, s.table_id,
                    s.cash_session_id, cs.site_id, s.subtotal, s.tax_amount,
                    s.discount_amount, s.service_charge_amount, s.currency_code
             FROM restaurant_checks rc
             INNER JOIN sales s ON s.id = rc.sale_id AND s.tenant_id = ?1
             LEFT JOIN cash_sessions cs ON cs.id = s.cash_session_id AND cs.tenant_id = ?1
             WHERE rc.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'
               AND (?3 = 0 OR rc.id = ?4)
             ORDER BY rc.opened_at ASC, rc.id ASC",
        )?;
        stmt.query_map(
            params![
                args.tenant_id,
                service.id,
                if has_check_filter { 1 } else { 0 },
                check_filter_val,
            ],
            |r| {
                Ok(PrecheckCheckRow {
                    id: r.get(0)?,
                    label: r.get(1)?,
                    sale_number: r.get(2)?,
                    status: r.get(3)?,
                    table_id: r.get(4)?,
                    cash_session_id: r.get(5)?,
                    cash_session_site_id: r.get(6)?,
                    subtotal: r.get::<_, Option<f64>>(7)?.unwrap_or(0.0),
                    tax_amount: r.get::<_, Option<f64>>(8)?.unwrap_or(0.0),
                    discount_amount: r.get::<_, Option<f64>>(9)?.unwrap_or(0.0),
                    service_charge_amount: r.get::<_, Option<f64>>(10)?.unwrap_or(0.0),
                    currency_code: r.get(11)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?
    };

    if checks.is_empty() {
        return Err(RestaurantServiceError::NotFound {
            error_code: "RESTAURANT_SERVICE_STATE_INVALID",
            message: "No open check was found for this precheck",
        });
    }
    for chk in &checks {
        if chk.status != "draft"
            || chk.table_id.as_deref() != Some(table.id.as_str())
            || (chk.cash_session_id.is_some()
                && chk.cash_session_site_id.as_deref() != Some(table.site_id.as_str()))
        {
            return Err(RestaurantServiceError::Conflict {
                error_code: "RESTAURANT_SERVICE_STATE_INVALID",
                message: "Open restaurant check sale does not match the active table draft state",
                details: None,
            });
        }
    }

    let mut seat_by_diner: HashMap<String, Option<i64>> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT id, seat_number FROM restaurant_diners
             WHERE tenant_id = ?1 AND service_id = ?2",
        )?;
        let rows = stmt.query_map(params![args.tenant_id, service.id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<i64>>(1)?))
        })?;
        for row in rows {
            let (id, seat) = row?;
            seat_by_diner.insert(id, seat);
        }
    }

    let ph_checks = (0..checks.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut check_params: Vec<rusqlite::types::Value> = Vec::with_capacity(checks.len() + 1);
    check_params.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
    for c in &checks {
        check_params.push(rusqlite::types::Value::Text(c.id.clone()));
    }

    struct RawPrecheckLine {
        check_line_id: String,
        sale_item_id: String,
        diner_id: Option<String>,
        product_name_snapshot: Option<String>,
        current_product_name: Option<String>,
        quantity: f64,
        unit_price: f64,
        total: f64,
        notes: Option<String>,
    }
    let line_rows: Vec<RawPrecheckLine> = {
        let mut stmt = conn.prepare(&format!(
            "SELECT cl.id, si.id, cl.diner_id, si.product_name_snapshot, p.name,
                    si.quantity, si.unit_price, si.total, si.notes
             FROM restaurant_check_lines cl
             INNER JOIN restaurant_checks rc
               ON rc.id = cl.check_id AND rc.tenant_id = ?1
             INNER JOIN sales s
               ON s.id = rc.sale_id AND s.tenant_id = ?1
             INNER JOIN sale_items si
               ON si.id = cl.sale_item_id AND si.sale_id = rc.sale_id
             LEFT JOIN products p
               ON p.id = si.product_id AND p.tenant_id = ?1
             WHERE cl.tenant_id = ?1 AND cl.check_id IN ({ph_checks})
             ORDER BY cl.created_at ASC, cl.id ASC"
        ))?;
        stmt.query_map(rusqlite::params_from_iter(check_params), |r| {
            Ok(RawPrecheckLine {
                check_line_id: r.get(0)?,
                sale_item_id: r.get(1)?,
                diner_id: r.get(2)?,
                product_name_snapshot: r.get(3)?,
                current_product_name: r.get(4)?,
                quantity: r.get(5)?,
                unit_price: r.get(6)?,
                total: r.get(7)?,
                notes: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let mut mods_by_line: HashMap<String, Vec<PrecheckModifierItem>> = HashMap::new();
    if !line_rows.is_empty() {
        let ph_lines = (0..line_rows.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut l_params: Vec<rusqlite::types::Value> = Vec::with_capacity(line_rows.len() + 1);
        l_params.push(rusqlite::types::Value::Text(args.tenant_id.to_string()));
        for l in &line_rows {
            l_params.push(rusqlite::types::Value::Text(l.check_line_id.clone()));
        }
        let mut stmt = conn.prepare(&format!(
            "SELECT check_line_id, name, quantity, unit_price_delta, group_kind
             FROM restaurant_line_modifiers
             WHERE tenant_id = ?1 AND check_line_id IN ({ph_lines})
             ORDER BY position ASC, id ASC"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(l_params), |r| {
            Ok((
                r.get::<_, String>(0)?,
                PrecheckModifierItem {
                    name: r.get(1)?,
                    quantity: r.get(2)?,
                    unit_price_delta: r.get(3)?,
                    group_kind: r.get(4)?,
                },
            ))
        })?;
        for row in rows {
            let (lid, m) = row?;
            mods_by_line.entry(lid).or_default().push(m);
        }
    }

    let tenant_name: String = conn
        .query_row(
            "SELECT name FROM tenants WHERE id = ?1 LIMIT 1",
            params![args.tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| "Puntovivo".to_string());
    let site_name: String = conn
        .query_row(
            "SELECT name FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![table.site_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let waiter_name: Option<String> = conn
        .query_row(
            "SELECT name FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.actor_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let country_code: String = conn
        .query_row(
            "SELECT country_code FROM tenant_locale_settings WHERE tenant_id = ?1 LIMIT 1",
            params![args.tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_else(|| "CO".to_string());
    let is_colombia = country_code == "CO";

    let subtotal = checks.iter().fold(0.0, |s, c| round_money(s + c.subtotal));
    let tax_amount = checks
        .iter()
        .fold(0.0, |s, c| round_money(s + c.tax_amount));
    let discount_amount = checks
        .iter()
        .fold(0.0, |s, c| round_money(s + c.discount_amount));
    let service_charge_amount = checks
        .iter()
        .fold(0.0, |s, c| round_money(s + c.service_charge_amount));
    let tip_base = round_money(subtotal + tax_amount - discount_amount).max(0.0);
    let base_total = round_money(tip_base + service_charge_amount);
    let suggested_tip_amount = round_money((tip_base * tip_percent) / 100.0);
    let total_with_tip = round_money(base_total + suggested_tip_amount);
    let currency_code = checks[0]
        .currency_code
        .clone()
        .unwrap_or_else(|| "COP".to_string());

    let tip_text = format_money_simple(suggested_tip_amount, &currency_code);
    let voluntary_tip_notice_es = format!(
        "PROPINA VOLUNTARIA{}: Se sugiere una propina voluntaria del {}% ({}). Usted puede aceptarla, modificarla o rechazarla.",
        if is_colombia {
            " (Ley 1935 de 2018)"
        } else {
            ""
        },
        tip_percent,
        tip_text
    );
    let voluntary_tip_notice_en = format!(
        "VOLUNTARY TIP{}: A suggested voluntary tip of {}% ({}) is shown. You may accept, adjust, or decline it.",
        if is_colombia {
            " (Law 1935 of 2018)"
        } else {
            ""
        },
        tip_percent,
        tip_text
    );

    let items: Vec<PrecheckLineItem> = line_rows
        .into_iter()
        .map(|row| {
            let seat_number = row
                .diner_id
                .as_deref()
                .and_then(|did| seat_by_diner.get(did).copied().flatten());
            let product_name = row
                .product_name_snapshot
                .or(row.current_product_name)
                .unwrap_or_else(|| row.sale_item_id.clone());
            let modifiers = mods_by_line.remove(&row.check_line_id).unwrap_or_default();
            PrecheckLineItem {
                sale_item_id: row.sale_item_id,
                product_name,
                quantity: row.quantity,
                unit_price: row.unit_price,
                total: row.total,
                seat_number,
                modifiers,
                notes: row.notes,
            }
        })
        .collect();

    let mut doc = RestaurantPrecheckDocument {
        is_fiscal_document: false,
        tenant_name,
        site_name,
        table_id: table.id,
        table_name: table.name,
        check_id: args.check_id.map(ToString::to_string).or_else(|| {
            if checks.len() == 1 {
                Some(checks[0].id.clone())
            } else {
                None
            }
        }),
        check_label: if checks.len() == 1 {
            checks[0].label.clone()
        } else {
            None
        },
        sale_numbers: checks.into_iter().map(|c| c.sale_number).collect(),
        waiter_name,
        currency_code,
        generated_at: now_iso_utc(),
        items,
        subtotal,
        tax_amount,
        discount_amount,
        service_charge_amount,
        base_total,
        tip_percent,
        suggested_tip_amount,
        total_with_tip,
        voluntary_tip_notice_es,
        voluntary_tip_notice_en,
        escpos_document: EscPosReceiptDocument {
            lines: Vec::new(),
            cut: true,
            kick_drawer: false,
        },
    };
    doc.escpos_document = build_precheck_escpos_document(&doc);
    Ok(doc)
}

pub fn site_has_active_escpos_printer(
    conn: &Connection,
    tenant_id: &str,
    caller_site_id: Option<&str>,
    table_id: &str,
) -> Result<bool, DbError> {
    let Some(site_id) = caller_site_id else {
        return Ok(false);
    };
    let found: Option<String> = conn
        .query_row(
            "SELECT sp.id
             FROM restaurant_tables rt
             INNER JOIN site_peripherals sp
               ON sp.tenant_id = rt.tenant_id
              AND sp.site_id = rt.site_id
              AND sp.kind = 'printer'
              AND sp.driver = 'escpos'
              AND sp.is_active = 1
             WHERE rt.id = ?1
               AND rt.tenant_id = ?2
               AND rt.site_id = ?3
               AND rt.is_active = 1
             LIMIT 1",
            params![table_id, tenant_id, site_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

fn precheck_to_receipt_document(doc: &EscPosReceiptDocument) -> ReceiptDocument {
    ReceiptDocument {
        lines: doc
            .lines
            .iter()
            .map(|l| ReceiptLine {
                text: l.text.clone(),
                align: l.align.map(ToString::to_string),
                bold: l.bold,
                double_height: l.double_height,
                qr_data: None,
            })
            .collect(),
        cut: Some(doc.cut),
        kick_drawer: Some(doc.kick_drawer),
    }
}

pub fn print_browser_precheck_tx(
    conn: &mut Connection,
    anchor: Option<&AuditAnchorKey>,
    args: &PrecheckBuildArgs<'_>,
    mark_bill_requested: bool,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<PrintPrecheckResult, RestaurantServiceError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let precheck = build_restaurant_precheck(&tx, args)?;
    let now = now_iso_utc();

    let table_site_id: String = tx.query_row(
        "SELECT site_id FROM restaurant_tables WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        params![args.table_id, args.tenant_id],
        |r| r.get(0),
    )?;

    if mark_bill_requested
        && let Some(service) = find_open_service(&tx, args.tenant_id, args.table_id)?
        && service.bill_requested_at.is_none()
    {
        tx.execute(
            "UPDATE restaurant_services
             SET bill_requested_at = ?1, bill_requested_by = ?2,
                 version = ?3, updated_at = ?4
             WHERE id = ?5 AND tenant_id = ?6 AND version = ?7",
            params![
                now,
                args.actor_id,
                service.version + 1,
                now,
                service.id,
                args.tenant_id,
                service.version,
            ],
        )?;
    }

    let active_printer: Option<(String, String, Option<String>)> = tx
        .query_row(
            "SELECT id, driver, config_json
             FROM site_peripherals
             WHERE tenant_id = ?1 AND site_id = ?2 AND kind = 'printer' AND is_active = 1
             LIMIT 1",
            params![args.tenant_id, table_site_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let mut outbox_id: Option<String> = None;
    let mut printed_via: &'static str = "browser";
    if let Some((printer_id, driver, config_raw)) = active_printer
        && driver == "escpos"
    {
        let cfg = config_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or(Value::Null);
        let paper_width = if cfg.get("paperWidth").and_then(Value::as_str) == Some("58mm") {
            "58mm"
        } else {
            "80mm"
        };
        let character_set = cfg
            .get("characterSet")
            .and_then(Value::as_str)
            .unwrap_or("cp858");
        let receipt_doc = precheck_to_receipt_document(&precheck.escpos_document);
        let bytes = build_escpos_bytes(&receipt_doc, paper_width, character_set);
        let job_id = nanoid_21();
        let payload = json!({
            "kind": "print-receipt",
            "document": precheck.escpos_document,
            "escposBytes": bytes,
            "siteId": table_site_id,
            "isPrecheck": true,
        });
        let payload_str = serde_json::to_string(&payload).expect("precheck payload serializes");
        tx.execute(
            "INSERT INTO hardware_outbox (
                id, tenant_id, status, kind, peripheral_id, payload, payload_version,
                attempts, priority, idempotency_key, created_at, updated_at
             ) VALUES (?1, ?2, 'queued', 'print-receipt', ?3, ?4, 1, 0, 2, NULL, ?5, ?5)",
            params![job_id, args.tenant_id, printer_id, payload_str, now],
        )?;
        outbox_id = Some(job_id);
        printed_via = "hardware_outbox";
    }

    let sale_item_ids: Vec<&str> = precheck
        .items
        .iter()
        .map(|i| i.sale_item_id.as_str())
        .collect();
    let after_audit = json!({
        "checkId": precheck.check_id,
        "saleNumbers": precheck.sale_numbers,
        "saleItemIds": sale_item_ids,
        "baseTotal": precheck.base_total,
        "tipPercent": precheck.tip_percent,
        "suggestedTipAmount": precheck.suggested_tip_amount,
        "printedVia": printed_via,
        "outboxId": outbox_id,
    });
    let meta_val = json!({ "siteId": table_site_id, "isFiscalDocument": false });
    write_audit_log_in_tx(
        &tx,
        anchor,
        &WriteAuditLogArgs {
            tenant_id: args.tenant_id,
            actor_id: args.actor_id,
            action: "restaurant_check.precheck_printed",
            resource_type: "restaurant_table",
            resource_id: args.table_id,
            before: None,
            after: Some(&after_audit),
            metadata: Some(&meta_val),
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let result = PrintPrecheckResult {
        precheck,
        printed_via,
        outbox_id,
    };
    let result_val = serde_json::to_value(&result).expect("PrintPrecheckResult serializes");
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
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
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idempotency::CommandIdentity;

    fn minimal_service_conn(pending_rounds: Option<&str>) -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE restaurant_services (
               id TEXT PRIMARY KEY,
               tenant_id TEXT NOT NULL,
               site_id TEXT NOT NULL,
               table_id TEXT NOT NULL,
               status TEXT NOT NULL,
               guest_count INTEGER,
               opened_by TEXT,
               opened_at TEXT NOT NULL,
               closed_by TEXT,
               closed_at TEXT,
               bill_requested_at TEXT,
               bill_requested_by TEXT,
               pending_rounds TEXT,
               version INTEGER NOT NULL,
               created_at TEXT NOT NULL,
               updated_at TEXT NOT NULL
             );",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO restaurant_services VALUES
             ('svc-1', 't', 's', 'tbl-1', 'open', 2, 'u', '2026-12-30T10:00:00.000Z',
              NULL, NULL, NULL, NULL, ?1, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z')",
            params![pending_rounds],
        )
        .unwrap();
        conn
    }

    #[test]
    fn parse_service_row_accepts_whole_float_items_and_rejects_corrupt_json() {
        let valid_float = r#"{"w1":{"items":2.0,"since":"2026-12-30T10:00:00.000Z","seenAt":"2026-12-30T10:01:00.000Z"}}"#;
        let conn = minimal_service_conn(Some(valid_float));
        let row = conn
            .query_row(
                "SELECT id, tenant_id, site_id, table_id, status, guest_count, opened_by,
                        opened_at, closed_by, closed_at, bill_requested_at, bill_requested_by,
                        pending_rounds, version, created_at, updated_at
                 FROM restaurant_services WHERE id = 'svc-1'",
                [],
                parse_service_row,
            )
            .unwrap();
        assert_eq!(row.pending_rounds.unwrap()["w1"].items, 2);

        let corrupt = minimal_service_conn(Some("{not valid json"));
        let err = corrupt.query_row(
            "SELECT id, tenant_id, site_id, table_id, status, guest_count, opened_by,
                    opened_at, closed_by, closed_at, bill_requested_at, bill_requested_by,
                    pending_rounds, version, created_at, updated_at
             FROM restaurant_services WHERE id = 'svc-1'",
            [],
            parse_service_row,
        );
        assert!(err.is_err());
    }

    #[test]
    fn build_precheck_requires_caller_site_id() {
        let conn = Connection::open_in_memory().unwrap();
        let args = PrecheckBuildArgs {
            tenant_id: "t",
            caller_site_id: None,
            actor_id: "u",
            table_id: "tbl-1",
            check_id: None,
            tip_percent: 10.0,
        };
        match build_restaurant_precheck(&conn, &args) {
            Err(RestaurantServiceError::NotFound {
                error_code,
                message,
            }) => {
                assert_eq!(error_code, "RESTAURANT_TABLE_NOT_FOUND");
                assert_eq!(message, "Restaurant table was not found at the active site");
            }
            other => panic!("expected RESTAURANT_TABLE_NOT_FOUND, got {other:?}"),
        }
    }

    #[test]
    fn print_browser_precheck_tx_enqueues_hardware_outbox_when_escpos_printer_active() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE tenants (id TEXT PRIMARY KEY, name TEXT NOT NULL, settings TEXT, default_currency_code TEXT);
             CREATE TABLE tenant_locale_settings (tenant_id TEXT PRIMARY KEY, country_code TEXT NOT NULL);
             CREATE TABLE sites (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name TEXT NOT NULL, is_active INTEGER NOT NULL);
             CREATE TABLE users (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name TEXT NOT NULL,
               is_active INTEGER NOT NULL DEFAULT 1, session_version INTEGER NOT NULL DEFAULT 1,
               role TEXT NOT NULL DEFAULT 'cashier'
             );
             CREATE TABLE devices (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, is_active INTEGER NOT NULL,
               active_user_id TEXT, identity_version INTEGER NOT NULL DEFAULT 1,
               last_seen_at TEXT, updated_at TEXT
             );
             CREATE TABLE cash_sessions (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, site_id TEXT NOT NULL);
             CREATE TABLE products (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name TEXT NOT NULL);
             CREATE TABLE restaurant_tables (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, site_id TEXT NOT NULL,
               name TEXT NOT NULL, seat_count INTEGER, is_active INTEGER NOT NULL,
               created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE restaurant_services (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, site_id TEXT NOT NULL,
               table_id TEXT NOT NULL, status TEXT NOT NULL, guest_count INTEGER,
               opened_by TEXT, opened_at TEXT NOT NULL, closed_by TEXT, closed_at TEXT,
               bill_requested_at TEXT, bill_requested_by TEXT, pending_rounds TEXT,
               version INTEGER NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE sales (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, sale_number TEXT NOT NULL,
               cash_session_id TEXT, created_by TEXT, subtotal REAL NOT NULL,
               tax_amount REAL NOT NULL, discount_amount REAL NOT NULL,
               service_charge_amount REAL NOT NULL, total REAL NOT NULL,
               status TEXT NOT NULL, table_id TEXT, currency_code TEXT
             );
             CREATE TABLE restaurant_checks (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, service_id TEXT NOT NULL,
               sale_id TEXT NOT NULL, label TEXT NOT NULL, status TEXT NOT NULL,
               opened_by TEXT, opened_at TEXT NOT NULL, closed_by TEXT, closed_at TEXT,
               version INTEGER NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE restaurant_diners (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, service_id TEXT NOT NULL,
               seat_number INTEGER
             );
             CREATE TABLE sale_items (
               id TEXT PRIMARY KEY, sale_id TEXT NOT NULL, product_id TEXT NOT NULL,
               unit_id TEXT, quantity REAL NOT NULL, unit_price REAL NOT NULL,
               tax_amount REAL NOT NULL DEFAULT 0, discount_amount REAL NOT NULL DEFAULT 0,
               total REAL NOT NULL, product_name_snapshot TEXT, notes TEXT
             );
             CREATE TABLE restaurant_check_lines (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, check_id TEXT NOT NULL,
               sale_item_id TEXT NOT NULL, diner_id TEXT, created_at TEXT NOT NULL
             );
             CREATE TABLE restaurant_line_modifiers (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, check_line_id TEXT NOT NULL,
               name TEXT NOT NULL, quantity REAL NOT NULL, unit_price_delta REAL NOT NULL,
               group_kind TEXT, position INTEGER NOT NULL DEFAULT 0
             );
             CREATE TABLE site_peripherals (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, site_id TEXT NOT NULL,
               kind TEXT NOT NULL, driver TEXT NOT NULL, config_json TEXT, is_active INTEGER NOT NULL
             );
             CREATE TABLE hardware_outbox (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, status TEXT NOT NULL,
               kind TEXT NOT NULL, peripheral_id TEXT, payload TEXT NOT NULL,
               payload_version INTEGER NOT NULL, attempts INTEGER NOT NULL,
               priority REAL NOT NULL, idempotency_key TEXT, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE audit_logs (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, actor_id TEXT NOT NULL,
               action TEXT NOT NULL, resource_type TEXT NOT NULL, resource_id TEXT NOT NULL,
               before TEXT, after TEXT, metadata TEXT, operation_id TEXT,
               content_hash TEXT, prev_hash TEXT, chain_hash TEXT, redacted_at TEXT,
               created_at TEXT NOT NULL
             );
             CREATE TABLE audit_chain_heads (
               tenant_id TEXT PRIMARY KEY, head_hash TEXT NOT NULL, head_mac TEXT,
               anchor_counter INTEGER NOT NULL DEFAULT 0, version INTEGER NOT NULL DEFAULT 0,
               adopted_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE idempotency_keys (
               id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, device_id TEXT NOT NULL,
               idempotency_key TEXT NOT NULL, operation_kind TEXT NOT NULL,
               request_hash TEXT NOT NULL, status TEXT NOT NULL, result_ref TEXT,
               locked_at TEXT NOT NULL, completed_at TEXT, created_at TEXT NOT NULL,
               expires_at TEXT NOT NULL
             );
             INSERT INTO tenants VALUES ('t', 'Restaurante Test', '{\"modules\":{\"dine-in\":true}}', 'COP');
             INSERT INTO tenant_locale_settings VALUES ('t', 'CO');
             INSERT INTO sites VALUES ('s', 't', 'Sede Principal', 1);
             INSERT INTO users VALUES ('u', 't', 'Mesero', 1, 1, 'cashier');
             INSERT INTO devices VALUES ('dev-1', 't', 1, 'u', 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
             INSERT INTO products VALUES ('p-1', 't', 'Sopa');
             INSERT INTO restaurant_tables VALUES ('tbl-1', 't', 's', 'Mesa 1', 4, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
             INSERT INTO restaurant_services VALUES ('svc-1', 't', 's', 'tbl-1', 'open', 2, 'u', '2026-12-30T10:00:00.000Z', NULL, NULL, NULL, NULL, NULL, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
             INSERT INTO sales VALUES ('sale-1', 't', 'V-001', NULL, 'u', 10000, 0, 0, 0, 10000, 'draft', 'tbl-1', 'COP');
             INSERT INTO restaurant_checks VALUES ('chk-1', 't', 'svc-1', 'sale-1', 'Mesa 1', 'open', 'u', '2026-12-30T10:00:00.000Z', NULL, NULL, 1, '2026-12-30T10:00:00.000Z', '2026-12-30T10:00:00.000Z');
             INSERT INTO sale_items VALUES ('si-1', 'sale-1', 'p-1', 'un', 1, 10000, 0, 0, 10000, 'Sopa', NULL);
             INSERT INTO restaurant_check_lines VALUES ('cl-1', 't', 'chk-1', 'si-1', NULL, '2026-12-30T10:00:00.000Z');
             INSERT INTO site_peripherals VALUES ('per-1', 't', 's', 'printer', 'escpos', '{\"paperWidth\":\"58mm\",\"characterSet\":\"cp858\"}', 1);
             INSERT INTO idempotency_keys VALUES ('res-1', 't', 'dev-1', 'key-1', 'restaurantServices.printPrecheck', 'hash-1', 'processing', NULL, '2026-12-30T10:00:00.000Z', NULL, '2026-12-30T10:00:00.000Z', '2099-01-01T00:00:00.000Z');",
        )
        .unwrap();

        let args = PrecheckBuildArgs {
            tenant_id: "t",
            caller_site_id: Some("s"),
            actor_id: "u",
            table_id: "tbl-1",
            check_id: None,
            tip_percent: 10.0,
        };
        let identity = CommandIdentity {
            user_id: "u",
            role: "cashier",
            session_version: 1,
            device_identity_version: 1,
        };
        let idem_guard = TxIdempotencyGuard {
            device_id: "dev-1",
            identity,
            idempotency_key: "key-1",
            operation_kind: "restaurantServices.printPrecheck",
            reservation_id: "res-1",
            request_hash: "hash-1",
        };
        let res = print_browser_precheck_tx(&mut conn, None, &args, true, "op-1", &idem_guard)
            .expect("escpos precheck should succeed natively");
        assert_eq!(res.printed_via, "hardware_outbox");
        let outbox_id = res.outbox_id.expect("outbox_id should be present");

        let bill_req: Option<String> = conn
            .query_row(
                "SELECT bill_requested_at FROM restaurant_services WHERE id = 'svc-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let audit_count: i64 = conn
            .query_row("SELECT COUNT(*) FROM audit_logs", [], |r| r.get(0))
            .unwrap();
        let outbox_kind: String = conn
            .query_row(
                "SELECT kind FROM hardware_outbox WHERE id = ?1",
                params![outbox_id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(bill_req.is_some());
        assert_eq!(audit_count, 1);
        assert_eq!(outbox_kind, "print-receipt");
    }
}
