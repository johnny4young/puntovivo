//! Workforce employment contracts and manager assignment procedures
//! (`workforce.assignments`, `workforce.contracts.*`).

use pv_db::employee_shifts::EmployeeShiftCommandMeta;
use pv_db::employment_contracts::{
    EmploymentContractError, EmploymentContractReason, EmploymentContractTargetInput,
    EmploymentContractTermsInput, EmploymentPayTerms, ListEmploymentInput,
    create_employment_contract_tx, end_employment_contract_tx, get_employment_context,
    get_employment_contract, list_employment_assignments, list_employment_contract_events,
    list_employment_contracts, replace_employment_contract_tx, void_employment_contract_tx,
};
use pv_db::labor_policy::parse_workforce_date;
use pv_db::locale::BusinessClockError;
use pv_db::money::round_money;
use pv_db::{ensure_tenant_site, js_string_len};
use serde::Deserialize;
use serde_json::Value;

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, JournalEffect, begin_critical_command_async, finish_critical_command_err,
    finish_critical_command_err_async, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

const MAX_SAFE_VERSION: i64 = 9_007_199_254_740_990;
const MAX_CONTRACT_MONEY: f64 = 1_000_000_000_000.0;

fn sanitize_workforce_err(err: TrpcError) -> TrpcError {
    if err.code == TrpcCode::InternalServerError && err.error_code.is_none() {
        TrpcError::new(
            TrpcCode::InternalServerError,
            "Employment records are temporarily unavailable; retry the same operation",
        )
        .with_error_code("EMPLOYMENT_CONTRACT_TEMPORARILY_UNAVAILABLE")
    } else {
        err
    }
}

fn map_reason(reason: EmploymentContractReason) -> TrpcError {
    match reason {
        EmploymentContractReason::Forbidden => TrpcError::new(
            TrpcCode::Forbidden,
            "Only an administrator can manage employment compensation",
        )
        .with_error_code("EMPLOYMENT_CONTRACT_FORBIDDEN"),
        EmploymentContractReason::NotFound => TrpcError::new(
            TrpcCode::NotFound,
            "The employment record, employee or site is not available",
        )
        .with_error_code("EMPLOYMENT_CONTRACT_NOT_FOUND"),
        EmploymentContractReason::Currency => TrpcError::new(
            TrpcCode::BadRequest,
            "Employment compensation must use the business currency",
        )
        .with_error_code("EMPLOYMENT_CONTRACT_CURRENCY_MISMATCH"),
        EmploymentContractReason::Overlap => TrpcError::new(
            TrpcCode::Conflict,
            "The employee already has an assignment in this effective period",
        )
        .with_error_code("EMPLOYMENT_CONTRACT_OVERLAP"),
        EmploymentContractReason::Version => TrpcError::new(
            TrpcCode::Conflict,
            "The employment record changed; reload it before continuing",
        )
        .with_error_code("STALE_VERSION"),
        EmploymentContractReason::State => TrpcError::new(
            TrpcCode::Conflict,
            "This employment change is not valid for the current record",
        )
        .with_error_code("EMPLOYMENT_CONTRACT_STATE_INVALID"),
    }
}

fn map_clock_err(err: BusinessClockError) -> TrpcError {
    match err {
        BusinessClockError::InvalidTimezone => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Tenant business timezone is unsupported",
        )
        .with_error_code("TENANT_TIMEZONE_INVALID"),
        BusinessClockError::StaleLocale | BusinessClockError::StaleBusinessDate => TrpcError::new(
            TrpcCode::Conflict,
            "Tenant locale settings changed while processing this command",
        )
        .with_error_code("STALE_VERSION"),
        BusinessClockError::Db(e) => sanitize_workforce_err(TrpcError::from(e)),
    }
}

fn map_contract_err(err: EmploymentContractError) -> TrpcError {
    match err {
        EmploymentContractError::Domain(r) => map_reason(r),
        EmploymentContractError::Clock(c) => map_clock_err(c),
        EmploymentContractError::Db(e) => sanitize_workforce_err(TrpcError::from(e)),
    }
}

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

