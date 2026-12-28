//! Customer ledger procedures (`customerLedger.*`):
//! - `list` (manager+)
//! - `getBalance` (cashier+)
//! - `addPayment` (critical command, manager+)
//! - `addTillPayment` (critical command, cashier+)
//! - `addAdjustment` (critical command, admin only)

use pv_db::customer_ledger::{
    CustomerLedgerError, TILL_PAYMENT_NOTE_MAX, add_customer_ledger_adjustment_tx,
    add_customer_ledger_payment_tx, add_customer_till_payment_tx, get_customer_balance_summary,
    list_customer_ledger_entries,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_cashier_or_above(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Insufficient permissions for this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_ledger_err(err: CustomerLedgerError) -> TrpcError {
    match err {
        CustomerLedgerError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        CustomerLedgerError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        CustomerLedgerError::Internal {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::InternalServerError, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        CustomerLedgerError::Db(e) => TrpcError::from(e),
    }
}

// ============================================================================
// customerLedger.list
// ============================================================================

fn default_limit() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListLedgerInput {
    customer_id: String,
    #[serde(default = "default_limit")]
    limit: i64,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListLedgerInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid customerLedger.list input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "customerId is required",
            )
            .with_zod_field_error("customerId", "customerId is required")));
        }
    };
    if parsed.customer_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "customerId is required",
        )
        .with_zod_field_error("customerId", "customerId is required")));
    }
    if !(1..=500).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 500",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 500")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "customerLedger.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| {
            list_customer_ledger_entries(conn, &tenant_id, &parsed.customer_id, parsed.limit)
        })?;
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
// customerLedger.getBalance
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCustomerIdInput {
    customer_id: String,
}

pub async fn get_balance(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawCustomerIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid customerLedger.getBalance input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "customerId is required",
            )
            .with_zod_field_error("customerId", "customerId is required")));
        }
    };
    if parsed.customer_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "customerId is required",
        )
        .with_zod_field_error("customerId", "customerId is required")));
    }

    let (_, tenant_id) = match require_cashier_or_above(state, ctx, "customerLedger.getBalance") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            get_customer_balance_summary(conn, &tenant_id, &parsed.customer_id)
        })?;
        let val = serde_json::to_value(out)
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
// customerLedger.addPayment (critical command, manager+)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAddPaymentInput {
    customer_id: String,
    amount: f64,
    note: Option<String>,
    payment_method: Option<String>,
}

pub async fn add_payment(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let parsed: RawAddPaymentInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid customerLedger.addPayment input: {err}"),
            )));
        }
    };
    if parsed.customer_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "customerId is required",
        )
        .with_zod_field_error("customerId", "customerId is required")));
    }
    if !parsed.amount.is_finite() || parsed.amount <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "amount must be positive",
        )
        .with_zod_field_error("amount", "amount must be positive")));
    }
    if let Some(ref pm) = parsed.payment_method
        && !matches!(pm.as_str(), "cash" | "card" | "transfer")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid paymentMethod",
        )
        .with_zod_field_error("paymentMethod", "Invalid paymentMethod")));
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "customerLedger.addPayment")
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "customerLedger.addPayment",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                add_customer_ledger_payment_tx(
                    conn,
                    &tenant_id,
                    ctx_clone.site_id.as_deref(),
                    &user.id,
                    &parsed.customer_id,
                    parsed.amount,
                    parsed.note.as_deref(),
                    parsed.payment_method.as_deref(),
                    anchor.as_ref(),
                )
            })
            .map_err(map_ledger_err);

        match tx_res {
            Ok(id) => {
                let response = json!({ "id": id });
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "customerLedger.addPayment",
                    &cmd,
                    &response,
                    &[],
                );
                Ok(ProcedureOutput::ok(response))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "customerLedger.addPayment",
                    &cmd,
                    &err,
                );
                Err(err)
            }
        }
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
// customerLedger.addTillPayment (critical command, cashier+)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAddTillPaymentInput {
    customer_id: String,
    amount: f64,
    note: Option<String>,
}

