//! Manager-approval workflow procedures:
//! `managerApprovals.{availableApprovers,mine,queue,request,decideWithPin,cancel}`.

use pv_db::auth::{check_staff_pin, register_staff_pin_failure, register_staff_pin_success};
use pv_db::manager_approvals::{
    CheckoutApprovalContext, CommitDecideArgs, MANAGER_APPROVAL_ACTIONS, ManagerApprovalError,
    ManagerApprovalSummary, RequestApprovalArgs, can_role_approve_action,
    cancel_manager_approval_tx, commit_decide_with_pin_tx, has_approval_push_subscriber,
    list_available_approvers, list_manager_approval_queue, list_own_manager_approvals,
    prepare_decide_with_pin, request_manager_approval_tx,
};
use pv_db::{ensure_tenant_site, js_string_len, now_epoch_ms, now_iso_utc};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};
use crate::security::{
    argon2_slot, dummy_staff_pin_hash_blocking, is_valid_staff_pin, staff_pin_credential,
    verify_password_blocking,
};

const PAYMENT_METHODS: &[&str] = &[
    "cash",
    "card",
    "transfer",
    "credit",
    "loyalty",
    "store_credit",
    "other",
];

fn require_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
    allowed: &[&str],
    msg: &'static str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if !allowed.contains(&user.role.as_str()) {
        return Err(TrpcError::new(TrpcCode::Forbidden, msg));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_approval_err(err: ManagerApprovalError) -> TrpcError {
    match err {
        ManagerApprovalError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        ManagerApprovalError::Forbidden {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Forbidden, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        ManagerApprovalError::NotFound {
            error_code,
            message,
        } => {
            let e = TrpcError::new(TrpcCode::NotFound, message);
            if error_code == "NOT_FOUND" {
                e
            } else {
                e.with_error_code(error_code)
            }
        }
        ManagerApprovalError::Conflict {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        ManagerApprovalError::Unauthorized {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Unauthorized, message).with_error_code(error_code),
        ManagerApprovalError::Db(e) => TrpcError::from(e),
    }
}

fn is_valid_action(action: &str) -> bool {
    MANAGER_APPROVAL_ACTIONS.contains(&action)
}

fn is_valid_currency_code(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase())
}

fn broadcast_operations_invalidated(state: &AppState, tenant_id: &str) {
    state.sse.broadcast(
        "companion.invalidated",
        &json!({
            "scope": "operations",
            "changedAt": now_iso_utc(),
        }),
        tenant_id,
        None,
    );
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AvailableApproversInput {
    action: String,
    request_id: Option<String>,
}

fn default_mine_limit() -> i64 {
    10
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListMineInput {
    #[serde(default = "default_mine_limit")]
    limit: i64,
}

fn default_queue_limit() -> i64 {
    20
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListQueueInput {
    site_id: Option<String>,
    #[serde(default = "default_queue_limit")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawSummaryInput {
    label: String,
    amount: Option<f64>,
    currency_code: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRequestInput {
    action: String,
    reason: String,
    resource_type: String,
    resource_id: Option<String>,
    checkout_context: Option<CheckoutApprovalContext>,
    summary: RawSummaryInput,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawDecideWithPinInput {
    request_id: String,
    approver_id: String,
    pin: String,
    decision: String,
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCancelInput {
    request_id: String,
}

fn validate_checkout_context(ctx: &CheckoutApprovalContext) -> Result<(), TrpcError> {
    if !matches!(ctx.mode.as_str(), "fresh" | "fromDraft") {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid checkout mode",
        ));
    }
    let has_sale_id = ctx.sale_id.as_deref().is_some();
    if (ctx.mode == "fromDraft") != has_sale_id {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Draft checkout mode requires a sale ID",
        ));
    }
    if ctx.sale_id.as_deref().is_some_and(str::is_empty) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "saleId must not be empty",
        ));
    }
    if ctx.customer_id.as_deref().is_some_and(str::is_empty) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "customerId must not be empty",
        ));
    }
    if ctx.items.is_empty() || ctx.items.len() > 200 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Checkout items must contain between 1 and 200 entries",
        ));
    }
    for item in &ctx.items {
        if item.product_id.is_empty()
            || !item.quantity.is_finite()
            || item.quantity <= 0.0
            || !item.unit_price.is_finite()
            || item.unit_price < 0.0
            || !item.discount.is_finite()
            || !(0.0..=100.0).contains(&item.discount)
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid checkout approval item",
            ));
        }
    }
    if !PAYMENT_METHODS.contains(&ctx.payment_method.as_str()) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid paymentMethod",
        ));
    }
    if ctx.payments.len() > 20 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Checkout payments cannot exceed 20 entries",
        ));
    }
    for payment in &ctx.payments {
        if !PAYMENT_METHODS.contains(&payment.method.as_str())
            || !payment.amount.is_finite()
            || payment.amount < 0.0
            || payment.loyalty_points.is_some_and(|p| p <= 0)
        {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid checkout approval payment",
            ));
        }
    }
    if ctx
        .amount_received
        .is_some_and(|v| !v.is_finite() || v < 0.0)
        || !ctx.discount_amount.is_finite()
        || ctx.discount_amount < 0.0
        || !ctx.total.is_finite()
        || ctx.total < 0.0
        || !ctx.credit_amount.is_finite()
        || ctx.credit_amount < 0.0
        || !ctx.tip_amount.is_finite()
        || ctx.tip_amount < 0.0
        || !ctx.service_charge_amount.is_finite()
        || ctx.service_charge_amount < 0.0
        || !is_valid_currency_code(ctx.currency_code.trim())
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid checkout approval totals or currencyCode",
        ));
    }
    Ok(())
}

