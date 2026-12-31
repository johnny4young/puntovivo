//! Sales draft lifecycle, receipt reprint, discard preview, and today's
//! returnable sales tRPC handlers:
//! - `sales.returnableToday`
//! - `sales.getForReprint`
//! - `sales.carryOver`
//! - `sales.previewDiscard`
//! - `sales.resume`
//! - `sales.suspend` (retail fast path; restaurant table / KDS delegates to Fastify)

use pv_db::DbPool;
use pv_db::auth::SiteSelectionError;
use pv_db::idempotency::{TxIdempotencyGuard, update_operation_summary};
use pv_db::js_string_len;
use pv_db::kds::KdsError;
use pv_db::now_iso_utc;
use pv_db::restaurant_split::{SplitDraftArgs, split_draft_tx};
use pv_db::sales_draft_lifecycle::{
    CompleteDraftInput, CompleteDraftPaymentInput, DiscardDraftInput, DraftLifecycleError,
    complete_retail_draft_tx, discard_retail_draft_tx, is_complete_draft_fast_path_eligible,
    is_discard_draft_fast_path_eligible,
};
use pv_db::sales_drafts::{
    SalesDraftError, carry_draft_over_tx, change_sale_table_tx, is_suspend_fast_path_eligible,
    list_returnable_today, preview_draft_discard, reprint_sale_tx, resume_sale_tx,
    suspend_retail_sale_tx,
};
use pv_db::sales_read::{
    GetSaleRecordOutcome, get_sale_record, resolve_sale_result_ref,
    sale_record_needs_fastify_fallback,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::envelope::{
    ActiveCommand, CriticalCommandGate, JournalEffect, abort_critical_command_for_fallback,
    begin_critical_command, finish_critical_command_err, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn map_sales_draft_err(err: SalesDraftError) -> TrpcError {
    match err {
        SalesDraftError::TenantTimezoneInvalid => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Tenant business timezone is unsupported",
        )
        .with_error_code("TENANT_TIMEZONE_INVALID"),
        SalesDraftError::SaleNotFound => {
            TrpcError::new(TrpcCode::NotFound, "Sale not found").with_error_code("SALE_NOT_FOUND")
        }
        SalesDraftError::ReprintDraftForbidden => TrpcError::new(
            TrpcCode::BadRequest,
            "Draft sales have no receipt to reprint",
        )
        .with_error_code("SALE_REPRINT_DRAFT_FORBIDDEN"),
        SalesDraftError::ReprintActiveSessionRequired => TrpcError::new(
            TrpcCode::Forbidden,
            "Cashiers can only reprint sales from their active cash session",
        )
        .with_error_code("SALE_REPRINT_ACTIVE_SESSION_REQUIRED"),
        SalesDraftError::CarryOverInvalid { sale_id } => TrpcError::new(
            TrpcCode::BadRequest,
            "Only a parked draft sale can be left for tomorrow",
        )
        .with_error_code("SALE_CARRY_OVER_INVALID")
        .with_details(json!({ "saleId": sale_id })),
        SalesDraftError::DraftRequired {
            operation,
            actual_status,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message)
            .with_error_code("SALE_DRAFT_REQUIRED")
            .with_details(json!({
                "operation": operation,
                "actualStatus": actual_status,
            })),
        SalesDraftError::SuspendOwnershipRequired { operation, message } => {
            TrpcError::new(TrpcCode::Forbidden, message)
                .with_error_code("SALE_SUSPEND_OWNERSHIP_REQUIRED")
                .with_details(json!({ "operation": operation }))
        }
        SalesDraftError::SaleNotSuspended => TrpcError::new(
            TrpcCode::BadRequest,
            "Sale is not suspended or recoverable by this operator",
        )
        .with_error_code("SALE_NOT_SUSPENDED"),
        SalesDraftError::DraftSiteUnknown { message, details } => {
            TrpcError::new(TrpcCode::Conflict, message)
                .with_error_code("SALE_DRAFT_SITE_UNKNOWN")
                .with_details(details)
        }
        SalesDraftError::DraftSiteMismatch { sale_id, site_ids } => {
            TrpcError::new(TrpcCode::Conflict, "Draft site evidence is inconsistent")
                .with_error_code("SALE_DRAFT_SITE_MISMATCH")
                .with_details(json!({ "saleId": sale_id, "siteIds": site_ids }))
        }
        SalesDraftError::RestaurantServiceStateInvalid { message, details } => {
            let err = TrpcError::new(TrpcCode::Conflict, message)
                .with_error_code("RESTAURANT_SERVICE_STATE_INVALID");
            match details {
                Some(d) => err.with_details(d),
                None => err,
            }
        }
        SalesDraftError::CashSessionSiteRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before discarding a prepared draft",
        )
        .with_error_code("CASH_SESSION_SITE_REQUIRED"),
        SalesDraftError::DiscardSiteMismatch => TrpcError::new(
            TrpcCode::Conflict,
            "Switch to the site of the draft to discard it",
        )
        .with_error_code("SALE_DISCARD_SITE_MISMATCH"),
        SalesDraftError::KdsSnapshotInvalid { message } => {
            TrpcError::new(TrpcCode::Conflict, message).with_error_code("KDS_SNAPSHOT_INVALID")
        }
        SalesDraftError::ChangeTableInvalidStatus {
            actual_status,
            suspended,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "Only suspended draft sales can be moved between tables",
        )
        .with_error_code("SALE_CHANGE_TABLE_INVALID_STATUS")
        .with_details(json!({
            "operation": "changeTable",
            "actualStatus": actual_status,
            "suspended": suspended,
        })),
        SalesDraftError::ModuleNotActivated { module_id } => TrpcError::new(
            TrpcCode::Forbidden,
            format!("Module '{module_id}' is not activated for this tenant"),
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": module_id })),
        SalesDraftError::RestaurantTableNotFound { message, details } => {
            TrpcError::new(TrpcCode::NotFound, message)
                .with_error_code("RESTAURANT_TABLE_NOT_FOUND")
                .with_details(details)
        }
        SalesDraftError::RestaurantServiceTableRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "A normalized restaurant check cannot be detached from its physical table",
        )
        .with_error_code("RESTAURANT_SERVICE_TABLE_REQUIRED"),
        SalesDraftError::ReservationTableHeld => TrpcError::new(
            TrpcCode::Conflict,
            "Reservation is unavailable or has changed; refresh and review its state",
        )
        .with_error_code("RESERVATION_TABLE_HELD"),
        SalesDraftError::RestaurantServiceCapacityExceeded {
            guest_count,
            seat_count,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "The current party does not fit at the target table",
        )
        .with_error_code("RESTAURANT_SERVICE_CAPACITY_EXCEEDED")
        .with_details(json!({
            "guestCount": guest_count,
            "seatCount": seat_count,
        })),
        SalesDraftError::RestaurantServicePartyReassignmentRequired { details } => TrpcError::new(
            TrpcCode::Conflict,
            "A shared restaurant party cannot be split or merged implicitly between tables",
        )
        .with_error_code("RESTAURANT_SERVICE_PARTY_REASSIGNMENT_REQUIRED")
        .with_details(details),
        SalesDraftError::RestaurantServiceLimitReached { message, details } => {
            TrpcError::new(TrpcCode::Conflict, message)
                .with_error_code("RESTAURANT_SERVICE_LIMIT_REACHED")
                .with_details(details)
        }
        SalesDraftError::Kds(kds_err) => match kds_err {
            KdsError::BadRequest {
                error_code,
                message,
            } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
            KdsError::Forbidden {
                error_code,
                message,
                details,
            } => {
                let err = TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code);
                match details {
                    Some(d) => err.with_details(d),
                    None => err,
                }
            }
            KdsError::NotFound {
                error_code,
                message,
            } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
            KdsError::Conflict {
                error_code,
                message,
            } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
            KdsError::Db(e) => TrpcError::from(e),
        },
        SalesDraftError::FallbackRequired => {
            TrpcError::new(TrpcCode::InternalServerError, "Fastify fallback required")
        }
        SalesDraftError::Db(e) => TrpcError::from(e),
    }
}

