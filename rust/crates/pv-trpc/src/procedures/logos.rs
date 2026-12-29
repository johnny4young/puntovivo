//! Tenant logo catalog procedures (`logos.{list,create,update,delete}`).

use pv_db::companies::is_url_scheme_blocked;
use pv_db::js_string_len;
use pv_db::logos::{LogoWriteError, create_logo_tx, delete_logo_tx, list_logos, update_logo_tx};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

fn default_true() -> bool {
    true
}

fn active_device_id(ctx: &RequestContext) -> Option<String> {
    ctx.bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone())
}

fn validate_safe_image_url(raw: &str) -> Result<(), TrpcError> {
    if url::Url::parse(raw).is_err() {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid image URL")
            .with_zod_field_error("imageUrl", "Invalid image URL"));
    }
    if is_url_scheme_blocked(raw) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "URL scheme not permitted")
                .with_zod_field_error("imageUrl", "URL scheme not permitted"),
        );
    }
    Ok(())
}

fn map_logo_err(err: LogoWriteError) -> TrpcError {
    match err {
        LogoWriteError::NotFound => TrpcError::new(TrpcCode::NotFound, "Logo not found"),
        LogoWriteError::AssignedToCompany => TrpcError::new(
            TrpcCode::BadRequest,
            "Unassign this logo from the company before deleting it.",
        ),
        LogoWriteError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListLogosInput {
    #[serde(default)]
    include_inactive: bool,
    search: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateLogoInput {
    name: String,
    image_url: String,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct UpdateLogoInput {
    id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    image_url: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeleteLogoInput {
    id: String,
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_tenant(&state.db, ctx, "logos.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: ListLogosInput = match raw_input {
        None | Some(Value::Null) => ListLogosInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid logos.list input: {e}"),
                )));
            }
        },
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| {
            list_logos(
                conn,
                &tenant_id,
                parsed.include_inactive,
                parsed.search.as_deref(),
            )
        })?;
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

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "logos.create", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: CreateLogoInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid logos.create input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Logo name is required",
            )
            .with_zod_field_error("name", "Logo name is required")));
        }
    };
    if parsed.name.is_empty() || js_string_len(&parsed.name) > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Logo name is required",
        )
        .with_zod_field_error("name", "Logo name is required")));
    }
    if let Err(err) = validate_safe_image_url(&parsed.image_url) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let device_id = active_device_id(ctx);
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let created = db
            .with_immediate_tx(|tx| {
                create_logo_tx(
                    tx,
                    &tenant_id,
                    device_id.as_deref(),
                    &parsed.name,
                    &parsed.image_url,
                    parsed.is_active,
                )
            })
            .map_err(map_logo_err)?;
        let val = serde_json::to_value(created)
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
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "logos.update", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: UpdateLogoInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid logos.update input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )
            .with_zod_field_error("id", "ID is required")));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }
    if let Some(ref name) = parsed.name
        && (name.is_empty() || js_string_len(name) > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Logo name is required",
        )
        .with_zod_field_error("name", "Logo name is required")));
    }
    if let Some(ref url) = parsed.image_url
        && let Err(err) = validate_safe_image_url(url)
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let device_id = active_device_id(ctx);
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let updated = db
            .with_immediate_tx(|tx| {
                update_logo_tx(
                    tx,
                    &tenant_id,
                    device_id.as_deref(),
                    &parsed.id,
                    parsed.name.as_deref(),
                    parsed.image_url.as_deref(),
                    parsed.is_active,
                )
            })
            .map_err(map_logo_err)?;
        let val = serde_json::to_value(updated)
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
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "logos.delete", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    let parsed: DeleteLogoInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid logos.delete input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "ID is required",
            )
            .with_zod_field_error("id", "ID is required")));
        }
    };
    if parsed.id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "ID is required",
        )
        .with_zod_field_error("id", "ID is required")));
    }

    let device_id = active_device_id(ctx);
    let db = state.db.clone();
    let id = parsed.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_immediate_tx(|tx| delete_logo_tx(tx, &tenant_id, device_id.as_deref(), &id))
            .map_err(map_logo_err)?;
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
