//! Company profile, pricing settings, setup acknowledgement, and discount settings.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug)]
pub enum CompanyWriteError {
    NotFound(&'static str),
    Db(DbError),
}

impl From<DbError> for CompanyWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for CompanyWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

const BLOCKED_URL_PREFIXES: &[&str] = &[
    "javascript:",
    "data:text/html",
    "data:application/xhtml",
    "data:application/javascript",
    "vbscript:",
    "file:",
    "about:",
];

pub fn is_url_scheme_blocked(raw: &str) -> bool {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        return false;
    }
    let resolved = url::Url::parse(&trimmed)
        .map(|u| u.as_str().to_ascii_lowercase())
        .unwrap_or(trimmed);
    BLOCKED_URL_PREFIXES
        .iter()
        .any(|prefix| resolved.starts_with(prefix))
}

// ============================================================================
// Companies & Tenant Settings
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompanyCurrentDto {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub tax_id: Option<String>,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub logo_id: Option<String>,
    pub logo_url: Option<String>,
    pub logo_name: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub telemetry_opt_in: bool,
}

pub(crate) fn read_tenant_settings_json(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Value, DbError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    parse_tenant_settings(raw.as_deref())
}

/// Malformed settings are an error: a caller that writes them back would erase the rest.
pub(crate) fn parse_tenant_settings(raw: Option<&str>) -> Result<Value, DbError> {
    raw.map_or_else(
        || Ok(json!({})),
        |s| serde_json::from_str(s).map_err(DbError::InvalidTenantSettings),
    )
}

/// Mirrors `isDianFlagOn` in `services/fiscal/orchestrator/helpers.ts`.
pub(crate) fn is_dian_flag_on(settings: &Map<String, Value>) -> bool {
    let flag = settings
        .get("fiscal_dian_enabled")
        .filter(|v| !v.is_null())
        .or_else(|| settings.get("fiscalDianEnabled"));
    match flag {
        Some(Value::Bool(true)) => true,
        Some(Value::String(s)) if s == "true" => true,
        Some(Value::Number(n)) if n.as_i64() == Some(1) || n.as_f64() == Some(1.0) => true,
        _ => false,
    }
}

/// True when the DIAN flag or any `fiscal.<country>.enabled` is on.
pub(crate) fn has_any_fiscal_enabled(settings: &Value) -> bool {
    if settings.as_object().is_some_and(is_dian_flag_on) {
        return true;
    }
    if let Some(fiscal) = settings.get("fiscal").and_then(Value::as_object) {
        for val in fiscal.values() {
            if val
                .as_object()
                .and_then(|o| o.get("enabled"))
                .and_then(Value::as_bool)
                == Some(true)
            {
                return true;
            }
        }
    }
    false
}

pub fn get_current_company(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Option<CompanyCurrentDto>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT c.id, c.tenant_id, c.name, c.tax_id, c.address, c.phone, c.email,
                c.logo_id, c.logo_url, l.name, c.created_at, c.updated_at
         FROM companies c
         LEFT JOIN logos l ON c.logo_id = l.id
         WHERE c.tenant_id = ?1
         LIMIT 1",
    )?;
    let row = stmt
        .query_row(params![tenant_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
                r.get::<_, Option<String>>(9)?,
                r.get::<_, String>(10)?,
                r.get::<_, String>(11)?,
            ))
        })
        .optional()?;
    let Some((
        id,
        tid,
        name,
        tax_id,
        address,
        phone,
        email,
        logo_id,
        logo_url,
        logo_name,
        created_at,
        updated_at,
    )) = row
    else {
        return Ok(None);
    };
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let telemetry_opt_in = settings.get("telemetryOptIn").and_then(Value::as_bool) == Some(true);
    Ok(Some(CompanyCurrentDto {
        id,
        tenant_id: tid,
        name,
        tax_id,
        address,
        phone,
        email,
        logo_id,
        logo_url,
        logo_name,
        created_at,
        updated_at,
        telemetry_opt_in,
    }))
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingSettingsDto {
    pub price_includes_tax: bool,
}

pub fn get_pricing_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<PricingSettingsDto, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let price_includes_tax = settings
        .get("pricing")
        .and_then(|p| p.get("priceIncludesTax"))
        .and_then(Value::as_bool)
        .unwrap_or(true);
    Ok(PricingSettingsDto { price_includes_tax })
}