fn replay_sale_command(db: &DbPool, tenant_id: &str, cached: Value) -> ProcedureOutcome {
    match db.with_conn(|conn| resolve_sale_result_ref(conn, tenant_id, cached)) {
        Ok(Some(resolved)) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(resolved))),
        Ok(None) => ProcedureOutcome::FallbackToFastify,
        Err(err) => ProcedureOutcome::Handled(Err(TrpcError::from(err))),
    }
}

/// Settles a failed sale command, answering from its stored result if it had committed.
pub(super) fn settle_failed_sale_command(
    db: &DbPool,
    tenant_id: &str,
    operation_kind: &str,
    cmd: &ActiveCommand,
    err: TrpcError,
) -> ProcedureOutcome {
    match finish_critical_command_err(db, tenant_id, operation_kind, cmd, &err) {
        Some(committed) => replay_sale_command(db, tenant_id, committed),
        None => ProcedureOutcome::Handled(Err(err)),
    }
}

fn hydrate_sale_response(db: &DbPool, tenant_id: &str, sale_id: &str) -> Result<Value, TrpcError> {
    let outcome = db.with_conn(|conn| get_sale_record(conn, tenant_id, sale_id))?;
    match outcome {
        GetSaleRecordOutcome::Found(record) => serde_json::to_value(record)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string())),
        GetSaleRecordOutcome::NotFound => {
            Err(TrpcError::new(TrpcCode::NotFound, "Sale not found")
                .with_error_code("SALE_NOT_FOUND"))
        }
        GetSaleRecordOutcome::FallbackToFastify => Err(TrpcError::new(
            TrpcCode::InternalServerError,
            "Unexpected Fastify fallback after native sale mutation",
        )),
    }
}

// ============================================================================
// sales.returnableToday
// ============================================================================

pub async fn returnable_today(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.returnableToday", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }
    let Some(site_id) = ctx.site_id.clone() else {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!([]))));
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_conn(|conn| list_returnable_today(conn, &tenant_id, &site_id))
            .map_err(map_sales_draft_err)?;
        let val = serde_json::to_value(rows)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// sales.getForReprint
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawGetForReprintInput {
    sale_id: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    reason_detail: Option<String>,
}