fn require_manager_or_admin(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    requested_site_id: Option<&str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, requested_site_id)?;
    if !matches!(user.role.as_str(), "admin" | "manager") {
        return Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        ));
    }
    Ok((user.clone(), tenant_id.to_string()))
}

fn validate_identifier(raw: &str, field: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if len == 0 || len > 100 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid identifier")
            .with_zod_field_error(field, "Must be between 1 and 100 characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_reason(raw: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if !(10..=500).contains(&len) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid reason")
            .with_zod_field_error("reason", "Reason must be between 10 and 500 characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_date(raw: &str, field: &str) -> Result<String, TrpcError> {
    if parse_workforce_date(raw).is_none() {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid date")
            .with_zod_field_error(field, "Use YYYY-MM-DD"));
    }
    Ok(raw.to_string())
}

fn validate_expected_version(v: i64) -> Result<i64, TrpcError> {
    if !(1..=MAX_SAFE_VERSION).contains(&v) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid expectedVersion")
                .with_zod_field_error("expectedVersion", "Must be a positive safe integer"),
        );
    }
    Ok(v)
}

fn validate_contract_money(v: f64, field: &str) -> Result<f64, TrpcError> {
    if !v.is_finite() || v < 0.0 || v > MAX_CONTRACT_MONEY {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid amount")
            .with_zod_field_error(field, "Amount must be a non-negative finite number"));
    }
    if round_money(v) != v {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Use at most two decimal places")
                .with_zod_field_error(field, "Use at most two decimal places"),
        );
    }
    Ok(if v == 0.0 { 0.0 } else { v })
}