pub async fn add_till_payment(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let parsed: RawAddTillPaymentInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid customerLedger.addTillPayment input: {err}"),
            )));
        }
    };
    if parsed.customer_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "customerId is required",
        )
        .with_zod_field_error("customerId", "customerId is required")));
    }
    if !parsed.amount.is_finite() || parsed.amount <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "amount must be positive",
        )
        .with_zod_field_error("amount", "amount must be positive")));
    }
    let note = parsed.note.map(|s| s.trim().to_string());
    if let Some(ref n) = note
        && n.chars().count() > TILL_PAYMENT_NOTE_MAX
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Note is too long",
        )
        .with_zod_field_error("note", "Note exceeds maximum length")));
    }

    let (user, tenant_id) =
        match require_cashier_or_above(state, ctx, "customerLedger.addTillPayment") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "customerLedger.addTillPayment",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                add_customer_till_payment_tx(
                    conn,
                    &tenant_id,
                    ctx_clone.site_id.as_deref(),
                    &user.id,
                    &parsed.customer_id,
                    parsed.amount,
                    note.as_deref(),
                    anchor.as_ref(),
                )
            })
            .map_err(map_ledger_err);

        match tx_res {
            Ok(outcome) => {
                let mut effects: Vec<JournalEffect> = Vec::new();
                if let (Some(mid), Some(pid), Some(aid)) = (
                    outcome.result.movement_id.as_ref(),
                    outcome.payment_entry_id.as_ref(),
                    outcome.audit_log_id.as_ref(),
                ) {
                    effects.push(JournalEffect {
                        kind: "cash_movement",
                        resource_type: "cash_movements",
                        resource_id: mid.clone(),
                        effect_data: Some(json!({
                            "sessionId": outcome.session_id,
                            "type": "paid_in",
                            "amount": outcome.cash_amount,
                        })),
                    });
                    effects.push(JournalEffect {
                        kind: "customer_ledger_entry",
                        resource_type: "customer_ledger_entries",
                        resource_id: pid.clone(),
                        effect_data: Some(json!({
                            "customerId": parsed.customer_id,
                            "kind": "payment",
                            "amount": -outcome.cash_amount,
                        })),
                    });
                    effects.push(JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: aid.clone(),
                        effect_data: Some(json!({ "action": "cash_session.movement" })),
                    });
                }
                if let (Some(rid), Some(raid)) = (
                    outcome.result.residual_entry_id.as_ref(),
                    outcome.residual_audit_log_id.as_ref(),
                ) {
                    effects.push(JournalEffect {
                        kind: "customer_ledger_entry",
                        resource_type: "customer_ledger_entries",
                        resource_id: rid.clone(),
                        effect_data: Some(json!({
                            "customerId": parsed.customer_id,
                            "kind": "adjustment",
                            "amount": outcome.residual_amount,
                        })),
                    });
                    effects.push(JournalEffect {
                        kind: "audit_log",
                        resource_type: "audit_logs",
                        resource_id: raid.clone(),
                        effect_data: Some(json!({ "action": "customer.ledger.adjust" })),
                    });
                }
                let response = serde_json::to_value(&outcome.result)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "customerLedger.addTillPayment",
                    &cmd,
                    &response,
                    &effects,
                );
                Ok(ProcedureOutput::ok(response))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "customerLedger.addTillPayment",
                    &cmd,
                    &err,
                );
                Err(err)
            }
        }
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
// customerLedger.addAdjustment (critical command, admin only)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAddAdjustmentInput {
    customer_id: String,
    amount: f64,
    note: String,
}

pub async fn add_adjustment(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_val = match raw_input {
        Some(v) => v,
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let parsed: RawAddAdjustmentInput = match serde_json::from_value(raw_val.clone()) {
        Ok(i) => i,
        Err(err) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid customerLedger.addAdjustment input: {err}"),
            )));
        }
    };
    if parsed.customer_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "customerId is required",
        )
        .with_zod_field_error("customerId", "customerId is required")));
    }
    if !parsed.amount.is_finite() || parsed.amount == 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "amount must be non-zero",
        )
        .with_zod_field_error("amount", "amount must be non-zero")));
    }
    let note = parsed.note.trim().to_string();
    if note.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "note required for adjustments",
        )
        .with_zod_field_error("note", "note required for adjustments")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "customerLedger.addAdjustment") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "customerLedger.addAdjustment",
            &raw_val,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db
            .with_conn(|conn| {
                add_customer_ledger_adjustment_tx(
                    conn,
                    &tenant_id,
                    &user.id,
                    &parsed.customer_id,
                    parsed.amount,
                    &note,
                    anchor.as_ref(),
                )
            })
            .map_err(map_ledger_err);

        match tx_res {
            Ok(id) => {
                let response = json!({ "id": id });
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "customerLedger.addAdjustment",
                    &cmd,
                    &response,
                    &[],
                );
                Ok(ProcedureOutput::ok(response))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "customerLedger.addAdjustment",
                    &cmd,
                    &err,
                );
                Err(err)
            }
        }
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
