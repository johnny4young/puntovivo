//! Tenant register-zone override procedure: `registerZones.set`.

use pv_db::register_zones::{is_switchable_register_zone, set_register_zone_tx};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSetRegisterZoneInput {
    zone_id: String,
    enabled: bool,
}

pub async fn set(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "registerZones.set", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: RawSetRegisterZoneInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid registerZones.set input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid registerZones.set input: input is required",
            )));
        }
    };

    if !is_switchable_register_zone(&parsed.zone_id) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invalid register zone id: {}", parsed.zone_id),
        )));
    }

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let actor_id = user.id;
    let zone_id = parsed.zone_id;
    let enabled = parsed.enabled;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            set_register_zone_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &actor_id,
                &zone_id,
                enabled,
            )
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
