//! Loss-prevention policy settings, checkout & shift evaluations, and manager
//! alert feed/acknowledgement matching `packages/server/src/services/loss-prevention/*`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, FixedOffset, Utc};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use thiserror::Error;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::dashboard::parse_supported_timezone;
use crate::idempotency::{CommandIdentity, IdempotencyLookup, complete_command_in_tx};
use crate::locale::resolve_tenant_locale;
use crate::money::{is_unit_price_override, round_money};
use crate::{DbError, now_iso_utc};

pub const LOSS_PREVENTION_ALERT_KINDS: &[&str] = &[
    "max_discount",
    "after_hours_sale",
    "shift_refund_limit",
    "shift_void_limit",
    "no_sale_limit",
    "dual_approval_threshold",
];

pub const LOSS_PREVENTION_ALERT_ACTIONS: &[&str] = &[
    "sale_discount",
    "sale_after_hours",
    "sale_refund",
    "sale_void",
    "sale_discard",
    "cash_drawer_open",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AfterHoursPolicy {
    pub enabled: bool,
    pub blocked_from: String,
    pub blocked_until: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShiftValuePolicy {
    pub enabled: bool,
    pub max_count: i64,
    pub max_amount: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NoSalePolicy {
    pub enabled: bool,
    pub max_count: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ShiftPolicies {
    pub refunds: ShiftValuePolicy,
    pub voids: ShiftValuePolicy,
    pub no_sale: NoSalePolicy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DualApprovalPolicy {
    pub enabled: bool,
    pub threshold_amount: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WhatsAppHandoffPolicy {
    pub enabled: bool,
    pub recipient_phone: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AlertPolicy {
    pub whatsapp_handoff: WhatsAppHandoffPolicy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RolePolicy {
    pub max_discount_percent: f64,
    pub after_hours_sale: AfterHoursPolicy,
    pub shift: ShiftPolicies,
    pub dual_approval: DualApprovalPolicy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RolePolicies {
    pub cashier: RolePolicy,
    pub manager: RolePolicy,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LossPreventionSettings {
    pub version: u8,
    pub roles: RolePolicies,
    pub alerts: AlertPolicy,
}

impl Default for LossPreventionSettings {
    fn default() -> Self {
        let default_after_hours = AfterHoursPolicy {
            enabled: false,
            blocked_from: "22:00".to_string(),
            blocked_until: "06:00".to_string(),
        };
        let default_shift = ShiftPolicies {
            refunds: ShiftValuePolicy {
                enabled: false,
                max_count: 0,
                max_amount: 0.0,
            },
            voids: ShiftValuePolicy {
                enabled: false,
                max_count: 0,
                max_amount: 0.0,
            },
            no_sale: NoSalePolicy {
                enabled: false,
                max_count: 0,
            },
        };
        let default_dual = DualApprovalPolicy {
            enabled: false,
            threshold_amount: 0.0,
        };
        Self {
            version: 4,
            roles: RolePolicies {
                cashier: RolePolicy {
                    max_discount_percent: 0.0,
                    after_hours_sale: default_after_hours.clone(),
                    shift: default_shift.clone(),
                    dual_approval: default_dual.clone(),
                },
                manager: RolePolicy {
                    max_discount_percent: 100.0,
                    after_hours_sale: default_after_hours,
                    shift: default_shift,
                    dual_approval: default_dual,
                },
            },
            alerts: AlertPolicy {
                whatsapp_handoff: WhatsAppHandoffPolicy {
                    enabled: false,
                    recipient_phone: String::new(),
                },
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct CheckoutItemInput {
    pub product_id: String,
    pub unit_id: String,
    pub quantity: f64,
    pub unit_price: f64,
    pub discount: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LossPreventionAlertItemDto {
    pub id: String,
    pub kind: String,
    pub action: String,
    pub approval_provided: bool,
    pub actor_id: String,
    pub actor_name: Option<String>,
    pub actor_role: String,
    pub site_id: String,
    pub site_name: Option<String>,
    pub occurred_at: String,
    pub channels: Vec<String>,
    pub acknowledged_at: Option<String>,
    pub acknowledged_by_id: Option<String>,
    pub acknowledged_by_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LossPreventionAlertFeedDto {
    pub items: Vec<LossPreventionAlertItemDto>,
    pub unacknowledged_count: i64,
    pub whatsapp_handoff: WhatsAppHandoffPolicy,
}

#[derive(Debug, Error)]
pub enum LossPreventionError {
    #[error("{message}")]
    PreconditionFailed {
        error_code: &'static str,
        message: String,
    },
    #[error("{message}")]
    BadRequest {
        error_code: &'static str,
        message: String,
    },
    #[error("{message}")]
    NotFound {
        error_code: &'static str,
        message: String,
    },
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for LossPreventionError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

pub fn is_valid_local_time(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    let two_digits = |tens: u8, units: u8| {
        (tens.is_ascii_digit() && units.is_ascii_digit())
            .then(|| (tens - b'0') * 10 + (units - b'0'))
    };
    two_digits(bytes[0], bytes[1]).is_some_and(|hour| hour <= 23)
        && two_digits(bytes[3], bytes[4]).is_some_and(|minute| minute <= 59)
}

pub fn normalize_whatsapp_recipient(raw: &str) -> String {
    let trimmed = raw.trim();
    let stripped: String = trimmed
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '\n' | '\r' | '(' | ')' | '.' | '-'))
        .collect();
    let no_plus = stripped.strip_prefix('+').unwrap_or(&stripped);
    let bytes = no_plus.as_bytes();
    if (8..=15).contains(&bytes.len())
        && bytes[0] >= b'1'
        && bytes[0] <= b'9'
        && bytes.iter().all(u8::is_ascii_digit)
    {
        no_plus.to_string()
    } else {
        String::new()
    }
}

fn normalize_count(val: Option<f64>, fallback: i64) -> i64 {
    match val {
        Some(v) if v.is_finite() => (v.trunc() as i64).clamp(0, 1000),
        _ => fallback,
    }
}

fn normalize_amount(val: Option<f64>, fallback: f64) -> f64 {
    match val {
        Some(v) if v.is_finite() => round_money(v).clamp(0.0, 1_000_000_000_000.0),
        _ => fallback,
    }
}

fn normalize_shift_value(raw: Option<&Value>, fallback: &ShiftValuePolicy) -> ShiftValuePolicy {
    let Some(Value::Object(map)) = raw else {
        return fallback.clone();
    };
    ShiftValuePolicy {
        enabled: map
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(fallback.enabled),
        max_count: normalize_count(
            map.get("maxCount").and_then(Value::as_f64),
            fallback.max_count,
        ),
        max_amount: normalize_amount(
            map.get("maxAmount").and_then(Value::as_f64),
            fallback.max_amount,
        ),
    }
}

fn normalize_no_sale(raw: Option<&Value>, fallback: &NoSalePolicy) -> NoSalePolicy {
    let Some(Value::Object(map)) = raw else {
        return fallback.clone();
    };
    NoSalePolicy {
        enabled: map
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(fallback.enabled),
        max_count: normalize_count(
            map.get("maxCount").and_then(Value::as_f64),
            fallback.max_count,
        ),
    }
}

fn normalize_role_policy(raw: Option<&Value>, fallback: &RolePolicy) -> RolePolicy {
    let Some(Value::Object(map)) = raw else {
        return fallback.clone();
    };
    let window = map.get("afterHoursSale").and_then(Value::as_object);
    let blocked_from = window
        .and_then(|w| w.get("blockedFrom"))
        .and_then(Value::as_str)
        .filter(|s| is_valid_local_time(s))
        .unwrap_or(&fallback.after_hours_sale.blocked_from)
        .to_string();
    let blocked_until = window
        .and_then(|w| w.get("blockedUntil"))
        .and_then(Value::as_str)
        .filter(|s| is_valid_local_time(s))
        .unwrap_or(&fallback.after_hours_sale.blocked_until)
        .to_string();
    let after_enabled = window
        .and_then(|w| w.get("enabled"))
        .and_then(Value::as_bool)
        .map(|b| b && blocked_from != blocked_until)
        .unwrap_or(fallback.after_hours_sale.enabled);

    let shift = map.get("shift").and_then(Value::as_object);
    let dual = map.get("dualApproval").and_then(Value::as_object);
    let max_discount_percent = map
        .get("maxDiscountPercent")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite())
        .map(|v| v.clamp(0.0, 100.0))
        .unwrap_or(fallback.max_discount_percent);

    RolePolicy {
        max_discount_percent,
        after_hours_sale: AfterHoursPolicy {
            enabled: after_enabled,
            blocked_from,
            blocked_until,
        },
        shift: ShiftPolicies {
            refunds: normalize_shift_value(
                shift.and_then(|s| s.get("refunds")),
                &fallback.shift.refunds,
            ),
            voids: normalize_shift_value(shift.and_then(|s| s.get("voids")), &fallback.shift.voids),
            no_sale: normalize_no_sale(
                shift.and_then(|s| s.get("noSale")),
                &fallback.shift.no_sale,
            ),
        },
        dual_approval: DualApprovalPolicy {
            enabled: dual
                .and_then(|d| d.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(fallback.dual_approval.enabled),
            threshold_amount: normalize_amount(
                dual.and_then(|d| d.get("thresholdAmount"))
                    .and_then(Value::as_f64),
                fallback.dual_approval.threshold_amount,
            ),
        },
    }
}

pub fn normalize_loss_prevention_settings(raw: Option<&Value>) -> LossPreventionSettings {
    let defaults = LossPreventionSettings::default();
    let Some(Value::Object(map)) = raw else {
        return defaults;
    };
    let roles = map.get("roles").and_then(Value::as_object);
    let wa = map
        .get("alerts")
        .and_then(|a| a.get("whatsappHandoff"))
        .and_then(Value::as_object);
    let recipient_phone = wa
        .and_then(|w| w.get("recipientPhone"))
        .and_then(Value::as_str)
        .map(normalize_whatsapp_recipient)
        .unwrap_or_default();
    let wa_enabled = wa.and_then(|w| w.get("enabled")).and_then(Value::as_bool) == Some(true)
        && !recipient_phone.is_empty();

    LossPreventionSettings {
        version: 4,
        roles: RolePolicies {
            cashier: normalize_role_policy(
                roles.and_then(|r| r.get("cashier")),
                &defaults.roles.cashier,
            ),
            manager: normalize_role_policy(
                roles.and_then(|r| r.get("manager")),
                &defaults.roles.manager,
            ),
        },
        alerts: AlertPolicy {
            whatsapp_handoff: WhatsAppHandoffPolicy {
                enabled: wa_enabled,
                recipient_phone,
            },
        },
    }
}

pub fn configured_alert_channels(settings: &LossPreventionSettings) -> Vec<String> {
    let mut channels = vec!["in_app".to_string()];
    if settings.alerts.whatsapp_handoff.enabled {
        channels.push("whatsapp_handoff".to_string());
    }
    channels
}

pub fn resolve_loss_prevention_settings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<LossPreventionSettings, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT policy FROM loss_prevention_settings WHERE tenant_id = ?1 LIMIT 1",
    )?;
    let raw: Option<String> = stmt
        .query_row(params![tenant_id], |r| r.get(0))
        .optional()?;
    let parsed = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    Ok(normalize_loss_prevention_settings(parsed.as_ref()))
}

#[allow(clippy::too_many_arguments)]
pub fn update_loss_prevention_settings_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    operation_id: &str,
    lookup: &IdempotencyLookup<'_>,
    identity: &CommandIdentity<'_>,
    reservation_id: &str,
    request_hash: &str,
    roles: &RolePolicies,
    alerts: Option<&AlertPolicy>,
) -> Result<LossPreventionSettings, DbError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let before = resolve_loss_prevention_settings(&tx, tenant_id)?;
    let candidate = LossPreventionSettings {
        version: 4,
        roles: roles.clone(),
        alerts: alerts.cloned().unwrap_or_else(|| before.alerts.clone()),
    };
    let candidate_val = serde_json::to_value(&candidate).unwrap_or_else(|_| json!({}));
    let after = normalize_loss_prevention_settings(Some(&candidate_val));
    let after_val = serde_json::to_value(&after).unwrap_or_else(|_| json!({}));
    let before_val = serde_json::to_value(&before).unwrap_or_else(|_| json!({}));
    let policy_str = after_val.to_string();
    let now = now_iso_utc();

    tx.execute(
        "INSERT INTO loss_prevention_settings (tenant_id, policy, updated_at)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(tenant_id) DO UPDATE SET
            policy = excluded.policy,
            updated_at = excluded.updated_at",
        params![tenant_id, policy_str, now],
    )?;

    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "loss_prevention.settings.updated",
            resource_type: "loss_prevention_rule",
            resource_id: tenant_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: Some(operation_id),
            id: None,
            created_at: None,
        },
    )?;

    complete_command_in_tx(
        &tx,
        lookup,
        identity,
        reservation_id,
        request_hash,
        &after_val,
    )?;

    tx.commit()?;
    Ok(after)
}

fn round_policy_number(value: f64) -> f64 {
    let s = format!("{value:.6}");
    s.parse::<f64>().unwrap_or(value)
}

pub fn checkout_discount_percent(items: &[CheckoutItemInput], discount_amount: f64) -> f64 {
    let gross = items.iter().fold(0.0, |sum, item| {
        round_money(sum + round_money(item.quantity * item.unit_price))
    });
    if gross <= 0.0 || discount_amount <= 0.0 {
        return 0.0;
    }
    ((discount_amount / gross) * 100.0).clamp(0.0, 100.0)
}

pub fn is_time_inside_blocked_window(
    local_time: &str,
    blocked_from: &str,
    blocked_until: &str,
) -> bool {
    if blocked_from == blocked_until {
        return false;
    }
    if blocked_from < blocked_until {
        local_time >= blocked_from && local_time < blocked_until
    } else {
        local_time >= blocked_from || local_time < blocked_until
    }
}

struct CatalogPriceRow {
    assignment_price: f64,
    assignment_price2: Option<f64>,
    assignment_price3: Option<f64>,
    product_price2: Option<f64>,
    product_price3: Option<f64>,
    is_base: bool,
}

fn resolve_tier_unit_price(tier: u8, cat: &CatalogPriceRow) -> f64 {
    let fallback_retail = cat.assignment_price;
    let candidate = match (tier, cat.is_base) {
        (2, true) => cat.product_price2,
        (2, false) => cat.assignment_price2,
        (3, true) => cat.product_price3,
        (3, false) => cat.assignment_price3,
        _ => None,
    };
    candidate
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(fallback_retail)
}

fn has_checkout_price_override(
    conn: &Connection,
    tenant_id: &str,
    items: &[CheckoutItemInput],
    price_tier: u8,
    sale_id: Option<&str>,
) -> Result<bool, DbError> {
    if let Some(sid) = sale_id {
        let draft: Option<(String, Option<i64>)> = conn
            .prepare_cached(
                "SELECT id, price_tier FROM sales
                 WHERE id = ?1 AND tenant_id = ?2 AND status = 'draft'
                 LIMIT 1",
            )?
            .query_row(params![sid, tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()?;
        let Some((draft_id, stored_tier)) = draft else {
            return Ok(false);
        };
        let tier = match stored_tier {
            Some(2) => 2_u8,
            Some(3) => 3_u8,
            _ => 1_u8,
        };
        let mut stmt = conn.prepare_cached(
            "SELECT unit_price, restaurant_modifier_amount,
                    catalog_unit_price1, catalog_unit_price2, catalog_unit_price3
             FROM sale_items
             WHERE sale_id = ?1",
        )?;
        let rows = stmt
            .query_map(params![draft_id], |r| {
                Ok((
                    r.get::<_, f64>(0)?,
                    r.get::<_, Option<f64>>(1)?,
                    r.get::<_, Option<f64>>(2)?,
                    r.get::<_, Option<f64>>(3)?,
                    r.get::<_, Option<f64>>(4)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (unit_price, mod_amt, p1, p2, p3) in rows {
            let (Some(c1), Some(c2), Some(c3)) = (p1, p2, p3) else {
                return Ok(true);
            };
            let m = mod_amt.unwrap_or(0.0);
            let reference = match tier {
                2 => c2 + m,
                3 => c3 + m,
                _ => c1 + m,
            };
            if is_unit_price_override(unit_price, reference, c1 + m) {
                return Ok(true);
            }
        }
        return Ok(false);
    }

    let product_ids: Vec<&String> = {
        let mut seen = HashSet::new();
        items
            .iter()
            .map(|i| &i.product_id)
            .filter(|id| seen.insert(*id))
            .collect()
    };
    if product_ids.is_empty() {
        return Ok(false);
    }
    let ids_json = serde_json::to_string(&product_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT p.id, uxp.unit_id, p.price2, p.price3,
                uxp.price, uxp.price2, uxp.price3, COALESCE(uxp.is_base, 0)
         FROM unit_x_product uxp
         INNER JOIN products p ON p.id = uxp.product_id AND p.tenant_id = ?1
         WHERE p.id IN (SELECT value FROM json_each(?2))",
    )?;
    let mut map: HashMap<(String, String), CatalogPriceRow> = HashMap::new();
    let rows = stmt.query_map(params![tenant_id, ids_json], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            CatalogPriceRow {
                product_price2: r.get(2)?,
                product_price3: r.get(3)?,
                assignment_price: r.get(4)?,
                assignment_price2: r.get(5)?,
                assignment_price3: r.get(6)?,
                is_base: r.get::<_, i64>(7)? != 0,
            },
        ))
    })?;
    for row in rows {
        let (pid, uid, cat) = row?;
        map.insert((pid, uid), cat);
    }

    for item in items {
        let Some(cat) = map.get(&(item.product_id.clone(), item.unit_id.clone())) else {
            continue;
        };
        let reference = resolve_tier_unit_price(price_tier, cat);
        if is_unit_price_override(item.unit_price, reference, cat.assignment_price) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Offsets `Intl` takes as a time zone: `±HH`, `±HHMM` or `±HH:MM`, with `-` or U+2212.
fn parse_numeric_offset(raw: &str) -> Option<FixedOffset> {
    let (sign, digits) = match raw.strip_prefix('+') {
        Some(rest) => (1, rest),
        None => (-1, raw.strip_prefix(['-', '\u{2212}'])?),
    };
    let two_digits = |text: &str| {
        (text.len() == 2 && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse::<i32>().ok())
            .flatten()
    };
    let hours = two_digits(digits.get(..2)?)?;
    let rest = &digits[2..];
    let minutes = match rest {
        "" => 0,
        _ => two_digits(rest.strip_prefix(':').unwrap_or(rest))?,
    };
    (hours <= 23 && minutes <= 59)
        .then(|| FixedOffset::east_opt(sign * (hours * 3600 + minutes * 60)))
        .flatten()
}

/// Mirrors `localTimeAt` in `services/loss-prevention/checkout.ts`. Unlike business dates,
/// it accepts a legacy numeric offset, so those tenants can still sell.
fn local_time_at(now: DateTime<Utc>, time_zone: &str) -> Option<String> {
    let local = match parse_numeric_offset(time_zone) {
        Some(offset) => now.with_timezone(&offset).time(),
        None => now
            .with_timezone(&parse_supported_timezone(time_zone)?)
            .time(),
    };
    Some(local.format("%H:%M").to_string())
}

pub fn evaluate_checkout_loss_prevention(
    conn: &Connection,
    tenant_id: &str,
    role: &str,
    items: &[CheckoutItemInput],
    discount_amount: f64,
    price_tier: u8,
    sale_id: Option<&str>,
) -> Result<Value, LossPreventionError> {
    let settings = resolve_loss_prevention_settings(conn, tenant_id)?;
    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let Some(local_time) = local_time_at(Utc::now(), &locale.timezone) else {
        return Err(LossPreventionError::PreconditionFailed {
            error_code: "TENANT_TIMEZONE_INVALID",
            message: format!("Unsupported tenant time zone: {}", locale.timezone),
        });
    };

    let policy = match role {
        "cashier" => Some(&settings.roles.cashier),
        "manager" => Some(&settings.roles.manager),
        _ => None,
    };

    let mut violations: Vec<Value> = Vec::new();
    let mut required_actions: Vec<String> = Vec::new();
    let mut push_action = |act: &str| {
        if !required_actions.iter().any(|a| a == act) {
            required_actions.push(act.to_string());
        }
    };

    if let Some(pol) = policy {
        let observed_percent = checkout_discount_percent(items, discount_amount);
        if observed_percent > pol.max_discount_percent {
            violations.push(json!({
                "kind": "max_discount",
                "action": "sale_discount",
                "observedPercent": round_policy_number(observed_percent),
                "thresholdPercent": pol.max_discount_percent,
            }));
            push_action("sale_discount");
        }
        let clean_discount = round_money(discount_amount.max(0.0));
        if pol.dual_approval.enabled && clean_discount > pol.dual_approval.threshold_amount {
            violations.push(json!({
                "kind": "dual_approval_threshold",
                "action": "sale_discount",
                "observedAmount": clean_discount,
                "thresholdAmount": pol.dual_approval.threshold_amount,
            }));
            push_action("sale_discount");
        }
        if pol.after_hours_sale.enabled
            && is_time_inside_blocked_window(
                &local_time,
                &pol.after_hours_sale.blocked_from,
                &pol.after_hours_sale.blocked_until,
            )
        {
            violations.push(json!({
                "kind": "after_hours_sale",
                "action": "sale_after_hours",
                "localTime": local_time,
                "blockedFrom": pol.after_hours_sale.blocked_from,
                "blockedUntil": pol.after_hours_sale.blocked_until,
            }));
            push_action("sale_after_hours");
        }
    }

    if role == "cashier"
        && has_checkout_price_override(conn, tenant_id, items, price_tier, sale_id)?
    {
        push_action("sale_price_override");
    }

    let alert_channels = configured_alert_channels(&settings);
    Ok(json!({
        "role": role,
        "timeZone": locale.timezone,
        "localTime": local_time,
        "policy": policy,
        "requiredActions": required_actions,
        "violations": violations,
        "alertChannels": alert_channels,
    }))
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ShiftApprovalSummary {
    pub required: bool,
    pub reason: Option<&'static str>,
    pub limit_amount: Option<f64>,
}

/// Mirrors `summarizeShiftApproval` in `services/loss-prevention/shift.ts`.
pub fn summarize_shift_approval(evaluation: &Value) -> ShiftApprovalSummary {
    let violations = evaluation
        .get("violations")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    if let Some(dual) = violations
        .iter()
        .find(|v| v.get("kind").and_then(Value::as_str) == Some("dual_approval_threshold"))
    {
        return ShiftApprovalSummary {
            required: true,
            reason: Some("dual"),
            limit_amount: dual.get("thresholdAmount").and_then(Value::as_f64),
        };
    }

    if let Some(limit) = violations
        .iter()
        .find(|v| v.get("kind").and_then(Value::as_str) != Some("dual_approval_threshold"))
    {
        if limit.get("reason").and_then(Value::as_str) == Some("shift_unavailable") {
            return ShiftApprovalSummary {
                required: true,
                reason: Some("no_shift"),
                limit_amount: None,
            };
        }
        let has_amount = limit
            .get("exceeded")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(|e| e.as_str() == Some("amount")));
        if has_amount {
            return ShiftApprovalSummary {
                required: true,
                reason: Some("shift_amount"),
                limit_amount: limit.get("maxAmount").and_then(Value::as_f64),
            };
        }
        return ShiftApprovalSummary {
            required: true,
            reason: Some("shift_count"),
            limit_amount: None,
        };
    }

    let role = evaluation.get("role").and_then(Value::as_str).unwrap_or("");
    let action = evaluation
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !crate::manager_approvals::can_role_approve_action(role, action) {
        return ShiftApprovalSummary {
            required: true,
            reason: Some("role"),
            limit_amount: None,
        };
    }

    ShiftApprovalSummary {
        required: false,
        reason: None,
        limit_amount: None,
    }
}

pub fn evaluate_shift_action_loss_prevention(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    actor_id: &str,
    role: &str,
    action: &str,
    sale_id: Option<&str>,
) -> Result<Value, LossPreventionError> {
    let amount = if let Some(sid) = sale_id {
        let total: Option<f64> = conn
            .prepare_cached("SELECT total FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1")?
            .query_row(params![sid, tenant_id], |r| r.get(0))
            .optional()?;
        let Some(total) = total else {
            return Err(LossPreventionError::NotFound {
                error_code: "SALE_NOT_FOUND",
                message: "Sale not found".to_string(),
            });
        };
        total
    } else {
        0.0
    };

    let Some(site_id) = site_id else {
        return Err(LossPreventionError::BadRequest {
            error_code: "CASH_SESSION_SITE_REQUIRED",
            message: "An active site is required to evaluate shift controls".to_string(),
        });
    };

    Ok(evaluate_shift_loss_prevention(
        conn, tenant_id, site_id, actor_id, role, action, amount,
    )?)
}

/// Core shift loss-prevention evaluator matching `evaluateShiftLossPrevention`
/// in `services/loss-prevention/shift.ts`.
pub fn evaluate_shift_loss_prevention(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    role: &str,
    action: &str,
    amount: f64,
) -> Result<Value, DbError> {
    let role_policy_ref = match role {
        "cashier" | "manager" => Some(role),
        _ => None,
    };
    let Some(role_key) = role_policy_ref else {
        return Ok(json!({
            "role": role,
            "action": action,
            "cashSessionId": Value::Null,
            "policyEnabled": false,
            "requiresApproval": false,
            "violations": [],
            "violation": Value::Null,
            "alertChannels": ["in_app"],
        }));
    };

    let settings = resolve_loss_prevention_settings(conn, tenant_id)?;
    let alert_channels = configured_alert_channels(&settings);
    let rp = if role_key == "cashier" {
        &settings.roles.cashier
    } else {
        &settings.roles.manager
    };

    let (shift_enabled, max_count, max_amount): (bool, i64, Option<f64>) = match action {
        "sale_refund" => (
            rp.shift.refunds.enabled,
            rp.shift.refunds.max_count,
            Some(rp.shift.refunds.max_amount),
        ),
        "sale_void" | "sale_discard" => (
            rp.shift.voids.enabled,
            rp.shift.voids.max_count,
            Some(rp.shift.voids.max_amount),
        ),
        _ => (rp.shift.no_sale.enabled, rp.shift.no_sale.max_count, None),
    };

    let action_amount = round_money(amount.max(0.0));
    let dual_violation: Option<Value> = if action != "cash_drawer_open"
        && rp.dual_approval.enabled
        && action_amount > rp.dual_approval.threshold_amount
    {
        Some(json!({
            "kind": "dual_approval_threshold",
            "action": action,
            "reason": "dual_approval_threshold",
            "observedAmount": action_amount,
            "thresholdAmount": rp.dual_approval.threshold_amount,
        }))
    } else {
        None
    };

    let policy_enabled = shift_enabled || rp.dual_approval.enabled;
    if !shift_enabled {
        let violations: Vec<Value> = dual_violation.into_iter().collect();
        let first = violations.first().cloned().unwrap_or(Value::Null);
        return Ok(json!({
            "role": role,
            "action": action,
            "cashSessionId": Value::Null,
            "policyEnabled": if action == "cash_drawer_open" { false } else { policy_enabled },
            "requiresApproval": !violations.is_empty(),
            "violations": violations,
            "violation": first,
            "alertChannels": alert_channels,
        }));
    }

    let active_session: Option<(String, String)> = conn
        .prepare_cached(
            "SELECT id, opened_at FROM cash_sessions
             WHERE tenant_id = ?1 AND site_id = ?2 AND cashier_id = ?3 AND status = 'open'
             ORDER BY opened_at DESC
             LIMIT 1",
        )?
        .query_row(params![tenant_id, site_id, actor_id], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;

    let v_kind = match action {
        "sale_refund" => "shift_refund_limit",
        "sale_void" | "sale_discard" => "shift_void_limit",
        _ => "no_sale_limit",
    };

    let Some((session_id, opened_at)) = active_session else {
        let shift_v = json!({
            "kind": v_kind,
            "action": action,
            "reason": "shift_unavailable",
            "exceeded": ["shift"],
            "currentCount": 0,
            "prospectiveCount": 1,
            "maxCount": max_count,
            "currentAmount": 0,
            "prospectiveAmount": action_amount,
            "maxAmount": max_amount,
        });
        let mut violations = vec![shift_v.clone()];
        if let Some(dv) = dual_violation {
            violations.push(dv);
        }
        return Ok(json!({
            "role": role,
            "action": action,
            "cashSessionId": Value::Null,
            "policyEnabled": policy_enabled,
            "requiresApproval": true,
            "violations": violations,
            "violation": shift_v,
            "alertChannels": alert_channels,
        }));
    };

    struct AuditActionRow {
        action: String,
        resource_id: String,
        before_raw: Option<String>,
        after_raw: Option<String>,
        meta_raw: Option<String>,
    }
    let rows: Vec<AuditActionRow> = match action {
        "sale_refund" => {
            let mut stmt = conn.prepare_cached(
                "SELECT action, resource_id, before, after, metadata
                 FROM audit_logs
                 WHERE tenant_id = ?1 AND actor_id = ?2 AND action = 'sale.return' AND created_at >= ?3",
            )?;
            stmt.query_map(params![tenant_id, actor_id, opened_at], |r| {
                Ok(AuditActionRow {
                    action: r.get(0)?,
                    resource_id: r.get(1)?,
                    before_raw: r.get(2)?,
                    after_raw: r.get(3)?,
                    meta_raw: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        }
        "cash_drawer_open" => {
            let mut stmt = conn.prepare_cached(
                "SELECT action, resource_id, before, after, metadata
                 FROM audit_logs
                 WHERE tenant_id = ?1 AND actor_id = ?2 AND action = 'cash_drawer.open' AND created_at >= ?3",
            )?;
            stmt.query_map(params![tenant_id, actor_id, opened_at], |r| {
                Ok(AuditActionRow {
                    action: r.get(0)?,
                    resource_id: r.get(1)?,
                    before_raw: r.get(2)?,
                    after_raw: r.get(3)?,
                    meta_raw: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        }
        _ => {
            let mut stmt = conn.prepare_cached(
                "SELECT action, resource_id, before, after, metadata
                 FROM audit_logs
                 WHERE tenant_id = ?1 AND actor_id = ?2
                   AND action IN ('sale.void', 'sale.discard')
                   AND created_at >= ?3",
            )?;
            stmt.query_map(params![tenant_id, actor_id, opened_at], |r| {
                Ok(AuditActionRow {
                    action: r.get(0)?,
                    resource_id: r.get(1)?,
                    before_raw: r.get(2)?,
                    after_raw: r.get(3)?,
                    meta_raw: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?
        }
    };

    let mut current_count: i64 = 0;
    let mut current_amount: f64 = 0.0;
    for AuditActionRow {
        action: row_action,
        resource_id,
        before_raw,
        after_raw,
        meta_raw,
    } in rows
    {
        let meta = meta_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok());
        if action == "cash_drawer_open" {
            if resource_id != site_id {
                continue;
            }
        } else {
            if row_action == "sale.discard"
                && meta
                    .as_ref()
                    .and_then(|m| m.get("controlled"))
                    .and_then(Value::as_bool)
                    != Some(true)
            {
                continue;
            }
            if let Some(recorded_session) = meta
                .as_ref()
                .and_then(|m| m.get("lossPreventionCashSessionId"))
                .and_then(Value::as_str)
                && recorded_session != session_id
            {
                continue;
            }
        }
        current_count += 1;
        let row_amt = match action {
            "sale_refund" => after_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v.get("refundAmount").and_then(Value::as_f64))
                .filter(|v| v.is_finite())
                .map_or(0.0, |v| v.max(0.0)),
            "sale_void" | "sale_discard" => before_raw
                .as_deref()
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
                .and_then(|v| v.get("total").and_then(Value::as_f64))
                .filter(|v| v.is_finite())
                .map_or(0.0, |v| v.max(0.0)),
            _ => 0.0,
        };
        current_amount = round_money(current_amount + row_amt);
    }

    let prospective_count = current_count + 1;
    let prospective_amount = round_money(current_amount + action_amount);
    let mut exceeded: Vec<&'static str> = Vec::new();
    if prospective_count > max_count {
        exceeded.push("count");
    }
    if let Some(ma) = max_amount
        && prospective_amount > ma
    {
        exceeded.push("amount");
    }

    let mut violations: Vec<Value> = Vec::new();
    if !exceeded.is_empty() {
        violations.push(json!({
            "kind": v_kind,
            "action": action,
            "reason": "limit_exceeded",
            "exceeded": exceeded,
            "currentCount": current_count,
            "prospectiveCount": prospective_count,
            "maxCount": max_count,
            "currentAmount": current_amount,
            "prospectiveAmount": prospective_amount,
            "maxAmount": max_amount,
        }));
    }
    if let Some(dv) = dual_violation {
        violations.push(dv);
    }
    let first = violations.first().cloned().unwrap_or(Value::Null);

    Ok(json!({
        "role": role,
        "action": action,
        "cashSessionId": session_id,
        "policyEnabled": policy_enabled,
        "requiresApproval": !violations.is_empty(),
        "violations": violations,
        "violation": first,
        "alertChannels": alert_channels,
    }))
}

pub fn list_loss_prevention_alerts(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    limit: i64,
) -> Result<LossPreventionAlertFeedDto, DbError> {
    let clamped_limit = limit.clamp(1, 50);
    let mut stmt = conn.prepare_cached(
        "SELECT al.id, al.actor_id, u.name, s.name, al.after, al.metadata, al.created_at
         FROM audit_logs al
         LEFT JOIN users u ON u.id = al.actor_id AND u.tenant_id = ?1
         LEFT JOIN sites s ON s.tenant_id = ?1 AND s.id = json_extract(al.metadata, '$.siteId')
         WHERE al.tenant_id = ?1
           AND al.action = 'loss_prevention.triggered'
           AND json_extract(al.metadata, '$.siteId') = ?2
           AND EXISTS (
               SELECT 1
               FROM json_each(al.after, '$.alertChannels') AS ac
               WHERE ac.value = 'in_app'
           )
         ORDER BY
           CASE WHEN EXISTS (
               SELECT 1 FROM audit_logs ack
               WHERE ack.tenant_id = ?1
                 AND ack.action = 'loss_prevention.alert.acknowledged'
                 AND ack.resource_id = al.id
           ) THEN 1 ELSE 0 END ASC,
           al.created_at DESC,
           al.id DESC
         LIMIT ?3",
    )?;

    struct RawTrigger {
        id: String,
        actor_id: String,
        actor_name: Option<String>,
        site_name: Option<String>,
        after: Option<String>,
        metadata: Option<String>,
        created_at: String,
    }
    let raw_triggers: Vec<RawTrigger> = stmt
        .query_map(params![tenant_id, site_id, clamped_limit], |r| {
            Ok(RawTrigger {
                id: r.get(0)?,
                actor_id: r.get(1)?,
                actor_name: r.get(2)?,
                site_name: r.get(3)?,
                after: r.get(4)?,
                metadata: r.get(5)?,
                created_at: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut ack_map: HashMap<String, (String, Option<String>, String)> = HashMap::new();
    if !raw_triggers.is_empty() {
        let ids: Vec<&str> = raw_triggers.iter().map(|t| t.id.as_str()).collect();
        let ids_json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".to_string());
        let mut ack_stmt = conn.prepare_cached(
            "SELECT al.resource_id, al.actor_id, u.name, al.created_at
             FROM audit_logs al
             LEFT JOIN users u ON u.id = al.actor_id AND u.tenant_id = ?1
             WHERE al.tenant_id = ?1
               AND al.action = 'loss_prevention.alert.acknowledged'
               AND al.resource_id IN (SELECT value FROM json_each(?2))
             ORDER BY al.created_at ASC, al.id ASC",
        )?;
        let ack_rows = ack_stmt.query_map(params![tenant_id, ids_json], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;
        for row in ack_rows {
            let (alert_id, actor_id, actor_name, created_at) = row?;
            ack_map
                .entry(alert_id)
                .or_insert((actor_id, actor_name, created_at));
        }
    }

    let mut items = Vec::with_capacity(raw_triggers.len());
    for row in raw_triggers {
        let meta = row
            .metadata
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or_else(|| json!({}));
        let after = row
            .after
            .as_deref()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
            .unwrap_or_else(|| json!({}));
        let Some(kind) = meta
            .get("kind")
            .and_then(Value::as_str)
            .filter(|k| LOSS_PREVENTION_ALERT_KINDS.contains(k))
        else {
            continue;
        };
        let Some(action) = after
            .get("requiredAction")
            .and_then(Value::as_str)
            .filter(|a| LOSS_PREVENTION_ALERT_ACTIONS.contains(a))
        else {
            continue;
        };
        if meta.get("siteId").and_then(Value::as_str) != Some(site_id) {
            continue;
        }
        let channels: Vec<String> = after
            .get("alertChannels")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .filter(|c| matches!(*c, "in_app" | "whatsapp_handoff"))
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let ack = ack_map.get(&row.id);
        items.push(LossPreventionAlertItemDto {
            id: row.id,
            kind: kind.to_string(),
            action: action.to_string(),
            approval_provided: after.get("approvalProvided").and_then(Value::as_bool) == Some(true),
            actor_id: row.actor_id,
            actor_name: row.actor_name,
            actor_role: meta
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string(),
            site_id: site_id.to_string(),
            site_name: row.site_name,
            occurred_at: row.created_at,
            channels,
            acknowledged_at: ack.map(|a| a.2.clone()),
            acknowledged_by_id: ack.map(|a| a.0.clone()),
            acknowledged_by_name: ack.and_then(|a| a.1.clone()),
        });
    }

    let unacknowledged_count: i64 = conn
        .prepare_cached(
            "SELECT COUNT(*)
             FROM audit_logs al
             WHERE al.tenant_id = ?1
               AND al.action = 'loss_prevention.triggered'
               AND json_extract(al.metadata, '$.siteId') = ?2
               AND EXISTS (
                   SELECT 1
                   FROM json_each(al.after, '$.alertChannels') AS ac
                   WHERE ac.value = 'in_app'
               )
               AND NOT EXISTS (
                   SELECT 1 FROM audit_logs ack
                   WHERE ack.tenant_id = ?1
                     AND ack.action = 'loss_prevention.alert.acknowledged'
                     AND ack.resource_id = al.id
               )",
        )?
        .query_row(params![tenant_id, site_id], |r| r.get(0))?;

    let settings = resolve_loss_prevention_settings(conn, tenant_id)?;
    let whatsapp_handoff = if settings.alerts.whatsapp_handoff.enabled {
        settings.alerts.whatsapp_handoff
    } else {
        WhatsAppHandoffPolicy {
            enabled: false,
            recipient_phone: String::new(),
        }
    };

    Ok(LossPreventionAlertFeedDto {
        items,
        unacknowledged_count,
        whatsapp_handoff,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn acknowledge_loss_prevention_alert_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    alert_id: &str,
    actor_id: &str,
    operation_id: &str,
    lookup: &IdempotencyLookup<'_>,
    identity: &CommandIdentity<'_>,
    reservation_id: &str,
    request_hash: &str,
) -> Result<Value, LossPreventionError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let trigger: Option<String> = tx
        .query_row(
            "SELECT al.id
             FROM audit_logs al
             WHERE al.id = ?1
               AND al.tenant_id = ?2
               AND al.action = 'loss_prevention.triggered'
               AND json_extract(al.metadata, '$.siteId') = ?3
               AND EXISTS (
                   SELECT 1
                   FROM json_each(al.after, '$.alertChannels') AS ac
                   WHERE ac.value = 'in_app'
               )
             LIMIT 1",
            params![alert_id, tenant_id, site_id],
            |r| r.get(0),
        )
        .optional()?;
    if trigger.is_none() {
        return Err(LossPreventionError::NotFound {
            error_code: "LOSS_PREVENTION_ALERT_NOT_FOUND",
            message: "Loss-prevention alert not found".to_string(),
        });
    }

    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM audit_logs
             WHERE tenant_id = ?1
               AND action = 'loss_prevention.alert.acknowledged'
               AND resource_id = ?2
             LIMIT 1",
            params![tenant_id, alert_id],
            |r| r.get(0),
        )
        .optional()?;

    let already_acknowledged = existing.is_some();
    if !already_acknowledged {
        let after_val = json!({ "status": "acknowledged" });
        let meta_val = json!({ "siteId": site_id });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "loss_prevention.alert.acknowledged",
                resource_type: "loss_prevention_alert",
                resource_id: alert_id,
                before: None,
                after: Some(&after_val),
                metadata: Some(&meta_val),
                operation_id: Some(operation_id),
                id: None,
                created_at: None,
            },
        )?;
    }

    let result_val = json!({
        "alertId": alert_id,
        "acknowledged": true,
        "alreadyAcknowledged": already_acknowledged,
    });
    complete_command_in_tx(
        &tx,
        lookup,
        identity,
        reservation_id,
        request_hash,
        &result_val,
    )?;

    tx.commit()?;
    Ok(result_val)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_whatsapp_and_blocked_windows() {
        assert_eq!(
            normalize_whatsapp_recipient("+57 (300) 555-1234"),
            "573005551234"
        );
        assert_eq!(normalize_whatsapp_recipient("0057300"), "");
        assert!(is_time_inside_blocked_window("23:30", "22:00", "06:00"));
        assert!(is_time_inside_blocked_window("05:59", "22:00", "06:00"));
        assert!(!is_time_inside_blocked_window("06:00", "22:00", "06:00"));
        assert!(!is_time_inside_blocked_window("12:00", "12:00", "12:00"));
    }

    #[test]
    fn tier_price_and_half_cent_boundary_match_shared_price_tier() {
        let base_unit = CatalogPriceRow {
            assignment_price: 100.0,
            assignment_price2: Some(80.0),
            assignment_price3: Some(70.0),
            product_price2: Some(90.0),
            product_price3: Some(85.0),
            is_base: true,
        };
        assert_eq!(resolve_tier_unit_price(2, &base_unit), 90.0);
        assert_eq!(resolve_tier_unit_price(3, &base_unit), 85.0);

        let non_base = CatalogPriceRow {
            is_base: false,
            ..base_unit
        };
        assert_eq!(resolve_tier_unit_price(2, &non_base), 80.0);
        assert_eq!(resolve_tier_unit_price(3, &non_base), 70.0);
    }

    #[test]
    fn local_time_needs_two_digits_on_each_side() {
        assert!(is_valid_local_time("06:00") && is_valid_local_time("23:59"));
        for value in ["+6:00", "06:+5", "24:00", "06:60", "6:000", "0a:00"] {
            assert!(!is_valid_local_time(value), "{value}");
        }
    }
    #[test]
    fn local_time_accepts_the_zones_intl_accepts() {
        let now = DateTime::from_timestamp(1_768_442_820, 0).unwrap();
        for (zone, expected) in [
            ("America/Bogota", "21:07"),
            ("CST", "20:07"),
            ("-05:00", "21:07"),
            ("-05", "21:07"),
            ("\u{2212}0500", "21:07"),
            ("+0530", "07:37"),
            ("+00", "02:07"),
        ] {
            assert_eq!(
                local_time_at(now, zone).as_deref(),
                Some(expected),
                "{zone}"
            );
        }
        for zone in [
            "Mars/Olympus",
            "",
            "-",
            "+5",
            "05:00",
            "-5:00",
            "-05:",
            "-05:0",
            "+24:00",
            "+05:60",
            "+05:30:00",
            "+é0",
            " -05:00",
        ] {
            assert_eq!(local_time_at(now, zone), None, "{zone}");
        }
    }
}
