//! Operational and regulatory report procedures:
//! - `reports.cash.reconciliation`
//! - `reports.receivables.negativeBalances`
//! - `reports.dayClose.{checklist,signoff,signoffMetadata}`
//! - `reports.fiscal.{listIntents,list}`

use chrono::{DateTime, NaiveDate};
use pv_db::reports::{
    DayCloseReportError, ListFiscalDocumentsInput, compute_day_close_checklist,
    get_cash_reconciliation, get_day_close_signoff, has_other_active_site, list_fiscal_documents,
    list_fiscal_emission_intents, list_negative_customer_balances,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn assert_not_paired_for_tenant_wide(
    db: &pv_db::DbPool,
    tenant_id: &str,
    paired_site_id: Option<&str>,
) -> Result<(), TrpcError> {
    if let Some(psid) = paired_site_id
        && db.with_conn(|conn| has_other_active_site(conn, tenant_id, psid))?
    {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "A site-paired terminal cannot access tenant-wide operations across other sites",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH"));
    }
    Ok(())
}

pub(crate) fn validate_calendar_day(date: &str) -> Result<(), TrpcError> {
    let ok = date.len() == 10
        && date.as_bytes()[4] == b'-'
        && date.as_bytes()[7] == b'-'
        && NaiveDate::parse_from_str(date, "%Y-%m-%d").is_ok();
    if !ok {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Expected a valid calendar day")
                .with_zod_field_error("date", "Expected a valid calendar day"),
        );
    }
    Ok(())
}

fn map_day_close_err(err: DayCloseReportError) -> TrpcError {
    match err {
        DayCloseReportError::InvalidCalendarDay => {
            TrpcError::new(TrpcCode::BadRequest, "Expected a valid calendar day")
                .with_zod_field_error("date", "Expected a valid calendar day")
        }
        DayCloseReportError::TenantTimezoneInvalid => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Tenant business timezone is unsupported",
        )
        .with_error_code("TENANT_TIMEZONE_INVALID"),
        DayCloseReportError::IntegrityFailed { signoff_id, date } => TrpcError::new(
            TrpcCode::InternalServerError,
            "The signed day-close snapshot failed schema or hash verification",
        )
        .with_error_code("DAY_CLOSE_SIGNOFF_INTEGRITY_FAILED")
        .with_details(json!({ "signoffId": signoff_id, "date": date })),
        DayCloseReportError::Db(e) => TrpcError::from(e),
    }
}

// ============================================================================
// reports.cash.reconciliation
// ============================================================================

fn default_cash_limit() -> i64 {
    20
}

#[derive(Debug, Deserialize)]
struct RawCashReconciliationInput {
    #[serde(default = "default_cash_limit")]
    limit: i64,
}

pub async fn cash_reconciliation(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawCashReconciliationInput = match raw_input {
        None | Some(Value::Null) => RawCashReconciliationInput { limit: 20 },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.cash.reconciliation input: {err}"),
                )));
            }
        },
    };
    if !(1..=100).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 100",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 100")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "reports.cash.reconciliation") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let limit = parsed.limit as usize;

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            get_cash_reconciliation(conn, &tenant_id, paired_site_id.as_deref(), limit)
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

// ============================================================================
// reports.receivables.negativeBalances
// ============================================================================

pub async fn receivables_negative_balances(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let limit: Option<usize> = match raw_input {
        None | Some(Value::Null) => Some(100),
        Some(Value::Object(map)) => match map.get("limit") {
            None | Some(Value::Null) => Some(100),
            Some(Value::String(s)) if s == "all" => None,
            Some(Value::Number(n)) => match n.as_i64() {
                Some(v) if (1..=500).contains(&v) => Some(v as usize),
                _ => {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "limit must be between 1 and 500 or 'all'",
                    )
                    .with_zod_field_error("limit", "limit must be between 1 and 500 or 'all'")));
                }
            },
            _ => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid limit",
                )
                .with_zod_field_error("limit", "Invalid limit")));
            }
        },
        _ => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid reports.receivables.negativeBalances input",
            )));
        }
    };

    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "reports.receivables.negativeBalances") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        assert_not_paired_for_tenant_wide(&db, &tenant_id, paired_site_id.as_deref())?;
        let out = db.with_conn(|conn| list_negative_customer_balances(conn, &tenant_id, limit))?;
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

// ============================================================================
// reports.dayClose.{checklist,signoff,signoffMetadata}
// ============================================================================

#[derive(Debug, Deserialize)]
struct RawDayCloseDateInput {
    date: String,
}

fn parse_day_close_date(raw_input: Option<Value>) -> Result<String, TrpcError> {
    let parsed: RawDayCloseDateInput = match raw_input {
        Some(v) => serde_json::from_value(v).map_err(|err| {
            TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid day-close date input: {err}"),
            )
        })?,
        None => {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Expected YYYY-MM-DD")
                .with_zod_field_error("date", "Expected YYYY-MM-DD"));
        }
    };
    validate_calendar_day(&parsed.date)?;
    Ok(parsed.date)
}

