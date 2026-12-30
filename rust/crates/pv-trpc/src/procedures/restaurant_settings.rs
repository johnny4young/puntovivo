//! Restaurant settings procedures (`restaurantSettings.{get,update}`), gated on `dine-in`.

use pv_db::modules::is_module_active_for_tenant;
use pv_db::restaurant_settings::{
    SERVICE_CHARGE_RATE_MAX, get_restaurant_settings, write_restaurant_settings_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

fn ensure_dine_in_module(state: &AppState, tenant_id: &str) -> Result<(), TrpcError> {
    let active = state
        .db
        .with_conn(|conn| is_module_active_for_tenant(conn, tenant_id, "dine-in"))?;
    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'dine-in' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "dine-in" })));
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateRestaurantSettingsInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    service_charge_rate: Option<f64>,
}

pub async fn get(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "restaurantSettings.get", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        )));
    }

    let state_clone = state.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        ensure_dine_in_module(&state_clone, &tenant_id)?;
        let out = state_clone
            .db
            .with_conn(|conn| get_restaurant_settings(conn, &tenant_id))?;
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

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "restaurantSettings.update", None)
    {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let state_check = state.clone();
    let tid_check = tenant_id.clone();
    let guard =
        tokio::task::spawn_blocking(move || ensure_dine_in_module(&state_check, &tid_check)).await;
    match guard {
        Ok(Ok(())) => {}
        Ok(Err(err)) => return ProcedureOutcome::Handled(Err(err)),
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                format!("task join: {e}"),
            )));
        }
    }

    let parsed: UpdateRestaurantSettingsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid restaurantSettings.update input: {e}"),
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

    if let Some(rate) = parsed.service_charge_rate {
        if !rate.is_finite() || rate < 0.0 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "serviceChargeRate must be non-negative",
            )
            .with_zod_field_error(
                "serviceChargeRate",
                "serviceChargeRate must be non-negative",
            )));
        }
        if rate > SERVICE_CHARGE_RATE_MAX {
            let msg = format!(
                "serviceChargeRate cannot exceed {}%",
                SERVICE_CHARGE_RATE_MAX as i64
            );
            return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, &msg)
                .with_zod_field_error("serviceChargeRate", &msg)));
        }
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let next = db.with_immediate_tx(|tx| {
            write_restaurant_settings_tx(tx, &tenant_id, parsed.service_charge_rate)
        })?;
        Ok(ProcedureOutput::ok(json!({
            "serviceChargeRate": next.service_charge_rate,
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
