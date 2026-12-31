//! Sales draft lifecycle, receipt reprint, discard preview, and today's
//! returnable sales mirroring:
//! - `packages/server/src/trpc/routers/sales/queries.ts` (`sales.returnableToday`)
//! - `packages/server/src/trpc/routers/sales/lifecycle.ts` (`sales.getForReprint`)
//! - `packages/server/src/trpc/routers/sales/drafts.ts` (`sales.suspend`, `sales.resume`, `sales.previewDiscard`, `sales.carryOver`)
//! - `packages/server/src/application/sales/{carryDraftOver,discard-evidence,discard-policy,draft-ownership,draft-site}.ts`

use std::collections::{HashMap, HashSet};

use chrono::{Duration, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::DbError;
use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::dashboard::{local_day_start_to_utc, parse_supported_timezone};
use crate::idempotency::{IdempotencyLookup, TxIdempotencyGuard, complete_command_in_tx};
use crate::kds::{KdsError, reconcile_kitchen_sale_relocation_in_tx};
use crate::locale::resolve_tenant_locale;
use crate::loss_prevention::{
    ShiftApprovalSummary, evaluate_shift_loss_prevention, summarize_shift_approval,
};
use crate::manager_approvals::can_role_approve_action;
use crate::modules::is_module_active_for_tenant;
use crate::nanoid_21;
use crate::now_iso_utc;
use crate::restaurant_services::{
    RESTAURANT_MAX_OPEN_CHECKS, RESTAURANT_MAX_OPEN_LINES, RESTAURANT_MAX_OPEN_MODIFIERS,
};
use crate::sales_read::{
    create_sale_resource_command_result_ref, sale_record_needs_fastify_fallback,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};

const MAX_TICKET_COPIES: usize = 3;
const KDS_MAX_LINES: usize = 200;
const LEGACY_KDS_MAX_BYTES: usize = 512 * 1024;
const PRE_WRITE_HARDWARE_ERRORS: &[&str] = &[
    "DEVICE_OFFLINE",
    "DEVICE_TIMEOUT",
    "INVALID_CONFIG",
    "DRIVER_NOT_IMPLEMENTED",
];

// ============================================================================
// Errors
// ============================================================================

#[derive(Debug, Error)]
pub enum SalesDraftError {
    #[error("Tenant business timezone is unsupported")]
    TenantTimezoneInvalid,
    #[error("Sale not found")]
    SaleNotFound,
    #[error("Draft sales have no receipt to reprint")]
    ReprintDraftForbidden,
    #[error("Cashiers can only reprint sales from their active cash session")]
    ReprintActiveSessionRequired,
    #[error("Only a parked draft sale can be left for tomorrow")]
    CarryOverInvalid { sale_id: String },
    #[error("{message}")]
    DraftRequired {
        operation: &'static str,
        actual_status: String,
        message: &'static str,
    },
    #[error("{message}")]
    SuspendOwnershipRequired {
        operation: &'static str,
        message: &'static str,
    },
    #[error("Sale is not suspended or recoverable by this operator")]
    SaleNotSuspended,
    #[error("{message}")]
    DraftSiteUnknown {
        message: &'static str,
        details: Value,
    },
    #[error("Draft site evidence is inconsistent")]
    DraftSiteMismatch {
        sale_id: String,
        site_ids: Vec<String>,
    },
    #[error("{message}")]
    RestaurantServiceStateInvalid {
        message: &'static str,
        details: Option<Value>,
    },
    #[error("Select an active site before discarding a prepared draft")]
    CashSessionSiteRequired,
    #[error("Switch to the site of the draft to discard it")]
    DiscardSiteMismatch,
    #[error("{message}")]
    KdsSnapshotInvalid { message: &'static str },
    #[error("Only suspended draft sales can be moved between tables")]
    ChangeTableInvalidStatus {
        actual_status: String,
        suspended: bool,
    },
    #[error("Module '{module_id}' is not activated for this tenant")]
    ModuleNotActivated { module_id: &'static str },
    #[error("{message}")]
    RestaurantTableNotFound { message: String, details: Value },
    #[error("A normalized restaurant check cannot be detached from its physical table")]
    RestaurantServiceTableRequired,
    #[error("Reservation is unavailable or has changed; refresh and review its state")]
    ReservationTableHeld,
    #[error("The current party does not fit at the target table")]
    RestaurantServiceCapacityExceeded { guest_count: i64, seat_count: i64 },
    #[error("A shared restaurant party cannot be split or merged implicitly between tables")]
    RestaurantServicePartyReassignmentRequired { details: Value },
    #[error("{message}")]
    RestaurantServiceLimitReached {
        message: &'static str,
        details: Value,
    },
    #[error("KDS error")]
    Kds(KdsError),
    #[error("Fastify fallback required")]
    FallbackRequired,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<KdsError> for SalesDraftError {
    fn from(value: KdsError) -> Self {
        Self::Kds(value)
    }
}

impl From<rusqlite::Error> for SalesDraftError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

// ============================================================================
// sales.returnableToday
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReturnableTodaySaleDto {
    pub id: String,
    pub sale_number: String,
    pub total: f64,
    pub currency_code: String,
    pub completed_at: String,
    pub customer_name: Option<String>,
    pub register_name: String,
}

pub fn list_returnable_today(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<ReturnableTodaySaleDto>, SalesDraftError> {
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let tz =
        parse_supported_timezone(&locale.timezone).ok_or(SalesDraftError::TenantTimezoneInvalid)?;
    let business_date = Utc::now().with_timezone(&tz).date_naive();
    let start_utc =
        local_day_start_to_utc(business_date, tz).ok_or(SalesDraftError::TenantTimezoneInvalid)?;
    let end_utc = local_day_start_to_utc(business_date + Duration::days(1), tz)
        .ok_or(SalesDraftError::TenantTimezoneInvalid)?;

    let start_iso = start_utc.to_rfc3339_opts(SecondsFormat::Millis, true);
    let end_exclusive_iso = end_utc.to_rfc3339_opts(SecondsFormat::Millis, true);
    let closed_date_prefix = &start_iso[..10];

    let mut stmt = conn.prepare_cached(
        "SELECT
            s.id,
            s.sale_number,
            s.total,
            s.currency_code,
            strftime('%Y-%m-%dT%H:%M:%fZ', coalesce(s.checkout_completed_at, s.created_at)) AS completed_at,
            coalesce(s.customer_name_snapshot, c.name) AS customer_name,
            cs.register_name
         FROM sales s
         INNER JOIN cash_sessions cs
           ON cs.id = s.cash_session_id AND cs.tenant_id = ?1
         LEFT JOIN customers c
           ON c.id = s.customer_id AND c.tenant_id = ?1
         WHERE s.tenant_id = ?1
           AND s.status = 'completed'
           AND cs.site_id = ?2
           AND (cs.closed_at IS NULL OR cs.closed_at >= ?3)
           AND (s.return_state IS NULL OR s.return_state != 'refunded')
           AND strftime('%Y-%m-%dT%H:%M:%fZ', coalesce(s.checkout_completed_at, s.created_at)) >= ?4
           AND strftime('%Y-%m-%dT%H:%M:%fZ', coalesce(s.checkout_completed_at, s.created_at)) < ?5
         ORDER BY completed_at DESC, s.id DESC
         LIMIT 30",
    )?;
    let rows = stmt
        .query_map(
            params![
                tenant_id,
                site_id,
                closed_date_prefix,
                start_iso,
                end_exclusive_iso
            ],
            |r| {
                Ok(ReturnableTodaySaleDto {
                    id: r.get(0)?,
                    sale_number: r.get(1)?,
                    total: r.get(2)?,
                    currency_code: r.get(3)?,
                    completed_at: r.get(4)?,
                    customer_name: r.get(5)?,
                    register_name: r.get(6)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

// ============================================================================
// Draft site provenance & ownership helpers
// ============================================================================

#[derive(Debug, Clone)]
pub struct OpenRestaurantDraftContext {
    pub check_id: String,
    pub service_id: String,
    pub site_id: String,
    pub table_id: String,
    pub opened_by: String,
}

#[derive(Debug, Clone)]
pub struct DraftSiteEvidence {
    pub site_id: Option<String>,
    pub restaurant: Option<OpenRestaurantDraftContext>,
}

/// Mirrors `resolveDraftSiteEvidence` in `application/sales/draft-site.ts`.
pub fn resolve_draft_site_evidence(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
    cash_session_id: Option<&str>,
    table_id: Option<&str>,
) -> Result<DraftSiteEvidence, SalesDraftError> {
    let session_site: Option<String> = if let Some(cs_id) = cash_session_id {
        let found: Option<String> = conn
            .prepare_cached(
                "SELECT site_id FROM cash_sessions WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            )?
            .query_row(params![cs_id, tenant_id], |r| r.get(0))
            .optional()?;
        if found.is_none() {
            return Err(SalesDraftError::DraftSiteUnknown {
                message: "The draft cash-session site can no longer be verified",
                details: json!({ "saleId": sale_id, "cashSessionId": cs_id }),
            });
        }
        found
    } else {
        None
    };

    let restaurant_row: Option<(String, String, String, String, String, String, String)> = conn
        .prepare_cached(
            "SELECT rc.id, rc.status, rs.id, rs.status, rs.site_id, rs.table_id, rc.opened_by
             FROM restaurant_checks rc
             INNER JOIN restaurant_services rs
               ON rs.id = rc.service_id AND rs.tenant_id = ?1
             WHERE rc.tenant_id = ?1 AND rc.sale_id = ?2
             LIMIT 1",
        )?
        .query_row(params![tenant_id, sale_id], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
            ))
        })
        .optional()?;

    if let Some((_, ref check_status, _, ref service_status, _, _, _)) = restaurant_row
        && (check_status != "open" || service_status != "open")
    {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "A draft sale is attached to a closed restaurant check or service",
            details: Some(json!({ "saleId": sale_id })),
        });
    }

    let table_site: Option<String> = if let Some(tid) = table_id {
        let found: Option<String> = conn
            .prepare_cached(
                "SELECT site_id FROM restaurant_tables WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            )?
            .query_row(params![tid, tenant_id], |r| r.get(0))
            .optional()?;
        if found.is_none() {
            return Err(SalesDraftError::DraftSiteUnknown {
                message: "The draft table site can no longer be verified",
                details: json!({ "saleId": sale_id, "tableId": tid }),
            });
        }
        found
    } else {
        None
    };

    if let Some((_, _, _, _, _, ref service_table_id, _)) = restaurant_row
        && table_id != Some(service_table_id.as_str())
    {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "The draft table does not match its normalized restaurant service",
            details: Some(json!({
                "saleId": sale_id,
                "saleTableId": table_id,
                "serviceTableId": service_table_id,
            })),
        });
    }

    let mut distinct_sites: Vec<String> = Vec::new();
    for candidate in [
        session_site.as_deref(),
        restaurant_row.as_ref().map(|r| r.4.as_str()),
        table_site.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        if !candidate.is_empty() && !distinct_sites.iter().any(|s| s == candidate) {
            distinct_sites.push(candidate.to_string());
        }
    }
    if distinct_sites.len() > 1 {
        return Err(SalesDraftError::DraftSiteMismatch {
            sale_id: sale_id.to_string(),
            site_ids: distinct_sites,
        });
    }

    Ok(DraftSiteEvidence {
        site_id: distinct_sites.into_iter().next(),
        restaurant: restaurant_row.map(
            |(check_id, _, service_id, _, site_id, table_id, opened_by)| {
                OpenRestaurantDraftContext {
                    check_id,
                    service_id,
                    site_id,
                    table_id,
                    opened_by,
                }
            },
        ),
    })
}

pub fn is_same_site_restaurant_handoff(
    evidence: &DraftSiteEvidence,
    active_site_id: Option<&str>,
) -> bool {
    matches!(
        (active_site_id, evidence.restaurant.as_ref()),
        (Some(active), Some(rest)) if !active.is_empty() && rest.site_id == active
    )
}

pub fn owns_parked_draft(
    suspended_at: Option<&str>,
    suspended_by: Option<&str>,
    created_by: &str,
    user_id: &str,
) -> bool {
    suspended_at.is_some()
        && (suspended_by == Some(user_id) || (suspended_by.is_none() && created_by == user_id))
}

pub fn owns_active_draft_claim(
    suspended_at: Option<&str>,
    resumed_by: Option<&str>,
    resumed_device_id: Option<&str>,
    actor_id: &str,
    device_id: Option<&str>,
) -> bool {
    suspended_at.is_none()
        && resumed_by == Some(actor_id)
        && device_id.is_some_and(|d| !d.is_empty() && resumed_device_id == Some(d))
}

// ============================================================================
// sales.getForReprint
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn reprint_sale_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    sale_id: &str,
    reason: Option<&str>,
    reason_detail: Option<&str>,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<(), SalesDraftError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    struct ReprintRow {
        status: String,
        cash_session_id: Option<String>,
        reprint_count: Option<i64>,
        last_reprinted_at: Option<String>,
    }
    let existing: Option<ReprintRow> = tx
        .prepare_cached(
            "SELECT status, cash_session_id, reprint_count, last_reprinted_at
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
        )?
        .query_row(params![sale_id, tenant_id], |r| {
            Ok(ReprintRow {
                status: r.get(0)?,
                cash_session_id: r.get(1)?,
                reprint_count: r.get(2)?,
                last_reprinted_at: r.get(3)?,
            })
        })
        .optional()?;

    let Some(ReprintRow {
        status,
        cash_session_id,
        reprint_count,
        last_reprinted_at,
    }) = existing
    else {
        return Err(SalesDraftError::SaleNotFound);
    };
    if status == "draft" {
        return Err(SalesDraftError::ReprintDraftForbidden);
    }

    let can_override = matches!(actor_role, "manager" | "admin");
    if !can_override {
        let active_session_id: Option<String> = tx
            .prepare_cached(
                "SELECT id FROM cash_sessions
                 WHERE tenant_id = ?1 AND cashier_id = ?2 AND status = 'open'
                 LIMIT 1",
            )?
            .query_row(params![tenant_id, actor_id], |r| r.get(0))
            .optional()?;
        if active_session_id.is_none() || cash_session_id != active_session_id {
            return Err(SalesDraftError::ReprintActiveSessionRequired);
        }
    }

    let now = now_iso_utc();
    let prev_count = reprint_count.unwrap_or(0);
    let next_count = prev_count + 1;

    tx.execute(
        "UPDATE sales
         SET reprint_count = ?1,
             last_reprinted_at = ?2,
             last_reprinted_by = ?3,
             updated_at = ?2
         WHERE id = ?4 AND tenant_id = ?5",
        params![next_count, now, actor_id, sale_id, tenant_id],
    )?;

    let before_val = json!({
        "reprintCount": prev_count,
        "lastReprintedAt": last_reprinted_at,
    });
    let after_val = json!({
        "reprintCount": next_count,
        "lastReprintedAt": now,
    });
    let mut meta = Map::new();
    meta.insert("count".to_string(), json!(next_count));
    if let Some(r) = reason.filter(|s| !s.is_empty()) {
        meta.insert("reason".to_string(), json!(r));
    }
    if let Some(d) = reason_detail.filter(|s| !s.is_empty()) {
        meta.insert("reasonDetail".to_string(), json!(d));
    }
    let meta_val = Value::Object(meta);

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sale.reprint",
            resource_type: "sale",
            resource_id: sale_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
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
    let result_ref = create_sale_resource_command_result_ref(sale_id);
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &result_ref,
    )?;

    tx.commit()?;
    Ok(())
}

// ============================================================================
// sales.carryOver
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CarryDraftOverResult {
    pub id: String,
    pub carried_over_at: String,
    pub carried_over_by: String,
}

#[allow(clippy::too_many_arguments)]
pub fn carry_draft_over_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    sale_id: &str,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<CarryDraftOverResult, SalesDraftError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    struct CarryOverRow {
        draft_id: String,
        sale_number: String,
        suspended_at: Option<String>,
        prev_carried_over_at: Option<String>,
        prev_sync_version: Option<i64>,
    }
    let existing: Option<CarryOverRow> = tx
        .prepare_cached(
            "SELECT id, sale_number, suspended_at, carried_over_at, sync_version
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2 AND status = 'draft' AND suspended_at IS NOT NULL
             LIMIT 1",
        )?
        .query_row(params![sale_id, tenant_id], |r| {
            Ok(CarryOverRow {
                draft_id: r.get(0)?,
                sale_number: r.get(1)?,
                suspended_at: r.get(2)?,
                prev_carried_over_at: r.get(3)?,
                prev_sync_version: r.get(4)?,
            })
        })
        .optional()?;

    let Some(CarryOverRow {
        draft_id,
        sale_number,
        suspended_at,
        prev_carried_over_at,
        prev_sync_version,
    }) = existing
    else {
        return Err(SalesDraftError::CarryOverInvalid {
            sale_id: sale_id.to_string(),
        });
    };

    let sync_version = prev_sync_version.unwrap_or(0) + 1;
    tx.execute(
        "UPDATE sales
         SET carried_over_at = ?1,
             carried_over_by = ?2,
             sync_status = 'pending',
             sync_version = ?3,
             updated_at = ?1
         WHERE id = ?4 AND tenant_id = ?5",
        params![now, actor_id, sync_version, draft_id, tenant_id],
    )?;

    let before_val = json!({ "carriedOverAt": prev_carried_over_at });
    let after_val = json!({ "carriedOverAt": now });
    let meta_val = json!({
        "saleNumber": sale_number,
        "suspendedAt": suspended_at,
    });

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sale.carry_over",
            resource_type: "sale",
            resource_id: &draft_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": draft_id,
        "carriedOverAt": now,
        "carriedOverBy": actor_id,
        "syncVersion": sync_version,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: &draft_id,
            operation: "update",
            data: &sync_data,
            operation_id: Some(operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;

    let result = CarryDraftOverResult {
        id: draft_id,
        carried_over_at: now,
        carried_over_by: actor_id.to_string(),
    };
    let result_val = serde_json::to_value(&result).unwrap_or_else(|_| json!({}));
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
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// sales.previewDiscard (discard-evidence + discard-policy)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PreparedLineDto {
    pub name: String,
    pub quantity: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscardPreviewDto {
    pub controlled: bool,
    pub prepared_lines: Vec<PreparedLineDto>,
    pub precheck_printed: bool,
    pub amount: f64,
    pub currency_code: String,
    pub approval: ShiftApprovalSummary,
}

struct ServiceInfo {
    table_id: String,
    opened_at: String,
    checks: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
struct SplitLink {
    source_sale_item_id: String,
    position: i64,
}

struct KitchenDish {
    order_id: String,
    line_id: Option<String>,
    source_sale_item_id: String,
    product_id: String,
    cooked: bool,
}

struct DraftSaleItemRow {
    id: String,
    product_id: String,
    quantity: f64,
    frozen_name: Option<String>,
    catalog_name: Option<String>,
}

fn read_service_for_discard(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
) -> Result<Option<ServiceInfo>, DbError> {
    let service: Option<(String, String, String)> = conn
        .prepare_cached(
            "SELECT rs.id, rs.table_id, rs.opened_at
             FROM restaurant_checks rc
             INNER JOIN restaurant_services rs
               ON rs.id = rc.service_id AND rs.tenant_id = ?1
             WHERE rc.tenant_id = ?1 AND rc.sale_id = ?2
             LIMIT 1",
        )?
        .query_row(params![tenant_id, sale_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;
    let Some((service_id, table_id, opened_at)) = service else {
        return Ok(None);
    };
    let mut stmt = conn.prepare_cached(
        "SELECT s.id, s.sale_number
         FROM restaurant_checks rc
         INNER JOIN sales s
           ON s.id = rc.sale_id AND s.tenant_id = ?1
         WHERE rc.tenant_id = ?1 AND rc.service_id = ?2",
    )?;
    let checks = stmt
        .query_map(params![tenant_id, service_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(ServiceInfo {
        table_id,
        opened_at,
        checks,
    }))
}

fn read_split_links(
    conn: &Connection,
    tenant_id: &str,
    sale_item_ids: &[&str],
) -> Result<HashMap<String, SplitLink>, DbError> {
    let mut links: HashMap<String, SplitLink> = HashMap::new();
    let mut pending: Vec<String> = sale_item_ids.iter().map(|s| (*s).to_string()).collect();
    while !pending.is_empty() {
        let pending_json = serde_json::to_string(&pending).unwrap_or_else(|_| "[]".to_string());
        let mut stmt = conn.prepare_cached(
            "SELECT al.metadata, al.rowid
             FROM audit_logs al
             WHERE al.tenant_id = ?1
               AND al.action IN ('restaurant_check.split_equal', 'restaurant_check.split_shared_line')
               AND EXISTS (
                   SELECT 1
                   FROM json_each(al.metadata, '$.fragments') AS fragment
                   WHERE json_extract(fragment.value, '$.saleItemId') IN (
                       SELECT value FROM json_each(?2)
                   )
               )",
        )?;
        let rows = stmt
            .query_map(params![tenant_id, pending_json], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, i64>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut sources: HashSet<String> = HashSet::new();
        for (meta_raw, position) in rows {
            let Some(meta) = meta_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
            else {
                continue;
            };
            let Some(fragments) = meta.get("fragments").and_then(Value::as_array) else {
                continue;
            };
            for frag in fragments {
                let (Some(sale_item_id), Some(source_sale_item_id)) = (
                    frag.get("saleItemId").and_then(Value::as_str),
                    frag.get("sourceSaleItemId").and_then(Value::as_str),
                ) else {
                    continue;
                };
                if links.contains_key(sale_item_id) {
                    continue;
                }
                links.insert(
                    sale_item_id.to_string(),
                    SplitLink {
                        source_sale_item_id: source_sale_item_id.to_string(),
                        position,
                    },
                );
                sources.insert(source_sale_item_id.to_string());
            }
        }
        pending = sources
            .into_iter()
            .filter(|id| !links.contains_key(id))
            .collect();
    }
    Ok(links)
}

fn lineage_of(
    sale_item_id: &str,
    links: &HashMap<String, SplitLink>,
    since: Option<i64>,
) -> Vec<String> {
    let mut lineage = vec![sale_item_id.to_string()];
    let mut current = links.get(sale_item_id);
    while let Some(link) = current {
        if since.is_some_and(|s| link.position <= s) {
            break;
        }
        if lineage.iter().any(|id| id == &link.source_sale_item_id) {
            break;
        }
        lineage.push(link.source_sale_item_id.clone());
        current = links.get(&link.source_sale_item_id);
    }
    lineage
}

fn parse_legacy_kitchen_items(blob: &str) -> Result<Vec<(String, String)>, SalesDraftError> {
    if blob.len() > LEGACY_KDS_MAX_BYTES {
        return Err(SalesDraftError::KdsSnapshotInvalid {
            message: "Kitchen snapshot cannot be decoded",
        });
    }
    let parsed: Value =
        serde_json::from_str(blob).map_err(|_| SalesDraftError::KdsSnapshotInvalid {
            message: "Kitchen snapshot cannot be decoded",
        })?;
    let Some(arr) = parsed.as_array() else {
        return Err(SalesDraftError::KdsSnapshotInvalid {
            message: "Kitchen snapshot is incomplete or duplicated",
        });
    };
    if arr.is_empty() || arr.len() > KDS_MAX_LINES {
        return Err(SalesDraftError::KdsSnapshotInvalid {
            message: "Kitchen snapshot is incomplete or duplicated",
        });
    }
    let mut seen_ids = HashSet::with_capacity(arr.len());
    let mut out = Vec::with_capacity(arr.len());
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            return Err(SalesDraftError::KdsSnapshotInvalid {
                message: "Kitchen snapshot is incomplete or duplicated",
            });
        };
        let sale_item_id = obj.get("saleItemId").and_then(Value::as_str);
        let product_id = obj.get("productId").and_then(Value::as_str);
        let product_name = obj.get("productName").and_then(Value::as_str);
        let quantity = obj.get("quantity").and_then(Value::as_f64);
        let notes_ok = match obj.get("notes") {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) => s.encode_utf16().count() <= 8_192,
            Some(_) => false,
        };
        let (Some(sid), Some(pid), Some(pname), Some(qty)) =
            (sale_item_id, product_id, product_name, quantity)
        else {
            return Err(SalesDraftError::KdsSnapshotInvalid {
                message: "Kitchen snapshot is incomplete or duplicated",
            });
        };
        let sid_len = sid.encode_utf16().count();
        let pid_len = pid.encode_utf16().count();
        let pname_len = pname.encode_utf16().count();
        if !(1..=128).contains(&sid_len)
            || !(1..=128).contains(&pid_len)
            || !(1..=500).contains(&pname_len)
            || pname.trim().is_empty()
            || !qty.is_finite()
            || qty <= 0.0
            || qty > 1_000_000_000.0
            || !notes_ok
            || !seen_ids.insert(sid)
        {
            return Err(SalesDraftError::KdsSnapshotInvalid {
                message: "Kitchen snapshot is incomplete or duplicated",
            });
        }
        out.push((sid.to_string(), pid.to_string()));
    }
    Ok(out)
}

fn read_adopted_dishes_by_source_ids(
    conn: &Connection,
    tenant_id: &str,
    source_ids: &[String],
) -> Result<Vec<KitchenDish>, DbError> {
    if source_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids_json = serde_json::to_string(source_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT l.order_id, l.id, l.source_sale_item_id, l.product_id, l.status, l.ready_at
         FROM kds_order_lines l
         INNER JOIN kds_orders o
           ON o.id = l.order_id AND o.tenant_id = ?1
         WHERE l.tenant_id = ?1
           AND l.source_sale_item_id IN (SELECT value FROM json_each(?2))",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, ids_json], |r| {
            let status: String = r.get(4)?;
            let ready_at: Option<String> = r.get(5)?;
            Ok(KitchenDish {
                order_id: r.get(0)?,
                line_id: Some(r.get(1)?),
                source_sale_item_id: r.get(2)?,
                product_id: r.get(3)?,
                cooked: matches!(status.as_str(), "preparing" | "ready") || ready_at.is_some(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn read_adopted_dishes_for_service_products(
    conn: &Connection,
    tenant_id: &str,
    product_ids: &[String],
    service_sale_ids: &[String],
) -> Result<Vec<KitchenDish>, DbError> {
    if product_ids.is_empty() || service_sale_ids.is_empty() {
        return Ok(Vec::new());
    }
    let pids_json = serde_json::to_string(product_ids).unwrap_or_else(|_| "[]".to_string());
    let sids_json = serde_json::to_string(service_sale_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT l.order_id, l.id, l.source_sale_item_id, l.product_id, l.status, l.ready_at
         FROM kds_order_lines l
         INNER JOIN kds_orders o
           ON o.id = l.order_id AND o.tenant_id = ?1
         WHERE l.tenant_id = ?1
           AND l.product_id IN (SELECT value FROM json_each(?2))
           AND (
               l.current_sale_id IN (SELECT value FROM json_each(?3))
               OR o.sale_id IN (SELECT value FROM json_each(?3))
           )",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, pids_json, sids_json], |r| {
            let status: String = r.get(4)?;
            let ready_at: Option<String> = r.get(5)?;
            Ok(KitchenDish {
                order_id: r.get(0)?,
                line_id: Some(r.get(1)?),
                source_sale_item_id: r.get(2)?,
                product_id: r.get(3)?,
                cooked: matches!(status.as_str(), "preparing" | "ready") || ready_at.is_some(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn read_legacy_dishes(
    conn: &Connection,
    tenant_id: &str,
    sale_ids: &[String],
) -> Result<Vec<KitchenDish>, SalesDraftError> {
    if sale_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sids_json = serde_json::to_string(sale_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT id, status, items_json
         FROM kds_orders
         WHERE tenant_id = ?1
           AND snapshot_version = 1
           AND sale_id IN (SELECT value FROM json_each(?2))",
    )?;
    let orders = stmt
        .query_map(params![tenant_id, sids_json], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out = Vec::new();
    for (order_id, status, items_json) in orders {
        let cooked = status == "ready";
        for (source_sale_item_id, product_id) in parse_legacy_kitchen_items(&items_json)? {
            out.push(KitchenDish {
                order_id: order_id.clone(),
                line_id: None,
                source_sale_item_id,
                product_id,
                cooked,
            });
        }
    }
    Ok(out)
}

fn comanda_may_have_printed(
    status: &str,
    payload: Option<&Value>,
    last_error: Option<&Value>,
) -> bool {
    if matches!(status, "submitting" | "printed") {
        return true;
    }
    if payload
        .and_then(|p| p.get("mayHavePrinted"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        return true;
    }
    if let Some(err_val) = last_error
        && !err_val.is_null()
    {
        let code = err_val.get("errorCode").and_then(Value::as_str);
        return code.is_none_or(|c| !PRE_WRITE_HARDWARE_ERRORS.contains(&c));
    }
    false
}

fn keep_prepared_dishes(
    conn: &Connection,
    tenant_id: &str,
    dishes: Vec<KitchenDish>,
) -> Result<Vec<KitchenDish>, DbError> {
    let uncooked_order_ids: Vec<String> = {
        let mut set = HashSet::new();
        dishes
            .iter()
            .filter(|d| !d.cooked)
            .filter_map(|d| {
                if set.insert(d.order_id.clone()) {
                    Some(d.order_id.clone())
                } else {
                    None
                }
            })
            .collect()
    };
    if uncooked_order_ids.is_empty() {
        return Ok(dishes);
    }

    let order_ids_json =
        serde_json::to_string(&uncooked_order_ids).unwrap_or_else(|_| "[]".to_string());
    let mut worked_line_ids: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT facts FROM kds_order_events
             WHERE tenant_id = ?1
               AND order_id IN (SELECT value FROM json_each(?2))
               AND kind IN ('preparing', 'ready', 'recalled')",
        )?;
        let rows = stmt.query_map(params![tenant_id, order_ids_json], |r| {
            r.get::<_, String>(0)
        })?;
        for raw in rows {
            let raw = raw?;
            if let Ok(facts) = serde_json::from_str::<Value>(&raw)
                && let Some(arr) = facts.get("lineIds").and_then(Value::as_array)
            {
                for item in arr {
                    if let Some(id) = item.as_str() {
                        worked_line_ids.insert(id.to_string());
                    }
                }
            }
        }
    }

    let mut order_by_comanda_key: HashMap<String, String> = HashMap::new();
    for oid in &uncooked_order_ids {
        for copy in 1..=MAX_TICKET_COPIES {
            order_by_comanda_key.insert(format!("kds-comanda:{oid}:c{copy}"), oid.clone());
        }
    }
    let keys_vec: Vec<&String> = order_by_comanda_key.keys().collect();
    let keys_json = serde_json::to_string(&keys_vec).unwrap_or_else(|_| "[]".to_string());
    let mut printed_order_ids: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT idempotency_key, status, payload, last_error
             FROM hardware_outbox
             WHERE tenant_id = ?1
               AND kind = 'print-kitchen-ticket'
               AND idempotency_key IN (SELECT value FROM json_each(?2))",
        )?;
        let rows = stmt.query_map(params![tenant_id, keys_json], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        for row in rows {
            let (key_opt, status, payload_raw, last_error_raw) = row?;
            let payload = payload_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            let last_error = last_error_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok());
            if comanda_may_have_printed(&status, payload.as_ref(), last_error.as_ref())
                && let Some(key) = key_opt
                && let Some(oid) = order_by_comanda_key.get(&key)
            {
                printed_order_ids.insert(oid.clone());
            }
        }
    }

    Ok(dishes
        .into_iter()
        .filter(|dish| {
            dish.cooked
                || dish
                    .line_id
                    .as_deref()
                    .is_some_and(|lid| worked_line_ids.contains(lid))
                || printed_order_ids.contains(&dish.order_id)
        })
        .collect())
}

fn read_prepared_items(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
    service_sale_ids: &[String],
    links: &HashMap<String, SplitLink>,
    items: &[DraftSaleItemRow],
) -> Result<HashSet<String>, SalesDraftError> {
    let unique_pids: Vec<String> = {
        let mut set = HashSet::new();
        items
            .iter()
            .filter_map(|i| {
                if set.insert(i.product_id.clone()) {
                    Some(i.product_id.clone())
                } else {
                    None
                }
            })
            .collect()
    };
    let pids_json = serde_json::to_string(&unique_pids).unwrap_or_else(|_| "[]".to_string());
    let mut serial_product_ids: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT id FROM products
             WHERE tenant_id = ?1
               AND tracks_serials = 1
               AND id IN (SELECT value FROM json_each(?2))",
        )?;
        let rows = stmt.query_map(params![tenant_id, pids_json], |r| r.get::<_, String>(0))?;
        for pid in rows {
            serial_product_ids.insert(pid?);
        }
    }

    let lineages: Vec<(&DraftSaleItemRow, Vec<String>)> = items
        .iter()
        .filter(|item| !serial_product_ids.contains(&item.product_id))
        .map(|item| (item, lineage_of(&item.id, links, None)))
        .collect();
    if lineages.is_empty() {
        return Ok(HashSet::new());
    }

    let all_ids: Vec<String> = {
        let mut set = HashSet::new();
        for (_, ids) in &lineages {
            for id in ids {
                set.insert(id.clone());
            }
        }
        set.into_iter().collect()
    };
    let all_ids_set: HashSet<&str> = all_ids.iter().map(String::as_str).collect();

    let mut own_dishes = read_adopted_dishes_by_source_ids(conn, tenant_id, &all_ids)?;
    let legacy_own = read_legacy_dishes(conn, tenant_id, &[sale_id.to_string()])?;
    own_dishes.extend(
        legacy_own
            .into_iter()
            .filter(|d| all_ids_set.contains(d.source_sale_item_id.as_str())),
    );

    let sent_ids: HashSet<String> = own_dishes
        .iter()
        .map(|d| d.source_sale_item_id.clone())
        .collect();
    let prepared_source_ids: HashSet<String> = keep_prepared_dishes(conn, tenant_id, own_dishes)?
        .into_iter()
        .map(|d| d.source_sale_item_id)
        .collect();

    let mut prepared: HashSet<String> = lineages
        .iter()
        .filter(|(_, ids)| ids.iter().any(|id| prepared_source_ids.contains(id)))
        .map(|(item, _)| item.id.clone())
        .collect();

    let roots: Vec<(&DraftSaleItemRow, String)> = lineages
        .iter()
        .filter(|(item, _)| !prepared.contains(&item.id))
        .filter_map(|(item, ids)| {
            let root = ids.last()?.clone();
            if sent_ids.contains(&root) {
                None
            } else {
                Some((*item, root))
            }
        })
        .collect();
    if roots.is_empty() {
        return Ok(prepared);
    }

    let root_ids: Vec<&String> = roots.iter().map(|(_, r)| r).collect();
    let roots_json = serde_json::to_string(&root_ids).unwrap_or_else(|_| "[]".to_string());
    let mut excluded_ids: HashSet<String> = HashSet::new();
    {
        let mut stmt = conn.prepare_cached(
            "SELECT source_sale_item_id FROM kds_line_dispatches
             WHERE tenant_id = ?1
               AND route = 'exclude'
               AND source_sale_item_id IN (SELECT value FROM json_each(?2))",
        )?;
        let rows = stmt.query_map(params![tenant_id, roots_json], |r| r.get::<_, String>(0))?;
        for id in rows {
            excluded_ids.insert(id?);
        }
    }

    let unlinked: Vec<&DraftSaleItemRow> = roots
        .into_iter()
        .filter(|(_, root)| excluded_ids.contains(root))
        .map(|(item, _)| item)
        .collect();
    if unlinked.is_empty() {
        return Ok(prepared);
    }

    let unlinked_pids: Vec<String> = {
        let mut set = HashSet::new();
        unlinked
            .iter()
            .filter_map(|item| {
                if set.insert(item.product_id.clone()) {
                    Some(item.product_id.clone())
                } else {
                    None
                }
            })
            .collect()
    };
    let unlinked_pid_set: HashSet<&str> = unlinked_pids.iter().map(String::as_str).collect();
    let mut service_dishes = read_adopted_dishes_for_service_products(
        conn,
        tenant_id,
        &unlinked_pids,
        service_sale_ids,
    )?;
    let legacy_service = read_legacy_dishes(conn, tenant_id, service_sale_ids)?;
    service_dishes.extend(
        legacy_service
            .into_iter()
            .filter(|d| unlinked_pid_set.contains(d.product_id.as_str())),
    );
    let prepared_product_ids: HashSet<String> =
        keep_prepared_dishes(conn, tenant_id, service_dishes)?
            .into_iter()
            .map(|d| d.product_id)
            .collect();
    for item in unlinked {
        if prepared_product_ids.contains(&item.product_id) {
            prepared.insert(item.id.clone());
        }
    }
    Ok(prepared)
}

fn read_precheck_printed(
    conn: &Connection,
    tenant_id: &str,
    service: &ServiceInfo,
    links: &HashMap<String, SplitLink>,
    items: &[DraftSaleItemRow],
) -> Result<bool, DbError> {
    let sale_numbers: HashSet<&str> = service.checks.iter().map(|(_, num)| num.as_str()).collect();
    let known_ids: Vec<String> = {
        let mut set = HashSet::new();
        for item in items {
            for id in lineage_of(&item.id, links, None) {
                set.insert(id);
            }
        }
        set.into_iter().collect()
    };
    let known_json = serde_json::to_string(&known_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT al.resource_id, al.after, al.rowid
         FROM audit_logs al
         WHERE al.tenant_id = ?1
           AND al.action = 'restaurant_check.precheck_printed'
           AND (
               al.created_at >= ?2
               OR EXISTS (
                   SELECT 1
                   FROM json_each(al.after, '$.saleItemIds') AS printed
                   WHERE printed.value IN (SELECT value FROM json_each(?3))
               )
           )",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, service.opened_at, known_json], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, i64>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    for (resource_id, after_raw, position) in rows {
        let after = after_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        let printed_ids = after
            .as_ref()
            .and_then(|a| a.get("saleItemIds"))
            .and_then(Value::as_array);
        let Some(printed_arr) = printed_ids else {
            if resource_id == service.table_id {
                return Ok(true);
            }
            if let Some(nums) = after
                .as_ref()
                .and_then(|a| a.get("saleNumbers"))
                .and_then(Value::as_array)
                && nums
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|n| sale_numbers.contains(n))
            {
                return Ok(true);
            }
            continue;
        };
        let printed_set: HashSet<&str> = printed_arr.iter().filter_map(Value::as_str).collect();
        if items.iter().any(|item| {
            lineage_of(&item.id, links, Some(position))
                .iter()
                .any(|id| printed_set.contains(id.as_str()))
        }) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[allow(clippy::too_many_arguments)]
pub fn preview_draft_discard(
    conn: &Connection,
    tenant_id: &str,
    active_site_id: Option<&str>,
    user_id: &str,
    role: &str,
    device_id: Option<&str>,
    sale_id: &str,
) -> Result<DiscardPreviewDto, SalesDraftError> {
    let sale = conn
        .prepare_cached(
            "SELECT id, status, total, currency_code, cash_session_id, table_id,
                    created_by, suspended_at, suspended_by, resumed_by, resumed_device_id
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
        )?
        .query_row(params![sale_id, tenant_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, f64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<String>>(10)?,
            ))
        })
        .optional()?;

    let Some((
        id,
        status,
        total,
        currency_code,
        cash_session_id,
        table_id,
        created_by,
        suspended_at,
        suspended_by,
        resumed_by,
        resumed_device_id,
    )) = sale
    else {
        return Err(SalesDraftError::SaleNotFound);
    };

    if status != "draft" {
        return Err(SalesDraftError::DraftRequired {
            operation: "discard",
            actual_status: status,
            message: "Only draft sales can be discarded",
        });
    }

    let can_discard = matches!(role, "manager" | "admin")
        || owns_active_draft_claim(
            suspended_at.as_deref(),
            resumed_by.as_deref(),
            resumed_device_id.as_deref(),
            user_id,
            device_id,
        )
        || owns_parked_draft(
            suspended_at.as_deref(),
            suspended_by.as_deref(),
            &created_by,
            user_id,
        );
    if !can_discard {
        return Err(SalesDraftError::SuspendOwnershipRequired {
            operation: "discard",
            message: "Only the cashier who owns this draft can discard it",
        });
    }

    let mut item_stmt = conn.prepare_cached(
        "SELECT si.id, si.product_id, si.quantity, si.product_name_snapshot, p.name
         FROM sale_items si
         LEFT JOIN products p
           ON p.id = si.product_id AND p.tenant_id = ?1
         WHERE si.sale_id = ?2",
    )?;
    let items: Vec<DraftSaleItemRow> = item_stmt
        .query_map(params![tenant_id, id], |r| {
            Ok(DraftSaleItemRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                quantity: r.get(2)?,
                frozen_name: r.get(3)?,
                catalog_name: r.get(4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let (prepared_sale_item_ids, precheck_printed) = if items.is_empty() {
        (HashSet::new(), false)
    } else {
        let service = read_service_for_discard(conn, tenant_id, &id)?;
        let item_id_refs: Vec<&str> = items.iter().map(|i| i.id.as_str()).collect();
        let links = if service.is_some() {
            read_split_links(conn, tenant_id, &item_id_refs)?
        } else {
            HashMap::new()
        };
        let service_sale_ids: Vec<String> = service
            .as_ref()
            .map(|s| s.checks.iter().map(|(sid, _)| sid.clone()).collect())
            .unwrap_or_else(|| vec![id.clone()]);
        let prepared =
            read_prepared_items(conn, tenant_id, &id, &service_sale_ids, &links, &items)?;
        let precheck = match service.as_ref() {
            Some(svc) => read_precheck_printed(conn, tenant_id, svc, &links, &items)?,
            None => false,
        };
        (prepared, precheck)
    };

    let controlled = !prepared_sale_item_ids.is_empty() || precheck_printed;
    let approval = if controlled {
        let draft_site = resolve_draft_site_evidence(
            conn,
            tenant_id,
            &id,
            cash_session_id.as_deref(),
            table_id.as_deref(),
        )?;
        let policy_site_id = draft_site
            .site_id
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| active_site_id.filter(|s| !s.is_empty()))
            .unwrap_or("");
        if policy_site_id.is_empty() && role != "admin" {
            return Err(SalesDraftError::CashSessionSiteRequired);
        }
        let evaluation = evaluate_shift_loss_prevention(
            conn,
            tenant_id,
            policy_site_id,
            user_id,
            role,
            "sale_discard",
            total,
        )?;
        let requires_approval = evaluation
            .get("requiresApproval")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let needs_grant = requires_approval || !can_role_approve_action(role, "sale_discard");
        if needs_grant && active_site_id != Some(policy_site_id) {
            return Err(SalesDraftError::DiscardSiteMismatch);
        }
        summarize_shift_approval(&evaluation)
    } else {
        ShiftApprovalSummary {
            required: false,
            reason: None,
            limit_amount: None,
        }
    };

    let prepared_lines: Vec<PreparedLineDto> = items
        .into_iter()
        .filter(|item| prepared_sale_item_ids.contains(&item.id))
        .map(|item| PreparedLineDto {
            name: item
                .frozen_name
                .or(item.catalog_name)
                .unwrap_or(item.product_id),
            quantity: item.quantity,
        })
        .collect();

    Ok(DiscardPreviewDto {
        controlled,
        prepared_lines,
        precheck_printed,
        amount: total,
        currency_code,
        approval,
    })
}

// ============================================================================
// sales.resume
// ============================================================================

#[allow(clippy::too_many_arguments)]
pub fn resume_sale_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    active_site_id: Option<&str>,
    actor_id: &str,
    actor_role: &str,
    sale_id: &str,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<(), SalesDraftError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let existing = tx
        .prepare_cached(
            "SELECT id, status, cash_session_id, table_id, suspended_at, suspended_by,
                    resumed_by, resumed_device_id, suspended_label, sync_version
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
        )?
        .query_row(params![sale_id, tenant_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<i64>>(9)?,
            ))
        })
        .optional()?;

    let Some((
        id,
        status,
        cash_session_id,
        table_id,
        suspended_at,
        suspended_by,
        resumed_by,
        resumed_device_id,
        suspended_label,
        prev_sync_version,
    )) = existing
    else {
        return Err(SalesDraftError::SaleNotFound);
    };

    let is_own_recovery_claim =
        status == "draft" && suspended_at.is_none() && resumed_by.as_deref() == Some(actor_id);
    if status != "draft" || (suspended_at.is_none() && !is_own_recovery_claim) {
        return Err(SalesDraftError::SaleNotSuspended);
    }

    let draft_site = resolve_draft_site_evidence(
        &tx,
        tenant_id,
        &id,
        cash_session_id.as_deref(),
        table_id.as_deref(),
    )?;
    let is_owner =
        suspended_by.as_deref() == Some(actor_id) || resumed_by.as_deref() == Some(actor_id);
    let can_override = matches!(actor_role, "manager" | "admin");
    let can_restaurant_handoff =
        actor_role == "cashier" && is_same_site_restaurant_handoff(&draft_site, active_site_id);
    if !is_owner && !can_override && !can_restaurant_handoff {
        return Err(SalesDraftError::SuspendOwnershipRequired {
            operation: "resume",
            message: "Only the cashier who suspended this sale can resume it",
        });
    }

    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    let result_ref = create_sale_resource_command_result_ref(sale_id);

    // Own-device recovery retry is a semantic no-op; complete the envelope and return.
    if is_own_recovery_claim && resumed_device_id.as_deref() == Some(idem_guard.device_id) {
        complete_command_in_tx(
            &tx,
            &lookup,
            &idem_guard.identity,
            idem_guard.reservation_id,
            idem_guard.request_hash,
            &result_ref,
        )?;
        tx.commit()?;
        return Ok(());
    }

    let next_sync_version = prev_sync_version.unwrap_or(0) + 1;
    let changed = tx.execute(
        "UPDATE sales
         SET suspended_at = NULL,
             suspended_by = NULL,
             resumed_by = ?1,
             resumed_device_id = ?2,
             suspended_label = NULL,
             sync_status = 'pending',
             sync_version = ?3,
             updated_at = ?4
         WHERE id = ?5 AND tenant_id = ?6 AND status = 'draft'",
        params![
            actor_id,
            idem_guard.device_id,
            next_sync_version,
            now,
            sale_id,
            tenant_id,
        ],
    )?;
    if changed != 1 {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "Draft sale changed while it was being resumed",
            details: None,
        });
    }

    let before_val = json!({
        "status": "draft",
        "suspendedAt": suspended_at,
        "suspendedBy": suspended_by,
        "resumedBy": resumed_by,
        "resumedDeviceId": resumed_device_id,
        "suspendedLabel": suspended_label,
    });
    let after_val = json!({
        "status": "draft",
        "suspendedAt": Value::Null,
        "suspendedBy": Value::Null,
        "resumedBy": actor_id,
        "resumedDeviceId": idem_guard.device_id,
        "suspendedLabel": Value::Null,
    });
    let mut meta = Map::new();
    if let Some(ref orig_suspended_by) = suspended_by
        && orig_suspended_by != actor_id
    {
        if can_restaurant_handoff {
            meta.insert("restaurantHandoff".to_string(), json!(true));
            if let Some(ref rest) = draft_site.restaurant {
                meta.insert("restaurantServiceId".to_string(), json!(rest.service_id));
            }
            meta.insert("originalSuspendedBy".to_string(), json!(orig_suspended_by));
        } else {
            meta.insert("override".to_string(), json!(true));
            meta.insert("originalSuspendedBy".to_string(), json!(orig_suspended_by));
        }
    }
    let meta_val = Value::Object(meta);

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sale.resume",
            resource_type: "sale",
            resource_id: sale_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": sale_id,
        "status": "draft",
        "suspendedAt": Value::Null,
        "suspendedBy": Value::Null,
        "resumedBy": actor_id,
        "resumedDeviceId": idem_guard.device_id,
        "suspendedLabel": Value::Null,
        "tableId": table_id,
        "syncVersion": next_sync_version,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: sale_id,
            operation: "update",
            data: &sync_data,
            operation_id: Some(operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;

    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &result_ref,
    )?;

    tx.commit()?;
    Ok(())
}

// ============================================================================
// sales.suspend (retail fast path; restaurant table or KDS falls back cleanly)
// ============================================================================

/// Returns true when `sales.suspend` can run natively in Rust without invoking
/// restaurant-check adoption or KDS ticket reconciliation/submission.
pub fn is_suspend_fast_path_eligible(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
    requested_table_id: Option<&str>,
) -> Result<bool, DbError> {
    if requested_table_id.is_some() {
        return Ok(false);
    }
    if sale_record_needs_fastify_fallback(conn, tenant_id, sale_id)? {
        return Ok(false);
    }
    if is_module_active_for_tenant(conn, tenant_id, "kds")? {
        return Ok(false);
    }

    let existing_table: Option<Option<String>> = conn
        .prepare_cached("SELECT table_id FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1")?
        .query_row(params![sale_id, tenant_id], |r| r.get(0))
        .optional()?;
    if existing_table.flatten().is_some() {
        return Ok(false);
    }

    let has_kds_orders: bool = conn
        .prepare_cached(
            "SELECT EXISTS (
                SELECT 1 FROM kds_orders WHERE tenant_id = ?1 AND sale_id = ?2
             )",
        )?
        .query_row(params![tenant_id, sale_id], |r| r.get(0))?;
    if has_kds_orders {
        return Ok(false);
    }

    let has_kds_lines: bool = conn
        .prepare_cached(
            "SELECT EXISTS (
                SELECT 1 FROM kds_order_lines l
                WHERE l.tenant_id = ?1
                  AND (
                      l.current_sale_id = ?2
                      OR l.source_sale_item_id IN (
                          SELECT si.id FROM sale_items si WHERE si.sale_id = ?2
                      )
                  )
             )",
        )?
        .query_row(params![tenant_id, sale_id], |r| r.get(0))?;
    Ok(!has_kds_lines)
}

#[allow(clippy::too_many_arguments)]
pub fn suspend_retail_sale_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    active_site_id: Option<&str>,
    actor_id: &str,
    actor_role: &str,
    sale_id: &str,
    label_input: Option<&str>,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<(), SalesDraftError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if !is_suspend_fast_path_eligible(&tx, tenant_id, sale_id, None)? {
        return Err(SalesDraftError::FallbackRequired);
    }

    let existing = tx
        .prepare_cached(
            "SELECT id, status, cash_session_id, table_id, created_by, suspended_at,
                    suspended_by, resumed_by, resumed_device_id, suspended_label, sync_version
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
        )?
        .query_row(params![sale_id, tenant_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, Option<i64>>(10)?,
            ))
        })
        .optional()?;

    let Some((
        id,
        status,
        cash_session_id,
        table_id,
        created_by,
        suspended_at,
        suspended_by,
        resumed_by,
        resumed_device_id,
        suspended_label,
        prev_sync_version,
    )) = existing
    else {
        return Err(SalesDraftError::SaleNotFound);
    };

    if status != "draft" {
        return Err(SalesDraftError::DraftRequired {
            operation: "suspend",
            actual_status: status,
            message: "Only draft sales can be suspended",
        });
    }

    let draft_site = resolve_draft_site_evidence(
        &tx,
        tenant_id,
        &id,
        cash_session_id.as_deref(),
        table_id.as_deref(),
    )?;
    let owns_active = owns_active_draft_claim(
        suspended_at.as_deref(),
        resumed_by.as_deref(),
        resumed_device_id.as_deref(),
        actor_id,
        Some(idem_guard.device_id),
    );
    let owns_parked = owns_parked_draft(
        suspended_at.as_deref(),
        suspended_by.as_deref(),
        &created_by,
        actor_id,
    );
    let owns_draft = owns_active || owns_parked;
    let can_override = matches!(actor_role, "manager" | "admin");
    let can_restaurant_handoff = suspended_at.is_some()
        && actor_role == "cashier"
        && is_same_site_restaurant_handoff(&draft_site, active_site_id);
    if !owns_active && !owns_parked && !can_override && !can_restaurant_handoff {
        return Err(SalesDraftError::SuspendOwnershipRequired {
            operation: "suspend",
            message: "Only the cashier who owns this active draft can suspend it",
        });
    }

    let label: Option<&str> = label_input.filter(|s| !s.is_empty());
    let next_sync_version = prev_sync_version.unwrap_or(0) + 1;
    let changed = tx.execute(
        "UPDATE sales
         SET suspended_at = ?1,
             suspended_by = ?2,
             resumed_by = NULL,
             resumed_device_id = NULL,
             suspended_label = ?3,
             table_id = ?4,
             sync_status = 'pending',
             sync_version = ?5,
             updated_at = ?1
         WHERE id = ?6 AND tenant_id = ?7 AND status = 'draft'",
        params![
            now,
            actor_id,
            label,
            table_id,
            next_sync_version,
            sale_id,
            tenant_id,
        ],
    )?;
    if changed != 1 {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "Draft sale changed while it was being suspended",
            details: None,
        });
    }

    let before_val = json!({
        "status": status,
        "suspendedAt": suspended_at,
        "suspendedBy": suspended_by,
        "resumedBy": resumed_by,
        "resumedDeviceId": resumed_device_id,
        "suspendedLabel": suspended_label,
        "tableId": table_id,
    });
    let after_val = json!({
        "status": "draft",
        "suspendedAt": now,
        "suspendedBy": actor_id,
        "resumedBy": Value::Null,
        "resumedDeviceId": Value::Null,
        "suspendedLabel": label,
        "tableId": table_id,
    });
    let mut meta = Map::new();
    if let Some(lbl) = label {
        meta.insert("label".to_string(), json!(lbl));
    }
    if !owns_draft && can_restaurant_handoff {
        meta.insert("restaurantHandoff".to_string(), json!(true));
        if let Some(ref rest) = draft_site.restaurant {
            meta.insert("restaurantServiceId".to_string(), json!(rest.service_id));
        }
        meta.insert("originalCreatedBy".to_string(), json!(created_by));
        if let Some(ref orig_sb) = suspended_by {
            meta.insert("originalSuspendedBy".to_string(), json!(orig_sb));
        }
    } else if !owns_draft {
        meta.insert("override".to_string(), json!(true));
        meta.insert("originalCreatedBy".to_string(), json!(created_by));
        if let Some(ref orig_sb) = suspended_by {
            meta.insert("originalSuspendedBy".to_string(), json!(orig_sb));
        }
    }
    let meta_val = Value::Object(meta);

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sale.park",
            resource_type: "sale",
            resource_id: sale_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": sale_id,
        "status": "draft",
        "suspendedAt": now,
        "suspendedBy": actor_id,
        "resumedBy": Value::Null,
        "resumedDeviceId": Value::Null,
        "suspendedLabel": label,
        "tableId": table_id,
        "syncVersion": next_sync_version,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: sale_id,
            operation: "update",
            data: &sync_data,
            operation_id: Some(operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;

    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    let result_ref = create_sale_resource_command_result_ref(sale_id);
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &result_ref,
    )?;

    tx.commit()?;
    Ok(())
}

// ============================================================================
// sales.changeTable
// ============================================================================

struct ActiveTableSummary {
    id: String,
    seat_count: Option<i64>,
}

fn assert_active_table_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    table_id: &str,
) -> Result<ActiveTableSummary, SalesDraftError> {
    let row: Option<(String, Option<i64>, i64)> = tx
        .query_row(
            "SELECT id, seat_count, is_active
             FROM restaurant_tables
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3
             LIMIT 1",
            params![table_id, tenant_id, site_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((id, seat_count, is_active)) = row else {
        return Err(SalesDraftError::RestaurantTableNotFound {
            message: "Restaurant table was not found at the active site".to_string(),
            details: json!({ "tableId": table_id, "siteId": site_id }),
        });
    };
    if is_active == 0 {
        return Err(SalesDraftError::RestaurantTableNotFound {
            message: "Restaurant table was not found at the active site".to_string(),
            details: json!({ "tableId": table_id, "siteId": site_id }),
        });
    }
    Ok(ActiveTableSummary { id, seat_count })
}

fn assert_no_reservation_hold_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    table_id: &str,
    now: &str,
) -> Result<(), SalesDraftError> {
    let held: Option<String> = tx
        .query_row(
            "SELECT id
             FROM restaurant_reservations
             WHERE tenant_id = ?1 AND table_id = ?2
               AND (
                   status = 'arrived'
                   OR (status = 'booked' AND starts_at <= ?3 AND ends_at > ?3)
               )
             LIMIT 1",
            params![tenant_id, table_id, now],
            |r| r.get(0),
        )
        .optional()?;
    if held.is_some() {
        return Err(SalesDraftError::ReservationTableHeld);
    }
    Ok(())
}

fn move_restaurant_check_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    sale_id: &str,
    target_table_id: Option<&str>,
    now: &str,
) -> Result<(), SalesDraftError> {
    let check: Option<(String, String, String)> = tx
        .query_row(
            "SELECT id, service_id, status
             FROM restaurant_checks
             WHERE tenant_id = ?1 AND sale_id = ?2
             LIMIT 1",
            params![tenant_id, sale_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((_check_id, service_id, check_status)) = check else {
        return Ok(());
    };
    if check_status != "open" {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "Only an open restaurant check can move to another table",
            details: None,
        });
    }
    let Some(target_tid) = target_table_id else {
        return Err(SalesDraftError::RestaurantServiceTableRequired);
    };

    struct OpenServiceRow {
        id: String,
        site_id: String,
        table_id: String,
        status: String,
        guest_count: Option<i64>,
        version: i64,
    }
    let source_service: Option<OpenServiceRow> = tx
        .query_row(
            "SELECT id, site_id, table_id, status, guest_count, version
             FROM restaurant_services
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![service_id, tenant_id],
            |r| {
                Ok(OpenServiceRow {
                    id: r.get(0)?,
                    site_id: r.get(1)?,
                    table_id: r.get(2)?,
                    status: r.get(3)?,
                    guest_count: r.get(4)?,
                    version: r.get(5)?,
                })
            },
        )
        .optional()?;
    let Some(source_service) = source_service else {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "Restaurant check has no open service at its sale site",
            details: None,
        });
    };
    if source_service.status != "open" || source_service.site_id != site_id {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "Restaurant check has no open service at its sale site",
            details: None,
        });
    }

    let source_sale: Option<(String, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT status, suspended_at, table_id
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![sale_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let Some((sale_status, suspended_at, sale_table_id)) = source_sale else {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "Restaurant check does not match its suspended sale and physical table",
            details: None,
        });
    };
    if sale_status != "draft"
        || suspended_at.is_none()
        || (sale_table_id.as_deref() != Some(source_service.table_id.as_str())
            && sale_table_id.as_deref() != Some(target_tid))
    {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "Restaurant check does not match its suspended sale and physical table",
            details: None,
        });
    }

    assert_active_table_in_tx(tx, tenant_id, site_id, &source_service.table_id)?;
    if source_service.table_id == target_tid {
        return Ok(());
    }
    if !is_module_active_for_tenant(tx, tenant_id, "dine-in")? {
        return Err(SalesDraftError::ModuleNotActivated {
            module_id: "dine-in",
        });
    }
    let target_table = assert_active_table_in_tx(tx, tenant_id, site_id, target_tid)?;
    assert_no_reservation_hold_in_tx(tx, tenant_id, &target_table.id, now)?;
    if let (Some(guest_count), Some(seat_count)) =
        (source_service.guest_count, target_table.seat_count)
        && guest_count > seat_count
    {
        return Err(SalesDraftError::RestaurantServiceCapacityExceeded {
            guest_count,
            seat_count,
        });
    }

    let source_check_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_checks
         WHERE tenant_id = ?1 AND service_id = ?2",
        params![tenant_id, source_service.id],
        |r| r.get(0),
    )?;
    let source_has_another_draft = tx
        .query_row(
            "SELECT id FROM sales
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'draft' AND id != ?3
             LIMIT 1",
            params![tenant_id, source_service.table_id, sale_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    let target_has_open_service = tx
        .query_row(
            "SELECT id FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![tenant_id, target_tid],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    let target_has_draft = tx
        .query_row(
            "SELECT id FROM sales
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'draft' AND id != ?3
             LIMIT 1",
            params![tenant_id, target_tid, sale_id],
            |r| r.get::<_, String>(0),
        )
        .optional()?
        .is_some();
    if source_check_count != 1
        || source_has_another_draft
        || target_has_open_service
        || target_has_draft
    {
        return Err(
            SalesDraftError::RestaurantServicePartyReassignmentRequired {
                details: json!({
                    "sourceCheckCount": source_check_count,
                    "sourceHasAnotherDraft": source_has_another_draft,
                    "targetOccupied": target_has_open_service || target_has_draft,
                }),
            },
        );
    }

    let changed = tx.execute(
        "UPDATE restaurant_services
         SET table_id = ?1, version = ?2, updated_at = ?3
         WHERE id = ?4 AND tenant_id = ?5 AND table_id = ?6
           AND status = 'open' AND version = ?7",
        params![
            target_table.id,
            source_service.version + 1,
            now,
            source_service.id,
            tenant_id,
            source_service.table_id,
            source_service.version,
        ],
    )?;
    if changed != 1 {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "Restaurant service changed while it was moving tables",
            details: None,
        });
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ensure_restaurant_check_for_suspended_sale_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    sale_id: &str,
    table_id: &str,
    label: Option<&str>,
    now: &str,
) -> Result<(), SalesDraftError> {
    let existing_check: Option<String> = tx
        .query_row(
            "SELECT id FROM restaurant_checks
             WHERE tenant_id = ?1 AND sale_id = ?2
             LIMIT 1",
            params![tenant_id, sale_id],
            |r| r.get(0),
        )
        .optional()?;
    if existing_check.is_some() {
        return move_restaurant_check_in_tx(tx, tenant_id, site_id, sale_id, Some(table_id), now);
    }

    if !is_module_active_for_tenant(tx, tenant_id, "dine-in")? {
        return Err(SalesDraftError::ModuleNotActivated {
            module_id: "dine-in",
        });
    }
    assert_active_table_in_tx(tx, tenant_id, site_id, table_id)?;

    let existing_service: Option<(String, String)> = tx
        .query_row(
            "SELECT id, site_id
             FROM restaurant_services
             WHERE tenant_id = ?1 AND table_id = ?2 AND status = 'open'
             LIMIT 1",
            params![tenant_id, table_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let service_id = match existing_service {
        Some((sid, svc_site)) => {
            if svc_site != site_id {
                return Err(SalesDraftError::RestaurantServiceStateInvalid {
                    message: "The open restaurant service belongs to another site",
                    details: None,
                });
            }
            sid
        }
        None => {
            assert_no_reservation_hold_in_tx(tx, tenant_id, table_id, now)?;
            let new_sid = nanoid_21();
            tx.execute(
                "INSERT INTO restaurant_services (
                    id, tenant_id, site_id, table_id, status, guest_count,
                    opened_by, opened_at, closed_by, closed_at,
                    bill_requested_at, bill_requested_by, pending_rounds,
                    version, created_at, updated_at
                 ) VALUES (?1, ?2, ?3, ?4, 'open', NULL, ?5, ?6, NULL, NULL, NULL, NULL, NULL, 1, ?6, ?6)",
                params![new_sid, tenant_id, site_id, table_id, actor_id, now],
            )?;
            new_sid
        }
    };

    let open_checks: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_checks
         WHERE tenant_id = ?1 AND service_id = ?2 AND status = 'open'",
        params![tenant_id, service_id],
        |r| r.get(0),
    )?;
    if open_checks >= RESTAURANT_MAX_OPEN_CHECKS {
        return Err(SalesDraftError::RestaurantServiceLimitReached {
            message: "The restaurant service reached the maximum number of open checks",
            details: json!({ "maximumOpenChecks": RESTAURANT_MAX_OPEN_CHECKS }),
        });
    }

    let item_ids: Vec<String> = {
        let mut stmt = tx.prepare("SELECT id FROM sale_items WHERE sale_id = ?1")?;
        stmt.query_map(params![sale_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };

    let current_line_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_check_lines cl
         INNER JOIN restaurant_checks rc
           ON rc.id = cl.check_id AND rc.tenant_id = ?1
         WHERE cl.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'",
        params![tenant_id, service_id],
        |r| r.get(0),
    )?;
    let current_modifier_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM restaurant_line_modifiers m
         INNER JOIN restaurant_check_lines cl
           ON cl.id = m.check_line_id AND cl.tenant_id = ?1
         INNER JOIN restaurant_checks rc
           ON rc.id = cl.check_id AND rc.tenant_id = ?1
         WHERE m.tenant_id = ?1 AND rc.service_id = ?2 AND rc.status = 'open'",
        params![tenant_id, service_id],
        |r| r.get(0),
    )?;
    let requested_lines = item_ids.len() as i64;
    if current_line_count + requested_lines > RESTAURANT_MAX_OPEN_LINES
        || current_modifier_count > RESTAURANT_MAX_OPEN_MODIFIERS
    {
        return Err(SalesDraftError::RestaurantServiceLimitReached {
            message: "Settle or split existing checks before adding more lines to this table service",
            details: json!({
                "currentLineCount": current_line_count,
                "requestedLineCount": requested_lines,
                "maximumLineCount": RESTAURANT_MAX_OPEN_LINES,
                "currentModifierCount": current_modifier_count,
                "requestedModifierCount": 0,
                "maximumModifierCount": RESTAURANT_MAX_OPEN_MODIFIERS,
            }),
        });
    }

    let check_id = nanoid_21();
    tx.execute(
        "INSERT INTO restaurant_checks (
            id, tenant_id, service_id, sale_id, label, status,
            opened_by, opened_at, version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'open', ?6, ?7, 1, ?7, ?7)",
        params![
            check_id, tenant_id, service_id, sale_id, label, actor_id, now
        ],
    )?;
    for item_id in item_ids {
        tx.execute(
            "INSERT INTO restaurant_check_lines (
                id, tenant_id, check_id, sale_item_id, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![nanoid_21(), tenant_id, check_id, item_id, now],
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub fn change_sale_table_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    sale_id: &str,
    table_id: Option<&str>,
    operation_id: &str,
    idem_guard: &TxIdempotencyGuard<'_>,
) -> Result<(), SalesDraftError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    struct ExistingSale {
        id: String,
        sale_number: String,
        status: String,
        suspended_at: Option<String>,
        suspended_by: Option<String>,
        suspended_label: Option<String>,
        cash_session_id: Option<String>,
        table_id: Option<String>,
        sync_version: Option<i64>,
    }
    let existing: Option<ExistingSale> = tx
        .query_row(
            "SELECT id, sale_number, status, suspended_at, suspended_by,
                    suspended_label, cash_session_id, table_id, sync_version
             FROM sales
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![sale_id, tenant_id],
            |r| {
                Ok(ExistingSale {
                    id: r.get(0)?,
                    sale_number: r.get(1)?,
                    status: r.get(2)?,
                    suspended_at: r.get(3)?,
                    suspended_by: r.get(4)?,
                    suspended_label: r.get(5)?,
                    cash_session_id: r.get(6)?,
                    table_id: r.get(7)?,
                    sync_version: r.get(8)?,
                })
            },
        )
        .optional()?;
    let Some(existing) = existing else {
        return Err(SalesDraftError::SaleNotFound);
    };
    if existing.status != "draft" || existing.suspended_at.is_none() {
        return Err(SalesDraftError::ChangeTableInvalidStatus {
            actual_status: existing.status,
            suspended: existing.suspended_at.is_some(),
        });
    }
    if table_id.is_some() && !is_module_active_for_tenant(&tx, tenant_id, "dine-in")? {
        return Err(SalesDraftError::ModuleNotActivated {
            module_id: "dine-in",
        });
    }

    let draft_site = resolve_draft_site_evidence(
        &tx,
        tenant_id,
        &existing.id,
        existing.cash_session_id.as_deref(),
        existing.table_id.as_deref(),
    )?;
    if table_id.is_some() && draft_site.site_id.is_none() {
        return Err(SalesDraftError::DraftSiteUnknown {
            message: "The draft site must be reconciled before moving it to a table",
            details: json!({ "saleId": existing.id, "tableId": table_id }),
        });
    }
    if table_id.is_none() && draft_site.restaurant.is_none() && existing.cash_session_id.is_none() {
        return Err(SalesDraftError::DraftSiteUnknown {
            message: "The current table is the draft's only remaining site evidence",
            details: json!({ "saleId": existing.id, "tableId": existing.table_id }),
        });
    }

    let resolved_table: Option<(String, String)> = match table_id {
        Some(tid) => {
            let site_id = draft_site.site_id.as_deref().unwrap_or("");
            let found: Option<(String, String)> = tx
                .query_row(
                    "SELECT id, name
                     FROM restaurant_tables
                     WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 AND site_id = ?3
                     LIMIT 1",
                    params![tid, tenant_id, site_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            if found.is_none() {
                return Err(SalesDraftError::RestaurantTableNotFound {
                    message: format!("Restaurant table {tid} not found for this tenant"),
                    details: json!({
                        "tenantId": tenant_id,
                        "tableId": tid,
                        "siteId": draft_site.site_id,
                    }),
                });
            }
            found
        }
        None => None,
    };

    let prior_table_name: Option<String> = match existing.table_id.as_deref() {
        Some(prev_tid) => tx
            .query_row(
                "SELECT name FROM restaurant_tables
                 WHERE id = ?1 AND tenant_id = ?2
                 LIMIT 1",
                params![prev_tid, tenant_id],
                |r| r.get(0),
            )
            .optional()?,
        None => None,
    };

    let next_table_id = resolved_table.as_ref().map(|(id, _)| id.as_str());
    let next_label = resolved_table
        .as_ref()
        .map(|(_, name)| name.clone())
        .or_else(|| existing.suspended_label.clone());

    let effective_site_id = draft_site.site_id.as_deref().unwrap_or("");
    move_restaurant_check_in_tx(
        &tx,
        tenant_id,
        effective_site_id,
        sale_id,
        next_table_id,
        &now,
    )?;

    let next_sync_version = existing.sync_version.unwrap_or(0) + 1;
    let changed = tx.execute(
        "UPDATE sales
         SET table_id = ?1, suspended_label = ?2, sync_status = 'pending',
             sync_version = ?3, updated_at = ?4
         WHERE id = ?5 AND tenant_id = ?6 AND status = 'draft'",
        params![
            next_table_id,
            next_label,
            next_sync_version,
            now,
            sale_id,
            tenant_id,
        ],
    )?;
    if changed != 1 {
        return Err(SalesDraftError::RestaurantServiceStateInvalid {
            message: "Draft sale changed while it was moving tables",
            details: None,
        });
    }

    if let Some((ref target_tid, _)) = resolved_table {
        ensure_restaurant_check_for_suspended_sale_in_tx(
            &tx,
            tenant_id,
            effective_site_id,
            actor_id,
            sale_id,
            target_tid,
            next_label.as_deref(),
            &now,
        )?;
    }

    let before_val = json!({
        "tableId": existing.table_id,
        "suspendedLabel": existing.suspended_label,
    });
    let after_val = json!({
        "tableId": next_table_id,
        "suspendedLabel": next_label,
    });
    let mut meta = Map::new();
    meta.insert("saleNumber".to_string(), json!(existing.sale_number));
    if let Some(prev) = prior_table_name {
        meta.insert("priorTableName".to_string(), json!(prev));
    }
    if let Some((_, ref next_name)) = resolved_table {
        meta.insert("nextTableName".to_string(), json!(next_name));
    }
    if let Some(ref orig) = existing.suspended_by
        && orig != actor_id
    {
        meta.insert("override".to_string(), json!(true));
        meta.insert("originalSuspendedBy".to_string(), json!(orig));
    }
    let meta_val = Value::Object(meta);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "sale.changeTable",
            resource_type: "sale",
            resource_id: sale_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": sale_id,
        "status": "draft",
        "tableId": next_table_id,
        "suspendedLabel": next_label,
        "syncVersion": next_sync_version,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "sales",
            entity_id: sale_id,
            operation: "update",
            data: &sync_data,
            operation_id: Some(operation_id),
            idempotency_key: Some(idem_guard.idempotency_key),
            device_id: Some(idem_guard.device_id),
        },
    )?;

    reconcile_kitchen_sale_relocation_in_tx(
        &tx,
        anchor_key,
        tenant_id,
        effective_site_id,
        actor_id,
        sale_id,
    )?;

    let lookup = IdempotencyLookup {
        tenant_id,
        device_id: idem_guard.device_id,
        idempotency_key: idem_guard.idempotency_key,
        operation_kind: idem_guard.operation_kind,
    };
    let result_ref = create_sale_resource_command_result_ref(sale_id);
    complete_command_in_tx(
        &tx,
        &lookup,
        &idem_guard.identity,
        idem_guard.reservation_id,
        idem_guard.request_hash,
        &result_ref,
    )?;

    tx.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comanda_paper_helper_treats_pre_write_errors_as_unprinted() {
        assert!(comanda_may_have_printed("printed", None, None));
        assert!(comanda_may_have_printed("submitting", None, None));
        assert!(comanda_may_have_printed(
            "failed",
            Some(&json!({ "mayHavePrinted": true })),
            Some(&json!({ "errorCode": "DEVICE_OFFLINE" }))
        ));
        assert!(!comanda_may_have_printed(
            "failed",
            Some(&json!({})),
            Some(&json!({ "errorCode": "DEVICE_OFFLINE" }))
        ));
        assert!(comanda_may_have_printed(
            "failed",
            Some(&json!({})),
            Some(&json!({ "errorCode": "TRANSPORT_WRITE_FAILED" }))
        ));
        assert!(!comanda_may_have_printed("queued", Some(&json!({})), None));
    }

    #[test]
    fn parse_legacy_kitchen_items_rejects_duplicates_and_oversized() {
        let ok = parse_legacy_kitchen_items(
            r#"[{"saleItemId":"si1","productId":"p1","productName":"Burger","quantity":2}]"#,
        )
        .unwrap();
        assert_eq!(ok, vec![("si1".to_string(), "p1".to_string())]);

        let dup = parse_legacy_kitchen_items(
            r#"[{"saleItemId":"si1","productId":"p1","productName":"A","quantity":1},{"saleItemId":"si1","productId":"p2","productName":"B","quantity":1}]"#,
        );
        assert!(matches!(
            dup,
            Err(SalesDraftError::KdsSnapshotInvalid { .. })
        ));

        let blank_name = parse_legacy_kitchen_items(
            r#"[{"saleItemId":"si1","productId":"p1","productName":"   ","quantity":1}]"#,
        );
        assert!(matches!(
            blank_name,
            Err(SalesDraftError::KdsSnapshotInvalid { .. })
        ));
    }

    #[test]
    fn lineage_stops_at_since_and_breaks_cycles() {
        let mut links = HashMap::new();
        links.insert(
            "child".to_string(),
            SplitLink {
                source_sale_item_id: "mid".to_string(),
                position: 20,
            },
        );
        links.insert(
            "mid".to_string(),
            SplitLink {
                source_sale_item_id: "root".to_string(),
                position: 10,
            },
        );
        assert_eq!(
            lineage_of("child", &links, None),
            vec!["child", "mid", "root"]
        );
        assert_eq!(lineage_of("child", &links, Some(15)), vec!["child", "mid"]);
        assert_eq!(lineage_of("child", &links, Some(25)), vec!["child"]);
    }
}