fn validate_limit(raw: Option<i64>, default: i64) -> Result<i64, TrpcError> {
    let limit = raw.unwrap_or(default);
    if !(1..=100).contains(&limit) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid limit")
            .with_zod_field_error("limit", "Limit must be between 1 and 100"));
    }
    Ok(limit)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CursorInput {
    effective_from: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListAssignmentsRawInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    user_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    on_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<CursorInput>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListContractsRawInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    user_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    on_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<CursorInput>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    include_voided: Option<bool>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetContractRawInput {
    id: String,
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListEventsRawInput {
    id: String,
    site_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    before_version: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "basis", rename_all = "camelCase", deny_unknown_fields)]
enum PayTermsRaw {
    #[serde(rename_all = "camelCase")]
    Hourly { amount: f64 },
    #[serde(rename_all = "camelCase")]
    Monthly {
        amount: f64,
        #[serde(default)]
        costing_hourly_rate: Option<f64>,
    },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct TermsRawInput {
    user_id: String,
    site_id: String,
    position: String,
    effective_from: String,
    #[serde(default)]
    effective_until: Option<String>,
    currency_code: String,
    pay: PayTermsRaw,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateContractRawInput {
    terms: TermsRawInput,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EndContractRawInput {
    id: String,
    site_id: String,
    expected_version: i64,
    reason: String,
    effective_until: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VoidContractRawInput {
    id: String,
    site_id: String,
    expected_version: i64,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplaceContractRawInput {
    id: String,
    site_id: String,
    expected_version: i64,
    reason: String,
    terms: TermsRawInput,
}

fn parse_terms(raw: TermsRawInput) -> Result<EmploymentContractTermsInput, TrpcError> {
    let user_id = validate_identifier(&raw.user_id, "terms.userId")?;
    let site_id = validate_identifier(&raw.site_id, "terms.siteId")?;
    let position = validate_identifier(&raw.position, "terms.position")?;
    let effective_from = validate_date(&raw.effective_from, "terms.effectiveFrom")?;
    let effective_until = match raw.effective_until {
        None => None,
        Some(u) => {
            let valid = validate_date(&u, "terms.effectiveUntil")?;
            if valid <= effective_from {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "The exclusive end must be after the effective start",
                )
                .with_zod_field_error(
                    "effectiveUntil",
                    "The exclusive end must be after the effective start",
                ));
            }
            Some(valid)
        }
    };
    if raw.currency_code.len() != 3 || !raw.currency_code.bytes().all(|b| b.is_ascii_uppercase()) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid currencyCode")
            .with_zod_field_error("currencyCode", "Use a 3-letter uppercase currency code"));
    }
    let pay = match raw.pay {
        PayTermsRaw::Hourly { amount } => EmploymentPayTerms::Hourly {
            amount: validate_contract_money(amount, "pay.amount")?,
        },
        PayTermsRaw::Monthly {
            amount,
            costing_hourly_rate,
        } => {
            let amount = validate_contract_money(amount, "pay.amount")?;
            let rate = match costing_hourly_rate {
                None => None,
                Some(r) => Some(validate_contract_money(r, "pay.costingHourlyRate")?),
            };
            EmploymentPayTerms::Monthly {
                amount,
                costing_hourly_rate: rate,
            }
        }
    };
    Ok(EmploymentContractTermsInput {
        user_id,
        site_id,
        position,
        effective_from,
        effective_until,
        currency_code: raw.currency_code,
        pay,
    })
}

fn parse_list_filters(
    site_id: Option<String>,
    user_id: Option<String>,
    on_date: Option<String>,
    cursor: Option<CursorInput>,
    limit: Option<i64>,
    include_voided: bool,
) -> Result<ListEmploymentInput, TrpcError> {
    let site_id = site_id
        .map(|s| validate_identifier(&s, "siteId"))
        .transpose()?;
    let user_id = user_id
        .map(|s| validate_identifier(&s, "userId"))
        .transpose()?;
    let on_date = on_date.map(|d| validate_date(&d, "onDate")).transpose()?;
    let cursor = match cursor {
        None => None,
        Some(c) => Some((
            validate_date(&c.effective_from, "cursor.effectiveFrom")?,
            validate_identifier(&c.id, "cursor.id")?,
        )),
    };
    let limit = validate_limit(limit, 50)?;
    Ok(ListEmploymentInput {
        site_id,
        user_id,
        on_date,
        cursor,
        limit,
        include_voided,
    })
}

// ============================================================================
// HANDLERS
// ============================================================================

pub async fn assignments(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_manager_or_admin(state, ctx, "workforce.assignments", None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
        };
    let raw: ListAssignmentsRawInput =
        match serde_json::from_value(input.unwrap_or_else(|| Value::Object(Default::default()))) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    let parsed = match parse_list_filters(
        raw.site_id,
        raw.user_id,
        raw.on_date,
        raw.cursor,
        raw.limit,
        false,
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            if let Some(ref sid) = parsed.site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let page = list_employment_assignments(conn, &tenant_id, &user.role, &parsed)?;
            Ok(serde_json::to_value(page).expect("EmploymentAssignmentsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_workforce_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn context(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.contracts.context", None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let ctx_opt = get_employment_context(conn, &tenant_id).map_err(map_contract_err)?;
            let Some(ctx_val) = ctx_opt else {
                return Err(map_reason(EmploymentContractReason::NotFound));
            };
            Ok(serde_json::to_value(ctx_val).expect("EmploymentContextResponse serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_workforce_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn list(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.contracts.list", None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };
    let raw: ListContractsRawInput =
        match serde_json::from_value(input.unwrap_or_else(|| Value::Object(Default::default()))) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    let parsed = match parse_list_filters(
        raw.site_id,
        raw.user_id,
        raw.on_date,
        raw.cursor,
        raw.limit,
        raw.include_voided.unwrap_or(false),
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            if let Some(ref sid) = parsed.site_id
                && !ensure_tenant_site(conn, &tenant_id, sid)?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let page = list_employment_contracts(conn, &tenant_id, &parsed)?;
            Ok(serde_json::to_value(page).expect("EmploymentContractsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_workforce_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn get(state: &AppState, ctx: &RequestContext, input: Option<Value>) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.contracts.get", None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };
    let raw: GetContractRawInput = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let (id, site_id) = match (
        validate_identifier(&raw.id, "id"),
        validate_identifier(&raw.site_id, "siteId"),
    ) {
        (Ok(id), Ok(sid)) => (id, sid),
        (Err(e), _) | (_, Err(e)) => return ProcedureOutcome::Handled(Err(e)),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let Some(row) = get_employment_contract(conn, &tenant_id, &site_id, &id)? else {
                return Err(map_reason(EmploymentContractReason::NotFound));
            };
            Ok(serde_json::to_value(row).expect("EmploymentContractFullRow serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_workforce_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn events(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.contracts.events", None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };
    let raw: ListEventsRawInput = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let (id, site_id, limit) = match (
        validate_identifier(&raw.id, "id"),
        validate_identifier(&raw.site_id, "siteId"),
        validate_limit(raw.limit, 50),
    ) {
        (Ok(id), Ok(sid), Ok(lim)) => (id, sid, lim),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => {
            return ProcedureOutcome::Handled(Err(e));
        }
    };
    if let Some(bv) = raw.before_version
        && bv < 1
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "beforeVersion must be positive",
        )
        .with_zod_field_error("beforeVersion", "Must be positive")));
    }
    let before_version = raw.before_version;
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &site_id)? {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let page = list_employment_contract_events(
                conn,
                &tenant_id,
                &site_id,
                &id,
                before_version,
                limit,
            )
            .map_err(map_contract_err)?;
            Ok(serde_json::to_value(page).expect("EmploymentContractEventsPage serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_workforce_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn create(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "workforce.contracts.create", None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.contracts.create",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };

    let parsed = (|| -> Result<(EmploymentContractTermsInput, String), TrpcError> {
        let raw: CreateContractRawInput = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok((parse_terms(raw.terms)?, validate_reason(&raw.reason)?))
    })();
    let (terms, reason) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.contracts.create",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &terms.site_id)
                .map_err(|e| sanitize_workforce_err(TrpcError::from(e)))?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, "workforce.contracts.create"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            create_employment_contract_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &terms,
                &reason,
            )
            .map_err(map_contract_err)
        });
        match out {
            Ok(created) => {
                let val = serde_json::to_value(&created)
                    .expect("EmploymentContractMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.contracts.create",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "employment_contract.create",
                        resource_type: "employment_contract",
                        resource_id: created.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_workforce_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.contracts.create",
                    &cmd,
                    &sanitized,
                ) {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_workforce_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

pub async fn end(state: &AppState, ctx: &RequestContext, input: Option<Value>) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "workforce.contracts.end", None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.contracts.end",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };

    let parsed = (|| -> Result<(EmploymentContractTargetInput, String), TrpcError> {
        let raw: EndContractRawInput = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        let target = EmploymentContractTargetInput {
            id: validate_identifier(&raw.id, "id")?,
            site_id: validate_identifier(&raw.site_id, "siteId")?,
            expected_version: validate_expected_version(raw.expected_version)?,
            reason: validate_reason(&raw.reason)?,
        };
        let effective_until = validate_date(&raw.effective_until, "effectiveUntil")?;
        Ok((target, effective_until))
    })();
    let (target, effective_until) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.contracts.end",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &target.site_id)
                .map_err(|e| sanitize_workforce_err(TrpcError::from(e)))?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, "workforce.contracts.end"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            end_employment_contract_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &target,
                &effective_until,
            )
            .map_err(map_contract_err)
        });
        match out {
            Ok(updated) => {
                let val = serde_json::to_value(&updated)
                    .expect("EmploymentContractMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.contracts.end",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "employment_contract.end",
                        resource_type: "employment_contract",
                        resource_id: updated.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_workforce_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.contracts.end",
                    &cmd,
                    &sanitized,
                ) {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_workforce_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

pub async fn replace(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "workforce.contracts.replace", None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.contracts.replace",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };

    let parsed =
        (|| -> Result<(EmploymentContractTargetInput, EmploymentContractTermsInput), TrpcError> {
            let raw: ReplaceContractRawInput = serde_json::from_value(raw_for_hash)
                .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
            let target = EmploymentContractTargetInput {
                id: validate_identifier(&raw.id, "id")?,
                site_id: validate_identifier(&raw.site_id, "siteId")?,
                expected_version: validate_expected_version(raw.expected_version)?,
                reason: validate_reason(&raw.reason)?,
            };
            let terms = parse_terms(raw.terms)?;
            Ok((target, terms))
        })();
    let (target, terms) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.contracts.replace",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &target.site_id)
                .map_err(|e| sanitize_workforce_err(TrpcError::from(e)))?
                || !ensure_tenant_site(conn, &tenant_id, &terms.site_id)
                    .map_err(|e| sanitize_workforce_err(TrpcError::from(e)))?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, "workforce.contracts.replace"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            replace_employment_contract_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &target,
                &terms,
            )
            .map_err(map_contract_err)
        });
        match out {
            Ok(updated) => {
                let val = serde_json::to_value(&updated)
                    .expect("EmploymentContractMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.contracts.replace",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "employment_contract.replace",
                        resource_type: "employment_contract",
                        resource_id: updated.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_workforce_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.contracts.replace",
                    &cmd,
                    &sanitized,
                ) {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_workforce_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}

pub async fn void_contract(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "workforce.contracts.void", None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd = match begin_critical_command_async(
        &state.db,
        ctx,
        &user,
        &tenant_id,
        "workforce.contracts.void",
        &raw_for_hash,
    )
    .await
    {
        Ok(CriticalCommandGate::Cached(val)) => {
            return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
        }
        Ok(CriticalCommandGate::Proceed(c)) => c,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_workforce_err(e))),
    };

    let parsed = (|| -> Result<EmploymentContractTargetInput, TrpcError> {
        let raw: VoidContractRawInput = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok(EmploymentContractTargetInput {
            id: validate_identifier(&raw.id, "id")?,
            site_id: validate_identifier(&raw.site_id, "siteId")?,
            expected_version: validate_expected_version(raw.expected_version)?,
            reason: validate_reason(&raw.reason)?,
        })
    })();
    let target = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(
                &state.db,
                &tenant_id,
                "workforce.contracts.void",
                cmd,
                &err,
            )
            .await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            if !ensure_tenant_site(conn, &tenant_id, &target.site_id)
                .map_err(|e| sanitize_workforce_err(TrpcError::from(e)))?
            {
                return Err(TrpcError::new(
                    TrpcCode::NotFound,
                    "Site not found for this tenant",
                ));
            }
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, "workforce.contracts.void"),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            void_employment_contract_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &target,
            )
            .map_err(map_contract_err)
        });
        match out {
            Ok(updated) => {
                let val = serde_json::to_value(&updated)
                    .expect("EmploymentContractMutationResult serializes");
                finish_critical_command_ok(
                    &db,
                    &tenant_id,
                    "workforce.contracts.void",
                    &cmd,
                    &val,
                    &[JournalEffect {
                        kind: "employment_contract.void",
                        resource_type: "employment_contract",
                        resource_id: updated.id,
                        effect_data: None,
                    }],
                );
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_workforce_err(err);
                if let Some(committed) = finish_critical_command_err(
                    &db,
                    &tenant_id,
                    "workforce.contracts.void",
                    &cmd,
                    &sanitized,
                ) {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await;

    match res {
        Ok(inner) => ProcedureOutcome::Handled(inner),
        Err(e) => ProcedureOutcome::Handled(Err(sanitize_workforce_err(TrpcError::new(
            TrpcCode::InternalServerError,
            format!("task join: {e}"),
        )))),
    }
}
