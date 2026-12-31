//! Administrator-only transport for Colombia pre-payroll administration
//! (`workforce.payroll.*`, 21 procedures), matching:
//! - `packages/server/src/trpc/routers/payroll.ts`
//! - `packages/server/src/trpc/schemas/payroll.ts`
//! - `packages/server/src/trpc/middleware/payrollErrors.ts`

use std::collections::HashSet;

use chrono::{DateTime, NaiveDate};
use pv_db::employee_shifts::EmployeeShiftCommandMeta;
use pv_db::labor_policy::parse_workforce_date;
use pv_db::locale::BusinessClockError;
use pv_db::money::round_money;
use pv_db::workforce_payroll::{
    CreatePayrollPeriodInput, EmployeeSettlementInput, ListPayrollPeriodsInput,
    ListPayrollProfilesInput, ListPayrollRunsInput, ManualConceptInput,
    PayrollEmployeeProfileTermsInput, PayrollError, PayrollProfileTargetInput, PayrollReason,
    RecalculateRunInput, WithholdingInput, approve_payroll_run_tx, close_payroll_period_tx,
    create_payroll_period_tx, create_payroll_profile_tx, create_payroll_run_tx,
    end_payroll_profile_tx, get_payroll_period, get_payroll_policy_status, get_payroll_profile,
    get_payroll_run, get_payroll_run_preparation, get_payroll_run_revision, list_payroll_periods,
    list_payroll_profile_events, list_payroll_profiles, list_payroll_runs,
    recalculate_payroll_run_tx, replace_payroll_profile_tx, review_payroll_run_tx,
    set_tenant_payroll_annual_override_tx, void_payroll_profile_tx,
};
use pv_db::workforce_payroll_calc::{MAX_PAYROLL_MONEY, is_automatic_concept_identity};
use pv_db::{ensure_tenant_site, js_string_len};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::envelope::{
    CriticalCommandGate, begin_critical_command_async, finish_critical_command_err,
    finish_critical_command_err_async, finish_critical_command_ok,
};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

const MAX_SAFE_VERSION: i64 = 9_007_199_254_740_990;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const MAX_WORKED_SECONDS: i64 = 31 * 24 * 60 * 60;

fn required_nullable_i64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    Option::<i64>::deserialize(d)
}

fn required_nullable_f64<'de, D: Deserializer<'de>>(d: D) -> Result<Option<f64>, D::Error> {
    Option::<f64>::deserialize(d)
}

// ============================================================================
// ERROR MAPPING (`trpc/middleware/payrollErrors.ts`)
// ============================================================================

fn sanitize_payroll_err(err: TrpcError) -> TrpcError {
    if err.code == TrpcCode::InternalServerError && err.error_code.is_none() {
        TrpcError::new(
            TrpcCode::InternalServerError,
            "Pre-payroll is temporarily unavailable; retry the same operation",
        )
        .with_error_code("PAYROLL_TEMPORARILY_UNAVAILABLE")
    } else {
        err
    }
}

fn map_reason(reason: PayrollReason, missing_date: Option<String>) -> TrpcError {
    match reason {
        PayrollReason::NotFound => {
            TrpcError::new(TrpcCode::NotFound, "The payroll record is not available")
                .with_error_code("PAYROLL_NOT_FOUND")
        }
        PayrollReason::Country => TrpcError::new(
            TrpcCode::BadRequest,
            "Pre-payroll is not available for the configured country",
        )
        .with_error_code("PAYROLL_COUNTRY_UNSUPPORTED"),
        PayrollReason::Currency => TrpcError::new(
            TrpcCode::BadRequest,
            "Pre-payroll must use the business currency",
        )
        .with_error_code("PAYROLL_CURRENCY_MISMATCH"),
        PayrollReason::Policy => {
            if let Some(date) = missing_date {
                TrpcError::new(
                    TrpcCode::PreconditionFailed,
                    format!(
                        "No reviewed Colombia payroll policy covers {date} (or the period spans an annual SMMLV/transport boundary). Split the period at the year boundary or update the payroll policy registry."
                    ),
                )
                .with_error_code("PAYROLL_POLICY_UNAVAILABLE")
                .with_details(json!({ "missingDate": date }))
            } else {
                TrpcError::new(
                    TrpcCode::PreconditionFailed,
                    "A reviewed payroll policy does not cover the whole period",
                )
                .with_error_code("PAYROLL_POLICY_UNAVAILABLE")
            }
        }
        PayrollReason::ProfileOverlap => TrpcError::new(
            TrpcCode::Conflict,
            "A payroll profile already covers part of this effective period",
        )
        .with_error_code("PAYROLL_PROFILE_OVERLAP"),
        PayrollReason::PeriodOverlap => TrpcError::new(
            TrpcCode::Conflict,
            "A payroll period already covers part of this window",
        )
        .with_error_code("PAYROLL_PERIOD_OVERLAP"),
        PayrollReason::RegularRunExists => TrpcError::new(
            TrpcCode::Conflict,
            "This payroll period already has a regular run",
        )
        .with_error_code("PAYROLL_REGULAR_RUN_EXISTS"),
        PayrollReason::EmployeeSet => TrpcError::new(
            TrpcCode::Conflict,
            "The authoritative employee set changed; reload before recalculating",
        )
        .with_error_code("PAYROLL_EMPLOYEE_SET_CHANGED"),
        PayrollReason::AuthorityChanged => TrpcError::new(
            TrpcCode::Conflict,
            "Payroll evidence changed after review; reload before recalculating",
        )
        .with_error_code("PAYROLL_AUTHORITY_CHANGED"),
        PayrollReason::Version => TrpcError::new(
            TrpcCode::Conflict,
            "The payroll record changed; reload before continuing",
        )
        .with_error_code("STALE_VERSION"),
        PayrollReason::State => TrpcError::new(
            TrpcCode::Conflict,
            "This payroll change is not valid for the current state",
        )
        .with_error_code("PAYROLL_STATE_INVALID"),
        PayrollReason::Blocked => TrpcError::new(
            TrpcCode::PreconditionFailed,
            "Complete and recalculate every payroll prerequisite before continuing",
        )
        .with_error_code("PAYROLL_PREREQUISITES_INCOMPLETE"),
        PayrollReason::Adjustment => TrpcError::new(
            TrpcCode::BadRequest,
            "The adjustment does not reference an approved employee result",
        )
        .with_error_code("PAYROLL_ADJUSTMENT_INVALID"),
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
        BusinessClockError::Db(e) => sanitize_payroll_err(TrpcError::from(e)),
    }
}

