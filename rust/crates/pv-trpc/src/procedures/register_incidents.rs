//! Till register-incident procedures:
//! `registerIncidents.{report,productStock,latestToday,listOpen,resolve}`.

use pv_db::register_incidents::{
    REGISTER_INCIDENT_KINDS, REGISTER_INCIDENT_REASONS, RegisterIncidentError,
    ReportRegisterIncidentInput, get_latest_register_incident_today, get_product_site_stock,
    list_open_register_incidents, report_register_incident_tx, resolve_register_incident_tx,
};
use pv_db::{ensure_tenant_site, js_string_len};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_sales_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "cashier" | "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only cashiers, managers, and administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn active_site(ctx: &RequestContext) -> Result<String, TrpcError> {
    ctx.site_id
        .clone()
        .ok_or_else(|| TrpcError::new(TrpcCode::BadRequest, "Select an active site first"))
}

fn map_err(err: RegisterIncidentError) -> TrpcError {
    match err {
        RegisterIncidentError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        RegisterIncidentError::BadRequest(msg) => TrpcError::new(TrpcCode::BadRequest, msg),
        RegisterIncidentError::PreconditionFailed {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::PreconditionFailed, message).with_error_code(error_code),
        RegisterIncidentError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReportInput {
    kind: String,
    product_id: Option<String>,
    reason: Option<String>,
    shelf_price: Option<f64>,
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProductStockInput {
    product_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListOpenInput {
    site_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawResolveInput {
    id: String,
    note: Option<String>,
}

pub async fn report(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_sales_role(state, ctx, "registerIncidents.report") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let site_id = match active_site(ctx) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawReportInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid registerIncidents.report input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid registerIncidents.report input",
            )));
        }
    };

    if !REGISTER_INCIDENT_KINDS.contains(&parsed.kind.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid incident kind",
        )));
    }
    if let Some(ref pid) = parsed.product_id
        && (pid.is_empty() || js_string_len(pid) > 64)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid productId",
        )));
    }
    if let Some(ref reason) = parsed.reason
        && !REGISTER_INCIDENT_REASONS.contains(&reason.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid incident reason",
        )));
    }
    if let Some(sp) = parsed.shelf_price
        && (!sp.is_finite() || sp < 0.0 || sp > 1_000_000_000.0)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid shelfPrice",
        )));
    }
    if parsed.kind == "price_mismatch" && parsed.shelf_price.is_none() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A price mismatch needs the shelf price",
        )));
    }
    if let Some(ref note) = parsed.note
        && js_string_len(note) > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Note cannot exceed 500 characters",
        )));
    }

    let input = ReportRegisterIncidentInput {
        kind: parsed.kind,
        product_id: parsed.product_id,
        reason: parsed.reason,
        shelf_price: parsed.shelf_price,
        note: parsed.note,
    };
    let db = state.db.clone();
    let user_id = user.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let id = db
            .with_conn(|conn| {
                report_register_incident_tx(conn, &tenant_id, &site_id, &user_id, &input)
            })
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(json!({ "id": id })))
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

pub async fn product_stock(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_sales_role(state, ctx, "registerIncidents.productStock") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let site_id = match active_site(ctx) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RawProductStockInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid productStock input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "productId is required",
            )));
        }
    };
    if parsed.product_id.is_empty() || js_string_len(&parsed.product_id) > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid productId",
        )));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                get_product_site_stock(conn, &tenant_id, &site_id, &parsed.product_id)
            })
            .map_err(map_err)?;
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

pub async fn latest_today(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_sales_role(state, ctx, "registerIncidents.latestToday") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let site_id = match active_site(ctx) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_latest_register_incident_today(conn, &tenant_id, &site_id))
            .map_err(map_err)?;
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

pub async fn list_open(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "registerIncidents.listOpen", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let parsed: RawListOpenInput = match raw_input {
        None | Some(Value::Null) => RawListOpenInput { site_id: None },
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid listOpen input: {e}"),
                )));
            }
        },
    };
    if let Some(ref sid) = parsed.site_id
        && (sid.is_empty() || js_string_len(sid) > 64)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid siteId",
        )));
    }
    if let Some(ref sid) = parsed.site_id
        && let Err(err) = require_tenant(&state.db, ctx, "registerIncidents.listOpen", Some(sid))
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items = db.with_conn(|conn| -> Result<_, TrpcError> {
            if let Some(ref sid) = parsed.site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(list_open_register_incidents(
                conn,
                &tenant_id,
                parsed.site_id.as_deref(),
            )?)
        })?;
        Ok(ProcedureOutput::ok(serde_json::to_value(items).map_err(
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

pub async fn resolve(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "registerIncidents.resolve", None) {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
    let parsed: RawResolveInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid resolve input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "id is required",
            )));
        }
    };
    if parsed.id.is_empty() || js_string_len(&parsed.id) > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, "Invalid id")));
    }
    if let Some(ref note) = parsed.note
        && js_string_len(note) > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Note cannot exceed 500 characters",
        )));
    }

    let db = state.db.clone();
    let user_id = user.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let id = db
            .with_conn(|conn| {
                resolve_register_incident_tx(
                    conn,
                    &tenant_id,
                    &user_id,
                    &parsed.id,
                    parsed.note.as_deref(),
                )
            })
            .map_err(map_err)?;
        Ok(ProcedureOutput::ok(json!({ "id": id })))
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
