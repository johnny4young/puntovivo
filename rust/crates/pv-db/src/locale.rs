//! Tenant locale resolver and country/currency catalogs mirroring
//! `packages/server/src/services/tenant-locale.ts` and `trpc/routers/tenantLocale.ts`.

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use crate::DbError;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedLocale {
    pub locale: String,
    pub language: String,
    pub country_code: String,
    pub currency: String,
    pub currency_symbol: String,
    pub legal_decimals: i64,
    pub display_decimals: i64,
    pub timezone: String,
    pub first_day_of_week: i64,
    pub date_format_short: String,
    pub locale_override: Option<String>,
    pub currency_override: Option<String>,
    pub timezone_override: Option<String>,
    pub first_day_of_week_override: Option<i64>,
    pub version: i64,
    pub ui_locale_ready: bool,
    pub is_fallback: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CountryCatalogRow {
    pub code: String,
    pub name_en: String,
    pub name_es: String,
    pub default_locale: String,
    pub general_locale: String,
    pub default_currency_code: String,
    pub additional_currency_codes: Value,
    pub default_timezone: String,
    pub first_day_of_week: i64,
    pub date_format_short: String,
    pub date_format_long: String,
    pub tax_id_types_hint: Value,
    pub ui_locale_ready: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrencyCatalogRow {
    pub code: String,
    pub symbol: String,
    pub name_en: String,
    pub name_es: String,
    pub decimals: i64,
    pub display_decimals: i64,
}

fn fallback_locale() -> ResolvedLocale {
    ResolvedLocale {
        locale: "en-US".to_string(),
        language: "en".to_string(),
        country_code: "US".to_string(),
        currency: "USD".to_string(),
        currency_symbol: "$".to_string(),
        legal_decimals: 2,
        display_decimals: 2,
        timezone: "America/New_York".to_string(),
        first_day_of_week: 0,
        date_format_short: "MM/dd/yyyy".to_string(),
        locale_override: None,
        currency_override: None,
        timezone_override: None,
        first_day_of_week_override: None,
        version: 0,
        ui_locale_ready: true,
        is_fallback: true,
    }
}

fn resolve_currency_aware_fallback(
    conn: &Connection,
    tenant_id: &str,
) -> Result<ResolvedLocale, DbError> {
    let row: Option<(String, String, i64, i64)> = conn
        .query_row(
            "SELECT cc.code, cc.symbol, cc.decimals, cc.display_decimals
             FROM tenants t
             INNER JOIN currency_catalog cc ON cc.code = t.default_currency_code
             WHERE t.id = ?1
             LIMIT 1",
            params![tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;
    let mut base = fallback_locale();
    if let Some((code, symbol, decimals, display_decimals)) = row {
        base.currency = code;
        base.currency_symbol = symbol;
        base.legal_decimals = decimals;
        base.display_decimals = display_decimals;
    }
    Ok(base)
}

pub fn resolve_tenant_locale(
    conn: &Connection,
    tenant_id: &str,
) -> Result<ResolvedLocale, DbError> {
    struct SettingsRow {
        country_code: String,
        locale_override: Option<String>,
        currency_override: Option<String>,
        timezone_override: Option<String>,
        first_day_of_week_override: Option<i64>,
        version: i64,
    }
    let settings = conn
        .query_row(
            "SELECT country_code, locale_override, currency_override,
                    timezone_override, first_day_of_week_override, version
             FROM tenant_locale_settings
             WHERE tenant_id = ?1
             LIMIT 1",
            params![tenant_id],
            |r| {
                Ok(SettingsRow {
                    country_code: r.get(0)?,
                    locale_override: r.get(1)?,
                    currency_override: r.get(2)?,
                    timezone_override: r.get(3)?,
                    first_day_of_week_override: r.get(4)?,
                    version: r.get(5)?,
                })
            },
        )
        .optional()?;

    let Some(settings) = settings else {
        return resolve_currency_aware_fallback(conn, tenant_id);
    };

    struct CountryRow {
        code: String,
        default_locale: String,
        default_currency_code: String,
        default_timezone: String,
        first_day_of_week: i64,
        date_format_short: String,
        ui_locale_ready: bool,
    }
    let country = conn
        .query_row(
            "SELECT code, default_locale, default_currency_code, default_timezone,
                    first_day_of_week, date_format_short, COALESCE(ui_locale_ready, 1)
             FROM country_catalog
             WHERE code = ?1
             LIMIT 1",
            params![settings.country_code],
            |r| {
                Ok(CountryRow {
                    code: r.get(0)?,
                    default_locale: r.get(1)?,
                    default_currency_code: r.get(2)?,
                    default_timezone: r.get(3)?,
                    first_day_of_week: r.get(4)?,
                    date_format_short: r.get(5)?,
                    ui_locale_ready: r.get::<_, i64>(6)? != 0,
                })
            },
        )
        .optional()?;

    let Some(country) = country else {
        return resolve_currency_aware_fallback(conn, tenant_id);
    };

    let effective_currency = settings
        .currency_override
        .as_deref()
        .unwrap_or(&country.default_currency_code);
    let currency: Option<(String, String, i64, i64)> = conn
        .query_row(
            "SELECT code, symbol, decimals, display_decimals
             FROM currency_catalog
             WHERE code = ?1
             LIMIT 1",
            params![effective_currency],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let Some((code, symbol, decimals, display_decimals)) = currency else {
        return resolve_currency_aware_fallback(conn, tenant_id);
    };

    let locale = settings
        .locale_override
        .clone()
        .unwrap_or(country.default_locale);
    let language = locale
        .split_once('-')
        .map_or_else(|| locale.clone(), |(lang, _)| lang.to_string());

    Ok(ResolvedLocale {
        locale,
        language,
        country_code: country.code,
        currency: code,
        currency_symbol: symbol,
        legal_decimals: decimals,
        display_decimals,
        timezone: settings
            .timezone_override
            .clone()
            .unwrap_or(country.default_timezone),
        first_day_of_week: settings
            .first_day_of_week_override
            .unwrap_or(country.first_day_of_week),
        date_format_short: country.date_format_short,
        locale_override: settings.locale_override,
        currency_override: settings.currency_override,
        timezone_override: settings.timezone_override,
        first_day_of_week_override: settings.first_day_of_week_override,
        version: settings.version,
        ui_locale_ready: country.ui_locale_ready,
        is_fallback: false,
    })
}

pub fn list_countries(conn: &Connection) -> Result<Vec<CountryCatalogRow>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT code, name_en, name_es, default_locale, general_locale,
                default_currency_code, additional_currency_codes, default_timezone,
                first_day_of_week, date_format_short, date_format_long,
                tax_id_types_hint, COALESCE(ui_locale_ready, 1)
         FROM country_catalog
         ORDER BY name_es ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            let add_curr: Option<String> = r.get(6)?;
            let hints: Option<String> = r.get(11)?;
            Ok(CountryCatalogRow {
                code: r.get(0)?,
                name_en: r.get(1)?,
                name_es: r.get(2)?,
                default_locale: r.get(3)?,
                general_locale: r.get(4)?,
                default_currency_code: r.get(5)?,
                additional_currency_codes: add_curr
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_else(|| Value::Array(Vec::new())),
                default_timezone: r.get(7)?,
                first_day_of_week: r.get(8)?,
                date_format_short: r.get(9)?,
                date_format_long: r.get(10)?,
                tax_id_types_hint: hints
                    .and_then(|s| serde_json::from_str(&s).ok())
                    .unwrap_or_else(|| Value::Array(Vec::new())),
                ui_locale_ready: r.get::<_, i64>(12)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn list_currencies(conn: &Connection) -> Result<Vec<CurrencyCatalogRow>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT code, symbol, name_en, name_es, decimals, display_decimals
         FROM currency_catalog
         ORDER BY code ASC",
    )?;
    let rows = stmt
        .query_map([], |r| {
            Ok(CurrencyCatalogRow {
                code: r.get(0)?,
                symbol: r.get(1)?,
                name_en: r.get(2)?,
                name_es: r.get(3)?,
                decimals: r.get(4)?,
                display_decimals: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}