fn map_payroll_err(err: PayrollError) -> TrpcError {
    match err {
        PayrollError::Domain {
            reason,
            missing_date,
        } => map_reason(reason, missing_date),
        PayrollError::AuthorityIdentityChanged => TrpcError::new(
            TrpcCode::Forbidden,
            "Workforce authority changed; sign in again",
        )
        .with_error_code("AUTH_IDENTITY_CHANGED"),
        PayrollError::OverrideBadRequest(msg) => TrpcError::new(TrpcCode::BadRequest, msg),
        PayrollError::OverrideForbidden(msg) => TrpcError::new(TrpcCode::Forbidden, msg),
        PayrollError::OverrideNotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
        PayrollError::Clock(c) => map_clock_err(c),
        PayrollError::Db(e) => sanitize_payroll_err(TrpcError::from(e)),
    }
}

fn require_admin(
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
    Ok((user.clone(), tenant_id.to_string()))
}

// ============================================================================
// VALIDATION HELPERS (`trpc/schemas/payroll.ts`)
// ============================================================================

fn validate_identifier(raw: &str, field: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if len == 0 || len > 100 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid identifier")
            .with_zod_field_error(field, "Must be between 1 and 100 characters"));
    }
    Ok(trimmed.to_string())
}

fn validate_bounded_text(raw: &str, max: usize, field: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if len == 0 || len > max {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid text field")
            .with_zod_field_error(field, &format!("Must be between 1 and {max} characters")));
    }
    Ok(trimmed.to_string())
}

fn validate_reason(raw: &str, field: &str) -> Result<String, TrpcError> {
    let trimmed = raw.trim();
    let len = js_string_len(trimmed);
    if !(10..=500).contains(&len) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid reason")
            .with_zod_field_error(field, "Reason must be between 10 and 500 characters"));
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

fn validate_iso_datetime(raw: &str, field: &str) -> Result<String, TrpcError> {
    if DateTime::parse_from_rfc3339(raw).is_err() {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid datetime")
            .with_zod_field_error(field, "Invalid ISO datetime"));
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

fn validate_revision_num(v: i64, field: &str) -> Result<i64, TrpcError> {
    if !(1..=MAX_SAFE_INTEGER).contains(&v) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid revision")
            .with_zod_field_error(field, "Must be a positive integer"));
    }
    Ok(v)
}

fn validate_money(v: f64, field: &str) -> Result<f64, TrpcError> {
    if !v.is_finite() || v < 0.0 || v > MAX_PAYROLL_MONEY {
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

fn validate_limit(raw: Option<i64>, default: i64, max: i64) -> Result<i64, TrpcError> {
    let limit = raw.unwrap_or(default);
    if !(1..=max).contains(&limit) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid limit")
            .with_zod_field_error("limit", &format!("Limit must be between 1 and {max}")));
    }
    Ok(limit)
}

fn is_valid_concept_code(code: &str) -> bool {
    let bytes = code.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 50
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
}

