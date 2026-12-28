//! Module activation procedures: `modules.{list,setActive,applyPreset}`.
//! (`modules.getEffective` lives in `bootstrap.rs`.)

use pv_db::idempotency::complete_command_in_tx;
use pv_db::modules::{
    ModuleWriteError, VERTICAL_PRESET_IDS, apply_module_preset_tx, find_module_descriptor,
    list_modules, set_module_active_tx,
};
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

fn map_module_err(err: ModuleWriteError) -> TrpcError {
    match err {
        ModuleWriteError::BadRequest {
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
        ModuleWriteError::Conflict {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        ModuleWriteError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSetModuleActiveInput {
    module_id: String,
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawApplyPresetInput {
    preset_id: String,
}

pub async fn list(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "modules.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only managers and administrators can perform this action",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| list_modules(conn, &tenant_id, &user.role))?;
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

pub async fn set_active(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawSetModuleActiveInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid modules.setActive input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "moduleId is required",
            )));
        }
    };
    if parsed.module_id.is_empty() || find_module_descriptor(&parsed.module_id).is_none() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid moduleId",
        )
        .with_zod_field_error("moduleId", "Invalid moduleId")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "modules.setActive") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let cmd = match begin_critical_command(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "modules.setActive",
        &raw_for_hash,
    ) {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let module_id = parsed.module_id;
    let enabled = parsed.enabled;
    let cmd_clone = cmd.clone();
    let tenant_clone = tenant_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<Value, TrpcError> {
        db.with_immediate_tx(|tx| -> Result<Value, TrpcError> {
            let out = set_module_active_tx(
                tx,
                anchor.as_ref(),
                &tenant_clone,
                &user.id,
                Some(&cmd_clone.envelope.operation_id),
                &module_id,
                enabled,
            )
            .map_err(map_module_err)?;
            let result = json!(out);
            complete_command_in_tx(
                tx,
                &cmd_clone.lookup(&tenant_clone, "modules.setActive"),
                &cmd_clone.identity(),
                &cmd_clone.reservation_id,
                &cmd_clone.request_hash,
                &result,
            )?;
            Ok(result)
        })
    })
    .await;

    match res {
        Ok(Ok(val)) => {
            finish_critical_command_ok(&state.db, &tenant_id, "modules.setActive", &cmd, &val, &[]);
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            finish_critical_command_err(&state.db, &tenant_id, "modules.setActive", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err(&state.db, &tenant_id, "modules.setActive", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
    }
}

pub async fn apply_preset(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let raw_for_hash = raw_input.clone().unwrap_or(Value::Null);
    let parsed: RawApplyPresetInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid modules.applyPreset input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "presetId is required",
            )));
        }
    };
    if !VERTICAL_PRESET_IDS.contains(&parsed.preset_id.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid presetId",
        )
        .with_zod_field_error("presetId", "Invalid presetId")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "modules.applyPreset") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let cmd = match begin_critical_command(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "modules.applyPreset",
        &raw_for_hash,
    ) {
        Ok(CriticalCommandGate::Cached(v)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(v)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let preset_id = parsed.preset_id;
    let cmd_clone = cmd.clone();
    let tenant_clone = tenant_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<Value, TrpcError> {
        db.with_immediate_tx(|tx| -> Result<Value, TrpcError> {
            let out = apply_module_preset_tx(
                tx,
                anchor.as_ref(),
                &tenant_clone,
                &user.id,
                Some(&cmd_clone.envelope.operation_id),
                &preset_id,
            )
            .map_err(map_module_err)?;
            let result = json!(out);
            complete_command_in_tx(
                tx,
                &cmd_clone.lookup(&tenant_clone, "modules.applyPreset"),
                &cmd_clone.identity(),
                &cmd_clone.reservation_id,
                &cmd_clone.request_hash,
                &result,
            )?;
            Ok(result)
        })
    })
    .await;

    match res {
        Ok(Ok(val)) => {
            finish_critical_command_ok(
                &state.db,
                &tenant_id,
                "modules.applyPreset",
                &cmd,
                &val,
                &[],
            );
            ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)))
        }
        Ok(Err(err)) => {
            finish_critical_command_err(&state.db, &tenant_id, "modules.applyPreset", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
        Err(e) => {
            let err = TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}"));
            finish_critical_command_err(&state.db, &tenant_id, "modules.applyPreset", &cmd, &err);
            ProcedureOutcome::Handled(Err(err))
        }
    }
}
