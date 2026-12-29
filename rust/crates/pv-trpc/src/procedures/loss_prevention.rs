//! Loss-prevention procedures:
//! `lossPrevention.{getSettings,evaluateCheckout,evaluateShiftAction,listAlerts,acknowledgeAlert,updateSettings}`.

use pv_db::loss_prevention::{
    AlertPolicy, CheckoutItemInput, LossPreventionError, RolePolicies, RolePolicy,
    acknowledge_loss_prevention_alert_tx, evaluate_checkout_loss_prevention,
    evaluate_shift_action_loss_prevention, is_valid_local_time, list_loss_prevention_alerts,
    normalize_whatsapp_recipient, resolve_loss_prevention_settings,
    update_loss_prevention_settings_tx,
};
use pv_db::{ensure_tenant_site, js_string_len};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command, finish_critical_command_err,
    finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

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

fn map_lp_err(err: LossPreventionError) -> TrpcError {
    match err {
        LossPreventionError::BadRequest {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code),
        LossPreventionError::NotFound {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::NotFound, message).with_error_code(error_code),
        LossPreventionError::PreconditionFailed {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code),
        LossPreventionError::Db(e) => TrpcError::from(e),
    }
}

fn default_price_tier() -> u8 {
    1
}

fn default_alerts_limit() -> i64 {
    20
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCheckoutItem {
    product_id: String,
    unit_id: String,
    quantity: f64,
    unit_price: f64,
    discount: f64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawEvaluateCheckoutInput {
    items: Vec<RawCheckoutItem>,
    discount_amount: f64,
    #[serde(default = "default_price_tier")]
    price_tier: u8,
    sale_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
enum RawEvaluateShiftActionInput {
    #[serde(rename_all = "camelCase")]
    SaleRefund { sale_id: String },
    #[serde(rename_all = "camelCase")]
    SaleVoid { sale_id: String },
    #[serde(rename_all = "camelCase")]
    CashDrawerOpen { site_id: String },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawListAlertsInput {
    site_id: String,
    #[serde(default = "default_alerts_limit")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawAcknowledgeAlertInput {
    site_id: String,
    alert_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawUpdateSettingsInput {
    roles: RolePolicies,
    alerts: Option<AlertPolicy>,
}

fn validate_role_policy(p: &RolePolicy) -> Result<(), TrpcError> {
    if !p.max_discount_percent.is_finite() || !(0.0..=100.0).contains(&p.max_discount_percent) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "maxDiscountPercent must be between 0 and 100",
        ));
    }
    if !is_valid_local_time(&p.after_hours_sale.blocked_from)
        || !is_valid_local_time(&p.after_hours_sale.blocked_until)
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "blockedFrom and blockedUntil must use HH:MM format",
        ));
    }
    if p.after_hours_sale.enabled
        && p.after_hours_sale.blocked_from == p.after_hours_sale.blocked_until
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "The blocked sales window must have distinct start and end times",
        ));
    }
    for sp in [&p.shift.refunds, &p.shift.voids] {
        if !(0..=1000).contains(&sp.max_count) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "maxCount must be between 0 and 1000",
            ));
        }
        if !sp.max_amount.is_finite() || !(0.0..=1_000_000_000_000.0).contains(&sp.max_amount) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "maxAmount must be between 0 and 1000000000000",
            ));
        }
    }
    if !(0..=1000).contains(&p.shift.no_sale.max_count) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "noSale maxCount must be between 0 and 1000",
        ));
    }
    if !p.dual_approval.threshold_amount.is_finite()
        || !(0.0..=1_000_000_000_000.0).contains(&p.dual_approval.threshold_amount)
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "dualApproval thresholdAmount must be between 0 and 1000000000000",
        ));
    }
    Ok(())
}

