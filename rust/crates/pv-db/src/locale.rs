//! Tenant locale resolver and country/currency catalogs mirroring
//! `packages/server/src/services/tenant-locale.ts` and `trpc/routers/tenantLocale.ts`.

use chrono::{DateTime, Days, NaiveDate, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::Value;

use crate::DbError;

#[derive(Debug, Clone)]
pub struct TenantBusinessClock {
    pub now_iso: String,
    pub business_date: String,
    pub timezone: String,
    pub country_code: String,
    pub locale_version: i64,
}

#[derive(Debug)]
pub enum BusinessClockError {
    InvalidTimezone,
    StaleLocale,
    StaleBusinessDate,
    Db(DbError),
}

impl From<DbError> for BusinessClockError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for BusinessClockError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

/// Returns `YYYY-MM-DD` for `utc` in the given IANA timezone.
pub fn calendar_day_in_timezone(utc: DateTime<Utc>, timezone: &str) -> Option<String> {
    let tz = crate::dashboard::parse_supported_timezone(timezone)?;
    Some(utc.with_timezone(&tz).format("%Y-%m-%d").to_string())
}

/// Adds a signed number of calendar days to an ISO `YYYY-MM-DD` date.
pub fn add_calendar_days(date_ymd: &str, days: i64) -> Option<String> {
    let parsed = NaiveDate::parse_from_str(date_ymd, "%Y-%m-%d").ok()?;
    let shifted = if days >= 0 {
        parsed.checked_add_days(Days::new(days as u64))?
    } else {
        parsed.checked_sub_days(Days::new(days.unsigned_abs()))?
    };
    Some(shifted.format("%Y-%m-%d").to_string())
}

/// Mirrors `resolveTenantBusinessClock` in `services/pharmacy/business-clock.ts`.
pub fn resolve_tenant_business_clock(
    conn: &Connection,
    tenant_id: &str,
    now: DateTime<Utc>,
) -> Result<TenantBusinessClock, BusinessClockError> {
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let Some(business_date) = calendar_day_in_timezone(now, &locale.timezone) else {
        return Err(BusinessClockError::InvalidTimezone);
    };
    Ok(TenantBusinessClock {
        now_iso: now.to_rfc3339_opts(SecondsFormat::Millis, true),
        business_date,
        timezone: locale.timezone,
        country_code: locale.country_code,
        locale_version: locale.version,
    })
}

/// Mirrors `assertTenantBusinessClockCurrent` in `services/pharmacy/business-clock.ts`.
pub fn assert_tenant_business_clock_current(
    conn: &Connection,
    tenant_id: &str,
    clock: &TenantBusinessClock,
    now: DateTime<Utc>,
) -> Result<(), BusinessClockError> {
    let row: Option<(i64, String, Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT tls.version, tls.country_code, tls.timezone_override, cc.default_timezone
             FROM tenant_locale_settings tls
             LEFT JOIN country_catalog cc ON cc.code = tls.country_code
             WHERE tls.tenant_id = ?1
             LIMIT 1",
            params![tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let fallback = fallback_locale();
    let (current_version, current_country, current_tz) = match row {
        Some((version, country, tz_override, Some(default_tz))) => {
            (version, country, tz_override.unwrap_or(default_tz))
        }
        Some((version, _, _, None)) => (version, fallback.country_code, fallback.timezone),
        None => (0, fallback.country_code, fallback.timezone),
    };

    if current_version != clock.locale_version
        || current_country != clock.country_code
        || current_tz != clock.timezone
    {
        return Err(BusinessClockError::StaleLocale);
    }

    let Some(current_business_date) = calendar_day_in_timezone(now, &current_tz) else {
        return Err(BusinessClockError::InvalidTimezone);
    };
    if current_business_date != clock.business_date {
        return Err(BusinessClockError::StaleBusinessDate);
    }
    Ok(())
}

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

pub(crate) fn fallback_locale() -> ResolvedLocale {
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

#[derive(Debug)]
pub enum TenantLocaleWriteError {
    NotFound(&'static str),
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
    },
    StaleVersion {
        expected_version: i64,
    },
    Db(DbError),
}

impl From<DbError> for TenantLocaleWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for TenantLocaleWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone)]
pub struct UpdateTenantLocaleInput {
    pub version: Option<i64>,
    pub country_code: String,
    pub locale_override: Option<Option<String>>,
    pub currency_override: Option<Option<String>>,
    pub timezone_override: Option<Option<String>>,
    pub first_day_of_week_override: Option<Option<i64>>,
}

fn canonical_systemv_time_zone(raw: &str) -> Option<&'static str> {
    match raw.to_ascii_uppercase().as_str() {
        "SYSTEMV/AST4" => Some("SystemV/AST4"),
        "SYSTEMV/CST6" => Some("SystemV/CST6"),
        "SYSTEMV/EST5" => Some("SystemV/EST5"),
        "SYSTEMV/HST10" => Some("SystemV/HST10"),
        "SYSTEMV/MST7" => Some("SystemV/MST7"),
        "SYSTEMV/PST8" => Some("SystemV/PST8"),
        "SYSTEMV/YST9" => Some("SystemV/YST9"),
        _ => None,
    }
}

/// Maps `chrono_tz` zone names to the canonical ID returned by Node/ICU
/// `Intl.DateTimeFormat('en', { timeZone }).resolvedOptions().timeZone`.
fn icu_canonical_iana_name(name: &str) -> &str {
    match name {
        "Africa/Asmara" => "Africa/Asmera",
        "Africa/Timbuktu" => "Africa/Bamako",
        "America/Argentina/Buenos_Aires" => "America/Buenos_Aires",
        "America/Argentina/Catamarca" | "America/Argentina/ComodRivadavia" => "America/Catamarca",
        "America/Argentina/Cordoba" | "America/Rosario" => "America/Cordoba",
        "America/Argentina/Jujuy" => "America/Jujuy",
        "America/Argentina/Mendoza" => "America/Mendoza",
        "America/Atikokan" => "America/Coral_Harbour",
        "America/Atka" | "US/Aleutian" => "America/Adak",
        "America/Ensenada" | "America/Santa_Isabel" | "Mexico/BajaNorte" => "America/Tijuana",
        "America/Fort_Wayne" | "America/Indiana/Indianapolis" | "US/East-Indiana" => {
            "America/Indianapolis"
        }
        "America/Kentucky/Louisville" => "America/Louisville",
        "America/Knox_IN" | "US/Indiana-Starke" => "America/Indiana/Knox",
        "America/Montreal" | "America/Nipigon" | "America/Thunder_Bay" | "Canada/Eastern" => {
            "America/Toronto"
        }
        "America/Nuuk" => "America/Godthab",
        "America/Pangnirtung" => "America/Iqaluit",
        "America/Porto_Acre" | "Brazil/Acre" => "America/Rio_Branco",
        "America/Rainy_River" | "Canada/Central" => "America/Winnipeg",
        "America/Shiprock" | "Navajo" | "US/Mountain" => "America/Denver",
        "America/Virgin" => "America/St_Thomas",
        "America/Yellowknife" | "Canada/Mountain" => "America/Edmonton",
        "Antarctica/South_Pole" => "Antarctica/McMurdo",
        "Asia/Ashkhabad" => "Asia/Ashgabat",
        "Asia/Choibalsan" | "Asia/Ulan_Bator" => "Asia/Ulaanbaatar",
        "Asia/Chongqing" | "Asia/Chungking" | "Asia/Harbin" | "PRC" => "Asia/Shanghai",
        "Asia/Dacca" => "Asia/Dhaka",
        "Asia/Ho_Chi_Minh" => "Asia/Saigon",
        "Asia/Istanbul" | "Turkey" => "Europe/Istanbul",
        "Asia/Kashgar" => "Asia/Urumqi",
        "Asia/Kathmandu" => "Asia/Katmandu",
        "Asia/Kolkata" => "Asia/Calcutta",
        "Asia/Macao" => "Asia/Macau",
        "Asia/Tel_Aviv" | "Israel" => "Asia/Jerusalem",
        "Asia/Thimbu" => "Asia/Thimphu",
        "Asia/Ujung_Pandang" => "Asia/Makassar",
        "Asia/Yangon" => "Asia/Rangoon",
        "Atlantic/Faroe" => "Atlantic/Faeroe",
        "Atlantic/Jan_Mayen" => "Arctic/Longyearbyen",
        "Australia/ACT" | "Australia/Canberra" | "Australia/NSW" => "Australia/Sydney",
        "Australia/Currie" | "Australia/Tasmania" => "Australia/Hobart",
        "Australia/LHI" => "Australia/Lord_Howe",
        "Australia/North" => "Australia/Darwin",
        "Australia/Queensland" => "Australia/Brisbane",
        "Australia/South" => "Australia/Adelaide",
        "Australia/Victoria" => "Australia/Melbourne",
        "Australia/West" => "Australia/Perth",
        "Australia/Yancowinna" => "Australia/Broken_Hill",
        "Brazil/DeNoronha" => "America/Noronha",
        "Brazil/East" => "America/Sao_Paulo",
        "Brazil/West" => "America/Manaus",
        "Canada/Atlantic" => "America/Halifax",
        "Canada/Newfoundland" => "America/St_Johns",
        "Canada/Pacific" => "America/Vancouver",
        "Canada/Saskatchewan" => "America/Regina",
        "Canada/Yukon" => "America/Whitehorse",
        "CET" | "MET" => "Europe/Brussels",
        "Chile/Continental" => "America/Santiago",
        "Chile/EasterIsland" => "Pacific/Easter",
        "Cuba" => "America/Havana",
        "EET" => "Europe/Athens",
        "Egypt" => "Africa/Cairo",
        "Eire" => "Europe/Dublin",
        "EST" => "America/Panama",
        "Etc/GMT" | "Etc/GMT-0" | "Etc/GMT+0" | "Etc/GMT0" | "Etc/Greenwich" | "Etc/UCT"
        | "Etc/Universal" | "Etc/UTC" | "Etc/Zulu" | "GMT" | "GMT-0" | "GMT+0" | "GMT0"
        | "Greenwich" | "UCT" | "Universal" | "Zulu" => "UTC",
        "Europe/Belfast" | "GB" | "GB-Eire" => "Europe/London",
        "Europe/Kyiv" | "Europe/Uzhgorod" | "Europe/Zaporozhye" => "Europe/Kiev",
        "Europe/Nicosia" => "Asia/Nicosia",
        "Europe/Tiraspol" => "Europe/Chisinau",
        "Hongkong" => "Asia/Hong_Kong",
        "HST" | "Pacific/Johnston" | "US/Hawaii" => "Pacific/Honolulu",
        "Iceland" => "Atlantic/Reykjavik",
        "Iran" => "Asia/Tehran",
        "Jamaica" => "America/Jamaica",
        "Japan" => "Asia/Tokyo",
        "Kwajalein" => "Pacific/Kwajalein",
        "Libya" => "Africa/Tripoli",
        "Mexico/BajaSur" => "America/Mazatlan",
        "Mexico/General" => "America/Mexico_City",
        "MST" | "US/Arizona" => "America/Phoenix",
        "NZ" => "Pacific/Auckland",
        "NZ-CHAT" => "Pacific/Chatham",
        "Pacific/Chuuk" | "Pacific/Yap" => "Pacific/Truk",
        "Pacific/Kanton" => "Pacific/Enderbury",
        "Pacific/Pohnpei" => "Pacific/Ponape",
        "Pacific/Samoa" | "US/Samoa" => "Pacific/Pago_Pago",
        "Poland" => "Europe/Warsaw",
        "Portugal" | "WET" => "Europe/Lisbon",
        "ROC" => "Asia/Taipei",
        "ROK" => "Asia/Seoul",
        "Singapore" => "Asia/Singapore",
        "US/Alaska" => "America/Anchorage",
        "US/Central" => "America/Chicago",
        "US/Eastern" => "America/New_York",
        "US/Michigan" => "America/Detroit",
        "US/Pacific" => "America/Los_Angeles",
        "W-SU" => "Europe/Moscow",
        other => other,
    }
}

/// Resolves an IANA time zone name (case-insensitive, including ICU aliases)
/// to the canonical spelling returned by JS `Intl.DateTimeFormat`, rejecting
/// bare numeric offsets like `+05:00` or `-05:00`.
pub fn canonical_time_zone(tz: &str) -> Option<String> {
    if tz.starts_with('+') || tz.starts_with('-') {
        return None;
    }
    if let Some(sysv) = canonical_systemv_time_zone(tz) {
        return Some(sysv.to_string());
    }
    let parsed = crate::dashboard::parse_supported_timezone(tz)?;
    Some(icu_canonical_iana_name(parsed.name()).to_string())
}

pub fn update_tenant_locale_tx(
    tx: &rusqlite::Transaction<'_>,
    tenant_id: &str,
    input: &UpdateTenantLocaleInput,
) -> Result<ResolvedLocale, TenantLocaleWriteError> {
    let default_currency_code: Option<String> = tx
        .query_row(
            "SELECT default_currency_code FROM country_catalog WHERE code = ?1 LIMIT 1",
            params![input.country_code],
            |r| r.get(0),
        )
        .optional()?;
    let Some(default_currency_code) = default_currency_code else {
        return Err(TenantLocaleWriteError::BadRequest {
            error_code: None,
            message: format!("Country code {} is not in the catalog", input.country_code),
        });
    };

    if let Some(Some(ref curr)) = input.currency_override {
        let found: Option<String> = tx
            .query_row(
                "SELECT code FROM currency_catalog WHERE code = ?1 LIMIT 1",
                params![curr],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(TenantLocaleWriteError::BadRequest {
                error_code: None,
                message: format!("Currency code {curr} is not in the catalog"),
            });
        }
    }

    let resolved_tz_override: Option<Option<String>> = match &input.timezone_override {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw_tz)) => match canonical_time_zone(raw_tz) {
            Some(canon) => Some(Some(canon)),
            None => {
                return Err(TenantLocaleWriteError::BadRequest {
                    error_code: Some("TENANT_TIMEZONE_INVALID"),
                    message: "Choose a supported IANA time zone or clear the override in Company settings.".to_string(),
                });
            }
        },
    };

    struct ExistingLocale {
        locale_override: Option<String>,
        currency_override: Option<String>,
        timezone_override: Option<String>,
        first_day_of_week_override: Option<i64>,
        version: i64,
    }
    let current = tx
        .query_row(
            "SELECT locale_override, currency_override, timezone_override,
                    first_day_of_week_override, version
             FROM tenant_locale_settings WHERE tenant_id = ?1 LIMIT 1",
            params![tenant_id],
            |r| {
                Ok(ExistingLocale {
                    locale_override: r.get(0)?,
                    currency_override: r.get(1)?,
                    timezone_override: r.get(2)?,
                    first_day_of_week_override: r.get(3)?,
                    version: r.get(4)?,
                })
            },
        )
        .optional()?;

    let next_currency_override = match (&current, &input.currency_override) {
        (Some(cur), None) => cur.currency_override.clone(),
        (_, Some(opt)) => opt.clone(),
        (None, None) => None,
    };
    let effective_currency = next_currency_override
        .as_deref()
        .unwrap_or(&default_currency_code);

    let now = crate::now_iso_utc();
    if let Some(existing) = current {
        let expected_version = input.version.unwrap_or(existing.version);
        let next_locale = match &input.locale_override {
            None => existing.locale_override,
            Some(v) => v.clone(),
        };
        let next_tz = match resolved_tz_override {
            None => existing.timezone_override,
            Some(v) => v,
        };
        let next_fdow = match input.first_day_of_week_override {
            None => existing.first_day_of_week_override,
            Some(v) => v,
        };
        let changes = tx.execute(
            "UPDATE tenant_locale_settings
             SET country_code = ?1,
                 locale_override = ?2,
                 currency_override = ?3,
                 timezone_override = ?4,
                 first_day_of_week_override = ?5,
                 version = ?6,
                 updated_at = ?7
             WHERE tenant_id = ?8 AND version = ?9",
            params![
                input.country_code,
                next_locale,
                next_currency_override,
                next_tz,
                next_fdow,
                expected_version + 1,
                now,
                tenant_id,
                expected_version,
            ],
        )?;
        if changes == 0 {
            return Err(TenantLocaleWriteError::StaleVersion { expected_version });
        }
    } else {
        let expected_version = input.version.unwrap_or(0);
        let locale_val = input.locale_override.clone().flatten();
        let currency_val = input.currency_override.clone().flatten();
        let tz_val = resolved_tz_override.flatten();
        let fdow_val = input.first_day_of_week_override.flatten();
        let changes = tx.execute(
            "INSERT OR IGNORE INTO tenant_locale_settings (
                tenant_id, country_code, locale_override, currency_override,
                timezone_override, first_day_of_week_override, version, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                tenant_id,
                input.country_code,
                locale_val,
                currency_val,
                tz_val,
                fdow_val,
                expected_version + 1,
                now,
            ],
        )?;
        if changes == 0 {
            return Err(TenantLocaleWriteError::StaleVersion { expected_version });
        }
    }

    let tenant_changes = tx.execute(
        "UPDATE tenants SET default_currency_code = ?1, updated_at = ?2 WHERE id = ?3",
        params![effective_currency, now, tenant_id],
    )?;
    if tenant_changes != 1 {
        return Err(TenantLocaleWriteError::NotFound("Tenant not found"));
    }

    Ok(resolve_tenant_locale(tx, tenant_id)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonicalizes_iana_timezones_and_rejects_offsets() {
        for (input, expected) in [
            ("america/bogota", "America/Bogota"),
            ("America/Bogota", "America/Bogota"),
            ("America/Buenos_Aires", "America/Buenos_Aires"),
            ("America/Argentina/Buenos_Aires", "America/Buenos_Aires"),
            ("Asia/Calcutta", "Asia/Calcutta"),
            ("Asia/Kolkata", "Asia/Calcutta"),
            ("Europe/Kiev", "Europe/Kiev"),
            ("Europe/Kyiv", "Europe/Kiev"),
            ("America/Indianapolis", "America/Indianapolis"),
            ("America/Indiana/Indianapolis", "America/Indianapolis"),
            ("US/Eastern", "America/New_York"),
            ("us/pacific-new", "America/Los_Angeles"),
            ("UTC", "UTC"),
            ("Etc/UTC", "UTC"),
            ("Etc/GMT", "UTC"),
            ("GMT", "UTC"),
            ("Zulu", "UTC"),
            ("Mexico/General", "America/Mexico_City"),
            ("Brazil/East", "America/Sao_Paulo"),
            ("Chile/Continental", "America/Santiago"),
            ("EST", "America/Panama"),
            ("CET", "Europe/Brussels"),
            ("AGT", "America/Buenos_Aires"),
            ("IST", "Asia/Calcutta"),
            ("VST", "Asia/Saigon"),
            ("systemv/est5", "SystemV/EST5"),
        ] {
            let resolved = canonical_time_zone(input);
            assert_eq!(resolved.as_deref(), Some(expected), "input={input}");
            assert!(
                crate::dashboard::parse_supported_timezone(expected).is_some(),
                "canonical output {expected} must remain parseable"
            );
        }
        assert_eq!(canonical_time_zone("+05:00"), None);
        assert_eq!(canonical_time_zone("-05:00"), None);
        assert_eq!(canonical_time_zone("Mars/Olympus"), None);
    }

    #[test]
    fn every_chrono_tz_canonical_output_round_trips_through_parser() {
        for tz in chrono_tz::TZ_VARIANTS {
            let canon = canonical_time_zone(tz.name()).expect("every chrono_tz variant resolves");
            assert!(
                crate::dashboard::parse_supported_timezone(&canon).is_some(),
                "canonical {canon} from {} must parse",
                tz.name()
            );
            assert_eq!(
                canonical_time_zone(&canon).as_deref(),
                Some(canon.as_str()),
                "canonicalization must be idempotent for {canon}"
            );
        }
    }
}
