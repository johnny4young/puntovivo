//! Transactional purchasing and purchase-order mutations:
//! - `orders.{create,submitDraft,void}`
//! - `purchases.{create,createFromOrder,returnPurchase,void}`
//!
//! Handles aggregate, lot-tracked, and serialized stock natively with full
//! integer-cent valuation, pharmacy lot-event/recall custody, and FNE ledger parity.

use std::collections::{HashMap, HashSet};

use chrono::Utc;
use rusqlite::types::Value as SqlValue;
use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params, params_from_iter,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::inventory::ensure_inventory_balances_for_site_in_tx;
use crate::inventory_lots::{
    ExactLotAllocation, InventoryLotsError, ReceiveInventoryLotParams,
    consume_exact_inventory_lots_in_tx, enqueue_inventory_lot_snapshots_in_tx,
    receive_inventory_lot_in_tx,
};
use crate::inventory_write::{
    InventoryWriteError, ValueDeltaCents, apply_inventory_balance_delta_full_in_tx,
    assert_aggregate_stock_mutation_allowed, ensure_primary_inventory_balance_snapshot,
    from_cents_f64, get_product_stock_total_in_tx, get_site_on_hand_in_tx,
    plan_receipt_reversal_cents, prepare_product_receipt_in_tx, read_product_valuation,
    resolve_write_site_id_or_reject_multi_site, round_quantity, settle_debited_balance,
    sync_catalog_cost_from_pools_in_tx, to_cents_i128,
};
use crate::locale::{
    BusinessClockError, assert_tenant_business_clock_current, resolve_tenant_business_clock,
};
use crate::money::round_money;
use crate::pharmacy::{
    InventoryLotEventSnapshot, PharmacyCommandMeta, PharmacyError,
    read_lot_events_page_newest_first, write_inventory_lot_event_in_tx,
};
use crate::pharmacy_compliance::{
    FneLedgerMovement, FneLedgerScope, append_fne_ledger_entries_in_tx,
    find_effective_fne_authorization,
};
use crate::product_serials::normalize_serial_number;
use crate::provider_payables::find_linked_payable_invoice_id;
use crate::purchasing::{
    OrderDetailRecord, PurchaseDetailRecord, get_order_record, get_purchase_record,
};
use crate::sales_create::allocate_inventory_value_cents;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

const QUANTITY_EPSILON: f64 = 1e-6;
const STOCK_EPSILON: f64 = 1e-9;

#[derive(Debug)]
pub enum PurchasingWriteError {
    NotFound(String),
    NotFoundWithCode {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Forbidden {
        error_code: Option<&'static str>,
        message: String,
    },
    Conflict {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    PreconditionFailed {
        error_code: &'static str,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for PurchasingWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for PurchasingWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for PurchasingWriteError {
    fn from(err: BusinessClockError) -> Self {
        match err {
            BusinessClockError::InvalidTimezone => Self::PreconditionFailed {
                error_code: "TENANT_TIMEZONE_INVALID",
                message: "Tenant business timezone is unsupported".to_string(),
            },
            BusinessClockError::StaleLocale | BusinessClockError::StaleBusinessDate => {
                Self::Conflict {
                    error_code: Some("STALE_VERSION"),
                    message: "Tenant business clock changed before transaction acquired"
                        .to_string(),
                    details: None,
                }
            }
            BusinessClockError::Db(e) => Self::Db(e),
        }
    }
}

impl From<InventoryLotsError> for PurchasingWriteError {
    fn from(err: InventoryLotsError) -> Self {
        match err {
            InventoryLotsError::NotFound {
                error_code,
                message,
                details,
            } => Self::NotFoundWithCode {
                error_code,
                message,
                details,
            },
            InventoryLotsError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details,
            },
            InventoryLotsError::Forbidden {
                error_code,
                message,
            } => Self::Forbidden {
                error_code: Some(error_code),
                message,
            },
            InventoryLotsError::Conflict {
                error_code,
                message,
                details,
            } => Self::Conflict {
                error_code: Some(error_code),
                message,
                details,
            },
            InventoryLotsError::PreconditionFailed {
                error_code,
                message,
            } => Self::PreconditionFailed {
                error_code,
                message,
            },
            InventoryLotsError::Db(e) => Self::Db(e),
        }
    }
}

impl From<PharmacyError> for PurchasingWriteError {
    fn from(err: PharmacyError) -> Self {
        match err {
            PharmacyError::NotFound {
                error_code,
                message,
                details,
            } => Self::NotFoundWithCode {
                error_code,
                message,
                details,
            },
            PharmacyError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code: Some(error_code),
                message,
                details,
            },
            PharmacyError::Forbidden {
                error_code,
                message,
                ..
            } => Self::Forbidden {
                error_code: Some(error_code),
                message,
            },
            PharmacyError::Conflict {
                error_code,
                message,
                details,
            } => Self::Conflict {
                error_code: Some(error_code),
                message,
                details,
            },
            PharmacyError::PreconditionFailed {
                error_code,
                message,
                ..
            } => Self::PreconditionFailed {
                error_code,
                message,
            },
            PharmacyError::Db(e) => Self::Db(e),
        }
    }
}

impl From<InventoryWriteError> for PurchasingWriteError {
    fn from(err: InventoryWriteError) -> Self {
        match err {
            InventoryWriteError::NotFound(m) => Self::NotFound(m),
            InventoryWriteError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code,
                message,
                details,
            },
            InventoryWriteError::Forbidden {
                error_code,
                message,
            } => Self::Forbidden {
                error_code: Some(error_code),
                message,
            },
            InventoryWriteError::Conflict {
                error_code,
                message,
            } => Self::Conflict {
                error_code: Some(error_code),
                message,
                details: None,
            },
            InventoryWriteError::ValueInvalid(m) => Self::Conflict {
                error_code: Some("INVENTORY_VALUE_INVALID"),
                message: m,
                details: None,
            },
            InventoryWriteError::Db(e) => Self::Db(e),
        }
    }
}

// ============================================================================
// Shared lot/serial/pharmacy helpers (also reused by `transfers`)
// ============================================================================

pub(crate) fn partition_inventory_value_cents(
    total_cents: i128,
    quantities: &[f64],
) -> Option<Vec<i128>> {
    if total_cents < 0 {
        return None;
    }
    if quantities.is_empty() {
        return if total_cents == 0 {
            Some(Vec::new())
        } else {
            None
        };
    }
    for &q in quantities {
        if !q.is_finite() || round_quantity(q, 12) <= 0.0 {
            return None;
        }
    }
    let mut remaining_qty = quantities
        .iter()
        .fold(0.0_f64, |sum, &q| round_quantity(sum + q, 12));
    let mut remaining_cents = total_cents;
    let mut out = Vec::with_capacity(quantities.len());
    for &q in quantities {
        let consumed = allocate_inventory_value_cents(remaining_cents, remaining_qty, q)?;
        remaining_qty = round_quantity(remaining_qty - q, 12);
        remaining_cents -= consumed;
        out.push(consumed);
    }
    Some(out)
}

pub(crate) fn is_pharmacy_product_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    product_id: &str,
) -> Result<bool, DbError> {
    let found: Option<i64> = tx
        .query_row(
            "SELECT 1 FROM pharmacy_product_profiles
             WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

pub(crate) struct ControlledFneMovement {
    pub lot_id: Option<String>,
    pub lot_number: Option<String>,
    pub movement_type: &'static str,
    pub quantity_delta: f64,
    pub notes: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn record_controlled_stock_movements_in_fne_ledger_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    business_date: &str,
    actor_id: &str,
    occurred_at: &str,
    movements: &[ControlledFneMovement],
) -> Result<Vec<String>, PharmacyError> {
    if movements.is_empty() {
        return Ok(Vec::new());
    }
    let classification: Option<String> = tx
        .query_row(
            "SELECT classification FROM pharmacy_product_profiles
             WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, product_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(DbError::from)?;
    if classification.as_deref() != Some("controlled") {
        return Ok(Vec::new());
    }
    let country_code: String = tx
        .query_row(
            "SELECT country_code FROM tenant_locale_settings WHERE tenant_id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .map_err(DbError::from)?
        .unwrap_or_else(|| "CO".to_string())
        .to_uppercase();
    let fne_auth = find_effective_fne_authorization(
        tx,
        tenant_id,
        Some(site_id),
        &country_code,
        business_date,
    )?;
    let fne_auth_id = fne_auth.map(|a| a.id);
    let fne_rows: Vec<FneLedgerMovement<'_>> = movements
        .iter()
        .map(|m| FneLedgerMovement {
            lot_id: m.lot_id.as_deref(),
            lot_number: m.lot_number.as_deref(),
            movement_type: m.movement_type,
            quantity_delta: m.quantity_delta,
            fne_authorization_id: fne_auth_id.as_deref(),
            sale_id: None,
            evidence_id: None,
            retained_formula_digest: None,
            notes: m.notes.as_deref(),
        })
        .collect();
    let ids = append_fne_ledger_entries_in_tx(
        tx,
        &FneLedgerScope {
            tenant_id,
            site_id,
            product_id,
            business_date,
            actor_id,
            occurred_at,
        },
        &fne_rows,
    )?;
    Ok(ids)
}

#[derive(Debug, Clone)]
pub(crate) struct RecallOverlay {
    pub id: String,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub(crate) struct TransferLotCustody {
    pub incoming_status: String,
    pub recall_overlays: Vec<RecallOverlay>,
}

pub(crate) fn find_active_recall_overlays_for_lot_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    lot_id: &str,
    provider_id: Option<&str>,
) -> Result<Vec<RecallOverlay>, DbError> {
    let lot: Option<(String, Option<String>)> = tx
        .query_row(
            "SELECT l.product_id, p.sanitary_registration_normalized
             FROM inventory_lots l
             INNER JOIN pharmacy_product_profiles p
               ON p.product_id = l.product_id AND p.tenant_id = ?1
             WHERE l.id = ?2 AND l.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, lot_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((product_id, sanitary_reg)) = lot else {
        return Ok(Vec::new());
    };

    let mut sql_params: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(lot_id.to_string()),
        SqlValue::Text(product_id),
    ];
    let mut clauses = vec![
        "(scope_type = 'lot' AND lot_id = ?2)".to_string(),
        "(scope_type = 'product' AND product_id = ?3)".to_string(),
    ];
    if let Some(reg) = sanitary_reg.filter(|s| !s.is_empty()) {
        sql_params.push(SqlValue::Text(reg));
        clauses.push(format!(
            "(scope_type = 'sanitary_registration' AND sanitary_registration = ?{})",
            sql_params.len()
        ));
    }
    if let Some(pid) = provider_id.filter(|s| !s.is_empty()) {
        sql_params.push(SqlValue::Text(pid.to_string()));
        clauses.push(format!(
            "(scope_type = 'provider' AND provider_id = ?{})",
            sql_params.len()
        ));
    }
    let scope_expr = clauses.join(" OR ");
    let mut stmt = tx.prepare(&format!(
        "SELECT id, reason FROM pharmacy_recalls
         WHERE tenant_id = ?1 AND status = 'active' AND ({scope_expr})
         ORDER BY initiated_at ASC, id ASC"
    ))?;
    let rows = stmt
        .query_map(params_from_iter(sql_params.iter()), |r| {
            Ok(RecallOverlay {
                id: r.get(0)?,
                reason: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub(crate) fn resolve_transfer_lot_custody_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    source_lot_id: &str,
) -> Result<TransferLotCustody, PharmacyError> {
    let status: Option<String> = tx
        .query_row(
            "SELECT status FROM inventory_lots WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![source_lot_id, tenant_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(DbError::from)?;
    let Some(status) = status else {
        return Err(PharmacyError::Conflict {
            error_code: "LOT_STOCK_INCONSISTENT",
            message: "Transfer source lot is missing during receipt".to_string(),
            details: Some(json!({ "lotId": source_lot_id })),
        });
    };
    if status != "recalled" {
        return Ok(TransferLotCustody {
            incoming_status: status,
            recall_overlays: Vec::new(),
        });
    }

    let mut recall_ids_newest_first: Vec<String> = Vec::new();
    let mut underlying_status: Option<String> = None;
    let mut offset: i64 = 0;
    'outer: loop {
        let page = read_lot_events_page_newest_first(tx, tenant_id, source_lot_id, offset)?;
        if page.is_empty() {
            break;
        }
        let page_len = page.len() as i64;
        for event in page {
            if event.next_status != "recalled" {
                break 'outer;
            }
            if event.event_type == "recall"
                && event.reference_type.as_deref() == Some("pharmacy_recall")
                && let Some(ref_id) = event.reference_id
            {
                recall_ids_newest_first.push(ref_id);
            }
            if let Some(prev) = event.previous_status
                && prev != "recalled"
            {
                underlying_status = Some(prev);
                break 'outer;
            }
        }
        offset += page_len;
    }

    let mut recall_ids: Vec<String> = Vec::new();
    let mut seen = HashSet::new();
    for id in recall_ids_newest_first.into_iter().rev() {
        if seen.insert(id.clone()) {
            recall_ids.push(id);
        }
    }

    let Some(underlying_status) = underlying_status else {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_LOT_STATE_INVALID",
            message: "The recalled transfer lot has no provable recall custody chain".to_string(),
            details: Some(json!({ "lotId": source_lot_id })),
        });
    };
    if recall_ids.is_empty() {
        return Err(PharmacyError::Conflict {
            error_code: "PHARMACY_LOT_STATE_INVALID",
            message: "The recalled transfer lot has no provable recall custody chain".to_string(),
            details: Some(json!({ "lotId": source_lot_id })),
        });
    }

    let mut recall_by_id: HashMap<String, RecallOverlay> = HashMap::new();
    for chunk in recall_ids.chunks(500) {
        let ph: String = (0..chunk.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut p: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
        for id in chunk {
            p.push(SqlValue::Text(id.clone()));
        }
        let mut stmt = tx
            .prepare(&format!(
                "SELECT id, reason FROM pharmacy_recalls
                 WHERE tenant_id = ?1 AND id IN ({ph})"
            ))
            .map_err(DbError::from)?;
        for row in stmt
            .query_map(params_from_iter(p.iter()), |r| {
                Ok(RecallOverlay {
                    id: r.get(0)?,
                    reason: r.get(1)?,
                })
            })
            .map_err(DbError::from)?
        {
            let overlay = row.map_err(DbError::from)?;
            recall_by_id.insert(overlay.id.clone(), overlay);
        }
    }

    let mut recall_overlays = Vec::with_capacity(recall_ids.len());
    for id in &recall_ids {
        let Some(overlay) = recall_by_id.remove(id) else {
            return Err(PharmacyError::Conflict {
                error_code: "PHARMACY_LOT_STATE_INVALID",
                message: "The recalled transfer lot references an unavailable recall campaign"
                    .to_string(),
                details: Some(json!({ "lotId": source_lot_id })),
            });
        };
        recall_overlays.push(overlay);
    }

    Ok(TransferLotCustody {
        incoming_status: underlying_status,
        recall_overlays,
    })
}

pub(crate) fn pharmacy_lot_event_meta<'a>(
    tenant_id: &'a str,
    actor_id: &'a str,
    device_id: &'a str,
    operation_id: &'a str,
    idempotency_key: &'a str,
) -> PharmacyCommandMeta<'a> {
    PharmacyCommandMeta {
        tenant_id,
        site_id: None,
        actor_id,
        actor_role: "",
        device_id,
        operation_id,
        idempotency_key,
        operation_kind: "",
        reservation_id: "",
        request_hash: "",
        identity: CommandIdentity {
            user_id: actor_id,
            role: "",
            session_version: 0,
            device_identity_version: 0,
        },
    }
}

pub(crate) fn apply_recall_custody_overlays_in_tx(
    tx: &Transaction<'_>,
    meta: &PharmacyCommandMeta<'_>,
    destination_lot_id: &str,
    recall_overlays: &[RecallOverlay],
    actor_id: &str,
    occurred_at: &str,
) -> Result<String, PharmacyError> {
    for recall in recall_overlays {
        struct LotSnap {
            id: String,
            site_id: String,
            product_id: String,
            on_hand: f64,
            status: String,
            sync_version: Option<i64>,
        }
        let lot = tx
            .query_row(
                "SELECT id, site_id, product_id, on_hand, status, sync_version
                 FROM inventory_lots WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![destination_lot_id, meta.tenant_id],
                |r| {
                    Ok(LotSnap {
                        id: r.get(0)?,
                        site_id: r.get(1)?,
                        product_id: r.get(2)?,
                        on_hand: r.get(3)?,
                        status: r.get(4)?,
                        sync_version: r.get(5)?,
                    })
                },
            )
            .optional()
            .map_err(DbError::from)?
            .ok_or_else(|| PharmacyError::Conflict {
                error_code: "LOT_STOCK_INCONSISTENT",
                message: "Transfer destination lot disappeared before recall inheritance"
                    .to_string(),
                details: Some(json!({ "lotId": destination_lot_id })),
            })?;

        let existing_link: Option<String> = tx
            .query_row(
                "SELECT recall_id FROM pharmacy_recall_lots
                 WHERE tenant_id = ?1 AND recall_id = ?2 AND lot_id = ?3 LIMIT 1",
                params![meta.tenant_id, recall.id, lot.id],
                |r| r.get(0),
            )
            .optional()
            .map_err(DbError::from)?;
        if existing_link.is_none() {
            tx.execute(
                "INSERT INTO pharmacy_recall_lots (
                    recall_id, lot_id, tenant_id, previous_status, created_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![recall.id, lot.id, meta.tenant_id, lot.status, occurred_at],
            )
            .map_err(DbError::from)?;
            enqueue_sync_in_tx(
                tx,
                &EnqueueSyncArgs {
                    tenant_id: meta.tenant_id,
                    entity_type: "pharmacy_recall_lots",
                    entity_id: &format!("{}:{}", recall.id, lot.id),
                    operation: "create",
                    data: &json!({
                        "recallId": recall.id,
                        "lotId": lot.id,
                        "previousStatus": lot.status,
                    }),
                    device_id: Some(meta.device_id),
                    idempotency_key: Some(meta.idempotency_key),
                    operation_id: Some(meta.operation_id),
                },
            )?;
        } else if lot.status == "recalled" {
            continue;
        }

        let next_sv = lot.sync_version.unwrap_or(0) + 1;
        let changed = match lot.sync_version {
            Some(sv) => tx
                .execute(
                    "UPDATE inventory_lots
                     SET status = 'recalled', sync_status = 'pending', sync_version = ?1, updated_at = ?2
                     WHERE id = ?3 AND tenant_id = ?4 AND status = ?5 AND sync_version = ?6",
                    params![next_sv, occurred_at, lot.id, meta.tenant_id, lot.status, sv],
                )
                .map_err(DbError::from)?,
            None => tx
                .execute(
                    "UPDATE inventory_lots
                     SET status = 'recalled', sync_status = 'pending', sync_version = ?1, updated_at = ?2
                     WHERE id = ?3 AND tenant_id = ?4 AND status = ?5 AND sync_version IS NULL",
                    params![next_sv, occurred_at, lot.id, meta.tenant_id, lot.status],
                )
                .map_err(DbError::from)?,
        };
        if changed != 1 {
            return Err(PharmacyError::Conflict {
                error_code: "PHARMACY_LOT_STATE_INVALID",
                message: "Transfer destination lot changed during recall inheritance".to_string(),
                details: Some(json!({ "lotId": lot.id, "recallId": recall.id })),
            });
        }
        write_inventory_lot_event_in_tx(
            tx,
            meta,
            &InventoryLotEventSnapshot {
                tenant_id: meta.tenant_id,
                site_id: &lot.site_id,
                product_id: &lot.product_id,
                lot_id: &lot.id,
                event_type: "recall",
                previous_status: Some(&lot.status),
                next_status: "recalled",
                quantity_snapshot: lot.on_hand,
                reason: &recall.reason,
                reference_type: Some("pharmacy_recall"),
                reference_id: Some(&recall.id),
                actor_id,
                occurred_at,
            },
        )?;
    }

    let final_status: Option<String> = tx
        .query_row(
            "SELECT status FROM inventory_lots WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![destination_lot_id, meta.tenant_id],
            |r| r.get(0),
        )
        .optional()
        .map_err(DbError::from)?;
    final_status.ok_or_else(|| PharmacyError::Conflict {
        error_code: "LOT_STOCK_INCONSISTENT",
        message: "Transfer destination lot is missing after recall inheritance".to_string(),
        details: Some(json!({ "lotId": destination_lot_id })),
    })
}

pub(crate) fn assert_catalog_stock_mutation_allowed(
    catalog_type: &str,
    delta: f64,
) -> Result<(), InventoryWriteError> {
    if delta.abs() <= STOCK_EPSILON {
        return Ok(());
    }
    if catalog_type == "variant_parent" {
        return Err(InventoryWriteError::BadRequest {
            error_code: Some("PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
            message: "A variant matrix parent cannot hold stock".to_string(),
            details: None,
        });
    }
    Ok(())
}

pub(crate) fn is_whole_positive_count(quantity: f64) -> Option<usize> {
    if !quantity.is_finite() || quantity <= 0.0 || quantity.fract() != 0.0 {
        return None;
    }
    if quantity > (usize::MAX as f64) {
        return None;
    }
    Some(quantity as usize)
}

pub(crate) struct SerialSyncRow {
    pub id: String,
    pub tenant_id: String,
    pub current_site_id: String,
    pub product_id: String,
    pub source_purchase_item_id: Option<String>,
    pub serial_number: String,
    pub status: String,
    pub custody_version: i64,
    pub stock_status_before_missing: Option<String>,
    pub sale_item_id: Option<String>,
    pub unit_cost: f64,
    pub warranty_expires_at: Option<String>,
    pub received_at: String,
    pub sold_at: Option<String>,
    pub returned_at: Option<String>,
    pub notes: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
}

pub(crate) fn serial_row_to_sync_json(
    row: &SerialSyncRow,
    next_site_id: &str,
    next_status: &str,
    next_sync_version: i64,
    updated_at: &str,
) -> Value {
    json!({
        "id": row.id,
        "tenantId": row.tenant_id,
        "currentSiteId": next_site_id,
        "productId": row.product_id,
        "sourcePurchaseItemId": row.source_purchase_item_id,
        "serialNumber": row.serial_number,
        "status": next_status,
        "custodyVersion": row.custody_version,
        "stockStatusBeforeMissing": row.stock_status_before_missing,
        "saleItemId": row.sale_item_id,
        "unitCost": row.unit_cost,
        "warrantyExpiresAt": row.warranty_expires_at,
        "receivedAt": row.received_at,
        "soldAt": row.sold_at,
        "returnedAt": row.returned_at,
        "notes": row.notes,
        "syncStatus": "pending",
        "syncVersion": next_sync_version,
        "createdAt": row.created_at,
        "updatedAt": updated_at,
    })
}

// ============================================================================
// Shared sequential, site, and provider helpers
// ============================================================================

struct SequentialContext {
    id: String,
    site_id: String,
    site_name: String,
}

fn validate_active_provider(
    conn: &Connection,
    tenant_id: &str,
    provider_id: &str,
) -> Result<(), PurchasingWriteError> {
    let active: Option<Option<i64>> = conn
        .query_row(
            "SELECT is_active FROM providers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![provider_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    match active {
        Some(Some(0)) | None => Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Selected provider was not found or is inactive".to_string(),
            details: None,
        }),
        Some(_) => Ok(()),
    }
}

struct SequentialSpec<'a> {
    doc_type: &'a str,
    missing_code: &'static str,
    missing_site_msg: &'a str,
    missing_org_msg: &'a str,
}

fn resolve_document_sequential(
    conn: &Connection,
    tenant_id: &str,
    spec: &SequentialSpec<'_>,
    preferred_site_id: Option<&str>,
    paired_site_id: Option<&str>,
) -> Result<SequentialContext, PurchasingWriteError> {
    if let Some(sid) = preferred_site_id {
        let row = conn
            .query_row(
                "SELECT seq.id, seq.site_id, s.name
                 FROM sequentials seq
                 INNER JOIN sites s ON seq.site_id = s.id
                 WHERE seq.tenant_id = ?1
                   AND seq.document_type = ?2
                   AND s.tenant_id = ?1
                   AND s.is_active = 1
                   AND seq.site_id = ?3
                 LIMIT 1",
                params![tenant_id, spec.doc_type, sid],
                |r| {
                    Ok(SequentialContext {
                        id: r.get(0)?,
                        site_id: r.get(1)?,
                        site_name: r.get(2)?,
                    })
                },
            )
            .optional()?;
        return row.ok_or_else(|| PurchasingWriteError::BadRequest {
            error_code: Some(spec.missing_code),
            message: spec.missing_site_msg.to_string(),
            details: Some(json!({ "siteId": sid })),
        });
    }

    let fallback_site =
        resolve_write_site_id_or_reject_multi_site(conn, tenant_id, None, paired_site_id)?;

    let row = match fallback_site {
        Some(ref fsid) => conn
            .query_row(
                "SELECT seq.id, seq.site_id, s.name
                 FROM sequentials seq
                 INNER JOIN sites s ON seq.site_id = s.id
                 WHERE seq.tenant_id = ?1
                   AND seq.document_type = ?2
                   AND s.tenant_id = ?1
                   AND s.is_active = 1
                   AND seq.site_id = ?3
                 ORDER BY s.name ASC
                 LIMIT 1",
                params![tenant_id, spec.doc_type, fsid],
                |r| {
                    Ok(SequentialContext {
                        id: r.get(0)?,
                        site_id: r.get(1)?,
                        site_name: r.get(2)?,
                    })
                },
            )
            .optional()?,
        None => conn
            .query_row(
                "SELECT seq.id, seq.site_id, s.name
                 FROM sequentials seq
                 INNER JOIN sites s ON seq.site_id = s.id
                 WHERE seq.tenant_id = ?1
                   AND seq.document_type = ?2
                   AND s.tenant_id = ?1
                   AND s.is_active = 1
                 ORDER BY s.name ASC
                 LIMIT 1",
                params![tenant_id, spec.doc_type],
                |r| {
                    Ok(SequentialContext {
                        id: r.get(0)?,
                        site_id: r.get(1)?,
                        site_name: r.get(2)?,
                    })
                },
            )
            .optional()?,
    };

    row.ok_or_else(|| PurchasingWriteError::BadRequest {
        error_code: Some(spec.missing_code),
        message: spec.missing_org_msg.to_string(),
        details: None,
    })
}

fn allocate_next_sequential_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    sequential_id: &str,
    updated_at: &str,
) -> Result<String, PurchasingWriteError> {
    let current: Option<(String, i64)> = tx
        .query_row(
            "SELECT prefix, current_value FROM sequentials WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sequential_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((prefix, current_value)) = current else {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("DOCUMENT_SEQUENTIAL_CHANGED"),
            message: "The selected document sequential is no longer available".to_string(),
            details: Some(json!({ "sequentialId": sequential_id })),
        });
    };

    let next_val = current_value + 1;
    let changed = tx.execute(
        "UPDATE sequentials
         SET current_value = ?1, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND current_value = ?5",
        params![
            next_val,
            updated_at,
            sequential_id,
            tenant_id,
            current_value
        ],
    )?;
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("DOCUMENT_SEQUENTIAL_CHANGED"),
            message: "The document sequential changed while its number was being allocated"
                .to_string(),
            details: Some(json!({
                "sequentialId": sequential_id,
                "expectedValue": current_value,
            })),
        });
    }

    Ok(format!("{prefix}{next_val:06}"))
}

