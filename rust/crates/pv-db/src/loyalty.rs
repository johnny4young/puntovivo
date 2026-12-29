//! Loyalty points ledger, tenant loyalty settings, and customer store-credit read
//! queries matching `services/loyalty.ts` and `services/store-credit.ts`.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::money::round_money;
use crate::{DbError, nanoid_21, now_iso_utc};

pub const TENANT_CURRENCY_FALLBACK: &str = "COP";
pub const MAX_POINTS_PER_UNIT: f64 = 100.0;
pub const MIN_VALUE_PER_POINT: f64 = 0.01;
pub const MAX_VALUE_PER_POINT: f64 = 1_000_000_000.0;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoyaltySettings {
    pub enabled: bool,
    pub points_per_unit: f64,
    pub redemption_enabled: bool,
    pub value_per_point: f64,
}

impl Default for LoyaltySettings {
    fn default() -> Self {
        Self {
            enabled: false,
            points_per_unit: 0.001,
            redemption_enabled: false,
            value_per_point: 1_000.0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct LoyaltySettingsPatch {
    pub enabled: Option<bool>,
    pub points_per_unit: Option<f64>,
    pub redemption_enabled: Option<bool>,
    pub value_per_point: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoyaltyMovementDto {
    pub id: String,
    pub sale_id: Option<String>,
    pub kind: String,
    pub points: i64,
    pub note: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreCreditMovementDto {
    pub id: String,
    pub sale_id: Option<String>,
    pub sale_return_id: Option<String>,
    pub kind: String,
    pub amount: f64,
    pub balance_after: f64,
    pub note: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerStoreCreditSnapshot {
    pub balance: f64,
    pub currency_code: String,
    pub movements: Vec<StoreCreditMovementDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LoyaltyRedemptionCapability {
    pub enabled: bool,
    pub value_per_point: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerLoyaltySnapshot {
    pub points: i64,
    pub movements: Vec<LoyaltyMovementDto>,
    pub store_credit: CustomerStoreCreditSnapshot,
    pub redemption: LoyaltyRedemptionCapability,
}

#[derive(Debug, Error)]
pub enum LoyaltyWriteError {
    #[error("{message}")]
    NotFound {
        error_code: &'static str,
        message: String,
        details: Value,
    },
    #[error("{message}")]
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Value,
    },
    #[error("{message}")]
    Conflict {
        error_code: &'static str,
        message: String,
    },
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for LoyaltyWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

pub fn is_valid_value_per_point(value: f64) -> bool {
    value.is_finite() && (MIN_VALUE_PER_POINT..=MAX_VALUE_PER_POINT).contains(&value)
}

fn normalize_points_per_unit(raw: Option<f64>) -> f64 {
    match raw {
        Some(v) if v.is_finite() && v > 0.0 && v <= MAX_POINTS_PER_UNIT => v,
        _ => LoyaltySettings::default().points_per_unit,
    }
}

fn normalize_value_per_point(raw: Option<f64>) -> f64 {
    match raw {
        Some(v) if is_valid_value_per_point(v) => round_money(v),
        _ => LoyaltySettings::default().value_per_point,
    }
}

pub fn parse_loyalty_settings(raw_settings: Option<&Value>) -> LoyaltySettings {
    let loyalty = raw_settings
        .and_then(|v| v.get("loyalty"))
        .and_then(Value::as_object);
    let Some(obj) = loyalty else {
        return LoyaltySettings::default();
    };
    LoyaltySettings {
        enabled: obj.get("enabled").and_then(Value::as_bool).unwrap_or(false),
        points_per_unit: normalize_points_per_unit(
            obj.get("pointsPerUnit").and_then(Value::as_f64),
        ),
        redemption_enabled: obj
            .get("redemptionEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        value_per_point: normalize_value_per_point(
            obj.get("valuePerPoint").and_then(Value::as_f64),
        ),
    }
}

pub fn resolve_tenant_currency(conn: &Connection, tenant_id: &str) -> Result<String, DbError> {
    let mut stmt =
        conn.prepare_cached("SELECT default_currency_code FROM tenants WHERE id = ?1 LIMIT 1")?;
    let code: Option<String> = stmt
        .query_row(params![tenant_id], |r| r.get(0))
        .optional()?
        .flatten();
    Ok(code.unwrap_or_else(|| TENANT_CURRENCY_FALLBACK.to_string()))
}

pub fn resolve_loyalty_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<LoyaltySettings, DbError> {
    let mut stmt = conn.prepare_cached("SELECT settings FROM tenants WHERE id = ?1 LIMIT 1")?;
    let raw: Option<String> = stmt
        .query_row(params![tenant_id], |r| r.get(0))
        .optional()?
        .flatten();
    let parsed = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    Ok(parse_loyalty_settings(parsed.as_ref()))
}

pub fn write_loyalty_settings_tx(
    conn: &mut Connection,
    tenant_id: &str,
    patch: &LoyaltySettingsPatch,
) -> Result<LoyaltySettings, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let raw: Option<String> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let parsed = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    let current = parse_loyalty_settings(parsed.as_ref());

    if patch.enabled.is_none()
        && patch.points_per_unit.is_none()
        && patch.redemption_enabled.is_none()
        && patch.value_per_point.is_none()
    {
        tx.commit()?;
        return Ok(current);
    }

    let next = LoyaltySettings {
        enabled: patch.enabled.unwrap_or(current.enabled),
        points_per_unit: patch
            .points_per_unit
            .map(|v| normalize_points_per_unit(Some(v)))
            .unwrap_or(current.points_per_unit),
        redemption_enabled: patch
            .redemption_enabled
            .unwrap_or(current.redemption_enabled),
        value_per_point: patch
            .value_per_point
            .map(|v| normalize_value_per_point(Some(v)))
            .unwrap_or(current.value_per_point),
    };

    let mut map: Map<String, Value> = match parsed {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    map.insert(
        "loyalty".to_string(),
        serde_json::to_value(&next).unwrap_or_else(|_| json!({})),
    );
    let serialized = Value::Object(map).to_string();
    let now = now_iso_utc();

    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![serialized, now, tenant_id],
    )?;
    tx.commit()?;
    Ok(next)
}

pub fn get_loyalty_for_customer(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
    limit: i64,
) -> Result<CustomerLoyaltySnapshot, DbError> {
    let currency_code = resolve_tenant_currency(conn, tenant_id)?;
    let settings = resolve_loyalty_settings(conn, tenant_id)?;

    let mut acct_stmt = conn.prepare_cached(
        "SELECT id, points FROM loyalty_accounts
         WHERE tenant_id = ?1 AND customer_id = ?2
         LIMIT 1",
    )?;
    let account: Option<(String, i64)> = acct_stmt
        .query_row(params![tenant_id, customer_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;

    let (points, movements) = if let Some((account_id, pts)) = account {
        let mut mv_stmt = conn.prepare_cached(
            "SELECT id, sale_id, kind, points, note, created_at
             FROM loyalty_movements
             WHERE tenant_id = ?1 AND account_id = ?2
             ORDER BY created_at DESC
             LIMIT ?3",
        )?;
        let rows = mv_stmt
            .query_map(params![tenant_id, account_id, limit], |r| {
                Ok(LoyaltyMovementDto {
                    id: r.get(0)?,
                    sale_id: r.get(1)?,
                    kind: r.get(2)?,
                    points: r.get(3)?,
                    note: r.get(4)?,
                    created_at: r.get(5)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        (pts, rows)
    } else {
        (0, Vec::new())
    };

    let mut sc_acct_stmt = conn.prepare_cached(
        "SELECT id, balance, currency_code
         FROM store_credit_accounts
         WHERE tenant_id = ?1 AND customer_id = ?2 AND currency_code = ?3
         LIMIT 1",
    )?;
    let sc_account: Option<(String, f64, String)> = sc_acct_stmt
        .query_row(params![tenant_id, customer_id, currency_code], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })
        .optional()?;

    let store_credit = if let Some((sc_id, balance, acct_currency)) = sc_account {
        let mut sc_mv_stmt = conn.prepare_cached(
            "SELECT id, sale_id, sale_return_id, kind, amount, balance_after, note, created_at
             FROM store_credit_movements
             WHERE tenant_id = ?1 AND account_id = ?2
             ORDER BY created_at DESC, id DESC
             LIMIT ?3",
        )?;
        let sc_rows = sc_mv_stmt
            .query_map(params![tenant_id, sc_id, limit], |r| {
                Ok(StoreCreditMovementDto {
                    id: r.get(0)?,
                    sale_id: r.get(1)?,
                    sale_return_id: r.get(2)?,
                    kind: r.get(3)?,
                    amount: r.get(4)?,
                    balance_after: r.get(5)?,
                    note: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        CustomerStoreCreditSnapshot {
            balance,
            currency_code: acct_currency,
            movements: sc_rows,
        }
    } else {
        CustomerStoreCreditSnapshot {
            balance: 0.0,
            currency_code,
            movements: Vec::new(),
        }
    };

    Ok(CustomerLoyaltySnapshot {
        points,
        movements,
        store_credit,
        redemption: LoyaltyRedemptionCapability {
            enabled: settings.enabled && settings.redemption_enabled,
            value_per_point: settings.value_per_point,
        },
    })
}

pub fn adjust_loyalty_points_tx(
    conn: &mut Connection,
    tenant_id: &str,
    customer_id: &str,
    actor_id: &str,
    points: i64,
    note: &str,
) -> Result<i64, LoyaltyWriteError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let existing: Option<(String, i64)> = tx
        .query_row(
            "SELECT id, points FROM loyalty_accounts
             WHERE tenant_id = ?1 AND customer_id = ?2
             LIMIT 1",
            params![tenant_id, customer_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let (account_id, current_points) = if let Some(pair) = existing {
        pair
    } else {
        let customer_exists: Option<String> = tx
            .query_row(
                "SELECT id FROM customers WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![tenant_id, customer_id],
                |r| r.get(0),
            )
            .optional()?;
        if customer_exists.is_none() {
            return Err(LoyaltyWriteError::NotFound {
                error_code: "LOYALTY_CUSTOMER_NOT_FOUND",
                message: "Customer not found for this tenant".to_string(),
                details: json!({ "customerId": customer_id }),
            });
        }
        let new_id = nanoid_21();
        tx.execute(
            "INSERT OR IGNORE INTO loyalty_accounts (id, tenant_id, customer_id, points, created_at, updated_at)
             VALUES (?1, ?2, ?3, 0, ?4, ?4)",
            params![new_id, tenant_id, customer_id, now],
        )?;
        let fetched: Option<(String, i64)> = tx
            .query_row(
                "SELECT id, points FROM loyalty_accounts
                 WHERE tenant_id = ?1 AND customer_id = ?2
                 LIMIT 1",
                params![tenant_id, customer_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some(pair) = fetched else {
            return Err(LoyaltyWriteError::NotFound {
                error_code: "LOYALTY_CUSTOMER_NOT_FOUND",
                message: "Customer not found for this tenant".to_string(),
                details: json!({ "customerId": customer_id }),
            });
        };
        pair
    };

    let Some(next_points) = current_points.checked_add(points) else {
        return Err(LoyaltyWriteError::BadRequest {
            error_code: "LOYALTY_INVALID_ADJUSTMENT",
            message: "The points adjustment is out of range".to_string(),
            details: json!({
                "customerId": customer_id,
                "balance": current_points,
                "points": points,
            }),
        });
    };
    if next_points < 0 {
        return Err(LoyaltyWriteError::BadRequest {
            error_code: "LOYALTY_INSUFFICIENT_POINTS",
            message: "The adjustment would leave a negative balance".to_string(),
            details: json!({
                "customerId": customer_id,
                "balance": current_points,
                "points": points,
            }),
        });
    }

    let required_balance = if points < 0 {
        let Some(abs_points) = points.checked_abs() else {
            return Err(LoyaltyWriteError::BadRequest {
                error_code: "LOYALTY_INVALID_ADJUSTMENT",
                message: "The points adjustment is out of range".to_string(),
                details: json!({
                    "customerId": customer_id,
                    "balance": current_points,
                    "points": points,
                }),
            });
        };
        Some(abs_points)
    } else {
        None
    };

    let movement_id = nanoid_21();
    tx.execute(
        "INSERT INTO loyalty_movements (
            id, tenant_id, account_id, sale_id, sale_return_id, sale_payment_id,
            source_movement_id, kind, points, rate_at_earn, value_per_point,
            money_amount, currency_code, note, created_by, created_at
         ) VALUES (?1, ?2, ?3, NULL, NULL, NULL, NULL, 'adjust', ?4, NULL, NULL, NULL, NULL, ?5, ?6, ?7)",
        params![movement_id, tenant_id, account_id, points, note, actor_id, now],
    )?;

    let updated = if let Some(abs_points) = required_balance {
        tx.execute(
            "UPDATE loyalty_accounts
             SET points = points + ?1, updated_at = ?2
             WHERE id = ?3 AND tenant_id = ?4 AND points >= ?5",
            params![points, now, account_id, tenant_id, abs_points],
        )?
    } else {
        tx.execute(
            "UPDATE loyalty_accounts
             SET points = points + ?1, updated_at = ?2
             WHERE id = ?3 AND tenant_id = ?4",
            params![points, now, account_id, tenant_id],
        )?
    };
    if updated != 1 {
        return Err(LoyaltyWriteError::Conflict {
            error_code: "LOYALTY_INSUFFICIENT_POINTS",
            message: "The customer does not have enough points for this operation".to_string(),
        });
    }

    tx.commit()?;
    Ok(next_points)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_loyalty_settings_with_bounds() {
        let s = parse_loyalty_settings(Some(&json!({
            "loyalty": {
                "enabled": true,
                "pointsPerUnit": 0.01,
                "redemptionEnabled": true,
                "valuePerPoint": 12.346
            }
        })));
        assert!(s.enabled);
        assert!(s.redemption_enabled);
        assert_eq!(s.points_per_unit, 0.01);
        assert_eq!(s.value_per_point, 12.35);

        let fallback = parse_loyalty_settings(Some(&json!({
            "loyalty": { "valuePerPoint": 0.001, "pointsPerUnit": -5 }
        })));
        assert_eq!(fallback, LoyaltySettings::default());
    }
}
