//! Payments procedures (`payments.*`, 20/20):
//! `getContract`, `peekOutbox`, `retryOutbox`, `markSettled`, `reconciliation`,
//! `methodBreakdown`, `listProposals`, `reviewProposal`, `pendingTransfers`,
//! `transferReconciliation`, `registerManualDeposit`, `resolveTransferReconciliation`,
//! `startPresentation`, `presentation`, `openPresentations`, `closePresentation`,
//! `linkPresentation`, `startWalletCharge`, `walletChargeStatus`, `cancelWalletCharge`.

use pv_db::payments::{
    PaymentError, build_payment_rails_contract, cancel_wallet_charge, close_presentation_admin_tx,
    get_payment_method_breakdown, get_presentation, get_wallet_charge_status,
    link_presentation_to_sale_tx, list_open_presentations, mark_payment_outbox_settled_tx,
    peek_payment_outbox, retry_payment_outbox_tx, start_presentation_tx, start_wallet_charge,
};
use pv_db::payments_reconciliation::{
    ListPendingTransfersArgs, RegisterManualDepositArgs, ResolveTransferReconciliationArgs,
    TRANSFER_CONFIRMATION_STATUSES, TRANSFER_RESOLUTIONS, TransferReconciliationDto,
    get_payment_reconciliation, list_payment_proposals, list_pending_transfers,
    presentation_reconciliation_counters, register_manual_deposit_tx,
    resolve_transfer_reconciliation_tx, review_payment_proposal_tx, transfer_deposit_metrics,
    transfer_reconciliation_counters,
};
use pv_db::{ensure_tenant_site, js_string_len};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

const MAX_AMOUNT: f64 = 1_000_000_000.0;

#[derive(Clone, Copy)]
enum RoleGate {
    CashierManagerOrAdmin,
    ManagerOrAdmin,
    Admin,
}

fn require_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    gate: RoleGate,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    let allowed = match gate {
        RoleGate::CashierManagerOrAdmin => {
            matches!(user.role.as_str(), "cashier" | "manager" | "admin")
        }
        RoleGate::ManagerOrAdmin => matches!(user.role.as_str(), "manager" | "admin"),
        RoleGate::Admin => user.role == "admin",
    };
    if !allowed {
        let msg = match gate {
            RoleGate::CashierManagerOrAdmin => {
                "Only cashiers, managers, and administrators can perform this action"
            }
            RoleGate::ManagerOrAdmin => "Only managers and administrators can perform this action",
            RoleGate::Admin => "Only administrators can perform this action",
        };
        return Err(TrpcError::new(TrpcCode::Forbidden, msg));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_err(err: PaymentError) -> TrpcError {
    match err {
        PaymentError::NotFound {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        PaymentError::BadRequest {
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
        PaymentError::Conflict {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        PaymentError::Db(e) => TrpcError::from(e),
    }
}

fn parse_required<T: for<'de> Deserialize<'de>>(
    raw: Option<Value>,
    proc_name: &str,
) -> Result<T, TrpcError> {
    let Some(val) = raw else {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Input is required for {proc_name}"),
        ));
    };
    serde_json::from_value(val).map_err(|e| {
        TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid {proc_name} input: {e}"),
        )
    })
}

fn parse_defaulted<T: for<'de> Deserialize<'de>>(
    raw: Option<Value>,
    proc_name: &str,
) -> Result<T, TrpcError> {
    let val = raw.unwrap_or_else(|| json!({}));
    serde_json::from_value(val).map_err(|e| {
        TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid {proc_name} input: {e}"),
        )
    })
}

fn validate_id_untrimmed(val: &str, field: &str, max_len: usize) -> Result<(), TrpcError> {
    let len = js_string_len(val);
    if len == 0 || len > max_len {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("{field} must be between 1 and {max_len} characters"),
        )
        .with_zod_field_error(field, "Invalid length"));
    }
    Ok(())
}

fn validate_trimmed_str(
    val: &str,
    field: &str,
    min_len: usize,
    max_len: usize,
) -> Result<String, TrpcError> {
    let trimmed = val.trim().to_string();
    let len = js_string_len(&trimmed);
    if len < min_len || len > max_len {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("{field} must be between {min_len} and {max_len} characters"),
        )
        .with_zod_field_error(field, "Invalid length"));
    }
    Ok(trimmed)
}

