//! Promotions procedures:
//! `promotions.{expiryForLots,list,create,update,transition,activateExpirySuggestion}`.

use chrono::DateTime;
use pv_db::promotions::{
    PromotionError, PromotionRuleInput, activate_expiry_suggestion_tx, create_promotion_tx,
    list_expiry_promotions_for_lots, list_promotions, transition_promotion_tx, update_promotion_tx,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

const PROMOTION_STATUSES: &[&str] = &["draft", "active", "paused", "archived"];
const PROMOTION_RULE_KINDS: &[&str] = &["percentage", "fixed_amount", "nxm"];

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

fn map_promo_err(err: PromotionError) -> TrpcError {
    match err {
        PromotionError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        PromotionError::Conflict {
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
        PromotionError::PreconditionFailed {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code),
        PromotionError::Db(e) => TrpcError::from(e),
    }
}

fn active_device_id(ctx: &RequestContext) -> Option<String> {
    ctx.bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone())
}

fn default_page() -> i64 {
    1
}

fn default_per_page() -> i64 {
    50
}

fn default_rule_kind() -> String {
    "percentage".to_string()
}

fn default_min_qty() -> f64 {
    1.0
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawExpiryForLotsInput {
    lot_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListPromotionsInput {
    #[serde(default = "default_page")]
    page: i64,
    #[serde(default = "default_per_page")]
    per_page: i64,
    status: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawCreatePromotionInput {
    name: String,
    #[serde(default = "default_rule_kind")]
    rule_kind: String,
    discount_pct: Option<f64>,
    discount_amount: Option<f64>,
    buy_quantity: Option<i64>,
    pay_quantity: Option<i64>,
    site_id: Option<String>,
    product_id: Option<String>,
    category_id: Option<String>,
    customer_id: Option<String>,
    #[serde(default = "default_min_qty")]
    min_quantity: f64,
    starts_at: Option<String>,
    ends_at: Option<String>,
    schedule_days: Option<Vec<i64>>,
    schedule_start_time: Option<String>,
    schedule_end_time: Option<String>,
    #[serde(default)]
    priority: i64,
    #[serde(default)]
    combinable: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawUpdatePromotionInput {
    id: String,
    version: i64,
    name: String,
    #[serde(default = "default_rule_kind")]
    rule_kind: String,
    discount_pct: Option<f64>,
    discount_amount: Option<f64>,
    buy_quantity: Option<i64>,
    pay_quantity: Option<i64>,
    site_id: Option<String>,
    product_id: Option<String>,
    category_id: Option<String>,
    customer_id: Option<String>,
    #[serde(default = "default_min_qty")]
    min_quantity: f64,
    starts_at: Option<String>,
    ends_at: Option<String>,
    schedule_days: Option<Vec<i64>>,
    schedule_start_time: Option<String>,
    schedule_end_time: Option<String>,
    #[serde(default)]
    priority: i64,
    #[serde(default)]
    combinable: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawTransitionPromotionInput {
    id: String,
    version: i64,
    status: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawActivateExpirySuggestionInput {
    suggestion_id: String,
}

fn is_valid_hhmm(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    let Ok(hh) = s[0..2].parse::<u8>() else {
        return false;
    };
    let Ok(mm) = s[3..5].parse::<u8>() else {
        return false;
    };
    hh <= 23 && mm <= 59
}

fn validate_rule_input(rule: &PromotionRuleInput) -> Result<(), TrpcError> {
    let name = rule.name.trim();
    if name.is_empty() || name.chars().count() > 120 {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid promotion name")
                .with_zod_field_error("name", "Invalid promotion name"),
        );
    }
    if !PROMOTION_RULE_KINDS.contains(&rule.rule_kind.as_str()) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid ruleKind")
            .with_zod_field_error("ruleKind", "Invalid ruleKind"));
    }
    match rule.rule_kind.as_str() {
        "percentage" => {
            if rule
                .discount_pct
                .is_none_or(|v| !v.is_finite() || v <= 0.0 || v > 100.0)
            {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Percentage promotions require a discount percentage between 0 and 100",
                )
                .with_zod_field_error(
                    "discountPct",
                    "Percentage promotions require a discount percentage between 0 and 100",
                ));
            }
        }
        "fixed_amount" => {
            if rule
                .discount_amount
                .is_none_or(|v| !v.is_finite() || v <= 0.0 || v > 1_000_000_000.0)
            {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Fixed-amount promotions require a positive discount amount",
                )
                .with_zod_field_error(
                    "discountAmount",
                    "Fixed-amount promotions require a positive discount amount",
                ));
            }
        }
        "nxm" => match (rule.buy_quantity, rule.pay_quantity) {
            (Some(buy), Some(pay)) if (2..=100).contains(&buy) && (1..=99).contains(&pay) => {
                if pay >= buy {
                    return Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "Pay quantity must be strictly less than buy quantity",
                    )
                    .with_zod_field_error(
                        "payQuantity",
                        "Pay quantity must be strictly less than buy quantity",
                    ));
                }
            }
            _ => {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "NxM promotions require both buy and pay quantities",
                )
                .with_zod_field_error(
                    "buyQuantity",
                    "NxM promotions require both buy and pay quantities",
                ));
            }
        },
        _ => {}
    }
    if rule.product_id.as_deref().is_some_and(|s| !s.is_empty())
        && rule.category_id.as_deref().is_some_and(|s| !s.is_empty())
    {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Choose a product or a category, not both",
        )
        .with_zod_field_error("categoryId", "Choose a product or a category, not both"));
    }
    if !rule.min_quantity.is_finite() || rule.min_quantity <= 0.0 || rule.min_quantity > 1_000_000.0
    {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid minQuantity")
            .with_zod_field_error("minQuantity", "Invalid minQuantity"));
    }
    if !(-10_000..=10_000).contains(&rule.priority) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid priority")
            .with_zod_field_error("priority", "Invalid priority"));
    }
    if let Some(ref s) = rule.starts_at
        && DateTime::parse_from_rfc3339(s).is_err()
    {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid startsAt")
            .with_zod_field_error("startsAt", "Invalid startsAt"));
    }
    if let Some(ref e) = rule.ends_at
        && DateTime::parse_from_rfc3339(e).is_err()
    {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid endsAt")
            .with_zod_field_error("endsAt", "Invalid endsAt"));
    }
    if let (Some(s), Some(e)) = (&rule.starts_at, &rule.ends_at)
        && let (Ok(sd), Ok(ed)) = (
            DateTime::parse_from_rfc3339(s),
            DateTime::parse_from_rfc3339(e),
        )
        && sd >= ed
    {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "End must be after start")
                .with_zod_field_error("endsAt", "End must be after start"),
        );
    }
    if let Some(ref days) = rule.schedule_days
        && (days.len() > 7 || days.iter().any(|&d| !(0..=6).contains(&d)))
    {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid scheduleDays")
            .with_zod_field_error("scheduleDays", "Invalid scheduleDays"));
    }
    if let Some(ref t) = rule.schedule_start_time
        && !is_valid_hhmm(t)
    {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Use HH:MM 24h format")
            .with_zod_field_error("scheduleStartTime", "Use HH:MM 24h format"));
    }
    if let Some(ref t) = rule.schedule_end_time
        && !is_valid_hhmm(t)
    {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Use HH:MM 24h format")
            .with_zod_field_error("scheduleEndTime", "Use HH:MM 24h format"));
    }
    let has_start = rule.schedule_start_time.is_some();
    let has_end = rule.schedule_end_time.is_some();
    if has_start != has_end {
        let field = if has_start {
            "scheduleEndTime"
        } else {
            "scheduleStartTime"
        };
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Provide both start and end times for a recurring time window",
        )
        .with_zod_field_error(
            field,
            "Provide both start and end times for a recurring time window",
        ));
    }
    if has_start && rule.schedule_start_time == rule.schedule_end_time {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Schedule end time must differ from start time",
        )
        .with_zod_field_error(
            "scheduleEndTime",
            "Schedule end time must differ from start time",
        ));
    }
    Ok(())
}