pub async fn get_for_reprint(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.getForReprint", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    };
    if let Some(obj) = raw_for_hash.as_object() {
        for field in ["reason", "reasonDetail"] {
            if obj.get(field) == Some(&Value::Null) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("{field} must be a string"),
                )
                .with_zod_field_error(field, "Expected string, received null")));
            }
        }
    }
    let parsed: RawGetForReprintInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid sales.getForReprint input: {err}"),
            )));
        }
    };
    if parsed.sale_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    }
    if let Some(ref r) = parsed.reason
        && !matches!(
            r.as_str(),
            "paper_out" | "customer_request" | "prior_print_error" | "other"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid reprint reason",
        )
        .with_zod_field_error("reason", "Invalid reprint reason")));
    }
    let reason_detail = match parsed.reason_detail {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if js_string_len(&trimmed) > 240 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "reasonDetail must be at most 240 characters",
                )
                .with_zod_field_error(
                    "reasonDetail",
                    "reasonDetail must be at most 240 characters",
                )));
            }
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
        None => None,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let needs_fallback = db.with_conn(|conn| {
            sale_record_needs_fastify_fallback(conn, &tenant_id, &parsed.sale_id)
        });
        match needs_fallback {
            Ok(true) => return ProcedureOutcome::FallbackToFastify,
            Err(err) => return ProcedureOutcome::Handled(Err(TrpcError::from(err))),
            Ok(false) => {}
        }

        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "sales.getForReprint",
            &raw_for_hash,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return replay_sale_command(&db, &tenant_id, cached);
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "sales.getForReprint",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let tx_res = db.with_conn(|conn| {
            reprint_sale_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &parsed.sale_id,
                parsed.reason.as_deref(),
                reason_detail.as_deref(),
                &idem_guard,
            )
        });
        if let Err(err) = tx_res {
            let trpc_err = map_sales_draft_err(err);
            finish_critical_command_err(&db, &tenant_id, "sales.getForReprint", &cmd, &trpc_err);
            return ProcedureOutcome::Handled(Err(trpc_err));
        }

        match hydrate_sale_response(&db, &tenant_id, &parsed.sale_id) {
            Ok(val) => {
                finish_critical_command_ok(&db, &tenant_id, "sales.getForReprint", &cmd, &val, &[]);
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(err) => {
                settle_failed_sale_command(&db, &tenant_id, "sales.getForReprint", &cmd, err)
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// sales.carryOver
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawSaleIdStrictInput {
    sale_id: String,
}

pub async fn carry_over(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.carryOver", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    };
    let parsed: RawSaleIdStrictInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid sales.carryOver input: {err}"),
            )));
        }
    };
    if parsed.sale_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "sales.carryOver",
            &raw_for_hash,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "sales.carryOver",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let tx_res = db.with_conn(|conn| {
            carry_draft_over_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &parsed.sale_id,
                &cmd.envelope.operation_id,
                &idem_guard,
            )
        });
        match tx_res {
            Ok(out) => {
                let val = match serde_json::to_value(out) {
                    Ok(v) => v,
                    Err(e) => {
                        return ProcedureOutcome::Handled(Err(TrpcError::new(
                            TrpcCode::InternalServerError,
                            e.to_string(),
                        )));
                    }
                };
                finish_critical_command_ok(&db, &tenant_id, "sales.carryOver", &cmd, &val, &[]);
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(err) => {
                let trpc_err = map_sales_draft_err(err);
                finish_critical_command_err(&db, &tenant_id, "sales.carryOver", &cmd, &trpc_err);
                ProcedureOutcome::Handled(Err(trpc_err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// sales.previewDiscard
// ============================================================================

pub async fn preview_discard(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.previewDiscard", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let Some(raw) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    };
    let parsed: RawSaleIdStrictInput = match serde_json::from_value(raw) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid sales.previewDiscard input: {err}"),
            )));
        }
    };
    if parsed.sale_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    }

    let db = state.db.clone();
    let site_id = ctx.site_id.clone();
    let device_id = ctx.request_device_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let preview = db
            .with_conn(|conn| {
                preview_draft_discard(
                    conn,
                    &tenant_id,
                    site_id.as_deref(),
                    &user.id,
                    &user.role,
                    device_id.as_deref(),
                    &parsed.sale_id,
                )
            })
            .map_err(map_sales_draft_err)?;
        let val = serde_json::to_value(preview)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(val))
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// sales.resume
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawResumeSaleInput {
    sale_id: String,
}

