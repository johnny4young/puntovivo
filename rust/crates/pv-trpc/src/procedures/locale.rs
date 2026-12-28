//! Tenant locale and catalog procedures: `tenantLocale.{get,listCountries,listCurrencies,update}`.

use pv_db::locale::{
    TenantLocaleWriteError, UpdateTenantLocaleInput, list_countries, list_currencies,
    resolve_tenant_locale, update_tenant_locale_tx,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

pub async fn get(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_user, tenant_id) = match require_tenant(&state.db, ctx, "tenantLocale.get", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let locale = db.with_conn(|conn| resolve_tenant_locale(conn, &tenant_id))?;
        let val = serde_json::to_value(locale)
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

pub async fn countries(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    if let Err(err) = require_tenant(&state.db, ctx, "tenantLocale.listCountries", None) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| list_countries(conn))?;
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

pub async fn currencies(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    if let Err(err) = require_tenant(&state.db, ctx, "tenantLocale.listCurrencies", None) {
        return ProcedureOutcome::Handled(Err(err));
    }

    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let rows = db.with_conn(|conn| list_currencies(conn))?;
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

fn deserialize_tri_opt_str<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn deserialize_tri_opt_i64<'de, D>(deserializer: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

fn is_valid_bcp47_tag(s: &str) -> bool {
    if !(2..=12).contains(&s.len()) {
        return false;
    }
    match s.split_once('-') {
        None => (2..=3).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase()),
        Some((lang, region)) => {
            (2..=3).contains(&lang.len())
                && lang.bytes().all(|b| b.is_ascii_lowercase())
                && (2..=8).contains(&region.len())
                && region.bytes().all(|b| b.is_ascii_alphanumeric())
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUpdateTenantLocaleInput {
    version: Option<i64>,
    country_code: String,
    #[serde(default, deserialize_with = "deserialize_tri_opt_str")]
    locale_override: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_opt_str")]
    currency_override: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_opt_str")]
    timezone_override: Option<Option<String>>,
    #[serde(default, deserialize_with = "deserialize_tri_opt_i64")]
    first_day_of_week_override: Option<Option<i64>>,
}

pub async fn update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let parsed: RawUpdateTenantLocaleInput = match raw_input {
        Some(v) => match serde_json::from_value(v) {
            Ok(i) => i,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid tenantLocale.update input: {e}"),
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
    if let Some(v) = parsed.version
        && v < 0
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "version must be non-negative",
        )));
    }
    let country_code = parsed.country_code.trim().to_ascii_uppercase();
    if country_code.len() != 2 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Country code must be an ISO 3166-1 alpha-2 code",
        )
        .with_zod_field_error(
            "countryCode",
            "Country code must be an ISO 3166-1 alpha-2 code",
        )));
    }
    let locale_override = match parsed.locale_override {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => {
            let trimmed = raw.trim().to_string();
            if !is_valid_bcp47_tag(&trimmed) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Locale must be a BCP-47 tag (e.g. es-CO)",
                )
                .with_zod_field_error(
                    "localeOverride",
                    "Locale must be a BCP-47 tag (e.g. es-CO)",
                )));
            }
            Some(Some(trimmed))
        }
    };
    let currency_override = match parsed.currency_override {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => {
            let norm = raw.trim().to_ascii_uppercase();
            if norm.len() != 3 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Currency code must be an ISO 4217 alpha-3 code",
                )
                .with_zod_field_error(
                    "currencyOverride",
                    "Currency code must be an ISO 4217 alpha-3 code",
                )));
            }
            Some(Some(norm))
        }
    };
    let timezone_override = match parsed.timezone_override {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => {
            let trimmed = raw.trim().to_string();
            if !(3..=64).contains(&trimmed.chars().count()) {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "Invalid timezone override",
                )
                .with_zod_field_error("timezoneOverride", "Invalid timezone override")));
            }
            Some(Some(trimmed))
        }
    };
    if let Some(Some(fdow)) = parsed.first_day_of_week_override
        && !(0..=6).contains(&fdow)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "firstDayOfWeekOverride must be between 0 and 6",
        )));
    }

    let (user, tenant_id) = match require_tenant(&state.db, ctx, "tenantLocale.update", None) {
        Ok(pair) => (pair.0.clone(), pair.1.to_string()),
        Err(err) => return ProcedureOutcome::Handled(Err(err)),
    };
    if user.role != "admin" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators can perform this action",
        )));
    }

    // Fastify stores the name ICU considers canonical, which the time zone database here does not know.
    if matches!(timezone_override, Some(Some(_))) {
        return ProcedureOutcome::FallbackToFastify;
    }

    let input = UpdateTenantLocaleInput {
        version: parsed.version,
        country_code,
        locale_override,
        currency_override,
        timezone_override,
        first_day_of_week_override: parsed.first_day_of_week_override,
    };
    let db = state.db.clone();
    let res = tokio::task::spawn_blocking(move || -> Result<ProcedureOutput, TrpcError> {
        let out = db
            .with_immediate_tx(|tx| update_tenant_locale_tx(tx, &tenant_id, &input))
            .map_err(|err| match err {
                TenantLocaleWriteError::NotFound(msg) => TrpcError::new(TrpcCode::NotFound, msg),
                TenantLocaleWriteError::BadRequest {
                    error_code,
                    message,
                } => {
                    let mut e = TrpcError::new(TrpcCode::BadRequest, message);
                    if let Some(code) = error_code {
                        e = e.with_error_code(code);
                    }
                    e
                }
                TenantLocaleWriteError::StaleVersion { expected_version } => TrpcError::new(
                    TrpcCode::Conflict,
                    "tenantLocale was modified by another session; reload and retry",
                )
                .with_error_code("STALE_VERSION")
                .with_details(json!({
                    "entity": "tenantLocale",
                    "expectedVersion": expected_version,
                })),
                TenantLocaleWriteError::Db(e) => TrpcError::from(e),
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