pub async fn available_approvers(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "managerApprovals.availableApprovers",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: AvailableApproversInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid availableApprovers input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid availableApprovers input",
            )));
        }
    };
    if !is_valid_action(&parsed.action) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid manager approval action",
        )));
    }
    let request_id = match parsed.request_id {
        Some(id) => {
            let trimmed = id.trim().to_string();
            if trimmed.is_empty() {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "requestId must not be empty",
                )));
            }
            Some(trimmed)
        }
        None => None,
    };

    let db = state.db.clone();
    let action = parsed.action;
    let requester_id = user.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                list_available_approvers(
                    conn,
                    &tenant_id,
                    &requester_id,
                    &action,
                    request_id.as_deref(),
                )
            })
            .map_err(map_approval_err)?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn mine(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "managerApprovals.mine",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let limit = match raw_input {
        None | Some(Value::Null) => default_mine_limit(),
        Some(v) => match serde_json::from_value::<ListMineInput>(v) {
            Ok(p) if (1..=20).contains(&p.limit) => p.limit,
            Ok(_) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "limit must be between 1 and 20",
                )));
            }
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid mine input: {e}"),
                )));
            }
        },
    };

    let db = state.db.clone();
    let requester_id = user.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| list_own_manager_approvals(conn, &tenant_id, &requester_id, limit))?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn queue(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "managerApprovals.queue",
        None,
        &["manager", "admin"],
        "Only managers and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: ListQueueInput = match raw_input {
        None | Some(Value::Null) => ListQueueInput {
            site_id: None,
            limit: default_queue_limit(),
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid queue input: {e}"),
                )));
            }
        },
    };
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        )));
    }
    let site_id = match parsed.site_id {
        Some(sid) => {
            let trimmed = sid.trim().to_string();
            if trimmed.is_empty() {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "siteId must not be empty",
                )));
            }
            Some(trimmed)
        }
        None => None,
    };
    if let Some(ref sid) = site_id
        && let Err(err) = require_tenant(&state.db, ctx, "managerApprovals.queue", Some(sid))
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let approver_id = user.id;
    let approver_role = user.role;
    let limit = parsed.limit;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(list_manager_approval_queue(
                conn,
                &tenant_id,
                &approver_id,
                &approver_role,
                site_id.as_deref(),
                limit,
            )?)
        })?;
        Ok(ProcedureOutput::ok(serde_json::to_value(out).map_err(
            |e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()),
        )?))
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