pub async fn expiry_for_lots(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawExpiryForLotsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid promotions.expiryForLots input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "lotIds is required",
            )));
        }
    };
    if parsed.lot_ids.len() > 200 || parsed.lot_ids.iter().any(String::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid lotIds",
        )));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "promotions.expiryForLots") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_conn(|conn| list_expiry_promotions_for_lots(conn, &tenant_id, &parsed.lot_ids))?;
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

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListPromotionsInput = match raw_input {
        None | Some(Value::Null) => RawListPromotionsInput {
            page: 1,
            per_page: 50,
            status: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid promotions.list input: {e}"),
                )));
            }
        },
    };
    if parsed.page < 1 || !(1..=200).contains(&parsed.per_page) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid pagination bounds",
        )));
    }
    if let Some(ref st) = parsed.status
        && !PROMOTION_STATUSES.contains(&st.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid promotion status",
        )));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "promotions.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_promotions(
                conn,
                &tenant_id,
                parsed.page,
                parsed.per_page,
                parsed.status.as_deref(),
            )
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

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawCreatePromotionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid promotions.create input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    let rule = PromotionRuleInput {
        name: parsed.name,
        rule_kind: parsed.rule_kind,
        discount_pct: parsed.discount_pct,
        discount_amount: parsed.discount_amount,
        buy_quantity: parsed.buy_quantity,
        pay_quantity: parsed.pay_quantity,
        site_id: parsed.site_id,
        product_id: parsed.product_id,
        category_id: parsed.category_id,
        customer_id: parsed.customer_id,
        min_quantity: parsed.min_quantity,
        starts_at: parsed.starts_at,
        ends_at: parsed.ends_at,
        schedule_days: parsed.schedule_days,
        schedule_start_time: parsed.schedule_start_time,
        schedule_end_time: parsed.schedule_end_time,
        priority: parsed.priority,
        combinable: parsed.combinable,
    };
    if let Err(err) = validate_rule_input(&rule) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "promotions.create") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                create_promotion_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    device_id.as_deref(),
                    &rule,
                )
            })
            .map_err(map_promo_err)?;
        let val = serde_json::to_value(row)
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

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpdatePromotionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid promotions.update input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    if parsed.id.is_empty() || parsed.version < 1 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid promotion id or version",
        )));
    }
    let rule = PromotionRuleInput {
        name: parsed.name,
        rule_kind: parsed.rule_kind,
        discount_pct: parsed.discount_pct,
        discount_amount: parsed.discount_amount,
        buy_quantity: parsed.buy_quantity,
        pay_quantity: parsed.pay_quantity,
        site_id: parsed.site_id,
        product_id: parsed.product_id,
        category_id: parsed.category_id,
        customer_id: parsed.customer_id,
        min_quantity: parsed.min_quantity,
        starts_at: parsed.starts_at,
        ends_at: parsed.ends_at,
        schedule_days: parsed.schedule_days,
        schedule_start_time: parsed.schedule_start_time,
        schedule_end_time: parsed.schedule_end_time,
        priority: parsed.priority,
        combinable: parsed.combinable,
    };
    if let Err(err) = validate_rule_input(&rule) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "promotions.update") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                update_promotion_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    device_id.as_deref(),
                    &parsed.id,
                    parsed.version,
                    &rule,
                )
            })
            .map_err(map_promo_err)?;
        let val = serde_json::to_value(row)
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

pub async fn transition(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawTransitionPromotionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid promotions.transition input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Input is required",
            )));
        }
    };
    if parsed.id.is_empty()
        || parsed.version < 1
        || !PROMOTION_STATUSES.contains(&parsed.status.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid promotion transition input",
        )));
    }

    let (user, tenant_id) = match require_manager_or_admin(state, ctx, "promotions.transition") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                transition_promotion_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    device_id.as_deref(),
                    &parsed.id,
                    parsed.version,
                    &parsed.status,
                )
            })
            .map_err(map_promo_err)?;
        let val = serde_json::to_value(row)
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

pub async fn activate_expiry_suggestion(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawActivateExpirySuggestionInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid promotions.activateExpirySuggestion input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "suggestionId is required",
            )));
        }
    };
    if parsed.suggestion_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "suggestionId is required",
        )));
    }

    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "promotions.activateExpirySuggestion") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                activate_expiry_suggestion_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    device_id.as_deref(),
                    &parsed.suggestion_id,
                )
            })
            .map_err(map_promo_err)?;
        let val = serde_json::to_value(row)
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