fn validate_alert_policy(alerts: &AlertPolicy) -> Result<(), TrpcError> {
    let trimmed = alerts.whatsapp_handoff.recipient_phone.trim();
    if js_string_len(trimmed) > 32 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "WhatsApp recipient cannot exceed 32 characters",
        ));
    }
    if !trimmed.is_empty() && normalize_whatsapp_recipient(trimmed).is_empty() {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Enter a valid international WhatsApp number",
        ));
    }
    if alerts.whatsapp_handoff.enabled && trimmed.is_empty() {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A WhatsApp recipient is required when handoff is enabled",
        ));
    }
    Ok(())
}

pub async fn get_settings(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "lossPrevention.getSettings",
        None,
        &["admin"],
        "Only administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| resolve_loss_prevention_settings(conn, &tenant_id))?;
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

pub async fn evaluate_checkout(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "lossPrevention.evaluateCheckout",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawEvaluateCheckoutInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid evaluateCheckout input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid evaluateCheckout input",
            )));
        }
    };
    if parsed.items.is_empty()
        || !parsed.discount_amount.is_finite()
        || parsed.discount_amount < 0.0
        || !matches!(parsed.price_tier, 1..=3)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid evaluateCheckout input",
        )));
    }
    let mut items = Vec::with_capacity(parsed.items.len());
    for item in parsed.items {
        if item.product_id.is_empty()
            || !item.quantity.is_finite()
            || item.quantity <= 0.0
            || !item.unit_price.is_finite()
            || item.unit_price < 0.0
            || !item.discount.is_finite()
            || !(0.0..=100.0).contains(&item.discount)
        {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid checkout item",
            )));
        }
        items.push(CheckoutItemInput {
            product_id: item.product_id,
            unit_id: item.unit_id,
            quantity: item.quantity,
            unit_price: item.unit_price,
            discount: item.discount,
        });
    }
    let sale_id = match parsed.sale_id {
        Some(ref s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "saleId cannot be empty",
                )));
            }
            Some(trimmed.to_string())
        }
        None => None,
    };

    let db = state.db.clone();
    let role = user.role;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            evaluate_checkout_loss_prevention(
                conn,
                &tenant_id,
                &role,
                &items,
                parsed.discount_amount,
                parsed.price_tier,
                sale_id.as_deref(),
            )
            .map_err(map_lp_err)
        })?;
        Ok(ProcedureOutput::ok(out))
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

pub async fn evaluate_shift_action(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "lossPrevention.evaluateShiftAction",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawEvaluateShiftActionInput = match raw_input {
        Some(v) => {
            if let Some(obj) = v.as_object()
                && obj.len() != 2
            {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Unexpected fields in evaluateShiftAction input",
                )));
            }
            match serde_json::from_value(v) {
                Ok(p) => p,
                Err(e) => {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        format!("Invalid evaluateShiftAction input: {e}"),
                    )));
                }
            }
        }
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid evaluateShiftAction input",
            )));
        }
    };

    let (action, requested_site_id, sale_id, check_site_exists) = match parsed {
        RawEvaluateShiftActionInput::CashDrawerOpen { site_id } => {
            let trimmed = site_id.trim().to_string();
            if trimmed.is_empty() {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "siteId is required",
                )));
            }
            ("cash_drawer_open", Some(trimmed), None, true)
        }
        RawEvaluateShiftActionInput::SaleRefund { sale_id } => {
            let trimmed = sale_id.trim().to_string();
            if trimmed.is_empty() {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "saleId is required",
                )));
            }
            ("sale_refund", None, Some(trimmed), false)
        }
        RawEvaluateShiftActionInput::SaleVoid { sale_id } => {
            let trimmed = sale_id.trim().to_string();
            if trimmed.is_empty() {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "saleId is required",
                )));
            }
            ("sale_void", None, Some(trimmed), false)
        }
    };

    if let Some(ref sid) = requested_site_id
        && let Err(err) = require_tenant(
            &state.db,
            ctx,
            "lossPrevention.evaluateShiftAction",
            Some(sid),
        )
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let site_id = requested_site_id.or_else(|| ctx.site_id.clone());

    let db = state.db.clone();
    let actor_id = user.id;
    let role = user.role;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<Value, TrpcError> {
            if check_site_exists
                && let Some(ref sid) = site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            evaluate_shift_action_loss_prevention(
                conn,
                &tenant_id,
                site_id.as_deref(),
                &actor_id,
                &role,
                action,
                sale_id.as_deref(),
            )
            .map_err(map_lp_err)
        })?;
        Ok(ProcedureOutput::ok(out))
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

