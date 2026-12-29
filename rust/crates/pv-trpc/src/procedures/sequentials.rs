//! Document sequentials procedures: `sequentials.{list,upsert,delete}`.

use pv_db::sequentials::{
    ListSequentialsInput, SequentialError, UpsertSequentialInput, delete_sequential_tx,
    list_sequentials, upsert_sequential_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

const DOCUMENT_TYPES: &[&str] = &["sale", "purchase", "order", "quotation"];

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    target_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, target_site_id)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_seq_err(err: SequentialError) -> TrpcError {
    match err {
        SequentialError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        SequentialError::Conflict {
            error_code,
            message,
            details,
        } => TrpcError::new(TrpcCode::Conflict, message)
            .with_error_code(error_code)
            .with_details(details),
        SequentialError::BadRequest {
            error_code,
            message,
            details,
        } => TrpcError::new(TrpcCode::BadRequest, message)
            .with_error_code(error_code)
            .with_details(details),
        SequentialError::Db(e) => TrpcError::from(e),
    }
}

fn active_device_id(ctx: &RequestContext) -> Option<String> {
    ctx.bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone())
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListSequentialsInput {
    site_id: Option<String>,
    document_type: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpsertSequentialInput {
    site_id: String,
    document_type: String,
    prefix: String,
    current_value: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawDeleteSequentialInput {
    id: String,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListSequentialsInput = match raw_input {
        None | Some(Value::Null) => RawListSequentialsInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sequentials.list input: {e}"),
                )));
            }
        },
    };
    if let Some(ref dt) = parsed.document_type
        && !DOCUMENT_TYPES.contains(&dt.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid document type",
        )
        .with_zod_field_error("documentType", "Invalid document type")));
    }

    let (_, tenant_id) = match require_tenant(
        &state.db,
        ctx,
        "sequentials.list",
        parsed.site_id.as_deref().filter(|s| !s.is_empty()),
    ) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListSequentialsInput {
        site_id: parsed.site_id,
        document_type: parsed.document_type,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db
            .with_conn(|conn| list_sequentials(conn, &tenant_id, &input))
            .map_err(map_seq_err)?;
        let val = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({ "items": val })))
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

pub async fn upsert(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpsertSequentialInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sequentials.upsert input: {e}"),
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
    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site is required",
        )
        .with_zod_field_error("siteId", "Site is required")));
    }
    if !DOCUMENT_TYPES.contains(&parsed.document_type.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid document type",
        )
        .with_zod_field_error("documentType", "Invalid document type")));
    }
    if parsed.prefix.chars().count() > 20 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Prefix must be 20 characters or fewer",
        )
        .with_zod_field_error("prefix", "Prefix must be 20 characters or fewer")));
    }
    if let Some(cv) = parsed.current_value
        && cv < 0
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Current value must be zero or greater",
        )
        .with_zod_field_error("currentValue", "Current value must be zero or greater")));
    }

    let (user, tenant_id) =
        match require_admin(state, ctx, "sequentials.upsert", Some(&parsed.site_id)) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let input = UpsertSequentialInput {
        site_id: parsed.site_id,
        document_type: parsed.document_type,
        prefix: parsed.prefix,
        current_value: parsed.current_value,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| {
                upsert_sequential_tx(
                    tx,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    device_id.as_deref(),
                    &input,
                )
            })
            .map_err(map_seq_err)?;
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

pub async fn delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawDeleteSequentialInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sequentials.delete input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }

    let (user, tenant_id) = match require_admin(state, ctx, "sequentials.delete", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let anchor = state.audit_anchor.clone();
    let id = parsed.id;

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_immediate_tx(|tx| {
            delete_sequential_tx(
                tx,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                device_id.as_deref(),
                &id,
            )
        })
        .map_err(map_seq_err)?;
        Ok(ProcedureOutput::ok(json!({ "success": true, "id": id })))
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