pub async fn day_close_checklist(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let date = match parse_day_close_date(raw_input) {
        Ok(d) => d,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "reports.dayClose.checklist") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        assert_not_paired_for_tenant_wide(&db, &tenant_id, paired_site_id.as_deref())?;
        let out = db
            .with_conn(|conn| compute_day_close_checklist(conn, &tenant_id, &date))
            .map_err(map_day_close_err)?;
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

pub async fn day_close_signoff(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let date = match parse_day_close_date(raw_input) {
        Ok(d) => d,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "reports.dayClose.signoff") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        assert_not_paired_for_tenant_wide(&db, &tenant_id, paired_site_id.as_deref())?;
        let out = db
            .with_conn(|conn| get_day_close_signoff(conn, &tenant_id, &date))
            .map_err(map_day_close_err)?;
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

pub async fn day_close_signoff_metadata(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let date = match parse_day_close_date(raw_input) {
        Ok(d) => d,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    let (_, tenant_id) =
        match require_manager_or_admin(state, ctx, "reports.dayClose.signoffMetadata") {
            Ok(pair) => pair,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        assert_not_paired_for_tenant_wide(&db, &tenant_id, paired_site_id.as_deref())?;
        let signoff = db
            .with_conn(|conn| get_day_close_signoff(conn, &tenant_id, &date))
            .map_err(map_day_close_err)?;
        let out = signoff.map(|s| s.metadata);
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

// ============================================================================
// reports.fiscal.{listIntents,list}
// ============================================================================

fn default_fiscal_limit() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
struct RawListFiscalIntentsInput {
    #[serde(default = "default_fiscal_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
    status: Option<String>,
}

pub async fn fiscal_list_intents(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListFiscalIntentsInput = match raw_input {
        None | Some(Value::Null) => RawListFiscalIntentsInput {
            limit: 50,
            offset: 0,
            status: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.fiscal.listIntents input: {err}"),
                )));
            }
        },
    };
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 200")));
    }
    if parsed.offset < 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "offset must be non-negative",
        )
        .with_zod_field_error("offset", "offset must be non-negative")));
    }
    if let Some(ref st) = parsed.status
        && !matches!(
            st.as_str(),
            "queued" | "materializing" | "materialized" | "blocked" | "retrying" | "dead_letter"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid fiscal emission intent status",
        )
        .with_zod_field_error("status", "Invalid fiscal emission intent status")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "reports.fiscal.listIntents") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_fiscal_emission_intents(
                conn,
                &tenant_id,
                paired_site_id.as_deref(),
                parsed.status.as_deref(),
                parsed.limit,
                parsed.offset,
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

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawListFiscalDocumentsInput {
    #[serde(default = "default_fiscal_limit")]
    limit: i64,
    #[serde(default)]
    offset: i64,
    kind: Option<String>,
    status: Option<String>,
    source: Option<String>,
    from_date: Option<String>,
    to_date: Option<String>,
}

pub async fn fiscal_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawListFiscalDocumentsInput = match raw_input {
        None | Some(Value::Null) => RawListFiscalDocumentsInput {
            limit: 50,
            offset: 0,
            kind: None,
            status: None,
            source: None,
            from_date: None,
            to_date: None,
        },
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.fiscal.list input: {err}"),
                )));
            }
        },
    };
    if !(1..=200).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 200")));
    }
    if parsed.offset < 0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "offset must be non-negative",
        )
        .with_zod_field_error("offset", "offset must be non-negative")));
    }
    if let Some(ref k) = parsed.kind
        && !matches!(k.as_str(), "invoice" | "credit_note" | "debit_note")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid fiscal document kind",
        )
        .with_zod_field_error("kind", "Invalid fiscal document kind")));
    }
    if let Some(ref st) = parsed.status
        && !matches!(
            st.as_str(),
            "pending" | "sent" | "accepted" | "rejected" | "contingency"
        )
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid fiscal document status",
        )
        .with_zod_field_error("status", "Invalid fiscal document status")));
    }
    if let Some(ref src) = parsed.source
        && !matches!(src.as_str(), "sale" | "sale_return" | "sale_void")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid fiscal document source",
        )
        .with_zod_field_error("source", "Invalid fiscal document source")));
    }
    if let Some(ref fd) = parsed.from_date
        && DateTime::parse_from_rfc3339(fd).is_err()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid fromDate ISO datetime",
        )
        .with_zod_field_error("fromDate", "Invalid fromDate ISO datetime")));
    }
    if let Some(ref td) = parsed.to_date
        && DateTime::parse_from_rfc3339(td).is_err()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid toDate ISO datetime",
        )
        .with_zod_field_error("toDate", "Invalid toDate ISO datetime")));
    }

    let (_, tenant_id) = match require_manager_or_admin(state, ctx, "reports.fiscal.list") {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let input = ListFiscalDocumentsInput {
        limit: parsed.limit,
        offset: parsed.offset,
        kind: parsed.kind,
        status: parsed.status,
        source: parsed.source,
        from_date: parsed.from_date,
        to_date: parsed.to_date,
    };
    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            list_fiscal_documents(conn, &tenant_id, paired_site_id.as_deref(), &input)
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