pub fn acknowledge_setup(conn: &Connection, tenant_id: &str) -> Result<String, DbError> {
    let now = now_iso_utc();
    conn.execute(
        "UPDATE tenants
         SET settings = json_set(COALESCE(settings, '{}'), '$.setupAcknowledgedAt', ?1),
             updated_at = ?1
         WHERE id = ?2",
        params![now, tenant_id],
    )?;
    Ok(now)
}

// ============================================================================
// Discount Settings
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryDiscountTier {
    pub max_days: i64,
    pub pct: i64,
}

const DEFAULT_TIERS: &[ExpiryDiscountTier] = &[
    ExpiryDiscountTier {
        max_days: 7,
        pct: 30,
    },
    ExpiryDiscountTier {
        max_days: 15,
        pct: 20,
    },
    ExpiryDiscountTier {
        max_days: 30,
        pct: 10,
    },
];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscountSettingsBlock {
    pub expiry_tiers: Vec<ExpiryDiscountTier>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscountSettingsResponse {
    pub expiry_tiers: Vec<ExpiryDiscountTier>,
    pub defaults: DiscountSettingsBlock,
}

pub fn normalize_expiry_tiers(raw: Option<&Value>) -> Vec<ExpiryDiscountTier> {
    let Some(arr) = raw.and_then(Value::as_array) else {
        return DEFAULT_TIERS.to_vec();
    };
    let mut seen = HashSet::new();
    let mut valid = Vec::new();
    for entry in arr {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        let Some(max_days) = obj.get("maxDays").and_then(Value::as_i64) else {
            continue;
        };
        let Some(pct) = obj.get("pct").and_then(Value::as_i64) else {
            continue;
        };
        if !(1..=365).contains(&max_days) || !(1..=99).contains(&pct) {
            continue;
        }
        if seen.insert(max_days) {
            valid.push(ExpiryDiscountTier { max_days, pct });
        }
    }
    if valid.is_empty() {
        return DEFAULT_TIERS.to_vec();
    }
    valid.sort_by_key(|t| t.max_days);
    valid.truncate(5);
    valid
}

pub fn get_discount_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<DiscountSettingsResponse, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let tiers = normalize_expiry_tiers(settings.get("discount").and_then(|d| d.get("expiryTiers")));
    Ok(DiscountSettingsResponse {
        expiry_tiers: tiers,
        defaults: DiscountSettingsBlock {
            expiry_tiers: DEFAULT_TIERS.to_vec(),
        },
    })
}

pub fn update_discount_settings_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    expiry_tiers: Option<&[ExpiryDiscountTier]>,
) -> Result<Vec<ExpiryDiscountTier>, DbError> {
    let current = get_discount_settings(tx, tenant_id)?;
    let Some(raw_tiers) = expiry_tiers else {
        return Ok(current.expiry_tiers);
    };
    let raw_val = serde_json::to_value(raw_tiers).unwrap_or_else(|_| json!([]));
    let normalized = normalize_expiry_tiers(Some(&raw_val));

    let mut settings = read_tenant_settings_json(tx, tenant_id)?;
    if !settings.is_object() {
        settings = json!({});
    }
    if let Some(obj) = settings.as_object_mut() {
        obj.insert("discount".to_string(), json!({ "expiryTiers": normalized }));
    }
    let now = now_iso_utc();
    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![settings.to_string(), now, tenant_id],
    )?;
    Ok(normalized)
}

#[derive(Debug, Clone)]
pub struct UpsertCompanyInput {
    pub name: String,
    pub tax_id: Option<String>,
    pub address: Option<String>,
    pub phone: Option<String>,
    pub email: Option<String>,
    pub logo_id: Option<Option<String>>,
    pub logo_url: Option<String>,
}

fn resolve_logo_selection(
    conn: &Connection,
    tenant_id: &str,
    logo_id: Option<&Option<String>>,
) -> Result<Option<Option<(String, String)>>, CompanyWriteError> {
    match logo_id {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(lid)) => {
            let found: Option<(String, String)> = conn
                .query_row(
                    "SELECT id, image_url FROM logos WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                    params![lid, tenant_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some(pair) = found else {
                return Err(CompanyWriteError::NotFound("Selected logo was not found"));
            };
            Ok(Some(Some(pair)))
        }
    }
}