pub async fn resume(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.resume", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    };
    let parsed: RawResumeSaleInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid sales.resume input: {err}"),
            )));
        }
    };
    if parsed.sale_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let needs_fallback = db.with_conn(|conn| {
            sale_record_needs_fastify_fallback(conn, &tenant_id, &parsed.sale_id)
        });
        match needs_fallback {
            Ok(true) => return ProcedureOutcome::FallbackToFastify,
            Err(err) => return ProcedureOutcome::Handled(Err(TrpcError::from(err))),
            Ok(false) => {}
        }

        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "sales.resume",
            &raw_for_hash,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return replay_sale_command(&db, &tenant_id, cached);
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "sales.resume",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let tx_res = db.with_conn(|conn| {
            resume_sale_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                ctx_clone.site_id.as_deref(),
                &user.id,
                &user.role,
                &parsed.sale_id,
                &cmd.envelope.operation_id,
                &idem_guard,
            )
        });
        if let Err(err) = tx_res {
            let trpc_err = map_sales_draft_err(err);
            finish_critical_command_err(&db, &tenant_id, "sales.resume", &cmd, &trpc_err);
            return ProcedureOutcome::Handled(Err(trpc_err));
        }

        match hydrate_sale_response(&db, &tenant_id, &parsed.sale_id) {
            Ok(val) => {
                finish_critical_command_ok(&db, &tenant_id, "sales.resume", &cmd, &val, &[]);
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(err) => settle_failed_sale_command(&db, &tenant_id, "sales.resume", &cmd, err),
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// sales.suspend
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawSuspendSaleInput {
    sale_id: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    table_id: Option<String>,
}

pub async fn suspend(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.suspend", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    };
    if let Some(obj) = raw_for_hash.as_object() {
        for field in ["label", "tableId"] {
            if obj.get(field) == Some(&Value::Null) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("{field} must be a string"),
                )
                .with_zod_field_error(field, "Expected string, received null")));
            }
        }
    }
    let parsed: RawSuspendSaleInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid sales.suspend input: {err}"),
            )));
        }
    };
    if parsed.sale_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    }
    if parsed.table_id.as_deref().is_some_and(str::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "tableId must not be empty",
        )
        .with_zod_field_error("tableId", "tableId must not be empty")));
    }
    let label = match parsed.label {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if js_string_len(&trimmed) > 80 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "label must be at most 80 characters",
                )
                .with_zod_field_error("label", "label must be at most 80 characters")));
            }
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
        None => None,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let eligible = db.with_conn(|conn| {
            is_suspend_fast_path_eligible(
                conn,
                &tenant_id,
                &parsed.sale_id,
                parsed.table_id.as_deref(),
            )
        });
        match eligible {
            Ok(false) => return ProcedureOutcome::FallbackToFastify,
            Err(err) => return ProcedureOutcome::Handled(Err(TrpcError::from(err))),
            Ok(true) => {}
        }

        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "sales.suspend",
            &raw_for_hash,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return replay_sale_command(&db, &tenant_id, cached);
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "sales.suspend",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let tx_res = db.with_conn(|conn| {
            suspend_retail_sale_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                ctx_clone.site_id.as_deref(),
                &user.id,
                &user.role,
                &parsed.sale_id,
                label.as_deref(),
                &cmd.envelope.operation_id,
                &idem_guard,
            )
        });
        if let Err(err) = tx_res {
            if matches!(err, SalesDraftError::FallbackRequired) {
                abort_critical_command_for_fallback(&db, &tenant_id, "sales.suspend", &cmd);
                return ProcedureOutcome::FallbackToFastify;
            }
            let trpc_err = map_sales_draft_err(err);
            finish_critical_command_err(&db, &tenant_id, "sales.suspend", &cmd, &trpc_err);
            return ProcedureOutcome::Handled(Err(trpc_err));
        }

        match hydrate_sale_response(&db, &tenant_id, &parsed.sale_id) {
            Ok(val) => {
                finish_critical_command_ok(&db, &tenant_id, "sales.suspend", &cmd, &val, &[]);
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(err) => settle_failed_sale_command(&db, &tenant_id, "sales.suspend", &cmd, err),
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// sales.discardDraft & sales.completeDraft
// ============================================================================

fn map_draft_lifecycle_err(err: DraftLifecycleError) -> TrpcError {
    match err {
        DraftLifecycleError::Draft(inner) => map_sales_draft_err(inner),
        DraftLifecycleError::ReversalProductMissing { product_id } => TrpcError::new(
            TrpcCode::NotFound,
            format!("Product {product_id} was not found while discarding the sale"),
        )
        .with_error_code("SALE_REVERSAL_PRODUCT_MISSING")
        .with_details(json!({ "productId": product_id, "operation": "discard" })),
        DraftLifecycleError::VariantParentNotSellable => TrpcError::new(
            TrpcCode::BadRequest,
            "A variant matrix parent cannot hold stock",
        )
        .with_error_code("PRODUCT_VARIANT_PARENT_NOT_SELLABLE"),
        DraftLifecycleError::InventoryValueChanged => TrpcError::new(
            TrpcCode::Conflict,
            "Inventory valuation changed concurrently; retry the discard",
        )
        .with_error_code("INVENTORY_VALUE_CHANGED"),
        DraftLifecycleError::DraftConflict {
            operation,
            actual_status,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message)
            .with_error_code("SALE_DRAFT_REQUIRED")
            .with_details(json!({
                "operation": operation,
                "actualStatus": actual_status,
            })),
        DraftLifecycleError::CompleteDraftSuspended { sale_id } => TrpcError::new(
            TrpcCode::BadRequest,
            "Resume the draft with sales.resume before completing it",
        )
        .with_error_code("SALE_COMPLETE_DRAFT_SUSPENDED")
        .with_details(json!({ "saleId": sale_id })),
        DraftLifecycleError::CompleteOwnershipRequired { claimed } => TrpcError::new(
            TrpcCode::Forbidden,
            "Resume and claim this draft before completing it",
        )
        .with_error_code("SALE_SUSPEND_OWNERSHIP_REQUIRED")
        .with_details(json!({ "operation": "complete", "claimed": claimed })),
        DraftLifecycleError::CashSessionRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "An open cash session is required for this sale",
        )
        .with_error_code("CASH_SESSION_REQUIRED"),
        DraftLifecycleError::DraftSiteMismatch {
            expected_site_id,
            actual_site_id,
        } => TrpcError::new(
            TrpcCode::Conflict,
            "Complete the draft at the site where its inventory was reserved",
        )
        .with_error_code("SALE_DRAFT_SITE_MISMATCH")
        .with_details(json!({
            "expectedSiteId": expected_site_id,
            "actualSiteId": actual_site_id,
        })),
        DraftLifecycleError::SaleWithoutItems => TrpcError::new(
            TrpcCode::BadRequest,
            "Cannot complete a draft without line items",
        )
        .with_error_code("SALE_WITHOUT_ITEMS"),
        DraftLifecycleError::ProductInvalid {
            product_id,
            product_name,
        } => TrpcError::new(
            TrpcCode::BadRequest,
            "A draft product no longer belongs to the current tenant",
        )
        .with_error_code("SALE_PRODUCT_INVALID")
        .with_details(json!({ "productId": product_id, "productName": product_name })),
        DraftLifecycleError::CustomerInvalid => TrpcError::new(
            TrpcCode::BadRequest,
            "Customer does not exist or is inactive",
        )
        .with_error_code("SALE_CUSTOMER_INVALID"),
        DraftLifecycleError::PriceTierMismatch {
            expected_price_tier,
            received_price_tier,
        } => TrpcError::new(
            TrpcCode::Conflict,
            "The selected price tier no longer matches the persisted draft",
        )
        .with_error_code("SALE_PRICE_TIER_MISMATCH")
        .with_details(json!({
            "expectedPriceTier": expected_price_tier,
            "receivedPriceTier": received_price_tier,
        })),
        DraftLifecycleError::TenderNotPayableUnit { currency_code } => TrpcError::new(
            TrpcCode::BadRequest,
            "Payment amounts must use the currency payable unit",
        )
        .with_error_code("SALE_TENDER_NOT_PAYABLE_UNIT")
        .with_details(json!({ "currencyCode": currency_code })),
        DraftLifecycleError::PaymentsSumMismatch { sum, total } => TrpcError::new(
            TrpcCode::BadRequest,
            format!("Payments sum ({sum}) does not match sale total ({total})"),
        )
        .with_error_code("SALE_PAYMENTS_SUM_MISMATCH")
        .with_details(json!({ "sum": sum, "total": total })),
        DraftLifecycleError::AmountReceivedBelowTotal => TrpcError::new(
            TrpcCode::BadRequest,
            "Amount received cannot be less than the sale total for a paid sale",
        )
        .with_error_code("SALE_AMOUNT_RECEIVED_BELOW_TOTAL"),
        DraftLifecycleError::SiteRequired => TrpcError::new(
            TrpcCode::BadRequest,
            "An explicit active x-site-id header is required for multi-site tenants",
        )
        .with_error_code("SITE_HEADER_REQUIRED"),
        DraftLifecycleError::FallbackRequired => {
            TrpcError::new(TrpcCode::InternalServerError, "Fastify fallback required")
        }
        DraftLifecycleError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawDiscardDraftInput {
    sale_id: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    approval_request_id: Option<String>,
}

pub async fn discard_draft(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.discardDraft", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    };
    if let Some(obj) = raw_for_hash.as_object() {
        for field in ["reason", "approvalRequestId"] {
            if obj.get(field) == Some(&Value::Null) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("{field} must be a string"),
                )
                .with_zod_field_error(field, "Expected string, received null")));
            }
        }
    }
    let parsed: RawDiscardDraftInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid sales.discardDraft input: {err}"),
            )));
        }
    };
    if parsed.sale_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    }
    let reason = match parsed.reason {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if js_string_len(&trimmed) > 500 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "reason must be at most 500 characters",
                )
                .with_zod_field_error("reason", "reason must be at most 500 characters")));
            }
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed)
            }
        }
        None => None,
    };
    let approval_request_id = match parsed.approval_request_id {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            let len = js_string_len(&trimmed);
            if !(1..=128).contains(&len) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "approvalRequestId must be between 1 and 128 characters",
                )
                .with_zod_field_error(
                    "approvalRequestId",
                    "approvalRequestId must be between 1 and 128 characters",
                )));
            }
            Some(trimmed)
        }
        None => None,
    };

    let input = DiscardDraftInput {
        sale_id: parsed.sale_id,
        reason,
        approval_request_id,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let eligible =
            db.with_conn(|conn| is_discard_draft_fast_path_eligible(conn, &tenant_id, &input));
        match eligible {
            Ok(false) => return ProcedureOutcome::FallbackToFastify,
            Err(err) => return ProcedureOutcome::Handled(Err(TrpcError::from(err))),
            Ok(true) => {}
        }

        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "sales.discardDraft",
            &raw_for_hash,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(cached)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "sales.discardDraft",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let tx_res = db.with_conn(|conn| {
            discard_retail_draft_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &cmd.envelope.operation_id,
                &idem_guard,
                &input,
            )
        });
        match tx_res {
            Ok(outcome) => {
                let response_val = json!({
                    "id": outcome.id,
                    "status": "cancelled",
                });
                let mut effects = Vec::new();
                effects.push(JournalEffect {
                    kind: "sale_row",
                    resource_type: "sales",
                    resource_id: outcome.id.clone(),
                    effect_data: Some(json!({
                        "saleNumber": outcome.sale_number,
                        "status": "cancelled",
                        "discarded": true,
                    })),
                });
                for mv_id in &outcome.inventory_movement_ids {
                    effects.push(JournalEffect {
                        kind: "inventory_movement",
                        resource_type: "inventory_movements",
                        resource_id: mv_id.clone(),
                        effect_data: None,
                    });
                }
                if let Some(ref aid) = outcome.audit_log_id {
                    effects.push(JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: aid.clone(),
                        effect_data: Some(json!({ "action": "sale.discard" })),
                    });
                }
                effects.push(JournalEffect {
                    kind: "outbox_enqueue:sync",
                    resource_type: "sync_outbox",
                    resource_id: outcome.sync_outbox_id.clone(),
                    effect_data: None,
                });
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "sales.discardDraft",
                    &cmd,
                    &response_val,
                    &effects,
                );
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(response_val)))
            }
            Err(DraftLifecycleError::FallbackRequired) => {
                abort_critical_command_for_fallback(&db, &tenant_id, "sales.discardDraft", &cmd);
                ProcedureOutcome::FallbackToFastify
            }
            Err(err) => {
                let trpc_err = map_draft_lifecycle_err(err);
                finish_critical_command_err(&db, &tenant_id, "sales.discardDraft", &cmd, &trpc_err);
                ProcedureOutcome::Handled(Err(trpc_err))
            }
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCompleteDraftPayment {
    method: String,
    amount: f64,
    #[serde(default)]
    reference: Option<String>,
    #[serde(default)]
    loyalty_points: Option<i64>,
    #[serde(default)]
    transfer_destination_id: Option<String>,
    #[serde(default)]
    presentation_id: Option<String>,
}