pub fn build_voided_order_notes(existing_notes: Option<&str>, reason: Option<&str>) -> String {
    let prefix = match existing_notes {
        Some(n) if !n.is_empty() => format!("{n} | "),
        _ => String::new(),
    };
    match reason {
        Some(r) if !r.is_empty() => format!("{prefix}Voided: {r}"),
        _ => format!("{prefix}Voided"),
    }
}

// ============================================================================
// orders.create
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateOrderItemInput {
    pub product_id: String,
    pub unit_id: String,
    pub quantity: f64,
    pub cost_per_unit: f64,
}

#[derive(Debug, Clone)]
pub struct CreateOrderArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub request_site_id: Option<&'a str>,
    pub paired_site_id: Option<&'a str>,
    pub provider_id: &'a str,
    pub status: &'a str,
    pub notes: Option<&'a str>,
    pub items: &'a [CreateOrderItemInput],
}

pub fn create_order_tx(
    conn: &mut Connection,
    args: &CreateOrderArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<OrderDetailRecord, PurchasingWriteError> {
    validate_active_provider(conn, args.tenant_id, args.provider_id)?;
    let seq_ctx = resolve_document_sequential(
        conn,
        args.tenant_id,
        &SequentialSpec {
            doc_type: "order",
            missing_code: "ORDER_SEQUENTIAL_MISSING",
            missing_site_msg: "No active order sequential is configured for the selected site",
            missing_org_msg: "No active order sequential is configured for the current organization",
        },
        args.request_site_id,
        args.paired_site_id,
    )?;

    struct ResolvedOrderRow {
        id: String,
        product_id: String,
        quantity: f64,
        unit_id: String,
        unit_equivalence: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        total: f64,
    }

    let mut subtotal = 0.0_f64;
    let mut rows = Vec::with_capacity(args.items.len());

    for item in args.items {
        let prod: Option<(String, bool, bool)> = conn
            .query_row(
                "SELECT name, coalesce(is_active, 1), tracks_stock
                 FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![item.product_id, args.tenant_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? != 0,
                    ))
                },
            )
            .optional()?;
        let Some((prod_name, is_active, tracks_stock)) = prod else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found or is inactive",
                item.product_id
            )));
        };
        if !is_active {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found or is inactive",
                item.product_id
            )));
        }
        if !tracks_stock {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("PRODUCT_SERVICE_STOCK_NOT_TRACKED"),
                message: "A service item does not manage inventory and cannot receive stock"
                    .to_string(),
                details: None,
            });
        }

        let unit_row: Option<(f64, bool)> = conn
            .query_row(
                "SELECT uxp.equivalence, coalesce(u.is_active, 1)
                 FROM unit_x_product uxp
                 INNER JOIN units u ON uxp.unit_id = u.id AND u.tenant_id = ?3
                 WHERE uxp.product_id = ?1 AND uxp.unit_id = ?2
                 LIMIT 1",
                params![item.product_id, item.unit_id, args.tenant_id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        let Some((equivalence, unit_active)) = unit_row else {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: None,
            });
        };
        if !unit_active || !equivalence.is_finite() || equivalence <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: None,
            });
        }

        let cost_per_unit = round_money(item.cost_per_unit);
        let base_unit_cost = round_money(cost_per_unit / equivalence);
        let total = round_money(cost_per_unit * item.quantity);
        subtotal = round_money(subtotal + total);

        rows.push(ResolvedOrderRow {
            id: nanoid_21(),
            product_id: item.product_id.clone(),
            quantity: item.quantity,
            unit_id: item.unit_id.clone(),
            unit_equivalence: equivalence,
            cost_per_unit,
            base_unit_cost,
            total,
        });
    }

    let now = now_iso_utc();
    let order_id = nanoid_21();
    let total = subtotal;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let order_number = allocate_next_sequential_in_tx(&tx, args.tenant_id, &seq_ctx.id, &now)?;

    tx.execute(
        "INSERT INTO orders (
            id, tenant_id, order_number, provider_id, site_id, status,
            subtotal, total, notes, created_by, sync_status, sync_version,
            created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, 'pending', 1, ?11, ?11)",
        params![
            order_id,
            args.tenant_id,
            order_number,
            args.provider_id,
            seq_ctx.site_id,
            args.status,
            subtotal,
            total,
            args.notes,
            args.user_id,
            now,
        ],
    )?;

    for row in &rows {
        tx.execute(
            "INSERT INTO order_items (
                id, order_id, product_id, quantity, unit_id,
                unit_equivalence, cost_per_unit, base_unit_cost, total
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                row.id,
                order_id,
                row.product_id,
                row.quantity,
                row.unit_id,
                row.unit_equivalence,
                row.cost_per_unit,
                row.base_unit_cost,
                row.total,
            ],
        )?;
    }

    let after_val = json!({
        "status": args.status,
        "orderNumber": order_number,
        "total": total,
        "lineCount": rows.len(),
    });
    let meta_val = json!({
        "providerId": args.provider_id,
        "siteId": seq_ctx.site_id,
        "siteName": seq_ctx.site_name,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "order.create",
            resource_type: "order",
            resource_id: &order_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    for row in &rows {
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "order_items",
                entity_id: &row.id,
                operation: "create",
                data: &json!({
                    "id": row.id,
                    "orderId": order_id,
                    "productId": row.product_id,
                    "quantity": row.quantity,
                    "unitId": row.unit_id,
                    "unitEquivalence": row.unit_equivalence,
                    "costPerUnit": row.cost_per_unit,
                    "baseUnitCost": row.base_unit_cost,
                    "total": row.total,
                }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
        )?;
    }
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "orders",
            entity_id: &order_id,
            operation: "create",
            data: &json!({
                "id": order_id,
                "orderNumber": order_number,
                "providerId": args.provider_id,
                "siteId": seq_ctx.site_id,
                "status": args.status,
                "total": total,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = get_order_record(&tx, args.tenant_id, &order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "orders.create",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// orders.submitDraft & orders.void
// ============================================================================

#[derive(Debug, Clone)]
pub struct OrderTransitionArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub user_role: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub paired_site_id: Option<&'a str>,
    pub order_id: &'a str,
    pub reason: Option<&'a str>,
}

struct OrderHeadRow {
    order_number: String,
    provider_id: String,
    site_id: String,
    status: String,
    total: f64,
    notes: Option<String>,
    sync_version: Option<i64>,
    updated_at: String,
}

fn read_order_head(
    conn: &Connection,
    tenant_id: &str,
    order_id: &str,
) -> Result<Option<OrderHeadRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT order_number, provider_id, site_id, status, total, notes, sync_version, updated_at
             FROM orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![order_id, tenant_id],
            |r| {
                Ok(OrderHeadRow {
                    order_number: r.get(0)?,
                    provider_id: r.get(1)?,
                    site_id: r.get(2)?,
                    status: r.get(3)?,
                    total: r.get(4)?,
                    notes: r.get(5)?,
                    sync_version: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()?)
}

pub fn submit_order_draft_tx(
    conn: &mut Connection,
    args: &OrderTransitionArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<OrderDetailRecord, PurchasingWriteError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = read_order_head(&tx, args.tenant_id, args.order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;

    if let Some(psid) = args.paired_site_id
        && current.site_id != psid
    {
        return Err(PurchasingWriteError::Forbidden {
            error_code: Some("DEVICE_PAIRED_SITE_MISMATCH"),
            message:
                "This terminal is paired to a different site and cannot operate on the requested site"
                    .to_string(),
        });
    }
    if current.status != "draft" {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("ORDER_DRAFT_INVALID_STATUS"),
            message: "Only a purchase-order draft can be submitted".to_string(),
            details: Some(json!({ "status": current.status })),
        });
    }

    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let changed = match current.sync_version {
        Some(sv) => tx.execute(
            "UPDATE orders
             SET status = 'submitted', updated_at = ?1, sync_status = 'pending', sync_version = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND status = 'draft' AND sync_version = ?5 AND updated_at = ?6",
            params![now, next_sync_version, args.order_id, args.tenant_id, sv, current.updated_at],
        )?,
        None => tx.execute(
            "UPDATE orders
             SET status = 'submitted', updated_at = ?1, sync_status = 'pending', sync_version = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND status = 'draft' AND sync_version IS NULL AND updated_at = ?5",
            params![now, next_sync_version, args.order_id, args.tenant_id, current.updated_at],
        )?,
    };
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while it was being submitted".to_string(),
            details: None,
        });
    }

    let before_val = json!({
        "status": "draft",
        "orderNumber": current.order_number,
        "total": current.total,
    });
    let after_val = json!({ "status": "submitted" });
    let meta_val = json!({
        "providerId": current.provider_id,
        "siteId": current.site_id,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "order.submit",
            resource_type: "order",
            resource_id: args.order_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "orders",
            entity_id: args.order_id,
            operation: "update",
            data: &json!({ "id": args.order_id, "status": "submitted" }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = get_order_record(&tx, args.tenant_id, args.order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "orders.submitDraft",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

pub fn void_order_tx(
    conn: &mut Connection,
    args: &OrderTransitionArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<OrderDetailRecord, PurchasingWriteError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = read_order_head(&tx, args.tenant_id, args.order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;

    if let Some(psid) = args.paired_site_id
        && current.site_id != psid
    {
        return Err(PurchasingWriteError::Forbidden {
            error_code: Some("DEVICE_PAIRED_SITE_MISMATCH"),
            message:
                "This terminal is paired to a different site and cannot operate on the requested site"
                    .to_string(),
        });
    }
    if current.status == "voided" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Order is already voided".to_string(),
            details: None,
        });
    }
    if matches!(current.status.as_str(), "received" | "partial_received") {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Orders with received stock cannot be voided".to_string(),
            details: None,
        });
    }
    if args.user_role != "admin" && current.status != "draft" {
        return Err(PurchasingWriteError::Forbidden {
            error_code: None,
            message: "Only administrators can void a submitted purchase order".to_string(),
        });
    }

    let next_notes = build_voided_order_notes(current.notes.as_deref(), args.reason);
    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let changed = match current.sync_version {
        Some(sv) => tx.execute(
            "UPDATE orders
             SET status = 'voided', notes = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version = ?7 AND updated_at = ?8",
            params![
                next_notes,
                now,
                next_sync_version,
                args.order_id,
                args.tenant_id,
                current.status,
                sv,
                current.updated_at
            ],
        )?,
        None => tx.execute(
            "UPDATE orders
             SET status = 'voided', notes = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version IS NULL AND updated_at = ?7",
            params![
                next_notes,
                now,
                next_sync_version,
                args.order_id,
                args.tenant_id,
                current.status,
                current.updated_at
            ],
        )?,
    };
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while it was being voided".to_string(),
            details: None,
        });
    }

    let before_val = json!({
        "status": current.status,
        "orderNumber": current.order_number,
        "total": current.total,
    });
    let after_val = json!({ "status": "voided" });
    let mut meta = Map::new();
    meta.insert("siteId".into(), json!(current.site_id));
    if let Some(r) = args.reason
        && !r.is_empty()
    {
        meta.insert("reason".into(), json!(r));
    }
    let meta_val = Value::Object(meta);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "order.void",
            resource_type: "order",
            resource_id: args.order_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "orders",
            entity_id: args.order_id,
            operation: "update",
            data: &json!({
                "id": args.order_id,
                "status": "voided",
                "reason": args.reason,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let result = get_order_record(&tx, args.tenant_id, args.order_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "orders.void",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// Purchase lot & serial helpers
// ============================================================================

#[derive(Debug, Clone)]
pub struct PurchaseLotReceiptInput {
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub base_quantity: f64,
    pub notes: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ReturnPurchaseLotAllocationInput {
    pub purchase_item_lot_id: String,
    pub base_quantity: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct ResolvedReturnLotAllocation {
    purchase_item_lot_id: String,
    inventory_lot_id: String,
    lot_number_snapshot: String,
    expires_at_snapshot: Option<String>,
    base_quantity: f64,
    unit_cost: f64,
    total_cost_cents: Option<i64>,
}

fn assert_lot_tracking_matches_provenance(
    tracks_lots: bool,
    has_lot_provenance: bool,
    reference_id: &str,
) -> Result<(), PurchasingWriteError> {
    if tracks_lots == has_lot_provenance {
        return Ok(());
    }
    Err(PurchasingWriteError::Conflict {
        error_code: Some("LOT_STOCK_INCONSISTENT"),
        message: "Frozen lot provenance does not match the current product tracking mode"
            .to_string(),
        details: Some(json!({
            "referenceId": reference_id,
            "tracksLots": tracks_lots,
            "hasLotProvenance": has_lot_provenance,
        })),
    })
}

fn normalize_serial_receipt_numbers(
    tracks_serials: bool,
    normalized_quantity: f64,
    raw_serials: &[String],
) -> Result<Vec<String>, PurchasingWriteError> {
    let serials: Vec<String> = raw_serials
        .iter()
        .map(|s| normalize_serial_number(s))
        .collect();
    if !tracks_serials {
        if !serials.is_empty() {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("PRODUCT_SERIAL_TRACKING_REQUIRED"),
                message: "Serial numbers can only be supplied for a serialized product".to_string(),
                details: None,
            });
        }
        return Ok(Vec::new());
    }
    let Some(required_count) = is_whole_positive_count(normalized_quantity) else {
        return Err(PurchasingWriteError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED"),
            message: "Serialized products must be sold as whole base units".to_string(),
            details: Some(json!({ "quantity": normalized_quantity })),
        });
    };
    let mut seen = HashSet::with_capacity(serials.len());
    for s in &serials {
        if s.is_empty() || !seen.insert(s.as_str()) {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("PRODUCT_SERIAL_DUPLICATE"),
                message: "Serial numbers must be non-empty and unique within a receipt".to_string(),
                details: None,
            });
        }
    }
    if serials.len() != required_count {
        return Err(PurchasingWriteError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_SELECTION_REQUIRED"),
            message: "Provide exactly one serial number per received serialized unit".to_string(),
            details: Some(json!({
                "requiredCount": required_count,
                "suppliedCount": serials.len(),
            })),
        });
    }
    Ok(serials)
}