fn validate_positive_amount(val: f64, field: &str) -> Result<(), TrpcError> {
    if !val.is_finite() || val <= 0.0 || val > MAX_AMOUNT {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, format!("Invalid {field}"))
                .with_zod_field_error(field, "Must be positive and <= 1,000,000,000"),
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Input structs
// ---------------------------------------------------------------------------

fn default_50() -> i64 {
    50
}

fn default_100() -> i64 {
    100
}

fn default_7() -> i64 {
    7
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Limit50Input {
    #[serde(default = "default_50")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RetryOutboxInput {
    outbox_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MarkSettledInput {
    outbox_id: String,
    provider_transaction_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MethodBreakdownInput {
    #[serde(default = "default_7")]
    window_days: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListProposalsInput {
    #[serde(default = "default_50")]
    limit: i64,
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReviewProposalInput {
    proposal_id: String,
    decision: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PendingTransfersInput {
    site_id: Option<String>,
    status: Option<String>,
    from: Option<String>,
    to: Option<String>,
    #[serde(default = "default_100")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TransferReconciliationInput {
    site_id: Option<String>,
    status: Option<String>,
    from: Option<String>,
    to: Option<String>,
    #[serde(default = "default_100")]
    limit: i64,
    counters_from: Option<String>,
    counters_to: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RegisterManualDepositInput {
    site_id: String,
    sale_id: String,
    sale_payment_id: String,
    verified_amount: f64,
    reference: Option<String>,
    value_date: Option<String>,
    note: Option<String>,
    idempotency_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ResolveTransferReconciliationInput {
    site_id: String,
    sale_id: String,
    sale_payment_id: String,
    resolution: String,
    note: String,
    idempotency_key: String,
    void_deposit_key: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartPresentationInput {
    site_id: String,
    destination_id: String,
    amount: f64,
    idempotency_key: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PresentationIdInput {
    presentation_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct OpenPresentationsInput {
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClosePresentationInput {
    presentation_id: String,
    note: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LinkPresentationInput {
    presentation_id: String,
    site_id: String,
    amount: f64,
    sale_id: String,
    #[serde(default)]
    sale_payment_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StartWalletChargeInput {
    site_id: String,
    amount: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WalletChargeIdInput {
    charge_id: String,
}

// ---------------------------------------------------------------------------
// 1. payments.getContract
// ---------------------------------------------------------------------------

pub async fn get_contract(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    if let Err(err) = require_role(state, ctx, "payments.getContract", RoleGate::ManagerOrAdmin) {
        return ProcedureOutcome::Handled(Err(err));
    }
    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(build_payment_rails_contract())))
}

// ---------------------------------------------------------------------------
// 2. payments.peekOutbox
// ---------------------------------------------------------------------------

pub async fn peek_outbox(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_role(state, ctx, "payments.peekOutbox", RoleGate::ManagerOrAdmin) {
            Ok(p) => p,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: Limit50Input = match parse_defaulted(raw_input, "payments.peekOutbox") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "Must be between 1 and 200")));
    }

    let db = state.db.clone();
    let limit = parsed.limit;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| peek_payment_outbox(conn, &tenant_id, limit))?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(rows).expect("outbox json"),
        ))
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

// ---------------------------------------------------------------------------
// 3. payments.retryOutbox
// ---------------------------------------------------------------------------

pub async fn retry_outbox(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(state, ctx, "payments.retryOutbox", RoleGate::Admin)
    {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RetryOutboxInput = match parse_required(raw_input, "payments.retryOutbox") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_id_untrimmed(&parsed.outbox_id, "outboxId", 64) {
        return ProcedureOutcome::Handled(Err(e));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let outbox_id = parsed.outbox_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                retry_payment_outbox_tx(conn, &tenant_id, &user.id, &outbox_id, anchor.as_ref())
            })
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("retry json"),
        ))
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

// ---------------------------------------------------------------------------
// 4. payments.markSettled
// ---------------------------------------------------------------------------

pub async fn mark_settled(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(state, ctx, "payments.markSettled", RoleGate::Admin)
    {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: MarkSettledInput = match parse_required(raw_input, "payments.markSettled") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_id_untrimmed(&parsed.outbox_id, "outboxId", 64) {
        return ProcedureOutcome::Handled(Err(e));
    }
    let provider_txn = match parsed.provider_transaction_id {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            if js_string_len(&trimmed) > 256 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "providerTransactionId must be at most 256 characters",
                )
                .with_zod_field_error("providerTransactionId", "Max 256 characters")));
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
    let outbox_id = parsed.outbox_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                mark_payment_outbox_settled_tx(
                    conn,
                    &tenant_id,
                    &user.id,
                    &outbox_id,
                    provider_txn.as_deref(),
                    anchor.as_ref(),
                )
            })
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("markSettled json"),
        ))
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

// ---------------------------------------------------------------------------
// 5. payments.reconciliation
// ---------------------------------------------------------------------------

pub async fn reconciliation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "payments.reconciliation",
        RoleGate::ManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: Limit50Input = match parse_defaulted(raw_input, "payments.reconciliation") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "Must be between 1 and 200")));
    }

    let db = state.db.clone();
    let limit = parsed.limit as usize;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| get_payment_reconciliation(conn, &tenant_id, limit))?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("reconciliation json"),
        ))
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