fn default_payment_method() -> String {
    "cash".to_string()
}

fn default_payment_status() -> String {
    "pending".to_string()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCompleteDraftInput {
    sale_id: String,
    #[serde(default)]
    price_tier: Option<i64>,
    #[serde(rename = "customerId", default)]
    _customer_id: Option<Value>,
    #[serde(default = "default_payment_method")]
    payment_method: String,
    #[serde(default = "default_payment_status")]
    payment_status: String,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    amount_received: Option<f64>,
    #[serde(default)]
    tip_amount: f64,
    #[serde(default)]
    tip_method: Option<String>,
    #[serde(default)]
    service_charge_amount: f64,
    #[serde(default)]
    service_charge_rate: Option<f64>,
    #[serde(default)]
    payments: Option<Vec<RawCompleteDraftPayment>>,
    #[serde(default)]
    credit_override: Option<bool>,
    #[serde(default)]
    approval_requests: Option<Vec<Value>>,
    #[serde(default)]
    checkout_started_at: Option<String>,
    #[serde(default)]
    promotion_fingerprint: Option<String>,
    #[serde(default)]
    pharmacy_evidence_ids: Option<Vec<String>>,
    #[serde(default)]
    electronic_invoice: Option<Value>,
}

struct DraftCompleteBroadcast {
    sale_id: String,
    sale_number: String,
    total: f64,
    site_id: String,
}

pub(crate) fn require_site_for_complete_draft(ctx: &RequestContext) -> Result<String, TrpcError> {
    if ctx.site_selection_error == Some(SiteSelectionError::DevicePairedSiteMismatch) {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "This terminal is paired to a different site and cannot operate on the requested site",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
    }
    if ctx.site_selection_error == Some(SiteSelectionError::SiteInvalid) {
        return Err(TrpcError::new(
            if ctx.paired_site_id.is_some() {
                TrpcCode::Forbidden
            } else {
                TrpcCode::BadRequest
            },
            if ctx.paired_site_id.is_some() {
                "The site paired to this terminal is inactive or unavailable"
            } else {
                "The requested x-site-id does not match an active site for this tenant"
            },
        )
        .with_error_code("SITE_INVALID"));
    }
    if ctx.site_selection_error == Some(SiteSelectionError::SiteHeaderRequired) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "An explicit active x-site-id header is required for multi-site tenants",
        )
        .with_error_code("SITE_HEADER_REQUIRED"));
    }
    ctx.site_id.clone().ok_or_else(|| {
        TrpcError::new(
            TrpcCode::BadRequest,
            "An explicit active x-site-id header is required for multi-site tenants",
        )
        .with_error_code("SITE_HEADER_REQUIRED")
    })
}

