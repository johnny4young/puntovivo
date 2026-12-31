//! Multi-country fiscal settings procedures:
//! `fiscalSettings.{getByCountry,getActiveCaf,updateCo,updateMx,updateCl,checkDianClock}`.

use std::time::Duration;

use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use pv_db::fiscal_settings::{
    DIAN_SOAP_ENDPOINT_HAB, DIAN_SOAP_ENDPOINT_PROD, DianClockSkewSampleDto, FiscalSettingsError,
    MAX_CLOCK_SKEW_THRESHOLD_SECONDS, MIN_CLOCK_SKEW_THRESHOLD_SECONDS, UpdateClPatch,
    UpdateCoPatch, UpdateMxPatch, evaluate_co_clock_skew, get_fiscal_settings_by_country,
    peek_active_caf, read_co_fiscal_settings_for_tenant, rearm_clock_skew_blocked_intents_tx,
    record_co_clock_skew_measurement_tx, update_cl_fiscal_settings_tx,
    update_co_fiscal_settings_tx, update_mx_fiscal_settings_tx,
};
use pv_db::locale::resolve_tenant_locale;
use pv_db::{js_string_len, now_epoch_ms};
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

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

fn map_err(err: FiscalSettingsError) -> TrpcError {
    match err {
        FiscalSettingsError::BadRequest {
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
        FiscalSettingsError::Conflict {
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
        FiscalSettingsError::Db(e) => TrpcError::from(e),
    }
}

/// Distinguishes omitted key (`None`), explicit `null` (`Some(None)`), and value (`Some(Some(v))`).
fn deserialize_patch_field<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

fn validate_trimmed_range(
    raw: Option<Option<String>>,
    field: &str,
    min: usize,
    max: usize,
) -> Result<Option<Option<String>>, TrpcError> {
    match raw {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(s)) => {
            let trimmed = s.trim().to_string();
            let len = js_string_len(&trimmed);
            if len < min || len > max {
                return Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("{field} must be between {min} and {max} characters"),
                ));
            }
            Ok(Some(Some(trimmed)))
        }
    }
}

fn validate_digits(
    raw: Option<Option<String>>,
    len: usize,
    msg: &str,
) -> Result<Option<Option<String>>, TrpcError> {
    match raw {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(s)) => {
            let trimmed = s.trim().to_string();
            if trimmed.len() != len || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return Err(TrpcError::new(TrpcCode::BadRequest, msg));
            }
            Ok(Some(Some(trimmed)))
        }
    }
}

fn is_valid_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && !domain.contains('@')
        && !domain.contains("..")
        && !value.chars().any(char::is_whitespace)
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
}

// ============================================================================
// getByCountry & getActiveCaf
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetByCountryInput {
    country_code: String,
}

pub fn get_by_country(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "fiscalSettings.getByCountry") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let input: GetByCountryInput = match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    if !matches!(input.country_code.as_str(), "CO" | "MX" | "CL") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid countryCode",
        )));
    }

    let result = state
        .db
        .with_conn(|conn| get_fiscal_settings_by_country(conn, &tenant_id, &input.country_code));
    match result {
        Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GetActiveCafInput {
    country_code: String,
    tipo_dte: String,
}

pub fn get_active_caf(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_admin(state, ctx, "fiscalSettings.getActiveCaf") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let input: GetActiveCafInput = match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };
    let tipo_len = js_string_len(&input.tipo_dte);
    if !matches!(input.country_code.as_str(), "CO" | "MX" | "CL") || !(2..=3).contains(&tipo_len) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid countryCode or tipoDte",
        )));
    }
    if input.country_code != "CL" {
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({ "caf": null }))));
    }

    let result = state
        .db
        .with_conn(|conn| peek_active_caf(conn, &tenant_id, &input.tipo_dte));
    match result {
        Ok(caf) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({ "caf": caf })))),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    }
}

// ============================================================================
// updateMx
// ============================================================================

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateMxInput {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    rfc: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    regimen_fiscal_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    lugar_expedicion: Option<Option<String>>,
    #[serde(default)]
    environment: Option<String>,
}

pub fn update_mx(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "fiscalSettings.updateMx") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let input: RawUpdateMxInput = match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };

    let rfc = match validate_trimmed_range(input.rfc, "rfc", 1, 13) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let regimen_fiscal_code = match validate_digits(
        input.regimen_fiscal_code,
        3,
        "El régimen fiscal debe ser un código de 3 dígitos",
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let lugar_expedicion = match validate_digits(
        input.lugar_expedicion,
        5,
        "El lugar de expedición debe ser un código postal de 5 dígitos",
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Some(env) = input.environment.as_deref()
        && !matches!(env, "sandbox" | "production")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid MX environment",
        )));
    }

    let patch = UpdateMxPatch {
        enabled: input.enabled,
        rfc,
        regimen_fiscal_code,
        lugar_expedicion,
        environment: input.environment,
    };

    let result = state.db.with_immediate_tx(|tx| {
        update_mx_fiscal_settings_tx(
            tx,
            state.audit_anchor.as_ref(),
            &tenant_id,
            &user.id,
            &patch,
        )
    });
    match result {
        Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
        Err(e) => ProcedureOutcome::Handled(Err(map_err(e))),
    }
}