fn is_valid_authority_token(token: &str) -> bool {
    token.len() == 64
        && token
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

// ============================================================================
// RAW INPUT STRUCTS
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SetAnnualOverrideRaw {
    year: i64,
    minimum_monthly_wage: i64,
    transport_assistance: i64,
    note: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProfileTermsRaw {
    user_id: String,
    site_id: String,
    country_code: String,
    identification_type: String,
    identification_number: String,
    contributor_type: String,
    #[serde(default)]
    contributor_subtype: Option<String>,
    contract_kind: String,
    integral_salary: bool,
    arl_risk_class: i64,
    #[serde(default)]
    health_entity: Option<String>,
    #[serde(default)]
    pension_entity: Option<String>,
    #[serde(default)]
    compensation_fund: Option<String>,
    transport_assistance_eligible: bool,
    payment_method: String,
    #[serde(default)]
    payment_account_last4: Option<String>,
    effective_from: String,
    #[serde(default)]
    effective_until: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ProfileCursorRaw {
    effective_from: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListProfilesRaw {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    site_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    user_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    on_date: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    include_voided: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<ProfileCursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetProfileRaw {
    id: String,
    site_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListProfileEventsRaw {
    id: String,
    site_id: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    before_version: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateProfileRaw {
    profile: ProfileTermsRaw,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EndProfileRaw {
    id: String,
    site_id: String,
    expected_version: i64,
    reason: String,
    effective_until: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReplaceProfileRaw {
    id: String,
    site_id: String,
    expected_version: i64,
    reason: String,
    profile: ProfileTermsRaw,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct VoidProfileRaw {
    id: String,
    site_id: String,
    expected_version: i64,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PeriodCursorRaw {
    from_date: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListPeriodsRaw {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<PeriodCursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetPeriodRaw {
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreatePeriodRaw {
    country_code: String,
    frequency: String,
    from_date: String,
    until_date: String,
    pay_date: String,
    currency_code: String,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClosePeriodRaw {
    id: String,
    expected_version: i64,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunCursorRaw {
    created_at: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ListRunsRaw {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    period_id: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    status: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<RunCursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetRunRaw {
    run_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RunRevisionCursorRaw {
    user_id: String,
    id: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GetRunRevisionRaw {
    run_id: String,
    revision: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<RunRevisionCursorRaw>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CreateRunRaw {
    period_id: String,
    kind: String,
    #[serde(default)]
    original_run_id: Option<String>,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ManualConceptRaw {
    category: String,
    code: String,
    label: String,
    amount: f64,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "status", deny_unknown_fields)]
enum WithholdingRaw {
    #[serde(rename = "review_required")]
    ReviewRequired,
    #[serde(rename = "complete", rename_all = "camelCase")]
    Complete { amount: f64, reason: String },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct EmployeeSettlementRaw {
    user_id: String,
    #[serde(deserialize_with = "required_nullable_i64")]
    payroll_days: Option<i64>,
    #[serde(deserialize_with = "required_nullable_i64")]
    ordinary_worked_seconds: Option<i64>,
    employee_classification: String,
    holiday_calendar_reviewed: bool,
    employee_rest_day_reviewed: bool,
    contribution_exemption: String,
    #[serde(deserialize_with = "required_nullable_f64")]
    contribution_base_amount: Option<f64>,
    transport_assistance: String,
    withholding: WithholdingRaw,
    benefits_reviewed: bool,
    review_reason: String,
    #[serde(default)]
    manual_concepts: Vec<ManualConceptRaw>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RecalculateRunRaw {
    run_id: String,
    expected_version: i64,
    authority_token: String,
    policy_acknowledged: bool,
    employees: Vec<EmployeeSettlementRaw>,
    reason: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct AdvanceRunRaw {
    run_id: String,
    expected_version: i64,
    expected_revision: i64,
    reason: String,
}

// ============================================================================
// PARSERS
// ============================================================================

fn parse_profile_terms(
    raw: ProfileTermsRaw,
) -> Result<PayrollEmployeeProfileTermsInput, TrpcError> {
    let user_id = validate_identifier(&raw.user_id, "profile.userId")?;
    let site_id = validate_identifier(&raw.site_id, "profile.siteId")?;
    if raw.country_code != "CO" {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid countryCode")
            .with_zod_field_error("countryCode", "Must be CO"));
    }
    let identification_type =
        validate_bounded_text(&raw.identification_type, 20, "profile.identificationType")?;
    let identification_number = validate_bounded_text(
        &raw.identification_number,
        40,
        "profile.identificationNumber",
    )?;
    let contributor_type =
        validate_bounded_text(&raw.contributor_type, 20, "profile.contributorType")?;
    let contributor_subtype = raw
        .contributor_subtype
        .as_deref()
        .map(|s| validate_bounded_text(s, 20, "profile.contributorSubtype"))
        .transpose()?;
    if !matches!(
        raw.contract_kind.as_str(),
        "indefinite" | "fixed_term" | "work_or_task" | "apprenticeship" | "other"
    ) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid contractKind")
            .with_zod_field_error("contractKind", "Unsupported contract kind"));
    }
    if !(1..=5).contains(&raw.arl_risk_class) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid arlRiskClass")
            .with_zod_field_error("arlRiskClass", "Must be between 1 and 5"));
    }
    let health_entity = raw
        .health_entity
        .as_deref()
        .map(|s| validate_bounded_text(s, 120, "profile.healthEntity"))
        .transpose()?;
    let pension_entity = raw
        .pension_entity
        .as_deref()
        .map(|s| validate_bounded_text(s, 120, "profile.pensionEntity"))
        .transpose()?;
    let compensation_fund = raw
        .compensation_fund
        .as_deref()
        .map(|s| validate_bounded_text(s, 120, "profile.compensationFund"))
        .transpose()?;
    if !matches!(raw.payment_method.as_str(), "cash" | "transfer" | "other") {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid paymentMethod")
                .with_zod_field_error("paymentMethod", "Unsupported payment method"),
        );
    }
    if let Some(ref last4) = raw.payment_account_last4
        && (last4.len() != 4 || !last4.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid paymentAccountLast4")
                .with_zod_field_error("paymentAccountLast4", "Must be 4 digits"),
        );
    }
    if raw.payment_method == "transfer" && raw.payment_account_last4.is_none() {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Transfer requires only the last four account digits",
        )
        .with_zod_field_error(
            "paymentAccountLast4",
            "Transfer requires only the last four account digits",
        ));
    }
    if raw.payment_method != "transfer" && raw.payment_account_last4.is_some() {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Account digits are only accepted for transfers",
        )
        .with_zod_field_error(
            "paymentAccountLast4",
            "Account digits are only accepted for transfers",
        ));
    }

    let effective_from = validate_date(&raw.effective_from, "profile.effectiveFrom")?;
    let effective_until = match raw.effective_until {
        None => None,
        Some(u) => {
            let valid = validate_date(&u, "profile.effectiveUntil")?;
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

    Ok(PayrollEmployeeProfileTermsInput {
        user_id,
        site_id,
        country_code: raw.country_code,
        identification_type,
        identification_number,
        contributor_type,
        contributor_subtype,
        contract_kind: raw.contract_kind,
        integral_salary: raw.integral_salary,
        arl_risk_class: raw.arl_risk_class,
        health_entity,
        pension_entity,
        compensation_fund,
        transport_assistance_eligible: raw.transport_assistance_eligible,
        payment_method: raw.payment_method,
        payment_account_last4: raw.payment_account_last4,
        effective_from,
        effective_until,
    })
}

fn parse_create_period(raw: CreatePeriodRaw) -> Result<CreatePayrollPeriodInput, TrpcError> {
    if raw.country_code != "CO" {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid countryCode")
            .with_zod_field_error("countryCode", "Must be CO"));
    }
    if !matches!(
        raw.frequency.as_str(),
        "weekly" | "biweekly" | "semimonthly" | "monthly" | "other"
    ) {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid frequency")
            .with_zod_field_error("frequency", "Unsupported payroll period frequency"));
    }
    if raw.currency_code != "COP" {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid currencyCode")
            .with_zod_field_error("currencyCode", "Must be COP"));
    }
    let from_date = validate_date(&raw.from_date, "fromDate")?;
    let until_date = validate_date(&raw.until_date, "untilDate")?;
    let pay_date = validate_date(&raw.pay_date, "payDate")?;
    let reason = validate_reason(&raw.reason, "reason")?;

    if until_date <= from_date {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "The exclusive period end must be after the start",
        )
        .with_zod_field_error(
            "untilDate",
            "The exclusive period end must be after the start",
        ));
    }
    if pay_date < from_date {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Pay date cannot precede the period start",
        )
        .with_zod_field_error("payDate", "Pay date cannot precede the period start"));
    }
    let from_nd = NaiveDate::parse_from_str(&from_date, "%Y-%m-%d").expect("validated");
    let until_nd = NaiveDate::parse_from_str(&until_date, "%Y-%m-%d").expect("validated");
    if until_nd.signed_duration_since(from_nd).num_days() > 31 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "A payroll period cannot exceed 31 calendar days",
        )
        .with_zod_field_error(
            "untilDate",
            "A payroll period cannot exceed 31 calendar days",
        ));
    }

    Ok(CreatePayrollPeriodInput {
        country_code: raw.country_code,
        frequency: raw.frequency,
        from_date,
        until_date,
        pay_date,
        currency_code: raw.currency_code,
        reason,
    })
}

fn parse_recalculate_run(raw: RecalculateRunRaw) -> Result<RecalculateRunInput, TrpcError> {
    let run_id = validate_identifier(&raw.run_id, "runId")?;
    let expected_version = validate_expected_version(raw.expected_version)?;
    if !is_valid_authority_token(&raw.authority_token) {
        return Err(
            TrpcError::new(TrpcCode::BadRequest, "Invalid authorityToken")
                .with_zod_field_error("authorityToken", "Must be a 64-char hex digest"),
        );
    }
    if raw.employees.is_empty() || raw.employees.len() > 500 {
        return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid employees")
            .with_zod_field_error("employees", "Must contain between 1 and 500 employees"));
    }
    let reason = validate_reason(&raw.reason, "reason")?;

    let mut seen_users: HashSet<String> = HashSet::new();
    let mut employees: Vec<EmployeeSettlementInput> = Vec::with_capacity(raw.employees.len());
    for emp in raw.employees {
        let user_id = validate_identifier(&emp.user_id, "employees.userId")?;
        if !seen_users.insert(user_id.clone()) {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Each employee can appear only once in a revision",
            )
            .with_zod_field_error(
                "employees",
                "Each employee can appear only once in a revision",
            ));
        }
        if let Some(days) = emp.payroll_days
            && !(0..=30).contains(&days)
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid payrollDays")
                .with_zod_field_error("payrollDays", "Must be between 0 and 30"));
        }
        if let Some(secs) = emp.ordinary_worked_seconds
            && !(0..=MAX_WORKED_SECONDS).contains(&secs)
        {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid ordinaryWorkedSeconds")
                    .with_zod_field_error("ordinaryWorkedSeconds", "Out of valid range"),
            );
        }
        if !matches!(
            emp.employee_classification.as_str(),
            "private_cst" | "review_required" | "unsupported"
        ) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid employeeClassification")
                    .with_zod_field_error("employeeClassification", "Unsupported classification"),
            );
        }
        if !matches!(
            emp.contribution_exemption.as_str(),
            "applies" | "does_not_apply" | "review_required"
        ) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid contributionExemption")
                    .with_zod_field_error("contributionExemption", "Unsupported exemption"),
            );
        }
        let contribution_base_amount = emp
            .contribution_base_amount
            .map(|v| validate_money(v, "contributionBaseAmount"))
            .transpose()?;
        if !matches!(
            emp.transport_assistance.as_str(),
            "applies" | "does_not_apply" | "review_required"
        ) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid transportAssistance")
                    .with_zod_field_error(
                        "transportAssistance",
                        "Unsupported transport assistance",
                    ),
            );
        }
        let withholding = match emp.withholding {
            WithholdingRaw::ReviewRequired => WithholdingInput::ReviewRequired,
            WithholdingRaw::Complete { amount, reason } => WithholdingInput::Complete {
                amount: validate_money(amount, "withholding.amount")?,
                reason: validate_reason(&reason, "withholding.reason")?,
            },
        };
        let review_reason = validate_reason(&emp.review_reason, "reviewReason")?;

        if emp.manual_concepts.len() > 100 {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Too many manual concepts")
                    .with_zod_field_error("manualConcepts", "At most 100 manual concepts allowed"),
            );
        }
        let mut seen_concepts: HashSet<(String, String)> = HashSet::new();
        let mut manual_concepts: Vec<ManualConceptInput> =
            Vec::with_capacity(emp.manual_concepts.len());
        for c in emp.manual_concepts {
            if !matches!(
                c.category.as_str(),
                "earning" | "deduction" | "employer_contribution"
            ) {
                return Err(
                    TrpcError::new(TrpcCode::BadRequest, "Invalid concept category")
                        .with_zod_field_error("manualConcepts.category", "Unsupported category"),
                );
            }
            let code = c.code.trim().to_string();
            if !is_valid_concept_code(&code) {
                return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid concept code")
                    .with_zod_field_error("manualConcepts.code", "Invalid concept code format"));
            }
            if is_automatic_concept_identity(&c.category, &code) {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Manual concepts cannot shadow an automatic concept",
                )
                .with_zod_field_error(
                    "manualConcepts.code",
                    "Manual concepts cannot shadow an automatic concept",
                ));
            }
            if !seen_concepts.insert((c.category.clone(), code.clone())) {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Concept code must be unique within its category",
                )
                .with_zod_field_error(
                    "manualConcepts.code",
                    "Concept code must be unique within its category",
                ));
            }
            let label = validate_bounded_text(&c.label, 120, "manualConcepts.label")?;
            let amount = validate_money(c.amount, "manualConcepts.amount")?;
            let c_reason = validate_reason(&c.reason, "manualConcepts.reason")?;
            manual_concepts.push(ManualConceptInput {
                category: c.category,
                code,
                label,
                amount,
                reason: c_reason,
            });
        }

        employees.push(EmployeeSettlementInput {
            user_id,
            payroll_days: emp.payroll_days,
            ordinary_worked_seconds: emp.ordinary_worked_seconds,
            employee_classification: emp.employee_classification,
            holiday_calendar_reviewed: emp.holiday_calendar_reviewed,
            employee_rest_day_reviewed: emp.employee_rest_day_reviewed,
            contribution_exemption: emp.contribution_exemption,
            contribution_base_amount,
            transport_assistance: emp.transport_assistance,
            withholding,
            benefits_reviewed: emp.benefits_reviewed,
            review_reason,
            manual_concepts,
        });
    }

    Ok(RecalculateRunInput {
        run_id,
        expected_version,
        authority_token: raw.authority_token,
        policy_acknowledged: raw.policy_acknowledged,
        employees,
        reason,
    })
}