fn resolve_lot_receipts(
    tracks_lots: bool,
    normalized_quantity: f64,
    raw_receipts: &[PurchaseLotReceiptInput],
) -> Result<Vec<PurchaseLotReceiptInput>, PurchasingWriteError> {
    if !tracks_lots {
        if !raw_receipts.is_empty() {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("PRODUCT_LOT_TRACKING_REQUIRED"),
                message: "Lot receipts can only be supplied for lot-tracked products".to_string(),
                details: None,
            });
        }
        return Ok(Vec::new());
    }
    if raw_receipts.is_empty() {
        return Err(PurchasingWriteError::BadRequest {
            error_code: Some("LOT_ALLOCATION_REQUIRED"),
            message: "Every lot-tracked purchase line requires exact received batches".to_string(),
            details: None,
        });
    }
    let mut seen = HashSet::with_capacity(raw_receipts.len());
    let mut allocated = 0.0_f64;
    let mut normalized = Vec::with_capacity(raw_receipts.len());
    for r in raw_receipts {
        let lot_number = r.lot_number.trim().to_string();
        if !seen.insert(lot_number.clone()) {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("LOT_ALLOCATION_DUPLICATE"),
                message: "The same lot number can only appear once on a purchase line".to_string(),
                details: None,
            });
        }
        allocated = round_quantity(allocated + r.base_quantity, 12);
        normalized.push(PurchaseLotReceiptInput {
            lot_number,
            expires_at: r.expires_at.clone(),
            base_quantity: r.base_quantity,
            notes: r
                .notes
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string),
        });
    }
    if (allocated - normalized_quantity).abs() > QUANTITY_EPSILON {
        return Err(PurchasingWriteError::BadRequest {
            error_code: Some("LOT_ALLOCATION_QUANTITY_MISMATCH"),
            message: "Lot receipt quantities must equal the purchase line base quantity"
                .to_string(),
            details: Some(json!({
                "allocated": allocated,
                "required": normalized_quantity,
            })),
        });
    }
    Ok(normalized)
}

#[allow(clippy::too_many_arguments)]
fn receive_product_serial_units_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    product_id: &str,
    serial_numbers: &[String],
    unit_cost: f64,
    total_cost_cents: i128,
    notes: &str,
    source_purchase_item_id: &str,
    now: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<(), PurchasingWriteError> {
    if serial_numbers.is_empty() {
        return Ok(());
    }
    let normalized: Vec<String> = serial_numbers
        .iter()
        .map(|s| normalize_serial_number(s))
        .collect();
    let mut seen = HashSet::with_capacity(normalized.len());
    for s in &normalized {
        if s.is_empty() || !seen.insert(s.as_str()) {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("PRODUCT_SERIAL_DUPLICATE"),
                message: "Serial numbers must be non-empty and unique within a receipt".to_string(),
                details: None,
            });
        }
    }

    let ph = (0..normalized.len())
        .map(|i| format!("?{}", i + 3))
        .collect::<Vec<_>>()
        .join(", ");
    let mut dup_params: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(product_id.to_string()),
    ];
    for s in &normalized {
        dup_params.push(SqlValue::Text(s.clone()));
    }
    let existing: Vec<String> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT serial_number FROM product_serials
             WHERE tenant_id = ?1 AND product_id = ?2 AND serial_number IN ({ph})"
        ))?;
        stmt.query_map(params_from_iter(dup_params.iter()), |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?
    };
    if !existing.is_empty() {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("PRODUCT_SERIAL_DUPLICATE"),
            message: "One or more serial numbers already exist for this product".to_string(),
            details: Some(json!({ "serialNumbers": existing })),
        });
    }

    let unit_weights = vec![1.0_f64; normalized.len()];
    let partitioned_cents = partition_inventory_value_cents(total_cost_cents, &unit_weights)
        .ok_or_else(|| PurchasingWriteError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Unable to partition serial receipt carrying value".to_string(),
            details: None,
        })?;

    for (serial_number, cents) in normalized.iter().zip(partitioned_cents.iter()) {
        let serial_unit_cost = from_cents_f64(*cents)?;
        let _ = unit_cost;
        let id = nanoid_21();
        tx.execute(
            "INSERT INTO product_serials (
                id, tenant_id, current_site_id, product_id, source_purchase_item_id,
                serial_number, status, sale_item_id, unit_cost, warranty_expires_at,
                received_at, sold_at, returned_at, notes, sync_status, sync_version,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'in_stock', NULL, ?7, NULL, ?8, NULL, NULL, ?9, 'pending', 1, ?8, ?8)",
            params![
                id,
                tenant_id,
                site_id,
                product_id,
                source_purchase_item_id,
                serial_number,
                serial_unit_cost,
                now,
                notes,
            ],
        )?;
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "product_serials",
                entity_id: &id,
                operation: "create",
                data: &json!({
                    "id": id,
                    "tenantId": tenant_id,
                    "currentSiteId": site_id,
                    "productId": product_id,
                    "sourcePurchaseItemId": source_purchase_item_id,
                    "serialNumber": serial_number,
                    "status": "in_stock",
                    "saleItemId": Value::Null,
                    "unitCost": serial_unit_cost,
                    "warrantyExpiresAt": Value::Null,
                    "receivedAt": now,
                    "soldAt": Value::Null,
                    "returnedAt": Value::Null,
                    "notes": notes,
                    "syncStatus": "pending",
                    "syncVersion": 1,
                    "createdAt": now,
                    "updatedAt": now,
                }),
                device_id: Some(device_id),
                idempotency_key: Some(idempotency_key),
                operation_id: Some(operation_id),
            },
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn return_purchased_product_serials_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    purchase_item_id: &str,
    product_id: &str,
    serial_ids: Option<&[String]>,
    quantity: f64,
    now: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<i128, PurchasingWriteError> {
    let Some(required_count) = is_whole_positive_count(quantity) else {
        return Err(PurchasingWriteError::BadRequest {
            error_code: Some("PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED"),
            message: "Serialized products must be sold as whole base units".to_string(),
            details: Some(json!({ "quantity": quantity })),
        });
    };

    let mut sql_params: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(site_id.to_string()),
        SqlValue::Text(product_id.to_string()),
        SqlValue::Text(purchase_item_id.to_string()),
    ];
    let id_clause = if let Some(ids) = serial_ids {
        let mut unique = HashSet::with_capacity(ids.len());
        for id in ids {
            unique.insert(id.as_str());
        }
        if unique.len() != required_count || unique.len() != ids.len() {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("PRODUCT_SERIAL_SELECTION_REQUIRED"),
                message: "Select exactly one unique serial number per returned unit".to_string(),
                details: Some(json!({
                    "requiredCount": required_count,
                    "selectedCount": unique.len(),
                })),
            });
        }
        let ph = (0..ids.len())
            .map(|i| format!("?{}", i + 5))
            .collect::<Vec<_>>()
            .join(", ");
        for id in ids {
            sql_params.push(SqlValue::Text(id.clone()));
        }
        format!("AND id IN ({ph})")
    } else {
        String::new()
    };

    let rows: Vec<SerialSyncRow> = {
        let mut stmt = tx.prepare(&format!(
            "SELECT id, tenant_id, current_site_id, product_id, source_purchase_item_id,
                    serial_number, status, custody_version, stock_status_before_missing,
                    sale_item_id, unit_cost, warranty_expires_at, received_at, sold_at,
                    returned_at, notes, sync_version, created_at
             FROM product_serials
             WHERE tenant_id = ?1
               AND current_site_id = ?2
               AND product_id = ?3
               AND source_purchase_item_id = ?4
               AND status IN ('in_stock', 'returned')
               {id_clause}"
        ))?;
        stmt.query_map(params_from_iter(sql_params.iter()), |r| {
            Ok(SerialSyncRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                current_site_id: r.get(2)?,
                product_id: r.get(3)?,
                source_purchase_item_id: r.get(4)?,
                serial_number: r.get(5)?,
                status: r.get(6)?,
                custody_version: r.get(7)?,
                stock_status_before_missing: r.get(8)?,
                sale_item_id: r.get(9)?,
                unit_cost: r.get(10)?,
                warranty_expires_at: r.get(11)?,
                received_at: r.get(12)?,
                sold_at: r.get(13)?,
                returned_at: r.get(14)?,
                notes: r.get(15)?,
                sync_version: r.get(16)?,
                created_at: r.get(17)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    if rows.len() != required_count {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("PRODUCT_SERIAL_UNAVAILABLE"),
            message: "Purchased serial identities are no longer available at the receiving site"
                .to_string(),
            details: Some(json!({
                "requiredCount": required_count,
                "availableCount": rows.len(),
            })),
        });
    }

    let mut total_cents: i128 = 0;
    for serial in &rows {
        let next_sv = serial.sync_version.unwrap_or(0) + 1;
        let changed = tx.execute(
            "UPDATE product_serials
             SET status = 'returned_to_supplier',
                 sync_status = 'pending',
                 sync_version = ?1,
                 updated_at = ?2
             WHERE id = ?3
               AND tenant_id = ?4
               AND current_site_id = ?5
               AND product_id = ?6
               AND source_purchase_item_id = ?7
               AND status IN ('in_stock', 'returned')",
            params![
                next_sv,
                now,
                serial.id,
                tenant_id,
                site_id,
                product_id,
                purchase_item_id,
            ],
        )?;
        if changed != 1 {
            return Err(PurchasingWriteError::Conflict {
                error_code: Some("PRODUCT_SERIAL_UNAVAILABLE"),
                message: "A serialized unit changed while returning it to the supplier".to_string(),
                details: None,
            });
        }
        let snap = serial_row_to_sync_json(
            serial,
            &serial.current_site_id,
            "returned_to_supplier",
            next_sv,
            now,
        );
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "product_serials",
                entity_id: &serial.id,
                operation: "update",
                data: &snap,
                device_id: Some(device_id),
                idempotency_key: Some(idempotency_key),
                operation_id: Some(operation_id),
            },
        )?;
        let unit_cents = to_cents_i128(round_money(serial.unit_cost)).ok_or_else(|| {
            PurchasingWriteError::Conflict {
                error_code: Some("INVENTORY_VALUE_INVALID"),
                message: "Serialized unit cost exceeds exact cent range".to_string(),
                details: None,
            }
        })?;
        total_cents += unit_cents;
    }

    let _ = from_cents_f64(total_cents)?;
    Ok(total_cents)
}

#[allow(clippy::too_many_arguments)]
fn receive_purchase_item_lots_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    purchase_item_id: &str,
    product_id: &str,
    lot_receipts: &[PurchaseLotReceiptInput],
    base_unit_cost: f64,
    total_cost_cents: i128,
    purchase_number: &str,
    now: &str,
    business_date: &str,
    provider_id: &str,
    actor_id: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<Vec<String>, PurchasingWriteError> {
    let pharmacy_product = is_pharmacy_product_in_tx(tx, tenant_id, product_id)?;
    let quantities: Vec<f64> = lot_receipts.iter().map(|r| r.base_quantity).collect();
    let partitioned_cents = partition_inventory_value_cents(total_cost_cents, &quantities)
        .ok_or_else(|| PurchasingWriteError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Unable to partition purchase lot carrying value".to_string(),
            details: None,
        })?;

    let meta = pharmacy_lot_event_meta(
        tenant_id,
        actor_id,
        device_id,
        operation_id,
        idempotency_key,
    );
    let default_reason = format!("Purchase {purchase_number}");
    let mut lot_ids = Vec::with_capacity(lot_receipts.len());

    for (receipt, &lot_cents) in lot_receipts.iter().zip(partitioned_cents.iter()) {
        let lot_total_cost = from_cents_f64(lot_cents)?;
        let lot_cents_i64 =
            i64::try_from(lot_cents).map_err(|_| PurchasingWriteError::Conflict {
                error_code: Some("INVENTORY_VALUE_INVALID"),
                message: "Purchase lot carrying value overflow".to_string(),
                details: None,
            })?;
        let mut lot = receive_inventory_lot_in_tx(
            tx,
            &ReceiveInventoryLotParams {
                tenant_id,
                site_id,
                product_id,
                lot_number: &receipt.lot_number,
                expires_at: receipt.expires_at.as_deref(),
                quantity: receipt.base_quantity,
                unit_cost: base_unit_cost,
                total_cost: Some(lot_total_cost),
                notes: receipt.notes.as_deref().or(Some(purchase_number)),
                incoming_status: None,
                require_exact_expiry: false,
                now,
                business_date: Some(business_date),
            },
        )?;
        tx.execute(
            "INSERT INTO purchase_item_lots (
                id, tenant_id, purchase_item_id, inventory_lot_id,
                lot_number_snapshot, expires_at_snapshot, base_quantity,
                unit_cost, total_cost_cents, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                nanoid_21(),
                tenant_id,
                purchase_item_id,
                lot.lot_id,
                receipt.lot_number,
                lot.expires_at,
                receipt.base_quantity,
                base_unit_cost,
                lot_cents_i64,
                now,
            ],
        )?;
        if pharmacy_product {
            let reason = receipt.notes.as_deref().unwrap_or(&default_reason);
            write_inventory_lot_event_in_tx(
                tx,
                &meta,
                &InventoryLotEventSnapshot {
                    tenant_id,
                    site_id,
                    product_id,
                    lot_id: &lot.lot_id,
                    event_type: "activation",
                    previous_status: lot.previous_status.as_deref(),
                    next_status: &lot.status,
                    quantity_snapshot: lot.on_hand,
                    reason,
                    reference_type: Some("purchase_item"),
                    reference_id: Some(purchase_item_id),
                    actor_id,
                    occurred_at: now,
                },
            )?;
            let recall_overlays = find_active_recall_overlays_for_lot_in_tx(
                tx,
                tenant_id,
                &lot.lot_id,
                Some(provider_id),
            )?;
            if !recall_overlays.is_empty() {
                lot.status = apply_recall_custody_overlays_in_tx(
                    tx,
                    &meta,
                    &lot.lot_id,
                    &recall_overlays,
                    actor_id,
                    now,
                )?;
            }
            record_controlled_stock_movements_in_fne_ledger_in_tx(
                tx,
                tenant_id,
                site_id,
                product_id,
                business_date,
                actor_id,
                now,
                &[ControlledFneMovement {
                    lot_id: Some(lot.lot_id.clone()),
                    lot_number: Some(receipt.lot_number.clone()),
                    movement_type: "receipt",
                    quantity_delta: receipt.base_quantity,
                    notes: Some(reason.to_string()),
                }],
            )?;
        }
        lot_ids.push(lot.lot_id);
    }

    Ok(lot_ids)
}

