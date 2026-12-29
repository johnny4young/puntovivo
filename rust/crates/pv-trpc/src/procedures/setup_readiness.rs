//! Setup-readiness procedures:
//! `setupReadiness.{get,vertical,checkout,firstSale}`.

use pv_db::ensure_tenant_site;
use pv_db::setup_readiness::{
    build_checkout_readiness, build_first_sale_readiness, build_setup_readiness,
    build_vertical_readiness,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
    allowed: &[&str],
    msg: &'static str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if !allowed.contains(&user.role.as_str()) {
        return Err(TrpcError::new(TrpcCode::Forbidden, msg));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SiteIdInput {
    site_id: String,
}

pub async fn get(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "setupReadiness.get",
        None,
        &["manager", "admin"],
        "Only managers and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| build_setup_readiness(conn, &tenant_id))?;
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

pub async fn vertical(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "setupReadiness.vertical",
        None,
        &["manager", "admin"],
        "Only managers and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| build_vertical_readiness(conn, &tenant_id))?;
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

pub async fn checkout(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(
        state,
        ctx,
        "setupReadiness.checkout",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: SiteIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid checkout readiness input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid checkout readiness input",
            )));
        }
    };
    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId is required",
        )));
    }
    if let Err(err) = require_tenant(
        &state.db,
        ctx,
        "setupReadiness.checkout",
        Some(&parsed.site_id),
    ) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let site_id = parsed.site_id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(build_checkout_readiness(conn, &tenant_id, &site_id)?)
        })?;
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

pub async fn first_sale(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(
        state,
        ctx,
        "setupReadiness.firstSale",
        None,
        &["cashier", "manager", "admin"],
        "Only cashiers, managers, and administrators can perform this action",
    ) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: SiteIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid firstSale readiness input: {e}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid firstSale readiness input",
            )));
        }
    };
    if parsed.site_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId is required",
        )));
    }
    if let Err(err) = require_tenant(
        &state.db,
        ctx,
        "setupReadiness.firstSale",
        Some(&parsed.site_id),
    ) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let site_id = parsed.site_id;
    let user_id = user.id;
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| -> Result<_, TrpcError> {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(TrpcCode::NotFound, "Site not found"));
            }
            Ok(build_first_sale_readiness(
                conn, &tenant_id, &site_id, &user_id,
            )?)
        })?;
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
