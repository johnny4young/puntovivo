//! Effective-dated Colombia pre-payroll policy registry and fail-closed calculator,
//! matching:
//! - `packages/server/src/services/payroll/policy.ts`
//! - `packages/server/src/services/payroll/calculator.ts`

use std::collections::{BTreeMap, BTreeSet};

use chrono::NaiveDate;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::labor_policy::{add_calendar_days_strict, parse_workforce_date};
use crate::money::round_money;

pub const MAX_PAYROLL_MONEY: f64 = 1_000_000_000_000.0;
const MAX_SAFE_INTEGER_F64: f64 = 9_007_199_254_740_991.0;

pub const PROVISIONAL_ANNUAL_DECREE_LIMITATION: &str = "annual_decree_values_provisional";

pub const COLOMBIA_PAYROLL_LIMITATION_CODES: &[&str] = &[
    "holiday_calendar_required",
    "employee_rest_day_required",
    "employee_classification_required",
    "contribution_exemption_review_required",
    "withholding_profile_required",
    "benefits_policy_required",
    "electronic_provider_not_validated",
    "minimum_wage_judicial_review_pending",
];

const OFFICIAL_SOURCES: &[&str] = &[
    "https://www.suin-juriscol.gov.co/viewDocument.asp?id=30056106",
    "https://www.suin-juriscol.gov.co/clp/contenidos.dll/Decretos/30055941",
    "https://www.funcionpublica.gov.co/eva/gestornormativo/norma.php?i=260676",
    "https://www.dian.gov.co/impuestos/Paginas/Sistema-de-Factura-Electronica/Documento-Soporte-de-Pago-de-Nomina-Electronica.aspx",
    "https://www.ugpp.gov.co/wp-content/uploads/2026/02/ABC-Trabajadores-dependientes-que-devengan-salario-integral.pdf",
    "https://www.ugpp.gov.co/sites/default/files/Parafiscales/Cartilla-anexo-detallado-empleadores-V4.pdf",
    "https://normograma.dian.gov.co/dian/compilacion/docs/oficio_dian_14753_2025.htm",
    "https://www.ugpp.gov.co/sites/default/files/Normas/Decreto-1072-de-2015-Sector-Trabajo-Gestor-Normativo.pdf",
];

pub const AUTOMATIC_CONCEPT_IDENTITIES: &[&str] = &[
    "earning:base_salary",
    "earning:transport_assistance",
    "deduction:employee_health",
    "deduction:employee_pension",
    "deduction:solidarity_pension",
    "deduction:withholding_tax",
    "employer_contribution:employer_pension",
    "employer_contribution:arl",
    "employer_contribution:compensation_fund",
    "employer_contribution:employer_health",
    "employer_contribution:sena",
    "employer_contribution:icbf",
];

pub fn is_automatic_concept_identity(category: &str, code: &str) -> bool {
    let key = format!("{category}:{code}");
    AUTOMATIC_CONCEPT_IDENTITIES.contains(&key.as_str())
}

/// Serde helpers that serialize whole `f64` values without `.0`, matching JavaScript `JSON.stringify`.
pub mod js_num {
    use super::*;

    pub fn serialize<S: Serializer>(value: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        let v = if *value == 0.0 { 0.0 } else { *value };
        if v.is_finite() && v.fract() == 0.0 && v >= (i64::MIN as f64) && v <= (i64::MAX as f64) {
            serializer.serialize_i64(v as i64)
        } else {
            serializer.serialize_f64(v)
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        f64::deserialize(deserializer)
    }
}

pub mod js_opt_num {
    use super::*;