fn select_company_by_id_with_telemetry(
    conn: &Connection,
    tenant_id: &str,
    company_id: &str,
) -> Result<Option<CompanyCurrentDto>, DbError> {
    let row = conn
        .query_row(
            "SELECT c.id, c.tenant_id, c.name, c.tax_id, c.address, c.phone, c.email,
                    c.logo_id, c.logo_url, l.name, c.created_at, c.updated_at
             FROM companies c
             LEFT JOIN logos l ON c.logo_id = l.id
             WHERE c.id = ?1 AND c.tenant_id = ?2
             LIMIT 1",
            params![company_id, tenant_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, String>(10)?,
                    r.get::<_, String>(11)?,
                ))
            },
        )
        .optional()?;
    let Some((
        id,
        tid,
        name,
        tax_id,
        address,
        phone,
        email,
        logo_id,
        logo_url,
        logo_name,
        created_at,
        updated_at,
    )) = row
    else {
        return Ok(None);
    };
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let telemetry_opt_in = settings.get("telemetryOptIn").and_then(Value::as_bool) == Some(true);
    Ok(Some(CompanyCurrentDto {
        id,
        tenant_id: tid,
        name,
        tax_id,
        address,
        phone,
        email,
        logo_id,
        logo_url,
        logo_name,
        created_at,
        updated_at,
        telemetry_opt_in,
    }))
}