// ---------------------------------------------------------------------------
// 6. payments.methodBreakdown
// ---------------------------------------------------------------------------

pub async fn method_breakdown(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "payments.methodBreakdown",
        RoleGate::ManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: MethodBreakdownInput = match parse_defaulted(raw_input, "payments.methodBreakdown")
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if !(1..=90).contains(&parsed.window_days) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "windowDays must be between 1 and 90",
        )
        .with_zod_field_error("windowDays", "Must be between 1 and 90")));
    }

    let db = state.db.clone();
    let window_days = parsed.window_days;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out =
            db.with_conn(|conn| get_payment_method_breakdown(conn, &tenant_id, window_days))?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("breakdown json"),
        ))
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

// ---------------------------------------------------------------------------
// 7. payments.listProposals
// ---------------------------------------------------------------------------

pub async fn list_proposals(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "payments.listProposals",
        RoleGate::ManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ListProposalsInput = match parse_defaulted(raw_input, "payments.listProposals") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "Must be between 1 and 200")));
    }
    if let Some(ref st) = parsed.status
        && !matches!(st.as_str(), "pending" | "approved" | "rejected")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid proposal status",
        )
        .with_zod_field_error("status", "Invalid status")));
    }

    let db = state.db.clone();
    let status = parsed.status;
    let limit = parsed.limit;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_conn(|conn| list_payment_proposals(conn, &tenant_id, status.as_deref(), limit))?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(rows).expect("proposals json"),
        ))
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

// ---------------------------------------------------------------------------
// 8. payments.reviewProposal
// ---------------------------------------------------------------------------

pub async fn review_proposal(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_role(state, ctx, "payments.reviewProposal", RoleGate::Admin) {
            Ok(p) => p,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: ReviewProposalInput = match parse_required(raw_input, "payments.reviewProposal") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_id_untrimmed(&parsed.proposal_id, "proposalId", 64) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if !matches!(parsed.decision.as_str(), "approve" | "reject") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "decision must be 'approve' or 'reject'",
        )
        .with_zod_field_error("decision", "Must be approve or reject")));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let proposal_id = parsed.proposal_id;
    let decision = parsed.decision;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                review_payment_proposal_tx(
                    conn,
                    &tenant_id,
                    &user.id,
                    &proposal_id,
                    &decision,
                    anchor.as_ref(),
                )
            })
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("review json"),
        ))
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

// ---------------------------------------------------------------------------
// 9. payments.pendingTransfers
// ---------------------------------------------------------------------------

fn validate_optional_date(val: Option<String>, field: &str) -> Result<Option<String>, TrpcError> {
    match val {
        None => Ok(None),
        Some(s) => {
            let len = js_string_len(&s);
            if !(1..=40).contains(&len) {
                return Err(
                    TrpcError::new(TrpcCode::BadRequest, format!("Invalid {field}"))
                        .with_zod_field_error(field, "Must be between 1 and 40 characters"),
                );
            }
            Ok(Some(s))
        }
    }
}

pub async fn pending_transfers(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "payments.pendingTransfers",
        RoleGate::CashierManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: PendingTransfersInput =
        match parse_defaulted(raw_input, "payments.pendingTransfers") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let site_id = match parsed.site_id {
        Some(s) => match validate_trimmed_str(&s, "siteId", 1, 64) {
            Ok(v) => Some(v),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };
    if let Some(ref st) = parsed.status
        && !TRANSFER_CONFIRMATION_STATUSES.contains(&st.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid transfer status",
        )
        .with_zod_field_error("status", "Invalid transfer status")));
    }
    let from = match validate_optional_date(parsed.from, "from") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let to = match validate_optional_date(parsed.to, "to") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "Must be between 1 and 200")));
    }

    let include_deposits = matches!(user.role.as_str(), "manager" | "admin");
    let db = state.db.clone();
    let status = parsed.status;
    let limit = parsed.limit;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(list_pending_transfers(
                conn,
                &ListPendingTransfersArgs {
                    tenant_id: &tenant_id,
                    site_id: site_id.as_deref(),
                    status: status.as_deref(),
                    from: from.as_deref(),
                    to: to.as_deref(),
                    limit,
                    include_deposits,
                },
            )?)
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(rows).expect("pendingTransfers json"),
        ))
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

