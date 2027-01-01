//! DIAN numbering range procedures (`fiscalNumbering.{list,usage,create,activate,retire,remove}`).

use pv_db::fiscal_numbering::{
    CreateNumberingRangeArgs, FiscalNumberingError, activate_numbering_range_tx,
    create_numbering_range_tx, get_numbering_usage, list_numbering_ranges,
    remove_numbering_range_tx, retire_numbering_range_tx,
};
use pv_db::js_string_len;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_role(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    admin_only: bool,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if admin_only {
        if user.role != "admin" {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                "Only administrators can perform this action",
            ));
        }
    } else if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_err(err: FiscalNumberingError) -> TrpcError {
    match err {
        FiscalNumberingError::NotFound {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(c) = error_code {
                e = e.with_error_code(c);
            }
            e
        }
        FiscalNumberingError::BadRequest {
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
        FiscalNumberingError::Conflict {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code);
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        FiscalNumberingError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct OptionalSiteInput {
    site_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CreateRangeInput {
    site_id: String,
    kind: String,
    resolution_number: String,
    resolution_date: String,
    #[serde(default)]
    prefix: String,
    from_number: i64,
    to_number: i64,
    valid_from: String,
    valid_until: String,
    technical_key: Option<String>,
    environment: String,
    last_issued_number: Option<i64>,
    opening_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RangeIdInput {
    id: String,
}

#[derive(Debug, Deserialize)]
struct RetireRangeInput {
    id: String,
    reason: String,
}

fn parse_optional_site(raw_input: Option<Value>) -> Result<Option<String>, TrpcError> {
    let parsed: OptionalSiteInput = match raw_input {
        None | Some(Value::Null) => OptionalSiteInput::default(),
        Some(v) => serde_json::from_value(v).map_err(|e| {
            TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid site filter input: {e}"),
            )
        })?,
    };
    if let Some(s) = parsed.site_id {
        let t = s.trim().to_string();
        if t.is_empty() || js_string_len(&t) > 64 {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid siteId")
                .with_zod_field_error("siteId", "Invalid siteId"));
        }
        Ok(Some(t))
    } else {
        Ok(None)
    }
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(state, ctx, "fiscalNumbering.list", false) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let site_id = match parse_optional_site(raw_input) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_conn(|conn| list_numbering_ranges(conn, &tenant_id, site_id.as_deref()))
            .map_err(map_err)?;
        let val = serde_json::to_value(rows)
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

pub async fn usage(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(state, ctx, "fiscalNumbering.usage", false) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let site_id = match parse_optional_site(raw_input) {
        Ok(s) => s,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db
            .with_conn(|conn| get_numbering_usage(conn, &tenant_id, site_id.as_deref()))
            .map_err(map_err)?;
        let val = serde_json::to_value(rows)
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

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(state, ctx, "fiscalNumbering.create", true) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: CreateRangeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid fiscalNumbering.create input: {e}"),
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

    let site_id = parsed.site_id.trim().to_string();
    if site_id.is_empty() || js_string_len(&site_id) > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid siteId",
        )
        .with_zod_field_error("siteId", "Invalid siteId")));
    }
    if !matches!(parsed.kind.as_str(), "DEE" | "FEV") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid kind",
        )
        .with_zod_field_error("kind", "Invalid enum value")));
    }
    let resolution_number = parsed.resolution_number.trim().to_string();
    if resolution_number.is_empty() || js_string_len(&resolution_number) > 40 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid resolutionNumber",
        )
        .with_zod_field_error("resolutionNumber", "Invalid resolutionNumber")));
    }
    for (field, raw) in [
        ("resolutionDate", &parsed.resolution_date),
        ("validFrom", &parsed.valid_from),
        ("validUntil", &parsed.valid_until),
    ] {
        let len = js_string_len(raw.trim());
        if !(10..=40).contains(&len) {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid {field}"),
            )
            .with_zod_field_error(field, "Must be between 10 and 40 characters")));
        }
    }
    let prefix = parsed.prefix.trim().to_string();
    if js_string_len(&prefix) > 4 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid prefix",
        )
        .with_zod_field_error("prefix", "String must contain at most 4 character(s)")));
    }
    if parsed.from_number < 1 || parsed.to_number < 1 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Range numbers must be >= 1",
        )));
    }
    if !matches!(parsed.environment.as_str(), "habilitacion" | "produccion") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid environment",
        )
        .with_zod_field_error("environment", "Invalid enum value")));
    }
    if let Some(ref tk) = parsed.technical_key
        && js_string_len(tk.trim()) > 200
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid technicalKey",
        )
        .with_zod_field_error("technicalKey", "Too long")));
    }
    if let Some(last) = parsed.last_issued_number
        && last < 1
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "lastIssuedNumber must be >= 1",
        )
        .with_zod_field_error("lastIssuedNumber", "Must be >= 1")));
    }
    if let Some(ref reason) = parsed.opening_reason
        && js_string_len(reason.trim()) > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid openingReason",
        )
        .with_zod_field_error("openingReason", "Too long")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                create_numbering_range_tx(
                    tx,
                    anchor.as_ref(),
                    &CreateNumberingRangeArgs {
                        tenant_id: &tenant_id,
                        actor_id: &user.id,
                        site_id: &site_id,
                        kind: &parsed.kind,
                        resolution_number: &resolution_number,
                        resolution_date: parsed.resolution_date.trim(),
                        prefix: &prefix,
                        from_number: parsed.from_number,
                        to_number: parsed.to_number,
                        valid_from: parsed.valid_from.trim(),
                        valid_until: parsed.valid_until.trim(),
                        technical_key: parsed.technical_key.as_deref().map(str::trim),
                        environment: &parsed.environment,
                        last_issued_number: parsed.last_issued_number,
                        opening_reason: parsed.opening_reason.as_deref().map(str::trim),
                        tenant_environment_override: None,
                    },
                )
            })
            .map_err(map_err)?;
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

