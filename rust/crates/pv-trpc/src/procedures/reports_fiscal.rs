//! Fiscal report inspection & recovery procedures:
//! - `reports.fiscal.getXml`
//! - `reports.fiscal.getByCufe`
//! - `reports.fiscal.retryDocument`
//! - `reports.fiscal.retryIntent`

use pv_db::reports_fiscal::{
    FiscalReportError, RetryFiscalIntentOutcome, get_fiscal_document_by_cufe, get_fiscal_xml,
    retry_fiscal_document, retry_fiscal_intent,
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

fn map_fiscal_err(err: FiscalReportError) -> TrpcError {
    match err {
        FiscalReportError::NotFound { message } => {
            TrpcError::new(TrpcCode::NotFound, message).with_error_code("FISCAL_DOCUMENT_NOT_FOUND")
        }
        FiscalReportError::Conflict {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::Conflict, message).with_error_code(error_code),
        FiscalReportError::PairedSiteMismatch => TrpcError::new(
            TrpcCode::Forbidden,
            "This terminal is paired to a different site",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"),
        FiscalReportError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetFiscalXmlInput {
    document_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetByCufeInput {
    cufe: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetryDocumentInput {
    fiscal_document_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetryIntentInput {
    intent_id: String,
}

pub async fn get_xml(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(state, ctx, "reports.fiscal.getXml", false) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: GetFiscalXmlInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.fiscal.getXml input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "documentId is required",
            )
            .with_zod_field_error("documentId", "documentId is required")));
        }
    };
    if parsed.document_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "documentId is required",
        )
        .with_zod_field_error("documentId", "documentId is required")));
    }

    let db = state.db.clone();
    let audit_key = state.audit_anchor.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                get_fiscal_xml(
                    conn,
                    &tenant_id,
                    &user.id,
                    paired_site_id.as_deref(),
                    &parsed.document_id,
                    audit_key.as_ref(),
                )
            })
            .map_err(map_fiscal_err)?;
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

pub async fn get_by_cufe(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(state, ctx, "reports.fiscal.getByCufe", true) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: GetByCufeInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.fiscal.getByCufe input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "CUFE must be a 96-character lowercase hex string",
            )
            .with_zod_field_error("cufe", "CUFE must be a 96-character lowercase hex string")));
        }
    };
    let cufe_valid = parsed.cufe.len() == 96
        && parsed
            .cufe
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    if !cufe_valid {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "CUFE must be a 96-character lowercase hex string",
        )
        .with_zod_field_error("cufe", "CUFE must be a 96-character lowercase hex string")));
    }

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                get_fiscal_document_by_cufe(
                    conn,
                    &tenant_id,
                    paired_site_id.as_deref(),
                    &parsed.cufe,
                )
            })
            .map_err(map_fiscal_err)?;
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

pub async fn retry_document(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role(state, ctx, "reports.fiscal.retryDocument", true) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    // In hybrid mode, Fastify owns the live `fiscalWorker` and its in-memory
    // circuit breaker; forward so `allowProbeNow` / `reconcileOnce` / `tickOnce`
    // run immediately after commit.
    if state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }

    let parsed: RetryDocumentInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.fiscal.retryDocument input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "fiscalDocumentId is required",
            )
            .with_zod_field_error("fiscalDocumentId", "fiscalDocumentId is required")));
        }
    };
    if parsed.fiscal_document_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "fiscalDocumentId is required",
        )
        .with_zod_field_error("fiscalDocumentId", "fiscalDocumentId is required")));
    }

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| {
                retry_fiscal_document(
                    conn,
                    &tenant_id,
                    paired_site_id.as_deref(),
                    &parsed.fiscal_document_id,
                )
            })
            .map_err(map_fiscal_err)?;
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

pub async fn retry_intent(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role(state, ctx, "reports.fiscal.retryIntent", true) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    // Forward in hybrid mode so Fastify refreshes issuer contracts, re-arms
    // clock-skew blocks, and wakes `fiscalWorker.tickOnce` immediately.
    if state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }

    let parsed: RetryIntentInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.fiscal.retryIntent input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "intentId is required",
            )
            .with_zod_field_error("intentId", "intentId is required")));
        }
    };
    if parsed.intent_id.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "intentId is required",
        )
        .with_zod_field_error("intentId", "intentId is required")));
    }

    let db = state.db.clone();
    let audit_key = state.audit_anchor.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let has_proxy = state.proxy.is_some();

    let res =
        tokio::task::spawn_blocking(move || -> Result<RetryFiscalIntentOutcome, TrpcError> {
            db.with_conn(|conn| {
                retry_fiscal_intent(
                    conn,
                    &tenant_id,
                    &user.id,
                    paired_site_id.as_deref(),
                    &parsed.intent_id,
                    has_proxy,
                    audit_key.as_ref(),
                )
            })
            .map_err(map_fiscal_err)
        })
        .await;

    match res {
        Ok(Ok(RetryFiscalIntentOutcome::NeedsFastifyFallback)) => {
            ProcedureOutcome::FallbackToFastify
        }
        Ok(Ok(RetryFiscalIntentOutcome::Handled(out))) => match serde_json::to_value(out) {
            Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
            Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::InternalServerError,
                e.to_string(),
            ))),
        },
        Ok(Err(err)) => ProcedureOutcome::Handled(Err(err)),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        ))),
    }
}