// ============================================================================
// updateCl
// ============================================================================

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateClInput {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    rut: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    giro_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    comuna_code: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    casa_matriz: Option<Option<String>>,
    #[serde(default)]
    environment: Option<String>,
}

pub fn update_cl(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "fiscalSettings.updateCl") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let input: RawUpdateClInput = match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };

    let rut = match validate_trimmed_range(input.rut, "rut", 1, 15) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    let giro_code = match validate_trimmed_range(input.giro_code, "giroCode", 2, 10) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Some(Some(code)) = input.comuna_code
        && code <= 0
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "comunaCode must be positive",
        )));
    }
    let casa_matriz = match validate_trimmed_range(input.casa_matriz, "casaMatriz", 1, 200) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if let Some(env) = input.environment.as_deref()
        && !matches!(env, "certificacion" | "produccion")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid CL environment",
        )));
    }

    let patch = UpdateClPatch {
        enabled: input.enabled,
        rut,
        giro_code,
        comuna_code: input.comuna_code,
        casa_matriz,
        environment: input.environment,
    };

    let result = state.db.with_immediate_tx(|tx| {
        update_cl_fiscal_settings_tx(
            tx,
            state.audit_anchor.as_ref(),
            &tenant_id,
            &user.id,
            &patch,
        )
    });
    match result {
        Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
        Err(e) => ProcedureOutcome::Handled(Err(map_err(e))),
    }
}

// ============================================================================
// updateCo
// ============================================================================

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateCoInput {
    #[serde(default)]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    nit: Option<Option<String>>,
    #[serde(default)]
    environment: Option<String>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    software_id: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    software_pin: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    organization_type: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    tax_level_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    tax_regime_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    municipality_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    municipality_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    department_code: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    department_name: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    address_line: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    postal_zone: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    merchant_registration: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    fiscal_email: Option<Option<String>>,
    #[serde(default)]
    dian_outage_declared: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    contingency_resolution_number: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    contingency_prefix: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    contingency_range_from: Option<Option<i64>>,
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    contingency_range_to: Option<Option<i64>>,
    #[serde(default)]
    clock_skew_threshold_seconds: Option<i64>,
}

pub fn update_co(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "fiscalSettings.updateCo") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    // Fastify owns the live `fiscalWorker`; forward so it runs right after the change.
    if state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }
    let input: RawUpdateCoInput = match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };

    if let Some(env) = input.environment.as_deref()
        && !matches!(env, "habilitacion" | "produccion")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid CO environment",
        )));
    }
    if let Some(Some(org)) = input.organization_type.as_ref()
        && !matches!(org.as_str(), "1" | "2")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid organizationType",
        )));
    }
    if let Some(Some(reg)) = input.tax_regime_code.as_ref()
        && !matches!(reg.as_str(), "48" | "49")
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid taxRegimeCode",
        )));
    }
    if let Some(Some(from)) = input.contingency_range_from
        && from < 1
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "contingencyRangeFrom must be >= 1",
        )));
    }
    if let Some(Some(to)) = input.contingency_range_to
        && to < 1
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "contingencyRangeTo must be >= 1",
        )));
    }
    if let (Some(Some(from)), Some(Some(to))) =
        (input.contingency_range_from, input.contingency_range_to)
        && from > to
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Contingency range start must be less than or equal to range end",
        )));
    }
    if let Some(secs) = input.clock_skew_threshold_seconds
        && !(MIN_CLOCK_SKEW_THRESHOLD_SECONDS..=MAX_CLOCK_SKEW_THRESHOLD_SECONDS).contains(&secs)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "clockSkewThresholdSeconds out of bounds",
        )));
    }

    let validate_all = || -> Result<UpdateCoPatch, TrpcError> {
        let fiscal_email = validate_trimmed_range(input.fiscal_email, "fiscalEmail", 1, 150)?;
        if let Some(Some(email)) = fiscal_email.as_ref()
            && !is_valid_email(email)
        {
            return Err(TrpcError::new(TrpcCode::BadRequest, "Invalid fiscalEmail"));
        }

        Ok(UpdateCoPatch {
            enabled: input.enabled,
            nit: validate_trimmed_range(input.nit, "nit", 1, 20)?,
            environment: input.environment,
            software_id: validate_trimmed_range(input.software_id, "softwareId", 1, 100)?,
            software_pin: validate_trimmed_range(input.software_pin, "softwarePin", 1, 100)?,
            organization_type: input.organization_type,
            tax_level_code: validate_trimmed_range(input.tax_level_code, "taxLevelCode", 1, 60)?,
            tax_regime_code: input.tax_regime_code,
            municipality_code: validate_digits(
                input.municipality_code,
                5,
                "DANE municipality code must be 5 digits",
            )?,
            municipality_name: validate_trimmed_range(
                input.municipality_name,
                "municipalityName",
                1,
                100,
            )?,
            department_code: validate_digits(
                input.department_code,
                2,
                "DANE department code must be 2 digits",
            )?,
            department_name: validate_trimmed_range(
                input.department_name,
                "departmentName",
                1,
                100,
            )?,
            address_line: validate_trimmed_range(input.address_line, "addressLine", 1, 200)?,
            postal_zone: validate_trimmed_range(input.postal_zone, "postalZone", 1, 12)?,
            merchant_registration: validate_trimmed_range(
                input.merchant_registration,
                "merchantRegistration",
                1,
                40,
            )?,
            fiscal_email,
            dian_outage_declared: input.dian_outage_declared,
            contingency_resolution_number: validate_trimmed_range(
                input.contingency_resolution_number,
                "contingencyResolutionNumber",
                1,
                60,
            )?,
            contingency_prefix: validate_trimmed_range(
                input.contingency_prefix,
                "contingencyPrefix",
                1,
                20,
            )?,
            contingency_range_from: input.contingency_range_from,
            contingency_range_to: input.contingency_range_to,
            clock_skew_threshold_seconds: input.clock_skew_threshold_seconds,
        })
    };

    let patch = match validate_all() {
        Ok(p) => p,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let result = state.db.with_immediate_tx(|tx| {
        update_co_fiscal_settings_tx(
            tx,
            state.audit_anchor.as_ref(),
            &tenant_id,
            &user.id,
            &patch,
        )
    });
    match result {
        Ok(val) => ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(val))),
        Err(e) => ProcedureOutcome::Handled(Err(map_err(e))),
    }
}

