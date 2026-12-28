//! Dashboard summary procedure (`dashboard.summary`).

use pv_db::dashboard::{DashboardError, get_dashboard_summary};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

// ============================================================================
// dashboard.summary
// ============================================================================

pub async fn dashboard_summary(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "dashboard.summary", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "admin" | "manager" | "viewer") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators, managers, and viewers can view dashboard summaries",
        )));
    }

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| get_dashboard_summary(conn, &tenant_id, paired_site_id.as_deref()))
            .map_err(|err| match err {
                DashboardError::TenantTimezoneInvalid => TrpcError::new(
                    TrpcCode::PreconditionFailed,
                    "Tenant business timezone is unsupported",
                )
                .with_error_code("TENANT_TIMEZONE_INVALID"),
                DashboardError::Db(e) => TrpcError::from(e),
            })?;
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
