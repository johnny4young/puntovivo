//! Bootstrap read procedures: `sites.list` and `modules.getEffective`.

use pv_db::modules::get_effective_modules;
use pv_db::sites::{ListSitesInput, list_sites};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListSitesInput {
    search: Option<String>,
    is_active: Option<bool>,
    #[serde(default)]
    include_inactive: bool,
}

pub async fn sites_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListSitesInput = match raw_input {
        None | Some(Value::Null) => RawListSitesInput::default(),
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid sites.list input: {err}"),
                )));
            }
        },
    };

    let (_user, tenant_id) = match require_tenant(&state.db, ctx, "sites.list", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let paired_site_id = ctx.paired_site_id.clone();
    let active_site_from_ctx = ctx.site_id.clone();
    let input = ListSitesInput {
        search: parsed.search,
        is_active: parsed.is_active,
        include_inactive: parsed.include_inactive,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let items =
            db.with_conn(|conn| list_sites(conn, &tenant_id, paired_site_id.as_deref(), &input))?;
        let active_site_id = if paired_site_id.is_some() {
            active_site_from_ctx.or_else(|| items.first().map(|s| s.id.clone()))
        } else {
            active_site_from_ctx
        };
        let items_json = serde_json::to_value(items)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))?;
        Ok(ProcedureOutput::ok(json!({
            "items": items_json,
            "activeSiteId": active_site_id,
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

pub async fn modules_get_effective(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_tenant(&state.db, ctx, "modules.getEffective", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let modules = db.with_conn(|conn| get_effective_modules(conn, &tenant_id))?;
        Ok(ProcedureOutput::ok(
            json!({ "modules": Value::Object(modules) }),
        ))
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
