//! Payment rail settings procedures (`paymentSettings.{getAll,updateRail}`).

use std::collections::BTreeMap;

use pv_db::js_string_len;
use pv_db::payment_settings::{
    PROVIDER_RAIL_IDS, PaymentSettingsError, get_all_payment_rail_settings,
    update_payment_rail_settings_in_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<String, TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok(tenant_id.to_string())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct UpdateRailInput {
    rail_id: String,
    credentials: BTreeMap<String, Option<String>>,
}

pub async fn get_all(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let tenant_id = match require_admin(state, ctx, "paymentSettings.getAll") {
        Ok(tid) => tid,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rails = db.with_conn(|conn| get_all_payment_rail_settings(conn, &tenant_id))?;
        Ok(ProcedureOutput::ok(json!({ "rails": rails })))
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

pub async fn update_rail(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let tenant_id = match require_admin(state, ctx, "paymentSettings.updateRail") {
        Ok(tid) => tid,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: UpdateRailInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid paymentSettings.updateRail input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "railId and credentials are required",
            )));
        }
    };

    if !PROVIDER_RAIL_IDS.contains(&parsed.rail_id.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid railId: {}", parsed.rail_id),
        )
        .with_zod_field_error("railId", "Invalid payment rail")));
    }

    for (key, val) in &parsed.credentials {
        if key.is_empty() {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Credential key cannot be empty",
            )));
        }
        if let Some(s) = val
            && js_string_len(s) > 2048
        {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Credential value must be at most 2048 characters",
            )));
        }
    }

    let db = state.db.clone();
    let rail_id = parsed.rail_id;
    let patch = parsed.credentials;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let entry = db
            .with_immediate_tx(|tx| {
                update_payment_rail_settings_in_tx(tx, &tenant_id, &rail_id, &patch)
            })
            .map_err(|err| match err {
                PaymentSettingsError::UnknownField {
                    rail_id,
                    unknown_key,
                } => TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Field {unknown_key} is not declared for rail {rail_id}"),
                )
                .with_error_code("PAYMENT_CREDENTIAL_UNKNOWN_FIELD")
                .with_details(json!({ "railId": rail_id, "unknownKey": unknown_key })),
                PaymentSettingsError::InvalidRail { rail_id } => {
                    TrpcError::new(TrpcCode::BadRequest, format!("Invalid railId: {rail_id}"))
                }
                PaymentSettingsError::Db(e) => TrpcError::from(e),
            })?;
        Ok(ProcedureOutput::ok(json!({ "ok": true, "rail": entry })))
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
