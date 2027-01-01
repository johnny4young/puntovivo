//! Private Colombia pre-payroll repository (`workforce.payroll.*`), matching:
//! - `packages/server/src/application/payroll/{errors,periods,profiles,runs}.ts`
//! - `packages/server/src/services/payroll/{annual-overrides,attendance,contract-evidence,preparation,reads}.ts`

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::parse_tenant_settings;
use crate::employee_shifts::EmployeeShiftCommandMeta;
use crate::idempotency::{complete_command_in_tx, hash_canonical_input};
use crate::labor_policy::{duration_seconds, parse_workforce_date, zoned_wall_time_to_iso};
use crate::locale::{
    BusinessClockError, TenantBusinessClock, assert_tenant_business_clock_current,
    resolve_tenant_business_clock,
};
use crate::workforce_payroll_calc::{
    CalcContractInput, CalcManualConceptInput, CalcReviewSourceRefs, CalcSettlementInput,
    CalcWithholdingInput, ColombiaPayrollPolicy, ColombiaPayrollPolicyWindowResult,
    ColombiaPrePayrollInput, ColombiaPrePayrollResult, MAX_PAYROLL_MONEY,
    PayrollAnnualParameterOverride, PolicyHorizon, blocked_result, calculate_colombia_pre_payroll,
    get_colombia_payroll_policy_horizon, is_provisional_override_allowed_year, js_num, js_opt_num,
    list_colombia_payroll_policies, resolve_colombia_payroll_policy_segments,
    try_round_money_to_safe_cents,
};
use crate::{DbError, js_string_len, nanoid_21, now_iso_utc};

const MAX_EMPLOYEES: usize = 500;
const MAX_EVIDENCE_ROWS: usize = 25_000;
const SQL_CHUNK_SIZE: usize = 800;
const MAX_SAFE_INTEGER_I64: i64 = 9_007_199_254_740_991;

// ============================================================================
// ERRORS
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PayrollReason {
    NotFound,
    Country,
    Currency,
    Policy,
    ProfileOverlap,
    PeriodOverlap,
    RegularRunExists,
    EmployeeSet,
    AuthorityChanged,
    Version,
    State,
    Blocked,
    Adjustment,
}

#[derive(Debug)]
pub enum PayrollError {
    Domain {
        reason: PayrollReason,
        missing_date: Option<String>,
    },
    AuthorityIdentityChanged,
    OverrideBadRequest(String),
    OverrideForbidden(String),
    OverrideNotFound(String),
    Clock(BusinessClockError),
    Db(DbError),
}

impl PayrollError {
    pub fn domain(reason: PayrollReason) -> Self {
        Self::Domain {
            reason,
            missing_date: None,
        }
    }

    pub fn policy_missing(missing_date: String) -> Self {
        Self::Domain {
            reason: PayrollReason::Policy,
            missing_date: Some(missing_date),
        }
    }
}

impl From<DbError> for PayrollError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for PayrollError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

impl From<BusinessClockError> for PayrollError {
    fn from(value: BusinessClockError) -> Self {
        Self::Clock(value)
    }
}