// ---------------------------------------------------------------------------
// 10. payments.transferReconciliation
// ---------------------------------------------------------------------------

pub async fn transfer_reconciliation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "payments.transferReconciliation",
        RoleGate::ManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: TransferReconciliationInput =
        match parse_defaulted(raw_input, "payments.transferReconciliation") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let site_id = match parsed.site_id {
        Some(s) => match validate_trimmed_str(&s, "siteId", 1, 64) {
            Ok(v) => Some(v),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };
    if let Some(ref st) = parsed.status
        && !TRANSFER_CONFIRMATION_STATUSES.contains(&st.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid transfer status",
        )
        .with_zod_field_error("status", "Invalid transfer status")));
    }
    let from = match validate_optional_date(parsed.from, "from") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let to = match validate_optional_date(parsed.to, "to") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let counters_from = match validate_optional_date(parsed.counters_from, "countersFrom") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let counters_to = match validate_optional_date(parsed.counters_to, "countersTo") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "Must be between 1 and 200")));
    }

    let db = state.db.clone();
    let status = parsed.status;
    let limit = parsed.limit;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let dto = db.with_conn(|conn| -> Result<TransferReconciliationDto, TrpcError> {
            if let Some(ref sid) = site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let win_from = counters_from.as_deref().or(from.as_deref());
            let win_to = counters_to.as_deref().or(to.as_deref());
            let counters = transfer_reconciliation_counters(
                conn,
                &tenant_id,
                site_id.as_deref(),
                win_from,
                win_to,
            )?;
            let presentation_counters = presentation_reconciliation_counters(
                conn,
                &tenant_id,
                site_id.as_deref(),
                win_from,
                win_to,
            )?;
            let deposit_metrics =
                transfer_deposit_metrics(conn, &tenant_id, site_id.as_deref(), win_from, win_to)?;
            let rows = list_pending_transfers(
                conn,
                &ListPendingTransfersArgs {
                    tenant_id: &tenant_id,
                    site_id: site_id.as_deref(),
                    status: status.as_deref(),
                    from: from.as_deref(),
                    to: to.as_deref(),
                    limit,
                    include_deposits: true,
                },
            )?;
            Ok(TransferReconciliationDto {
                counters,
                presentation_counters,
                deposit_metrics,
                rows,
            })
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(dto).expect("transferReconciliation json"),
        ))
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

// ---------------------------------------------------------------------------
// 11. payments.registerManualDeposit
// ---------------------------------------------------------------------------