#[allow(clippy::too_many_arguments)]
fn return_purchase_item_lots_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    purchase_return_item_id: &str,
    product_id: &str,
    allocations: &[ResolvedReturnLotAllocation],
    now: &str,
    business_date: &str,
    actor_id: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<(Vec<String>, i128), PurchasingWriteError> {
    let exact_allocs: Vec<ExactLotAllocation> = allocations
        .iter()
        .map(|a| ExactLotAllocation {
            lot_id: a.inventory_lot_id.clone(),
            quantity: a.base_quantity,
        })
        .collect();
    let consumed = consume_exact_inventory_lots_in_tx(
        tx,
        tenant_id,
        site_id,
        product_id,
        &exact_allocs,
        now,
        Some(business_date),
    )?;
    let pharmacy_product = is_pharmacy_product_in_tx(tx, tenant_id, product_id)?;
    let consumed_by_id: HashMap<&str, &_> =
        consumed.iter().map(|c| (c.lot_id.as_str(), c)).collect();
    let meta = pharmacy_lot_event_meta(
        tenant_id,
        actor_id,
        device_id,
        operation_id,
        idempotency_key,
    );
    let mut fne_movements: Vec<ControlledFneMovement> = Vec::new();
    let mut total_cents: i128 = 0;

    for alloc in allocations {
        let has_exact_val = match alloc.total_cost_cents {
            None => false,
            Some(c) if c < 0 => {
                return Err(PurchasingWriteError::Conflict {
                    error_code: Some("INVENTORY_VALUE_INVALID"),
                    message: "Receipt value cannot be negative".to_string(),
                    details: None,
                });
            }
            Some(c) => {
                let _ = from_cents_f64(i128::from(c))?;
                true
            }
        };
        let Some(&consumed_lot) = consumed_by_id.get(alloc.inventory_lot_id.as_str()) else {
            return Err(PurchasingWriteError::Conflict {
                error_code: Some("LOT_STOCK_INCONSISTENT"),
                message:
                    "A returned purchase lot no longer matches its frozen receipt identity or cost"
                        .to_string(),
                details: Some(json!({ "inventoryLotId": alloc.inventory_lot_id })),
            });
        };
        if consumed_lot.lot_number != alloc.lot_number_snapshot
            || consumed_lot.expires_at != alloc.expires_at_snapshot
            || (!has_exact_val
                && round_money(consumed_lot.unit_cost) != round_money(alloc.unit_cost))
        {
            return Err(PurchasingWriteError::Conflict {
                error_code: Some("LOT_STOCK_INCONSISTENT"),
                message:
                    "A returned purchase lot no longer matches its frozen receipt identity or cost"
                        .to_string(),
                details: Some(json!({ "inventoryLotId": alloc.inventory_lot_id })),
            });
        }
        let consumed_cents = to_cents_i128(consumed_lot.total_cost).ok_or_else(|| {
            PurchasingWriteError::Conflict {
                error_code: Some("INVENTORY_VALUE_INVALID"),
                message: "Consumed lot cost exceeds exact cent range".to_string(),
                details: None,
            }
        })?;
        let consumed_cents_i64 =
            i64::try_from(consumed_cents).map_err(|_| PurchasingWriteError::Conflict {
                error_code: Some("INVENTORY_VALUE_INVALID"),
                message: "Consumed lot cost overflow".to_string(),
                details: None,
            })?;
        total_cents += consumed_cents;

        tx.execute(
            "INSERT INTO purchase_return_item_lots (
                id, tenant_id, purchase_return_item_id, purchase_item_lot_id,
                inventory_lot_id, base_quantity, unit_cost, total_cost_cents, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                nanoid_21(),
                tenant_id,
                purchase_return_item_id,
                alloc.purchase_item_lot_id,
                alloc.inventory_lot_id,
                alloc.base_quantity,
                consumed_lot.unit_cost,
                consumed_cents_i64,
                now,
            ],
        )?;

        if pharmacy_product {
            let (next_status, new_on_hand): (String, f64) = tx.query_row(
                "SELECT status, on_hand FROM inventory_lots WHERE tenant_id = ?1 AND id = ?2",
                params![tenant_id, consumed_lot.lot_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            write_inventory_lot_event_in_tx(
                tx,
                &meta,
                &InventoryLotEventSnapshot {
                    tenant_id,
                    site_id,
                    product_id,
                    lot_id: &consumed_lot.lot_id,
                    event_type: "supplier_return",
                    previous_status: Some(&consumed_lot.source_status),
                    next_status: &next_status,
                    quantity_snapshot: new_on_hand,
                    reason: "Purchase return to supplier",
                    reference_type: Some("purchase_return_item"),
                    reference_id: Some(purchase_return_item_id),
                    actor_id,
                    occurred_at: now,
                },
            )?;
            fne_movements.push(ControlledFneMovement {
                lot_id: Some(consumed_lot.lot_id.clone()),
                lot_number: Some(consumed_lot.lot_number.clone()),
                movement_type: "supplier_return",
                quantity_delta: -alloc.base_quantity,
                notes: Some("Purchase return to supplier".to_string()),
            });
        }
    }

    record_controlled_stock_movements_in_fne_ledger_in_tx(
        tx,
        tenant_id,
        site_id,
        product_id,
        business_date,
        actor_id,
        now,
        &fne_movements,
    )?;

    let _ = from_cents_f64(total_cents)?;
    let lot_ids = consumed.into_iter().map(|c| c.lot_id).collect();
    Ok((lot_ids, total_cents))
}

#[allow(clippy::too_many_arguments)]
fn void_purchase_item_lots_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    site_id: &str,
    purchase_item_id: &str,
    product_id: &str,
    expected_base_quantity: f64,
    now: &str,
    business_date: &str,
    actor_id: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
) -> Result<(Vec<String>, i128), PurchasingWriteError> {
    struct ProvenanceRow {
        inventory_lot_id: String,
        lot_number_snapshot: String,
        expires_at_snapshot: Option<String>,
        base_quantity: f64,
        unit_cost: f64,
        total_cost_cents: Option<i64>,
    }
    let rows: Vec<ProvenanceRow> = {
        let mut stmt = tx.prepare(
            "SELECT inventory_lot_id, lot_number_snapshot, expires_at_snapshot,
                    base_quantity, unit_cost, total_cost_cents
             FROM purchase_item_lots
             WHERE tenant_id = ?1 AND purchase_item_id = ?2",
        )?;
        stmt.query_map(params![tenant_id, purchase_item_id], |r| {
            Ok(ProvenanceRow {
                inventory_lot_id: r.get(0)?,
                lot_number_snapshot: r.get(1)?,
                expires_at_snapshot: r.get(2)?,
                base_quantity: r.get(3)?,
                unit_cost: r.get(4)?,
                total_cost_cents: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };

    let allocated = rows
        .iter()
        .fold(0.0_f64, |sum, r| round_quantity(sum + r.base_quantity, 12));
    if rows.is_empty() || (allocated - expected_base_quantity).abs() > QUANTITY_EPSILON {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("LOT_STOCK_INCONSISTENT"),
            message: "Purchase lot provenance does not reconcile to the line being voided"
                .to_string(),
            details: Some(json!({
                "purchaseItemId": purchase_item_id,
                "allocated": allocated,
                "expected": expected_base_quantity,
            })),
        });
    }

    let exact_allocs: Vec<ExactLotAllocation> = rows
        .iter()
        .map(|r| ExactLotAllocation {
            lot_id: r.inventory_lot_id.clone(),
            quantity: r.base_quantity,
        })
        .collect();
    let consumed = consume_exact_inventory_lots_in_tx(
        tx,
        tenant_id,
        site_id,
        product_id,
        &exact_allocs,
        now,
        Some(business_date),
    )?;

    let provenance_by_lot_id: HashMap<&str, &ProvenanceRow> = rows
        .iter()
        .map(|r| (r.inventory_lot_id.as_str(), r))
        .collect();
    for lot in &consumed {
        let Some(&prov) = provenance_by_lot_id.get(lot.lot_id.as_str()) else {
            return Err(PurchasingWriteError::Conflict {
                error_code: Some("LOT_STOCK_INCONSISTENT"),
                message: "Purchase lot identity or unit cost changed and cannot be voided exactly"
                    .to_string(),
                details: Some(json!({ "lotId": lot.lot_id })),
            });
        };
        let has_exact_val = match prov.total_cost_cents {
            None => false,
            Some(c) if c < 0 => {
                return Err(PurchasingWriteError::Conflict {
                    error_code: Some("INVENTORY_VALUE_INVALID"),
                    message: "Receipt value cannot be negative".to_string(),
                    details: None,
                });
            }
            Some(c) => {
                let _ = from_cents_f64(i128::from(c))?;
                true
            }
        };
        if prov.lot_number_snapshot != lot.lot_number
            || prov.expires_at_snapshot != lot.expires_at
            || (!has_exact_val && round_money(prov.unit_cost) != round_money(lot.unit_cost))
        {
            return Err(PurchasingWriteError::Conflict {
                error_code: Some("LOT_STOCK_INCONSISTENT"),
                message: "Purchase lot identity or unit cost changed and cannot be voided exactly"
                    .to_string(),
                details: Some(json!({ "lotId": lot.lot_id })),
            });
        }
        if matches!(
            lot.source_status.as_str(),
            "expired" | "quarantined" | "recalled"
        ) {
            return Err(PurchasingWriteError::Conflict {
                error_code: Some("LOT_STOCK_INCONSISTENT"),
                message: "A non-vendable purchase lot cannot be erased by voiding its receipt"
                    .to_string(),
                details: Some(json!({
                    "lotId": lot.lot_id,
                    "status": lot.source_status,
                })),
            });
        }
    }

    if is_pharmacy_product_in_tx(tx, tenant_id, product_id)? {
        let meta = pharmacy_lot_event_meta(
            tenant_id,
            actor_id,
            device_id,
            operation_id,
            idempotency_key,
        );
        let mut fne_movements = Vec::with_capacity(consumed.len());
        for lot in &consumed {
            let (next_status, new_on_hand): (String, f64) = tx.query_row(
                "SELECT status, on_hand FROM inventory_lots WHERE tenant_id = ?1 AND id = ?2",
                params![tenant_id, lot.lot_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            write_inventory_lot_event_in_tx(
                tx,
                &meta,
                &InventoryLotEventSnapshot {
                    tenant_id,
                    site_id,
                    product_id,
                    lot_id: &lot.lot_id,
                    event_type: "supplier_return",
                    previous_status: Some(&lot.source_status),
                    next_status: &next_status,
                    quantity_snapshot: new_on_hand,
                    reason: "Purchase receipt voided",
                    reference_type: Some("purchase_item"),
                    reference_id: Some(purchase_item_id),
                    actor_id,
                    occurred_at: now,
                },
            )?;
            fne_movements.push(ControlledFneMovement {
                lot_id: Some(lot.lot_id.clone()),
                lot_number: Some(lot.lot_number.clone()),
                movement_type: "supplier_return",
                quantity_delta: -lot.quantity,
                notes: Some("Purchase receipt voided".to_string()),
            });
        }
        record_controlled_stock_movements_in_fne_ledger_in_tx(
            tx,
            tenant_id,
            site_id,
            product_id,
            business_date,
            actor_id,
            now,
            &fne_movements,
        )?;
    }

    let mut total_cents: i128 = 0;
    let mut lot_ids = Vec::with_capacity(consumed.len());
    for lot in consumed {
        let c = to_cents_i128(lot.total_cost).ok_or_else(|| PurchasingWriteError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Consumed lot cost exceeds exact cent range".to_string(),
            details: None,
        })?;
        total_cents += c;
        lot_ids.push(lot.lot_id);
    }
    let _ = from_cents_f64(total_cents)?;
    Ok((lot_ids, total_cents))
}

// ============================================================================
// purchases.create
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreatePurchaseItemInput {
    pub product_id: String,
    pub unit_id: String,
    pub quantity: f64,
    pub cost_per_unit: f64,
    pub serial_numbers: Vec<String>,
    pub lot_receipts: Vec<PurchaseLotReceiptInput>,
}

#[derive(Debug, Clone)]
pub struct CreatePurchaseArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub request_site_id: Option<&'a str>,
    pub paired_site_id: Option<&'a str>,
    pub provider_id: &'a str,
    pub notes: Option<&'a str>,
    pub document_type: Option<&'a str>,
    pub document_number: Option<&'a str>,
    pub items: &'a [CreatePurchaseItemInput],
}

#[allow(clippy::too_many_arguments)]
fn apply_purchase_line_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    user_id: &str,
    device_id: &str,
    operation_id: &str,
    idempotency_key: &str,
    provider_id: &str,
    site_id: &str,
    purchase_id: &str,
    purchase_number: &str,
    purchase_item_id: &str,
    source_order_item_id: Option<&str>,
    product_id: &str,
    unit_id: &str,
    quantity: f64,
    unit_equivalence: f64,
    normalized_quantity: f64,
    cost_per_unit: f64,
    base_unit_cost: f64,
    line_total: f64,
    tracks_lots: bool,
    tracks_serials: bool,
    serial_numbers: &[String],
    lot_receipts: &[PurchaseLotReceiptInput],
    serial_notes: &str,
    revalue_source: &str,
    movement_notes: &str,
    now: &str,
    business_date: &str,
    product_stock_state: &mut HashMap<String, f64>,
    site_balance_state: &mut HashMap<String, f64>,
    mutated_lot_ids: &mut Vec<String>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<(), PurchasingWriteError> {
    let value_err_code = if tracks_lots {
        "LOT_COST_INVALID"
    } else {
        "INVENTORY_VALUE_INVALID"
    };
    let receipt_value_cents =
        to_cents_i128(line_total).ok_or_else(|| PurchasingWriteError::Conflict {
            error_code: Some(value_err_code),
            message: "Invalid inventory value".to_string(),
            details: None,
        })?;
    let receipt_cents_i64 =
        i64::try_from(receipt_value_cents).map_err(|_| PurchasingWriteError::Conflict {
            error_code: Some(value_err_code),
            message: "Inventory value cents overflow".to_string(),
            details: None,
        })?;

    tx.execute(
        "INSERT INTO purchase_items (
            id, purchase_id, product_id, source_order_item_id,
            quantity, unit_id, unit_equivalence, cost_per_unit,
            base_unit_cost, total, inventory_value_cents, cogs_value_cents
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
        params![
            purchase_item_id,
            purchase_id,
            product_id,
            source_order_item_id,
            quantity,
            unit_id,
            unit_equivalence,
            cost_per_unit,
            base_unit_cost,
            line_total,
            receipt_cents_i64,
        ],
    )?;

    if tracks_serials {
        receive_product_serial_units_in_tx(
            tx,
            tenant_id,
            site_id,
            product_id,
            serial_numbers,
            base_unit_cost,
            receipt_value_cents,
            serial_notes,
            purchase_item_id,
            now,
            device_id,
            operation_id,
            idempotency_key,
        )?;
    }
    if tracks_lots {
        let received_lot_ids = receive_purchase_item_lots_in_tx(
            tx,
            tenant_id,
            site_id,
            purchase_item_id,
            product_id,
            lot_receipts,
            base_unit_cost,
            receipt_value_cents,
            purchase_number,
            now,
            business_date,
            provider_id,
            user_id,
            device_id,
            operation_id,
            idempotency_key,
        )?;
        mutated_lot_ids.extend(received_lot_ids);
    }

    let previous_stock = match product_stock_state.get(product_id) {
        Some(&v) => v,
        None => get_product_stock_total_in_tx(tx, tenant_id, product_id)?,
    };
    let new_stock = round_quantity(previous_stock + normalized_quantity, 12);
    let previous_site_balance = match site_balance_state.get(product_id) {
        Some(&v) => v,
        None => get_site_on_hand_in_tx(tx, tenant_id, site_id, product_id)?,
    };
    let new_site_balance = round_quantity(previous_site_balance + normalized_quantity, 12);
    product_stock_state.insert(product_id.to_string(), new_stock);
    site_balance_state.insert(product_id.to_string(), new_site_balance);

    ensure_primary_inventory_balance_snapshot(tx, tenant_id, product_id, now)?;
    let valuation_before = read_product_valuation(tx, tenant_id, product_id)?;

    tx.execute(
        "UPDATE products
         SET cost = ?1,
             initial_cost = ?1,
             version = version + CASE WHEN cost IS NOT ?1 OR initial_cost IS NOT ?1 THEN 1 ELSE 0 END,
             sync_status = 'pending',
             sync_version = coalesce(sync_version, 0) + 1,
             updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4",
        params![base_unit_cost, now, product_id, tenant_id],
    )?;

    prepare_product_receipt_in_tx(
        tx,
        valuation_before.as_ref(),
        normalized_quantity,
        receipt_value_cents,
        base_unit_cost,
        base_unit_cost,
        user_id,
        revalue_source,
        purchase_id,
        Some(operation_id),
        anchor_key,
    )?;

    apply_inventory_balance_delta_full_in_tx(
        tx,
        tenant_id,
        site_id,
        product_id,
        normalized_quantity,
        previous_site_balance,
        Some(ValueDeltaCents {
            inventory_cents: receipt_value_cents,
            cogs_cents: receipt_value_cents,
        }),
        tracks_lots,
        tracks_serials,
        now,
    )?;

    sync_catalog_cost_from_pools_in_tx(tx, tenant_id, product_id, now)?;

    tx.execute(
        "INSERT INTO inventory_movements (
            id, tenant_id, product_id, site_id,
            inventory_value_delta_cents, cogs_value_delta_cents,
            type, quantity, previous_stock, new_stock,
            reference, notes, created_by, sync_status, sync_version, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, 'purchase', ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 1, ?12)",
        params![
            nanoid_21(),
            tenant_id,
            product_id,
            site_id,
            receipt_cents_i64,
            normalized_quantity,
            previous_stock,
            new_stock,
            purchase_id,
            movement_notes,
            user_id,
            now,
        ],
    )?;

    Ok(())
}

pub fn create_purchase_tx(
    conn: &mut Connection,
    args: &CreatePurchaseArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<PurchaseDetailRecord, PurchasingWriteError> {
    validate_active_provider(conn, args.tenant_id, args.provider_id)?;
    let clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now = clock.now_iso.clone();

    let seq_ctx = resolve_document_sequential(
        conn,
        args.tenant_id,
        &SequentialSpec {
            doc_type: "purchase",
            missing_code: "PURCHASE_SEQUENTIAL_MISSING",
            missing_site_msg: "No active purchase sequential is configured for the selected site",
            missing_org_msg: "No active purchase sequential is configured for the current organization",
        },
        args.request_site_id,
        args.paired_site_id,
    )?;

    let site_id = args.request_site_id.unwrap_or(&seq_ctx.site_id).to_string();
    let site_row: Option<(String, bool)> = conn
        .query_row(
            "SELECT name, coalesce(is_active, 1) FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![args.tenant_id, site_id],
            |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
        )
        .optional()?;
    let Some((site_name, site_active)) = site_row else {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Selected purchase site was not found or is inactive".to_string(),
            details: None,
        });
    };
    if !site_active {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Selected purchase site was not found or is inactive".to_string(),
            details: None,
        });
    }

    let purchase_id = nanoid_21();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, args.tenant_id, &clock, Utc::now())?;

    struct ResolvedLine {
        id: String,
        product_id: String,
        unit_id: String,
        quantity: f64,
        unit_equivalence: f64,
        normalized_quantity: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        total: f64,
        tracks_lots: bool,
        tracks_serials: bool,
        serial_numbers: Vec<String>,
        lot_receipts: Vec<PurchaseLotReceiptInput>,
    }

    let mut subtotal = 0.0_f64;
    let mut base_units_received = 0.0_f64;
    let mut lines = Vec::with_capacity(args.items.len());

    for item in args.items {
        let prod: Option<(String, bool, bool, bool, bool, String)> = tx
            .query_row(
                "SELECT name, coalesce(is_active, 1), tracks_stock, tracks_lots, tracks_serials, catalog_type
                 FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![item.product_id, args.tenant_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? != 0,
                        r.get::<_, i64>(3)? != 0,
                        r.get::<_, i64>(4)? != 0,
                        r.get(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((prod_name, is_active, tracks_stock, tracks_lots, tracks_serials, catalog_type)) =
            prod
        else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found or is inactive",
                item.product_id
            )));
        };
        if !is_active {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found or is inactive",
                item.product_id
            )));
        }
        if !tracks_stock {
            return Err(PurchasingWriteError::BadRequest {
                error_code: Some("PRODUCT_SERVICE_STOCK_NOT_TRACKED"),
                message: "A service item does not manage inventory and cannot receive stock"
                    .to_string(),
                details: None,
            });
        }

        let unit_row: Option<(f64, bool)> = tx
            .query_row(
                "SELECT uxp.equivalence, coalesce(u.is_active, 1)
                 FROM unit_x_product uxp
                 INNER JOIN units u ON uxp.unit_id = u.id AND u.tenant_id = ?1
                 WHERE uxp.product_id = ?2 AND uxp.unit_id = ?3
                 LIMIT 1",
                params![args.tenant_id, item.product_id, item.unit_id],
                |r| Ok((r.get(0)?, r.get::<_, i64>(1)? != 0)),
            )
            .optional()?;
        let Some((equivalence, unit_active)) = unit_row else {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: None,
            });
        };
        if !unit_active {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!("Unit selection is invalid for product \"{prod_name}\""),
                details: None,
            });
        }

        let normalized_qty = item.quantity * equivalence;
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "The selected quantity must resolve to a positive stock quantity"
                    .to_string(),
                details: None,
            });
        }

        let serial_numbers =
            normalize_serial_receipt_numbers(tracks_serials, normalized_qty, &item.serial_numbers)?;
        let lot_receipts = resolve_lot_receipts(tracks_lots, normalized_qty, &item.lot_receipts)?;

        if tracks_serials || tracks_lots {
            assert_catalog_stock_mutation_allowed(&catalog_type, normalized_qty)?;
        } else {
            assert_aggregate_stock_mutation_allowed(
                &catalog_type,
                tracks_stock,
                tracks_lots,
                tracks_serials,
                normalized_qty,
            )?;
        }

        let cost_per_unit = round_money(item.cost_per_unit);
        let base_unit_cost = round_money(cost_per_unit / equivalence);
        let line_total = round_money(cost_per_unit * item.quantity);
        subtotal = round_money(subtotal + line_total);
        base_units_received = round_quantity(base_units_received + normalized_qty, 12);

        lines.push(ResolvedLine {
            id: nanoid_21(),
            product_id: item.product_id.clone(),
            unit_id: item.unit_id.clone(),
            quantity: item.quantity,
            unit_equivalence: equivalence,
            normalized_quantity: normalized_qty,
            cost_per_unit,
            base_unit_cost,
            total: line_total,
            tracks_lots,
            tracks_serials,
            serial_numbers,
            lot_receipts,
        });
    }

    let purchase_number = allocate_next_sequential_in_tx(&tx, args.tenant_id, &seq_ctx.id, &now)?;
    let total = subtotal;

    tx.execute(
        "INSERT INTO purchases (
            id, tenant_id, purchase_number, provider_id, order_id, site_id,
            status, subtotal, total, notes, document_type, document_number,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, NULL, ?5, 'completed', ?6, ?7, ?8, ?9, ?10, ?11, 'pending', 1, ?12, ?12)",
        params![
            purchase_id,
            args.tenant_id,
            purchase_number,
            args.provider_id,
            site_id,
            subtotal,
            total,
            args.notes,
            args.document_type,
            args.document_number,
            args.user_id,
            now,
        ],
    )?;

    let mut product_stock_state: HashMap<String, f64> = HashMap::new();
    let mut site_balance_state: HashMap<String, f64> = HashMap::new();
    let mut mutated_lot_ids: Vec<String> = Vec::new();
    let movement_notes = format!("Purchase {purchase_number} · {site_name}");
    let serial_notes = format!("Purchase {purchase_number}");

    for line in &lines {
        apply_purchase_line_in_tx(
            &tx,
            args.tenant_id,
            args.user_id,
            args.device_id,
            args.operation_id,
            args.idempotency_key,
            args.provider_id,
            &site_id,
            &purchase_id,
            &purchase_number,
            &line.id,
            None,
            &line.product_id,
            &line.unit_id,
            line.quantity,
            line.unit_equivalence,
            line.normalized_quantity,
            line.cost_per_unit,
            line.base_unit_cost,
            line.total,
            line.tracks_lots,
            line.tracks_serials,
            &line.serial_numbers,
            &line.lot_receipts,
            &serial_notes,
            "purchase",
            &movement_notes,
            &now,
            &clock.business_date,
            &mut product_stock_state,
            &mut site_balance_state,
            &mut mutated_lot_ids,
            anchor_key,
        )?;
    }

    let after_val = json!({
        "status": "completed",
        "purchaseNumber": purchase_number,
        "total": total,
        "lineCount": lines.len(),
        "baseUnitsReceived": base_units_received,
    });
    let meta_val = json!({
        "providerId": args.provider_id,
        "siteId": site_id,
        "siteName": site_name,
        "source": "direct",
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "purchase.receive",
            resource_type: "purchase",
            resource_id: &purchase_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    if args.document_type.is_some() || args.document_number.is_some() {
        let doc_after = json!({
            "documentType": args.document_type,
            "documentNumber": args.document_number,
        });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                id: None,
                tenant_id: args.tenant_id,
                actor_id: args.user_id,
                action: "purchase.document_updated",
                resource_type: "purchase",
                resource_id: &purchase_id,
                before: None,
                after: Some(&doc_after),
                metadata: None,
                operation_id: Some(args.operation_id),
                created_at: None,
            },
        )?;
    }

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "purchases",
            entity_id: &purchase_id,
            operation: "create",
            data: &json!({
                "id": purchase_id,
                "purchaseNumber": purchase_number,
                "providerId": args.provider_id,
                "total": total,
                "siteId": site_id,
                "documentType": args.document_type,
                "documentNumber": args.document_number,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let mut lot_evidence = Map::new();
    lot_evidence.insert("purchaseId".into(), json!(purchase_id));
    lot_evidence.insert("purchaseNumber".into(), json!(purchase_number));
    lot_evidence.insert("source".into(), json!("direct"));
    enqueue_inventory_lot_snapshots_in_tx(
        &tx,
        args.tenant_id,
        args.device_id,
        args.operation_id,
        args.idempotency_key,
        &mutated_lot_ids,
        &lot_evidence,
    )?;

    let result = get_purchase_record(&tx, args.tenant_id, &purchase_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "purchases.create",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// purchases.createFromOrder
// ============================================================================

#[derive(Debug, Clone)]
pub struct ReceiveOrderLineInput {
    pub order_item_id: String,
    pub quantity: f64,
    pub serial_numbers: Vec<String>,
    pub lot_receipts: Vec<PurchaseLotReceiptInput>,
}

#[derive(Debug, Clone)]
pub struct CreatePurchaseFromOrderArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub paired_site_id: Option<&'a str>,
    pub order_id: &'a str,
    pub items: Option<&'a [ReceiveOrderLineInput]>,
    pub notes: Option<&'a str>,
    pub document_type: Option<&'a str>,
    pub document_number: Option<&'a str>,
}

pub fn create_purchase_from_order_tx(
    conn: &mut Connection,
    args: &CreatePurchaseFromOrderArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<PurchaseDetailRecord, PurchasingWriteError> {
    struct OrderPreflight {
        provider_id: String,
        site_id: String,
        site_name: String,
        order_number: String,
        notes: Option<String>,
        status: String,
        sync_version: Option<i64>,
    }
    let order = conn
        .query_row(
            "SELECT o.provider_id, o.site_id, s.name, o.order_number, o.notes, o.status, o.sync_version
             FROM orders o
             INNER JOIN providers pr ON o.provider_id = pr.id AND pr.tenant_id = ?2
             INNER JOIN sites s ON o.site_id = s.id AND s.tenant_id = ?2
             WHERE o.id = ?1 AND o.tenant_id = ?2
             LIMIT 1",
            params![args.order_id, args.tenant_id],
            |r| {
                Ok(OrderPreflight {
                    provider_id: r.get(0)?,
                    site_id: r.get(1)?,
                    site_name: r.get(2)?,
                    order_number: r.get(3)?,
                    notes: r.get(4)?,
                    status: r.get(5)?,
                    sync_version: r.get(6)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| PurchasingWriteError::NotFound("Order not found".to_string()))?;

    if let Some(psid) = args.paired_site_id
        && order.site_id != psid
    {
        return Err(PurchasingWriteError::Forbidden {
            error_code: Some("DEVICE_PAIRED_SITE_MISMATCH"),
            message:
                "This terminal is paired to a different site and cannot operate on the requested site"
                    .to_string(),
        });
    }
    if order.status == "draft" {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("ORDER_DRAFT_INVALID_STATUS"),
            message: "A purchase-order draft must be submitted before stock can be received"
                .to_string(),
            details: Some(json!({ "status": order.status })),
        });
    }
    if order.status == "voided" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Voided orders cannot be received".to_string(),
            details: None,
        });
    }
    if order.status == "received" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Order has already been fully received".to_string(),
            details: None,
        });
    }

    let clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now = clock.now_iso.clone();
    let seq_ctx = resolve_document_sequential(
        conn,
        args.tenant_id,
        &SequentialSpec {
            doc_type: "purchase",
            missing_code: "PURCHASE_SEQUENTIAL_MISSING",
            missing_site_msg: "No active purchase sequential is configured for the selected site",
            missing_org_msg: "No active purchase sequential is configured for the current organization",
        },
        Some(&order.site_id),
        args.paired_site_id,
    )?;

    let purchase_id = nanoid_21();
    let next_order_sync_version = order.sync_version.unwrap_or(0) + 1;

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, args.tenant_id, &clock, Utc::now())?;

    let tx_order: Option<(String, Option<i64>)> = tx
        .query_row(
            "SELECT status, sync_version FROM orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.order_id, args.tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((tx_status, tx_sv)) = tx_order else {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while this receipt was waiting for the inventory writer"
                .to_string(),
            details: None,
        });
    };
    if tx_status != order.status || tx_sv != order.sync_version {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while this receipt was waiting for the inventory writer"
                .to_string(),
            details: None,
        });
    }

    struct OrderLineRow {
        id: String,
        product_id: String,
        product_name: String,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
        quantity: f64,
        unit_id: String,
        unit_equivalence: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
    }
    let mut oi_stmt = tx.prepare(
        "SELECT
            oi.id, oi.product_id, p.name, p.tracks_stock, p.tracks_lots,
            p.tracks_serials, p.catalog_type, oi.quantity, oi.unit_id,
            oi.unit_equivalence, oi.cost_per_unit, oi.base_unit_cost
         FROM order_items oi
         INNER JOIN products p ON oi.product_id = p.id AND p.tenant_id = ?1
         INNER JOIN orders o ON oi.order_id = o.id AND o.tenant_id = ?1
         WHERE oi.order_id = ?2 AND o.id = ?2",
    )?;
    let order_lines: Vec<OrderLineRow> = oi_stmt
        .query_map(params![args.tenant_id, args.order_id], |r| {
            Ok(OrderLineRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                product_name: r.get(2)?,
                tracks_stock: r.get::<_, i64>(3)? != 0,
                tracks_lots: r.get::<_, i64>(4)? != 0,
                tracks_serials: r.get::<_, i64>(5)? != 0,
                catalog_type: r.get(6)?,
                quantity: r.get(7)?,
                unit_id: r.get(8)?,
                unit_equivalence: r.get(9)?,
                cost_per_unit: r.get(10)?,
                base_unit_cost: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(oi_stmt);

    if order_lines.is_empty() {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Order cannot be received because it has no line items".to_string(),
            details: None,
        });
    }

    let mut rq_stmt = tx.prepare(
        "SELECT pi.source_order_item_id, coalesce(sum(pi.quantity), 0)
         FROM purchase_items pi
         INNER JOIN purchases p ON pi.purchase_id = p.id
         WHERE p.tenant_id = ?1
           AND p.order_id = ?2
           AND p.status IN ('completed', 'partial_returned', 'returned')
         GROUP BY pi.source_order_item_id",
    )?;
    let mut received_map: HashMap<String, f64> = HashMap::new();
    for row in rq_stmt.query_map(params![args.tenant_id, args.order_id], |r| {
        Ok((r.get::<_, Option<String>>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (soid_opt, qty) = row?;
        if let Some(soid) = soid_opt {
            received_map.insert(soid, round_quantity(qty, 12));
        }
    }
    drop(rq_stmt);

    let line_by_id: HashMap<&str, &OrderLineRow> =
        order_lines.iter().map(|l| (l.id.as_str(), l)).collect();

    let requested: Vec<ReceiveOrderLineInput> = match args.items {
        Some(items) if !items.is_empty() => items.to_vec(),
        _ => order_lines
            .iter()
            .filter_map(|l| {
                let rem = l.quantity - received_map.get(&l.id).copied().unwrap_or(0.0);
                if rem > 0.0 {
                    Some(ReceiveOrderLineInput {
                        order_item_id: l.id.clone(),
                        quantity: rem,
                        serial_numbers: Vec::new(),
                        lot_receipts: Vec::new(),
                    })
                } else {
                    None
                }
            })
            .collect(),
    };
    if requested.is_empty() {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Order has no remaining quantities available to receive".to_string(),
            details: None,
        });
    }

    struct ResolvedReceiptLine {
        id: String,
        source_order_item_id: String,
        product_id: String,
        unit_id: String,
        quantity: f64,
        unit_equivalence: f64,
        normalized_quantity: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        total: f64,
        tracks_lots: bool,
        tracks_serials: bool,
        serial_numbers: Vec<String>,
        lot_receipts: Vec<PurchaseLotReceiptInput>,
    }

    let mut seen_ids = HashSet::new();
    let mut subtotal = 0.0_f64;
    let mut base_units_received = 0.0_f64;
    let mut resolved = Vec::with_capacity(requested.len());

    for req in &requested {
        if !seen_ids.insert(req.order_item_id.as_str()) {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "Duplicate order lines cannot be received in the same request".to_string(),
                details: None,
            });
        }
        let Some(&line) = line_by_id.get(req.order_item_id.as_str()) else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Order line {} was not found",
                req.order_item_id
            )));
        };
        let already = received_map.get(&line.id).copied().unwrap_or(0.0);
        let remaining = round_quantity(line.quantity - already, 12);
        if remaining <= QUANTITY_EPSILON {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Order line \"{}\" is already fully received",
                    line.product_name
                ),
                details: None,
            });
        }
        if req.quantity - remaining > QUANTITY_EPSILON {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot receive {} units for \"{}\" because only {} remain pending",
                    req.quantity, line.product_name, remaining
                ),
                details: None,
            });
        }
        let normalized_qty = req.quantity * line.unit_equivalence;
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "The selected quantity must resolve to a positive stock quantity"
                    .to_string(),
                details: None,
            });
        }

        let serial_numbers = normalize_serial_receipt_numbers(
            line.tracks_serials,
            normalized_qty,
            &req.serial_numbers,
        )?;
        let lot_receipts =
            resolve_lot_receipts(line.tracks_lots, normalized_qty, &req.lot_receipts)?;

        if line.tracks_serials || line.tracks_lots {
            assert_catalog_stock_mutation_allowed(&line.catalog_type, normalized_qty)?;
        } else {
            assert_aggregate_stock_mutation_allowed(
                &line.catalog_type,
                line.tracks_stock,
                line.tracks_lots,
                line.tracks_serials,
                normalized_qty,
            )?;
        }

        let cost_per_unit = round_money(line.cost_per_unit);
        let base_unit_cost = round_money(line.base_unit_cost);
        let line_total = round_money(req.quantity * cost_per_unit);
        subtotal = round_money(subtotal + line_total);
        base_units_received = round_quantity(base_units_received + normalized_qty, 12);

        resolved.push(ResolvedReceiptLine {
            id: nanoid_21(),
            source_order_item_id: line.id.clone(),
            product_id: line.product_id.clone(),
            unit_id: line.unit_id.clone(),
            quantity: req.quantity,
            unit_equivalence: line.unit_equivalence,
            normalized_quantity: normalized_qty,
            cost_per_unit,
            base_unit_cost,
            total: line_total,
            tracks_lots: line.tracks_lots,
            tracks_serials: line.tracks_serials,
            serial_numbers,
            lot_receipts,
        });
        received_map.insert(line.id.clone(), round_quantity(already + req.quantity, 12));
    }

    let fully_received_count = order_lines
        .iter()
        .filter(|l| {
            let rec = received_map.get(&l.id).copied().unwrap_or(0.0);
            rec + QUANTITY_EPSILON >= l.quantity
        })
        .count();
    let next_order_status = if fully_received_count == order_lines.len() {
        "received"
    } else {
        "partial_received"
    };

    let claimed = match order.sync_version {
        Some(sv) => tx.execute(
            "UPDATE orders
             SET status = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version = ?7",
            params![
                next_order_status,
                now,
                next_order_sync_version,
                args.order_id,
                args.tenant_id,
                order.status,
                sv
            ],
        )?,
        None => tx.execute(
            "UPDATE orders
             SET status = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version IS NULL",
            params![
                next_order_status,
                now,
                next_order_sync_version,
                args.order_id,
                args.tenant_id,
                order.status
            ],
        )?,
    };
    if claimed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "Order changed while this receipt was being recorded".to_string(),
            details: None,
        });
    }

    let purchase_number = allocate_next_sequential_in_tx(&tx, args.tenant_id, &seq_ctx.id, &now)?;
    let total = subtotal;
    let mut notes_parts = Vec::new();
    if let Some(ref on) = order.notes
        && !on.is_empty()
    {
        notes_parts.push(on.as_str());
    }
    if let Some(in_n) = args.notes
        && !in_n.is_empty()
    {
        notes_parts.push(in_n);
    }
    let received_label = format!("Received from order {}", order.order_number);
    notes_parts.push(&received_label);
    let combined_notes = notes_parts.join(" | ");

    tx.execute(
        "INSERT INTO purchases (
            id, tenant_id, purchase_number, provider_id, order_id, site_id,
            status, subtotal, total, notes, document_type, document_number,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'completed', ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13, ?13)",
        params![
            purchase_id,
            args.tenant_id,
            purchase_number,
            order.provider_id,
            args.order_id,
            order.site_id,
            subtotal,
            total,
            combined_notes,
            args.document_type,
            args.document_number,
            args.user_id,
            now,
        ],
    )?;

    let mut product_stock_state: HashMap<String, f64> = HashMap::new();
    let mut site_balance_state: HashMap<String, f64> = HashMap::new();
    let mut mutated_lot_ids: Vec<String> = Vec::new();
    let movement_notes = format!(
        "Purchase {purchase_number} · received from order {}",
        order.order_number
    );
    let serial_notes = format!("Purchase {purchase_number} · order {}", order.order_number);

    for line in &resolved {
        apply_purchase_line_in_tx(
            &tx,
            args.tenant_id,
            args.user_id,
            args.device_id,
            args.operation_id,
            args.idempotency_key,
            &order.provider_id,
            &order.site_id,
            &purchase_id,
            &purchase_number,
            &line.id,
            Some(&line.source_order_item_id),
            &line.product_id,
            &line.unit_id,
            line.quantity,
            line.unit_equivalence,
            line.normalized_quantity,
            line.cost_per_unit,
            line.base_unit_cost,
            line.total,
            line.tracks_lots,
            line.tracks_serials,
            &line.serial_numbers,
            &line.lot_receipts,
            &serial_notes,
            "order_receipt",
            &movement_notes,
            &now,
            &clock.business_date,
            &mut product_stock_state,
            &mut site_balance_state,
            &mut mutated_lot_ids,
            anchor_key,
        )?;
    }

    let after_val = json!({
        "status": "completed",
        "purchaseNumber": purchase_number,
        "total": total,
        "lineCount": resolved.len(),
        "baseUnitsReceived": base_units_received,
    });
    let meta_val = json!({
        "providerId": order.provider_id,
        "siteId": order.site_id,
        "siteName": order.site_name,
        "source": "order",
        "orderId": args.order_id,
        "orderNumber": order.order_number,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "purchase.receive",
            resource_type: "purchase",
            resource_id: &purchase_id,
            before: None,
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    if args.document_type.is_some() || args.document_number.is_some() {
        let doc_after = json!({
            "documentType": args.document_type,
            "documentNumber": args.document_number,
        });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                id: None,
                tenant_id: args.tenant_id,
                actor_id: args.user_id,
                action: "purchase.document_updated",
                resource_type: "purchase",
                resource_id: &purchase_id,
                before: None,
                after: Some(&doc_after),
                metadata: None,
                operation_id: Some(args.operation_id),
                created_at: None,
            },
        )?;
    }

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "purchases",
            entity_id: &purchase_id,
            operation: "create",
            data: &json!({
                "id": purchase_id,
                "purchaseNumber": purchase_number,
                "providerId": order.provider_id,
                "orderId": args.order_id,
                "total": total,
                "siteId": order.site_id,
                "documentType": args.document_type,
                "documentNumber": args.document_number,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "orders",
            entity_id: args.order_id,
            operation: "update",
            data: &json!({
                "id": args.order_id,
                "status": next_order_status,
                "receivedPurchaseId": purchase_id,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let mut lot_evidence = Map::new();
    lot_evidence.insert("purchaseId".into(), json!(purchase_id));
    lot_evidence.insert("purchaseNumber".into(), json!(purchase_number));
    lot_evidence.insert("orderId".into(), json!(args.order_id));
    lot_evidence.insert("source".into(), json!("order"));
    enqueue_inventory_lot_snapshots_in_tx(
        &tx,
        args.tenant_id,
        args.device_id,
        args.operation_id,
        args.idempotency_key,
        &mutated_lot_ids,
        &lot_evidence,
    )?;

    let result = get_purchase_record(&tx, args.tenant_id, &purchase_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "purchases.createFromOrder",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

// ============================================================================
// Purchase reversal helpers: returnPurchase & void
// ============================================================================

pub fn build_returned_purchase_notes(
    existing_notes: Option<&str>,
    reason: Option<&str>,
) -> Option<String> {
    let Some(r) = reason.filter(|s| !s.is_empty()) else {
        return existing_notes.map(ToString::to_string);
    };
    let prefix = match existing_notes {
        Some(n) if !n.is_empty() => format!("{n} | "),
        _ => String::new(),
    };
    Some(format!("{prefix}Returned: {r}"))
}

/// Cumulative frozen receipt slice matching `frozenReceiptSlice` in `values.ts`.
fn frozen_receipt_slice_cents(
    inventory_value_cents: Option<i64>,
    cogs_value_cents: Option<i64>,
    line_quantity: f64,
    returned_before: f64,
    quantity: f64,
) -> Result<Option<ValueDeltaCents>, PurchasingWriteError> {
    let (Some(inv_c), Some(cogs_c)) = (inventory_value_cents, cogs_value_cents) else {
        return Ok(None);
    };
    if line_quantity <= 0.0 {
        return Ok(None);
    }
    let before = returned_before.min(line_quantity);
    let after = (before + quantity).min(line_quantity);
    let share = |total_cents: i128| -> Result<i128, PurchasingWriteError> {
        let consumed = |up_to: f64| -> Result<i128, PurchasingWriteError> {
            if up_to <= 0.0 {
                Ok(0)
            } else {
                allocate_inventory_value_cents(total_cents, line_quantity, up_to).ok_or_else(|| {
                    PurchasingWriteError::Conflict {
                        error_code: Some("INVENTORY_VALUE_INVALID"),
                        message: "Invalid receipt slice allocation".to_string(),
                        details: None,
                    }
                })
            }
        };
        Ok(consumed(after)? - consumed(before)?)
    };
    Ok(Some(ValueDeltaCents {
        inventory_cents: share(i128::from(inv_c))?,
        cogs_cents: share(i128::from(cogs_c))?,
    }))
}

fn freeze_outbound_purchase_value(
    delta: (Option<i64>, Option<i64>),
) -> Result<(i64, i64), PurchasingWriteError> {
    let (Some(inv), Some(cogs)) = delta else {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Purchase stock mutation has no value evidence".to_string(),
            details: None,
        });
    };
    let inv_pos = -inv;
    let cogs_pos = -cogs;
    if inv_pos < 0 || cogs_pos < 0 {
        return Err(PurchasingWriteError::Conflict {
            error_code: Some("INVENTORY_VALUE_INVALID"),
            message: "Purchase value evidence has the wrong direction".to_string(),
            details: None,
        });
    }
    Ok((inv_pos, cogs_pos))
}

#[derive(Debug, Clone)]
pub struct ReturnPurchaseLineInput {
    pub purchase_item_id: String,
    pub quantity: f64,
    pub serial_ids: Vec<String>,
    pub lot_allocations: Vec<ReturnPurchaseLotAllocationInput>,
}

#[derive(Debug, Clone)]
pub struct ReturnPurchaseArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub purchase_id: &'a str,
    pub items: &'a [ReturnPurchaseLineInput],
    pub reason: Option<&'a str>,
}

pub fn return_purchase_tx(
    conn: &mut Connection,
    args: &ReturnPurchaseArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<PurchaseDetailRecord, PurchasingWriteError> {
    let preflight_status: Option<String> = conn
        .query_row(
            "SELECT status FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.purchase_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(st) = preflight_status else {
        return Err(PurchasingWriteError::NotFound(
            "Purchase not found".to_string(),
        ));
    };
    validate_returnable_purchase_status(&st)?;
    let clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now = clock.now_iso.clone();

    let purchase_return_id = nanoid_21();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, args.tenant_id, &clock, Utc::now())?;

    struct PurchaseHead {
        purchase_number: String,
        site_id: String,
        status: String,
        total: f64,
        notes: Option<String>,
        sync_version: Option<i64>,
        updated_at: String,
    }
    let current = tx
        .query_row(
            "SELECT purchase_number, site_id, status, total, notes, sync_version, updated_at
             FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.purchase_id, args.tenant_id],
            |r| {
                Ok(PurchaseHead {
                    purchase_number: r.get(0)?,
                    site_id: r.get(1)?,
                    status: r.get(2)?,
                    total: r.get(3)?,
                    notes: r.get(4)?,
                    sync_version: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    validate_returnable_purchase_status(&current.status)?;

    let mut seen_input_ids = HashSet::new();
    for item in args.items {
        if !seen_input_ids.insert(item.purchase_item_id.as_str()) {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "Duplicate purchase lines cannot be returned in the same request"
                    .to_string(),
                details: None,
            });
        }
    }

    struct PurchaseLineRow {
        id: String,
        product_id: String,
        product_name: String,
        tracks_stock: bool,
        tracks_lots: bool,
        tracks_serials: bool,
        catalog_type: String,
        quantity: f64,
        unit_id: String,
        unit_equivalence: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        inventory_value_cents: Option<i64>,
        cogs_value_cents: Option<i64>,
    }
    let mut pi_stmt = tx.prepare(
        "SELECT
            pi.id, pi.product_id, p.name, p.tracks_stock, p.tracks_lots, p.tracks_serials,
            p.catalog_type, pi.quantity, pi.unit_id, pi.unit_equivalence,
            pi.cost_per_unit, pi.base_unit_cost, pi.inventory_value_cents, pi.cogs_value_cents
         FROM purchase_items pi
         INNER JOIN products p ON pi.product_id = p.id AND p.tenant_id = ?1
         INNER JOIN purchases pu ON pi.purchase_id = pu.id
         WHERE pu.tenant_id = ?1 AND pi.purchase_id = ?2",
    )?;
    let purchase_lines: Vec<PurchaseLineRow> = pi_stmt
        .query_map(params![args.tenant_id, args.purchase_id], |r| {
            Ok(PurchaseLineRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                product_name: r.get(2)?,
                tracks_stock: r.get::<_, i64>(3)? != 0,
                tracks_lots: r.get::<_, i64>(4)? != 0,
                tracks_serials: r.get::<_, i64>(5)? != 0,
                catalog_type: r.get(6)?,
                quantity: r.get(7)?,
                unit_id: r.get(8)?,
                unit_equivalence: r.get(9)?,
                cost_per_unit: r.get(10)?,
                base_unit_cost: r.get(11)?,
                inventory_value_cents: r.get(12)?,
                cogs_value_cents: r.get(13)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(pi_stmt);

    if purchase_lines.is_empty() {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Cannot return a purchase without line items".to_string(),
            details: None,
        });
    }

    let mut ret_stmt = tx.prepare(
        "SELECT pri.purchase_item_id, coalesce(sum(pri.quantity), 0)
         FROM purchase_return_items pri
         INNER JOIN purchase_returns pr ON pri.purchase_return_id = pr.id
         WHERE pr.tenant_id = ?1 AND pr.purchase_id = ?2
         GROUP BY pri.purchase_item_id",
    )?;
    let mut returned_qty_map: HashMap<String, f64> = HashMap::new();
    for row in ret_stmt.query_map(params![args.tenant_id, args.purchase_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
    })? {
        let (pi_id, qty) = row?;
        returned_qty_map.insert(pi_id, round_quantity(qty, 12));
    }
    drop(ret_stmt);

    struct PurchaseLotRow {
        id: String,
        purchase_item_id: String,
        inventory_lot_id: String,
        lot_number_snapshot: String,
        expires_at_snapshot: Option<String>,
        base_quantity: f64,
        unit_cost: f64,
        total_cost_cents: Option<i64>,
    }
    let purchase_lot_rows: Vec<PurchaseLotRow> = if args.items.is_empty() {
        Vec::new()
    } else {
        let ph = (0..args.items.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut p: Vec<SqlValue> = vec![SqlValue::Text(args.tenant_id.to_string())];
        for item in args.items {
            p.push(SqlValue::Text(item.purchase_item_id.clone()));
        }
        let mut stmt = tx.prepare(&format!(
            "SELECT id, purchase_item_id, inventory_lot_id, lot_number_snapshot,
                    expires_at_snapshot, base_quantity, unit_cost, total_cost_cents
             FROM purchase_item_lots
             WHERE tenant_id = ?1 AND purchase_item_id IN ({ph})"
        ))?;
        stmt.query_map(params_from_iter(p.iter()), |r| {
            Ok(PurchaseLotRow {
                id: r.get(0)?,
                purchase_item_id: r.get(1)?,
                inventory_lot_id: r.get(2)?,
                lot_number_snapshot: r.get(3)?,
                expires_at_snapshot: r.get(4)?,
                base_quantity: r.get(5)?,
                unit_cost: r.get(6)?,
                total_cost_cents: r.get(7)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?
    };
    let purchase_lot_by_id: HashMap<&str, &PurchaseLotRow> = purchase_lot_rows
        .iter()
        .map(|r| (r.id.as_str(), r))
        .collect();
    let purchase_lot_item_ids: HashSet<&str> = purchase_lot_rows
        .iter()
        .map(|r| r.purchase_item_id.as_str())
        .collect();

    let mut returned_base_by_purchase_lot: HashMap<String, f64> = HashMap::new();
    if !purchase_lot_rows.is_empty() {
        let ph = (0..purchase_lot_rows.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut p: Vec<SqlValue> = vec![SqlValue::Text(args.tenant_id.to_string())];
        for row in &purchase_lot_rows {
            p.push(SqlValue::Text(row.id.clone()));
        }
        let mut stmt = tx.prepare(&format!(
            "SELECT purchase_item_lot_id, coalesce(sum(base_quantity), 0)
             FROM purchase_return_item_lots
             WHERE tenant_id = ?1 AND purchase_item_lot_id IN ({ph})
             GROUP BY purchase_item_lot_id"
        ))?;
        for row in stmt.query_map(params_from_iter(p.iter()), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
        })? {
            let (pil_id, qty) = row?;
            returned_base_by_purchase_lot.insert(pil_id, qty);
        }
    }

    let line_by_id: HashMap<&str, &PurchaseLineRow> =
        purchase_lines.iter().map(|l| (l.id.as_str(), l)).collect();

    struct ResolvedReturnRow {
        id: String,
        purchase_item_id: String,
        product_id: String,
        product_name: String,
        quantity: f64,
        unit_id: String,
        unit_equivalence: f64,
        cost_per_unit: f64,
        base_unit_cost: f64,
        total: f64,
        normalized_quantity: f64,
        frozen_value: Option<ValueDeltaCents>,
        tracks_lots: bool,
        tracks_serials: bool,
        serial_ids: Vec<String>,
        lot_allocations: Vec<ResolvedReturnLotAllocation>,
    }

    let mut resolved_rows = Vec::with_capacity(args.items.len());
    let mut return_amount = 0.0_f64;

    for input_item in args.items {
        let Some(&line) = line_by_id.get(input_item.purchase_item_id.as_str()) else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Purchase line {} was not found",
                input_item.purchase_item_id
            )));
        };
        let already_returned = returned_qty_map.get(&line.id).copied().unwrap_or(0.0);
        let remaining = round_quantity(line.quantity - already_returned, 12);
        if remaining <= QUANTITY_EPSILON {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Purchase line \"{}\" has already been fully returned",
                    line.product_name
                ),
                details: None,
            });
        }
        if input_item.quantity - remaining > QUANTITY_EPSILON {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot return {} units for \"{}\" because only {} remain available to return",
                    input_item.quantity, line.product_name, remaining
                ),
                details: None,
            });
        }
        let normalized_qty = input_item.quantity * line.unit_equivalence;
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "The selected quantity must resolve to a positive stock quantity"
                    .to_string(),
                details: None,
            });
        }

        assert_lot_tracking_matches_provenance(
            line.tracks_lots,
            purchase_lot_item_ids.contains(line.id.as_str()),
            &line.id,
        )?;

        let mut resolved_lot_allocs: Vec<ResolvedReturnLotAllocation> = Vec::new();
        if line.tracks_serials {
            assert_catalog_stock_mutation_allowed(&line.catalog_type, -normalized_qty)?;
            let unique_serials: HashSet<&str> =
                input_item.serial_ids.iter().map(String::as_str).collect();
            if is_whole_positive_count(normalized_qty) != Some(input_item.serial_ids.len())
                || unique_serials.len() != input_item.serial_ids.len()
            {
                return Err(PurchasingWriteError::BadRequest {
                    error_code: None,
                    message: "Select exactly one unique serial number per returned serialized unit"
                        .to_string(),
                    details: None,
                });
            }
            if !input_item.lot_allocations.is_empty() {
                return Err(PurchasingWriteError::BadRequest {
                    error_code: Some("PRODUCT_LOT_TRACKING_REQUIRED"),
                    message: "Serialized purchase returns cannot include lot allocations"
                        .to_string(),
                    details: None,
                });
            }
        } else if line.tracks_lots {
            if !input_item.serial_ids.is_empty() {
                return Err(PurchasingWriteError::BadRequest {
                    error_code: None,
                    message: "Serial identities cannot be returned for lot-tracked products"
                        .to_string(),
                    details: None,
                });
            }
            if input_item.lot_allocations.is_empty() {
                return Err(PurchasingWriteError::BadRequest {
                    error_code: Some("LOT_ALLOCATION_REQUIRED"),
                    message: "Select the exact purchase lots being returned to the provider"
                        .to_string(),
                    details: None,
                });
            }
            let mut seen_pil = HashSet::with_capacity(input_item.lot_allocations.len());
            let mut allocated_base = 0.0_f64;
            for alloc in &input_item.lot_allocations {
                if !seen_pil.insert(alloc.purchase_item_lot_id.as_str()) {
                    return Err(PurchasingWriteError::BadRequest {
                        error_code: Some("LOT_ALLOCATION_DUPLICATE"),
                        message: "A purchase lot can only appear once in one return line"
                            .to_string(),
                        details: None,
                    });
                }
                let Some(&purchase_lot) =
                    purchase_lot_by_id.get(alloc.purchase_item_lot_id.as_str())
                else {
                    return Err(PurchasingWriteError::NotFoundWithCode {
                        error_code: "LOT_NOT_FOUND",
                        message: "The selected lot does not belong to this purchase line"
                            .to_string(),
                        details: Some(json!({
                            "purchaseItemLotId": alloc.purchase_item_lot_id,
                        })),
                    });
                };
                if purchase_lot.purchase_item_id != line.id {
                    return Err(PurchasingWriteError::NotFoundWithCode {
                        error_code: "LOT_NOT_FOUND",
                        message: "The selected lot does not belong to this purchase line"
                            .to_string(),
                        details: Some(json!({
                            "purchaseItemLotId": alloc.purchase_item_lot_id,
                        })),
                    });
                }
                let already_ret = returned_base_by_purchase_lot
                    .get(&purchase_lot.id)
                    .copied()
                    .unwrap_or(0.0);
                let remaining_base = purchase_lot.base_quantity - already_ret;
                if alloc.base_quantity - remaining_base > QUANTITY_EPSILON {
                    return Err(PurchasingWriteError::Conflict {
                        error_code: Some("LOT_ALLOCATION_PROVENANCE_EXCEEDED"),
                        message:
                            "The selected lot return exceeds the quantity received by this purchase"
                                .to_string(),
                        details: Some(json!({
                            "purchaseItemLotId": purchase_lot.id,
                            "remainingBaseQuantity": remaining_base,
                            "requestedBaseQuantity": alloc.base_quantity,
                        })),
                    });
                }
                allocated_base = round_quantity(allocated_base + alloc.base_quantity, 12);
                resolved_lot_allocs.push(ResolvedReturnLotAllocation {
                    purchase_item_lot_id: purchase_lot.id.clone(),
                    inventory_lot_id: purchase_lot.inventory_lot_id.clone(),
                    lot_number_snapshot: purchase_lot.lot_number_snapshot.clone(),
                    expires_at_snapshot: purchase_lot.expires_at_snapshot.clone(),
                    base_quantity: alloc.base_quantity,
                    unit_cost: purchase_lot.unit_cost,
                    total_cost_cents: purchase_lot.total_cost_cents,
                });
            }
            if (allocated_base - normalized_qty).abs() > QUANTITY_EPSILON {
                return Err(PurchasingWriteError::BadRequest {
                    error_code: Some("LOT_ALLOCATION_QUANTITY_MISMATCH"),
                    message: "Returned lot quantities must equal the purchase return line quantity"
                        .to_string(),
                    details: Some(json!({
                        "allocated": allocated_base,
                        "required": normalized_qty,
                    })),
                });
            }
            assert_catalog_stock_mutation_allowed(&line.catalog_type, -normalized_qty)?;
        } else {
            if !input_item.serial_ids.is_empty() {
                return Err(PurchasingWriteError::BadRequest {
                    error_code: None,
                    message: "Serial identities can only be returned for serialized products"
                        .to_string(),
                    details: None,
                });
            }
            if !input_item.lot_allocations.is_empty() {
                return Err(PurchasingWriteError::BadRequest {
                    error_code: Some("PRODUCT_LOT_TRACKING_REQUIRED"),
                    message: "Lot allocations can only be returned for lot-tracked products"
                        .to_string(),
                    details: None,
                });
            }
            assert_aggregate_stock_mutation_allowed(
                &line.catalog_type,
                line.tracks_stock,
                line.tracks_lots,
                line.tracks_serials,
                -normalized_qty,
            )?;
        }

        let cost_per_unit = round_money(line.cost_per_unit);
        let base_unit_cost = round_money(line.base_unit_cost);
        let total = round_money(input_item.quantity * cost_per_unit);
        let frozen_value = frozen_receipt_slice_cents(
            line.inventory_value_cents,
            line.cogs_value_cents,
            line.quantity,
            already_returned,
            input_item.quantity,
        )?;
        return_amount = round_money(return_amount + total);
        returned_qty_map.insert(
            line.id.clone(),
            round_quantity(already_returned + input_item.quantity, 12),
        );

        resolved_rows.push(ResolvedReturnRow {
            id: nanoid_21(),
            purchase_item_id: line.id.clone(),
            product_id: line.product_id.clone(),
            product_name: line.product_name.clone(),
            quantity: input_item.quantity,
            unit_id: line.unit_id.clone(),
            unit_equivalence: line.unit_equivalence,
            cost_per_unit,
            base_unit_cost,
            total,
            normalized_quantity: normalized_qty,
            frozen_value,
            tracks_lots: line.tracks_lots,
            tracks_serials: line.tracks_serials,
            serial_ids: input_item.serial_ids.clone(),
            lot_allocations: resolved_lot_allocs,
        });
    }

    let fully_returned_items = purchase_lines
        .iter()
        .filter(|l| {
            let ret = returned_qty_map.get(&l.id).copied().unwrap_or(0.0);
            (ret - l.quantity).abs() <= QUANTITY_EPSILON
        })
        .count();
    let next_status = if fully_returned_items == purchase_lines.len() {
        "returned"
    } else {
        "partial_returned"
    };

    ensure_inventory_balances_for_site_in_tx(&tx, args.tenant_id, &current.site_id)?;
    let mut tenant_stock_state: HashMap<String, f64> = HashMap::new();
    let mut site_balance_state: HashMap<String, f64> = HashMap::new();
    let mut mutated_lot_ids: Vec<String> = Vec::new();

    tx.execute(
        "INSERT INTO purchase_returns (
            id, tenant_id, purchase_id, return_amount, reason,
            created_by, sync_status, sync_version, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'pending', 1, ?7, ?7)",
        params![
            purchase_return_id,
            args.tenant_id,
            args.purchase_id,
            return_amount,
            args.reason,
            args.user_id,
            now,
        ],
    )?;

    let mut returned_values: HashMap<String, (i64, i64)> = HashMap::new();
    for item in &resolved_rows {
        let mut value_delta: (Option<i64>, Option<i64>) = (None, None);
        let previous_stock = match tenant_stock_state.get(&item.product_id) {
            Some(&v) => v,
            None => get_product_stock_total_in_tx(&tx, args.tenant_id, &item.product_id)?,
        };
        let current_site_balance = match site_balance_state.get(&item.product_id) {
            Some(&v) => v,
            None => {
                get_site_on_hand_in_tx(&tx, args.tenant_id, &current.site_id, &item.product_id)?
            }
        };

        if current_site_balance + QUANTITY_EPSILON < item.normalized_quantity {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot return purchase items because the purchase site only has {current_site_balance} units available"
                ),
                details: None,
            });
        }
        if previous_stock + QUANTITY_EPSILON < item.normalized_quantity {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot return purchase items because product \"{}\" only has {previous_stock} units in stock",
                    item.product_name
                ),
                details: None,
            });
        }

        let new_stock = round_quantity(previous_stock - item.normalized_quantity, 12);
        let new_site_balance = round_quantity(
            settle_debited_balance(current_site_balance, item.normalized_quantity),
            12,
        );
        tenant_stock_state.insert(item.product_id.clone(), new_stock);
        site_balance_state.insert(item.product_id.clone(), new_site_balance);

        tx.execute(
            "INSERT INTO purchase_return_items (
                id, purchase_return_id, purchase_item_id, product_id,
                quantity, unit_id, unit_equivalence, cost_per_unit,
                base_unit_cost, total
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                item.id,
                purchase_return_id,
                item.purchase_item_id,
                item.product_id,
                item.quantity,
                item.unit_id,
                item.unit_equivalence,
                item.cost_per_unit,
                item.base_unit_cost,
                item.total,
            ],
        )?;

        if item.tracks_serials {
            let returned_cents = return_purchased_product_serials_in_tx(
                &tx,
                args.tenant_id,
                &current.site_id,
                &item.purchase_item_id,
                &item.product_id,
                Some(&item.serial_ids),
                item.normalized_quantity,
                &now,
                args.device_id,
                args.operation_id,
                args.idempotency_key,
            )?;
            let neg =
                -i64::try_from(returned_cents).map_err(|_| PurchasingWriteError::Conflict {
                    error_code: Some("INVENTORY_VALUE_INVALID"),
                    message: "Returned serial value overflow".to_string(),
                    details: None,
                })?;
            value_delta = (Some(neg), Some(neg));
        }
        if item.tracks_lots {
            let (lot_ids, returned_cents) = return_purchase_item_lots_in_tx(
                &tx,
                args.tenant_id,
                &current.site_id,
                &item.id,
                &item.product_id,
                &item.lot_allocations,
                &now,
                &clock.business_date,
                args.user_id,
                args.device_id,
                args.operation_id,
                args.idempotency_key,
            )?;
            mutated_lot_ids.extend(lot_ids);
            let neg =
                -i64::try_from(returned_cents).map_err(|_| PurchasingWriteError::Conflict {
                    error_code: Some("INVENTORY_VALUE_INVALID"),
                    message: "Returned lot value overflow".to_string(),
                    details: None,
                })?;
            value_delta = (Some(neg), Some(neg));
        }

        let debit = round_quantity(current_site_balance - new_site_balance, 12);
        let frozen = if item.tracks_lots || item.tracks_serials {
            None
        } else {
            item.frozen_value
        };
        let explicit_val = match frozen {
            Some(f) => read_product_valuation(&tx, args.tenant_id, &item.product_id)?
                .map(|val| plan_receipt_reversal_cents(&val, debit, f)),
            None => None,
        };
        let applied = apply_inventory_balance_delta_full_in_tx(
            &tx,
            args.tenant_id,
            &current.site_id,
            &item.product_id,
            new_site_balance - current_site_balance,
            current_site_balance,
            explicit_val,
            item.tracks_lots,
            item.tracks_serials,
            &now,
        )?;
        if applied.inventory_value_delta_cents.is_some() && applied.cogs_value_delta_cents.is_some()
        {
            value_delta = (
                applied.inventory_value_delta_cents,
                applied.cogs_value_delta_cents,
            );
        }
        sync_catalog_cost_from_pools_in_tx(&tx, args.tenant_id, &item.product_id, &now)?;

        let (inv_cents, cogs_cents) = freeze_outbound_purchase_value(value_delta)?;
        returned_values.insert(item.id.clone(), (inv_cents, cogs_cents));

        tx.execute(
            "UPDATE purchase_return_items
             SET inventory_value_cents = ?1, cogs_value_cents = ?2
             WHERE id = ?3 AND purchase_return_id = ?4",
            params![inv_cents, cogs_cents, item.id, purchase_return_id],
        )?;

        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type,
                inventory_value_delta_cents, cogs_value_delta_cents,
                quantity, previous_stock, new_stock, reference, notes,
                created_by, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'return', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
            params![
                nanoid_21(),
                args.tenant_id,
                item.product_id,
                current.site_id,
                -inv_cents,
                -cogs_cents,
                -item.normalized_quantity,
                previous_stock,
                new_stock,
                purchase_return_id,
                format!("Returned purchase {}", current.purchase_number),
                args.user_id,
                now,
            ],
        )?;
    }

    let next_notes = build_returned_purchase_notes(current.notes.as_deref(), args.reason);
    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let changed = match current.sync_version {
        Some(sv) => tx.execute(
            "UPDATE purchases
             SET status = ?1, notes = ?2, updated_at = ?3, sync_status = 'pending', sync_version = ?4
             WHERE id = ?5 AND tenant_id = ?6 AND status = ?7 AND sync_version = ?8 AND updated_at = ?9",
            params![
                next_status,
                next_notes,
                now,
                next_sync_version,
                args.purchase_id,
                args.tenant_id,
                current.status,
                sv,
                current.updated_at,
            ],
        )?,
        None => tx.execute(
            "UPDATE purchases
             SET status = ?1, notes = ?2, updated_at = ?3, sync_status = 'pending', sync_version = ?4
             WHERE id = ?5 AND tenant_id = ?6 AND status = ?7 AND sync_version IS NULL AND updated_at = ?8",
            params![
                next_status,
                next_notes,
                now,
                next_sync_version,
                args.purchase_id,
                args.tenant_id,
                current.status,
                current.updated_at,
            ],
        )?,
    };
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "The purchase changed while its return was being recorded".to_string(),
            details: None,
        });
    }

    let before_val = json!({
        "status": current.status,
        "purchaseNumber": current.purchase_number,
        "total": current.total,
    });
    let after_val = json!({
        "status": next_status,
        "returnId": purchase_return_id,
        "returnAmount": return_amount,
    });
    let mut meta = Map::new();
    meta.insert("siteId".into(), json!(current.site_id));
    meta.insert("lineCount".into(), json!(resolved_rows.len()));
    if let Some(r) = args.reason.filter(|s| !s.is_empty()) {
        meta.insert("reason".into(), json!(r));
    }
    let meta_val = Value::Object(meta);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "purchase.return",
            resource_type: "purchase",
            resource_id: args.purchase_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    for item in &resolved_rows {
        let (inv_c, cogs_c) = returned_values[&item.id];
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "purchase_return_items",
                entity_id: &item.id,
                operation: "create",
                data: &json!({
                    "id": item.id,
                    "purchaseReturnId": purchase_return_id,
                    "purchaseItemId": item.purchase_item_id,
                    "productId": item.product_id,
                    "quantity": item.quantity,
                    "unitId": item.unit_id,
                    "total": item.total,
                    "lots": item.lot_allocations,
                    "inventoryValueCents": inv_c,
                    "cogsValueCents": cogs_c,
                }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
        )?;
    }
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "purchase_returns",
            entity_id: &purchase_return_id,
            operation: "create",
            data: &json!({
                "id": purchase_return_id,
                "purchaseId": args.purchase_id,
                "returnAmount": return_amount,
                "reason": args.reason,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "purchases",
            entity_id: args.purchase_id,
            operation: "update",
            data: &json!({
                "id": args.purchase_id,
                "status": next_status,
                "reason": args.reason,
                "returnId": purchase_return_id,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;

    let mut lot_evidence = Map::new();
    lot_evidence.insert("purchaseId".into(), json!(args.purchase_id));
    lot_evidence.insert("purchaseReturnId".into(), json!(purchase_return_id));
    lot_evidence.insert("source".into(), json!("supplier_return"));
    enqueue_inventory_lot_snapshots_in_tx(
        &tx,
        args.tenant_id,
        args.device_id,
        args.operation_id,
        args.idempotency_key,
        &mutated_lot_ids,
        &lot_evidence,
    )?;

    let result = get_purchase_record(&tx, args.tenant_id, args.purchase_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "purchases.returnPurchase",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

fn validate_returnable_purchase_status(status: &str) -> Result<(), PurchasingWriteError> {
    if status == "voided" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Voided purchases cannot be returned".to_string(),
            details: None,
        });
    }
    if status == "returned" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Purchase has already been fully returned".to_string(),
            details: None,
        });
    }
    if status != "completed" && status != "partial_returned" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Only completed purchases can be returned".to_string(),
            details: None,
        });
    }
    Ok(())
}

