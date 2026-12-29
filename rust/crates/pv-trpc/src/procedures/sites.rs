//! Sites write and location-assignment procedures:
//! `sites.{create,update,listLocationAssignments,replaceLocationAssignments,delete}`.

use pv_db::sites::{
    CreateSiteInput, SiteWriteError, UpdateSiteInput, create_site_tx, delete_site_tx,
    list_site_location_assignments, replace_site_location_assignments_tx, update_site_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_admin_for_site(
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

fn map_site_err(err: SiteWriteError) -> TrpcError {
    match err {
        SiteWriteError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        SiteWriteError::BadRequest {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        SiteWriteError::Db(e) => TrpcError::from(e),
    }
}

fn active_device_id(ctx: &RequestContext) -> Option<String> {
    ctx.bound_device_id
        .clone()
        .or_else(|| ctx.request_device_id.clone())
}

fn default_true() -> bool {
    true
}

fn deserialize_tri_option<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCreateSiteInput {
    company_id: String,
    name: String,
    address: Option<String>,
    phone: Option<String>,
    #[serde(default = "default_true")]
    is_active: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateSiteInput {
    id: String,
    company_id: Option<String>,
    name: Option<String>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    address: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_option")]
    phone: Option<Option<String>>,
    is_active: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawIdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSiteIdInput {
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReplaceSiteLocationsInput {
    site_id: String,
    #[serde(default)]
    location_ids: Vec<String>,
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawCreateSiteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sites.create input: {e}"),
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
    if parsed.company_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Company is required",
        )
        .with_zod_field_error("companyId", "Company is required")));
    }
    if parsed.name.is_empty() || parsed.name.chars().count() > 255 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site name is required",
        )
        .with_zod_field_error("name", "Site name is required")));
    }

    let (_, tenant_id) = match require_admin_for_site(state, ctx, "sites.create", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let input = CreateSiteInput {
        company_id: parsed.company_id,
        name: parsed.name,
        address: parsed.address,
        phone: parsed.phone,
        is_active: parsed.is_active,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| create_site_tx(tx, &tenant_id, device_id.as_deref(), &input))
            .map_err(map_site_err)?;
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
    let parsed: RawUpdateSiteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sites.update input: {e}"),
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
    if let Some(ref cid) = parsed.company_id
        && cid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Company is required",
        )
        .with_zod_field_error("companyId", "Company is required")));
    }
    if let Some(ref name) = parsed.name
        && (name.is_empty() || name.chars().count() > 255)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Site name is required",
        )
        .with_zod_field_error("name", "Site name is required")));
    }

    let (_, tenant_id) = match require_admin_for_site(state, ctx, "sites.update", Some(&parsed.id))
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let input = UpdateSiteInput {
        id: parsed.id,
        company_id: parsed.company_id,
        name: parsed.name,
        address: parsed.address,
        phone: parsed.phone,
        is_active: parsed.is_active,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let row = db
            .with_immediate_tx(|tx| update_site_tx(tx, &tenant_id, device_id.as_deref(), &input))
            .map_err(map_site_err)?;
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

pub async fn list_location_assignments(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawSiteIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sites.listLocationAssignments input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Site is required",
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

    let (_, tenant_id) = match require_admin_for_site(
        state,
        ctx,
        "sites.listLocationAssignments",
        Some(&parsed.site_id),
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| list_site_location_assignments(conn, &tenant_id, &parsed.site_id))
            .map_err(map_site_err)?;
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

pub async fn replace_location_assignments(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawReplaceSiteLocationsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sites.replaceLocationAssignments input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Site is required",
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
    if parsed.location_ids.iter().any(String::is_empty) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Location ID cannot be empty",
        )
        .with_zod_field_error("locationIds", "Location ID cannot be empty")));
    }

    let (_, tenant_id) = match require_admin_for_site(
        state,
        ctx,
        "sites.replaceLocationAssignments",
        Some(&parsed.site_id),
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let site_id = parsed.site_id;
    let location_ids = parsed.location_ids;

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let final_ids = db
            .with_immediate_tx(|tx| {
                replace_site_location_assignments_tx(
                    tx,
                    &tenant_id,
                    device_id.as_deref(),
                    &site_id,
                    &location_ids,
                )
            })
            .map_err(map_site_err)?;
        Ok(ProcedureOutput::ok(json!({
            "success": true,
            "siteId": site_id,
            "locationIds": final_ids,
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

pub async fn delete(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sites.delete input: {e}"),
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

    let (_, tenant_id) = match require_admin_for_site(state, ctx, "sites.delete", Some(&parsed.id))
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let device_id = active_device_id(ctx);
    let id = parsed.id;

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_immediate_tx(|tx| delete_site_tx(tx, &tenant_id, device_id.as_deref(), &id))
            .map_err(map_site_err)?;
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
