//! Accounting export settings & vouchers procedures:
//! - `reports.accounting.settings`
//! - `reports.accounting.updateAccounts`
//! - `reports.accounting.rememberSite`
//! - `reports.accounting.vouchers`

use chrono::NaiveDate;
use pv_db::reports::has_other_active_site;
use pv_db::reports_accounting::{
    AccountingPaymentMethodPuc, AccountingReportError, ListAccountingVouchersInput,
    UpdateAccountingAccountsInput, get_accounting_settings, is_valid_puc_code,
    list_accounting_vouchers, remember_accounting_site, update_accounting_accounts,
};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, required_nullable};

fn require_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if user.role != "admin" {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn map_accounting_err(err: AccountingReportError) -> TrpcError {
    match err {
        AccountingReportError::InvalidCalendarDay => {
            TrpcError::new(TrpcCode::BadRequest, "Expected a valid calendar day")
                .with_zod_field_error("from", "Expected a valid calendar day")
        }
        AccountingReportError::TenantTimezoneInvalid => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Tenant business timezone is unsupported",
        )
        .with_error_code("TENANT_TIMEZONE_INVALID"),
        AccountingReportError::SiteNotFound => {
            TrpcError::new(TrpcCode::NotFound, "Site not found for this tenant")
        }
        AccountingReportError::Db(e) => TrpcError::from(e),
    }
}

fn validate_day(field: &str, value: &str) -> Result<(), TrpcError> {
    let ok = value.len() == 10
        && value.as_bytes()[4] == b'-'
        && value.as_bytes()[7] == b'-'
        && NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok();
    if !ok {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Expected a valid calendar day")
                .with_zod_field_error(field, "Expected a valid calendar day"),
        );
    }
    Ok(())
}

fn validate_puc(field: &str, value: &str) -> Result<String, TrpcError> {
    let trimmed = value.trim();
    if !is_valid_puc_code(trimmed) {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Expected 4 to 12 digits starting from 1 to 9",
        )
        .with_zod_field_error(field, "Expected 4 to 12 digits starting from 1 to 9"));
    }
    Ok(trimmed.to_string())
}

pub async fn settings(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "reports.accounting.settings", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let paired_site_id = ctx.paired_site_id.clone();

    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            get_accounting_settings(conn, &tenant_id, paired_site_id.as_deref())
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawPaymentMethodsPuc {
    cash: String,
    card: String,
    transfer: String,
    credit: String,
    other: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawUpdateAccountsInput {
    payment_methods: RawPaymentMethodsPuc,
    income: String,
    iva: String,
    inc: String,
    tips: String,
    receivable: String,
    store_credit: String,
    loyalty: String,
    refunds: String,
    #[serde(default)]
    rounding: Option<String>,
    #[serde(default)]
    transfer_shortfall: Option<String>,
    #[serde(default)]
    transfer_surplus: Option<String>,
}

pub async fn update_accounts(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "reports.accounting.updateAccounts", None)
    {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawUpdateAccountsInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.accounting.updateAccounts input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Missing accounting accounts payload",
            )));
        }
    };

    let validated = (|| -> Result<UpdateAccountingAccountsInput, TrpcError> {
        Ok(UpdateAccountingAccountsInput {
            payment_methods: AccountingPaymentMethodPuc {
                cash: validate_puc("paymentMethods.cash", &parsed.payment_methods.cash)?,
                card: validate_puc("paymentMethods.card", &parsed.payment_methods.card)?,
                transfer: validate_puc(
                    "paymentMethods.transfer",
                    &parsed.payment_methods.transfer,
                )?,
                credit: validate_puc("paymentMethods.credit", &parsed.payment_methods.credit)?,
                other: validate_puc("paymentMethods.other", &parsed.payment_methods.other)?,
            },
            income: validate_puc("income", &parsed.income)?,
            iva: validate_puc("iva", &parsed.iva)?,
            inc: validate_puc("inc", &parsed.inc)?,
            tips: validate_puc("tips", &parsed.tips)?,
            receivable: validate_puc("receivable", &parsed.receivable)?,
            store_credit: validate_puc("storeCredit", &parsed.store_credit)?,
            loyalty: validate_puc("loyalty", &parsed.loyalty)?,
            refunds: validate_puc("refunds", &parsed.refunds)?,
            rounding: match parsed.rounding {
                Some(ref v) => Some(validate_puc("rounding", v)?),
                None => None,
            },
            transfer_shortfall: match parsed.transfer_shortfall {
                Some(ref v) => Some(validate_puc("transferShortfall", v)?),
                None => None,
            },
            transfer_surplus: match parsed.transfer_surplus {
                Some(ref v) => Some(validate_puc("transferSurplus", v)?),
                None => None,
            },
        })
    })();
    let input = match validated {
        Ok(i) => i,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| update_accounting_accounts(conn, &tenant_id, input))?;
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
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RawRememberSiteInput {
    #[serde(deserialize_with = "required_nullable")]
    site_id: Option<String>,
}

pub async fn remember_site(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "reports.accounting.rememberSite", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawRememberSiteInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.accounting.rememberSite input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "siteId is required",
            )));
        }
    };
    if let Some(ref sid) = parsed.site_id
        && sid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "siteId cannot be empty",
        )
        .with_zod_field_error("siteId", "siteId cannot be empty")));
    }

    if let Some(ref sid) = parsed.site_id
        && let Err(err) = require_admin(state, ctx, "reports.accounting.rememberSite", Some(sid))
    {
        return ProcedureOutcome::Handled(Err(err));
    }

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
        let effective_site = paired_site_id.or(parsed.site_id);
        let out = db
            .with_conn(|conn| remember_accounting_site(conn, &tenant_id, effective_site.as_deref()))
            .map_err(map_accounting_err)?;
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

fn default_vouchers_limit() -> i64 {
    2000
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawVouchersInput {
    from: String,
    to: String,
    #[serde(default)]
    site_id: Option<String>,
    #[serde(default)]
    include_transfer_differences: Option<bool>,
    #[serde(default = "default_vouchers_limit")]
    limit: i64,
}

pub async fn vouchers(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "reports.accounting.vouchers", None) {
        Ok(pair) => pair,
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let parsed: RawVouchersInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(err) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid reports.accounting.vouchers input: {err}"),
                )));
            }
        },
        None => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "from and to are required",
            )));
        }
    };
    if let Err(err) = validate_day("from", &parsed.from) {
        return ProcedureOutcome::Handled(Err(err));
    }
    if let Err(err) = validate_day("to", &parsed.to) {
        return ProcedureOutcome::Handled(Err(err));
    }
    if parsed.from > parsed.to {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "from must not be after to",
        )
        .with_zod_field_error("from", "from must not be after to")));
    }
    if !(1..=5000).contains(&parsed.limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 5000",
        )
        .with_zod_field_error("limit", "limit must be between 1 and 5000")));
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

    if let Some(ref sid) = parsed.site_id
        && let Err(err) = require_admin(state, ctx, "reports.accounting.vouchers", Some(sid))
    {
        return ProcedureOutcome::Handled(Err(err));
    }

    let effective_site_id = ctx.paired_site_id.clone().or(parsed.site_id);
    let input = ListAccountingVouchersInput {
        from: parsed.from,
        to: parsed.to,
        site_id: effective_site_id,
        include_transfer_differences: parsed.include_transfer_differences.unwrap_or(false),
        limit: parsed.limit as usize,
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_conn(|conn| list_accounting_vouchers(conn, &tenant_id, &input))
            .map_err(map_accounting_err)?;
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