pub fn upsert_company_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &UpsertCompanyInput,
) -> Result<CompanyCurrentDto, CompanyWriteError> {
    let now = now_iso_utc();
    let existing: Option<(String, Option<String>, Option<String>)> = tx
        .query_row(
            "SELECT id, logo_id, logo_url FROM companies WHERE tenant_id = ?1 LIMIT 1",
            params![tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let resolved_logo = resolve_logo_selection(tx, tenant_id, input.logo_id.as_ref())?;

    if let Some((existing_id, existing_logo_id, existing_logo_url)) = existing {
        let next_logo_id = match &resolved_logo {
            None => existing_logo_id.clone(),
            Some(None) => None,
            Some(Some((lid, _))) => Some(lid.clone()),
        };
        let next_logo_url = match &resolved_logo {
            None => {
                if existing_logo_id.is_some() {
                    existing_logo_url
                } else {
                    input.logo_url.clone().or(existing_logo_url)
                }
            }
            Some(None) => input.logo_url.clone(),
            Some(Some((_, url))) => Some(url.clone()),
        };

        tx.execute(
            "UPDATE companies
             SET name = ?1, tax_id = ?2, address = ?3, phone = ?4, email = ?5,
                 logo_id = ?6, logo_url = ?7, updated_at = ?8
             WHERE id = ?9 AND tenant_id = ?10",
            params![
                input.name,
                input.tax_id,
                input.address,
                input.phone,
                input.email,
                next_logo_id,
                next_logo_url,
                now,
                existing_id,
                tenant_id,
            ],
        )?;

        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "companies",
                entity_id: &existing_id,
                operation: "update",
                data: &json!({
                    "id": existing_id,
                    "name": input.name,
                    "taxId": input.tax_id,
                    "address": input.address,
                    "phone": input.phone,
                    "email": input.email,
                    "logoId": next_logo_id,
                    "logoUrl": next_logo_url,
                    "updatedAt": now,
                }),
                device_id,
                idempotency_key: None,
                operation_id: None,
            },
        )?;

        return select_company_by_id_with_telemetry(tx, tenant_id, &existing_id)?
            .ok_or(CompanyWriteError::NotFound("Company not found"));
    }

    let id = nanoid_21();
    let logo_id = resolved_logo
        .as_ref()
        .and_then(|o| o.as_ref().map(|(lid, _)| lid.clone()));
    let logo_url = resolved_logo
        .as_ref()
        .and_then(|o| o.as_ref().map(|(_, u)| u.clone()))
        .or_else(|| input.logo_url.clone());

    tx.execute(
        "INSERT INTO companies (
            id, tenant_id, name, tax_id, address, phone, email, logo_id, logo_url, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
        params![
            id,
            tenant_id,
            input.name,
            input.tax_id,
            input.address,
            input.phone,
            input.email,
            logo_id,
            logo_url,
            now,
        ],
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "companies",
            entity_id: &id,
            operation: "create",
            data: &json!({
                "id": id,
                "name": input.name,
                "taxId": input.tax_id,
                "address": input.address,
                "phone": input.phone,
                "email": input.email,
                "logoId": logo_id,
                "logoUrl": logo_url,
            }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    select_company_by_id_with_telemetry(tx, tenant_id, &id)?
        .ok_or(CompanyWriteError::NotFound("Company not found"))
}

pub fn set_company_logo_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    logo_id: Option<&str>,
) -> Result<CompanyCurrentDto, CompanyWriteError> {
    let company_id: Option<String> = tx
        .query_row(
            "SELECT id FROM companies WHERE tenant_id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(company_id) = company_id else {
        return Err(CompanyWriteError::NotFound("Company not found"));
    };

    let selected = match logo_id {
        None => None,
        Some(lid) => {
            let pair: Option<(String, String)> = tx
                .query_row(
                    "SELECT id, image_url FROM logos WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                    params![lid, tenant_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some(pair) = pair else {
                return Err(CompanyWriteError::NotFound("Selected logo was not found"));
            };
            Some(pair)
        }
    };
    let next_logo_id = selected.as_ref().map(|(id, _)| id.as_str());
    let next_logo_url = selected.as_ref().map(|(_, u)| u.as_str());
    let now = now_iso_utc();

    tx.execute(
        "UPDATE companies SET logo_id = ?1, logo_url = ?2, updated_at = ?3
         WHERE id = ?4 AND tenant_id = ?5",
        params![next_logo_id, next_logo_url, now, company_id, tenant_id],
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "companies",
            entity_id: &company_id,
            operation: "update",
            data: &json!({
                "id": company_id,
                "logoId": next_logo_id,
                "logoUrl": next_logo_url,
                "updatedAt": now,
            }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    select_company_by_id_with_telemetry(tx, tenant_id, &company_id)?
        .ok_or(CompanyWriteError::NotFound("Company not found"))
}

pub fn update_price_includes_tax_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    price_includes_tax: bool,
) -> Result<String, DbError> {
    let before = get_pricing_settings(tx, tenant_id)?;
    let now = now_iso_utc();
    let mode_expr = if price_includes_tax {
        "json('true')"
    } else {
        "json('false')"
    };
    tx.execute(
        &format!(
            "UPDATE tenants
             SET settings = json_set(
                 json_set(
                     COALESCE(settings, '{{}}'),
                     '$.pricing',
                     COALESCE(json_extract(COALESCE(settings, '{{}}'), '$.pricing'), json('{{}}'))
                 ),
                 '$.pricing.priceIncludesTax',
                 {mode_expr}
             ),
             updated_at = ?1
             WHERE id = ?2"
        ),
        params![now, tenant_id],
    )?;

    let before_snap = json!({ "priceIncludesTax": before.price_includes_tax });
    let after_snap = json!({ "priceIncludesTax": price_includes_tax });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "pricing.tax_mode.updated",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: Some(&before_snap),
            after: Some(&after_snap),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(now)
}

pub fn update_telemetry_opt_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    opted_in: bool,
) -> Result<String, DbError> {
    let settings = read_tenant_settings_json(tx, tenant_id)?;
    let before = settings
        .get("telemetryOptIn")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let now = now_iso_utc();
    let opted_expr = if opted_in {
        "json('true')"
    } else {
        "json('false')"
    };
    tx.execute(
        &format!(
            "UPDATE tenants
             SET settings = json_set(COALESCE(settings, '{{}}'), '$.telemetryOptIn', {opted_expr}),
                 updated_at = ?1
             WHERE id = ?2"
        ),
        params![now, tenant_id],
    )?;

    let before_snap = json!({ "telemetryOptIn": before });
    let after_snap = json!({ "telemetryOptIn": opted_in });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "telemetry.opt_in.updated",
            resource_type: "tenant",
            resource_id: tenant_id,
            before: Some(&before_snap),
            after: Some(&after_snap),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: Some(&now),
        },
    )?;

    Ok(now)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_discount_expiry_tiers_with_dedup_sort_and_fallback() {
        assert_eq!(normalize_expiry_tiers(None), DEFAULT_TIERS.to_vec());
        assert_eq!(
            normalize_expiry_tiers(Some(&json!([]))),
            DEFAULT_TIERS.to_vec()
        );
        let custom = normalize_expiry_tiers(Some(&json!([
            { "maxDays": 14, "pct": 25 },
            { "maxDays": 3, "pct": 50 },
            { "maxDays": 14, "pct": 10 },
            { "maxDays": 0, "pct": 99 }
        ])));
        assert_eq!(
            custom,
            vec![
                ExpiryDiscountTier {
                    max_days: 3,
                    pct: 50
                },
                ExpiryDiscountTier {
                    max_days: 14,
                    pct: 25
                },
            ]
        );
    }

    #[test]
    fn dian_flag_falls_through_explicit_null_to_camel_case() {
        let settings = json!({ "fiscal_dian_enabled": null, "fiscalDianEnabled": true });
        assert!(is_dian_flag_on(settings.as_object().unwrap()));
        assert!(has_any_fiscal_enabled(&settings));
        assert!(!has_any_fiscal_enabled(
            &json!({ "fiscal_dian_enabled": null })
        ));
    }
}
