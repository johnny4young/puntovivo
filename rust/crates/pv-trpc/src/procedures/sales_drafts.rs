//! Sales draft lifecycle, receipt reprint, discard preview, and today's
//! returnable sales tRPC handlers:
//! - `sales.returnableToday`
//! - `sales.getForReprint`
//! - `sales.carryOver`
//! - `sales.previewDiscard`
//! - `sales.resume`
//! - `sales.suspend` (retail fast path; restaurant table / KDS delegates to Fastify)

use pv_db::DbPool;
use pv_db::idempotency::TxIdempotencyGuard;
use pv_db::js_string_len;
use pv_db::sales_drafts::{
    SalesDraftError, carry_draft_over_tx, is_suspend_fast_path_eligible, list_returnable_today,
    preview_draft_discard, reprint_sale_tx, resume_sale_tx, suspend_retail_sale_tx,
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
    CriticalCommandGate, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok,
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
            Err(err) => ProcedureOutcome::Handled(Err(err)),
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
            Err(err) => ProcedureOutcome::Handled(Err(err)),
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
            let trpc_err = map_sales_draft_err(err);
            finish_critical_command_err(&db, &tenant_id, "sales.suspend", &cmd, &trpc_err);
            return ProcedureOutcome::Handled(Err(trpc_err));
        }

        match hydrate_sale_response(&db, &tenant_id, &parsed.sale_id) {
            Ok(val) => {
                finish_critical_command_ok(&db, &tenant_id, "sales.suspend", &cmd, &val, &[]);
                ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
            }
            Err(err) => ProcedureOutcome::Handled(Err(err)),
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
