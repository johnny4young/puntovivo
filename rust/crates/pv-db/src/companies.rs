//! Company profile, pricing settings, setup acknowledgement, and discount settings.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{DbError, now_iso_utc};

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
    Ok(raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_else(|| json!({})))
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
}