pub async fn activate(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(state, ctx, "fiscalNumbering.activate", true) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RangeIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid fiscalNumbering.activate input: {e}"),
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
    let id = parsed.id.trim().to_string();
    if id.is_empty() || js_string_len(&id) > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, "Invalid id")
            .with_zod_field_error("id", "Invalid id")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                activate_numbering_range_tx(tx, anchor.as_ref(), &tenant_id, &user.id, &id)
            })
            .map_err(map_err)?;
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

pub async fn retire(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(state, ctx, "fiscalNumbering.retire", true) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RetireRangeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid fiscalNumbering.retire input: {e}"),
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
    let id = parsed.id.trim().to_string();
    let reason = parsed.reason.trim().to_string();
    if id.is_empty() || js_string_len(&id) > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, "Invalid id")
            .with_zod_field_error("id", "Invalid id")));
    }
    if reason.is_empty() || js_string_len(&reason) > 500 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "reason is required",
        )
        .with_zod_field_error("reason", "Must be between 1 and 500 characters")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| {
                retire_numbering_range_tx(tx, anchor.as_ref(), &tenant_id, &user.id, &id, &reason)
            })
            .map_err(map_err)?;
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

pub async fn remove(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(state, ctx, "fiscalNumbering.remove", true) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let parsed: RangeIdInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid fiscalNumbering.remove input: {e}"),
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
    let id = parsed.id.trim().to_string();
    if id.is_empty() || js_string_len(&id) > 64 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(TrpcCode::BadRequest, "Invalid id")
            .with_zod_field_error("id", "Invalid id")));
    }

    let anchor = state.audit_anchor.clone();
    let db = state.db.clone();
    let id_out = id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        db.with_immediate_tx(|tx| {
            remove_numbering_range_tx(tx, anchor.as_ref(), &tenant_id, &user.id, &id)
        })
        .map_err(map_err)?;
        Ok(ProcedureOutput::ok(json!({ "id": id_out })))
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