pub async fn register_manual_deposit(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "payments.registerManualDeposit",
        RoleGate::ManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RegisterManualDepositInput =
        match parse_required(raw_input, "payments.registerManualDeposit") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let site_id = match validate_trimmed_str(&parsed.site_id, "siteId", 1, 64) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let sale_id = match validate_trimmed_str(&parsed.sale_id, "saleId", 1, 64) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let sale_payment_id =
        match validate_trimmed_str(&parsed.sale_payment_id, "salePaymentId", 1, 64) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    if let Err(e) = validate_positive_amount(parsed.verified_amount, "verifiedAmount") {
        return ProcedureOutcome::Handled(Err(e));
    }
    let reference = match parsed.reference {
        Some(r) => match validate_trimmed_str(&r, "reference", 1, 120) {
            Ok(v) => Some(v),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };
    let value_date = match parsed.value_date {
        Some(d) => match validate_trimmed_str(&d, "valueDate", 1, 40) {
            Ok(v) => Some(v),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };
    let note = match parsed.note {
        Some(n) => match validate_trimmed_str(&n, "note", 1, 500) {
            Ok(v) => Some(v),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };
    let idempotency_key = match parsed.idempotency_key {
        Some(k) => match validate_trimmed_str(&k, "idempotencyKey", 1, 128) {
            Ok(v) => Some(v),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let verified_amount = parsed.verified_amount;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            register_manual_deposit_tx(
                conn,
                &RegisterManualDepositArgs {
                    tenant_id: &tenant_id,
                    site_id: &site_id,
                    actor_id: &user.id,
                    sale_id: &sale_id,
                    sale_payment_id: &sale_payment_id,
                    verified_amount,
                    reference: reference.as_deref(),
                    value_date: value_date.as_deref(),
                    note: note.as_deref(),
                    idempotency_key: idempotency_key.as_deref(),
                },
                anchor.as_ref(),
            )
            .map_err(map_err)
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("registerManualDeposit json"),
        ))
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

// ---------------------------------------------------------------------------
// 12. payments.resolveTransferReconciliation
// ---------------------------------------------------------------------------

pub async fn resolve_transfer_reconciliation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "payments.resolveTransferReconciliation",
        RoleGate::ManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ResolveTransferReconciliationInput =
        match parse_required(raw_input, "payments.resolveTransferReconciliation") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let site_id = match validate_trimmed_str(&parsed.site_id, "siteId", 1, 64) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let sale_id = match validate_trimmed_str(&parsed.sale_id, "saleId", 1, 64) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let sale_payment_id =
        match validate_trimmed_str(&parsed.sale_payment_id, "salePaymentId", 1, 64) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    if !TRANSFER_RESOLUTIONS.contains(&parsed.resolution.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid transfer reconciliation resolution",
        )
        .with_zod_field_error("resolution", "Invalid resolution")));
    }
    let note = match validate_trimmed_str(&parsed.note, "note", 3, 500) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let idempotency_key =
        match validate_trimmed_str(&parsed.idempotency_key, "idempotencyKey", 1, 128) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let void_deposit_key = match parsed.void_deposit_key {
        Some(k) => match validate_trimmed_str(&k, "voidDepositKey", 1, 128) {
            Ok(v) => Some(v),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };
    if parsed.resolution == "void_deposit" && void_deposit_key.is_none() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "voidDepositKey is required when voiding a mistyped deposit",
        )
        .with_zod_field_error(
            "voidDepositKey",
            "voidDepositKey is required when voiding a mistyped deposit",
        )));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let resolution = parsed.resolution;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            resolve_transfer_reconciliation_tx(
                conn,
                &ResolveTransferReconciliationArgs {
                    tenant_id: &tenant_id,
                    site_id: &site_id,
                    actor_id: &user.id,
                    sale_id: &sale_id,
                    sale_payment_id: &sale_payment_id,
                    resolution: &resolution,
                    note: &note,
                    idempotency_key: &idempotency_key,
                    void_deposit_key: void_deposit_key.as_deref(),
                },
                anchor.as_ref(),
            )
            .map_err(map_err)
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("resolveTransferReconciliation json"),
        ))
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

// ---------------------------------------------------------------------------
// 13. payments.startPresentation
// ---------------------------------------------------------------------------

pub async fn start_presentation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "payments.startPresentation",
        RoleGate::CashierManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: StartPresentationInput =
        match parse_required(raw_input, "payments.startPresentation") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let site_id = match validate_trimmed_str(&parsed.site_id, "siteId", 1, 64) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let destination_id = match validate_trimmed_str(&parsed.destination_id, "destinationId", 1, 64)
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_positive_amount(parsed.amount, "amount") {
        return ProcedureOutcome::Handled(Err(e));
    }
    let idempotency_key =
        match validate_trimmed_str(&parsed.idempotency_key, "idempotencyKey", 1, 128) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let amount = parsed.amount;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            start_presentation_tx(
                conn,
                &tenant_id,
                &site_id,
                &user.id,
                &destination_id,
                amount,
                &idempotency_key,
                anchor.as_ref(),
            )
            .map_err(map_err)
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("presentation json"),
        ))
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

// ---------------------------------------------------------------------------
// 14. payments.presentation
// ---------------------------------------------------------------------------

pub async fn presentation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "payments.presentation",
        RoleGate::CashierManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: PresentationIdInput = match parse_required(raw_input, "payments.presentation") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let presentation_id =
        match validate_trimmed_str(&parsed.presentation_id, "presentationId", 1, 64) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_presentation(conn, &tenant_id, &presentation_id))
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("presentation json"),
        ))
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

// ---------------------------------------------------------------------------
// 15. payments.openPresentations
// ---------------------------------------------------------------------------

pub async fn open_presentations(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "payments.openPresentations",
        RoleGate::CashierManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: OpenPresentationsInput =
        match parse_required(raw_input, "payments.openPresentations") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let site_id = match validate_trimmed_str(&parsed.site_id, "siteId", 1, 64) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(list_open_presentations(conn, &tenant_id, &site_id)?)
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(rows).expect("openPresentations json"),
        ))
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

