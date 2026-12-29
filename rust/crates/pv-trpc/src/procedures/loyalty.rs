//! Loyalty procedures: `loyalty.{forCustomer,settings,updateSettings,adjust}`.

use pv_db::js_string_len;
use pv_db::loyalty::{
    LoyaltySettings, LoyaltySettingsPatch, LoyaltyWriteError, MAX_POINTS_PER_UNIT,
    adjust_loyalty_points_tx, get_loyalty_for_customer, is_valid_value_per_point,
    resolve_loyalty_settings, write_loyalty_settings_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn default_limit() -> i64 {
    20
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawForCustomerInput {
    customer_id: String,
    #[serde(default = "default_limit")]
    limit: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateSettingsInput {
    enabled: Option<bool>,
    points_per_unit: Option<f64>,
    redemption_enabled: Option<bool>,
    value_per_point: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAdjustInput {
    customer_id: String,
    points: i64,
    note: String,
}

fn map_loyalty_err(err: LoyaltyWriteError) -> TrpcError {
    match err {
        LoyaltyWriteError::NotFound {
            error_code,
            message,
            details,
        } => TrpcError::new(TrpcCode::NotFound, message)
            .with_error_code(error_code)
            .with_details(details),
        LoyaltyWriteError::BadRequest {
            error_code,
            message,
            details,
        } => TrpcError::new(TrpcCode::BadRequest, message)
            .with_error_code(error_code)
            .with_details(details),
        LoyaltyWriteError::Conflict {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        LoyaltyWriteError::Db(e) => TrpcError::from(e),
    }
}

pub async fn for_customer(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "loyalty.forCustomer", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawForCustomerInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid loyalty.forCustomer input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Customer id is required",
            )));
        }
    };

    if parsed.customer_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Customer id is required",
        )));
    }
    if !(1..=50).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 50",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            get_loyalty_for_customer(conn, &tenant_id, &parsed.customer_id, parsed.limit)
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

pub async fn settings(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "loyalty.settings", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "admin" | "manager") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let s = db.with_conn(|conn| resolve_loyalty_settings(conn, &tenant_id))?;
        let defaults = LoyaltySettings::default();
        Ok(ProcedureOutput::ok(json!({
            "enabled": s.enabled,
            "pointsPerUnit": s.points_per_unit,
            "redemptionEnabled": s.redemption_enabled,
            "valuePerPoint": s.value_per_point,
            "defaults": defaults,
        })))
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
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "loyalty.updateSettings", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: RawUpdateSettingsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid loyalty.updateSettings input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid loyalty.updateSettings input: input is required",
            )));
        }
    };

    if let Some(ppu) = parsed.points_per_unit
        && (!ppu.is_finite() || ppu <= 0.0 || ppu > MAX_POINTS_PER_UNIT)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "pointsPerUnit must be positive and at most 100",
        )));
    }
    if let Some(vpp) = parsed.value_per_point
        && !is_valid_value_per_point(vpp)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "valuePerPoint must be between 0.01 and 1000000000",
        )));
    }

    let patch = LoyaltySettingsPatch {
        enabled: parsed.enabled,
        points_per_unit: parsed.points_per_unit,
        redemption_enabled: parsed.redemption_enabled,
        value_per_point: parsed.value_per_point,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| write_loyalty_settings_tx(conn, &tenant_id, &patch))?;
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

pub async fn adjust(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "loyalty.adjust", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: RawAdjustInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid loyalty.adjust input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid loyalty.adjust input: input is required",
            )));
        }
    };

    if parsed.customer_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Customer id is required",
        )));
    }
    if parsed.points == 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "The adjustment cannot be zero",
        )));
    }
    let note = parsed.note.trim().to_string();
    let note_chars = js_string_len(&note);
    if note_chars < 3 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Explain the adjustment",
        )));
    }
    if note_chars > 240 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Note must be at most 240 characters",
        )));
    }

    let db = state.db.clone();
    let actor_id = user.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let points = db
            .with_conn(|conn| {
                adjust_loyalty_points_tx(
                    conn,
                    &tenant_id,
                    &parsed.customer_id,
                    &actor_id,
                    parsed.points,
                    &note,
                )
            })
            .map_err(map_loyalty_err)?;
        Ok(ProcedureOutput::ok(json!({ "points": points })))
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