fn ensure_site(conn: &pv_db::Connection, tenant_id: &str, site_id: &str) -> Result<(), TrpcError> {
    if !ensure_tenant_site(conn, tenant_id, site_id)
        .map_err(|e| sanitize_payroll_err(TrpcError::from(e)))?
    {
        return Err(TrpcError::new(
            TrpcCode::NotFound,
            "Site not found for this tenant",
        ));
    }
    Ok(())
}

// ============================================================================
// POLICY PROCEDURES (2)
// ============================================================================

pub async fn policy_status(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.policy.status") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let status = get_payroll_policy_status(conn, &tenant_id).map_err(map_payroll_err)?;
            Ok(serde_json::to_value(status).expect("policy status serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn policy_set_annual_override(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    const OP: &str = "workforce.payroll.policy.setAnnualOverride";
    let (user, tenant_id) = match require_admin(state, ctx, OP) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, OP, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed = (|| -> Result<(i64, i64, i64, String), TrpcError> {
        let raw: SetAnnualOverrideRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        if !(2027..=2099).contains(&raw.year) {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid year")
                .with_zod_field_error("year", "Year must be between 2027 and 2099"));
        }
        if !(1_000_000..=10_000_000).contains(&raw.minimum_monthly_wage) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid minimumMonthlyWage")
                    .with_zod_field_error(
                        "minimumMonthlyWage",
                        "Must be between 1000000 and 10000000",
                    ),
            );
        }
        if !(0..=5_000_000).contains(&raw.transport_assistance) {
            return Err(
                TrpcError::new(TrpcCode::BadRequest, "Invalid transportAssistance")
                    .with_zod_field_error("transportAssistance", "Must be between 0 and 5000000"),
            );
        }
        let note = raw.note.trim();
        let len = js_string_len(note);
        if !(5..=300).contains(&len) {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid note")
                .with_zod_field_error("note", "Note must be between 5 and 300 characters"));
        }
        Ok((
            raw.year,
            raw.minimum_monthly_wage,
            raw.transport_assistance,
            note.to_string(),
        ))
    })();
    let (year, minimum_monthly_wage, transport_assistance, note) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, OP, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, OP),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            set_tenant_payroll_annual_override_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &meta,
                year,
                minimum_monthly_wage,
                transport_assistance,
                &note,
            )
            .map_err(map_payroll_err)
        });
        match out {
            Ok(saved) => {
                let val = serde_json::to_value(&saved).expect("override serializes");
                finish_critical_command_ok(&db, &tenant_id, OP, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, OP, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

// ============================================================================
// PROFILE PROCEDURES (7)
// ============================================================================

pub async fn profiles_list(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.profiles.list") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw: ListProfilesRaw = match serde_json::from_value(input.unwrap_or_else(|| json!({}))) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let filters = (|| -> Result<ListPayrollProfilesInput, TrpcError> {
        let site_id = raw
            .site_id
            .as_deref()
            .map(|s| validate_identifier(s, "siteId"))
            .transpose()?;
        let user_id = raw
            .user_id
            .as_deref()
            .map(|s| validate_identifier(s, "userId"))
            .transpose()?;
        let on_date = raw
            .on_date
            .as_deref()
            .map(|d| validate_date(d, "onDate"))
            .transpose()?;
        let cursor = match raw.cursor {
            None => None,
            Some(c) => Some((
                validate_date(&c.effective_from, "cursor.effectiveFrom")?,
                validate_identifier(&c.id, "cursor.id")?,
            )),
        };
        let limit = validate_limit(raw.limit, 50, 100)?;
        Ok(ListPayrollProfilesInput {
            site_id,
            user_id,
            on_date,
            include_voided: raw.include_voided.unwrap_or(false),
            cursor,
            limit,
        })
    })();
    let filters = match filters {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            if let Some(ref sid) = filters.site_id {
                ensure_site(conn, &tenant_id, sid)?;
            }
            let page = list_payroll_profiles(conn, &tenant_id, &filters)
                .map_err(|e| sanitize_payroll_err(TrpcError::from(e)))?;
            Ok(serde_json::to_value(page).expect("profiles page serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn profiles_get(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.profiles.get") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw: GetProfileRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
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
            ensure_site(conn, &tenant_id, &site_id)?;
            let row =
                get_payroll_profile(conn, &tenant_id, &site_id, &id).map_err(map_payroll_err)?;
            Ok(serde_json::to_value(row).expect("profile serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn profiles_events(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.profiles.events") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw: ListProfileEventsRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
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
        validate_limit(raw.limit, 50, 100),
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
            ensure_site(conn, &tenant_id, &site_id)?;
            let page =
                list_payroll_profile_events(conn, &tenant_id, &site_id, &id, before_version, limit)
                    .map_err(map_payroll_err)?;
            Ok(serde_json::to_value(page).expect("profile events serialize"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn profiles_create(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    const OP: &str = "workforce.payroll.profiles.create";
    let (user, tenant_id) = match require_admin(state, ctx, OP) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, OP, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed = (|| -> Result<(PayrollEmployeeProfileTermsInput, String), TrpcError> {
        let raw: CreateProfileRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok((
            parse_profile_terms(raw.profile)?,
            validate_reason(&raw.reason, "reason")?,
        ))
    })();
    let (profile, reason) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, OP, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            ensure_site(conn, &tenant_id, &profile.site_id)?;
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, OP),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            create_payroll_profile_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &profile,
                &reason,
            )
            .map_err(map_payroll_err)
        });
        match out {
            Ok(created) => {
                let val = serde_json::to_value(&created).expect("profile result serializes");
                finish_critical_command_ok(&db, &tenant_id, OP, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, OP, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

pub async fn profiles_end(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    const OP: &str = "workforce.payroll.profiles.end";
    let (user, tenant_id) = match require_admin(state, ctx, OP) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, OP, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed = (|| -> Result<(PayrollProfileTargetInput, String), TrpcError> {
        let raw: EndProfileRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok((
            PayrollProfileTargetInput {
                id: validate_identifier(&raw.id, "id")?,
                site_id: validate_identifier(&raw.site_id, "siteId")?,
                expected_version: validate_expected_version(raw.expected_version)?,
                reason: validate_reason(&raw.reason, "reason")?,
            },
            validate_date(&raw.effective_until, "effectiveUntil")?,
        ))
    })();
    let (target, effective_until) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, OP, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            ensure_site(conn, &tenant_id, &target.site_id)?;
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, OP),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            end_payroll_profile_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &target,
                &effective_until,
            )
            .map_err(map_payroll_err)
        });
        match out {
            Ok(ended) => {
                let val = serde_json::to_value(&ended).expect("profile result serializes");
                finish_critical_command_ok(&db, &tenant_id, OP, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, OP, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

pub async fn profiles_replace(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    const OP: &str = "workforce.payroll.profiles.replace";
    let (user, tenant_id) = match require_admin(state, ctx, OP) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, OP, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed =
        (|| -> Result<(PayrollProfileTargetInput, PayrollEmployeeProfileTermsInput), TrpcError> {
            let raw: ReplaceProfileRaw = serde_json::from_value(raw_for_hash)
                .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
            Ok((
                PayrollProfileTargetInput {
                    id: validate_identifier(&raw.id, "id")?,
                    site_id: validate_identifier(&raw.site_id, "siteId")?,
                    expected_version: validate_expected_version(raw.expected_version)?,
                    reason: validate_reason(&raw.reason, "reason")?,
                },
                parse_profile_terms(raw.profile)?,
            ))
        })();
    let (target, profile) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, OP, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            ensure_site(conn, &tenant_id, &target.site_id)?;
            ensure_site(conn, &tenant_id, &profile.site_id)?;
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, OP),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            replace_payroll_profile_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &target,
                &profile,
            )
            .map_err(map_payroll_err)
        });
        match out {
            Ok(replaced) => {
                let val = serde_json::to_value(&replaced).expect("profile result serializes");
                finish_critical_command_ok(&db, &tenant_id, OP, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, OP, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

pub async fn profiles_void(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    const OP: &str = "workforce.payroll.profiles.void";
    let (user, tenant_id) = match require_admin(state, ctx, OP) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, OP, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed = (|| -> Result<PayrollProfileTargetInput, TrpcError> {
        let raw: VoidProfileRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok(PayrollProfileTargetInput {
            id: validate_identifier(&raw.id, "id")?,
            site_id: validate_identifier(&raw.site_id, "siteId")?,
            expected_version: validate_expected_version(raw.expected_version)?,
            reason: validate_reason(&raw.reason, "reason")?,
        })
    })();
    let target = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, OP, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            ensure_site(conn, &tenant_id, &target.site_id)?;
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, OP),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            void_payroll_profile_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &target,
            )
            .map_err(map_payroll_err)
        });
        match out {
            Ok(voided) => {
                let val = serde_json::to_value(&voided).expect("profile result serializes");
                finish_critical_command_ok(&db, &tenant_id, OP, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, OP, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

// ============================================================================
// PERIOD PROCEDURES (4)
// ============================================================================

pub async fn periods_list(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.periods.list") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw: ListPeriodsRaw = match serde_json::from_value(input.unwrap_or_else(|| json!({}))) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let filters = (|| -> Result<ListPayrollPeriodsInput, TrpcError> {
        if let Some(ref st) = raw.status
            && !matches!(st.as_str(), "open" | "closed")
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid status")
                .with_zod_field_error("status", "Must be open or closed"));
        }
        let cursor = match raw.cursor {
            None => None,
            Some(c) => Some((
                validate_date(&c.from_date, "cursor.fromDate")?,
                validate_identifier(&c.id, "cursor.id")?,
            )),
        };
        let limit = validate_limit(raw.limit, 50, 100)?;
        Ok(ListPayrollPeriodsInput {
            status: raw.status,
            cursor,
            limit,
        })
    })();
    let filters = match filters {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let page = list_payroll_periods(conn, &tenant_id, &filters)
                .map_err(|e| sanitize_payroll_err(TrpcError::from(e)))?;
            Ok(serde_json::to_value(page).expect("periods page serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn periods_get(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.periods.get") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw: GetPeriodRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let id = match validate_identifier(&raw.id, "id") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let row = get_payroll_period(conn, &tenant_id, &id).map_err(map_payroll_err)?;
            Ok(serde_json::to_value(row).expect("period serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn periods_create(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    const OP: &str = "workforce.payroll.periods.create";
    let (user, tenant_id) = match require_admin(state, ctx, OP) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, OP, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed = (|| -> Result<CreatePayrollPeriodInput, TrpcError> {
        let raw: CreatePeriodRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        parse_create_period(raw)
    })();
    let period_input = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, OP, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, OP),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            create_payroll_period_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &period_input,
            )
            .map_err(map_payroll_err)
        });
        match out {
            Ok(created) => {
                let val = serde_json::to_value(&created).expect("period result serializes");
                finish_critical_command_ok(&db, &tenant_id, OP, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, OP, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

pub async fn periods_close(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    const OP: &str = "workforce.payroll.periods.close";
    let (user, tenant_id) = match require_admin(state, ctx, OP) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, OP, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed = (|| -> Result<(String, i64, String), TrpcError> {
        let raw: ClosePeriodRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok((
            validate_identifier(&raw.id, "id")?,
            validate_expected_version(raw.expected_version)?,
            validate_reason(&raw.reason, "reason")?,
        ))
    })();
    let (id, expected_version, reason) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, OP, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, OP),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            close_payroll_period_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &id,
                expected_version,
                &reason,
            )
            .map_err(map_payroll_err)
        });
        match out {
            Ok(closed) => {
                let val = serde_json::to_value(&closed).expect("period result serializes");
                finish_critical_command_ok(&db, &tenant_id, OP, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, OP, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

// ============================================================================
// RUN PROCEDURES (8)
// ============================================================================

pub async fn runs_list(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.runs.list") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw: ListRunsRaw = match serde_json::from_value(input.unwrap_or_else(|| json!({}))) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let filters = (|| -> Result<ListPayrollRunsInput, TrpcError> {
        let period_id = raw
            .period_id
            .as_deref()
            .map(|p| validate_identifier(p, "periodId"))
            .transpose()?;
        if let Some(ref st) = raw.status
            && !matches!(st.as_str(), "draft" | "reviewed" | "approved")
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid status")
                .with_zod_field_error("status", "Must be draft, reviewed, or approved"));
        }
        let cursor = match raw.cursor {
            None => None,
            Some(c) => Some((
                validate_iso_datetime(&c.created_at, "cursor.createdAt")?,
                validate_identifier(&c.id, "cursor.id")?,
            )),
        };
        let limit = validate_limit(raw.limit, 50, 100)?;
        Ok(ListPayrollRunsInput {
            period_id,
            status: raw.status,
            cursor,
            limit,
        })
    })();
    let filters = match filters {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let page = list_payroll_runs(conn, &tenant_id, &filters)
                .map_err(|e| sanitize_payroll_err(TrpcError::from(e)))?;
            Ok(serde_json::to_value(page).expect("runs page serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn runs_get(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.runs.get") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw: GetRunRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let run_id = match validate_identifier(&raw.run_id, "runId") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let detail = get_payroll_run(conn, &tenant_id, &run_id).map_err(map_payroll_err)?;
            Ok(serde_json::to_value(detail).expect("run detail serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn runs_revision(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.runs.revision") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw: GetRunRevisionRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    struct ParsedRevisionQuery {
        run_id: String,
        revision: i64,
        cursor: Option<(String, String)>,
        limit: i64,
    }
    let parsed = (|| -> Result<ParsedRevisionQuery, TrpcError> {
        let run_id = validate_identifier(&raw.run_id, "runId")?;
        let revision = validate_revision_num(raw.revision, "revision")?;
        let cursor = match raw.cursor {
            None => None,
            Some(c) => Some((
                validate_identifier(&c.user_id, "cursor.userId")?,
                validate_identifier(&c.id, "cursor.id")?,
            )),
        };
        let limit = validate_limit(raw.limit, 25, 50)?;
        Ok(ParsedRevisionQuery {
            run_id,
            revision,
            cursor,
            limit,
        })
    })();
    let ParsedRevisionQuery {
        run_id,
        revision,
        cursor,
        limit,
    } = match parsed {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let cursor_ref = cursor.as_ref().map(|(u, i)| (u.as_str(), i.as_str()));
            let detail =
                get_payroll_run_revision(conn, &tenant_id, &run_id, revision, cursor_ref, limit)
                    .map_err(map_payroll_err)?;
            Ok(serde_json::to_value(detail).expect("run revision serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn runs_preparation(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_admin(state, ctx, "workforce.payroll.runs.preparation") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw: GetRunRaw = match serde_json::from_value(input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let run_id = match validate_identifier(&raw.run_id, "runId") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || {
        db.with_conn(|conn| {
            let prep =
                get_payroll_run_preparation(conn, &tenant_id, &run_id).map_err(map_payroll_err)?;
            Ok(serde_json::to_value(prep).expect("run preparation serializes"))
        })
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res.map(ProcedureOutput::ok))
}

pub async fn runs_create(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    const OP: &str = "workforce.payroll.runs.create";
    let (user, tenant_id) = match require_admin(state, ctx, OP) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, OP, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed = (|| -> Result<(String, String, Option<String>, String), TrpcError> {
        let raw: CreateRunRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        let period_id = validate_identifier(&raw.period_id, "periodId")?;
        if !matches!(raw.kind.as_str(), "regular" | "adjustment") {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid kind")
                .with_zod_field_error("kind", "Must be regular or adjustment"));
        }
        let original_run_id = raw
            .original_run_id
            .as_deref()
            .map(|id| validate_identifier(id, "originalRunId"))
            .transpose()?;
        if (raw.kind == "regular") != original_run_id.is_none() {
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Only adjustment runs reference an approved original run",
            )
            .with_zod_field_error(
                "originalRunId",
                "Only adjustment runs reference an approved original run",
            ));
        }
        let reason = validate_reason(&raw.reason, "reason")?;
        Ok((period_id, raw.kind, original_run_id, reason))
    })();
    let (period_id, kind, original_run_id, reason) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, OP, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, OP),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            create_payroll_run_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &period_id,
                &kind,
                original_run_id.as_deref(),
                &reason,
            )
            .map_err(map_payroll_err)
        });
        match out {
            Ok(created) => {
                let val = serde_json::to_value(&created).expect("run result serializes");
                finish_critical_command_ok(&db, &tenant_id, OP, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, OP, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

pub async fn runs_recalculate(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    const OP: &str = "workforce.payroll.runs.recalculate";
    let (user, tenant_id) = match require_admin(state, ctx, OP) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, OP, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed = (|| -> Result<RecalculateRunInput, TrpcError> {
        let raw: RecalculateRunRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        parse_recalculate_run(raw)
    })();
    let recalc_input = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, OP, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, OP),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            recalculate_payroll_run_tx(
                conn,
                anchor.as_ref(),
                &tenant_id,
                &user.id,
                &user.role,
                &meta,
                &recalc_input,
            )
            .map_err(map_payroll_err)
        });
        match out {
            Ok(updated) => {
                let val = serde_json::to_value(&updated).expect("run result serializes");
                finish_critical_command_ok(&db, &tenant_id, OP, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, OP, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

async fn runs_advance(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
    op: &'static str,
    approve: bool,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, op) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
    };
    let raw_for_hash = input.clone().unwrap_or(Value::Null);
    let cmd =
        match begin_critical_command_async(&state.db, ctx, &user, &tenant_id, op, &raw_for_hash)
            .await
        {
            Ok(CriticalCommandGate::Cached(val)) => {
                return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val)));
            }
            Ok(CriticalCommandGate::Proceed(c)) => c,
            Err(e) => return ProcedureOutcome::Handled(Err(sanitize_payroll_err(e))),
        };

    let parsed = (|| -> Result<(String, i64, i64, String), TrpcError> {
        let raw: AdvanceRunRaw = serde_json::from_value(raw_for_hash)
            .map_err(|e| TrpcError::new(TrpcCode::BadRequest, format!("Invalid input: {e}")))?;
        Ok((
            validate_identifier(&raw.run_id, "runId")?,
            validate_expected_version(raw.expected_version)?,
            validate_revision_num(raw.expected_revision, "expectedRevision")?,
            validate_reason(&raw.reason, "reason")?,
        ))
    })();
    let (run_id, expected_version, expected_revision, reason) = match parsed {
        Ok(v) => v,
        Err(err) => {
            finish_critical_command_err_async(&state.db, &tenant_id, op, cmd, &err).await;
            return ProcedureOutcome::Handled(Err(err));
        }
    };

    let db = state.db.clone();
    let anchor = state.audit_anchor.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db.with_conn(|conn| {
            let meta = EmployeeShiftCommandMeta {
                lookup: cmd.lookup(&tenant_id, op),
                identity: cmd.identity(),
                reservation_id: &cmd.reservation_id,
                request_hash: &cmd.request_hash,
                operation_id: &cmd.envelope.operation_id,
            };
            let r = if approve {
                approve_payroll_run_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    &user.role,
                    &meta,
                    &run_id,
                    expected_version,
                    expected_revision,
                    &reason,
                )
            } else {
                review_payroll_run_tx(
                    conn,
                    anchor.as_ref(),
                    &tenant_id,
                    &user.id,
                    &user.role,
                    &meta,
                    &run_id,
                    expected_version,
                    expected_revision,
                    &reason,
                )
            };
            r.map_err(map_payroll_err)
        });
        match out {
            Ok(advanced) => {
                let val = serde_json::to_value(&advanced).expect("run result serializes");
                finish_critical_command_ok(&db, &tenant_id, op, &cmd, &val, &[]);
                Ok(ProcedureOutput::ok(val))
            }
            Err(err) => {
                let sanitized = sanitize_payroll_err(err);
                if let Some(committed) =
                    finish_critical_command_err(&db, &tenant_id, op, &cmd, &sanitized)
                {
                    return Ok(ProcedureOutput::ok(committed));
                }
                Err(sanitized)
            }
        }
    })
    .await
    .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string()))
    .and_then(|r| r)
    .map_err(sanitize_payroll_err);
    ProcedureOutcome::Handled(res)
}

pub async fn runs_review(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    runs_advance(state, ctx, input, "workforce.payroll.runs.review", false).await
}

pub async fn runs_approve(
    state: &AppState,
    ctx: &RequestContext,
    input: Option<Value>,
) -> ProcedureOutcome {
    runs_advance(state, ctx, input, "workforce.payroll.runs.approve", true).await
}