// ============================================================================
// checkDianClock
// ============================================================================

pub async fn probe_dian_server_clock(endpoint: &str) -> Option<DianClockSkewSampleDto> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?;

    for method in [reqwest::Method::HEAD, reqwest::Method::GET] {
        let t0 = now_epoch_ms();
        let Ok(resp) = client.request(method, endpoint).send().await else {
            continue;
        };
        let t1 = now_epoch_ms();
        let raw_date = resp
            .headers()
            .get(reqwest::header::DATE)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        drop(resp);

        let Some(date_str) = raw_date else {
            continue;
        };
        let Ok(server_dt) = DateTime::parse_from_rfc2822(&date_str) else {
            continue;
        };
        let server_ms = server_dt.timestamp_millis();
        let midpoint_ms = (t0 + t1 + 1) / 2;
        let server_iso = server_dt
            .with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true);
        let measured_iso = Utc
            .timestamp_millis_opt(t1)
            .single()
            .unwrap_or_else(Utc::now)
            .to_rfc3339_opts(SecondsFormat::Millis, true);

        return Some(DianClockSkewSampleDto {
            server_date_iso: server_iso,
            clock_skew_ms: midpoint_ms - server_ms,
            measured_at_iso: measured_iso,
        });
    }
    None
}

pub async fn check_dian_clock(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) = match require_admin(state, ctx, "fiscalSettings.checkDianClock") {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    // Fastify owns the live `fiscalWorker`; forward so it runs right after the change.
    if state.proxy.is_some() {
        return ProcedureOutcome::FallbackToFastify;
    }

    let (current_co, env) = match state
        .db
        .with_conn(|conn| read_co_fiscal_settings_for_tenant(conn, &tenant_id))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };
    let endpoint = match env {
        "1" => DIAN_SOAP_ENDPOINT_PROD,
        _ => DIAN_SOAP_ENDPOINT_HAB,
    };

    let sample = probe_dian_server_clock(endpoint).await;
    let Some(sample) = sample else {
        let evaluation = evaluate_co_clock_skew(&current_co, None);
        return ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
            "reachable": false,
            "sample": null,
            "evaluation": evaluation,
            "rearmedIntents": 0,
            "settings": current_co.to_view(),
        }))));
    };

    let record_res = state
        .db
        .with_immediate_tx(|tx| record_co_clock_skew_measurement_tx(tx, &tenant_id, &sample, true));
    if let Err(e) = record_res {
        return ProcedureOutcome::Handled(Err(TrpcError::from(e)));
    }

    let (updated_co, _) = match state
        .db
        .with_conn(|conn| read_co_fiscal_settings_for_tenant(conn, &tenant_id))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };
    let evaluation = evaluate_co_clock_skew(&updated_co, None);

    let mut rearmed_intents = 0i64;
    if evaluation.state != "blocked" {
        let locale = match state
            .db
            .with_conn(|conn| resolve_tenant_locale(conn, &tenant_id))
        {
            Ok(l) => l,
            Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
        };
        let rearm_res = state.db.with_immediate_tx(|tx| {
            rearm_clock_skew_blocked_intents_tx(
                tx,
                state.audit_anchor.as_ref(),
                &tenant_id,
                Some(&user.id),
                "CO",
                Some("check_clock"),
                &locale.timezone,
            )
        });
        match rearm_res {
            Ok(n) => rearmed_intents = n,
            Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
        }
    }

    ProcedureOutcome::Handled(Ok(ProcedureOutput::ok(json!({
        "reachable": true,
        "sample": sample,
        "evaluation": evaluation,
        "rearmedIntents": rearmed_intents,
        "settings": updated_co.to_view(),
    }))))
}