// ============================================================================
// purchases.void (admin only)
// ============================================================================

#[derive(Debug, Clone)]
pub struct VoidPurchaseArgs<'a> {
    pub tenant_id: &'a str,
    pub user_id: &'a str,
    pub device_id: &'a str,
    pub operation_id: &'a str,
    pub idempotency_key: &'a str,
    pub reservation_id: &'a str,
    pub request_hash: &'a str,
    pub identity: CommandIdentity<'a>,
    pub purchase_id: &'a str,
    pub reason: Option<&'a str>,
}

fn validate_voidable_purchase_status(status: &str) -> Result<(), PurchasingWriteError> {
    if status == "voided" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Purchase is already voided".to_string(),
            details: None,
        });
    }
    if status != "completed" {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Only completed purchases can be voided".to_string(),
            details: None,
        });
    }
    Ok(())
}

pub fn void_purchase_tx(
    conn: &mut Connection,
    args: &VoidPurchaseArgs<'_>,
    anchor_key: Option<&AuditAnchorKey>,
) -> Result<PurchaseDetailRecord, PurchasingWriteError> {
    let preflight_status: Option<String> = conn
        .query_row(
            "SELECT status FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.purchase_id, args.tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(st) = preflight_status else {
        return Err(PurchasingWriteError::NotFound(
            "Purchase not found".to_string(),
        ));
    };
    validate_voidable_purchase_status(&st)?;
    let clock = resolve_tenant_business_clock(conn, args.tenant_id, Utc::now())?;
    let now = clock.now_iso.clone();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    assert_tenant_business_clock_current(&tx, args.tenant_id, &clock, Utc::now())?;

    struct PurchaseVoidHead {
        purchase_number: String,
        order_id: Option<String>,
        site_id: String,
        status: String,
        total: f64,
        notes: Option<String>,
        sync_version: Option<i64>,
        updated_at: String,
    }
    let current = tx
        .query_row(
            "SELECT purchase_number, order_id, site_id, status, total, notes, sync_version, updated_at
             FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![args.purchase_id, args.tenant_id],
            |r| {
                Ok(PurchaseVoidHead {
                    purchase_number: r.get(0)?,
                    order_id: r.get(1)?,
                    site_id: r.get(2)?,
                    status: r.get(3)?,
                    total: r.get(4)?,
                    notes: r.get(5)?,
                    sync_version: r.get(6)?,
                    updated_at: r.get(7)?,
                })
            },
        )
        .optional()?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    validate_voidable_purchase_status(&current.status)?;

    if let Some(invoice_id) = find_linked_payable_invoice_id(&tx, args.tenant_id, args.purchase_id)?
    {
        return Err(PurchasingWriteError::BadRequest {
            error_code: Some("PURCHASE_VOID_PAYABLE_LINKED"),
            message: "Cannot void a purchase linked to a supplier payable invoice".to_string(),
            details: Some(json!({
                "purchaseId": args.purchase_id,
                "invoiceId": invoice_id,
            })),
        });
    }

    struct VoidLineRow {
        id: String,
        product_id: String,
        quantity: f64,
        unit_equivalence: f64,
        inventory_value_cents: Option<i64>,
        cogs_value_cents: Option<i64>,
    }
    let mut pi_stmt = tx.prepare(
        "SELECT id, product_id, quantity, unit_equivalence, inventory_value_cents, cogs_value_cents
         FROM purchase_items WHERE purchase_id = ?1",
    )?;
    let lines: Vec<VoidLineRow> = pi_stmt
        .query_map(params![args.purchase_id], |r| {
            Ok(VoidLineRow {
                id: r.get(0)?,
                product_id: r.get(1)?,
                quantity: r.get(2)?,
                unit_equivalence: r.get(3)?,
                inventory_value_cents: r.get(4)?,
                cogs_value_cents: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    drop(pi_stmt);

    if lines.is_empty() {
        return Err(PurchasingWriteError::BadRequest {
            error_code: None,
            message: "Cannot void a purchase without line items".to_string(),
            details: None,
        });
    }

    let lot_provenance_item_ids: HashSet<String> = {
        let ph = (0..lines.len())
            .map(|i| format!("?{}", i + 2))
            .collect::<Vec<_>>()
            .join(", ");
        let mut p: Vec<SqlValue> = vec![SqlValue::Text(args.tenant_id.to_string())];
        for l in &lines {
            p.push(SqlValue::Text(l.id.clone()));
        }
        let mut stmt = tx.prepare(&format!(
            "SELECT DISTINCT purchase_item_id FROM purchase_item_lots
             WHERE tenant_id = ?1 AND purchase_item_id IN ({ph})"
        ))?;
        stmt.query_map(params_from_iter(p.iter()), |r| r.get(0))?
            .collect::<Result<HashSet<_>, _>>()?
    };

    ensure_inventory_balances_for_site_in_tx(&tx, args.tenant_id, &current.site_id)?;
    let mut tenant_stock_state: HashMap<String, f64> = HashMap::new();
    let mut site_balance_state: HashMap<String, f64> = HashMap::new();
    let mut mutated_lot_ids: Vec<String> = Vec::new();

    for line in &lines {
        let mut value_delta: (Option<i64>, Option<i64>) = (None, None);
        let normalized_qty = line.quantity * line.unit_equivalence;
        if !normalized_qty.is_finite() || normalized_qty <= 0.0 {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: "The selected quantity must resolve to a positive stock quantity"
                    .to_string(),
                details: None,
            });
        }
        let prod: Option<(String, bool, bool, bool, String)> = tx
            .query_row(
                "SELECT name, tracks_stock, tracks_lots, tracks_serials, catalog_type
                 FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![line.product_id, args.tenant_id],
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get::<_, i64>(1)? != 0,
                        r.get::<_, i64>(2)? != 0,
                        r.get::<_, i64>(3)? != 0,
                        r.get(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((prod_name, tracks_stock, tracks_lots, tracks_serials, catalog_type)) = prod
        else {
            return Err(PurchasingWriteError::NotFound(format!(
                "Product {} was not found while voiding the purchase",
                line.product_id
            )));
        };

        assert_lot_tracking_matches_provenance(
            tracks_lots,
            lot_provenance_item_ids.contains(&line.id),
            &line.id,
        )?;
        if !tracks_serials && !tracks_lots {
            assert_aggregate_stock_mutation_allowed(
                &catalog_type,
                tracks_stock,
                tracks_lots,
                tracks_serials,
                -normalized_qty,
            )?;
        }

        let previous_stock = match tenant_stock_state.get(&line.product_id) {
            Some(&v) => v,
            None => get_product_stock_total_in_tx(&tx, args.tenant_id, &line.product_id)?,
        };
        let current_site_balance = match site_balance_state.get(&line.product_id) {
            Some(&v) => v,
            None => {
                get_site_on_hand_in_tx(&tx, args.tenant_id, &current.site_id, &line.product_id)?
            }
        };

        if current_site_balance + QUANTITY_EPSILON < normalized_qty {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot void purchase because the purchase site only has {current_site_balance} units in stock"
                ),
                details: None,
            });
        }
        if previous_stock + QUANTITY_EPSILON < normalized_qty {
            return Err(PurchasingWriteError::BadRequest {
                error_code: None,
                message: format!(
                    "Cannot void purchase because product \"{prod_name}\" only has {previous_stock} units in stock"
                ),
                details: None,
            });
        }

        let new_stock = round_quantity(previous_stock - normalized_qty, 12);
        let new_site_balance = round_quantity(
            settle_debited_balance(current_site_balance, normalized_qty),
            12,
        );
        tenant_stock_state.insert(line.product_id.clone(), new_stock);
        site_balance_state.insert(line.product_id.clone(), new_site_balance);

        if tracks_serials {
            let returned_cents = return_purchased_product_serials_in_tx(
                &tx,
                args.tenant_id,
                &current.site_id,
                &line.id,
                &line.product_id,
                None,
                normalized_qty,
                &now,
                args.device_id,
                args.operation_id,
                args.idempotency_key,
            )?;
            let neg =
                -i64::try_from(returned_cents).map_err(|_| PurchasingWriteError::Conflict {
                    error_code: Some("INVENTORY_VALUE_INVALID"),
                    message: "Voided serial value overflow".to_string(),
                    details: None,
                })?;
            value_delta = (Some(neg), Some(neg));
        }
        if tracks_lots {
            let (lot_ids, voided_cents) = void_purchase_item_lots_in_tx(
                &tx,
                args.tenant_id,
                &current.site_id,
                &line.id,
                &line.product_id,
                normalized_qty,
                &now,
                &clock.business_date,
                args.user_id,
                args.device_id,
                args.operation_id,
                args.idempotency_key,
            )?;
            mutated_lot_ids.extend(lot_ids);
            let neg = -i64::try_from(voided_cents).map_err(|_| PurchasingWriteError::Conflict {
                error_code: Some("INVENTORY_VALUE_INVALID"),
                message: "Voided lot value overflow".to_string(),
                details: None,
            })?;
            value_delta = (Some(neg), Some(neg));
        }

        let debit = round_quantity(current_site_balance - new_site_balance, 12);
        let frozen = if tracks_lots || tracks_serials {
            None
        } else {
            frozen_receipt_slice_cents(
                line.inventory_value_cents,
                line.cogs_value_cents,
                normalized_qty,
                0.0,
                normalized_qty,
            )?
        };
        let explicit_val = match frozen {
            Some(f) => read_product_valuation(&tx, args.tenant_id, &line.product_id)?
                .map(|val| plan_receipt_reversal_cents(&val, debit, f)),
            None => None,
        };
        let applied = apply_inventory_balance_delta_full_in_tx(
            &tx,
            args.tenant_id,
            &current.site_id,
            &line.product_id,
            new_site_balance - current_site_balance,
            current_site_balance,
            explicit_val,
            tracks_lots,
            tracks_serials,
            &now,
        )?;
        if applied.inventory_value_delta_cents.is_some() && applied.cogs_value_delta_cents.is_some()
        {
            value_delta = (
                applied.inventory_value_delta_cents,
                applied.cogs_value_delta_cents,
            );
        }
        sync_catalog_cost_from_pools_in_tx(&tx, args.tenant_id, &line.product_id, &now)?;

        let (inv_cents, cogs_cents) = freeze_outbound_purchase_value(value_delta)?;
        tx.execute(
            "INSERT INTO inventory_movements (
                id, tenant_id, product_id, site_id, type,
                inventory_value_delta_cents, cogs_value_delta_cents,
                quantity, previous_stock, new_stock, reference, notes,
                created_by, sync_status, sync_version, created_at
             ) VALUES (?1, ?2, ?3, ?4, 'return', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'pending', 1, ?13)",
            params![
                nanoid_21(),
                args.tenant_id,
                line.product_id,
                current.site_id,
                -inv_cents,
                -cogs_cents,
                -normalized_qty,
                previous_stock,
                new_stock,
                args.purchase_id,
                format!("Voided purchase {}", current.purchase_number),
                args.user_id,
                now,
            ],
        )?;
    }

    let next_notes = build_voided_order_notes(current.notes.as_deref(), args.reason);
    let next_sync_version = current.sync_version.unwrap_or(0) + 1;
    let changed = match current.sync_version {
        Some(sv) => tx.execute(
            "UPDATE purchases
             SET status = 'voided', notes = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version = ?7 AND updated_at = ?8",
            params![
                next_notes,
                now,
                next_sync_version,
                args.purchase_id,
                args.tenant_id,
                current.status,
                sv,
                current.updated_at,
            ],
        )?,
        None => tx.execute(
            "UPDATE purchases
             SET status = 'voided', notes = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND status = ?6 AND sync_version IS NULL AND updated_at = ?7",
            params![
                next_notes,
                now,
                next_sync_version,
                args.purchase_id,
                args.tenant_id,
                current.status,
                current.updated_at,
            ],
        )?,
    };
    if changed != 1 {
        return Err(PurchasingWriteError::Conflict {
            error_code: None,
            message: "The purchase changed while it was being voided".to_string(),
            details: None,
        });
    }

    // Recompute linked purchase-order receipt status so voided receipts can be re-received.
    let mut reverted_order_status: Option<&'static str> = None;
    if let Some(ref linked_order_id) = current.order_id {
        let linked: Option<(String, Option<i64>)> = tx
            .query_row(
                "SELECT status, sync_version FROM orders WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![linked_order_id, args.tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((ord_status, ord_sv)) = linked
            && matches!(ord_status.as_str(), "received" | "partial_received")
        {
            let mut ol_stmt =
                tx.prepare("SELECT id, quantity FROM order_items WHERE order_id = ?1")?;
            let ord_lines: Vec<(String, f64)> = ol_stmt
                .query_map(params![linked_order_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<Result<Vec<_>, _>>()?;
            drop(ol_stmt);

            let mut rem_stmt = tx.prepare(
                "SELECT pi.source_order_item_id, coalesce(sum(pi.quantity), 0)
                 FROM purchase_items pi
                 INNER JOIN purchases p ON pi.purchase_id = p.id
                 WHERE p.tenant_id = ?1
                   AND p.order_id = ?2
                   AND p.status IN ('completed', 'partial_returned', 'returned')
                 GROUP BY pi.source_order_item_id",
            )?;
            let mut received_by_line: HashMap<String, f64> = HashMap::new();
            for row in rem_stmt.query_map(params![args.tenant_id, linked_order_id], |r| {
                Ok((r.get::<_, Option<String>>(0)?, r.get::<_, f64>(1)?))
            })? {
                let (soid_opt, qty) = row?;
                if let Some(soid) = soid_opt {
                    received_by_line.insert(soid, round_quantity(qty, 12));
                }
            }
            drop(rem_stmt);

            let mut has_any_received = false;
            let mut fully_received_count = 0usize;
            for (line_id, line_qty) in &ord_lines {
                let rec = received_by_line.get(line_id).copied().unwrap_or(0.0);
                if rec > QUANTITY_EPSILON {
                    has_any_received = true;
                }
                if rec + QUANTITY_EPSILON >= *line_qty {
                    fully_received_count += 1;
                }
            }
            let next_order_status = if !has_any_received {
                "submitted"
            } else if !ord_lines.is_empty() && fully_received_count == ord_lines.len() {
                "received"
            } else {
                "partial_received"
            };
            if next_order_status != ord_status {
                tx.execute(
                    "UPDATE orders
                     SET status = ?1, updated_at = ?2, sync_status = 'pending', sync_version = ?3
                     WHERE id = ?4 AND tenant_id = ?5",
                    params![
                        next_order_status,
                        now,
                        ord_sv.unwrap_or(0) + 1,
                        linked_order_id,
                        args.tenant_id,
                    ],
                )?;
                reverted_order_status = Some(next_order_status);
            }
        }
    }

    let before_val = json!({
        "status": current.status,
        "total": current.total,
        "purchaseNumber": current.purchase_number,
    });
    let after_val = json!({ "status": "voided" });
    let mut meta = Map::new();
    if let Some(r) = args.reason.filter(|s| !s.is_empty()) {
        meta.insert("reason".into(), json!(r));
    }
    meta.insert("siteId".into(), json!(current.site_id));
    let meta_val = Value::Object(meta);
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id: args.tenant_id,
            actor_id: args.user_id,
            action: "purchase.void",
            resource_type: "purchase",
            resource_id: args.purchase_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: Some(args.operation_id),
            created_at: None,
        },
    )?;

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id: args.tenant_id,
            entity_type: "purchases",
            entity_id: args.purchase_id,
            operation: "update",
            data: &json!({
                "id": args.purchase_id,
                "status": "voided",
                "reason": args.reason,
            }),
            device_id: Some(args.device_id),
            idempotency_key: Some(args.idempotency_key),
            operation_id: Some(args.operation_id),
        },
    )?;
    if let (Some(linked_order_id), Some(rev_status)) =
        (current.order_id.as_deref(), reverted_order_status)
    {
        enqueue_sync_in_tx(
            &tx,
            &EnqueueSyncArgs {
                tenant_id: args.tenant_id,
                entity_type: "orders",
                entity_id: linked_order_id,
                operation: "update",
                data: &json!({
                    "id": linked_order_id,
                    "status": rev_status,
                    "voidedPurchaseId": args.purchase_id,
                }),
                device_id: Some(args.device_id),
                idempotency_key: Some(args.idempotency_key),
                operation_id: Some(args.operation_id),
            },
        )?;
    }

    let mut lot_evidence = Map::new();
    lot_evidence.insert("purchaseId".into(), json!(args.purchase_id));
    lot_evidence.insert("source".into(), json!("purchase_void"));
    enqueue_inventory_lot_snapshots_in_tx(
        &tx,
        args.tenant_id,
        args.device_id,
        args.operation_id,
        args.idempotency_key,
        &mutated_lot_ids,
        &lot_evidence,
    )?;

    let result = get_purchase_record(&tx, args.tenant_id, args.purchase_id)?
        .ok_or_else(|| PurchasingWriteError::NotFound("Purchase not found".to_string()))?;
    let result_val = serde_json::to_value(&result).unwrap_or(Value::Null);
    let lookup = IdempotencyLookup {
        tenant_id: args.tenant_id,
        device_id: args.device_id,
        idempotency_key: args.idempotency_key,
        operation_kind: "purchases.void",
    };
    complete_command_in_tx(
        &tx,
        &lookup,
        &args.identity,
        args.reservation_id,
        args.request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_voided_order_notes_matching_ts_format() {
        assert_eq!(build_voided_order_notes(None, None), "Voided");
        assert_eq!(
            build_voided_order_notes(Some("Urgent"), None),
            "Urgent | Voided"
        );
        assert_eq!(
            build_voided_order_notes(None, Some("Cancelled by supplier")),
            "Voided: Cancelled by supplier"
        );
        assert_eq!(
            build_voided_order_notes(Some("Urgent"), Some("Duplicate")),
            "Urgent | Voided: Duplicate"
        );
    }

    #[test]
    fn builds_returned_purchase_notes_and_settles_debited_balance() {
        assert_eq!(build_returned_purchase_notes(None, None), None);
        assert_eq!(
            build_returned_purchase_notes(Some("Orig"), None).as_deref(),
            Some("Orig")
        );
        assert_eq!(
            build_returned_purchase_notes(Some("Orig"), Some("Damaged")).as_deref(),
            Some("Orig | Returned: Damaged")
        );
        assert_eq!(
            build_returned_purchase_notes(None, Some("Damaged")).as_deref(),
            Some("Returned: Damaged")
        );
        assert_eq!(settle_debited_balance(0.9999995, 1.0), 0.0);
        assert_eq!(settle_debited_balance(5.0, 2.0), 3.0);
    }
}