pub async fn request(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "managerApprovals.request",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawRequestInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid request input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid request input",
            )));
        }
    };

    if !is_valid_action(&parsed.action) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid manager approval action",
        )));
    }
    let reason = parsed.reason.trim().to_string();
    if js_string_len(&reason) < 3 || js_string_len(&reason) > 500 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A reason is required",
        )));
    }
    let resource_type = parsed.resource_type.trim().to_string();
    if resource_type.is_empty() || js_string_len(&resource_type) > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "resourceType must be 1..=64 characters",
        )));
    }
    let resource_id = match parsed.resource_id {
        Some(id) => {
            let trimmed = id.trim().to_string();
            if trimmed.is_empty() || js_string_len(&trimmed) > 255 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "resourceId must be 1..=255 characters",
                )));
            }
            Some(trimmed)
        }
        None => None,
    };

    // Validate summary
    let summary_label = parsed.summary.label.trim().to_string();
    if summary_label.is_empty() || js_string_len(&summary_label) > 160 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A request label is required",
        )));
    }
    if parsed.summary.amount.is_some() != parsed.summary.currency_code.is_some() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Amount and currency code must be supplied together",
        )));
    }
    if parsed
        .summary
        .amount
        .is_some_and(|a| !a.is_finite() || a < 0.0)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "summary.amount must be a non-negative finite number",
        )));
    }
    let summary_currency = match parsed.summary.currency_code {
        Some(c) => {
            let trimmed = c.trim().to_string();
            if !is_valid_currency_code(&trimmed) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "summary.currencyCode must be a 3-letter ISO code",
                )));
            }
            Some(trimmed)
        }
        None => None,
    };
    let summary = ManagerApprovalSummary {
        label: summary_label,
        amount: parsed.summary.amount,
        currency_code: summary_currency,
    };

    // Cross-field validation matching requestManagerApprovalInput.superRefine
    if (resource_type == "sale_checkout") != parsed.checkout_context.is_some() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Checkout approvals require a checkout context",
        )));
    }
    if let Some(ref cc) = parsed.checkout_context
        && let Err(err) = validate_checkout_context(cc)
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if matches!(
        parsed.action.as_str(),
        "sale_void" | "sale_refund" | "sale_discard"
    ) && (resource_type != "sale" || resource_id.is_none())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Sale approvals require a sale resource ID",
        )));
    }
    if parsed.action == "cash_drawer_open" && (resource_type != "site" || resource_id.is_none()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Drawer approvals require a site resource ID",
        )));
    }

    let needs_push = state
        .db
        .with_conn(|conn| has_approval_push_subscriber(conn, &tenant_id, &user.id));
    match needs_push {
        Ok(true) => return ProcedureOutcome::FallbackToFastify,
        Ok(false) => {}
        Err(err) => return ProcedureOutcome::Handled(Err(TrpcError::from(err))),
    }

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();
    let user_clone = user.clone();
    let tenant_for_sse = tenant_id.clone();
    let action = parsed.action;
    let checkout_context = parsed.checkout_context;

    let res = tokio::task::spawn_blocking(move || -> Result<(ProcedureOutput, bool), TrpcError> {
        let active = match begin_critical_command(
            &db,
            &ctx_clone,
            &user_clone,
            &tenant_id,
            "managerApprovals.request",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(v) => return Ok((ProcedureOutput::ok(v), false)),
            CriticalCommandGate::Proceed(a) => a,
        };

        let Some(site_id) = ctx_clone
            .site_id
            .as_deref()
            .filter(|s| !s.trim().is_empty())
        else {
            let err = TrpcError::new(
                TrpcCode::BadRequest,
                "Manager approval requires an active site",
            )
            .with_error_code("MANAGER_APPROVAL_SITE_REQUIRED");
            finish_critical_command_err(&db, &tenant_id, "managerApprovals.request", &active, &err);
            return Err(err);
        };

        let result = db
            .with_conn(|conn| {
                request_manager_approval_tx(
                    conn,
                    anchor_key.as_ref(),
                    RequestApprovalArgs {
                        tenant_id: &tenant_id,
                        site_id,
                        requester_id: &user_clone.id,
                        requester_role: &user_clone.role,
                        device_id: &active.device_id,
                        idempotency_key: Some(&active.envelope.idempotency_key),
                        operation_id: Some(&active.envelope.operation_id),
                        action: &action,
                        reason: &reason,
                        resource_type: &resource_type,
                        resource_id: resource_id.as_deref(),
                        checkout_context,
                        summary,
                    },
                )
            })
            .map_err(map_approval_err);

        match result {
            Ok((presented, created_new)) => {
                let val = serde_json::to_value(&presented)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "managerApprovals.request",
                    &active,
                    &val,
                    &[],
                );
                Ok((ProcedureOutput::ok(val), created_new))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "managerApprovals.request",
                    &active,
                    &err,
                );
                Err(err)
            }
        }
    })
    .await;

    match res {
        Ok(Ok((out, created_new))) => {
            if created_new {
                broadcast_operations_invalidated(state, &tenant_for_sse);
            }
            ProcedureOutcome::Handled(Ok(out))
        }
        Ok(Err(err)) => ProcedureOutcome::Handled(Err(err)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn decide_with_pin(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "managerApprovals.decideWithPin",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawDecideWithPinInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid decideWithPin input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid decideWithPin input",
            )));
        }
    };

    let request_id = parsed.request_id.trim().to_string();
    let approver_id = parsed.approver_id.trim().to_string();
    let pin = parsed.pin;
    let decision = parsed.decision;
    let reason = parsed
        .reason
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty());

    if request_id.is_empty() || approver_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "requestId and approverId are required",
        )));
    }
    if !is_valid_staff_pin(&pin) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Staff PIN must contain exactly 6 digits",
        )));
    }
    if !matches!(decision.as_str(), "approved" | "rejected") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "decision must be approved or rejected",
        )));
    }
    if let Some(ref r) = reason
        && js_string_len(r) > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "reason cannot exceed 500 characters",
        )));
    }
    if decision == "rejected" && reason.is_none() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A rejection reason is required",
        )));
    }

    // Phase 1: reserve critical command + check request state + rate limits + load approver.
    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let user_clone = user.clone();
    let tenant_p1 = tenant_id.clone();
    let req_id_p1 = request_id.clone();
    let app_id_p1 = approver_id.clone();

    enum Phase1 {
        Cached(Value),
        Ready {
            active: Box<crate::envelope::ActiveCommand>,
            eligible: bool,
            approver_name: Option<String>,
            approver_role: Option<String>,
            stored_pin_hash: Option<String>,
        },
    }

    let phase1 = tokio::task::spawn_blocking(move || -> Result<Phase1, TrpcError> {
        let active = match begin_critical_command(
            &db,
            &ctx_clone,
            &user_clone,
            &tenant_p1,
            "managerApprovals.decideWithPin",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(v) => return Ok(Phase1::Cached(v)),
            CriticalCommandGate::Proceed(a) => a,
        };

        let prep = db.with_conn(|conn| {
            let (request, approver) =
                prepare_decide_with_pin(conn, &tenant_p1, &req_id_p1, &app_id_p1)
                    .map_err(map_approval_err)?;
            if let Some(rl) =
                check_staff_pin(conn, &tenant_p1, &user_clone.id, &app_id_p1, now_epoch_ms())?
            {
                return Err(TrpcError::new(
                    TrpcCode::TooManyRequests,
                    format!(
                        "Too many credential attempts. Try again in {} seconds.",
                        rl.seconds_until_reset
                    ),
                )
                .with_error_code("AUTH_RATE_LIMIT_EXCEEDED")
                .with_details(json!({
                    "kind": rl.kind,
                    "max": rl.max,
                    "secondsUntilReset": rl.seconds_until_reset,
                })));
            }
            Ok((request, approver))
        });

        match prep {
            Ok((request, approver)) => {
                let actor_can_present =
                    user_clone.id == request.requester_id || user_clone.id == app_id_p1;
                let eligible = actor_can_present
                    && approver.as_ref().is_some_and(|a| {
                        a.id != request.requester_id
                            && !request
                                .approval_evidence
                                .iter()
                                .any(|ev| ev.approver_id == a.id)
                            && can_role_approve_action(&a.role, &request.action)
                    });
                let (approver_name, approver_role, stored_pin_hash) = match approver {
                    Some(a) => (Some(a.name), Some(a.role), a.staff_pin_hash),
                    None => (None, None, None),
                };
                Ok(Phase1::Ready {
                    active: Box::new(active),
                    eligible,
                    approver_name,
                    approver_role,
                    stored_pin_hash,
                })
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_p1,
                    "managerApprovals.decideWithPin",
                    &active,
                    &err,
                );
                Err(err)
            }
        }
    })
    .await;

    let (active, eligible, approver_name, approver_role, stored_pin_hash) = match phase1 {
        Ok(Ok(Phase1::Cached(v))) => return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v))),
        Ok(Ok(Phase1::Ready {
            active,
            eligible,
            approver_name,
            approver_role,
            stored_pin_hash,
        })) => (
            *active,
            eligible,
            approver_name,
            approver_role,
            stored_pin_hash,
        ),
        Ok(Err(err)) => return ProcedureOutcome::Handled(Err(err)),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    };

    // Phase 2: warm the dummy hash BEFORE acquiring an Argon2 slot to prevent
    // cold-start semaphore deadlock and timing leaks, then re-check rate limits
    // once the slot is acquired to stop concurrent bursts from bypassing lockout.
    let dummy_hash = match tokio::task::spawn_blocking(dummy_staff_pin_hash_blocking).await {
        Ok(h) => h,
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            let db_err = state.db.clone();
            let tid = tenant_id.clone();
            let act = active.clone();
            let err_c = err.clone();
            let _ = tokio::task::spawn_blocking(move || {
                finish_critical_command_err(
                    &db_err,
                    &tid,
                    "managerApprovals.decideWithPin",
                    &act,
                    &err_c,
                );
            })
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let slot = argon2_slot().await;
    let credential = staff_pin_credential(&pin);
    let verify_hash = if eligible {
        stored_pin_hash.clone()
    } else {
        None
    };
    let db_p2 = state.db.clone();
    let tenant_p2 = tenant_id.clone();
    let actor_id_p2 = user.id.clone();
    let approver_id_p2 = approver_id.clone();
    let active_p2 = active.clone();
    let has_stored_pin = stored_pin_hash.is_some();
    let verified = match tokio::task::spawn_blocking(move || -> Result<(), TrpcError> {
        let rate_check = db_p2.with_conn(|conn| {
            check_staff_pin(
                conn,
                &tenant_p2,
                &actor_id_p2,
                &approver_id_p2,
                now_epoch_ms(),
            )
        });
        match rate_check {
            Ok(Some(rl)) => {
                let err = TrpcError::new(
                    TrpcCode::TooManyRequests,
                    format!(
                        "Too many credential attempts. Try again in {} seconds.",
                        rl.seconds_until_reset
                    ),
                )
                .with_error_code("AUTH_RATE_LIMIT_EXCEEDED")
                .with_details(json!({
                    "kind": rl.kind,
                    "max": rl.max,
                    "secondsUntilReset": rl.seconds_until_reset,
                }));
                finish_critical_command_err(
                    &db_p2,
                    &tenant_p2,
                    "managerApprovals.decideWithPin",
                    &active_p2,
                    &err,
                );
                return Err(err);
            }
            Err(e) => {
                let err = TrpcError::from(e);
                finish_critical_command_err(
                    &db_p2,
                    &tenant_p2,
                    "managerApprovals.decideWithPin",
                    &active_p2,
                    &err,
                );
                return Err(err);
            }
            Ok(None) => {}
        }
        let hash_ref = verify_hash.as_deref().unwrap_or(dummy_hash);
        let pin_matches = verify_password_blocking(&slot, hash_ref, &credential);
        if !eligible || !has_stored_pin || !pin_matches {
            // Persist the failed attempt before releasing `slot` so queued burst
            // requests observe the updated lockout count immediately.
            let recorded = db_p2.with_conn(|conn| {
                register_staff_pin_failure(
                    conn,
                    &tenant_p2,
                    &actor_id_p2,
                    &approver_id_p2,
                    now_epoch_ms(),
                )
            });
            let err = match recorded {
                Ok(()) => TrpcError::new(TrpcCode::Unauthorized, "Approver or PIN is invalid")
                    .with_error_code("MANAGER_APPROVAL_PIN_INVALID"),
                Err(e) => TrpcError::from(e),
            };
            finish_critical_command_err(
                &db_p2,
                &tenant_p2,
                "managerApprovals.decideWithPin",
                &active_p2,
                &err,
            );
            return Err(err);
        }
        Ok(())
    })
    .await
    {
        Ok(res) => res,
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            let db_err = state.db.clone();
            let tid = tenant_id.clone();
            let act = active.clone();
            let err_c = err.clone();
            let _ = tokio::task::spawn_blocking(move || {
                finish_critical_command_err(
                    &db_err,
                    &tid,
                    "managerApprovals.decideWithPin",
                    &act,
                    &err_c,
                );
            })
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };
    if let Err(err) = verified {
        return ProcedureOutcome::Handled(Err(err));
    }

    // Phase 3: commit decision transaction + clear target rate bucket.
    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let tenant_for_sse = tenant_id.clone();
    let session_actor_id = user.id;

    let phase3 = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let app_name = approver_name.as_deref().unwrap_or("");
        let app_role = approver_role.as_deref().unwrap_or("manager");

        let committed = db.with_conn(|conn| {
            if let Some(rl) = check_staff_pin(
                conn,
                &tenant_id,
                &session_actor_id,
                &approver_id,
                now_epoch_ms(),
            )? {
                return Err(TrpcError::new(
                    TrpcCode::TooManyRequests,
                    format!(
                        "Too many credential attempts. Try again in {} seconds.",
                        rl.seconds_until_reset
                    ),
                )
                .with_error_code("AUTH_RATE_LIMIT_EXCEEDED")
                .with_details(json!({
                    "kind": rl.kind,
                    "max": rl.max,
                    "secondsUntilReset": rl.seconds_until_reset,
                })));
            }
            let resp = commit_decide_with_pin_tx(
                conn,
                anchor_key.as_ref(),
                CommitDecideArgs {
                    tenant_id: &tenant_id,
                    request_id: &request_id,
                    session_actor_id: &session_actor_id,
                    approver_id: &approver_id,
                    approver_name: app_name,
                    approver_role: app_role,
                    decision: &decision,
                    reason: reason.as_deref(),
                    device_id: Some(&active.device_id),
                    idempotency_key: Some(&active.envelope.idempotency_key),
                    operation_id: Some(&active.envelope.operation_id),
                },
            )
            .map_err(map_approval_err)?;
            let _ = register_staff_pin_success(conn, &tenant_id, &approver_id);
            Ok(resp)
        });

        match committed {
            Ok(resp) => {
                let val = serde_json::to_value(&resp)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "managerApprovals.decideWithPin",
                    &active,
                    &val,
                    &[],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "managerApprovals.decideWithPin",
                    &active,
                    &err,
                );
                Err(err)
            }
        }
    })
    .await;

    match phase3 {
        Ok(Ok(out)) => {
            broadcast_operations_invalidated(state, &tenant_for_sse);
            ProcedureOutcome::Handled(Ok(out))
        }
        Ok(Err(err)) => ProcedureOutcome::Handled(Err(err)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}

pub async fn cancel(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "managerApprovals.cancel",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawCancelInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid cancel input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid cancel input",
            )));
        }
    };
    let request_id = parsed.request_id.trim().to_string();
    if request_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "requestId is required",
        )));
    }

    let db = state.db.clone();
    let anchor_key = state.audit_anchor.clone();
    let ctx_clone = ctx.clone();
    let user_clone = user.clone();
    let tenant_for_sse = tenant_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<(ProcedureOutput, bool), TrpcError> {
        let active = match begin_critical_command(
            &db,
            &ctx_clone,
            &user_clone,
            &tenant_id,
            "managerApprovals.cancel",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(v) => return Ok((ProcedureOutput::ok(v), false)),
            CriticalCommandGate::Proceed(a) => a,
        };

        let result = db
            .with_conn(|conn| {
                cancel_manager_approval_tx(
                    conn,
                    anchor_key.as_ref(),
                    &tenant_id,
                    &user_clone.id,
                    &request_id,
                    Some(&active.device_id),
                    Some(&active.envelope.idempotency_key),
                    Some(&active.envelope.operation_id),
                )
            })
            .map_err(map_approval_err);

        match result {
            Ok(presented) => {
                let val = serde_json::to_value(&presented)
                    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "managerApprovals.cancel",
                    &active,
                    &val,
                    &[],
                );
                Ok((ProcedureOutput::ok(val), true))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "managerApprovals.cancel",
                    &active,
                    &err,
                );
                Err(err)
            }
        }
    })
    .await;

    match res {
        Ok(Ok((out, cancelled))) => {
            if cancelled {
                broadcast_operations_invalidated(state, &tenant_for_sse);
            }
            ProcedureOutcome::Handled(Ok(out))
        }
        Ok(Err(err)) => ProcedureOutcome::Handled(Err(err)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