fn parse_json_col(raw: &str, col_idx: usize) -> rusqlite::Result<Value> {
    serde_json::from_str(raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(col_idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn parse_string_vec_col(raw: &str, col_idx: usize) -> rusqlite::Result<Vec<String>> {
    serde_json::from_str(raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(col_idx, rusqlite::types::Type::Text, Box::new(e))
    })
}

fn json_money(v: f64) -> Value {
    let clean = if v == 0.0 { 0.0 } else { v };
    if clean.is_finite()
        && clean.fract() == 0.0
        && clean >= (i64::MIN as f64)
        && clean <= (i64::MAX as f64)
    {
        Value::from(clean as i64)
    } else {
        json!(clean)
    }
}

// ============================================================================
// SHARED TRANSACTION GUARD (`withPayrollWriter`)
// ============================================================================

fn with_payroll_tx<T, F>(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    action: F,
) -> Result<T, PayrollError>
where
    F: FnOnce(&Transaction<'_>, &TenantBusinessClock) -> Result<T, PayrollError>,
{
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    if clock.country_code != "CO" {
        return Err(PayrollError::domain(PayrollReason::Country));
    }
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let live_role: Option<String> = tx
        .query_row(
            "SELECT role FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, actor_id],
            |r| r.get(0),
        )
        .optional()?;
    let tenant_active: Option<String> = tx
        .query_row(
            "SELECT id FROM tenants WHERE id = ?1 AND is_active = 1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if tenant_active.is_none()
        || live_role.as_deref() != Some(actor_role)
        || live_role.as_deref() != Some("admin")
    {
        return Err(PayrollError::AuthorityIdentityChanged);
    }
    assert_tenant_business_clock_current(&tx, tenant_id, &clock, Utc::now())?;
    let out = action(&tx, &clock)?;
    tx.commit()?;
    Ok(out)
}

// ============================================================================
// POLICY STATUS & ANNUAL OVERRIDES (`services/payroll/annual-overrides.ts`)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollPolicyStatusResponse {
    pub business_date: String,
    pub horizon: PolicyHorizon,
    pub policies: Vec<ColombiaPayrollPolicy>,
    pub overrides: BTreeMap<String, PayrollAnnualParameterOverride>,
}

fn parse_valid_override_entry(key: &str, val: &Value) -> Option<PayrollAnnualParameterOverride> {
    if key.len() != 4 || !key.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let obj = val.as_object()?;
    let year = obj.get("year")?.as_i64()?;
    let minimum_monthly_wage = obj.get("minimumMonthlyWage")?.as_i64()?;
    let transport_assistance = obj.get("transportAssistance")?.as_i64()?;
    let note_raw = obj.get("note")?.as_str()?;
    let updated_at = obj.get("updatedAt")?.as_str()?;
    let updated_by_user_id = obj.get("updatedByUserId")?.as_str()?;

    if !(2027..=2099).contains(&year) || year.to_string() != key {
        return None;
    }
    if !is_provisional_override_allowed_year(year) {
        return None;
    }
    if !(1_000_000..=10_000_000).contains(&minimum_monthly_wage) {
        return None;
    }
    if !(0..=5_000_000).contains(&transport_assistance) {
        return None;
    }
    let note = note_raw.trim();
    let note_len = js_string_len(note);
    if !(5..=300).contains(&note_len) {
        return None;
    }
    if updated_at.is_empty() || updated_by_user_id.is_empty() {
        return None;
    }

    Some(PayrollAnnualParameterOverride {
        year,
        minimum_monthly_wage,
        transport_assistance,
        note: note.to_string(),
        updated_at: updated_at.to_string(),
        updated_by_user_id: updated_by_user_id.to_string(),
    })
}

pub fn read_tenant_payroll_annual_overrides(
    conn: &Connection,
    tenant_id: &str,
) -> Result<BTreeMap<String, PayrollAnnualParameterOverride>, DbError> {
    let settings_raw: Option<Option<String>> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(Some(raw)) = settings_raw else {
        return Ok(BTreeMap::new());
    };
    let Value::Object(settings) = parse_tenant_settings(Some(&raw))? else {
        return Ok(BTreeMap::new());
    };
    let Some(Value::Object(raw_overrides)) = settings.get("payrollAnnualOverrides") else {
        return Ok(BTreeMap::new());
    };
    let mut result = BTreeMap::new();
    for (key, value) in raw_overrides {
        if let Some(entry) = parse_valid_override_entry(key, value) {
            result.insert(key.clone(), entry);
        }
    }
    Ok(result)
}

pub fn get_payroll_policy_status(
    conn: &Connection,
    tenant_id: &str,
) -> Result<PayrollPolicyStatusResponse, PayrollError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    let overrides = read_tenant_payroll_annual_overrides(conn, tenant_id)?;
    let horizon = get_colombia_payroll_policy_horizon(&clock.business_date);
    let policies = if clock.country_code == "CO" {
        list_colombia_payroll_policies()
    } else {
        Vec::new()
    };
    Ok(PayrollPolicyStatusResponse {
        business_date: clock.business_date,
        horizon,
        policies,
        overrides,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn set_tenant_payroll_annual_override_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    year: i64,
    minimum_monthly_wage: i64,
    transport_assistance: i64,
    note: &str,
) -> Result<PayrollAnnualParameterOverride, PayrollError> {
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    if clock.country_code != "CO" {
        return Err(PayrollError::domain(PayrollReason::Country));
    }
    if !is_provisional_override_allowed_year(year) {
        return Err(PayrollError::OverrideBadRequest(format!(
            "Annual payroll parameter overrides are only supported for provisional policy years (got {year})"
        )));
    }
    let now = clock.now_iso;
    let entry = PayrollAnnualParameterOverride {
        year,
        minimum_monthly_wage,
        transport_assistance,
        note: note.trim().to_string(),
        updated_at: now.clone(),
        updated_by_user_id: actor_id.to_string(),
    };

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let actor_row: Option<(String, Option<bool>)> = tx
        .query_row(
            "SELECT role, is_active FROM users WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![actor_id, tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    match actor_row {
        Some((role, Some(true))) if role == "admin" => {}
        _ => {
            return Err(PayrollError::OverrideForbidden(
                "Only an active administrator can confirm annual payroll parameters".to_string(),
            ));
        }
    }

    let tenant_row: Option<Option<String>> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 AND is_active = 1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(existing_settings_raw) = tenant_row else {
        return Err(PayrollError::OverrideNotFound(
            "Tenant not found".to_string(),
        ));
    };

    let year_prefix = format!("{year}-%");
    let reviewed_run: Option<String> = tx
        .query_row(
            "SELECT pr.id
             FROM payroll_runs pr
             INNER JOIN payroll_periods pp ON pr.period_id = pp.id
             WHERE pr.tenant_id = ?1
               AND pr.kind = 'regular'
               AND pr.status = 'reviewed'
               AND pp.from_date LIKE ?2
             LIMIT 1",
            params![tenant_id, year_prefix],
            |r| r.get(0),
        )
        .optional()?;
    if reviewed_run.is_some() {
        return Err(PayrollError::domain(PayrollReason::State));
    }

    let mut existing_settings: Map<String, Value> =
        parse_tenant_settings(existing_settings_raw.as_deref())?
            .as_object()
            .cloned()
            .unwrap_or_default();

    let mut raw_overrides: Map<String, Value> = existing_settings
        .get("payrollAnnualOverrides")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();

    let current_overrides = read_tenant_payroll_annual_overrides(&tx, tenant_id)?;
    let year_key = year.to_string();
    let before = current_overrides.get(&year_key);

    let entry_val = serde_json::to_value(&entry).expect("override serializes");
    raw_overrides.insert(year_key, entry_val.clone());
    existing_settings.insert(
        "payrollAnnualOverrides".to_string(),
        Value::Object(raw_overrides),
    );
    let next_settings_str =
        serde_json::to_string(&Value::Object(existing_settings)).expect("settings serialize");

    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![next_settings_str, now, tenant_id],
    )?;

    let before_json = before.map(|b| {
        json!({
            "year": b.year,
            "minimumMonthlyWage": b.minimum_monthly_wage,
            "transportAssistance": b.transport_assistance,
            "note": b.note,
        })
    });
    let after_json = json!({
        "year": entry.year,
        "minimumMonthlyWage": entry.minimum_monthly_wage,
        "transportAssistance": entry.transport_assistance,
        "note": entry.note,
    });
    let metadata_json = json!({
        "year": entry.year,
        "note": entry.note,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "payroll_policy.annual_override.updated",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: before_json.as_ref(),
            after: Some(&after_json),
            metadata: Some(&metadata_json),
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: Some(&now),
        },
    )?;

    complete_command_in_tx(
        &tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &entry_val,
    )?;

    tx.commit()?;
    Ok(entry)
}

// ============================================================================
// PROFILES TYPES, READS & WRITES
// ============================================================================

#[derive(Debug, Clone)]
pub struct PayrollEmployeeProfileTermsInput {
    pub user_id: String,
    pub site_id: String,
    pub country_code: String,
    pub identification_type: String,
    pub identification_number: String,
    pub contributor_type: String,
    pub contributor_subtype: Option<String>,
    pub contract_kind: String,
    pub integral_salary: bool,
    pub arl_risk_class: i64,
    pub health_entity: Option<String>,
    pub pension_entity: Option<String>,
    pub compensation_fund: Option<String>,
    pub transport_assistance_eligible: bool,
    pub payment_method: String,
    pub payment_account_last4: Option<String>,
    pub effective_from: String,
    pub effective_until: Option<String>,
}

#[derive(Debug, Clone)]
pub struct PayrollProfileTargetInput {
    pub id: String,
    pub site_id: String,
    pub expected_version: i64,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollEmployeeProfileRow {
    pub id: String,
    pub tenant_id: String,
    pub user_id: String,
    pub site_id: String,
    pub country_code: String,
    pub identification_type: String,
    pub identification_number: String,
    pub contributor_type: String,
    pub contributor_subtype: Option<String>,
    pub contract_kind: String,
    pub integral_salary: bool,
    pub arl_risk_class: i64,
    pub health_entity: Option<String>,
    pub pension_entity: Option<String>,
    pub compensation_fund: Option<String>,
    pub transport_assistance_eligible: bool,
    pub payment_method: String,
    pub payment_account_last4: Option<String>,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub predecessor_id: Option<String>,
    pub version: i64,
    pub voided_at: Option<String>,
    pub created_by_user_id: String,
    pub updated_by_user_id: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollEmployeeProfileSnapshot {
    pub user_id: String,
    pub site_id: String,
    pub country_code: String,
    pub identification_type: String,
    pub identification_number: String,
    pub contributor_type: String,
    pub contributor_subtype: Option<String>,
    pub contract_kind: String,
    pub integral_salary: bool,
    pub arl_risk_class: i64,
    pub health_entity: Option<String>,
    pub pension_entity: Option<String>,
    pub compensation_fund: Option<String>,
    pub transport_assistance_eligible: bool,
    pub payment_method: String,
    pub payment_account_last4: Option<String>,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub version: i64,
    pub voided_at: Option<String>,
}

fn profile_to_snapshot(row: &PayrollEmployeeProfileRow) -> PayrollEmployeeProfileSnapshot {
    PayrollEmployeeProfileSnapshot {
        user_id: row.user_id.clone(),
        site_id: row.site_id.clone(),
        country_code: row.country_code.clone(),
        identification_type: row.identification_type.clone(),
        identification_number: row.identification_number.clone(),
        contributor_type: row.contributor_type.clone(),
        contributor_subtype: row.contributor_subtype.clone(),
        contract_kind: row.contract_kind.clone(),
        integral_salary: row.integral_salary,
        arl_risk_class: row.arl_risk_class,
        health_entity: row.health_entity.clone(),
        pension_entity: row.pension_entity.clone(),
        compensation_fund: row.compensation_fund.clone(),
        transport_assistance_eligible: row.transport_assistance_eligible,
        payment_method: row.payment_method.clone(),
        payment_account_last4: row.payment_account_last4.clone(),
        effective_from: row.effective_from.clone(),
        effective_until: row.effective_until.clone(),
        version: row.version,
        voided_at: row.voided_at.clone(),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollEmployeeProfileListItem {
    #[serde(flatten)]
    pub profile: PayrollEmployeeProfileRow,
    pub user_name: String,
    pub user_active: bool,
    pub site_name: String,
    pub site_active: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollProfileCursor {
    pub effective_from: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollProfilesPage {
    pub items: Vec<PayrollEmployeeProfileListItem>,
    pub next_cursor: Option<PayrollProfileCursor>,
}

#[derive(Debug, Clone)]
pub struct ListPayrollProfilesInput {
    pub site_id: Option<String>,
    pub user_id: Option<String>,
    pub on_date: Option<String>,
    pub include_voided: bool,
    pub cursor: Option<(String, String)>,
    pub limit: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollEmployeeProfileEventRow {
    pub id: String,
    pub tenant_id: String,
    pub profile_id: String,
    pub version: i64,
    pub kind: String,
    pub actor_id: String,
    pub operation_id: String,
    pub reason: String,
    pub before: Option<Value>,
    pub after: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollProfileEventsPage {
    pub items: Vec<PayrollEmployeeProfileEventRow>,
    pub next_cursor: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollProfileMutationResult {
    pub id: String,
    pub site_id: String,
    pub version: i64,
}

fn map_profile_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PayrollEmployeeProfileRow> {
    Ok(PayrollEmployeeProfileRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        user_id: r.get(2)?,
        site_id: r.get(3)?,
        country_code: r.get(4)?,
        identification_type: r.get(5)?,
        identification_number: r.get(6)?,
        contributor_type: r.get(7)?,
        contributor_subtype: r.get(8)?,
        contract_kind: r.get(9)?,
        integral_salary: r.get::<_, i64>(10)? != 0,
        arl_risk_class: r.get(11)?,
        health_entity: r.get(12)?,
        pension_entity: r.get(13)?,
        compensation_fund: r.get(14)?,
        transport_assistance_eligible: r.get::<_, i64>(15)? != 0,
        payment_method: r.get(16)?,
        payment_account_last4: r.get(17)?,
        effective_from: r.get(18)?,
        effective_until: r.get(19)?,
        predecessor_id: r.get(20)?,
        version: r.get(21)?,
        voided_at: r.get(22)?,
        created_by_user_id: r.get(23)?,
        updated_by_user_id: r.get(24)?,
        created_at: r.get(25)?,
        updated_at: r.get(26)?,
    })
}

const SELECT_PROFILE_COLUMNS: &str = "
    p.id, p.tenant_id, p.user_id, p.site_id, p.country_code,
    p.identification_type, p.identification_number,
    p.contributor_type, p.contributor_subtype, p.contract_kind,
    p.integral_salary, p.arl_risk_class, p.health_entity,
    p.pension_entity, p.compensation_fund, p.transport_assistance_eligible,
    p.payment_method, p.payment_account_last4,
    p.effective_from, p.effective_until, p.predecessor_id,
    p.version, p.voided_at, p.created_by_user_id, p.updated_by_user_id,
    p.created_at, p.updated_at";

const SELECT_PROFILE_BY_ID_SQL: &str = "SELECT
    p.id, p.tenant_id, p.user_id, p.site_id, p.country_code,
    p.identification_type, p.identification_number,
    p.contributor_type, p.contributor_subtype, p.contract_kind,
    p.integral_salary, p.arl_risk_class, p.health_entity,
    p.pension_entity, p.compensation_fund, p.transport_assistance_eligible,
    p.payment_method, p.payment_account_last4,
    p.effective_from, p.effective_until, p.predecessor_id,
    p.version, p.voided_at, p.created_by_user_id, p.updated_by_user_id,
    p.created_at, p.updated_at
 FROM payroll_employee_profiles p
 WHERE p.tenant_id = ?1 AND p.id = ?2
 LIMIT 1";

pub fn list_payroll_profiles(
    conn: &Connection,
    tenant_id: &str,
    input: &ListPayrollProfilesInput,
) -> Result<PayrollProfilesPage, DbError> {
    let mut sql = format!(
        "SELECT {SELECT_PROFILE_COLUMNS}, u.name, u.is_active, s.name, s.is_active
         FROM payroll_employee_profiles p
         INNER JOIN users u ON u.tenant_id = p.tenant_id AND u.id = p.user_id
         INNER JOIN sites s ON s.tenant_id = p.tenant_id AND s.id = p.site_id
         WHERE p.tenant_id = ?1"
    );
    let mut bind: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
    if let Some(ref site_id) = input.site_id {
        bind.push(site_id.clone().into());
        sql.push_str(&format!(" AND p.site_id = ?{}", bind.len()));
    }
    if let Some(ref user_id) = input.user_id {
        bind.push(user_id.clone().into());
        sql.push_str(&format!(" AND p.user_id = ?{}", bind.len()));
    }
    if !input.include_voided {
        sql.push_str(" AND p.voided_at IS NULL");
    }
    if let Some(ref on_date) = input.on_date {
        bind.push(on_date.clone().into());
        let idx = bind.len();
        sql.push_str(&format!(
            " AND p.effective_from <= ?{idx} AND (p.effective_until IS NULL OR p.effective_until > ?{idx})"
        ));
    }
    if let Some((ref c_from, ref c_id)) = input.cursor {
        bind.push(c_from.clone().into());
        let i_from = bind.len();
        bind.push(c_id.clone().into());
        let i_id = bind.len();
        sql.push_str(&format!(
            " AND (p.effective_from < ?{i_from} OR (p.effective_from = ?{i_from} AND p.id < ?{i_id}))"
        ));
    }
    bind.push((input.limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY p.effective_from DESC, p.id DESC LIMIT ?{}",
        bind.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind), |r| {
            let profile = map_profile_row(r)?;
            Ok(PayrollEmployeeProfileListItem {
                profile,
                user_name: r.get(27)?,
                user_active: r.get::<_, Option<bool>>(28)? == Some(true),
                site_name: r.get(29)?,
                site_active: r.get::<_, Option<bool>>(30)? == Some(true),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > input.limit;
    let items: Vec<_> = rows.into_iter().take(input.limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| PayrollProfileCursor {
            effective_from: last.profile.effective_from.clone(),
            id: last.profile.id.clone(),
        })
    } else {
        None
    };
    Ok(PayrollProfilesPage { items, next_cursor })
}

pub fn get_payroll_profile(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
) -> Result<PayrollEmployeeProfileListItem, PayrollError> {
    let row = conn
        .query_row(
            "SELECT
                p.id, p.tenant_id, p.user_id, p.site_id, p.country_code,
                p.identification_type, p.identification_number,
                p.contributor_type, p.contributor_subtype, p.contract_kind,
                p.integral_salary, p.arl_risk_class, p.health_entity,
                p.pension_entity, p.compensation_fund, p.transport_assistance_eligible,
                p.payment_method, p.payment_account_last4,
                p.effective_from, p.effective_until, p.predecessor_id,
                p.version, p.voided_at, p.created_by_user_id, p.updated_by_user_id,
                p.created_at, p.updated_at,
                u.name, u.is_active, s.name, s.is_active
             FROM payroll_employee_profiles p
             INNER JOIN users u ON u.tenant_id = p.tenant_id AND u.id = p.user_id
             INNER JOIN sites s ON s.tenant_id = p.tenant_id AND s.id = p.site_id
             WHERE p.tenant_id = ?1 AND p.site_id = ?2 AND p.id = ?3
             LIMIT 1",
            params![tenant_id, site_id, id],
            |r| {
                let profile = map_profile_row(r)?;
                Ok(PayrollEmployeeProfileListItem {
                    profile,
                    user_name: r.get(27)?,
                    user_active: r.get::<_, Option<bool>>(28)? == Some(true),
                    site_name: r.get(29)?,
                    site_active: r.get::<_, Option<bool>>(30)? == Some(true),
                })
            },
        )
        .optional()?;
    row.ok_or_else(|| PayrollError::domain(PayrollReason::NotFound))
}

pub fn list_payroll_profile_events(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    id: &str,
    before_version: Option<i64>,
    limit: i64,
) -> Result<PayrollProfileEventsPage, PayrollError> {
    let _ = get_payroll_profile(conn, tenant_id, site_id, id)?;
    let mut sql = String::from(
        "SELECT id, tenant_id, profile_id, version, kind, actor_id, operation_id,
                reason, before_json, after_json, created_at
         FROM payroll_employee_profile_events
         WHERE tenant_id = ?1 AND profile_id = ?2",
    );
    let mut bind: Vec<rusqlite::types::Value> =
        vec![tenant_id.to_string().into(), id.to_string().into()];
    if let Some(bv) = before_version {
        bind.push(bv.into());
        sql.push_str(&format!(" AND version < ?{}", bind.len()));
    }
    bind.push((limit + 1).into());
    sql.push_str(&format!(" ORDER BY version DESC LIMIT ?{}", bind.len()));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind), |r| {
            let before_raw: Option<String> = r.get(8)?;
            let after_raw: String = r.get(9)?;
            let before = before_raw
                .as_deref()
                .map(|s| parse_json_col(s, 8))
                .transpose()?;
            let after = parse_json_col(&after_raw, 9)?;
            Ok(PayrollEmployeeProfileEventRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                profile_id: r.get(2)?,
                version: r.get(3)?,
                kind: r.get(4)?,
                actor_id: r.get(5)?,
                operation_id: r.get(6)?,
                reason: r.get(7)?,
                before,
                after,
                created_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > limit;
    let items: Vec<_> = rows.into_iter().take(limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| last.version)
    } else {
        None
    };
    Ok(PayrollProfileEventsPage { items, next_cursor })
}

fn assert_profile_terms_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    profile: &PayrollEmployeeProfileTermsInput,
    excluding_id: Option<&str>,
) -> Result<(), PayrollError> {
    let employee: Option<String> = tx
        .query_row(
            "SELECT id FROM users WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, profile.user_id],
            |r| r.get(0),
        )
        .optional()?;
    let site: Option<String> = tx
        .query_row(
            "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 AND is_active = 1 LIMIT 1",
            params![tenant_id, profile.site_id],
            |r| r.get(0),
        )
        .optional()?;
    if employee.is_none() || site.is_none() {
        return Err(PayrollError::domain(PayrollReason::NotFound));
    }

    let mut sql = String::from(
        "SELECT id FROM payroll_employee_profiles
         WHERE tenant_id = ?1 AND user_id = ?2 AND voided_at IS NULL
           AND (effective_until IS NULL OR effective_until > ?3)",
    );
    let mut bind: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        profile.user_id.clone().into(),
        profile.effective_from.clone().into(),
    ];
    if let Some(ref until) = profile.effective_until {
        bind.push(until.clone().into());
        sql.push_str(&format!(" AND effective_from < ?{}", bind.len()));
    }
    if let Some(ex) = excluding_id {
        bind.push(ex.to_string().into());
        sql.push_str(&format!(" AND id != ?{}", bind.len()));
    }
    sql.push_str(" LIMIT 1");
    let overlap: Option<String> = tx
        .query_row(&sql, rusqlite::params_from_iter(bind), |r| r.get(0))
        .optional()?;
    if overlap.is_some() {
        return Err(PayrollError::domain(PayrollReason::ProfileOverlap));
    }
    Ok(())
}

fn require_profile_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    target: &PayrollProfileTargetInput,
) -> Result<PayrollEmployeeProfileRow, PayrollError> {
    let site: Option<String> = tx
        .query_row(
            "SELECT id FROM sites WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, target.site_id],
            |r| r.get(0),
        )
        .optional()?;
    if site.is_none() {
        return Err(PayrollError::domain(PayrollReason::NotFound));
    }
    let Some(row) = tx
        .query_row(
            "SELECT
                p.id, p.tenant_id, p.user_id, p.site_id, p.country_code,
                p.identification_type, p.identification_number,
                p.contributor_type, p.contributor_subtype, p.contract_kind,
                p.integral_salary, p.arl_risk_class, p.health_entity,
                p.pension_entity, p.compensation_fund, p.transport_assistance_eligible,
                p.payment_method, p.payment_account_last4,
                p.effective_from, p.effective_until, p.predecessor_id,
                p.version, p.voided_at, p.created_by_user_id, p.updated_by_user_id,
                p.created_at, p.updated_at
             FROM payroll_employee_profiles p
             WHERE p.tenant_id = ?1 AND p.site_id = ?2 AND p.id = ?3
             LIMIT 1",
            params![tenant_id, target.site_id, target.id],
            map_profile_row,
        )
        .optional()?
    else {
        return Err(PayrollError::domain(PayrollReason::NotFound));
    };
    if row.version != target.expected_version {
        return Err(PayrollError::domain(PayrollReason::Version));
    }
    if row.voided_at.is_some() {
        return Err(PayrollError::domain(PayrollReason::State));
    }
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
fn record_profile_event_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &PayrollEmployeeProfileRow,
    before: Option<&PayrollEmployeeProfileRow>,
    kind: &str,
    reason: &str,
) -> Result<(), PayrollError> {
    let before_json = before.map(|b| {
        serde_json::to_string(&profile_to_snapshot(b)).expect("profile snapshot serializes")
    });
    let after_json =
        serde_json::to_string(&profile_to_snapshot(row)).expect("profile snapshot serializes");
    tx.execute(
        "INSERT INTO payroll_employee_profile_events (
            id, tenant_id, profile_id, version, kind, actor_id, operation_id,
            reason, before_json, after_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            nanoid_21(),
            tenant_id,
            row.id,
            row.version,
            kind,
            actor_id,
            meta.operation_id,
            reason,
            before_json,
            after_json,
            row.updated_at,
        ],
    )?;

    let audit_before = before.map(|b| json!({ "version": b.version }));
    let audit_after = json!({
        "version": row.version,
        "siteId": row.site_id,
        "kind": kind,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "payroll_profile.changed",
            resource_type: "payroll_profile",
            resource_id: &row.id,
            before: audit_before.as_ref(),
            after: Some(&audit_after),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_profile_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    profile: &PayrollEmployeeProfileTermsInput,
    reason: &str,
    predecessor_id: Option<&str>,
) -> Result<PayrollEmployeeProfileRow, PayrollError> {
    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO payroll_employee_profiles (
            id, tenant_id, user_id, site_id, country_code,
            identification_type, identification_number,
            contributor_type, contributor_subtype, contract_kind,
            integral_salary, arl_risk_class,
            health_entity, pension_entity, compensation_fund,
            transport_assistance_eligible, payment_method, payment_account_last4,
            effective_from, effective_until, predecessor_id,
            version, voided_at, created_by_user_id, updated_by_user_id,
            created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5,
            ?6, ?7,
            ?8, ?9, ?10,
            ?11, ?12,
            ?13, ?14, ?15,
            ?16, ?17, ?18,
            ?19, ?20, ?21,
            1, NULL, ?22, ?22,
            ?23, ?23
         )",
        params![
            id,
            tenant_id,
            profile.user_id,
            profile.site_id,
            profile.country_code,
            profile.identification_type,
            profile.identification_number,
            profile.contributor_type,
            profile.contributor_subtype,
            profile.contract_kind,
            i64::from(profile.integral_salary),
            profile.arl_risk_class,
            profile.health_entity,
            profile.pension_entity,
            profile.compensation_fund,
            i64::from(profile.transport_assistance_eligible),
            profile.payment_method,
            profile.payment_account_last4,
            profile.effective_from,
            profile.effective_until,
            predecessor_id,
            actor_id,
            now,
        ],
    )?;
    let row = tx.query_row(
        SELECT_PROFILE_BY_ID_SQL,
        params![tenant_id, id],
        map_profile_row,
    )?;
    record_profile_event_in_tx(
        tx, anchor_key, tenant_id, actor_id, meta, &row, None, "created", reason,
    )?;
    Ok(row)
}

#[allow(clippy::too_many_arguments)]
fn change_profile_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    before: &PayrollEmployeeProfileRow,
    new_effective_until: Option<&str>,
    new_voided_at: Option<&str>,
    kind: &str,
    reason: &str,
) -> Result<PayrollEmployeeProfileRow, PayrollError> {
    let now = now_iso_utc();
    let updated = if let Some(until) = new_effective_until {
        tx.execute(
            "UPDATE payroll_employee_profiles
             SET effective_until = ?1, version = ?2, updated_by_user_id = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND id = ?6 AND version = ?7 AND voided_at IS NULL",
            params![
                until,
                before.version + 1,
                actor_id,
                now,
                tenant_id,
                before.id,
                before.version,
            ],
        )?
    } else if let Some(voided) = new_voided_at {
        tx.execute(
            "UPDATE payroll_employee_profiles
             SET voided_at = ?1, version = ?2, updated_by_user_id = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND id = ?6 AND version = ?7 AND voided_at IS NULL",
            params![
                voided,
                before.version + 1,
                actor_id,
                now,
                tenant_id,
                before.id,
                before.version,
            ],
        )?
    } else {
        0
    };
    if updated != 1 {
        return Err(PayrollError::domain(PayrollReason::Version));
    }
    let row = tx.query_row(
        SELECT_PROFILE_BY_ID_SQL,
        params![tenant_id, before.id],
        map_profile_row,
    )?;
    record_profile_event_in_tx(
        tx,
        anchor_key,
        tenant_id,
        actor_id,
        meta,
        &row,
        Some(before),
        kind,
        reason,
    )?;
    Ok(row)
}

fn finish_profile_in_tx(
    tx: &Transaction<'_>,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &PayrollEmployeeProfileRow,
) -> Result<PayrollProfileMutationResult, PayrollError> {
    let result = PayrollProfileMutationResult {
        id: row.id.clone(),
        site_id: row.site_id.clone(),
        version: row.version,
    };
    let val = serde_json::to_value(&result).expect("profile result serializes");
    complete_command_in_tx(
        tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &val,
    )?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn create_payroll_profile_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    profile: &PayrollEmployeeProfileTermsInput,
    reason: &str,
) -> Result<PayrollProfileMutationResult, PayrollError> {
    with_payroll_tx(conn, tenant_id, actor_id, actor_role, |tx, _clock| {
        assert_profile_terms_in_tx(tx, tenant_id, profile, None)?;
        let row = insert_profile_in_tx(
            tx, anchor_key, tenant_id, actor_id, meta, profile, reason, None,
        )?;
        finish_profile_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn end_payroll_profile_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    target: &PayrollProfileTargetInput,
    effective_until: &str,
) -> Result<PayrollProfileMutationResult, PayrollError> {
    with_payroll_tx(conn, tenant_id, actor_id, actor_role, |tx, _clock| {
        let before = require_profile_in_tx(tx, tenant_id, target)?;
        if effective_until <= before.effective_from.as_str()
            || before
                .effective_until
                .as_deref()
                .is_some_and(|u| effective_until >= u)
        {
            return Err(PayrollError::domain(PayrollReason::State));
        }
        let row = change_profile_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &before,
            Some(effective_until),
            None,
            "ended",
            &target.reason,
        )?;
        finish_profile_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn replace_payroll_profile_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    target: &PayrollProfileTargetInput,
    profile: &PayrollEmployeeProfileTermsInput,
) -> Result<PayrollProfileMutationResult, PayrollError> {
    with_payroll_tx(conn, tenant_id, actor_id, actor_role, |tx, _clock| {
        let before = require_profile_in_tx(tx, tenant_id, target)?;
        if profile.user_id != before.user_id
            || profile.effective_from <= before.effective_from
            || before
                .effective_until
                .as_deref()
                .is_some_and(|u| profile.effective_from.as_str() >= u)
            || profile.effective_until != before.effective_until
        {
            return Err(PayrollError::domain(PayrollReason::State));
        }
        assert_profile_terms_in_tx(tx, tenant_id, profile, Some(&before.id))?;
        change_profile_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &before,
            Some(&profile.effective_from),
            None,
            "replaced",
            &target.reason,
        )?;
        let row = insert_profile_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            profile,
            &target.reason,
            Some(&before.id),
        )?;
        finish_profile_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn void_payroll_profile_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    target: &PayrollProfileTargetInput,
) -> Result<PayrollProfileMutationResult, PayrollError> {
    with_payroll_tx(conn, tenant_id, actor_id, actor_role, |tx, clock| {
        let before = require_profile_in_tx(tx, tenant_id, target)?;
        let row = change_profile_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &before,
            None,
            Some(&clock.now_iso),
            "voided",
            &target.reason,
        )?;
        finish_profile_in_tx(tx, meta, &row)
    })
}

// ============================================================================
// PERIODS TYPES, READS & WRITES
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollPeriodRow {
    pub id: String,
    pub tenant_id: String,
    pub country_code: String,
    pub frequency: String,
    pub from_date: String,
    pub until_date: String,
    pub pay_date: String,
    pub currency_code: String,
    pub status: String,
    pub version: i64,
    pub created_reason: String,
    pub closed_reason: Option<String>,
    pub created_by_user_id: String,
    pub closed_by_user_id: Option<String>,
    pub closed_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollPeriodCursor {
    pub from_date: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollPeriodsPage {
    pub items: Vec<PayrollPeriodRow>,
    pub next_cursor: Option<PayrollPeriodCursor>,
}

#[derive(Debug, Clone)]
pub struct ListPayrollPeriodsInput {
    pub status: Option<String>,
    pub cursor: Option<(String, String)>,
    pub limit: i64,
}

#[derive(Debug, Clone)]
pub struct CreatePayrollPeriodInput {
    pub country_code: String,
    pub frequency: String,
    pub from_date: String,
    pub until_date: String,
    pub pay_date: String,
    pub currency_code: String,
    pub reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollPeriodMutationResult {
    pub id: String,
    pub status: String,
    pub version: i64,
}

fn map_period_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PayrollPeriodRow> {
    Ok(PayrollPeriodRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        country_code: r.get(2)?,
        frequency: r.get(3)?,
        from_date: r.get(4)?,
        until_date: r.get(5)?,
        pay_date: r.get(6)?,
        currency_code: r.get(7)?,
        status: r.get(8)?,
        version: r.get(9)?,
        created_reason: r.get(10)?,
        closed_reason: r.get(11)?,
        created_by_user_id: r.get(12)?,
        closed_by_user_id: r.get(13)?,
        closed_at: r.get(14)?,
        created_at: r.get(15)?,
        updated_at: r.get(16)?,
    })
}

const SELECT_PERIOD_BY_ID_SQL: &str = "SELECT
    id, tenant_id, country_code, frequency, from_date, until_date, pay_date,
    currency_code, status, version, created_reason, closed_reason,
    created_by_user_id, closed_by_user_id, closed_at, created_at, updated_at
 FROM payroll_periods
 WHERE tenant_id = ?1 AND id = ?2
 LIMIT 1";

pub fn list_payroll_periods(
    conn: &Connection,
    tenant_id: &str,
    input: &ListPayrollPeriodsInput,
) -> Result<PayrollPeriodsPage, DbError> {
    let mut sql = String::from(
        "SELECT id, tenant_id, country_code, frequency, from_date, until_date, pay_date,
                currency_code, status, version, created_reason, closed_reason,
                created_by_user_id, closed_by_user_id, closed_at, created_at, updated_at
         FROM payroll_periods
         WHERE tenant_id = ?1",
    );
    let mut bind: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
    if let Some(ref status) = input.status {
        bind.push(status.clone().into());
        sql.push_str(&format!(" AND status = ?{}", bind.len()));
    }
    if let Some((ref c_from, ref c_id)) = input.cursor {
        bind.push(c_from.clone().into());
        let i_from = bind.len();
        bind.push(c_id.clone().into());
        let i_id = bind.len();
        sql.push_str(&format!(
            " AND (from_date < ?{i_from} OR (from_date = ?{i_from} AND id < ?{i_id}))"
        ));
    }
    bind.push((input.limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY from_date DESC, id DESC LIMIT ?{}",
        bind.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind), map_period_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let has_more = (rows.len() as i64) > input.limit;
    let items: Vec<_> = rows.into_iter().take(input.limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| PayrollPeriodCursor {
            from_date: last.from_date.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };
    Ok(PayrollPeriodsPage { items, next_cursor })
}

pub fn get_payroll_period(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<PayrollPeriodRow, PayrollError> {
    conn.query_row(
        SELECT_PERIOD_BY_ID_SQL,
        params![tenant_id, id],
        map_period_row,
    )
    .optional()?
    .ok_or_else(|| PayrollError::domain(PayrollReason::NotFound))
}

fn require_period_policy_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    from_date: &str,
    until_date: &str,
) -> Result<ColombiaPayrollPolicy, PayrollError> {
    let overrides = read_tenant_payroll_annual_overrides(tx, tenant_id)?;
    match resolve_colombia_payroll_policy_segments(from_date, until_date, Some(&overrides)) {
        ColombiaPayrollPolicyWindowResult::Ok { primary_policy, .. } => Ok(*primary_policy),
        ColombiaPayrollPolicyWindowResult::Missing { missing_date } => {
            Err(PayrollError::policy_missing(missing_date))
        }
    }
}

fn finish_period_in_tx(
    tx: &Transaction<'_>,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &PayrollPeriodRow,
) -> Result<PayrollPeriodMutationResult, PayrollError> {
    let result = PayrollPeriodMutationResult {
        id: row.id.clone(),
        status: row.status.clone(),
        version: row.version,
    };
    let val = serde_json::to_value(&result).expect("period result serializes");
    complete_command_in_tx(
        tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &val,
    )?;
    Ok(result)
}

#[allow(clippy::too_many_arguments)]
pub fn create_payroll_period_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    input: &CreatePayrollPeriodInput,
) -> Result<PayrollPeriodMutationResult, PayrollError> {
    with_payroll_tx(conn, tenant_id, actor_id, actor_role, |tx, _clock| {
        let _ = require_period_policy_in_tx(tx, tenant_id, &input.from_date, &input.until_date)?;
        let tenant_currency: Option<String> = tx
            .query_row(
                "SELECT default_currency_code FROM tenants WHERE id = ?1 AND is_active = 1 LIMIT 1",
                params![tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(currency) = tenant_currency else {
            return Err(PayrollError::domain(PayrollReason::NotFound));
        };
        if currency != input.currency_code {
            return Err(PayrollError::domain(PayrollReason::Currency));
        }
        let overlap: Option<String> = tx
            .query_row(
                "SELECT id FROM payroll_periods
                 WHERE tenant_id = ?1 AND from_date < ?2 AND until_date > ?3
                 LIMIT 1",
                params![tenant_id, input.until_date, input.from_date],
                |r| r.get(0),
            )
            .optional()?;
        if overlap.is_some() {
            return Err(PayrollError::domain(PayrollReason::PeriodOverlap));
        }

        let id = nanoid_21();
        let now = now_iso_utc();
        tx.execute(
            "INSERT INTO payroll_periods (
                id, tenant_id, country_code, frequency, from_date, until_date, pay_date,
                currency_code, status, version, created_reason, closed_reason,
                created_by_user_id, closed_by_user_id, closed_at, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, 'open', 1, ?9, NULL,
                ?10, NULL, NULL, ?11, ?11
             )",
            params![
                id,
                tenant_id,
                input.country_code,
                input.frequency,
                input.from_date,
                input.until_date,
                input.pay_date,
                input.currency_code,
                input.reason,
                actor_id,
                now,
            ],
        )?;
        let row = tx.query_row(
            SELECT_PERIOD_BY_ID_SQL,
            params![tenant_id, id],
            map_period_row,
        )?;
        let after = json!({ "status": row.status, "version": row.version });
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "payroll_period.changed",
                resource_type: "payroll_period",
                resource_id: &row.id,
                before: None,
                after: Some(&after),
                metadata: None,
                operation_id: Some(meta.operation_id),
                id: None,
                created_at: None,
            },
        )?;
        finish_period_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn close_payroll_period_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    id: &str,
    expected_version: i64,
    reason: &str,
) -> Result<PayrollPeriodMutationResult, PayrollError> {
    with_payroll_tx(conn, tenant_id, actor_id, actor_role, |tx, clock| {
        let Some(before) = tx
            .query_row(
                SELECT_PERIOD_BY_ID_SQL,
                params![tenant_id, id],
                map_period_row,
            )
            .optional()?
        else {
            return Err(PayrollError::domain(PayrollReason::NotFound));
        };
        if before.version != expected_version {
            return Err(PayrollError::domain(PayrollReason::Version));
        }
        if before.status != "open" {
            return Err(PayrollError::domain(PayrollReason::State));
        }
        let regular_approved: Option<String> = tx
            .query_row(
                "SELECT id FROM payroll_runs
                 WHERE tenant_id = ?1 AND period_id = ?2
                   AND kind = 'regular' AND status = 'approved'
                 LIMIT 1",
                params![tenant_id, before.id],
                |r| r.get(0),
            )
            .optional()?;
        let unfinished: Option<String> = tx
            .query_row(
                "SELECT id FROM payroll_runs
                 WHERE tenant_id = ?1 AND period_id = ?2 AND status != 'approved'
                 LIMIT 1",
                params![tenant_id, before.id],
                |r| r.get(0),
            )
            .optional()?;
        if regular_approved.is_none() || unfinished.is_some() {
            return Err(PayrollError::domain(PayrollReason::Blocked));
        }

        let updated = tx.execute(
            "UPDATE payroll_periods
             SET status = 'closed', version = ?1, closed_by_user_id = ?2,
                 closed_at = ?3, closed_reason = ?4, updated_at = ?3
             WHERE tenant_id = ?5 AND id = ?6 AND version = ?7 AND status = 'open'",
            params![
                before.version + 1,
                actor_id,
                clock.now_iso,
                reason,
                tenant_id,
                before.id,
                before.version,
            ],
        )?;
        if updated != 1 {
            return Err(PayrollError::domain(PayrollReason::Version));
        }
        let row = tx.query_row(
            SELECT_PERIOD_BY_ID_SQL,
            params![tenant_id, before.id],
            map_period_row,
        )?;
        let before_audit = json!({ "status": before.status, "version": before.version });
        let after_audit = json!({ "status": row.status, "version": row.version });
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "payroll_period.changed",
                resource_type: "payroll_period",
                resource_id: &row.id,
                before: Some(&before_audit),
                after: Some(&after_audit),
                metadata: None,
                operation_id: Some(meta.operation_id),
                id: None,
                created_at: None,
            },
        )?;
        finish_period_in_tx(tx, meta, &row)
    })
}

// ============================================================================
// CONTRACT EVIDENCE (`services/payroll/contract-evidence.ts`)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct EmploymentContractDbRow {
    id: String,
    tenant_id: String,
    user_id: String,
    site_id: String,
    position: String,
    effective_from: String,
    effective_until: Option<String>,
    time_zone: String,
    currency_code: String,
    pay_basis: String,
    #[serde(with = "js_num")]
    pay_amount: f64,
    #[serde(with = "js_opt_num")]
    costing_hourly_rate: Option<f64>,
    predecessor_id: Option<String>,
    version: i64,
    voided_at: Option<String>,
    created_by_user_id: String,
    updated_by_user_id: String,
    created_at: String,
    updated_at: String,
}

fn map_contract_db_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<EmploymentContractDbRow> {
    Ok(EmploymentContractDbRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        user_id: r.get(2)?,
        site_id: r.get(3)?,
        position: r.get(4)?,
        effective_from: r.get(5)?,
        effective_until: r.get(6)?,
        time_zone: r.get(7)?,
        currency_code: r.get(8)?,
        pay_basis: r.get(9)?,
        pay_amount: r.get(10)?,
        costing_hourly_rate: r.get(11)?,
        predecessor_id: r.get(12)?,
        version: r.get(13)?,
        voided_at: r.get(14)?,
        created_by_user_id: r.get(15)?,
        updated_by_user_id: r.get(16)?,
        created_at: r.get(17)?,
        updated_at: r.get(18)?,
    })
}

#[derive(Debug, Clone)]
struct PayrollContractEvidence {
    user_id: String,
    site_id: String,
    currency_code: String,
    pay_basis: String,
    pay_amount: f64,
    version: i64,
}

fn freeze_payroll_contract(row: &EmploymentContractDbRow) -> Value {
    let pay = if row.pay_basis == "hourly" {
        json!({
            "basis": "hourly",
            "amount": json_money(row.pay_amount),
        })
    } else {
        json!({
            "basis": "monthly",
            "amount": json_money(row.pay_amount),
            "costingHourlyRate": row.costing_hourly_rate.map(json_money),
        })
    };
    json!({
        "terms": {
            "userId": row.user_id,
            "siteId": row.site_id,
            "position": row.position,
            "effectiveFrom": row.effective_from,
            "effectiveUntil": row.effective_until,
            "currencyCode": row.currency_code,
            "pay": pay,
        },
        "timeZone": row.time_zone,
        "version": row.version,
        "voidedAt": row.voided_at,
    })
}

fn parse_payroll_contract_evidence(val: &Value) -> Option<PayrollContractEvidence> {
    let obj = val.as_object()?;
    if obj.len() != 4 {
        return None;
    }
    let terms = obj.get("terms")?.as_object()?;
    if terms.len() != 7 {
        return None;
    }
    let user_id = terms.get("userId")?.as_str()?;
    let site_id = terms.get("siteId")?.as_str()?;
    let position = terms.get("position")?.as_str()?;
    let effective_from = terms.get("effectiveFrom")?.as_str()?;
    let effective_until = match terms.get("effectiveUntil")? {
        Value::Null => None,
        Value::String(s) => Some(s.as_str()),
        _ => return None,
    };
    let currency_code = terms.get("currencyCode")?.as_str()?;
    let pay = terms.get("pay")?.as_object()?;
    let time_zone = obj.get("timeZone")?.as_str()?;
    let version = obj.get("version")?.as_i64()?;
    let voided_at = match obj.get("voidedAt")? {
        Value::Null => None,
        Value::String(s) => Some(s.as_str()),
        _ => return None,
    };

    if user_id.is_empty()
        || site_id.is_empty()
        || position.is_empty()
        || time_zone.is_empty()
        || version < 1
        || currency_code.len() != 3
        || parse_workforce_date(effective_from).is_none()
    {
        return None;
    }
    if let Some(u) = effective_until
        && parse_workforce_date(u).is_none()
    {
        return None;
    }
    if let Some(v) = voided_at
        && !crate::labor_policy::is_utc_iso_datetime(v)
    {
        return None;
    }

    let basis = pay.get("basis")?.as_str()?;
    let pay_amount = pay.get("amount")?.as_f64()?;
    if !pay_amount.is_finite() || pay_amount < 0.0 {
        return None;
    }
    match basis {
        "hourly" => {
            if pay.len() != 2 {
                return None;
            }
        }
        "monthly" => {
            if pay.len() != 3 {
                return None;
            }
            match pay.get("costingHourlyRate")? {
                Value::Null => {}
                Value::Number(n) => {
                    let r = n.as_f64()?;
                    if !r.is_finite() || r < 0.0 {
                        return None;
                    }
                }
                _ => return None,
            }
        }
        _ => return None,
    }

    Some(PayrollContractEvidence {
        user_id: user_id.to_string(),
        site_id: site_id.to_string(),
        currency_code: currency_code.to_string(),
        pay_basis: basis.to_string(),
        pay_amount,
        version,
    })
}

// ============================================================================
// ATTENDANCE EVIDENCE (`services/payroll/attendance.ts`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct PayrollPreparedSource {
    pub kind: String,
    pub source_id: String,
    pub source_version: Option<i64>,
    pub source_digest: String,
    pub source_snapshot: Value,
}

#[derive(Debug, Clone, Default)]
pub struct PayrollPreparedAttendance {
    pub worked_seconds: i64,
    pub attendance_ids: Vec<String>,
    pub correction_versions: BTreeMap<String, i64>,
    pub reconciliation_ids: Vec<String>,
    pub sources: Vec<PayrollPreparedSource>,
    pub blockers: Vec<String>,
}

fn payroll_prepared_source(
    kind: &str,
    source_id: String,
    source_version: Option<i64>,
    source_snapshot: Value,
) -> PayrollPreparedSource {
    let source_digest = hash_canonical_input(&source_snapshot);
    PayrollPreparedSource {
        kind: kind.to_string(),
        source_id,
        source_version,
        source_digest,
        source_snapshot,
    }
}

struct ShiftBreakRef<'a> {
    started_at: &'a str,
    ended_at: Option<&'a str>,
}

fn clipped_seconds(
    start: &str,
    end: &str,
    from: &str,
    until: &str,
    breaks: &[ShiftBreakRef<'_>],
) -> (i64, bool) {
    let effective_start = if start < from { from } else { start };
    let effective_end = if end > until { until } else { end };
    if effective_end <= effective_start {
        return (0, true);
    }
    let mut clipped: Vec<(&str, &str, bool)> = breaks
        .iter()
        .filter_map(|item| {
            let s = if item.started_at < effective_start {
                effective_start
            } else {
                item.started_at
            };
            let (e, open) = match item.ended_at {
                None => (effective_end, true),
                Some(ended) => (
                    if ended > effective_end {
                        effective_end
                    } else {
                        ended
                    },
                    false,
                ),
            };
            if e > s { Some((s, e, open)) } else { None }
        })
        .collect();
    clipped.sort_by(|a, b| a.0.cmp(b.0));

    let mut previous_end: Option<&str> = None;
    let mut break_seconds: i64 = 0;
    for (s, e, open) in clipped {
        if open || previous_end.is_some_and(|prev| s < prev) {
            return (0, false);
        }
        previous_end = Some(e);
        break_seconds += duration_seconds(s, e);
    }
    let elapsed = duration_seconds(effective_start, effective_end);
    if break_seconds <= elapsed {
        (elapsed - break_seconds, true)
    } else {
        (0, false)
    }
}

#[derive(Debug, Clone)]
struct PayrollAttendanceWindow {
    user_id: String,
    from: String,
    until: String,
}

#[derive(Debug, Clone)]
struct RawShiftRow {
    id: String,
    user_id: String,
    site_id: String,
    clocked_in_at: String,
    clocked_out_at: Option<String>,
    created_at: String,
    updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CorrectionBreak {
    started_at: String,
    ended_at: Option<String>,
}

#[derive(Debug, Clone)]
struct RawCorrectionRow {
    id: String,
    employee_shift_id: String,
    version: i64,
    clocked_in_at: String,
    clocked_out_at: String,
    breaks_json: Value,
    breaks: Vec<CorrectionBreak>,
    reason: String,
    created_by_user_id: String,
    created_at: String,
}

#[derive(Debug, Clone)]
struct RawBreakRow {
    id: String,
    employee_shift_id: String,
    started_at: String,
    ended_at: Option<String>,
}

#[derive(Debug, Clone)]
struct RawReconciliationRow {
    id: String,
    scheduled_shift_id: String,
    employee_shift_id: Option<String>,
    outcome: String,
    scheduled_shift_version: i64,
    user_id: String,
    site_id: String,
    planned_starts_at: String,
    planned_ends_at: String,
    planned_time_zone: String,
    version: i64,
}

fn sql_placeholders(start_index: usize, count: usize) -> String {
    (start_index..start_index + count)
        .map(|i| format!("?{i}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn load_payroll_attendance_for_users(
    conn: &Connection,
    tenant_id: &str,
    windows: &[PayrollAttendanceWindow],
) -> Result<HashMap<String, PayrollPreparedAttendance>, DbError> {
    if windows.is_empty() {
        return Ok(HashMap::new());
    }
    let user_ids: Vec<&str> = windows.iter().map(|w| w.user_id.as_str()).collect();
    let from = windows
        .iter()
        .map(|w| w.from.as_str())
        .min()
        .unwrap_or_default();
    let until = windows
        .iter()
        .map(|w| w.until.as_str())
        .max()
        .unwrap_or_default();

    // 1. Raw shift candidates
    let mut bind1: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        until.to_string().into(),
        from.to_string().into(),
    ];
    let in_users_1 = sql_placeholders(4, user_ids.len());
    for uid in &user_ids {
        bind1.push((*uid).to_string().into());
    }
    bind1.push(((MAX_EVIDENCE_ROWS + 1) as i64).into());
    let limit_idx_1 = bind1.len();
    let sql1 = format!(
        "SELECT es.id
         FROM employee_shifts es
         INNER JOIN sites s ON es.site_id = s.id AND s.tenant_id = ?1
         WHERE es.tenant_id = ?1
           AND es.user_id IN ({in_users_1})
           AND es.clocked_in_at < ?2
           AND (es.clocked_out_at IS NULL OR es.clocked_out_at > ?3)
         LIMIT ?{limit_idx_1}"
    );
    let raw_candidates: Vec<String> = conn
        .prepare(&sql1)?
        .query_map(rusqlite::params_from_iter(bind1), |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;

    // 2. Correction candidates
    let mut bind2: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        until.to_string().into(),
        from.to_string().into(),
    ];
    let in_users_2 = sql_placeholders(4, user_ids.len());
    for uid in &user_ids {
        bind2.push((*uid).to_string().into());
    }
    bind2.push(((MAX_EVIDENCE_ROWS + 1) as i64).into());
    let limit_idx_2 = bind2.len();
    let sql2 = format!(
        "SELECT c.employee_shift_id
         FROM employee_shift_corrections c
         INNER JOIN employee_shifts es
           ON c.employee_shift_id = es.id
          AND es.tenant_id = ?1
          AND es.user_id IN ({in_users_2})
         INNER JOIN sites s ON es.site_id = s.id AND s.tenant_id = ?1
         WHERE c.tenant_id = ?1
           AND c.clocked_in_at < ?2
           AND c.clocked_out_at > ?3
         LIMIT ?{limit_idx_2}"
    );
    let correction_candidates: Vec<String> = conn
        .prepare(&sql2)?
        .query_map(rusqlite::params_from_iter(bind2), |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut evidence_limit_exceeded =
        raw_candidates.len() > MAX_EVIDENCE_ROWS || correction_candidates.len() > MAX_EVIDENCE_ROWS;

    let mut candidate_set: BTreeSet<String> = BTreeSet::new();
    candidate_set.extend(raw_candidates);
    candidate_set.extend(correction_candidates);
    if candidate_set.len() > MAX_EVIDENCE_ROWS {
        evidence_limit_exceeded = true;
    }
    let ids: Vec<String> = candidate_set.into_iter().take(MAX_EVIDENCE_ROWS).collect();

    let mut rows: Vec<RawShiftRow> = Vec::new();
    let mut corrections: Vec<RawCorrectionRow> = Vec::new();
    let mut raw_breaks: Vec<RawBreakRow> = Vec::new();

    for id_chunk in ids.chunks(SQL_CHUNK_SIZE) {
        let in_ids = sql_placeholders(2, id_chunk.len());
        let mut bind_s: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
        for id in id_chunk {
            bind_s.push(id.clone().into());
        }
        let sql_s = format!(
            "SELECT id, user_id, site_id, clocked_in_at, clocked_out_at, created_at, updated_at
             FROM employee_shifts
             WHERE tenant_id = ?1 AND id IN ({in_ids})
             ORDER BY clocked_in_at ASC, id ASC"
        );
        let chunk_shifts = conn
            .prepare(&sql_s)?
            .query_map(rusqlite::params_from_iter(bind_s), |r| {
                Ok(RawShiftRow {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    site_id: r.get(2)?,
                    clocked_in_at: r.get(3)?,
                    clocked_out_at: r.get(4)?,
                    created_at: r.get(5)?,
                    updated_at: r.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.extend(chunk_shifts);

        if corrections.len() <= MAX_EVIDENCE_ROWS {
            let mut bind_c: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
            for id in id_chunk {
                bind_c.push(id.clone().into());
            }
            let remaining = (MAX_EVIDENCE_ROWS - corrections.len() + 1) as i64;
            bind_c.push(remaining.into());
            let lim_idx = bind_c.len();
            let sql_c = format!(
                "SELECT id, employee_shift_id, version, clocked_in_at, clocked_out_at,
                        breaks_json, reason, created_by_user_id, created_at
                 FROM employee_shift_corrections
                 WHERE tenant_id = ?1 AND employee_shift_id IN ({in_ids})
                 ORDER BY employee_shift_id ASC, version DESC
                 LIMIT ?{lim_idx}"
            );
            let chunk_corr = conn
                .prepare(&sql_c)?
                .query_map(rusqlite::params_from_iter(bind_c), |r| {
                    let breaks_raw: String = r.get(5)?;
                    let breaks_json = parse_json_col(&breaks_raw, 5)?;
                    let breaks: Vec<CorrectionBreak> = serde_json::from_value(breaks_json.clone())
                        .map_err(|e| {
                            rusqlite::Error::FromSqlConversionFailure(
                                5,
                                rusqlite::types::Type::Text,
                                Box::new(e),
                            )
                        })?;
                    Ok(RawCorrectionRow {
                        id: r.get(0)?,
                        employee_shift_id: r.get(1)?,
                        version: r.get(2)?,
                        clocked_in_at: r.get(3)?,
                        clocked_out_at: r.get(4)?,
                        breaks_json,
                        breaks,
                        reason: r.get(6)?,
                        created_by_user_id: r.get(7)?,
                        created_at: r.get(8)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            corrections.extend(chunk_corr);
        }

        if raw_breaks.len() <= MAX_EVIDENCE_ROWS {
            let mut bind_b: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
            for id in id_chunk {
                bind_b.push(id.clone().into());
            }
            let remaining = (MAX_EVIDENCE_ROWS - raw_breaks.len() + 1) as i64;
            bind_b.push(remaining.into());
            let lim_idx = bind_b.len();
            let sql_b = format!(
                "SELECT id, employee_shift_id, started_at, ended_at
                 FROM employee_shift_breaks
                 WHERE tenant_id = ?1 AND employee_shift_id IN ({in_ids})
                 ORDER BY started_at ASC, id ASC
                 LIMIT ?{lim_idx}"
            );
            let chunk_breaks = conn
                .prepare(&sql_b)?
                .query_map(rusqlite::params_from_iter(bind_b), |r| {
                    Ok(RawBreakRow {
                        id: r.get(0)?,
                        employee_shift_id: r.get(1)?,
                        started_at: r.get(2)?,
                        ended_at: r.get(3)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            raw_breaks.extend(chunk_breaks);
        }
    }

    if corrections.len() > MAX_EVIDENCE_ROWS || raw_breaks.len() > MAX_EVIDENCE_ROWS {
        evidence_limit_exceeded = true;
        corrections.truncate(MAX_EVIDENCE_ROWS);
        raw_breaks.truncate(MAX_EVIDENCE_ROWS);
    }

    rows.sort_by(|a, b| a.clocked_in_at.cmp(&b.clocked_in_at).then(a.id.cmp(&b.id)));
    corrections.sort_by(|a, b| {
        a.employee_shift_id
            .cmp(&b.employee_shift_id)
            .then(b.version.cmp(&a.version))
    });
    raw_breaks.sort_by(|a, b| a.started_at.cmp(&b.started_at).then(a.id.cmp(&b.id)));

    // 3. Reconciliations
    let mut bind_r: Vec<rusqlite::types::Value> = vec![
        tenant_id.to_string().into(),
        until.to_string().into(),
        from.to_string().into(),
    ];
    let in_users_r = sql_placeholders(4, user_ids.len());
    for uid in &user_ids {
        bind_r.push((*uid).to_string().into());
    }
    bind_r.push(((MAX_EVIDENCE_ROWS + 1) as i64).into());
    let lim_idx_r = bind_r.len();
    let sql_r = format!(
        "SELECT r.id, r.scheduled_shift_id, r.employee_shift_id, r.outcome,
                r.scheduled_shift_version, r.user_id, r.site_id,
                r.planned_starts_at, r.planned_ends_at, r.planned_time_zone, r.version
         FROM employee_shift_reconciliations r
         INNER JOIN sites s ON r.site_id = s.id AND s.tenant_id = ?1
         WHERE r.tenant_id = ?1
           AND r.user_id IN ({in_users_r})
           AND r.planned_starts_at < ?2
           AND r.planned_ends_at > ?3
         LIMIT ?{lim_idx_r}"
    );
    let mut reconciliations: Vec<RawReconciliationRow> = conn
        .prepare(&sql_r)?
        .query_map(rusqlite::params_from_iter(bind_r), |r| {
            Ok(RawReconciliationRow {
                id: r.get(0)?,
                scheduled_shift_id: r.get(1)?,
                employee_shift_id: r.get(2)?,
                outcome: r.get(3)?,
                scheduled_shift_version: r.get(4)?,
                user_id: r.get(5)?,
                site_id: r.get(6)?,
                planned_starts_at: r.get(7)?,
                planned_ends_at: r.get(8)?,
                planned_time_zone: r.get(9)?,
                version: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    if reconciliations.len() > MAX_EVIDENCE_ROWS {
        evidence_limit_exceeded = true;
        reconciliations.truncate(MAX_EVIDENCE_ROWS);
    }
    reconciliations.sort_by(|a, b| {
        a.planned_starts_at
            .cmp(&b.planned_starts_at)
            .then(a.id.cmp(&b.id))
    });

    let mut rows_by_user: HashMap<&str, Vec<&RawShiftRow>> = HashMap::new();
    for r in &rows {
        rows_by_user.entry(r.user_id.as_str()).or_default().push(r);
    }
    let mut latest_correction: HashMap<&str, &RawCorrectionRow> = HashMap::new();
    for c in &corrections {
        latest_correction
            .entry(c.employee_shift_id.as_str())
            .and_modify(|prev| {
                if c.version > prev.version {
                    *prev = c;
                }
            })
            .or_insert(c);
    }
    let mut breaks_by_shift: HashMap<&str, Vec<&RawBreakRow>> = HashMap::new();
    for b in &raw_breaks {
        breaks_by_shift
            .entry(b.employee_shift_id.as_str())
            .or_default()
            .push(b);
    }
    let mut reconciliations_by_user: HashMap<&str, Vec<&RawReconciliationRow>> = HashMap::new();
    for rec in &reconciliations {
        reconciliations_by_user
            .entry(rec.user_id.as_str())
            .or_default()
            .push(rec);
    }

    let mut result = HashMap::new();
    for window in windows {
        let mut sources: Vec<PayrollPreparedSource> = Vec::new();
        let mut attendance_ids: Vec<String> = Vec::new();
        let mut correction_versions: BTreeMap<String, i64> = BTreeMap::new();
        let mut blockers: BTreeSet<String> = BTreeSet::new();
        let mut effective_intervals: Vec<(String, String)> = Vec::new();
        if evidence_limit_exceeded {
            blockers.insert("attendance_evidence_limit_exceeded".to_string());
        }
        let mut worked_seconds: i64 = 0;

        if let Some(user_shifts) = rows_by_user.get(window.user_id.as_str()) {
            for row in user_shifts {
                let correction = latest_correction.get(row.id.as_str()).copied();
                let effective_start = correction
                    .map(|c| c.clocked_in_at.as_str())
                    .unwrap_or(row.clocked_in_at.as_str());
                let effective_end = correction
                    .map(|c| Some(c.clocked_out_at.as_str()))
                    .unwrap_or(row.clocked_out_at.as_deref());
                if effective_start >= window.until.as_str()
                    || effective_end.is_some_and(|e| e <= window.from.as_str())
                {
                    continue;
                }
                let raw_shift_breaks = breaks_by_shift
                    .get(row.id.as_str())
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                attendance_ids.push(row.id.clone());
                let breaks_val: Vec<Value> = raw_shift_breaks
                    .iter()
                    .map(|b| {
                        json!({
                            "id": b.id,
                            "startedAt": b.started_at,
                            "endedAt": b.ended_at,
                        })
                    })
                    .collect();
                sources.push(payroll_prepared_source(
                    "attendance",
                    row.id.clone(),
                    None,
                    json!({
                        "id": row.id,
                        "userId": row.user_id,
                        "siteId": row.site_id,
                        "clockedInAt": row.clocked_in_at,
                        "clockedOutAt": row.clocked_out_at,
                        "breaks": breaks_val,
                        "createdAt": row.created_at,
                        "updatedAt": row.updated_at,
                    }),
                ));

                if let Some(corr) = correction {
                    correction_versions.insert(row.id.clone(), corr.version);
                    sources.push(payroll_prepared_source(
                        "attendance_correction",
                        corr.id.clone(),
                        Some(corr.version),
                        json!({
                            "id": corr.id,
                            "employeeShiftId": corr.employee_shift_id,
                            "version": corr.version,
                            "clockedInAt": corr.clocked_in_at,
                            "clockedOutAt": corr.clocked_out_at,
                            "breaks": corr.breaks_json,
                            "reason": corr.reason,
                            "createdByUserId": corr.created_by_user_id,
                            "createdAt": corr.created_at,
                        }),
                    ));
                }

                let Some(eff_end) = effective_end else {
                    blockers.insert("attendance_evidence_incomplete".to_string());
                    continue;
                };

                let break_refs: Vec<ShiftBreakRef<'_>> = if let Some(corr) = correction {
                    corr.breaks
                        .iter()
                        .map(|b| ShiftBreakRef {
                            started_at: b.started_at.as_str(),
                            ended_at: b.ended_at.as_deref(),
                        })
                        .collect()
                } else {
                    raw_shift_breaks
                        .iter()
                        .map(|b| ShiftBreakRef {
                            started_at: b.started_at.as_str(),
                            ended_at: b.ended_at.as_deref(),
                        })
                        .collect()
                };

                let (secs, valid) = clipped_seconds(
                    effective_start,
                    eff_end,
                    &window.from,
                    &window.until,
                    &break_refs,
                );
                if !valid {
                    blockers.insert("attendance_evidence_incomplete".to_string());
                    continue;
                }
                let clipped_start = if effective_start < window.from.as_str() {
                    window.from.clone()
                } else {
                    effective_start.to_string()
                };
                let clipped_end = if eff_end > window.until.as_str() {
                    window.until.clone()
                } else {
                    eff_end.to_string()
                };
                effective_intervals.push((clipped_start, clipped_end));
                let next = worked_seconds.saturating_add(secs);
                if next > MAX_SAFE_INTEGER_I64 {
                    blockers.insert("money_range_exceeded".to_string());
                    continue;
                }
                worked_seconds = next;
            }
        }

        effective_intervals.sort_by(|a, b| a.0.cmp(&b.0));
        for idx in 1..effective_intervals.len() {
            if effective_intervals[idx].0 < effective_intervals[idx - 1].1 {
                blockers.insert("attendance_evidence_overlaps".to_string());
                break;
            }
        }

        let emp_reconciliations: Vec<&RawReconciliationRow> = reconciliations_by_user
            .get(window.user_id.as_str())
            .map(|list| {
                list.iter()
                    .copied()
                    .filter(|r| {
                        r.planned_starts_at.as_str() < window.until.as_str()
                            && r.planned_ends_at.as_str() > window.from.as_str()
                    })
                    .collect()
            })
            .unwrap_or_default();

        for rec in &emp_reconciliations {
            sources.push(payroll_prepared_source(
                "reconciliation",
                rec.id.clone(),
                Some(rec.version),
                json!({
                    "id": rec.id,
                    "scheduledShiftId": rec.scheduled_shift_id,
                    "employeeShiftId": rec.employee_shift_id,
                    "outcome": rec.outcome,
                    "scheduledShiftVersion": rec.scheduled_shift_version,
                    "userId": rec.user_id,
                    "siteId": rec.site_id,
                    "plannedStartsAt": rec.planned_starts_at,
                    "plannedEndsAt": rec.planned_ends_at,
                    "plannedTimeZone": rec.planned_time_zone,
                    "version": rec.version,
                }),
            ));
        }

        result.insert(
            window.user_id.clone(),
            PayrollPreparedAttendance {
                worked_seconds,
                attendance_ids,
                correction_versions,
                reconciliation_ids: emp_reconciliations.iter().map(|r| r.id.clone()).collect(),
                sources,
                blockers: blockers.into_iter().collect(),
            },
        );
    }

    Ok(result)
}

// ============================================================================
// RUNS TYPES & PREPARATION (`services/payroll/preparation.ts`)
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunRow {
    pub id: String,
    pub tenant_id: String,
    pub period_id: String,
    pub kind: String,
    pub original_run_id: Option<String>,
    pub status: String,
    pub current_revision: i64,
    pub reviewed_revision: Option<i64>,
    pub approved_revision: Option<i64>,
    pub version: i64,
    pub created_by_user_id: String,
    pub reviewed_by_user_id: Option<String>,
    pub approved_by_user_id: Option<String>,
    pub reviewed_at: Option<String>,
    pub approved_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunListItem {
    #[serde(flatten)]
    pub run: PayrollRunRow,
    pub period_from_date: String,
    pub period_until_date: String,
    pub period_pay_date: String,
    pub currency_code: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunCursor {
    pub created_at: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunsPage {
    pub items: Vec<PayrollRunListItem>,
    pub next_cursor: Option<PayrollRunCursor>,
}

#[derive(Debug, Clone)]
pub struct ListPayrollRunsInput {
    pub period_id: Option<String>,
    pub status: Option<String>,
    pub cursor: Option<(String, String)>,
    pub limit: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunRevisionRow {
    pub id: String,
    pub tenant_id: String,
    pub run_id: String,
    pub revision: i64,
    pub status: String,
    pub policy_version: String,
    pub policy_snapshot: Value,
    pub source_cutoff: String,
    pub currency_code: String,
    #[serde(with = "js_num")]
    pub gross_amount: f64,
    #[serde(with = "js_num")]
    pub deduction_amount: f64,
    #[serde(with = "js_num")]
    pub net_amount: f64,
    #[serde(with = "js_num")]
    pub employer_contribution_amount: f64,
    pub blockers: Vec<String>,
    pub generated_by_user_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunEventRow {
    pub id: String,
    pub tenant_id: String,
    pub run_id: String,
    pub version: i64,
    pub kind: String,
    pub revision: i64,
    pub actor_id: String,
    pub operation_id: String,
    pub reason: Option<String>,
    pub snapshot: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunDetail {
    pub run: PayrollRunRow,
    pub period: PayrollPeriodRow,
    pub revisions: Vec<PayrollRunRevisionRow>,
    pub revisions_truncated: bool,
    pub events: Vec<PayrollRunEventRow>,
    pub events_truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollConceptLineRow {
    pub id: String,
    pub tenant_id: String,
    pub employee_result_id: String,
    pub category: String,
    pub code: String,
    pub label: String,
    pub origin: String,
    pub unit: String,
    #[serde(with = "js_opt_num")]
    pub quantity: Option<f64>,
    #[serde(with = "js_opt_num")]
    pub rate: Option<f64>,
    #[serde(with = "js_opt_num")]
    pub base_amount: Option<f64>,
    #[serde(with = "js_num")]
    pub amount: f64,
    pub source_refs: Vec<String>,
    pub manual_reason: Option<String>,
    pub created_by_user_id: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollResultSourceRow {
    pub id: String,
    pub tenant_id: String,
    pub employee_result_id: String,
    pub kind: String,
    pub source_id: String,
    pub source_version: Option<i64>,
    pub source_digest: String,
    pub source_snapshot: Value,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollEmployeeResultItem {
    pub id: String,
    pub tenant_id: String,
    pub revision_id: String,
    pub user_id: String,
    pub payroll_profile_id: String,
    pub employment_contract_id: String,
    pub source_snapshot: Value,
    pub status: String,
    pub currency_code: String,
    #[serde(with = "js_num")]
    pub gross_amount: f64,
    #[serde(with = "js_num")]
    pub deduction_amount: f64,
    #[serde(with = "js_num")]
    pub net_amount: f64,
    #[serde(with = "js_num")]
    pub employer_contribution_amount: f64,
    pub blockers: Vec<String>,
    pub created_at: String,
    pub user_name: String,
    pub user_active: bool,
    pub concepts: Vec<PayrollConceptLineRow>,
    pub sources: Vec<PayrollResultSourceRow>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunRevisionCursor {
    pub user_id: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunRevisionDetail {
    pub revision: PayrollRunRevisionRow,
    pub employees: Vec<PayrollEmployeeResultItem>,
    pub next_cursor: Option<PayrollRunRevisionCursor>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollPreparationEmployee {
    pub user_id: String,
    pub user_name: Option<String>,
    pub user_active: Option<bool>,
    pub site_id: Option<String>,
    pub site_name: Option<String>,
    pub site_active: Option<bool>,
    pub pay_basis: Option<String>,
    pub derived_worked_seconds: Option<i64>,
    pub attendance_blockers: Vec<String>,
    pub configuration_blockers: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunPreparation {
    pub run_id: String,
    pub run_version: i64,
    pub kind: String,
    pub authority_token: String,
    pub employees: Vec<PayrollPreparationEmployee>,
    pub blockers: Vec<String>,
    pub ready: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PayrollRunCommandResult {
    pub id: String,
    pub kind: String,
    pub status: String,
    pub current_revision: i64,
    pub reviewed_revision: Option<i64>,
    pub approved_revision: Option<i64>,
    pub version: i64,
}

fn map_run_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PayrollRunRow> {
    Ok(PayrollRunRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        period_id: r.get(2)?,
        kind: r.get(3)?,
        original_run_id: r.get(4)?,
        status: r.get(5)?,
        current_revision: r.get(6)?,
        reviewed_revision: r.get(7)?,
        approved_revision: r.get(8)?,
        version: r.get(9)?,
        created_by_user_id: r.get(10)?,
        reviewed_by_user_id: r.get(11)?,
        approved_by_user_id: r.get(12)?,
        reviewed_at: r.get(13)?,
        approved_at: r.get(14)?,
        created_at: r.get(15)?,
        updated_at: r.get(16)?,
    })
}

const SELECT_RUN_BY_ID_SQL: &str = "SELECT
    id, tenant_id, period_id, kind, original_run_id, status,
    current_revision, reviewed_revision, approved_revision, version,
    created_by_user_id, reviewed_by_user_id, approved_by_user_id,
    reviewed_at, approved_at, created_at, updated_at
 FROM payroll_runs
 WHERE tenant_id = ?1 AND id = ?2
 LIMIT 1";

fn map_revision_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PayrollRunRevisionRow> {
    let policy_raw: String = r.get(6)?;
    let blockers_raw: String = r.get(13)?;
    Ok(PayrollRunRevisionRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        run_id: r.get(2)?,
        revision: r.get(3)?,
        status: r.get(4)?,
        policy_version: r.get(5)?,
        policy_snapshot: parse_json_col(&policy_raw, 6)?,
        source_cutoff: r.get(7)?,
        currency_code: r.get(8)?,
        gross_amount: r.get(9)?,
        deduction_amount: r.get(10)?,
        net_amount: r.get(11)?,
        employer_contribution_amount: r.get(12)?,
        blockers: parse_string_vec_col(&blockers_raw, 13)?,
        generated_by_user_id: r.get(14)?,
        created_at: r.get(15)?,
    })
}

struct RegularPayrollEmployeeAuthority {
    profile: PayrollEmployeeProfileRow,
    contract: EmploymentContractDbRow,
    attendance: PayrollPreparedAttendance,
}

struct RegularPayrollRunAuthority {
    preparation: PayrollRunPreparation,
    employees_by_user: HashMap<String, RegularPayrollEmployeeAuthority>,
}

type LabelMap = HashMap<String, (String, bool)>;

fn load_related_labels(
    conn: &Connection,
    tenant_id: &str,
    user_ids: &[String],
    site_ids: &[String],
) -> Result<(LabelMap, LabelMap), DbError> {
    let mut users_map = HashMap::new();
    if !user_ids.is_empty() {
        for chunk in user_ids.chunks(SQL_CHUNK_SIZE) {
            let ph = sql_placeholders(2, chunk.len());
            let mut bind: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
            for id in chunk {
                bind.push(id.clone().into());
            }
            let sql = format!(
                "SELECT id, name, is_active FROM users WHERE tenant_id = ?1 AND id IN ({ph})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<bool>>(2)? == Some(true),
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, name, active) in rows {
                users_map.insert(id, (name, active));
            }
        }
    }

    let mut sites_map = HashMap::new();
    if !site_ids.is_empty() {
        for chunk in site_ids.chunks(SQL_CHUNK_SIZE) {
            let ph = sql_placeholders(2, chunk.len());
            let mut bind: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
            for id in chunk {
                bind.push(id.clone().into());
            }
            let sql = format!(
                "SELECT id, name, is_active FROM sites WHERE tenant_id = ?1 AND id IN ({ph})"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt
                .query_map(rusqlite::params_from_iter(bind), |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, Option<bool>>(2)? == Some(true),
                    ))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for (id, name, active) in rows {
                sites_map.insert(id, (name, active));
            }
        }
    }
    Ok((users_map, sites_map))
}

fn prepare_regular_payroll_run_authority(
    conn: &Connection,
    tenant_id: &str,
    run: &PayrollRunRow,
    period_from_date: &str,
    period_until_date: &str,
    period_currency_code: &str,
    time_zone: &str,
) -> Result<RegularPayrollRunAuthority, PayrollError> {
    let profiles: Vec<PayrollEmployeeProfileRow> = conn
        .prepare(
            "SELECT
                p.id, p.tenant_id, p.user_id, p.site_id, p.country_code,
                p.identification_type, p.identification_number,
                p.contributor_type, p.contributor_subtype, p.contract_kind,
                p.integral_salary, p.arl_risk_class, p.health_entity,
                p.pension_entity, p.compensation_fund, p.transport_assistance_eligible,
                p.payment_method, p.payment_account_last4,
                p.effective_from, p.effective_until, p.predecessor_id,
                p.version, p.voided_at, p.created_by_user_id, p.updated_by_user_id,
                p.created_at, p.updated_at
             FROM payroll_employee_profiles p
             WHERE p.tenant_id = ?1
               AND p.voided_at IS NULL
               AND p.effective_from < ?2
               AND (p.effective_until IS NULL OR p.effective_until > ?3)
             LIMIT ?4",
        )?
        .query_map(
            params![
                tenant_id,
                period_until_date,
                period_from_date,
                (MAX_EMPLOYEES + 1) as i64
            ],
            map_profile_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let contracts: Vec<EmploymentContractDbRow> = conn
        .prepare(
            "SELECT
                id, tenant_id, user_id, site_id, position,
                effective_from, effective_until, time_zone, currency_code,
                pay_basis, pay_amount, costing_hourly_rate, predecessor_id,
                version, voided_at, created_by_user_id, updated_by_user_id,
                created_at, updated_at
             FROM employment_contracts
             WHERE tenant_id = ?1
               AND voided_at IS NULL
               AND effective_from < ?2
               AND (effective_until IS NULL OR effective_until > ?3)
             LIMIT ?4",
        )?
        .query_map(
            params![
                tenant_id,
                period_until_date,
                period_from_date,
                (MAX_EMPLOYEES + 1) as i64
            ],
            map_contract_db_row,
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let mut global_blockers: BTreeSet<String> = BTreeSet::new();
    if profiles.len() > MAX_EMPLOYEES || contracts.len() > MAX_EMPLOYEES {
        global_blockers.insert("employee_limit_exceeded".to_string());
    }

    let mut profile_groups: HashMap<String, Vec<PayrollEmployeeProfileRow>> = HashMap::new();
    let mut site_set: BTreeSet<String> = BTreeSet::new();
    for p in &profiles {
        site_set.insert(p.site_id.clone());
    }
    for c in &contracts {
        site_set.insert(c.site_id.clone());
    }
    for p in profiles.into_iter().take(MAX_EMPLOYEES) {
        profile_groups.entry(p.user_id.clone()).or_default().push(p);
    }
    let mut contract_groups: HashMap<String, Vec<EmploymentContractDbRow>> = HashMap::new();
    for c in contracts.into_iter().take(MAX_EMPLOYEES) {
        contract_groups
            .entry(c.user_id.clone())
            .or_default()
            .push(c);
    }

    let mut all_users: BTreeSet<String> = BTreeSet::new();
    all_users.extend(profile_groups.keys().cloned());
    all_users.extend(contract_groups.keys().cloned());
    if all_users.len() > MAX_EMPLOYEES {
        global_blockers.insert("employee_limit_exceeded".to_string());
    }
    let user_ids: Vec<String> = all_users.into_iter().take(MAX_EMPLOYEES).collect();
    let site_ids: Vec<String> = site_set.into_iter().collect();
    let (users_labels, sites_labels) = load_related_labels(conn, tenant_id, &user_ids, &site_ids)?;

    struct BaseEmp {
        user_id: String,
        profile: Option<PayrollEmployeeProfileRow>,
        contract: Option<EmploymentContractDbRow>,
        user_label: Option<(String, bool)>,
        site_id: Option<String>,
        site_label: Option<(String, bool)>,
        active_from: String,
        active_until: String,
        blockers: BTreeSet<String>,
    }

    let mut base_employees: Vec<BaseEmp> = Vec::with_capacity(user_ids.len());
    let mut attendance_windows: Vec<PayrollAttendanceWindow> = Vec::new();

    for user_id in user_ids {
        let mut p_rows = profile_groups.remove(&user_id).unwrap_or_default();
        let mut c_rows = contract_groups.remove(&user_id).unwrap_or_default();
        let p_len = p_rows.len();
        let c_len = c_rows.len();
        let profile = if p_rows.is_empty() {
            None
        } else {
            Some(p_rows.remove(0))
        };
        let contract = if c_rows.is_empty() {
            None
        } else {
            Some(c_rows.remove(0))
        };

        let mut blockers: BTreeSet<String> = BTreeSet::new();
        if profile.is_none() {
            blockers.insert("missing_profile".to_string());
        }
        if contract.is_none() {
            blockers.insert("missing_contract".to_string());
        }
        if p_len > 1 {
            blockers.insert("ambiguous_profile".to_string());
        }
        if c_len > 1 {
            blockers.insert("ambiguous_contract".to_string());
        }
        if let Some(ref p) = profile
            && p.country_code != "CO"
        {
            blockers.insert("unsupported_country".to_string());
        }
        if let Some(ref c) = contract {
            if c.currency_code != period_currency_code {
                blockers.insert("unsupported_currency".to_string());
            }
            if c.time_zone != time_zone {
                blockers.insert("time_zone_mismatch".to_string());
            }
        }
        if let (Some(p), Some(c)) = (profile.as_ref(), contract.as_ref())
            && p.site_id != c.site_id
        {
            blockers.insert("profile_site_mismatch".to_string());
        }

        let (active_from, active_until) =
            if let (Some(p), Some(c)) = (profile.as_ref(), contract.as_ref()) {
                let mut starts = [
                    period_from_date,
                    p.effective_from.as_str(),
                    c.effective_from.as_str(),
                ];
                starts.sort();
                let mut ends = [
                    period_until_date,
                    p.effective_until.as_deref().unwrap_or(period_until_date),
                    c.effective_until.as_deref().unwrap_or(period_until_date),
                ];
                ends.sort();
                if starts[2] >= ends[0] {
                    blockers.insert("profile_contract_window_mismatch".to_string());
                }
                (starts[2].to_string(), ends[0].to_string())
            } else {
                (period_from_date.to_string(), period_until_date.to_string())
            };

        let user_label = users_labels.get(&user_id).cloned();
        if user_label.is_none() {
            blockers.insert("missing_employee".to_string());
        }
        let site_id = profile
            .as_ref()
            .map(|p| p.site_id.clone())
            .or_else(|| contract.as_ref().map(|c| c.site_id.clone()));
        let site_label = site_id
            .as_deref()
            .and_then(|sid| sites_labels.get(sid).cloned());
        if site_label.is_none() {
            blockers.insert("missing_site".to_string());
        }
        for b in &blockers {
            global_blockers.insert(b.clone());
        }

        if blockers.is_empty()
            && contract.as_ref().is_some_and(|c| c.pay_basis == "hourly")
            && active_from < active_until
        {
            let from_iso = zoned_wall_time_to_iso(&active_from, "00:00", time_zone)
                .ok_or(BusinessClockError::InvalidTimezone)?;
            let until_iso = zoned_wall_time_to_iso(&active_until, "00:00", time_zone)
                .ok_or(BusinessClockError::InvalidTimezone)?;
            attendance_windows.push(PayrollAttendanceWindow {
                user_id: user_id.clone(),
                from: from_iso,
                until: until_iso,
            });
        }

        base_employees.push(BaseEmp {
            user_id,
            profile,
            contract,
            user_label,
            site_id,
            site_label,
            active_from,
            active_until,
            blockers,
        });
    }

    let mut attendance_by_user =
        load_payroll_attendance_for_users(conn, tenant_id, &attendance_windows)?;
    let mut employees_by_user: HashMap<String, RegularPayrollEmployeeAuthority> = HashMap::new();
    let mut token_employees: Vec<Value> = Vec::with_capacity(base_employees.len());
    let mut employees: Vec<PayrollPreparationEmployee> = Vec::with_capacity(base_employees.len());

    for emp in base_employees {
        let attendance = if emp
            .contract
            .as_ref()
            .is_some_and(|c| c.pay_basis == "hourly")
        {
            attendance_by_user.remove(&emp.user_id)
        } else {
            None
        };

        let profile_tok = emp.profile.as_ref().map(|p| {
            let pv = serde_json::to_value(p).expect("profile serializes");
            json!({
                "id": p.id,
                "version": p.version,
                "digest": hash_canonical_input(&pv),
            })
        });
        let contract_tok = emp.contract.as_ref().map(|c| {
            let cv = serde_json::to_value(c).expect("contract serializes");
            json!({
                "id": c.id,
                "version": c.version,
                "digest": hash_canonical_input(&cv),
            })
        });
        let attendance_tok = attendance.as_ref().map(|att| {
            let src_tok: Vec<Value> = att
                .sources
                .iter()
                .map(|s| {
                    json!({
                        "kind": s.kind,
                        "sourceId": s.source_id,
                        "sourceVersion": s.source_version,
                        "sourceDigest": s.source_digest,
                    })
                })
                .collect();
            json!({
                "workedSeconds": att.worked_seconds,
                "blockers": att.blockers,
                "sources": src_tok,
            })
        });
        let config_blockers: Vec<String> = emp.blockers.iter().cloned().collect();
        token_employees.push(json!({
            "userId": emp.user_id,
            "profile": profile_tok,
            "contract": contract_tok,
            "activeFrom": emp.active_from,
            "activeUntil": emp.active_until,
            "attendance": attendance_tok,
            "configurationBlockers": config_blockers,
        }));

        let pay_basis = emp.contract.as_ref().map(|c| c.pay_basis.clone());
        let derived_worked_seconds = attendance.as_ref().map(|a| a.worked_seconds);
        let attendance_blockers = attendance
            .as_ref()
            .map(|a| a.blockers.clone())
            .unwrap_or_default();

        if emp.blockers.is_empty()
            && let (Some(profile), Some(contract)) = (emp.profile, emp.contract)
        {
            employees_by_user.insert(
                emp.user_id.clone(),
                RegularPayrollEmployeeAuthority {
                    profile,
                    contract,
                    attendance: attendance.unwrap_or_default(),
                },
            );
        }

        employees.push(PayrollPreparationEmployee {
            user_id: emp.user_id,
            user_name: emp.user_label.as_ref().map(|u| u.0.clone()),
            user_active: emp.user_label.as_ref().map(|u| u.1),
            site_id: emp.site_id,
            site_name: emp.site_label.as_ref().map(|s| s.0.clone()),
            site_active: emp.site_label.as_ref().map(|s| s.1),
            pay_basis,
            derived_worked_seconds,
            attendance_blockers,
            configuration_blockers: config_blockers,
        });
    }

    let policy_overrides = read_tenant_payroll_annual_overrides(conn, tenant_id)?;
    let policy_digest = match resolve_colombia_payroll_policy_segments(
        period_from_date,
        period_until_date,
        Some(&policy_overrides),
    ) {
        ColombiaPayrollPolicyWindowResult::Ok { primary_policy, .. } => {
            let pv = serde_json::to_value(&primary_policy).expect("policy serializes");
            Some(hash_canonical_input(&pv))
        }
        ColombiaPayrollPolicyWindowResult::Missing { .. } => None,
    };

    let authority_token = hash_canonical_input(&json!({
        "runId": run.id,
        "runVersion": run.version,
        "kind": run.kind,
        "policyDigest": policy_digest,
        "employees": token_employees,
    }));
    let ready = global_blockers.is_empty() && !employees.is_empty();

    Ok(RegularPayrollRunAuthority {
        preparation: PayrollRunPreparation {
            run_id: run.id.clone(),
            run_version: run.version,
            kind: run.kind.clone(),
            authority_token,
            employees,
            blockers: global_blockers.into_iter().collect(),
            ready,
        },
        employees_by_user,
    })
}

fn get_adjustment_payroll_run_preparation(
    conn: &Connection,
    tenant_id: &str,
    run: &PayrollRunRow,
) -> Result<PayrollRunPreparation, PayrollError> {
    let Some(ref original_run_id) = run.original_run_id else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };
    let original: Option<(String, Option<i64>)> = conn
        .query_row(
            "SELECT id, approved_revision
             FROM payroll_runs
             WHERE tenant_id = ?1 AND id = ?2 AND status = 'approved'
             LIMIT 1",
            params![tenant_id, original_run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((original_id, Some(approved_revision))) = original else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };

    let rev_row: Option<(String, Value)> = conn
        .query_row(
            "SELECT id, policy_snapshot_json
             FROM payroll_run_revisions
             WHERE tenant_id = ?1 AND run_id = ?2 AND revision = ?3 AND status = 'complete'
             LIMIT 1",
            params![tenant_id, original_id, approved_revision],
            |r| {
                let raw: String = r.get(1)?;
                Ok((r.get(0)?, parse_json_col(&raw, 1)?))
            },
        )
        .optional()?;
    let Some((rev_id, policy_snapshot)) = rev_row else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };

    struct OrigEmpResult {
        id: String,
        user_id: String,
        employment_contract_id: String,
        source_snapshot: Value,
    }
    let mut results: Vec<OrigEmpResult> = conn
        .prepare(
            "SELECT id, user_id, employment_contract_id, source_snapshot_json
             FROM payroll_employee_results
             WHERE tenant_id = ?1 AND revision_id = ?2 AND status = 'complete'
             LIMIT ?3",
        )?
        .query_map(
            params![tenant_id, rev_id, (MAX_EMPLOYEES + 1) as i64],
            |r| {
                let snap_raw: String = r.get(3)?;
                Ok(OrigEmpResult {
                    id: r.get(0)?,
                    user_id: r.get(1)?,
                    employment_contract_id: r.get(2)?,
                    source_snapshot: parse_json_col(&snap_raw, 3)?,
                })
            },
        )?
        .collect::<Result<Vec<_>, _>>()?;

    let mut global_blockers: BTreeSet<String> = BTreeSet::new();
    if results.len() > MAX_EMPLOYEES {
        global_blockers.insert("employee_limit_exceeded".to_string());
        results.truncate(MAX_EMPLOYEES);
    }

    struct ContractSrc {
        employee_result_id: String,
        source_id: String,
        source_version: Option<i64>,
        source_digest: String,
        source_snapshot: Value,
    }
    let mut contract_src_by_result: HashMap<String, ContractSrc> = HashMap::new();
    if !results.is_empty() {
        let result_ids: Vec<String> = results.iter().map(|r| r.id.clone()).collect();
        for chunk in result_ids.chunks(SQL_CHUNK_SIZE) {
            let ph = sql_placeholders(2, chunk.len());
            let mut bind: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
            for id in chunk {
                bind.push(id.clone().into());
            }
            let sql = format!(
                "SELECT employee_result_id, source_id, source_version, source_digest, source_snapshot_json
                 FROM payroll_result_sources
                 WHERE tenant_id = ?1
                   AND employee_result_id IN ({ph})
                   AND kind = 'employment_contract'"
            );
            let rows = conn
                .prepare(&sql)?
                .query_map(rusqlite::params_from_iter(bind), |r| {
                    let snap_raw: String = r.get(4)?;
                    Ok(ContractSrc {
                        employee_result_id: r.get(0)?,
                        source_id: r.get(1)?,
                        source_version: r.get(2)?,
                        source_digest: r.get(3)?,
                        source_snapshot: parse_json_col(&snap_raw, 4)?,
                    })
                })?
                .collect::<Result<Vec<_>, _>>()?;
            for row in rows {
                contract_src_by_result.insert(row.employee_result_id.clone(), row);
            }
        }
    }

    let user_ids: Vec<String> = results.iter().map(|r| r.user_id.clone()).collect();
    let site_ids: Vec<String> = results
        .iter()
        .filter_map(|r| {
            r.source_snapshot
                .get("payrollProfile")
                .and_then(|p| p.get("siteId"))
                .and_then(Value::as_str)
                .map(ToString::to_string)
        })
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let (users_labels, sites_labels) = load_related_labels(conn, tenant_id, &user_ids, &site_ids)?;

    results.sort_by(|a, b| a.user_id.cmp(&b.user_id));

    let mut employees: Vec<PayrollPreparationEmployee> = Vec::with_capacity(results.len());
    for res in &results {
        let profile_val = res.source_snapshot.get("payrollProfile");
        let prof_user_id = profile_val
            .and_then(|p| p.get("userId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let prof_site_id = profile_val
            .and_then(|p| p.get("siteId"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let prof_version = profile_val
            .and_then(|p| p.get("version"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let prof_country = profile_val
            .and_then(|p| p.get("countryCode"))
            .and_then(Value::as_str)
            .unwrap_or("");

        let contract_src = contract_src_by_result.get(&res.id);
        let contract =
            contract_src.and_then(|s| parse_payroll_contract_evidence(&s.source_snapshot));
        let user_label = users_labels.get(&res.user_id);
        let site_label = sites_labels.get(prof_site_id);

        let mut blockers: BTreeSet<String> = BTreeSet::new();
        if prof_user_id != res.user_id || prof_version < 1 || prof_country != "CO" {
            blockers.insert("missing_profile".to_string());
        }
        let contract_invalid = match (contract_src, contract.as_ref()) {
            (Some(cs), Some(c)) => {
                cs.source_id != res.employment_contract_id
                    || cs.source_version != Some(c.version)
                    || hash_canonical_input(&cs.source_snapshot) != cs.source_digest
                    || c.user_id != res.user_id
                    || c.site_id != prof_site_id
            }
            _ => true,
        };
        if contract_invalid {
            blockers.insert("missing_contract".to_string());
        }
        if user_label.is_none() {
            blockers.insert("missing_employee".to_string());
        }
        if site_label.is_none() {
            blockers.insert("missing_site".to_string());
        }
        for b in &blockers {
            global_blockers.insert(b.clone());
        }
        employees.push(PayrollPreparationEmployee {
            user_id: res.user_id.clone(),
            user_name: user_label.map(|u| u.0.clone()),
            user_active: user_label.map(|u| u.1),
            site_id: Some(prof_site_id.to_string()),
            site_name: site_label.map(|s| s.0.clone()),
            site_active: site_label.map(|s| s.1),
            pay_basis: contract.map(|c| c.pay_basis),
            derived_worked_seconds: None,
            attendance_blockers: Vec::new(),
            configuration_blockers: blockers.into_iter().collect(),
        });
    }

    let token_employees: Vec<Value> = results
        .iter()
        .map(|res| {
            let cs = contract_src_by_result.get(&res.id).map(|s| {
                json!({
                    "sourceId": s.source_id,
                    "sourceVersion": s.source_version,
                    "sourceDigest": s.source_digest,
                })
            });
            json!({
                "id": res.id,
                "userId": res.user_id,
                "sourceSnapshot": res.source_snapshot,
                "contractSource": cs,
            })
        })
        .collect();

    let authority_token = hash_canonical_input(&json!({
        "runId": run.id,
        "runVersion": run.version,
        "kind": run.kind,
        "originalRunId": original_id,
        "originalRevision": approved_revision,
        "policyDigest": hash_canonical_input(&policy_snapshot),
        "employees": token_employees,
    }));
    let ready = global_blockers.is_empty() && !employees.is_empty();

    Ok(PayrollRunPreparation {
        run_id: run.id.clone(),
        run_version: run.version,
        kind: run.kind.clone(),
        authority_token,
        employees,
        blockers: global_blockers.into_iter().collect(),
        ready,
    })
}

pub fn get_payroll_run_preparation(
    conn: &Connection,
    tenant_id: &str,
    run_id: &str,
) -> Result<PayrollRunPreparation, PayrollError> {
    let Some(run) = conn
        .query_row(
            SELECT_RUN_BY_ID_SQL,
            params![tenant_id, run_id],
            map_run_row,
        )
        .optional()?
    else {
        return Err(PayrollError::domain(PayrollReason::NotFound));
    };
    if run.status != "draft" {
        return Err(PayrollError::domain(PayrollReason::State));
    }
    let period = get_payroll_period(conn, tenant_id, &run.period_id)?;
    if period.status != "open" {
        return Err(PayrollError::domain(PayrollReason::State));
    }
    let clock = resolve_tenant_business_clock(conn, tenant_id, Utc::now())?;
    if clock.country_code != "CO" || period.country_code != "CO" {
        return Err(PayrollError::domain(PayrollReason::Country));
    }
    if period.currency_code != "COP" {
        return Err(PayrollError::domain(PayrollReason::Currency));
    }
    if run.kind == "adjustment" {
        get_adjustment_payroll_run_preparation(conn, tenant_id, &run)
    } else {
        Ok(prepare_regular_payroll_run_authority(
            conn,
            tenant_id,
            &run,
            &period.from_date,
            &period.until_date,
            &period.currency_code,
            &clock.timezone,
        )?
        .preparation)
    }
}

// ============================================================================
// RUN READS (`services/payroll/reads.ts`)
// ============================================================================

pub fn list_payroll_runs(
    conn: &Connection,
    tenant_id: &str,
    input: &ListPayrollRunsInput,
) -> Result<PayrollRunsPage, DbError> {
    let mut sql = String::from(
        "SELECT
            r.id, r.tenant_id, r.period_id, r.kind, r.original_run_id, r.status,
            r.current_revision, r.reviewed_revision, r.approved_revision, r.version,
            r.created_by_user_id, r.reviewed_by_user_id, r.approved_by_user_id,
            r.reviewed_at, r.approved_at, r.created_at, r.updated_at,
            p.from_date, p.until_date, p.pay_date, p.currency_code
         FROM payroll_runs r
         INNER JOIN payroll_periods p
           ON p.tenant_id = r.tenant_id AND p.id = r.period_id
         WHERE r.tenant_id = ?1",
    );
    let mut bind: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
    if let Some(ref period_id) = input.period_id {
        bind.push(period_id.clone().into());
        sql.push_str(&format!(" AND r.period_id = ?{}", bind.len()));
    }
    if let Some(ref status) = input.status {
        bind.push(status.clone().into());
        sql.push_str(&format!(" AND r.status = ?{}", bind.len()));
    }
    if let Some((ref c_at, ref c_id)) = input.cursor {
        bind.push(c_at.clone().into());
        let i_at = bind.len();
        bind.push(c_id.clone().into());
        let i_id = bind.len();
        sql.push_str(&format!(
            " AND (r.created_at < ?{i_at} OR (r.created_at = ?{i_at} AND r.id < ?{i_id}))"
        ));
    }
    bind.push((input.limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY r.created_at DESC, r.id DESC LIMIT ?{}",
        bind.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(rusqlite::params_from_iter(bind), |r| {
            let run = map_run_row(r)?;
            Ok(PayrollRunListItem {
                run,
                period_from_date: r.get(17)?,
                period_until_date: r.get(18)?,
                period_pay_date: r.get(19)?,
                currency_code: r.get(20)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > input.limit;
    let items: Vec<_> = rows.into_iter().take(input.limit as usize).collect();
    let next_cursor = if has_more {
        items.last().map(|last| PayrollRunCursor {
            created_at: last.run.created_at.clone(),
            id: last.run.id.clone(),
        })
    } else {
        None
    };
    Ok(PayrollRunsPage { items, next_cursor })
}

pub fn get_payroll_run(
    conn: &Connection,
    tenant_id: &str,
    run_id: &str,
) -> Result<PayrollRunDetail, PayrollError> {
    let Some(run) = conn
        .query_row(
            SELECT_RUN_BY_ID_SQL,
            params![tenant_id, run_id],
            map_run_row,
        )
        .optional()?
    else {
        return Err(PayrollError::domain(PayrollReason::NotFound));
    };
    let period = get_payroll_period(conn, tenant_id, &run.period_id)?;
    let revisions_all: Vec<PayrollRunRevisionRow> = conn
        .prepare(
            "SELECT
                id, tenant_id, run_id, revision, status, policy_version,
                policy_snapshot_json, source_cutoff, currency_code,
                gross_amount, deduction_amount, net_amount, employer_contribution_amount,
                blockers_json, generated_by_user_id, created_at
             FROM payroll_run_revisions
             WHERE tenant_id = ?1 AND run_id = ?2
             ORDER BY revision DESC
             LIMIT 101",
        )?
        .query_map(params![tenant_id, run.id], map_revision_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let revisions_truncated = revisions_all.len() > 100;
    let revisions = revisions_all.into_iter().take(100).collect();

    let events_all: Vec<PayrollRunEventRow> = conn
        .prepare(
            "SELECT
                id, tenant_id, run_id, version, kind, revision, actor_id,
                operation_id, reason, snapshot_json, created_at
             FROM payroll_run_events
             WHERE tenant_id = ?1 AND run_id = ?2
             ORDER BY version DESC
             LIMIT 101",
        )?
        .query_map(params![tenant_id, run.id], |r| {
            let snap_raw: String = r.get(9)?;
            Ok(PayrollRunEventRow {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                run_id: r.get(2)?,
                version: r.get(3)?,
                kind: r.get(4)?,
                revision: r.get(5)?,
                actor_id: r.get(6)?,
                operation_id: r.get(7)?,
                reason: r.get(8)?,
                snapshot: parse_json_col(&snap_raw, 9)?,
                created_at: r.get(10)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let events_truncated = events_all.len() > 100;
    let events = events_all.into_iter().take(100).collect();

    Ok(PayrollRunDetail {
        run,
        period,
        revisions,
        revisions_truncated,
        events,
        events_truncated,
    })
}

pub fn get_payroll_run_revision(
    conn: &Connection,
    tenant_id: &str,
    run_id: &str,
    revision_num: i64,
    cursor: Option<(&str, &str)>,
    limit: i64,
) -> Result<PayrollRunRevisionDetail, PayrollError> {
    let run_exists: Option<String> = conn
        .query_row(
            "SELECT id FROM payroll_runs WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, run_id],
            |r| r.get(0),
        )
        .optional()?;
    if run_exists.is_none() {
        return Err(PayrollError::domain(PayrollReason::NotFound));
    }
    let Some(revision) = conn
        .query_row(
            "SELECT
                id, tenant_id, run_id, revision, status, policy_version,
                policy_snapshot_json, source_cutoff, currency_code,
                gross_amount, deduction_amount, net_amount, employer_contribution_amount,
                blockers_json, generated_by_user_id, created_at
             FROM payroll_run_revisions
             WHERE tenant_id = ?1 AND run_id = ?2 AND revision = ?3
             LIMIT 1",
            params![tenant_id, run_id, revision_num],
            map_revision_row,
        )
        .optional()?
    else {
        return Err(PayrollError::domain(PayrollReason::NotFound));
    };

    let mut sql = String::from(
        "SELECT
            er.id, er.tenant_id, er.revision_id, er.user_id, er.payroll_profile_id,
            er.employment_contract_id, er.source_snapshot_json, er.status, er.currency_code,
            er.gross_amount, er.deduction_amount, er.net_amount, er.employer_contribution_amount,
            er.blockers_json, er.created_at, u.name, u.is_active
         FROM payroll_employee_results er
         INNER JOIN users u ON u.tenant_id = er.tenant_id AND u.id = er.user_id
         WHERE er.tenant_id = ?1 AND er.revision_id = ?2",
    );
    let mut bind: Vec<rusqlite::types::Value> =
        vec![tenant_id.to_string().into(), revision.id.clone().into()];
    if let Some((c_user, c_id)) = cursor {
        bind.push(c_user.to_string().into());
        let i_u = bind.len();
        bind.push(c_id.to_string().into());
        let i_id = bind.len();
        sql.push_str(&format!(
            " AND (er.user_id > ?{i_u} OR (er.user_id = ?{i_u} AND er.id > ?{i_id}))"
        ));
    }
    bind.push((limit + 1).into());
    sql.push_str(&format!(
        " ORDER BY er.user_id ASC, er.id ASC LIMIT ?{}",
        bind.len()
    ));

    let rows: Vec<PayrollEmployeeResultItem> = conn
        .prepare(&sql)?
        .query_map(rusqlite::params_from_iter(bind), |r| {
            let snap_raw: String = r.get(6)?;
            let blockers_raw: String = r.get(13)?;
            Ok(PayrollEmployeeResultItem {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                revision_id: r.get(2)?,
                user_id: r.get(3)?,
                payroll_profile_id: r.get(4)?,
                employment_contract_id: r.get(5)?,
                source_snapshot: parse_json_col(&snap_raw, 6)?,
                status: r.get(7)?,
                currency_code: r.get(8)?,
                gross_amount: r.get(9)?,
                deduction_amount: r.get(10)?,
                net_amount: r.get(11)?,
                employer_contribution_amount: r.get(12)?,
                blockers: parse_string_vec_col(&blockers_raw, 13)?,
                created_at: r.get(14)?,
                user_name: r.get(15)?,
                user_active: r.get::<_, Option<bool>>(16)? == Some(true),
                concepts: Vec::new(),
                sources: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let has_more = (rows.len() as i64) > limit;
    let mut items: Vec<_> = rows.into_iter().take(limit as usize).collect();

    if !items.is_empty() {
        let ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
        let ph = sql_placeholders(2, ids.len());

        let mut bind_c: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
        for id in &ids {
            bind_c.push(id.clone().into());
        }
        let sql_c = format!(
            "SELECT id, tenant_id, employee_result_id, category, code, label, origin, unit,
                    quantity, rate, base_amount, amount, source_refs_json, manual_reason,
                    created_by_user_id, created_at
             FROM payroll_concept_lines
             WHERE tenant_id = ?1 AND employee_result_id IN ({ph})"
        );
        let concepts = conn
            .prepare(&sql_c)?
            .query_map(rusqlite::params_from_iter(bind_c), |r| {
                let refs_raw: String = r.get(12)?;
                Ok(PayrollConceptLineRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    employee_result_id: r.get(2)?,
                    category: r.get(3)?,
                    code: r.get(4)?,
                    label: r.get(5)?,
                    origin: r.get(6)?,
                    unit: r.get(7)?,
                    quantity: r.get(8)?,
                    rate: r.get(9)?,
                    base_amount: r.get(10)?,
                    amount: r.get(11)?,
                    source_refs: parse_string_vec_col(&refs_raw, 12)?,
                    manual_reason: r.get(13)?,
                    created_by_user_id: r.get(14)?,
                    created_at: r.get(15)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut bind_s: Vec<rusqlite::types::Value> = vec![tenant_id.to_string().into()];
        for id in &ids {
            bind_s.push(id.clone().into());
        }
        let sql_s = format!(
            "SELECT id, tenant_id, employee_result_id, kind, source_id, source_version,
                    source_digest, source_snapshot_json, created_at
             FROM payroll_result_sources
             WHERE tenant_id = ?1 AND employee_result_id IN ({ph})"
        );
        let sources = conn
            .prepare(&sql_s)?
            .query_map(rusqlite::params_from_iter(bind_s), |r| {
                let snap_raw: String = r.get(7)?;
                Ok(PayrollResultSourceRow {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    employee_result_id: r.get(2)?,
                    kind: r.get(3)?,
                    source_id: r.get(4)?,
                    source_version: r.get(5)?,
                    source_digest: r.get(6)?,
                    source_snapshot: parse_json_col(&snap_raw, 7)?,
                    created_at: r.get(8)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut concepts_by: HashMap<String, Vec<PayrollConceptLineRow>> = HashMap::new();
        for c in concepts {
            concepts_by
                .entry(c.employee_result_id.clone())
                .or_default()
                .push(c);
        }
        let mut sources_by: HashMap<String, Vec<PayrollResultSourceRow>> = HashMap::new();
        for s in sources {
            sources_by
                .entry(s.employee_result_id.clone())
                .or_default()
                .push(s);
        }
        for item in &mut items {
            item.concepts = concepts_by.remove(&item.id).unwrap_or_default();
            item.sources = sources_by.remove(&item.id).unwrap_or_default();
        }
    }

    let next_cursor = if has_more {
        items.last().map(|last| PayrollRunRevisionCursor {
            user_id: last.user_id.clone(),
            id: last.id.clone(),
        })
    } else {
        None
    };

    Ok(PayrollRunRevisionDetail {
        revision,
        employees: items,
        next_cursor,
    })
}

// ============================================================================
// RUN WRITES (`application/payroll/runs.ts`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ManualConceptInput {
    pub category: String,
    pub code: String,
    pub label: String,
    pub amount: f64,
    pub reason: String,
}

#[derive(Debug, Clone)]
pub enum WithholdingInput {
    ReviewRequired,
    Complete { amount: f64, reason: String },
}

#[derive(Debug, Clone)]
pub struct EmployeeSettlementInput {
    pub user_id: String,
    pub payroll_days: Option<i64>,
    pub ordinary_worked_seconds: Option<i64>,
    pub employee_classification: String,
    pub holiday_calendar_reviewed: bool,
    pub employee_rest_day_reviewed: bool,
    pub contribution_exemption: String,
    pub contribution_base_amount: Option<f64>,
    pub transport_assistance: String,
    pub withholding: WithholdingInput,
    pub benefits_reviewed: bool,
    pub review_reason: String,
    pub manual_concepts: Vec<ManualConceptInput>,
}

#[derive(Debug, Clone)]
pub struct RecalculateRunInput {
    pub run_id: String,
    pub expected_version: i64,
    pub authority_token: String,
    pub policy_acknowledged: bool,
    pub employees: Vec<EmployeeSettlementInput>,
    pub reason: String,
}

fn run_command_result(row: &PayrollRunRow) -> PayrollRunCommandResult {
    PayrollRunCommandResult {
        id: row.id.clone(),
        kind: row.kind.clone(),
        status: row.status.clone(),
        current_revision: row.current_revision,
        reviewed_revision: row.reviewed_revision,
        approved_revision: row.approved_revision,
        version: row.version,
    }
}

fn finish_run_in_tx(
    tx: &Transaction<'_>,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &PayrollRunRow,
) -> Result<PayrollRunCommandResult, PayrollError> {
    let result = run_command_result(row);
    let val = serde_json::to_value(&result).expect("run command result serializes");
    complete_command_in_tx(
        tx,
        &meta.lookup,
        &meta.identity,
        meta.reservation_id,
        meta.request_hash,
        &val,
    )?;
    Ok(result)
}

fn record_run_event_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &PayrollRunRow,
    kind: &str,
    reason: &str,
) -> Result<(), PayrollError> {
    let snap = json!({
        "status": row.status,
        "currentRevision": row.current_revision,
        "reviewedRevision": row.reviewed_revision,
        "approvedRevision": row.approved_revision,
        "version": row.version,
    });
    tx.execute(
        "INSERT INTO payroll_run_events (
            id, tenant_id, run_id, version, kind, revision, actor_id,
            operation_id, reason, snapshot_json, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            nanoid_21(),
            tenant_id,
            row.id,
            row.version,
            kind,
            row.current_revision,
            actor_id,
            meta.operation_id,
            reason,
            serde_json::to_string(&snap).expect("run snapshot serializes"),
            row.updated_at,
        ],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn audit_run_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    row: &PayrollRunRow,
    before: Option<&PayrollRunRow>,
    kind: &str,
) -> Result<(), PayrollError> {
    let before_json = before.map(|b| {
        json!({
            "status": b.status,
            "currentRevision": b.current_revision,
            "version": b.version,
        })
    });
    let after_json = json!({
        "status": row.status,
        "currentRevision": row.current_revision,
        "version": row.version,
        "kind": kind,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "payroll_run.changed",
            resource_type: "payroll_run",
            resource_id: &row.id,
            before: before_json.as_ref(),
            after: Some(&after_json),
            metadata: None,
            operation_id: Some(meta.operation_id),
            id: None,
            created_at: None,
        },
    )?;
    Ok(())
}

fn require_open_co_period_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    period_id: &str,
) -> Result<PayrollPeriodRow, PayrollError> {
    let period = get_payroll_period(tx, tenant_id, period_id)?;
    if period.status != "open" {
        return Err(PayrollError::domain(PayrollReason::State));
    }
    if period.country_code != "CO" {
        return Err(PayrollError::domain(PayrollReason::Country));
    }
    if period.currency_code != "COP" {
        return Err(PayrollError::domain(PayrollReason::Currency));
    }
    Ok(period)
}

fn require_run_version_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    run_id: &str,
    expected_version: i64,
) -> Result<PayrollRunRow, PayrollError> {
    let Some(row) = tx
        .query_row(
            SELECT_RUN_BY_ID_SQL,
            params![tenant_id, run_id],
            map_run_row,
        )
        .optional()?
    else {
        return Err(PayrollError::domain(PayrollReason::NotFound));
    };
    if row.version != expected_version {
        return Err(PayrollError::domain(PayrollReason::Version));
    }
    Ok(row)
}

fn require_adjustment_original_policy_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    run: &PayrollRunRow,
) -> Result<ColombiaPayrollPolicy, PayrollError> {
    let Some(ref original_run_id) = run.original_run_id else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };
    let original: Option<(String, Option<i64>)> = tx
        .query_row(
            "SELECT id, approved_revision
             FROM payroll_runs
             WHERE tenant_id = ?1 AND id = ?2 AND status = 'approved'
             LIMIT 1",
            params![tenant_id, original_run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((original_id, Some(approved_rev))) = original else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };
    let snap_raw: Option<String> = tx
        .query_row(
            "SELECT policy_snapshot_json
             FROM payroll_run_revisions
             WHERE tenant_id = ?1 AND run_id = ?2 AND revision = ?3 AND status = 'complete'
             LIMIT 1",
            params![tenant_id, original_id, approved_rev],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw) = snap_raw else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };
    serde_json::from_str::<ColombiaPayrollPolicy>(&raw)
        .map_err(|_| PayrollError::domain(PayrollReason::Adjustment))
}

struct AdjustmentAuthority {
    profile_id: String,
    profile_snapshot: PayrollEmployeeProfileSnapshot,
    contract_id: String,
    contract_evidence: PayrollContractEvidence,
    sources: Vec<PayrollPreparedSource>,
    adjustment_source: Value,
}

fn load_adjustment_authority_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    run: &PayrollRunRow,
    user_id: &str,
) -> Result<AdjustmentAuthority, PayrollError> {
    let Some(ref original_run_id) = run.original_run_id else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };
    let original: Option<(String, Option<i64>)> = tx
        .query_row(
            "SELECT id, approved_revision
             FROM payroll_runs
             WHERE tenant_id = ?1 AND id = ?2 AND status = 'approved'
             LIMIT 1",
            params![tenant_id, original_run_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((original_id, Some(approved_rev))) = original else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };
    let rev_id: Option<String> = tx
        .query_row(
            "SELECT id
             FROM payroll_run_revisions
             WHERE tenant_id = ?1 AND run_id = ?2 AND revision = ?3 AND status = 'complete'
             LIMIT 1",
            params![tenant_id, original_id, approved_rev],
            |r| r.get(0),
        )
        .optional()?;
    let Some(rev_id) = rev_id else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };
    let orig_res: Option<(String, String, String, Value)> = tx
        .query_row(
            "SELECT id, payroll_profile_id, employment_contract_id, source_snapshot_json
             FROM payroll_employee_results
             WHERE tenant_id = ?1 AND revision_id = ?2 AND user_id = ?3 AND status = 'complete'
             LIMIT 1",
            params![tenant_id, rev_id, user_id],
            |r| {
                let snap: String = r.get(3)?;
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, parse_json_col(&snap, 3)?))
            },
        )
        .optional()?;
    let Some((orig_res_id, profile_id, contract_id, orig_source_snap)) = orig_res else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };

    let prof_exists: Option<String> = tx
        .query_row(
            "SELECT id FROM payroll_employee_profiles
             WHERE tenant_id = ?1 AND id = ?2 AND user_id = ?3
             LIMIT 1",
            params![tenant_id, profile_id, user_id],
            |r| r.get(0),
        )
        .optional()?;
    let contract_exists: Option<String> = tx
        .query_row(
            "SELECT id FROM employment_contracts
             WHERE tenant_id = ?1 AND id = ?2 AND user_id = ?3
             LIMIT 1",
            params![tenant_id, contract_id, user_id],
            |r| r.get(0),
        )
        .optional()?;
    if prof_exists.is_none() || contract_exists.is_none() {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    }

    let orig_sources: Vec<PayrollPreparedSource> = tx
        .prepare(
            "SELECT kind, source_id, source_version, source_digest, source_snapshot_json
             FROM payroll_result_sources
             WHERE tenant_id = ?1 AND employee_result_id = ?2
               AND kind IN ('payroll_profile', 'employment_contract')",
        )?
        .query_map(params![tenant_id, orig_res_id], |r| {
            let snap: String = r.get(4)?;
            Ok(PayrollPreparedSource {
                kind: r.get(0)?,
                source_id: r.get(1)?,
                source_version: r.get(2)?,
                source_digest: r.get(3)?,
                source_snapshot: parse_json_col(&snap, 4)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let profile_source = orig_sources
        .iter()
        .find(|s| s.kind == "payroll_profile")
        .cloned();
    let contract_source = orig_sources
        .iter()
        .find(|s| s.kind == "employment_contract")
        .cloned();
    let (Some(profile_source), Some(contract_source)) = (profile_source, contract_source) else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };

    let frozen_profile: PayrollEmployeeProfileSnapshot = orig_source_snap
        .get("payrollProfile")
        .and_then(|v| serde_json::from_value(v.clone()).ok())
        .ok_or_else(|| PayrollError::domain(PayrollReason::Adjustment))?;
    let Some(frozen_contract) = parse_payroll_contract_evidence(&contract_source.source_snapshot)
    else {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    };

    let snap_contract_id = orig_source_snap
        .get("employmentContractId")
        .and_then(Value::as_str);
    let snap_contract_ver = orig_source_snap
        .get("employmentContractVersion")
        .and_then(Value::as_i64);

    if frozen_profile.user_id != user_id
        || frozen_profile.country_code != "CO"
        || frozen_contract.user_id != user_id
        || frozen_contract.site_id != frozen_profile.site_id
        || frozen_contract.currency_code != "COP"
        || profile_source.source_id != profile_id
        || contract_source.source_id != contract_id
        || profile_source.source_version != Some(frozen_profile.version)
        || contract_source.source_version != Some(frozen_contract.version)
        || hash_canonical_input(&profile_source.source_snapshot) != profile_source.source_digest
        || hash_canonical_input(&contract_source.source_snapshot) != contract_source.source_digest
        || snap_contract_id != Some(contract_id.as_str())
        || snap_contract_ver != Some(frozen_contract.version)
    {
        return Err(PayrollError::domain(PayrollReason::Adjustment));
    }

    Ok(AdjustmentAuthority {
        profile_id,
        profile_snapshot: frozen_profile,
        contract_id,
        contract_evidence: frozen_contract,
        sources: vec![profile_source, contract_source],
        adjustment_source: json!({
            "runId": original_id,
            "revision": approved_rev,
            "employeeResultId": orig_res_id,
        }),
    })
}

fn settlement_review_snapshot(
    operation_id: &str,
    policy_acknowledged: bool,
    employee: &EmployeeSettlementInput,
) -> Value {
    let withholding = match &employee.withholding {
        WithholdingInput::ReviewRequired => json!({ "status": "review_required" }),
        WithholdingInput::Complete { amount, reason } => json!({
            "status": "complete",
            "amount": json_money(*amount),
            "reason": reason,
        }),
    };
    let manual: Vec<Value> = employee
        .manual_concepts
        .iter()
        .map(|c| {
            json!({
                "category": c.category,
                "code": c.code,
                "label": c.label,
                "amount": json_money(c.amount),
                "reason": c.reason,
            })
        })
        .collect();
    json!({
        "operationId": operation_id,
        "policyAcknowledged": policy_acknowledged,
        "payrollDays": employee.payroll_days,
        "ordinaryWorkedSeconds": employee.ordinary_worked_seconds,
        "employeeClassification": employee.employee_classification,
        "holidayCalendarReviewed": employee.holiday_calendar_reviewed,
        "employeeRestDayReviewed": employee.employee_rest_day_reviewed,
        "contributionExemption": employee.contribution_exemption,
        "contributionBaseAmount": employee.contribution_base_amount.map(json_money),
        "transportAssistance": employee.transport_assistance,
        "withholding": withholding,
        "benefitsReviewed": employee.benefits_reviewed,
        "reviewReason": employee.review_reason,
        "manualConcepts": manual,
    })
}

struct PreparedEmployee {
    user_id: String,
    profile_id: String,
    contract_id: String,
    source_snapshot: Value,
    sources: Vec<PayrollPreparedSource>,
    calculation: ColombiaPrePayrollResult,
}

#[allow(clippy::too_many_arguments)]
fn prepare_employee_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    operation_id: &str,
    run: &PayrollRunRow,
    period: &PayrollPeriodRow,
    policy: &ColombiaPayrollPolicy,
    input: &RecalculateRunInput,
    employee: &EmployeeSettlementInput,
    source_cutoff: &str,
    regular_authority: Option<&RegularPayrollEmployeeAuthority>,
) -> Result<PreparedEmployee, PayrollError> {
    let review_ref =
        |field: &str| format!("payroll_review:{operation_id}:{}:{field}", employee.user_id);

    let policy_sources: Vec<PayrollPreparedSource> = match policy.policy_segments.as_ref() {
        Some(segs) if segs.len() > 1 => segs
            .iter()
            .map(|seg| {
                let mut seg_policy = policy.clone();
                seg_policy.policy_version = seg.policy_version.clone();
                seg_policy.effective_from = seg.from_date.clone();
                seg_policy.effective_until = Some(seg.until_date.clone());
                seg_policy.weekly_regular_seconds = seg.weekly_regular_seconds;
                seg_policy.rest_day_premium_rate = seg.rest_day_premium_rate;
                payroll_prepared_source(
                    "policy",
                    seg.policy_version.clone(),
                    None,
                    serde_json::to_value(&seg_policy).expect("policy serializes"),
                )
            })
            .collect(),
        _ => vec![payroll_prepared_source(
            "policy",
            policy.policy_version.clone(),
            None,
            serde_json::to_value(policy).expect("policy serializes"),
        )],
    };
    let policy_ids: Vec<String> = policy_sources.iter().map(|s| s.source_id.clone()).collect();

    let (
        profile_id,
        profile_evidence,
        contract_id,
        contract_evidence,
        attendance,
        authority_sources,
        adjustment_source,
    ) = if run.kind == "regular" {
        let Some(reg) = regular_authority else {
            return Err(PayrollError::domain(PayrollReason::EmployeeSet));
        };
        let prof_snap = profile_to_snapshot(&reg.profile);
        let contract_frozen = freeze_payroll_contract(&reg.contract);
        let c_ev = PayrollContractEvidence {
            user_id: reg.contract.user_id.clone(),
            site_id: reg.contract.site_id.clone(),
            currency_code: reg.contract.currency_code.clone(),
            pay_basis: reg.contract.pay_basis.clone(),
            pay_amount: reg.contract.pay_amount,
            version: reg.contract.version,
        };
        let auth_sources = vec![
            payroll_prepared_source(
                "payroll_profile",
                reg.profile.id.clone(),
                Some(reg.profile.version),
                serde_json::to_value(&prof_snap).expect("profile snapshot serializes"),
            ),
            payroll_prepared_source(
                "employment_contract",
                reg.contract.id.clone(),
                Some(reg.contract.version),
                contract_frozen,
            ),
        ];
        (
            reg.profile.id.clone(),
            prof_snap,
            reg.contract.id.clone(),
            c_ev,
            reg.attendance.clone(),
            auth_sources,
            Value::Null,
        )
    } else {
        let adj = load_adjustment_authority_in_tx(tx, tenant_id, run, &employee.user_id)?;
        (
            adj.profile_id,
            adj.profile_snapshot,
            adj.contract_id,
            adj.contract_evidence,
            PayrollPreparedAttendance::default(),
            adj.sources,
            adj.adjustment_source,
        )
    };

    let calc_input = ColombiaPrePayrollInput {
        policy_date: period.from_date.clone(),
        policy_acknowledged: input.policy_acknowledged,
        currency_code: period.currency_code.clone(),
        contract: CalcContractInput {
            id: contract_id.clone(),
            version: contract_evidence.version,
            pay_basis: contract_evidence.pay_basis.clone(),
            pay_amount: contract_evidence.pay_amount,
            integral_salary: profile_evidence.integral_salary,
            arl_risk_class: profile_evidence.arl_risk_class,
        },
        settlement: CalcSettlementInput {
            payroll_days: employee.payroll_days,
            ordinary_worked_seconds: employee.ordinary_worked_seconds,
            employee_classification: employee.employee_classification.clone(),
            holiday_calendar_reviewed: employee.holiday_calendar_reviewed,
            employee_rest_day_reviewed: employee.employee_rest_day_reviewed,
            contribution_exemption: employee.contribution_exemption.clone(),
            contribution_base_amount: employee.contribution_base_amount,
            transport_assistance: employee.transport_assistance.clone(),
            transport_assistance_eligible: profile_evidence.transport_assistance_eligible,
            withholding: match &employee.withholding {
                WithholdingInput::ReviewRequired => CalcWithholdingInput::ReviewRequired,
                WithholdingInput::Complete { amount, reason } => CalcWithholdingInput::Complete {
                    amount: *amount,
                    reason: reason.clone(),
                    source_refs: vec![review_ref("withholding")],
                },
            },
            benefits_reviewed: employee.benefits_reviewed,
            review_source_refs: CalcReviewSourceRefs {
                base_compensation: vec![review_ref("base_compensation")],
                employee_classification: vec![review_ref("employee_classification")],
                holiday_calendar: vec![review_ref("holiday_calendar")],
                employee_rest_day: vec![review_ref("employee_rest_day")],
                contribution_exemption: vec![review_ref("contribution_exemption")],
                contribution_base: vec![review_ref("contribution_base")],
                transport_assistance: vec![review_ref("transport_assistance")],
                benefits: vec![review_ref("benefits")],
            },
        },
        manual_concepts: employee
            .manual_concepts
            .iter()
            .map(|c| CalcManualConceptInput {
                category: c.category.clone(),
                code: c.code.clone(),
                label: c.label.clone(),
                amount: c.amount,
                reason: c.reason.clone(),
                source_refs: vec![review_ref(&format!("manual:{}:{}", c.category, c.code))],
            })
            .collect(),
    };

    let mut calculation = calculate_colombia_pre_payroll(&calc_input, Some(policy));
    let mut additional_blockers: BTreeSet<String> = attendance.blockers.iter().cloned().collect();

    if run.kind == "regular"
        && contract_evidence.pay_basis == "hourly"
        && let Some(secs) = employee.ordinary_worked_seconds
        && secs != attendance.worked_seconds
    {
        additional_blockers.insert("attendance_seconds_mismatch".to_string());
    }

    if run.kind == "adjustment" {
        let automatic_base_is_zero = employee.contribution_base_amount == Some(0.0)
            && employee.transport_assistance == "does_not_apply"
            && if contract_evidence.pay_basis == "monthly" {
                employee.payroll_days == Some(0)
            } else {
                employee.ordinary_worked_seconds == Some(0)
            };
        if !automatic_base_is_zero {
            additional_blockers.insert("adjustment_requires_zero_automatic_base".to_string());
        }
        if employee.manual_concepts.is_empty()
            || employee.manual_concepts.iter().all(|c| c.amount == 0.0)
        {
            additional_blockers.insert("adjustment_manual_concept_required".to_string());
        }
        if calculation.status == "complete" {
            calculation.concepts.retain(|c| c.amount != 0.0);
        }
    }

    let final_calculation = if additional_blockers.is_empty() {
        calculation
    } else {
        let mut all_blockers = additional_blockers;
        if calculation.status == "blocked" {
            all_blockers.extend(calculation.blockers);
        }
        blocked_result(Some(policy.policy_version.clone()), all_blockers)
    };

    let mut all_sources = authority_sources;
    all_sources.extend(attendance.sources);
    all_sources.extend(policy_sources);

    let source_snapshot = json!({
        "payrollProfile": profile_evidence,
        "employmentContractId": contract_id,
        "employmentContractVersion": contract_evidence.version,
        "attendanceIds": attendance.attendance_ids,
        "attendanceCorrectionVersions": attendance.correction_versions,
        "reconciliationIds": attendance.reconciliation_ids,
        "policyIds": policy_ids,
        "settlementReview": settlement_review_snapshot(operation_id, input.policy_acknowledged, employee),
        "adjustmentSource": adjustment_source,
        "sourceCutoff": source_cutoff,
    });

    Ok(PreparedEmployee {
        user_id: employee.user_id.clone(),
        profile_id,
        contract_id,
        source_snapshot,
        sources: all_sources,
        calculation: final_calculation,
    })
}

fn aggregate_field<F: Fn(&ColombiaPrePayrollResult) -> f64>(
    prepared: &[PreparedEmployee],
    getter: F,
) -> Option<f64> {
    let mut total = 0.0_f64;
    for emp in prepared {
        let next = try_round_money_to_safe_cents(total + getter(&emp.calculation))?;
        if next > MAX_PAYROLL_MONEY {
            return None;
        }
        total = next;
    }
    Some(total)
}

#[allow(clippy::too_many_arguments)]
pub fn create_payroll_run_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    period_id: &str,
    kind: &str,
    original_run_id: Option<&str>,
    reason: &str,
) -> Result<PayrollRunCommandResult, PayrollError> {
    with_payroll_tx(conn, tenant_id, actor_id, actor_role, |tx, clock| {
        let _ = require_open_co_period_in_tx(tx, tenant_id, period_id)?;
        if kind == "regular" {
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM payroll_runs
                     WHERE tenant_id = ?1 AND period_id = ?2 AND kind = 'regular'
                     LIMIT 1",
                    params![tenant_id, period_id],
                    |r| r.get(0),
                )
                .optional()?;
            if existing.is_some() {
                return Err(PayrollError::domain(PayrollReason::RegularRunExists));
            }
        }
        if kind == "adjustment" {
            let Some(orig_id) = original_run_id else {
                return Err(PayrollError::domain(PayrollReason::Adjustment));
            };
            let existing: Option<String> = tx
                .query_row(
                    "SELECT id FROM payroll_runs
                     WHERE tenant_id = ?1 AND id = ?2 AND status = 'approved'
                     LIMIT 1",
                    params![tenant_id, orig_id],
                    |r| r.get(0),
                )
                .optional()?;
            if existing.is_none() {
                return Err(PayrollError::domain(PayrollReason::Adjustment));
            }
        }

        let id = nanoid_21();
        tx.execute(
            "INSERT INTO payroll_runs (
                id, tenant_id, period_id, kind, original_run_id, status,
                current_revision, reviewed_revision, approved_revision, version,
                created_by_user_id, reviewed_by_user_id, approved_by_user_id,
                reviewed_at, approved_at, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, 'draft',
                0, NULL, NULL, 1,
                ?6, NULL, NULL,
                NULL, NULL, ?7, ?7
             )",
            params![
                id,
                tenant_id,
                period_id,
                kind,
                original_run_id,
                actor_id,
                clock.now_iso,
            ],
        )?;
        let row = tx.query_row(SELECT_RUN_BY_ID_SQL, params![tenant_id, id], map_run_row)?;
        record_run_event_in_tx(tx, tenant_id, actor_id, meta, &row, "created", reason)?;
        audit_run_in_tx(
            tx, anchor_key, tenant_id, actor_id, meta, &row, None, "created",
        )?;
        finish_run_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn recalculate_payroll_run_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    input: &RecalculateRunInput,
) -> Result<PayrollRunCommandResult, PayrollError> {
    with_payroll_tx(conn, tenant_id, actor_id, actor_role, |tx, clock| {
        let before =
            require_run_version_in_tx(tx, tenant_id, &input.run_id, input.expected_version)?;
        if before.status != "draft" {
            return Err(PayrollError::domain(PayrollReason::State));
        }
        let period = require_open_co_period_in_tx(tx, tenant_id, &before.period_id)?;
        let policy = if before.kind == "adjustment" {
            require_adjustment_original_policy_in_tx(tx, tenant_id, &before)?
        } else {
            require_period_policy_in_tx(tx, tenant_id, &period.from_date, &period.until_date)?
        };

        let regular_authority = if before.kind == "regular" {
            Some(prepare_regular_payroll_run_authority(
                tx,
                tenant_id,
                &before,
                &period.from_date,
                &period.until_date,
                &period.currency_code,
                &clock.timezone,
            )?)
        } else {
            None
        };
        let authority = match regular_authority.as_ref() {
            Some(r) => r.preparation.clone(),
            None => get_adjustment_payroll_run_preparation(tx, tenant_id, &before)?,
        };
        if !authority.ready {
            return Err(PayrollError::domain(PayrollReason::Blocked));
        }
        if input.authority_token != authority.authority_token {
            return Err(PayrollError::domain(PayrollReason::AuthorityChanged));
        }
        if before.kind == "regular" {
            let mut expected_users: Vec<&str> = authority
                .employees
                .iter()
                .map(|e| e.user_id.as_str())
                .collect();
            expected_users.sort();
            let mut submitted_users: Vec<&str> =
                input.employees.iter().map(|e| e.user_id.as_str()).collect();
            submitted_users.sort();
            if expected_users != submitted_users {
                return Err(PayrollError::domain(PayrollReason::EmployeeSet));
            }
        }

        let mut prepared: Vec<PreparedEmployee> = Vec::with_capacity(input.employees.len());
        for emp in &input.employees {
            let reg_auth = regular_authority
                .as_ref()
                .and_then(|r| r.employees_by_user.get(&emp.user_id));
            prepared.push(prepare_employee_in_tx(
                tx,
                tenant_id,
                meta.operation_id,
                &before,
                &period,
                &policy,
                input,
                emp,
                &clock.now_iso,
                reg_auth,
            )?);
        }

        // Run-wide blocking: if any employee is blocked, mark all others blocked too.
        if prepared.iter().any(|e| e.calculation.status == "blocked") {
            for emp in &mut prepared {
                if emp.calculation.status != "blocked" {
                    emp.calculation = blocked_result(
                        Some(policy.policy_version.clone()),
                        ["run_contains_blocked_employee".to_string()],
                    );
                }
            }
        }

        let (gross_amount, deduction_amount, net_amount, employer_contribution_amount) = match (
            aggregate_field(&prepared, |c| c.gross_amount),
            aggregate_field(&prepared, |c| c.deduction_amount),
            aggregate_field(&prepared, |c| c.net_amount),
            aggregate_field(&prepared, |c| c.employer_contribution_amount),
        ) {
            (Some(g), Some(d), Some(n), Some(ec)) => (g, d, n, ec),
            _ => {
                for emp in &mut prepared {
                    emp.calculation = blocked_result(
                        Some(policy.policy_version.clone()),
                        ["money_range_exceeded".to_string()],
                    );
                }
                (0.0, 0.0, 0.0, 0.0)
            }
        };

        let revision_number = before.current_revision + 1;
        let revision_status = if prepared.iter().all(|e| e.calculation.status == "complete") {
            "complete"
        } else {
            "blocked"
        };
        let revision_blockers: Vec<String> = prepared
            .iter()
            .filter(|e| e.calculation.status == "blocked")
            .flat_map(|e| e.calculation.blockers.iter().cloned())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();

        let revision_id = nanoid_21();
        let policy_snapshot_str =
            serde_json::to_string(&policy).expect("policy snapshot serializes");
        let rev_blockers_str =
            serde_json::to_string(&revision_blockers).expect("blockers serialize");

        tx.execute(
            "INSERT INTO payroll_run_revisions (
                id, tenant_id, run_id, revision, status, policy_version,
                policy_snapshot_json, source_cutoff, currency_code,
                gross_amount, deduction_amount, net_amount, employer_contribution_amount,
                blockers_json, generated_by_user_id, created_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6,
                ?7, ?8, ?9,
                ?10, ?11, ?12, ?13,
                ?14, ?15, ?16
             )",
            params![
                revision_id,
                tenant_id,
                before.id,
                revision_number,
                revision_status,
                policy.policy_version,
                policy_snapshot_str,
                clock.now_iso,
                period.currency_code,
                gross_amount,
                deduction_amount,
                net_amount,
                employer_contribution_amount,
                rev_blockers_str,
                actor_id,
                clock.now_iso,
            ],
        )?;

        for emp in &prepared {
            let emp_res_id = nanoid_21();
            let emp_blockers: &[String] = if emp.calculation.status == "blocked" {
                &emp.calculation.blockers
            } else {
                &[]
            };
            let source_snap_str =
                serde_json::to_string(&emp.source_snapshot).expect("source snapshot serializes");
            let emp_blockers_str =
                serde_json::to_string(emp_blockers).expect("employee blockers serialize");

            tx.execute(
                "INSERT INTO payroll_employee_results (
                    id, tenant_id, revision_id, user_id, payroll_profile_id,
                    employment_contract_id, source_snapshot_json, status, currency_code,
                    gross_amount, deduction_amount, net_amount, employer_contribution_amount,
                    blockers_json, created_at
                 ) VALUES (
                    ?1, ?2, ?3, ?4, ?5,
                    ?6, ?7, ?8, ?9,
                    ?10, ?11, ?12, ?13,
                    ?14, ?15
                 )",
                params![
                    emp_res_id,
                    tenant_id,
                    revision_id,
                    emp.user_id,
                    emp.profile_id,
                    emp.contract_id,
                    source_snap_str,
                    emp.calculation.status,
                    period.currency_code,
                    emp.calculation.gross_amount,
                    emp.calculation.deduction_amount,
                    emp.calculation.net_amount,
                    emp.calculation.employer_contribution_amount,
                    emp_blockers_str,
                    clock.now_iso,
                ],
            )?;

            for src in &emp.sources {
                let src_snap_str =
                    serde_json::to_string(&src.source_snapshot).expect("src snapshot serializes");
                tx.execute(
                    "INSERT INTO payroll_result_sources (
                        id, tenant_id, employee_result_id, kind, source_id,
                        source_version, source_digest, source_snapshot_json, created_at
                     ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        nanoid_21(),
                        tenant_id,
                        emp_res_id,
                        src.kind,
                        src.source_id,
                        src.source_version,
                        src.source_digest,
                        src_snap_str,
                        clock.now_iso,
                    ],
                )?;
            }

            if revision_status == "complete" && emp.calculation.status == "complete" {
                for concept in &emp.calculation.concepts {
                    let refs_str =
                        serde_json::to_string(&concept.source_refs).expect("refs serialize");
                    tx.execute(
                        "INSERT INTO payroll_concept_lines (
                            id, tenant_id, employee_result_id, category, code, label,
                            origin, unit, quantity, rate, base_amount, amount,
                            source_refs_json, manual_reason, created_by_user_id, created_at
                         ) VALUES (
                            ?1, ?2, ?3, ?4, ?5, ?6,
                            ?7, ?8, ?9, ?10, ?11, ?12,
                            ?13, ?14, ?15, ?16
                         )",
                        params![
                            nanoid_21(),
                            tenant_id,
                            emp_res_id,
                            concept.category,
                            concept.code,
                            concept.label,
                            concept.origin,
                            concept.unit,
                            concept.quantity,
                            concept.rate,
                            concept.base_amount,
                            concept.amount,
                            refs_str,
                            concept.manual_reason,
                            actor_id,
                            clock.now_iso,
                        ],
                    )?;
                }
            }
        }

        let updated = tx.execute(
            "UPDATE payroll_runs
             SET current_revision = ?1, version = ?2, updated_at = ?3
             WHERE tenant_id = ?4 AND id = ?5 AND status = 'draft'
               AND version = ?6 AND current_revision = ?7",
            params![
                revision_number,
                before.version + 1,
                clock.now_iso,
                tenant_id,
                before.id,
                before.version,
                before.current_revision,
            ],
        )?;
        if updated != 1 {
            return Err(PayrollError::domain(PayrollReason::Version));
        }

        let row = tx.query_row(
            SELECT_RUN_BY_ID_SQL,
            params![tenant_id, before.id],
            map_run_row,
        )?;
        record_run_event_in_tx(
            tx,
            tenant_id,
            actor_id,
            meta,
            &row,
            "recalculated",
            &input.reason,
        )?;
        audit_run_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &row,
            Some(&before),
            "recalculated",
        )?;
        finish_run_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
fn advance_payroll_run_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    run_id: &str,
    expected_version: i64,
    expected_revision: i64,
    reason: &str,
    transition: &str,
) -> Result<PayrollRunCommandResult, PayrollError> {
    with_payroll_tx(conn, tenant_id, actor_id, actor_role, |tx, clock| {
        let before = require_run_version_in_tx(tx, tenant_id, run_id, expected_version)?;
        let period = require_open_co_period_in_tx(tx, tenant_id, &before.period_id)?;
        if before.current_revision != expected_revision
            || (transition == "reviewed" && before.status != "draft")
            || (transition == "approved"
                && (before.status != "reviewed"
                    || before.reviewed_revision != Some(expected_revision)))
        {
            return Err(PayrollError::domain(PayrollReason::State));
        }

        let rev_row: Option<(String, String, Value)> = tx
            .query_row(
                "SELECT id, status, policy_snapshot_json
                 FROM payroll_run_revisions
                 WHERE tenant_id = ?1 AND run_id = ?2 AND revision = ?3
                 LIMIT 1",
                params![tenant_id, before.id, expected_revision],
                |r| {
                    let raw: String = r.get(2)?;
                    Ok((r.get(0)?, r.get(1)?, parse_json_col(&raw, 2)?))
                },
            )
            .optional()?;
        let Some((rev_id, rev_status, rev_policy_snapshot)) = rev_row else {
            return Err(PayrollError::domain(PayrollReason::Blocked));
        };
        if rev_status != "complete" {
            return Err(PayrollError::domain(PayrollReason::Blocked));
        }

        if before.kind == "regular" && transition == "reviewed" {
            let current_policy =
                require_period_policy_in_tx(tx, tenant_id, &period.from_date, &period.until_date)?;
            let current_val = serde_json::to_value(&current_policy).expect("policy serializes");
            if hash_canonical_input(&rev_policy_snapshot) != hash_canonical_input(&current_val) {
                return Err(PayrollError::domain(PayrollReason::AuthorityChanged));
            }
        }

        let incomplete: Option<String> = tx
            .query_row(
                "SELECT id FROM payroll_employee_results
                 WHERE tenant_id = ?1 AND revision_id = ?2 AND status = 'blocked'
                 LIMIT 1",
                params![tenant_id, rev_id],
                |r| r.get(0),
            )
            .optional()?;
        let any_employee: Option<String> = tx
            .query_row(
                "SELECT id FROM payroll_employee_results
                 WHERE tenant_id = ?1 AND revision_id = ?2
                 LIMIT 1",
                params![tenant_id, rev_id],
                |r| r.get(0),
            )
            .optional()?;
        if incomplete.is_some() || any_employee.is_none() {
            return Err(PayrollError::domain(PayrollReason::Blocked));
        }

        let updated = if transition == "reviewed" {
            tx.execute(
                "UPDATE payroll_runs
                 SET status = 'reviewed', reviewed_revision = ?1, reviewed_by_user_id = ?2,
                     reviewed_at = ?3, version = ?4, updated_at = ?3
                 WHERE tenant_id = ?5 AND id = ?6 AND status = ?7
                   AND version = ?8 AND current_revision = ?9",
                params![
                    expected_revision,
                    actor_id,
                    clock.now_iso,
                    before.version + 1,
                    tenant_id,
                    before.id,
                    before.status,
                    before.version,
                    expected_revision,
                ],
            )?
        } else {
            tx.execute(
                "UPDATE payroll_runs
                 SET status = 'approved', approved_revision = ?1, approved_by_user_id = ?2,
                     approved_at = ?3, version = ?4, updated_at = ?3
                 WHERE tenant_id = ?5 AND id = ?6 AND status = ?7
                   AND version = ?8 AND current_revision = ?9",
                params![
                    expected_revision,
                    actor_id,
                    clock.now_iso,
                    before.version + 1,
                    tenant_id,
                    before.id,
                    before.status,
                    before.version,
                    expected_revision,
                ],
            )?
        };
        if updated != 1 {
            return Err(PayrollError::domain(PayrollReason::Version));
        }

        let row = tx.query_row(
            SELECT_RUN_BY_ID_SQL,
            params![tenant_id, before.id],
            map_run_row,
        )?;
        record_run_event_in_tx(tx, tenant_id, actor_id, meta, &row, transition, reason)?;
        audit_run_in_tx(
            tx,
            anchor_key,
            tenant_id,
            actor_id,
            meta,
            &row,
            Some(&before),
            transition,
        )?;
        finish_run_in_tx(tx, meta, &row)
    })
}

#[allow(clippy::too_many_arguments)]
pub fn review_payroll_run_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    run_id: &str,
    expected_version: i64,
    expected_revision: i64,
    reason: &str,
) -> Result<PayrollRunCommandResult, PayrollError> {
    advance_payroll_run_tx(
        conn,
        anchor_key,
        tenant_id,
        actor_id,
        actor_role,
        meta,
        run_id,
        expected_version,
        expected_revision,
        reason,
        "reviewed",
    )
}

#[allow(clippy::too_many_arguments)]
pub fn approve_payroll_run_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    actor_role: &str,
    meta: &EmployeeShiftCommandMeta<'_>,
    run_id: &str,
    expected_version: i64,
    expected_revision: i64,
    reason: &str,
) -> Result<PayrollRunCommandResult, PayrollError> {
    advance_payroll_run_tx(
        conn,
        anchor_key,
        tenant_id,
        actor_id,
        actor_role,
        meta,
        run_id,
        expected_version,
        expected_revision,
        reason,
        "approved",
    )
}
