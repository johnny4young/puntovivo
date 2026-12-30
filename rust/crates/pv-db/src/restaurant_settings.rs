//! Per-tenant restaurant settings (`tenants.settings.restaurant`) mirroring
//! `packages/server/src/services/restaurant/settings.ts`.

use rusqlite::{Connection, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::companies::read_tenant_settings_json;
use crate::{DbError, now_iso_utc};

pub const DEFAULT_SERVICE_CHARGE_RATE: f64 = 0.0;
pub const SERVICE_CHARGE_RATE_MAX: f64 = 30.0;

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantSettingsDto {
    pub service_charge_rate: f64,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestaurantSettingsResponse {
    pub service_charge_rate: f64,
    pub defaults: RestaurantSettingsDto,
    pub max_rate: f64,
}

fn normalize_rate(raw: Option<&Value>) -> f64 {
    match raw.and_then(Value::as_f64) {
        Some(v) if v.is_finite() && v >= 0.0 => v.min(SERVICE_CHARGE_RATE_MAX),
        _ => DEFAULT_SERVICE_CHARGE_RATE,
    }
}

pub fn resolve_restaurant_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<RestaurantSettingsDto, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let rate = normalize_rate(
        settings
            .get("restaurant")
            .and_then(|r| r.get("serviceChargeRate")),
    );
    Ok(RestaurantSettingsDto {
        service_charge_rate: rate,
    })
}

pub fn get_restaurant_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<RestaurantSettingsResponse, DbError> {
    let resolved = resolve_restaurant_settings(conn, tenant_id)?;
    Ok(RestaurantSettingsResponse {
        service_charge_rate: resolved.service_charge_rate,
        defaults: RestaurantSettingsDto {
            service_charge_rate: DEFAULT_SERVICE_CHARGE_RATE,
        },
        max_rate: SERVICE_CHARGE_RATE_MAX,
    })
}

pub fn write_restaurant_settings_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    service_charge_rate: Option<f64>,
) -> Result<RestaurantSettingsDto, DbError> {
    let current = resolve_restaurant_settings(tx, tenant_id)?;
    let next_rate = match service_charge_rate {
        Some(v) if v.is_finite() && v >= 0.0 => v.min(SERVICE_CHARGE_RATE_MAX),
        Some(_) => DEFAULT_SERVICE_CHARGE_RATE,
        None => current.service_charge_rate,
    };

    let mut settings = read_tenant_settings_json(tx, tenant_id)?;
    if !settings.is_object() {
        settings = json!({});
    }
    if let Some(obj) = settings.as_object_mut() {
        obj.insert(
            "restaurant".to_string(),
            json!({ "serviceChargeRate": next_rate }),
        );
    }
    let now = now_iso_utc();
    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![settings.to_string(), now, tenant_id],
    )?;

    Ok(RestaurantSettingsDto {
        service_charge_rate: next_rate,
    })
}
