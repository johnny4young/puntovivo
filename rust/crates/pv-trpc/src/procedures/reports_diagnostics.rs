//! Operations Center diagnostic procedures:
//! - `reports.diagnostics.preview`
//! - `reports.diagnostics.export`

use chrono::DateTime;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::reports::has_other_active_site;
use pv_db::reports_diagnostics::{export_diagnostics, preview_diagnostics};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::authority::resolve_runtime_summary;
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

async fn require_diagnostics_admin(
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
    let user_owned = user.clone();
    let tid = tenant_id.to_string();
    let db = state.db.clone();
    let tid_check = tid.clone();
    let active = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| is_module_active_for_tenant(conn, &tid_check, "operations-center"))
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, format!("task join: {e}")))??;
    if !active {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Module 'operations-center' is not activated for this tenant",
        )
        .with_error_code("MODULE_NOT_ACTIVATED")
        .with_details(json!({ "moduleId": "operations-center" })));
    }
    Ok((user_owned, tid))
}

fn validate_iso_range(from_date: &str, to_date: &str) -> Result<(), TrpcError> {
    let from_dt = DateTime::parse_from_rfc3339(from_date).map_err(|_| {
        TrpcError::new(TrpcCode::BadRequest, "Invalid fromDate ISO datetime")
            .with_zod_field_error("fromDate", "Invalid datetime")
    })?;
    let to_dt = DateTime::parse_from_rfc3339(to_date).map_err(|_| {
        TrpcError::new(TrpcCode::BadRequest, "Invalid toDate ISO datetime")
            .with_zod_field_error("toDate", "Invalid datetime")
    })?;
    if from_dt > to_dt {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "fromDate must be on or before toDate")
                .with_zod_field_error("toDate", "fromDate must be on or before toDate"),
        );
    }
    Ok(())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticsPreviewInput {
    from_date: String,
    to_date: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DiagnosticsExportInput {
    from_date: String,
    to_date: String,
    #[serde(default)]
    include_outboxes: Option<Vec<String>>,
}

pub async fn preview(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: DiagnosticsPreviewInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.diagnostics.preview input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "fromDate and toDate are required",
            )));
        }
    };
    if let Err(err) = validate_iso_range(&parsed.from_date, &parsed.to_date) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let (_, tenant_id) =
        match require_diagnostics_admin(state, ctx, "reports.diagnostics.preview").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let runtime = resolve_runtime_summary(state);
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        if let Some(ref psid) = paired_site_id
            && db.with_conn(|conn| has_other_active_site(conn, &tenant_id, psid))?
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "A site-paired terminal cannot access tenant-wide operations across other sites",
            )
            .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
        }
        let out = db.with_conn(|conn| {
            preview_diagnostics(
                conn,
                &tenant_id,
                &parsed.from_date,
                &parsed.to_date,
                runtime,
            )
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

pub async fn export(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: DiagnosticsExportInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.diagnostics.export input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "fromDate and toDate are required",
            )));
        }
    };
    if let Err(err) = validate_iso_range(&parsed.from_date, &parsed.to_date) {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Some(ref list) = parsed.include_outboxes {
        if list.len() > 3 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "includeOutboxes can have at most 3 entries",
            )
            .with_zod_field_error(
                "includeOutboxes",
                "includeOutboxes can have at most 3 entries",
            )));
        }
        for item in list {
            if !matches!(item.as_str(), "sync" | "fiscal" | "hardware") {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid outbox name",
                )
                .with_zod_field_error("includeOutboxes", "Invalid outbox name")));
            }
        }
    }

    let (_, tenant_id) =
        match require_diagnostics_admin(state, ctx, "reports.diagnostics.export").await {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let runtime = resolve_runtime_summary(state);
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        if let Some(ref psid) = paired_site_id
            && db.with_conn(|conn| has_other_active_site(conn, &tenant_id, psid))?
        {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "A site-paired terminal cannot access tenant-wide operations across other sites",
            )
            .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
        }
        let out = db.with_conn(|conn| {
            export_diagnostics(
                conn,
                &tenant_id,
                &parsed.from_date,
                &parsed.to_date,
                parsed.include_outboxes.as_deref(),
                runtime,
            )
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