// ---------------------------------------------------------------------------
// 16. payments.closePresentation
// ---------------------------------------------------------------------------

pub async fn close_presentation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "payments.closePresentation",
        RoleGate::ManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: ClosePresentationInput =
        match parse_required(raw_input, "payments.closePresentation") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let presentation_id =
        match validate_trimmed_str(&parsed.presentation_id, "presentationId", 1, 64) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let note = match validate_trimmed_str(&parsed.note, "note", 1, 500) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                close_presentation_admin_tx(
                    conn,
                    &tenant_id,
                    &presentation_id,
                    &user.id,
                    &note,
                    anchor.as_ref(),
                )
            })
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("closePresentation json"),
        ))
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

// ---------------------------------------------------------------------------
// 17. payments.linkPresentation
// ---------------------------------------------------------------------------

pub async fn link_presentation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "payments.linkPresentation",
        RoleGate::CashierManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: LinkPresentationInput = match parse_required(raw_input, "payments.linkPresentation")
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let presentation_id =
        match validate_trimmed_str(&parsed.presentation_id, "presentationId", 1, 64) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    let site_id = match validate_trimmed_str(&parsed.site_id, "siteId", 1, 64) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_positive_amount(parsed.amount, "amount") {
        return ProcedureOutcome::Handled(Err(e));
    }
    let sale_id = match validate_trimmed_str(&parsed.sale_id, "saleId", 1, 64) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let sale_payment_id = match parsed.sale_payment_id {
        Some(sp) => match validate_trimmed_str(&sp, "salePaymentId", 1, 64) {
            Ok(v) => Some(v),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let amount = parsed.amount;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            link_presentation_to_sale_tx(
                conn,
                &tenant_id,
                &presentation_id,
                &site_id,
                amount,
                &sale_id,
                sale_payment_id.as_deref(),
                &user.id,
                anchor.as_ref(),
            )
            .map_err(map_err)
        })?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("linkPresentation json"),
        ))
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

// ---------------------------------------------------------------------------
// 18. payments.startWalletCharge
// ---------------------------------------------------------------------------

pub async fn start_wallet_charge_proc(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "payments.startWalletCharge",
        RoleGate::CashierManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: StartWalletChargeInput =
        match parse_required(raw_input, "payments.startWalletCharge") {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };
    if let Err(e) = validate_id_untrimmed(&parsed.site_id, "siteId", 64) {
        return ProcedureOutcome::Handled(Err(e));
    }
    if let Err(e) = validate_positive_amount(parsed.amount, "amount") {
        return ProcedureOutcome::Handled(Err(e));
    }

    let db = state.db.clone();
    let site_id = parsed.site_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let site_ok = db.with_conn(|conn| ensure_tenant_site(conn, &tenant_id, &site_id))?;
        if !site_ok {
            return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
        }
        Ok(ProcedureOutput::ok(
            serde_json::to_value(start_wallet_charge()).expect("walletCharge json"),
        ))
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

// ---------------------------------------------------------------------------
// 19. payments.walletChargeStatus
// ---------------------------------------------------------------------------

pub async fn wallet_charge_status(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "payments.walletChargeStatus",
        RoleGate::CashierManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: WalletChargeIdInput = match parse_required(raw_input, "payments.walletChargeStatus")
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_id_untrimmed(&parsed.charge_id, "chargeId", 64) {
        return ProcedureOutcome::Handled(Err(e));
    }

    let db = state.db.clone();
    let charge_id = parsed.charge_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_wallet_charge_status(conn, &tenant_id, &charge_id))
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("walletChargeStatus json"),
        ))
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

// ---------------------------------------------------------------------------
// 20. payments.cancelWalletCharge
// ---------------------------------------------------------------------------

pub async fn cancel_wallet_charge_proc(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "payments.cancelWalletCharge",
        RoleGate::CashierManagerOrAdmin,
    ) {
        Ok(p) => p,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: WalletChargeIdInput = match parse_required(raw_input, "payments.cancelWalletCharge")
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Err(e) = validate_id_untrimmed(&parsed.charge_id, "chargeId", 64) {
        return ProcedureOutcome::Handled(Err(e));
    }

    let db = state.db.clone();
    let charge_id = parsed.charge_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| cancel_wallet_charge(conn, &tenant_id, &charge_id))
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(
            serde_json::to_value(out).expect("cancelWalletCharge json"),
        ))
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