pub async fn complete_draft(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.completeDraft", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        )));
    }

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::FallbackToFastify;
    };
    let Some(raw_obj) = raw_for_hash.as_object() else {
        return ProcedureOutcome::FallbackToFastify;
    };
    let parsed: RawCompleteDraftInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(_) => return ProcedureOutcome::FallbackToFastify,
    };
    if parsed.sale_id.is_empty() {
        return ProcedureOutcome::FallbackToFastify;
    }
    if let Some(t) = parsed.price_tier
        && !(1..=3).contains(&t)
    {
        return ProcedureOutcome::FallbackToFastify;
    }
    if !matches!(
        parsed.payment_status.as_str(),
        "pending" | "paid" | "partial"
    ) {
        return ProcedureOutcome::FallbackToFastify;
    }
    if !parsed.tip_amount.is_finite()
        || parsed.tip_amount < 0.0
        || !parsed.service_charge_amount.is_finite()
        || parsed.service_charge_amount < 0.0
    {
        return ProcedureOutcome::FallbackToFastify;
    }
    if let Some(ar) = parsed.amount_received
        && (!ar.is_finite() || ar < 0.0)
    {
        return ProcedureOutcome::FallbackToFastify;
    }
    let customer_id: Option<Option<String>> = match raw_obj.get("customerId") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) if !s.is_empty() => Some(Some(s.clone())),
        _ => return ProcedureOutcome::FallbackToFastify,
    };
    let payments = match parsed.payments {
        Some(list) => {
            if list.len() > 20 {
                return ProcedureOutcome::FallbackToFastify;
            }
            let mut out = Vec::with_capacity(list.len());
            for p in list {
                if !p.amount.is_finite() || p.amount <= 0.0 {
                    return ProcedureOutcome::FallbackToFastify;
                }
                let reference = match p.reference {
                    Some(r) => {
                        let trimmed = r.trim().to_string();
                        if js_string_len(&trimmed) > 120 {
                            return ProcedureOutcome::FallbackToFastify;
                        }
                        Some(trimmed)
                    }
                    None => None,
                };
                out.push(CompleteDraftPaymentInput {
                    method: p.method,
                    amount: p.amount,
                    reference,
                    loyalty_points: p.loyalty_points,
                    transfer_destination_id: p.transfer_destination_id,
                    presentation_id: p.presentation_id,
                });
            }
            Some(out)
        }
        None => None,
    };
    if let Some(ref ts) = parsed.checkout_started_at
        && chrono::DateTime::parse_from_rfc3339(ts).is_err()
    {
        return ProcedureOutcome::FallbackToFastify;
    }

    let input = CompleteDraftInput {
        sale_id: parsed.sale_id,
        price_tier: parsed.price_tier,
        customer_id,
        payment_method: parsed.payment_method,
        payment_status: parsed.payment_status,
        notes: parsed.notes,
        amount_received: parsed.amount_received,
        tip_amount: parsed.tip_amount,
        tip_method: parsed.tip_method,
        service_charge_amount: parsed.service_charge_amount,
        service_charge_rate: parsed.service_charge_rate,
        payments,
        credit_override: parsed.credit_override == Some(true),
        has_approval_requests: parsed
            .approval_requests
            .as_ref()
            .is_some_and(|v| !v.is_empty()),
        checkout_started_at: parsed.checkout_started_at,
        has_promotion_fingerprint: parsed.promotion_fingerprint.is_some(),
        has_pharmacy_evidence: parsed
            .pharmacy_evidence_ids
            .as_ref()
            .is_some_and(|v| !v.is_empty()),
        has_electronic_invoice: parsed.electronic_invoice.is_some(),
    };

    let site_id = match require_site_for_complete_draft(ctx) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();
    let tenant_for_sse = tenant_id.clone();

    let res = tokio::task::spawn_blocking(
        move || -> (ProcedureOutcome, Option<DraftCompleteBroadcast>) {
            let eligible =
                db.with_conn(|conn| is_complete_draft_fast_path_eligible(conn, &tenant_id, &input));
            match eligible {
                Ok(false) => return (ProcedureOutcome::FallbackToFastify, None),
                Err(err) => return (ProcedureOutcome::Handled(Err(TrpcError::from(err))), None),
                Ok(true) => {}
            }

            let cmd = match begin_critical_command(
                &db,
                &ctx_clone,
                &user,
                &tenant_id,
                "sales.completeDraft",
                &raw_for_hash,
            ) {
                Ok(CriticalCommandGate::Cached(cached)) => {
                    return (replay_sale_command(&db, &tenant_id, cached), None);
                }
                Ok(CriticalCommandGate::Proceed(c)) => c,
                Err(err) => return (ProcedureOutcome::Handled(Err(err)), None),
            };

            let idem_guard = TxIdempotencyGuard {
                device_id: &cmd.device_id,
                identity: cmd.identity(),
                idempotency_key: &cmd.envelope.idempotency_key,
                operation_kind: "sales.completeDraft",
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
            };
            let tx_res = db.with_conn(|conn| {
                complete_retail_draft_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &site_id,
                    &user.id,
                    &user.role,
                    &cmd.envelope.operation_id,
                    &idem_guard,
                    &input,
                )
            });

            match tx_res {
                Ok(outcome) => {
                    let record = *outcome.record;
                    let mut response_val = match serde_json::to_value(&record) {
                        Ok(v) => v,
                        Err(e) => {
                            let err = TrpcError::new(TrpcCode::InternalServerError, e.to_string());
                            finish_critical_command_err(
                                &db,
                                &tenant_id,
                                "sales.completeDraft",
                                &cmd,
                                &err,
                            );
                            return (ProcedureOutcome::Handled(Err(err)), None);
                        }
                    };
                    if let Some(obj) = response_val.as_object_mut() {
                        obj.insert("change".to_string(), json!(outcome.change));
                        obj.insert("loyaltyPointsEarned".to_string(), json!(0));
                    }

                    let _ = db.with_conn(|conn| {
                        update_operation_summary(
                            conn,
                            &cmd.operation_event_id,
                            &json!({
                                "saleId": record.id,
                                "saleNumber": record.sale_number,
                                "siteId": outcome.sale_site_id,
                                "cashSessionId": outcome.cash_session_id,
                                "customerId": record.customer_id,
                                "subtotal": record.subtotal,
                                "taxAmount": record.tax_amount,
                                "discountAmount": record.discount_amount,
                                "total": record.total,
                                "paymentMethod": outcome.dominant_method,
                                "currencyCode": outcome.currency_code,
                            }),
                        )
                    });

                    let mut effects = Vec::new();
                    effects.push(JournalEffect {
                        kind: "sale_row",
                        resource_type: "sales",
                        resource_id: record.id.clone(),
                        effect_data: Some(json!({
                            "saleNumber": record.sale_number,
                            "total": record.total,
                            "paymentMethod": outcome.dominant_method,
                            "paymentStatus": outcome.payment_status,
                            "status": "completed",
                            "completedFromDraft": true,
                        })),
                    });
                    for p in &outcome.payment_effects {
                        effects.push(JournalEffect {
                            kind: "payment_row",
                            resource_type: "sale_payments",
                            resource_id: p.id.clone(),
                            effect_data: Some(json!({
                                "method": p.method,
                                "amount": p.amount,
                            })),
                        });
                    }
                    if let Some(ref cm_id) = outcome.cash_movement_id {
                        effects.push(JournalEffect {
                            kind: "cash_movement",
                            resource_type: "cash_movements",
                            resource_id: cm_id.clone(),
                            effect_data: Some(json!({
                                "sessionId": outcome.cash_session_id,
                                "amount": outcome.cash_collected_amount,
                            })),
                        });
                    }
                    if let Some(ref aid) = outcome.completion_audit_id {
                        effects.push(JournalEffect {
                            kind: "audit_log",
                            resource_type: "audit_logs",
                            resource_id: aid.clone(),
                            effect_data: Some(json!({ "action": "sale.complete" })),
                        });
                    }
                    effects.push(JournalEffect {
                        kind: "outbox_enqueue:sync",
                        resource_type: "sync_outbox",
                        resource_id: outcome.sync_outbox_id.clone(),
                        effect_data: None,
                    });

                    finish_critical_command_ok(
                        &db,
                        &tenant_id,
                        "sales.completeDraft",
                        &cmd,
                        &response_val,
                        &effects,
                    );

                    let broadcast = DraftCompleteBroadcast {
                        sale_id: record.id,
                        sale_number: record.sale_number,
                        total: record.total,
                        site_id: outcome.sale_site_id,
                    };
                    (
                        ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(response_val))),
                        Some(broadcast),
                    )
                }
                Err(DraftLifecycleError::FallbackRequired) => {
                    abort_critical_command_for_fallback(
                        &db,
                        &tenant_id,
                        "sales.completeDraft",
                        &cmd,
                    );
                    (ProcedureOutcome::FallbackToFastify, None)
                }
                Err(err) => {
                    let trpc_err = map_draft_lifecycle_err(err);
                    let settled = settle_failed_sale_command(
                        &db,
                        &tenant_id,
                        "sales.completeDraft",
                        &cmd,
                        trpc_err,
                    );
                    (settled, None)
                }
            }
        },
    )
    .await;

    match res {
        Ok((outcome, broadcast)) => {
            if let Some(ev) = broadcast {
                let completed_at = now_iso_utc();
                state.sse.broadcast(
                    "sales.completed",
                    &json!({
                        "saleId": ev.sale_id,
                        "saleNumber": ev.sale_number,
                        "total": ev.total,
                        "completedAt": completed_at,
                    }),
                    &tenant_for_sse,
                    Some(&ev.site_id),
                );
                state.sse.broadcast(
                    "companion.invalidated",
                    &json!({
                        "scope": "sales",
                        "changedAt": completed_at,
                    }),
                    &tenant_for_sse,
                    None,
                );
            }
            outcome
        }
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// sales.changeTable
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawChangeTableInput {
    sale_id: String,
    table_id: Option<String>,
}

pub async fn change_table(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.changeTable", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    };
    if raw_for_hash
        .as_object()
        .is_none_or(|o| !o.contains_key("tableId"))
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "tableId is required",
        )
        .with_zod_field_error("tableId", "Required")));
    }
    let parsed: RawChangeTableInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid sales.changeTable input: {err}"),
            )));
        }
    };
    if parsed.sale_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale ID is required",
        )
        .with_zod_field_error("saleId", "Sale ID is required")));
    }
    if let Some(ref tid) = parsed.table_id
        && tid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Table ID must not be empty",
        )
        .with_zod_field_error("tableId", "String must contain at least 1 character(s)")));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();

    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "sales.changeTable",
            &raw_for_hash,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return replay_sale_command(&db, &tenant_id, cached);
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "sales.changeTable",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let tx_res = db.with_conn(|conn| {
            change_sale_table_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &parsed.sale_id,
                parsed.table_id.as_deref(),
                &cmd.envelope.operation_id,
                &idem_guard,
            )
        });
        if let Err(err) = tx_res {
            let trpc_err = map_sales_draft_err(err);
            return settle_failed_sale_command(
                &db,
                &tenant_id,
                "sales.changeTable",
                &cmd,
                trpc_err,
            );
        }

        match hydrate_sale_response(&db, &tenant_id, &parsed.sale_id) {
            Ok(val) => {
                finish_critical_command_ok(&db, &tenant_id, "sales.changeTable", &cmd, &val, &[]);
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(err) => settle_failed_sale_command(&db, &tenant_id, "sales.changeTable", &cmd, err),
        }
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

// ============================================================================
// sales.splitDraft
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawSplitDraftInput {
    source_sale_id: String,
    sale_item_ids: Vec<String>,
    table_id: Option<String>,
    #[serde(default)]
    label: Option<String>,
}

pub async fn split_draft(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "sales.splitDraft", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let Some(raw_for_hash) = raw_input else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Source sale ID is required",
        )
        .with_zod_field_error("sourceSaleId", "Source sale ID is required")));
    };
    if let Some(obj) = raw_for_hash.as_object() {
        if !obj.contains_key("tableId") {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "tableId is required",
            )
            .with_zod_field_error("tableId", "Required")));
        }
        if obj.get("label") == Some(&Value::Null) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "label must be a string",
            )
            .with_zod_field_error("label", "Expected string, received null")));
        }
    }
    let parsed: RawSplitDraftInput = match serde_json::from_value(raw_for_hash.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid sales.splitDraft input: {err}"),
            )));
        }
    };
    if parsed.source_sale_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Source sale ID is required",
        )
        .with_zod_field_error("sourceSaleId", "Source sale ID is required")));
    }
    if parsed.sale_item_ids.is_empty() || parsed.sale_item_ids.len() > 200 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At least one sale item must be selected (max 200)",
        )
        .with_zod_field_error("saleItemIds", "Must contain between 1 and 200 items")));
    }
    if parsed.sale_item_ids.iter().any(String::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale item IDs must not be empty",
        )
        .with_zod_field_error("saleItemIds", "Sale item IDs must not be empty")));
    }
    if let Some(ref tid) = parsed.table_id
        && tid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Table ID must not be empty",
        )
        .with_zod_field_error("tableId", "String must contain at least 1 character(s)")));
    }
    let trimmed_label = parsed
        .label
        .as_deref()
        .map(str::trim)
        .map(ToString::to_string);
    if let Some(ref lbl) = trimmed_label
        && js_string_len(lbl) > 80
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Label must be at most 80 characters",
        )
        .with_zod_field_error("label", "Label must be at most 80 characters")));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();
    let res = tokio::task::spawn_blocking(move || -> ProcedureOutcome {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "sales.splitDraft",
            &raw_for_hash,
        ) {
            Ok(CriticalCommandGate::Cached(cached)) => {
                return replay_sale_command(&db, &tenant_id, cached);
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

        let idem_guard = TxIdempotencyGuard {
            device_id: &cmd.device_id,
            identity: cmd.identity(),
            idempotency_key: &cmd.envelope.idempotency_key,
            operation_kind: "sales.splitDraft",
            reservation_id: &cmd.reservation_id,
            request_hash: &cmd.request_hash,
        };
        let split_args = SplitDraftArgs {
            tenant_id: &tenant_id,
            actor_id: &user.id,
            source_sale_id: &parsed.source_sale_id,
            sale_item_ids: &parsed.sale_item_ids,
            table_id: parsed.table_id.as_deref(),
            label: trimmed_label.as_deref(),
            operation_id: &cmd.envelope.operation_id,
        };
        let outcome = match db
            .with_conn(|conn| split_draft_tx(conn, anchor.as_ref(), &split_args, &idem_guard))
        {
            Ok(o) => o,
            Err(err) => {
                let trpc_err = crate::procedures::restaurant_services::map_split_err(err);
                return settle_failed_sale_command(
                    &db,
                    &tenant_id,
                    "sales.splitDraft",
                    &cmd,
                    trpc_err,
                );
            }
        };

        let source_val = match hydrate_sale_response(&db, &tenant_id, &outcome.source_sale_id) {
            Ok(v) => v,
            Err(err) => {
                return settle_failed_sale_command(&db, &tenant_id, "sales.splitDraft", &cmd, err);
            }
        };
        let created_val = match hydrate_sale_response(&db, &tenant_id, &outcome.new_sale_id) {
            Ok(v) => v,
            Err(err) => {
                return settle_failed_sale_command(&db, &tenant_id, "sales.splitDraft", &cmd, err);
            }
        };
        let combined = json!({ "source": source_val, "created": created_val });
        finish_critical_command_ok(&db, &tenant_id, "sales.splitDraft", &cmd, &combined, &[]);
        ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(combined)))
    })
    .await;

    match res {
        Ok(outcome) => outcome,
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