    pub fn serialize<S: Serializer>(value: &Option<f64>, serializer: S) -> Result<S::Ok, S::Error> {
        match value {
            None => serializer.serialize_none(),
            Some(v) => js_num::serialize(v, serializer),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<f64>, D::Error> {
        Option::<f64>::deserialize(deserializer)
    }
}

/// Mirrors `tryRoundMoneyToSafeCents` in `packages/server/src/lib/money.ts`.
pub fn try_round_money_to_safe_cents(value: f64) -> Option<f64> {
    if !value.is_finite() {
        return None;
    }
    let rounded = round_money(value);
    if !rounded.is_finite() {
        return None;
    }
    let cents = (rounded * 100.0).round();
    if cents.is_finite() && cents.abs() <= MAX_SAFE_INTEGER_F64 {
        Some(rounded)
    } else {
        None
    }
}

fn safe_money(value: f64) -> Option<f64> {
    let amount = try_round_money_to_safe_cents(value)?;
    if (0.0..=MAX_PAYROLL_MONEY).contains(&amount) {
        Some(amount)
    } else {
        None
    }
}

fn add_money(left: f64, right: f64) -> Option<f64> {
    safe_money(left + right)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PayrollAnnualParameterOverride {
    pub year: i64,
    pub minimum_monthly_wage: i64,
    pub transport_assistance: i64,
    pub note: String,
    pub updated_at: String,
    pub updated_by_user_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PayrollPolicySegmentSnapshot {
    pub from_date: String,
    pub until_date: String,
    pub days: i64,
    pub policy_version: String,
    pub weekly_regular_seconds: i64,
    #[serde(with = "js_num")]
    pub rest_day_premium_rate: f64,
    #[serde(with = "js_opt_num")]
    pub minimum_monthly_wage: Option<f64>,
    #[serde(with = "js_opt_num")]
    pub transport_assistance: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SolidarityPensionBracket {
    #[serde(with = "js_num")]
    pub from_minimum_wage_multiples: f64,
    pub from_inclusive: bool,
    #[serde(with = "js_opt_num")]
    pub up_to_minimum_wage_multiples: Option<f64>,
    #[serde(with = "js_num")]
    pub rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ArlRiskRates {
    #[serde(rename = "1", with = "js_num")]
    pub class_1: f64,
    #[serde(rename = "2", with = "js_num")]
    pub class_2: f64,
    #[serde(rename = "3", with = "js_num")]
    pub class_3: f64,
    #[serde(rename = "4", with = "js_num")]
    pub class_4: f64,
    #[serde(rename = "5", with = "js_num")]
    pub class_5: f64,
}

impl ArlRiskRates {
    pub fn rate_for_class(&self, class: i64) -> Option<f64> {
        match class {
            1 => Some(self.class_1),
            2 => Some(self.class_2),
            3 => Some(self.class_3),
            4 => Some(self.class_4),
            5 => Some(self.class_5),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ColombiaPayrollPolicy {
    pub policy_version: String,
    pub country_code: String,
    pub effective_from: String,
    pub effective_until: Option<String>,
    pub legal_status: String,
    pub source_urls: Vec<String>,
    pub reviewed_at: String,
    #[serde(with = "js_opt_num")]
    pub minimum_monthly_wage: Option<f64>,
    #[serde(with = "js_opt_num")]
    pub transport_assistance: Option<f64>,
    pub weekly_regular_seconds: i64,
    pub day_start_minute: i64,
    pub night_start_minute: i64,
    #[serde(with = "js_num")]
    pub ordinary_night_premium_rate: f64,
    #[serde(with = "js_num")]
    pub day_overtime_premium_rate: f64,
    #[serde(with = "js_num")]
    pub night_overtime_premium_rate: f64,
    #[serde(with = "js_num")]
    pub rest_day_premium_rate: f64,
    #[serde(with = "js_num")]
    pub employee_health_rate: f64,
    #[serde(with = "js_num")]
    pub employer_health_rate: f64,
    #[serde(with = "js_num")]
    pub employee_pension_rate: f64,
    #[serde(with = "js_num")]
    pub employer_pension_rate: f64,
    #[serde(with = "js_num")]
    pub compensation_fund_rate: f64,
    #[serde(with = "js_num")]
    pub sena_rate: f64,
    #[serde(with = "js_num")]
    pub icbf_rate: f64,
    #[serde(with = "js_num")]
    pub integral_salary_ibc_rate: f64,
    #[serde(with = "js_num")]
    pub integral_salary_minimum_wage_multiples: f64,
    #[serde(with = "js_num")]
    pub maximum_ibc_minimum_wage_multiples: f64,
    #[serde(with = "js_num")]
    pub transport_assistance_maximum_wage_multiples: f64,
    pub arl_risk_rates: ArlRiskRates,
    pub solidarity_pension_brackets: Vec<SolidarityPensionBracket>,
    pub limitations: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annual_override_applied: Option<Option<PayrollAnnualParameterOverride>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_segments: Option<Vec<PayrollPolicySegmentSnapshot>>,
}

fn base_2026_policy(
    policy_version: &str,
    effective_from: &str,
    effective_until: &str,
    legal_status: &str,
    weekly_regular_seconds: i64,
    rest_day_premium_rate: f64,
    provisional: bool,
) -> ColombiaPayrollPolicy {
    let mut limitations: Vec<String> = COLOMBIA_PAYROLL_LIMITATION_CODES
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    if provisional {
        limitations.push(PROVISIONAL_ANNUAL_DECREE_LIMITATION.to_string());
    }
    ColombiaPayrollPolicy {
        policy_version: policy_version.to_string(),
        country_code: "CO".to_string(),
        effective_from: effective_from.to_string(),
        effective_until: Some(effective_until.to_string()),
        legal_status: legal_status.to_string(),
        source_urls: OFFICIAL_SOURCES.iter().map(|s| (*s).to_string()).collect(),
        reviewed_at: "2026-09-04T00:00:00.000Z".to_string(),
        minimum_monthly_wage: Some(1_750_905.0),
        transport_assistance: Some(249_095.0),
        weekly_regular_seconds,
        day_start_minute: 6 * 60,
        night_start_minute: 19 * 60,
        ordinary_night_premium_rate: 0.35,
        day_overtime_premium_rate: 0.25,
        night_overtime_premium_rate: 0.75,
        rest_day_premium_rate,
        employee_health_rate: 0.04,
        employer_health_rate: 0.085,
        employee_pension_rate: 0.04,
        employer_pension_rate: 0.12,
        compensation_fund_rate: 0.04,
        sena_rate: 0.02,
        icbf_rate: 0.03,
        integral_salary_ibc_rate: 0.7,
        integral_salary_minimum_wage_multiples: 13.0,
        maximum_ibc_minimum_wage_multiples: 25.0,
        transport_assistance_maximum_wage_multiples: 2.0,
        arl_risk_rates: ArlRiskRates {
            class_1: 0.00522,
            class_2: 0.01044,
            class_3: 0.02436,
            class_4: 0.0435,
            class_5: 0.0696,
        },
        solidarity_pension_brackets: vec![
            SolidarityPensionBracket {
                from_minimum_wage_multiples: 4.0,
                from_inclusive: true,
                up_to_minimum_wage_multiples: Some(16.0),
                rate: 0.01,
            },
            SolidarityPensionBracket {
                from_minimum_wage_multiples: 16.0,
                from_inclusive: false,
                up_to_minimum_wage_multiples: Some(17.0),
                rate: 0.012,
            },
            SolidarityPensionBracket {
                from_minimum_wage_multiples: 17.0,
                from_inclusive: false,
                up_to_minimum_wage_multiples: Some(18.0),
                rate: 0.014,
            },
            SolidarityPensionBracket {
                from_minimum_wage_multiples: 18.0,
                from_inclusive: false,
                up_to_minimum_wage_multiples: Some(19.0),
                rate: 0.016,
            },
            SolidarityPensionBracket {
                from_minimum_wage_multiples: 19.0,
                from_inclusive: false,
                up_to_minimum_wage_multiples: Some(20.0),
                rate: 0.018,
            },
            SolidarityPensionBracket {
                from_minimum_wage_multiples: 20.0,
                from_inclusive: false,
                up_to_minimum_wage_multiples: None,
                rate: 0.02,
            },
        ],
        limitations,
        annual_override_applied: None,
        policy_segments: None,
    }
}

pub fn list_colombia_payroll_policies() -> Vec<ColombiaPayrollPolicy> {
    vec![
        base_2026_policy(
            "co-prepayroll-2026-h1-transitional-v2",
            "2026-01-01",
            "2026-07-01",
            "transitional_pending_judicial_review",
            44 * 60 * 60,
            0.8,
            false,
        ),
        base_2026_policy(
            "co-prepayroll-2026-rest90-transitional-v2",
            "2026-07-01",
            "2026-07-15",
            "transitional_pending_judicial_review",
            44 * 60 * 60,
            0.9,
            false,
        ),
        base_2026_policy(
            "co-prepayroll-2026-42h-transitional-v2",
            "2026-07-15",
            "2027-01-01",
            "transitional_pending_judicial_review",
            42 * 60 * 60,
            0.9,
            false,
        ),
        base_2026_policy(
            "co-prepayroll-2027-h1-provisional-v1",
            "2027-01-01",
            "2027-07-01",
            "provisional_pending_annual_decree",
            42 * 60 * 60,
            0.9,
            true,
        ),
        base_2026_policy(
            "co-prepayroll-2027-h2-provisional-v1",
            "2027-07-01",
            "2028-01-01",
            "provisional_pending_annual_decree",
            42 * 60 * 60,
            1.0,
            true,
        ),
    ]
}

pub fn is_provisional_override_allowed_year(year: i64) -> bool {
    list_colombia_payroll_policies().iter().any(|p| {
        p.legal_status == "provisional_pending_annual_decree"
            && p.effective_from
                .get(0..4)
                .and_then(|s| s.parse::<i64>().ok())
                == Some(year)
    })
}

fn apply_annual_override(
    mut policy: ColombiaPayrollPolicy,
    local_date: &str,
    overrides: Option<&BTreeMap<String, PayrollAnnualParameterOverride>>,
) -> ColombiaPayrollPolicy {
    if policy.legal_status != "provisional_pending_annual_decree" {
        return policy;
    }
    let year_key = &local_date[0..4];
    let Some(override_entry) = overrides.and_then(|map| map.get(year_key)) else {
        return policy;
    };
    policy.policy_version = format!("{}-confirmed", policy.policy_version);
    policy.legal_status = "admin_confirmed_annual_decree".to_string();
    policy.minimum_monthly_wage = Some(override_entry.minimum_monthly_wage as f64);
    policy.transport_assistance = Some(override_entry.transport_assistance as f64);
    policy
        .limitations
        .retain(|code| code != PROVISIONAL_ANNUAL_DECREE_LIMITATION);
    policy.annual_override_applied = Some(Some(override_entry.clone()));
    policy
}

pub fn resolve_colombia_payroll_policy(
    local_date: &str,
    overrides: Option<&BTreeMap<String, PayrollAnnualParameterOverride>>,
) -> Option<ColombiaPayrollPolicy> {
    parse_workforce_date(local_date)?;
    let mut candidates: Vec<ColombiaPayrollPolicy> = list_colombia_payroll_policies()
        .into_iter()
        .filter(|profile| {
            profile.effective_from.as_str() <= local_date
                && profile
                    .effective_until
                    .as_deref()
                    .is_none_or(|until| local_date < until)
        })
        .collect();
    candidates.sort_by(|a, b| b.effective_from.cmp(&a.effective_from));
    let resolved = candidates.into_iter().next()?;
    Some(apply_annual_override(resolved, local_date, overrides))
}

#[derive(Debug, Clone)]
pub struct ColombiaPayrollPolicySegment {
    pub from_date: String,
    pub until_date: String,
    pub days: i64,
    pub policy: ColombiaPayrollPolicy,
}

#[derive(Debug, Clone)]
pub enum ColombiaPayrollPolicyWindowResult {
    Ok {
        segments: Vec<ColombiaPayrollPolicySegment>,
        primary_policy: Box<ColombiaPayrollPolicy>,
    },
    Missing {
        missing_date: String,
    },
}

pub fn resolve_colombia_payroll_policy_segments(
    from_date: &str,
    until_date: &str,
    overrides: Option<&BTreeMap<String, PayrollAnnualParameterOverride>>,
) -> ColombiaPayrollPolicyWindowResult {
    if parse_workforce_date(from_date).is_none() || parse_workforce_date(until_date).is_none() {
        return ColombiaPayrollPolicyWindowResult::Missing {
            missing_date: from_date.to_string(),
        };
    }
    if from_date >= until_date {
        return ColombiaPayrollPolicyWindowResult::Missing {
            missing_date: from_date.to_string(),
        };
    }

    let mut segments: Vec<ColombiaPayrollPolicySegment> = Vec::new();
    let mut cursor = from_date.to_string();
    while cursor.as_str() < until_date {
        let Some(policy) = resolve_colombia_payroll_policy(&cursor, overrides) else {
            return ColombiaPayrollPolicyWindowResult::Missing {
                missing_date: cursor,
            };
        };
        let Some(next_day) = add_calendar_days_strict(&cursor, 1) else {
            return ColombiaPayrollPolicyWindowResult::Missing {
                missing_date: cursor,
            };
        };
        if let Some(current) = segments.last_mut()
            && current.policy.policy_version == policy.policy_version
        {
            current.until_date = next_day.clone();
            current.days += 1;
        } else {
            segments.push(ColombiaPayrollPolicySegment {
                from_date: cursor,
                until_date: next_day.clone(),
                days: 1,
                policy,
            });
        }
        cursor = next_day;
    }

    let first = &segments[0];
    let first_year = &first.from_date[0..4];
    for segment in segments.iter().skip(1) {
        if &segment.from_date[0..4] != first_year
            || segment.policy.minimum_monthly_wage != first.policy.minimum_monthly_wage
            || segment.policy.transport_assistance != first.policy.transport_assistance
        {
            return ColombiaPayrollPolicyWindowResult::Missing {
                missing_date: segment.from_date.clone(),
            };
        }
    }

    let policy_segments: Vec<PayrollPolicySegmentSnapshot> = segments
        .iter()
        .map(|s| PayrollPolicySegmentSnapshot {
            from_date: s.from_date.clone(),
            until_date: s.until_date.clone(),
            days: s.days,
            policy_version: s.policy.policy_version.clone(),
            weekly_regular_seconds: s.policy.weekly_regular_seconds,
            rest_day_premium_rate: s.policy.rest_day_premium_rate,
            minimum_monthly_wage: s.policy.minimum_monthly_wage,
            transport_assistance: s.policy.transport_assistance,
        })
        .collect();

    let mut primary_policy = first.policy.clone();
    if policy_segments.len() > 1 {
        primary_policy.policy_segments = Some(policy_segments);
    }

    ColombiaPayrollPolicyWindowResult::Ok {
        segments,
        primary_policy: Box::new(primary_policy),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PolicyHorizon {
    pub last_effective_until: String,
    pub days_remaining: i64,
}

fn diff_calendar_days(from_iso: &str, until_iso: &str) -> i64 {
    let (Some(from), Some(until)) = (
        NaiveDate::parse_from_str(from_iso, "%Y-%m-%d").ok(),
        NaiveDate::parse_from_str(until_iso, "%Y-%m-%d").ok(),
    ) else {
        return 0;
    };
    until.signed_duration_since(from).num_days()
}

pub fn get_colombia_payroll_policy_horizon(reference_date: &str) -> PolicyHorizon {
    let mut bounded_ends: Vec<String> = list_colombia_payroll_policies()
        .into_iter()
        .filter_map(|p| p.effective_until)
        .collect();
    bounded_ends.sort();
    let Some(last_effective_until) = bounded_ends.pop() else {
        return PolicyHorizon {
            last_effective_until: "9999-12-31".to_string(),
            days_remaining: i64::MAX,
        };
    };
    let days_remaining = diff_calendar_days(reference_date, &last_effective_until);
    PolicyHorizon {
        last_effective_until,
        days_remaining,
    }
}

// ============================================================================
// CALCULATOR (`services/payroll/calculator.ts`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct CalcContractInput {
    pub id: String,
    pub version: i64,
    pub pay_basis: String,
    pub pay_amount: f64,
    pub integral_salary: bool,
    pub arl_risk_class: i64,
}

#[derive(Debug, Clone)]
pub enum CalcWithholdingInput {
    ReviewRequired,
    Complete {
        amount: f64,
        reason: String,
        source_refs: Vec<String>,
    },
}

#[derive(Debug, Clone)]
pub struct CalcReviewSourceRefs {
    pub base_compensation: Vec<String>,
    pub employee_classification: Vec<String>,
    pub holiday_calendar: Vec<String>,
    pub employee_rest_day: Vec<String>,
    pub contribution_exemption: Vec<String>,
    pub contribution_base: Vec<String>,
    pub transport_assistance: Vec<String>,
    pub benefits: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CalcSettlementInput {
    pub payroll_days: Option<i64>,
    pub ordinary_worked_seconds: Option<i64>,
    pub employee_classification: String,
    pub holiday_calendar_reviewed: bool,
    pub employee_rest_day_reviewed: bool,
    pub contribution_exemption: String,
    pub contribution_base_amount: Option<f64>,
    pub transport_assistance: String,
    pub transport_assistance_eligible: bool,
    pub withholding: CalcWithholdingInput,
    pub benefits_reviewed: bool,
    pub review_source_refs: CalcReviewSourceRefs,
}

#[derive(Debug, Clone)]
pub struct CalcManualConceptInput {
    pub category: String,
    pub code: String,
    pub label: String,
    pub amount: f64,
    pub reason: String,
    pub source_refs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ColombiaPrePayrollInput {
    pub policy_date: String,
    pub policy_acknowledged: bool,
    pub currency_code: String,
    pub contract: CalcContractInput,
    pub settlement: CalcSettlementInput,
    pub manual_concepts: Vec<CalcManualConceptInput>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColombiaCalculatedPayrollConcept {
    pub category: String,
    pub code: String,
    pub label: String,
    pub origin: String,
    pub unit: String,
    pub quantity: Option<f64>,
    pub rate: Option<f64>,
    pub base_amount: Option<f64>,
    pub amount: f64,
    pub source_refs: Vec<String>,
    pub manual_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ColombiaPrePayrollResult {
    pub status: String,
    pub policy_version: Option<String>,
    pub blockers: Vec<String>,
    pub concepts: Vec<ColombiaCalculatedPayrollConcept>,
    pub gross_amount: f64,
    pub deduction_amount: f64,
    pub net_amount: f64,
    pub employer_contribution_amount: f64,
}

pub fn blocked_result(
    policy_version: Option<String>,
    blockers: impl IntoIterator<Item = String>,
) -> ColombiaPrePayrollResult {
    let unique: BTreeSet<String> = blockers.into_iter().collect();
    ColombiaPrePayrollResult {
        status: "blocked".to_string(),
        policy_version,
        blockers: unique.into_iter().collect(),
        concepts: Vec::new(),
        gross_amount: 0.0,
        deduction_amount: 0.0,
        net_amount: 0.0,
        employer_contribution_amount: 0.0,
    }
}

fn total_by_category(concepts: &[ColombiaCalculatedPayrollConcept], category: &str) -> Option<f64> {
    let mut total = 0.0_f64;
    for concept in concepts {
        if concept.category != category {
            continue;
        }
        total = add_money(total, concept.amount)?;
    }
    Some(total)
}

fn solidarity_pension_rate(
    ibc_amount: f64,
    minimum_monthly_wage: f64,
    brackets: &[SolidarityPensionBracket],
) -> f64 {
    let multiples = ibc_amount / minimum_monthly_wage;
    for bracket in brackets {
        let above_lower = if bracket.from_inclusive {
            multiples >= bracket.from_minimum_wage_multiples
        } else {
            multiples > bracket.from_minimum_wage_multiples
        };
        let within_upper = bracket
            .up_to_minimum_wage_multiples
            .is_none_or(|cap| multiples <= cap);
        if above_lower && within_upper {
            return bracket.rate;
        }
    }
    0.0
}

#[allow(clippy::too_many_arguments)]
fn automatic_concept(
    category: &str,
    code: &str,
    label: &str,
    amount: f64,
    source_refs: Vec<String>,
    unit: &str,
    quantity: Option<f64>,
    rate: Option<f64>,
    base_amount: Option<f64>,
) -> ColombiaCalculatedPayrollConcept {
    ColombiaCalculatedPayrollConcept {
        category: category.to_string(),
        code: code.to_string(),
        label: label.to_string(),
        origin: if code == "base_salary" {
            "contract".to_string()
        } else {
            "policy".to_string()
        },
        unit: unit.to_string(),
        quantity,
        rate,
        base_amount,
        amount,
        source_refs,
        manual_reason: None,
    }
}

pub fn calculate_colombia_pre_payroll(
    input: &ColombiaPrePayrollInput,
    policy_override: Option<&ColombiaPayrollPolicy>,
) -> ColombiaPrePayrollResult {
    let owned_policy;
    let policy = match policy_override {
        Some(p) => p,
        None => match resolve_colombia_payroll_policy(&input.policy_date, None) {
            Some(p) => {
                owned_policy = p;
                &owned_policy
            }
            None => return blocked_result(None, ["policy_unavailable".to_string()]),
        },
    };

    let mut blockers: Vec<String> = Vec::new();
    let contract = &input.contract;
    let settlement = &input.settlement;

    if policy
        .limitations
        .iter()
        .any(|c| c == PROVISIONAL_ANNUAL_DECREE_LIMITATION)
    {
        blockers.push("annual_parameters_unconfirmed".to_string());
    }
    if !input.policy_acknowledged {
        blockers.push("policy_acknowledgement_required".to_string());
    }
    if input.currency_code != "COP" {
        blockers.push("unsupported_currency".to_string());
    }
    if settlement.employee_classification == "review_required" {
        blockers.push("employee_classification_review_required".to_string());
    }
    if settlement.employee_classification == "unsupported" {
        blockers.push("employee_classification_unsupported".to_string());
    }
    if !settlement.holiday_calendar_reviewed {
        blockers.push("holiday_calendar_review_required".to_string());
    }
    if !settlement.employee_rest_day_reviewed {
        blockers.push("employee_rest_day_review_required".to_string());
    }
    if matches!(settlement.withholding, CalcWithholdingInput::ReviewRequired) {
        blockers.push("withholding_review_required".to_string());
    }
    if !settlement.benefits_reviewed {
        blockers.push("benefits_review_required".to_string());
    }
    if settlement.contribution_exemption == "review_required" {
        blockers.push("contribution_exemption_review_required".to_string());
    }
    if settlement.transport_assistance == "review_required" {
        blockers.push("transport_assistance_review_required".to_string());
    }
    let is_valid_input_money = |v: f64| -> bool {
        v.is_finite() && (0.0..=MAX_PAYROLL_MONEY).contains(&v) && round_money(v) == v
    };
    if !is_valid_input_money(contract.pay_amount) {
        blockers.push("invalid_pay_amount".to_string());
    }
    if settlement
        .contribution_base_amount
        .is_some_and(|v| !is_valid_input_money(v))
    {
        blockers.push("invalid_contribution_base_amount".to_string());
    }
    if matches!(
        settlement.withholding,
        CalcWithholdingInput::Complete { amount, .. } if !is_valid_input_money(amount)
    ) {
        blockers.push("invalid_withholding_amount".to_string());
    }
    if input
        .manual_concepts
        .iter()
        .any(|c| !is_valid_input_money(c.amount))
    {
        blockers.push("invalid_manual_concept_amount".to_string());
    }
    if settlement
        .payroll_days
        .is_some_and(|d| !(0..=30).contains(&d))
    {
        blockers.push("invalid_payroll_days".to_string());
    }
    if settlement
        .ordinary_worked_seconds
        .is_some_and(|s| !(0..=(31 * 86_400)).contains(&s))
    {
        blockers.push("invalid_ordinary_worked_seconds".to_string());
    }
    match contract.pay_basis.as_str() {
        "monthly" => {
            if settlement.payroll_days.is_none() {
                blockers.push("monthly_payable_days_required".to_string());
            }
        }
        "hourly" => {
            if settlement.ordinary_worked_seconds.is_none() {
                blockers.push("hourly_attendance_required".to_string());
            }
        }
        _ => {
            blockers.push("invalid_pay_basis".to_string());
        }
    }
    if settlement.contribution_base_amount.is_none() {
        blockers.push("contribution_base_required".to_string());
    }

    let minimum_wage = policy.minimum_monthly_wage;
    if minimum_wage.is_none() {
        blockers.push("policy_unavailable".to_string());
    }
    if let Some(mw) = minimum_wage
        && contract.integral_salary
        && contract.pay_amount < mw * policy.integral_salary_minimum_wage_multiples
    {
        blockers.push("integral_salary_minimum_not_met".to_string());
    }

    let contribution_base = settlement.contribution_base_amount;
    if let (Some(mw), Some(cb)) = (minimum_wage, contribution_base) {
        if cb > mw * policy.maximum_ibc_minimum_wage_multiples {
            blockers.push("contribution_base_above_cap".to_string());
        }
        if contract.integral_salary && contract.pay_basis == "monthly" {
            let expected_ibc = safe_money(
                (contract.pay_amount * policy.integral_salary_ibc_rate)
                    .min(mw * policy.maximum_ibc_minimum_wage_multiples),
            );
            if expected_ibc.is_none_or(|exp| cb != exp) {
                blockers.push("integral_salary_ibc_mismatch".to_string());
            }
        }
    }

    if settlement.transport_assistance == "applies" {
        let ineligible = minimum_wage.is_none()
            || !settlement.transport_assistance_eligible
            || contract.integral_salary
            || minimum_wage.is_some_and(|mw| {
                contract.pay_amount > mw * policy.transport_assistance_maximum_wage_multiples
            });
        if ineligible {
            blockers.push("transport_assistance_ineligible".to_string());
        }
    }

    if !blockers.is_empty() {
        return blocked_result(Some(policy.policy_version.clone()), blockers);
    }

    let minimum_wage = minimum_wage.expect("checked above");
    let ibc = contribution_base.expect("checked above");

    let policy_ref = format!("policy:{}", policy.policy_version);
    let contract_ref = format!("employment_contract:{}:v{}", contract.id, contract.version);
    let mut concepts: Vec<ColombiaCalculatedPayrollConcept> = Vec::new();

    let base_amount = if contract.pay_basis == "monthly" {
        let days = settlement.payroll_days.expect("checked above") as f64;
        safe_money((contract.pay_amount * days) / 30.0)
    } else {
        let secs = settlement.ordinary_worked_seconds.expect("checked above") as f64;
        safe_money((contract.pay_amount * secs) / 3_600.0)
    };
    let Some(base_amount) = base_amount else {
        return blocked_result(
            Some(policy.policy_version.clone()),
            ["money_range_exceeded".to_string()],
        );
    };

    let mut base_refs =
        Vec::with_capacity(1 + settlement.review_source_refs.base_compensation.len());
    base_refs.push(contract_ref.clone());
    base_refs.extend(
        settlement
            .review_source_refs
            .base_compensation
            .iter()
            .cloned(),
    );
    concepts.push(automatic_concept(
        "earning",
        "base_salary",
        "Base salary",
        base_amount,
        base_refs,
        if contract.pay_basis == "monthly" {
            "days"
        } else {
            "seconds"
        },
        if contract.pay_basis == "monthly" {
            settlement.payroll_days.map(|d| d as f64)
        } else {
            settlement.ordinary_worked_seconds.map(|s| s as f64)
        },
        Some(contract.pay_amount),
        None,
    ));

    if settlement.transport_assistance == "applies" {
        let Some(policy_transport) = policy.transport_assistance else {
            return blocked_result(
                Some(policy.policy_version.clone()),
                ["policy_unavailable".to_string()],
            );
        };
        let days = if contract.pay_basis == "monthly" {
            settlement.payroll_days.expect("checked above") as f64
        } else {
            30.0
        };
        let Some(transport) = safe_money((policy_transport * days) / 30.0) else {
            return blocked_result(
                Some(policy.policy_version.clone()),
                ["money_range_exceeded".to_string()],
            );
        };
        let mut refs =
            Vec::with_capacity(2 + settlement.review_source_refs.transport_assistance.len());
        refs.push(policy_ref.clone());
        refs.push(contract_ref.clone());
        refs.extend(
            settlement
                .review_source_refs
                .transport_assistance
                .iter()
                .cloned(),
        );
        concepts.push(automatic_concept(
            "earning",
            "transport_assistance",
            "Transport assistance",
            transport,
            refs,
            "amount",
            None,
            None,
            None,
        ));
    }

    for concept in &input.manual_concepts {
        concepts.push(ColombiaCalculatedPayrollConcept {
            category: concept.category.clone(),
            code: concept.code.clone(),
            label: concept.label.clone(),
            origin: "manual".to_string(),
            unit: "amount".to_string(),
            quantity: None,
            rate: None,
            base_amount: None,
            amount: concept.amount,
            source_refs: concept.source_refs.clone(),
            manual_reason: Some(concept.reason.clone()),
        });
    }

    let mut contribution_sources = Vec::with_capacity(
        1 + settlement.review_source_refs.contribution_base.len()
            + settlement.review_source_refs.contribution_exemption.len(),
    );
    contribution_sources.push(policy_ref.clone());
    contribution_sources.extend(
        settlement
            .review_source_refs
            .contribution_base
            .iter()
            .cloned(),
    );
    contribution_sources.extend(
        settlement
            .review_source_refs
            .contribution_exemption
            .iter()
            .cloned(),
    );

    let push_contribution = |concepts: &mut Vec<ColombiaCalculatedPayrollConcept>,
                             category: &str,
                             code: &str,
                             label: &str,
                             rate: f64|
     -> bool {
        let Some(amount) = safe_money(ibc * rate) else {
            return false;
        };
        concepts.push(automatic_concept(
            category,
            code,
            label,
            amount,
            contribution_sources.clone(),
            "amount",
            None,
            Some(rate),
            Some(ibc),
        ));
        true
    };

    if !push_contribution(
        &mut concepts,
        "deduction",
        "employee_health",
        "Employee health contribution",
        policy.employee_health_rate,
    ) || !push_contribution(
        &mut concepts,
        "deduction",
        "employee_pension",
        "Employee pension contribution",
        policy.employee_pension_rate,
    ) {
        return blocked_result(
            Some(policy.policy_version.clone()),
            ["money_range_exceeded".to_string()],
        );
    }

    let fsp_rate = solidarity_pension_rate(ibc, minimum_wage, &policy.solidarity_pension_brackets);
    if fsp_rate > 0.0
        && !push_contribution(
            &mut concepts,
            "deduction",
            "solidarity_pension",
            "Solidarity pension fund",
            fsp_rate,
        )
    {
        return blocked_result(
            Some(policy.policy_version.clone()),
            ["money_range_exceeded".to_string()],
        );
    }

    let Some(arl_rate) = policy
        .arl_risk_rates
        .rate_for_class(contract.arl_risk_class)
    else {
        return blocked_result(
            Some(policy.policy_version.clone()),
            ["policy_unavailable".to_string()],
        );
    };

    if !push_contribution(
        &mut concepts,
        "employer_contribution",
        "employer_pension",
        "Employer pension contribution",
        policy.employer_pension_rate,
    ) || !push_contribution(
        &mut concepts,
        "employer_contribution",
        "arl",
        "Occupational risk contribution",
        arl_rate,
    ) || !push_contribution(
        &mut concepts,
        "employer_contribution",
        "compensation_fund",
        "Family compensation fund",
        policy.compensation_fund_rate,
    ) {
        return blocked_result(
            Some(policy.policy_version.clone()),
            ["money_range_exceeded".to_string()],
        );
    }

    if settlement.contribution_exemption == "does_not_apply"
        && (!push_contribution(
            &mut concepts,
            "employer_contribution",
            "employer_health",
            "Employer health contribution",
            policy.employer_health_rate,
        ) || !push_contribution(
            &mut concepts,
            "employer_contribution",
            "sena",
            "SENA contribution",
            policy.sena_rate,
        ) || !push_contribution(
            &mut concepts,
            "employer_contribution",
            "icbf",
            "ICBF contribution",
            policy.icbf_rate,
        ))
    {
        return blocked_result(
            Some(policy.policy_version.clone()),
            ["money_range_exceeded".to_string()],
        );
    }

    if let CalcWithholdingInput::Complete {
        amount,
        ref reason,
        ref source_refs,
    } = settlement.withholding
        && amount > 0.0
    {
        concepts.push(ColombiaCalculatedPayrollConcept {
            category: "deduction".to_string(),
            code: "withholding_tax".to_string(),
            label: "Reviewed withholding tax".to_string(),
            origin: "manual".to_string(),
            unit: "amount".to_string(),
            quantity: None,
            rate: None,
            base_amount: None,
            amount,
            source_refs: source_refs.clone(),
            manual_reason: Some(reason.clone()),
        });
    }

    let (Some(gross_amount), Some(deduction_amount), Some(employer_contribution_amount)) = (
        total_by_category(&concepts, "earning"),
        total_by_category(&concepts, "deduction"),
        total_by_category(&concepts, "employer_contribution"),
    ) else {
        return blocked_result(
            Some(policy.policy_version.clone()),
            ["money_range_exceeded".to_string()],
        );
    };

    if deduction_amount > gross_amount {
        return blocked_result(
            Some(policy.policy_version.clone()),
            ["deductions_exceed_earnings".to_string()],
        );
    }

    let Some(net_amount) = safe_money(gross_amount - deduction_amount) else {
        return blocked_result(
            Some(policy.policy_version.clone()),
            ["money_range_exceeded".to_string()],
        );
    };

    ColombiaPrePayrollResult {
        status: "complete".to_string(),
        policy_version: Some(policy.policy_version.clone()),
        blockers: Vec::new(),
        concepts,
        gross_amount,
        deduction_amount,
        net_amount,
        employer_contribution_amount,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_input() -> ColombiaPrePayrollInput {
        ColombiaPrePayrollInput {
            policy_date: "2026-09-04".to_string(),
            policy_acknowledged: true,
            currency_code: "COP".to_string(),
            contract: CalcContractInput {
                id: "contract-1".to_string(),
                version: 2,
                pay_basis: "monthly".to_string(),
                pay_amount: 2_000_000.0,
                integral_salary: false,
                arl_risk_class: 1,
            },
            settlement: CalcSettlementInput {
                payroll_days: Some(30),
                ordinary_worked_seconds: None,
                employee_classification: "private_cst".to_string(),
                holiday_calendar_reviewed: true,
                employee_rest_day_reviewed: true,
                contribution_exemption: "does_not_apply".to_string(),
                contribution_base_amount: Some(2_000_000.0),
                transport_assistance: "applies".to_string(),
                transport_assistance_eligible: true,
                withholding: CalcWithholdingInput::Complete {
                    amount: 0.0,
                    reason: "Reviewed withholding for this payroll period".to_string(),
                    source_refs: vec!["review:withholding-1".to_string()],
                },
                benefits_reviewed: true,
                review_source_refs: CalcReviewSourceRefs {
                    base_compensation: vec!["review:payable-days-1".to_string()],
                    employee_classification: vec!["review:classification-1".to_string()],
                    holiday_calendar: vec!["calendar:co-2026-v1".to_string()],
                    employee_rest_day: vec!["contract:rest-day-1".to_string()],
                    contribution_exemption: vec!["review:exemption-1".to_string()],
                    contribution_base: vec!["review:ibc-1".to_string()],
                    transport_assistance: vec!["review:transport-1".to_string()],
                    benefits: vec!["review:benefits-1".to_string()],
                },
            },
            manual_concepts: vec![],
        }
    }

    #[test]
    fn resolves_policy_windows_and_segments() {
        assert!(resolve_colombia_payroll_policy("2025-12-31", None).is_none());
        assert!(resolve_colombia_payroll_policy("2028-01-01", None).is_none());
        let p = resolve_colombia_payroll_policy("2026-09-04", None).unwrap();
        assert_eq!(p.policy_version, "co-prepayroll-2026-42h-transitional-v2");
        assert_eq!(p.weekly_regular_seconds, 151_200);
        assert_eq!(p.rest_day_premium_rate, 0.9);
        assert_eq!(p.source_urls.len(), 8);

        let split = resolve_colombia_payroll_policy_segments("2027-06-25", "2027-07-10", None);
        match split {
            ColombiaPayrollPolicyWindowResult::Ok {
                segments,
                primary_policy,
            } => {
                assert_eq!(segments.len(), 2);
                assert_eq!(segments[0].days, 6);
                assert_eq!(segments[1].days, 9);
                assert_eq!(primary_policy.policy_segments.unwrap().len(), 2);
            }
            _ => panic!("expected ok segments"),
        }

        let cross_year = resolve_colombia_payroll_policy_segments("2026-12-20", "2027-01-10", None);
        match cross_year {
            ColombiaPayrollPolicyWindowResult::Missing { missing_date } => {
                assert_eq!(missing_date, "2027-01-01");
            }
            _ => panic!("expected missing date at year boundary"),
        }
    }

    #[test]
    fn calculates_standard_colombia_prepayroll() {
        let res = calculate_colombia_pre_payroll(&sample_input(), None);
        assert_eq!(res.status, "complete");
        assert_eq!(res.gross_amount, 2_249_095.0);
        assert_eq!(res.deduction_amount, 160_000.0);
        assert_eq!(res.net_amount, 2_089_095.0);
        assert_eq!(res.employer_contribution_amount, 600_440.0);
        let codes: Vec<&str> = res.concepts.iter().map(|c| c.code.as_str()).collect();
        assert_eq!(
            codes,
            vec![
                "base_salary",
                "transport_assistance",
                "employee_health",
                "employee_pension",
                "employer_pension",
                "arl",
                "compensation_fund",
                "employer_health",
                "sena",
                "icbf",
            ]
        );
    }

    #[test]
    fn honors_solidarity_pension_brackets_and_exemption() {
        let mut inp = sample_input();
        inp.settlement.contribution_exemption = "applies".to_string();
        let exempt = calculate_colombia_pre_payroll(&inp, None);
        assert_eq!(exempt.employer_contribution_amount, 330_440.0);

        let mw = 1_750_905.0;
        for (ibc, expected_rate) in [
            (mw * 4.0, 0.01),
            (mw * 16.0, 0.01),
            (mw * 16.0 + 0.01, 0.012),
        ] {
            let mut fsp_in = sample_input();
            fsp_in.contract.pay_amount = ibc;
            fsp_in.settlement.contribution_base_amount = Some(ibc);
            fsp_in.settlement.transport_assistance = "does_not_apply".to_string();
            let res = calculate_colombia_pre_payroll(&fsp_in, None);
            assert_eq!(res.status, "complete");
            let line = res
                .concepts
                .iter()
                .find(|c| c.code == "solidarity_pension")
                .unwrap();
            assert_eq!(line.rate, Some(expected_rate));
        }
    }

    #[test]
    fn blocks_provisional_2027_until_override_applied() {
        let mut inp = sample_input();
        inp.policy_date = "2027-02-01".to_string();
        let provisional = calculate_colombia_pre_payroll(&inp, None);
        assert_eq!(provisional.status, "blocked");
        assert_eq!(provisional.blockers, vec!["annual_parameters_unconfirmed"]);

        let mut overrides = BTreeMap::new();
        overrides.insert(
            "2027".to_string(),
            PayrollAnnualParameterOverride {
                year: 2027,
                minimum_monthly_wage: 1_900_000,
                transport_assistance: 270_000,
                note: "Decreto SMMLV 2027 confirmado".to_string(),
                updated_at: "2026-12-30T12:00:00.000Z".to_string(),
                updated_by_user_id: "admin-1".to_string(),
            },
        );
        let policy = resolve_colombia_payroll_policy("2027-02-01", Some(&overrides)).unwrap();
        let confirmed = calculate_colombia_pre_payroll(&inp, Some(&policy));
        assert_eq!(confirmed.status, "complete");
        assert_eq!(confirmed.gross_amount, 2_270_000.0);
    }

    #[test]
    fn fails_closed_on_unknown_pay_basis_and_negative_money() {
        let mut unknown = sample_input();
        unknown.contract.pay_basis = "weekly".to_string();
        unknown.settlement.ordinary_worked_seconds = None;
        let res = calculate_colombia_pre_payroll(&unknown, None);
        assert_eq!(res.status, "blocked");
        assert!(res.blockers.iter().any(|b| b == "invalid_pay_basis"));

        let mut negative = sample_input();
        negative.contract.pay_amount = -100_000.0;
        negative.settlement.contribution_base_amount = Some(-100_000.0);
        let res_neg = calculate_colombia_pre_payroll(&negative, None);
        assert_eq!(res_neg.status, "blocked");
    }
}