pub async fn list_alerts(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "lossPrevention.listAlerts",
        None,
        &["manager", "admin"],
        "Only administrators and managers can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawListAlertsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid listAlerts input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "siteId is required",
            )));
        }
    };
    let site_id = parsed.site_id.trim().to_string();
    if site_id.is_empty() || !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid listAlerts input",
        )));
    }
    if let Err(err) = require_tenant(&state.db, ctx, "lossPrevention.listAlerts", Some(&site_id)) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(list_loss_prevention_alerts(
                conn,
                &tenant_id,
                &site_id,
                parsed.limit,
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

pub async fn acknowledge_alert(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "lossPrevention.acknowledgeAlert",
        None,
        &["manager", "admin"],
        "Only administrators and managers can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawAcknowledgeAlertInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid acknowledgeAlert input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid acknowledgeAlert input",
            )));
        }
    };
    let site_id = parsed.site_id.trim().to_string();
    let alert_id = parsed.alert_id.trim().to_string();
    if site_id.is_empty() || alert_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId and alertId are required",
        )));
    }
    if let Err(err) = require_tenant(
        &state.db,
        ctx,
        "lossPrevention.acknowledgeAlert",
        Some(&site_id),
    ) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "lossPrevention.acknowledgeAlert",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db.with_conn(|conn| -> Result<Value, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            let lookup = cmd.lookup(&tenant_id, "lossPrevention.acknowledgeAlert");
            let identity = cmd.identity();
            acknowledge_loss_prevention_alert_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &site_id,
                &alert_id,
                &user.id,
                &cmd.envelope.operation_id,
                &lookup,
                &identity,
                &cmd.reservation_id,
                &cmd.request_hash,
            )
            .map_err(map_lp_err)
        });

        match tx_res {
            Ok(val) => {
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "lossPrevention.acknowledgeAlert",
                    &cmd,
                    &val,
                    &[],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "lossPrevention.acknowledgeAlert",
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

pub async fn update_settings(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "lossPrevention.updateSettings",
        None,
        &["admin"],
        "Only administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawUpdateSettingsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid updateSettings input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid updateSettings input",
            )));
        }
    };
    if let Err(err) = validate_role_policy(&parsed.roles.cashier)
        .and_then(|()| validate_role_policy(&parsed.roles.manager))
    {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Some(ref alerts) = parsed.alerts
        && let Err(err) = validate_alert_policy(alerts)
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let ctx_clone = ctx.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let cmd = match begin_critical_command(
            &db,
            &ctx_clone,
            &user,
            &tenant_id,
            "lossPrevention.updateSettings",
            &raw_for_hash,
        )? {
            CriticalCommandGate::Cached(cached) => return Ok(ProcedureOutput::ok(cached)),
            CriticalCommandGate::Proceed(cmd) => cmd,
        };

        let tx_res = db.with_conn(|conn| -> Result<Value, TrpcError> {
            let lookup = cmd.lookup(&tenant_id, "lossPrevention.updateSettings");
            let identity = cmd.identity();
            let after = update_loss_prevention_settings_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &cmd.envelope.operation_id,
                &lookup,
                &identity,
                &cmd.reservation_id,
                &cmd.request_hash,
                &parsed.roles,
                parsed.alerts.as_ref(),
            )?;
            serde_json::to_value(after)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
        });

        match tx_res {
            Ok(val) => {
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "lossPrevention.updateSettings",
                    &cmd,
                    &val,
                    &[],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "lossPrevention.updateSettings",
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
