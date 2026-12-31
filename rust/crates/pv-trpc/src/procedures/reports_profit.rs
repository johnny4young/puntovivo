//! Profit / margin report procedure (`reports.profit.margin`).

use chrono::{DateTime, NaiveDate};
use pv_db::reports_profit::{
    PROFIT_MARGIN_MAX_RANGE_DAYS, ProfitMarginQueryInput, ProfitReportError,
    compute_profit_margin_report, is_manager_profit_report_allowed,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

const VALID_PAYMENT_METHODS: &[&str] = &[
    "cash",
    "card",
    "transfer",
    "credit",
    "loyalty",
    "store_credit",
    "other",
];

fn default_profit_limit() -> i64 {
    50
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProfitMarginInput {
    #[serde(default)]
    from_date: Option<String>,
    #[serde(default)]
    to_date: Option<String>,
    #[serde(default)]
    from_day: Option<String>,
    #[serde(default)]
    to_day: Option<String>,
    #[serde(default)]
    site_id: Option<String>,
    #[serde(default)]
    payment_method: Option<String>,
    #[serde(default = "default_profit_limit")]
    limit: i64,
}

fn parse_day(field: &str, value: &str) -> Result<NaiveDate, TrpcError> {
    if value.len() != 10 || value.as_bytes()[4] != b'-' || value.as_bytes()[7] != b'-' {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Expected a valid calendar day")
                .with_zod_field_error(field, "Expected a valid calendar day"),
        );
    }
    NaiveDate::parse_from_str(value, "%Y-%m-%d").map_err(|_| {
        TrpcError::new(TrpcCode::BadRequest, "Expected a valid calendar day")
            .with_zod_field_error(field, "Expected a valid calendar day")
    })
}

fn map_profit_err(err: ProfitReportError) -> TrpcError {
    match err {
        ProfitReportError::InvalidCalendarDay => {
            TrpcError::new(TrpcCode::BadRequest, "Expected a valid calendar day")
        }
        ProfitReportError::TenantTimezoneInvalid => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Tenant business timezone is unsupported",
        )
        .with_error_code("TENANT_TIMEZONE_INVALID"),
        ProfitReportError::SiteNotFound => {
            TrpcError::new(TrpcCode::NotFound, "Site not found for this tenant")
        }
        ProfitReportError::Db(e) => TrpcError::from(e),
    }
}

pub async fn margin(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "reports.profit.margin", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        )));
    }

    let parsed: RawProfitMarginInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.profit.margin input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Either fromDate/toDate or fromDay/toDay is required",
            )));
        }
    };

    if !(1..=500).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 500",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 500")));
    }
    if let Some(ref sid) = parsed.site_id
        && sid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
    }
    if let Some(ref pm) = parsed.payment_method
        && !VALID_PAYMENT_METHODS.contains(&pm.as_str())
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid paymentMethod",
        )
        .with_zod_field_error("paymentMethod", "Invalid paymentMethod")));
    }

    let has_iso = parsed.from_date.is_some() || parsed.to_date.is_some();
    let has_days = parsed.from_day.is_some() || parsed.to_day.is_some();
    if has_iso && has_days {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Specify either fromDate/toDate or fromDay/toDay, not both",
        )));
    }
    if has_days {
        let (Some(fd), Some(td)) = (&parsed.from_day, &parsed.to_day) else {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Both fromDay and toDay are required when using calendar days",
            )));
        };
        let from_nd = match parse_day("fromDay", fd) {
            Ok(d) => d,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
        let to_nd = match parse_day("toDay", td) {
            Ok(d) => d,
            Err(err) => return ProcedureOutcome::Handled(Err(err)),
        };
        if from_nd > to_nd {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "fromDay must not be after toDay",
            )
            .with_zod_field_error("toDay", "fromDay must not be after toDay")));
        }
        let span_days = (to_nd - from_nd).num_days() + 1;
        if span_days > PROFIT_MARGIN_MAX_RANGE_DAYS {
            let msg = format!("Date range cannot exceed {PROFIT_MARGIN_MAX_RANGE_DAYS} days");
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                msg.clone(),
            )
            .with_zod_field_error("toDay", &msg)));
        }
    } else {
        let (Some(fd), Some(td)) = (&parsed.from_date, &parsed.to_date) else {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Either fromDate/toDate or fromDay/toDay is required",
            )));
        };
        let from_dt = match DateTime::parse_from_rfc3339(fd) {
            Ok(d) => d,
            Err(_) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid fromDate ISO datetime",
                )
                .with_zod_field_error("fromDate", "Invalid datetime")));
            }
        };
        let to_dt = match DateTime::parse_from_rfc3339(td) {
            Ok(d) => d,
            Err(_) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid toDate ISO datetime",
                )
                .with_zod_field_error("toDate", "Invalid datetime")));
            }
        };
        if from_dt > to_dt {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "fromDate must be on or before toDate",
            )
            .with_zod_field_error("toDate", "fromDate must be on or before toDate")));
        }
        let max_ms = PROFIT_MARGIN_MAX_RANGE_DAYS * 86_400_000;
        if (to_dt.timestamp_millis() - from_dt.timestamp_millis()) > max_ms {
            let msg = format!("Date range cannot exceed {PROFIT_MARGIN_MAX_RANGE_DAYS} days");
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                msg.clone(),
            )
            .with_zod_field_error("toDate", &msg)));
        }
    }

    if let Some(ref sid) = parsed.site_id
        && let Err(err) = require_tenant(&state.db, ctx, "reports.profit.margin", Some(sid))
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let effective_site_id = ctx.paired_site_id.clone().or(parsed.site_id);
    let query_input = ProfitMarginQueryInput {
        from_date: parsed.from_date,
        to_date: parsed.to_date,
        from_day: parsed.from_day,
        to_day: parsed.to_day,
        site_id: effective_site_id,
        payment_method: parsed.payment_method,
        limit: parsed.limit as usize,
    };

    let db = state.db.clone();
    let is_admin = user.role == "admin";

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        if !is_admin {
            let allowed =
                db.with_conn(|conn| is_manager_profit_report_allowed(conn, &tenant_id))?;
            if !allowed {
                return Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "Profitability report is restricted to admins by default",
                )
                .with_error_code("PROFIT_REPORT_FORBIDDEN"));
            }
        }
        let out =
            compute_profit_margin_report(&db, &tenant_id, &query_input).map_err(map_profit_err)?;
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
