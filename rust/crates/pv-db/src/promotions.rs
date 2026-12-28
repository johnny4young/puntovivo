//! Promotions repository mirroring `packages/server/src/services/promotions.ts`
//! and `packages/server/src/trpc/routers/promotions.ts`.

use std::collections::HashSet;

use chrono::{DateTime, NaiveDate, SecondsFormat, Utc};
use rusqlite::{Connection, OptionalExtension, Transaction, params, types::Value as SqlValue};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::dashboard::{parse_supported_timezone, resolve_utc_day_window};
use crate::locale::resolve_tenant_locale;
use crate::money::round_money;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug)]
pub enum PromotionError {
    BadRequest {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: &'static str,
        details: Option<Value>,
    },
    PreconditionFailed {
        error_code: &'static str,
        message: &'static str,
    },
    Db(DbError),
}

impl From<DbError> for PromotionError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for PromotionError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromotionRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub status: String,
    pub rule_kind: String,
    pub discount_pct: f64,
    pub discount_amount: Option<f64>,
    pub buy_quantity: Option<i64>,
    pub pay_quantity: Option<i64>,
    pub site_id: Option<String>,
    pub product_id: Option<String>,
    pub category_id: Option<String>,
    pub customer_id: Option<String>,
    pub min_quantity: f64,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub schedule_days: Option<Vec<i64>>,
    pub schedule_start_time: Option<String>,
    pub schedule_end_time: Option<String>,
    pub priority: i64,
    pub combinable: bool,
    pub source: String,
    pub source_price_suggestion_id: Option<String>,
    pub source_lot_id: Option<String>,
    pub version: i64,
    pub created_by: String,
    pub updated_by: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromotionListItem {
    #[serde(flatten)]
    pub promotion: PromotionRow,
    pub site_name: Option<String>,
    pub product_name: Option<String>,
    pub category_name: Option<String>,
    pub customer_name: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromotionListResponse {
    pub items: Vec<PromotionListItem>,
    pub total: i64,
    pub page: i64,
    pub per_page: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExpiryLotPromotionRow {
    pub id: String,
    pub source_lot_id: Option<String>,
    pub name: String,
    pub status: String,
    pub discount_pct: f64,
    pub version: i64,
}

#[derive(Debug, Clone)]
pub struct PromotionRuleInput {
    pub name: String,
    pub rule_kind: String,
    pub discount_pct: Option<f64>,
    pub discount_amount: Option<f64>,
    pub buy_quantity: Option<i64>,
    pub pay_quantity: Option<i64>,
    pub site_id: Option<String>,
    pub product_id: Option<String>,
    pub category_id: Option<String>,
    pub customer_id: Option<String>,
    pub min_quantity: f64,
    pub starts_at: Option<String>,
    pub ends_at: Option<String>,
    pub schedule_days: Option<Vec<i64>>,
    pub schedule_start_time: Option<String>,
    pub schedule_end_time: Option<String>,
    pub priority: i64,
    pub combinable: bool,
}

struct NormalizedRule {
    name: String,
    rule_kind: String,
    discount_pct: f64,
    discount_amount: Option<f64>,
    buy_quantity: Option<i64>,
    pay_quantity: Option<i64>,
    site_id: Option<String>,
    product_id: Option<String>,
    category_id: Option<String>,
    customer_id: Option<String>,
    min_quantity: f64,
    starts_at: Option<String>,
    ends_at: Option<String>,
    schedule_days: Option<Vec<i64>>,
    schedule_start_time: Option<String>,
    schedule_end_time: Option<String>,
    priority: i64,
    combinable: bool,
}

fn map_promotion_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PromotionRow> {
    let sched_raw: Option<String> = r.get(16)?;
    let schedule_days = sched_raw.and_then(|s| serde_json::from_str::<Vec<i64>>(&s).ok());
    Ok(PromotionRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        status: r.get(3)?,
        rule_kind: r.get(4)?,
        discount_pct: r.get(5)?,
        discount_amount: r.get(6)?,
        buy_quantity: r.get(7)?,
        pay_quantity: r.get(8)?,
        site_id: r.get(9)?,
        product_id: r.get(10)?,
        category_id: r.get(11)?,
        customer_id: r.get(12)?,
        min_quantity: r.get(13)?,
        starts_at: r.get(14)?,
        ends_at: r.get(15)?,
        schedule_days,
        schedule_start_time: r.get(17)?,
        schedule_end_time: r.get(18)?,
        priority: r.get(19)?,
        combinable: r.get::<_, i64>(20)? != 0,
        source: r.get(21)?,
        source_price_suggestion_id: r.get(22)?,
        source_lot_id: r.get(23)?,
        version: r.get(24)?,
        created_by: r.get(25)?,
        updated_by: r.get(26)?,
        created_at: r.get(27)?,
        updated_at: r.get(28)?,
    })
}

fn select_promotion(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<PromotionRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, name, status, rule_kind, discount_pct, discount_amount,
                    buy_quantity, pay_quantity, site_id, product_id, category_id, customer_id,
                    min_quantity, starts_at, ends_at, schedule_days, schedule_start_time,
                    schedule_end_time, priority, combinable, source, source_price_suggestion_id,
                    source_lot_id, version, created_by, updated_by, created_at, updated_at
             FROM promotions WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
            params![tenant_id, id],
            map_promotion_row,
        )
        .optional()?)
}

fn normalize_opt_trimmed(v: Option<&str>) -> Option<String> {
    v.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn normalize_timestamp(v: Option<&str>) -> Result<Option<String>, PromotionError> {
    let Some(trimmed) = normalize_opt_trimmed(v) else {
        return Ok(None);
    };
    let dt = DateTime::parse_from_rfc3339(&trimmed).map_err(|_| PromotionError::BadRequest {
        error_code: "PROMOTION_TARGET_INVALID",
        message: "Promotion dates must be valid timestamps",
        details: None,
    })?;
    Ok(Some(
        dt.with_timezone(&Utc)
            .to_rfc3339_opts(SecondsFormat::Millis, true),
    ))
}

fn is_valid_hhmm(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 5 || bytes[2] != b':' {
        return false;
    }
    let Ok(hh) = s[0..2].parse::<u8>() else {
        return false;
    };
    let Ok(mm) = s[3..5].parse::<u8>() else {
        return false;
    };
    hh <= 23 && mm <= 59
}

fn normalize_rule(input: &PromotionRuleInput) -> Result<NormalizedRule, PromotionError> {
    let rule_kind = input.rule_kind.clone();
    let discount_amount = if rule_kind == "fixed_amount" {
        input.discount_amount.map(round_money)
    } else {
        None
    };
    let buy_quantity = if rule_kind == "nxm" {
        input.buy_quantity
    } else {
        None
    };
    let pay_quantity = if rule_kind == "nxm" {
        input.pay_quantity
    } else {
        None
    };

    let discount_pct = if rule_kind == "nxm"
        && let (Some(buy), Some(pay)) = (buy_quantity, pay_quantity)
        && buy > pay
    {
        round_money(((buy - pay) as f64 / buy as f64) * 100.0).clamp(0.01, 99.99)
    } else if rule_kind == "fixed_amount" {
        100.0
    } else {
        round_money(input.discount_pct.unwrap_or(0.0))
    };

    let schedule_days = match &input.schedule_days {
        None => None,
        Some(days) if days.is_empty() => None,
        Some(days) => {
            let mut uniq: Vec<i64> = days
                .iter()
                .copied()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            uniq.sort_unstable();
            if uniq.iter().any(|&d| !(0..=6).contains(&d)) {
                return Err(PromotionError::BadRequest {
                    error_code: "PROMOTION_TARGET_INVALID",
                    message: "Schedule days must be integers between 0 and 6",
                    details: None,
                });
            }
            Some(uniq)
        }
    };

    let schedule_start_time = normalize_opt_trimmed(input.schedule_start_time.as_deref());
    if let Some(ref t) = schedule_start_time
        && !is_valid_hhmm(t)
    {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_TARGET_INVALID",
            message: "Schedule time must follow HH:MM 24-hour format",
            details: None,
        });
    }
    let schedule_end_time = normalize_opt_trimmed(input.schedule_end_time.as_deref());
    if let Some(ref t) = schedule_end_time
        && !is_valid_hhmm(t)
    {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_TARGET_INVALID",
            message: "Schedule time must follow HH:MM 24-hour format",
            details: None,
        });
    }

    let min_quantity = if rule_kind == "nxm"
        && let Some(buy) = buy_quantity
    {
        input.min_quantity.max(buy as f64)
    } else {
        input.min_quantity
    };

    let normalized = NormalizedRule {
        name: input.name.trim().to_string(),
        rule_kind,
        discount_pct,
        discount_amount,
        buy_quantity,
        pay_quantity,
        site_id: normalize_opt_trimmed(input.site_id.as_deref()),
        product_id: normalize_opt_trimmed(input.product_id.as_deref()),
        category_id: normalize_opt_trimmed(input.category_id.as_deref()),
        customer_id: normalize_opt_trimmed(input.customer_id.as_deref()),
        min_quantity,
        starts_at: normalize_timestamp(input.starts_at.as_deref())?,
        ends_at: normalize_timestamp(input.ends_at.as_deref())?,
        schedule_days,
        schedule_start_time,
        schedule_end_time,
        priority: input.priority,
        combinable: input.combinable,
    };

    assert_rule_shape(&normalized)?;
    Ok(normalized)
}

fn assert_rule_shape(rule: &NormalizedRule) -> Result<(), PromotionError> {
    if rule.name.is_empty() || rule.name.chars().count() > 120 {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_TARGET_INVALID",
            message: "Promotion name is required and must be concise",
            details: None,
        });
    }
    match rule.rule_kind.as_str() {
        "percentage" => {
            if !rule.discount_pct.is_finite()
                || rule.discount_pct <= 0.0
                || rule.discount_pct > 100.0
            {
                return Err(PromotionError::BadRequest {
                    error_code: "PROMOTION_TARGET_INVALID",
                    message: "Promotion discount must be between 0 and 100",
                    details: None,
                });
            }
        }
        "fixed_amount" => {
            if rule
                .discount_amount
                .is_none_or(|a| !a.is_finite() || a <= 0.0)
            {
                return Err(PromotionError::BadRequest {
                    error_code: "PROMOTION_TARGET_INVALID",
                    message: "Fixed-amount promotions require a positive discount amount",
                    details: None,
                });
            }
        }
        "nxm" => match (rule.buy_quantity, rule.pay_quantity) {
            (Some(buy), Some(pay)) if buy >= 2 && pay >= 1 && pay < buy => {}
            _ => {
                return Err(PromotionError::BadRequest {
                    error_code: "PROMOTION_TARGET_INVALID",
                    message: "NxM promotions require buyQuantity >= 2 and 1 <= payQuantity < buyQuantity",
                    details: None,
                });
            }
        },
        _ => {
            return Err(PromotionError::BadRequest {
                error_code: "PROMOTION_TARGET_INVALID",
                message: "Invalid promotion rule kind",
                details: None,
            });
        }
    }
    if !rule.min_quantity.is_finite() || rule.min_quantity <= 0.0 {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_TARGET_INVALID",
            message: "Promotion minimum quantity must be positive",
            details: None,
        });
    }
    if rule.product_id.is_some() && rule.category_id.is_some() {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_TARGET_INVALID",
            message: "A promotion may target a product or a category, not both",
            details: None,
        });
    }
    if let (Some(start), Some(end)) = (&rule.starts_at, &rule.ends_at)
        && start >= end
    {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_TARGET_INVALID",
            message: "Promotion end must be after its start",
            details: None,
        });
    }
    let has_start = rule.schedule_start_time.is_some();
    let has_end = rule.schedule_end_time.is_some();
    if has_start != has_end || (has_start && rule.schedule_start_time == rule.schedule_end_time) {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_TARGET_INVALID",
            message: "Recurring schedule requires distinct start and end times",
            details: None,
        });
    }
    Ok(())
}

fn assert_tenant_targets(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    product_id: Option<&str>,
    category_id: Option<&str>,
    customer_id: Option<&str>,
) -> Result<(), PromotionError> {
    if let Some(sid) = site_id {
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![sid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(PromotionError::BadRequest {
                error_code: "PROMOTION_TARGET_INVALID",
                message: "Promotion target does not belong to this business",
                details: None,
            });
        }
    }
    if let Some(pid) = product_id {
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![pid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(PromotionError::BadRequest {
                error_code: "PROMOTION_TARGET_INVALID",
                message: "Promotion target does not belong to this business",
                details: None,
            });
        }
    }
    if let Some(cid) = category_id {
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM categories WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(PromotionError::BadRequest {
                error_code: "PROMOTION_TARGET_INVALID",
                message: "Promotion target does not belong to this business",
                details: None,
            });
        }
    }
    if let Some(cust_id) = customer_id {
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM customers
                 WHERE id = ?1 AND tenant_id = ?2 AND privacy_status = 'active'
                 LIMIT 1",
                params![cust_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            return Err(PromotionError::BadRequest {
                error_code: "PROMOTION_TARGET_INVALID",
                message: "Promotion target does not belong to this business",
                details: None,
            });
        }
    }
    Ok(())
}

fn rule_audit_json(rule: &NormalizedRule, status: Option<&str>, version: i64) -> Value {
    let mut obj = json!({
        "name": rule.name,
        "ruleKind": rule.rule_kind,
        "discountPct": rule.discount_pct,
        "discountAmount": rule.discount_amount,
        "buyQuantity": rule.buy_quantity,
        "payQuantity": rule.pay_quantity,
        "siteId": rule.site_id,
        "productId": rule.product_id,
        "categoryId": rule.category_id,
        "customerId": rule.customer_id,
        "minQuantity": rule.min_quantity,
        "startsAt": rule.starts_at,
        "endsAt": rule.ends_at,
        "scheduleDays": rule.schedule_days,
        "scheduleStartTime": rule.schedule_start_time,
        "scheduleEndTime": rule.schedule_end_time,
        "priority": rule.priority,
        "combinable": rule.combinable,
        "version": version,
    });
    if let Some(st) = status
        && let Some(m) = obj.as_object_mut()
    {
        m.insert("status".to_string(), Value::String(st.to_string()));
    }
    obj
}

pub fn list_expiry_promotions_for_lots(
    conn: &Connection,
    tenant_id: &str,
    lot_ids: &[String],
) -> Result<Vec<ExpiryLotPromotionRow>, DbError> {
    let unique: Vec<&String> = {
        let mut seen = HashSet::new();
        lot_ids.iter().filter(|id| seen.insert(*id)).collect()
    };
    if unique.is_empty() {
        return Ok(Vec::new());
    }
    let ids_json = serde_json::to_string(&unique).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare(
        "SELECT id, source_lot_id, name, status, discount_pct, version
         FROM promotions
         WHERE tenant_id = ?1
           AND source = 'expiry'
           AND source_lot_id IN (SELECT value FROM json_each(?2))
           AND status <> 'archived'
         ORDER BY source_lot_id ASC, updated_at DESC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, ids_json], |r| {
            Ok(ExpiryLotPromotionRow {
                id: r.get(0)?,
                source_lot_id: r.get(1)?,
                name: r.get(2)?,
                status: r.get(3)?,
                discount_pct: r.get(4)?,
                version: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn list_promotions(
    conn: &Connection,
    tenant_id: &str,
    page: i64,
    per_page: i64,
    status: Option<&str>,
) -> Result<PromotionListResponse, DbError> {
    let mut conds = vec!["pr.tenant_id = ?".to_string()];
    let mut count_vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(st) = status {
        conds.push("pr.status = ?".to_string());
        count_vals.push(SqlValue::Text(st.to_string()));
    }
    let where_sql = conds.join(" AND ");
    let total: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM promotions pr WHERE {where_sql}"),
        rusqlite::params_from_iter(count_vals.iter().cloned()),
        |r| r.get(0),
    )?;

    let offset = (page - 1) * per_page;
    let mut vals: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(tenant_id.to_string()),
    ];
    vals.extend(count_vals);
    vals.push(SqlValue::Integer(per_page));
    vals.push(SqlValue::Integer(offset));

    let sql = format!(
        "SELECT pr.id, pr.tenant_id, pr.name, pr.status, pr.rule_kind, pr.discount_pct,
                pr.discount_amount, pr.buy_quantity, pr.pay_quantity, pr.site_id, pr.product_id,
                pr.category_id, pr.customer_id, pr.min_quantity, pr.starts_at, pr.ends_at,
                pr.schedule_days, pr.schedule_start_time, pr.schedule_end_time, pr.priority,
                pr.combinable, pr.source, pr.source_price_suggestion_id, pr.source_lot_id,
                pr.version, pr.created_by, pr.updated_by, pr.created_at, pr.updated_at,
                s.name, p.name, c.name, cu.name
         FROM promotions pr
         LEFT JOIN sites s ON s.id = pr.site_id AND s.tenant_id = ?
         LEFT JOIN products p ON p.id = pr.product_id AND p.tenant_id = ?
         LEFT JOIN categories c ON c.id = pr.category_id AND c.tenant_id = ?
         LEFT JOIN customers cu ON cu.id = pr.customer_id AND cu.tenant_id = ?
         WHERE {where_sql}
         ORDER BY pr.updated_at DESC, pr.id DESC
         LIMIT ? OFFSET ?"
    );
    let mut stmt = conn.prepare(&sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), |r| {
            let promotion = map_promotion_row(r)?;
            Ok(PromotionListItem {
                promotion,
                site_name: r.get(29)?,
                product_name: r.get(30)?,
                category_name: r.get(31)?,
                customer_name: r.get(32)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PromotionListResponse {
        items,
        total,
        page,
        per_page,
    })
}

pub fn create_promotion_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    input: &PromotionRuleInput,
) -> Result<PromotionRow, PromotionError> {
    let rule = normalize_rule(input)?;
    assert_tenant_targets(
        tx,
        tenant_id,
        rule.site_id.as_deref(),
        rule.product_id.as_deref(),
        rule.category_id.as_deref(),
        rule.customer_id.as_deref(),
    )?;

    let id = nanoid_21();
    let now = now_iso_utc();
    let sched_json = rule
        .schedule_days
        .as_ref()
        .map(|d| serde_json::to_string(d).unwrap_or_else(|_| "[]".to_string()));
    tx.execute(
        "INSERT INTO promotions (
            id, tenant_id, name, status, rule_kind, discount_pct, discount_amount,
            buy_quantity, pay_quantity, site_id, product_id, category_id, customer_id,
            min_quantity, starts_at, ends_at, schedule_days, schedule_start_time,
            schedule_end_time, priority, combinable, source, source_price_suggestion_id,
            source_lot_id, version, created_by, updated_by, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, 'draft', ?4, ?5, ?6,
            ?7, ?8, ?9, ?10, ?11, ?12,
            ?13, ?14, ?15, ?16, ?17,
            ?18, ?19, ?20, 'manual', NULL,
            NULL, 1, ?21, ?21, ?22, ?22
         )",
        params![
            id,
            tenant_id,
            rule.name,
            rule.rule_kind,
            rule.discount_pct,
            rule.discount_amount,
            rule.buy_quantity,
            rule.pay_quantity,
            rule.site_id,
            rule.product_id,
            rule.category_id,
            rule.customer_id,
            rule.min_quantity,
            rule.starts_at,
            rule.ends_at,
            sched_json,
            rule.schedule_start_time,
            rule.schedule_end_time,
            rule.priority,
            i64::from(rule.combinable),
            actor_id,
            now,
        ],
    )?;

    let after = rule_audit_json(&rule, Some("draft"), 1);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "promotion.create",
            resource_type: "promotion",
            resource_id: &id,
            before: None,
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let created = select_promotion(tx, tenant_id, &id)?.ok_or(PromotionError::BadRequest {
        error_code: "PROMOTION_NOT_FOUND",
        message: "Promotion not found after mutation",
        details: None,
    })?;
    let sync_val = serde_json::to_value(&created).unwrap_or_else(|_| json!({}));
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "promotions",
            entity_id: &id,
            operation: "create",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    Ok(created)
}

#[allow(clippy::too_many_arguments)]
pub fn update_promotion_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    id: &str,
    version: i64,
    input: &PromotionRuleInput,
) -> Result<PromotionRow, PromotionError> {
    let rule = normalize_rule(input)?;
    let current = select_promotion(tx, tenant_id, id)?.ok_or(PromotionError::BadRequest {
        error_code: "PROMOTION_NOT_FOUND",
        message: "Promotion not found",
        details: None,
    })?;
    if current.source != "manual" || !matches!(current.status.as_str(), "draft" | "paused") {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "Only draft or paused manual promotions can be edited",
            details: None,
        });
    }
    assert_tenant_targets(
        tx,
        tenant_id,
        rule.site_id.as_deref(),
        rule.product_id.as_deref(),
        rule.category_id.as_deref(),
        rule.customer_id.as_deref(),
    )?;

    let now = now_iso_utc();
    let sched_json = rule
        .schedule_days
        .as_ref()
        .map(|d| serde_json::to_string(d).unwrap_or_else(|_| "[]".to_string()));
    let changes = tx.execute(
        "UPDATE promotions
         SET name = ?1, rule_kind = ?2, discount_pct = ?3, discount_amount = ?4,
             buy_quantity = ?5, pay_quantity = ?6, site_id = ?7, product_id = ?8,
             category_id = ?9, customer_id = ?10, min_quantity = ?11, starts_at = ?12,
             ends_at = ?13, schedule_days = ?14, schedule_start_time = ?15,
             schedule_end_time = ?16, priority = ?17, combinable = ?18,
             version = ?19, updated_by = ?20, updated_at = ?21
         WHERE tenant_id = ?22 AND id = ?23 AND version = ?24 AND status = ?25",
        params![
            rule.name,
            rule.rule_kind,
            rule.discount_pct,
            rule.discount_amount,
            rule.buy_quantity,
            rule.pay_quantity,
            rule.site_id,
            rule.product_id,
            rule.category_id,
            rule.customer_id,
            rule.min_quantity,
            rule.starts_at,
            rule.ends_at,
            sched_json,
            rule.schedule_start_time,
            rule.schedule_end_time,
            rule.priority,
            i64::from(rule.combinable),
            current.version + 1,
            actor_id,
            now,
            tenant_id,
            id,
            version,
            current.status,
        ],
    )?;
    if changes != 1 {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "Promotion changed; reload before editing",
            details: None,
        });
    }

    let before_val = serde_json::to_value(&current).unwrap_or_else(|_| json!({}));
    let after_val = rule_audit_json(&rule, None, current.version + 1);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "promotion.update",
            resource_type: "promotion",
            resource_id: id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let updated = select_promotion(tx, tenant_id, id)?.ok_or(PromotionError::BadRequest {
        error_code: "PROMOTION_NOT_FOUND",
        message: "Promotion not found after mutation",
        details: None,
    })?;
    let sync_val = serde_json::to_value(&updated).unwrap_or_else(|_| json!({}));
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "promotions",
            entity_id: id,
            operation: "update",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    Ok(updated)
}

#[allow(clippy::too_many_arguments)]
pub fn transition_promotion_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    id: &str,
    version: i64,
    next_status: &str,
) -> Result<PromotionRow, PromotionError> {
    let current = select_promotion(tx, tenant_id, id)?.ok_or(PromotionError::BadRequest {
        error_code: "PROMOTION_NOT_FOUND",
        message: "Promotion not found",
        details: None,
    })?;
    let allowed = matches!(
        (current.status.as_str(), next_status),
        ("draft", "active" | "archived")
            | ("active", "paused" | "archived")
            | ("paused", "active" | "archived")
    );
    if !allowed {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "Promotion status transition is not allowed",
            details: Some(json!({
                "current": current.status,
                "requested": next_status,
            })),
        });
    }
    if next_status == "active" {
        assert_tenant_targets(
            tx,
            tenant_id,
            current.site_id.as_deref(),
            current.product_id.as_deref(),
            current.category_id.as_deref(),
            current.customer_id.as_deref(),
        )?;
    }

    let now = now_iso_utc();
    let changes = tx.execute(
        "UPDATE promotions
         SET status = ?1, version = ?2, updated_by = ?3, updated_at = ?4
         WHERE tenant_id = ?5 AND id = ?6 AND version = ?7 AND status = ?8",
        params![
            next_status,
            current.version + 1,
            actor_id,
            now,
            tenant_id,
            id,
            version,
            current.status,
        ],
    )?;
    if changes != 1 {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "Promotion changed; reload before continuing",
            details: None,
        });
    }

    let before_val = json!({ "status": current.status, "version": current.version });
    let after_val = json!({ "status": next_status, "version": current.version + 1 });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "promotion.status_changed",
            resource_type: "promotion",
            resource_id: id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let updated = select_promotion(tx, tenant_id, id)?.ok_or(PromotionError::BadRequest {
        error_code: "PROMOTION_NOT_FOUND",
        message: "Promotion not found after mutation",
        details: None,
    })?;
    let sync_val = serde_json::to_value(&updated).unwrap_or_else(|_| json!({}));
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "promotions",
            entity_id: id,
            operation: "update",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    Ok(updated)
}

fn is_iso_date_only(s: &str) -> bool {
    s.len() == 10 && NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

fn is_lot_expired_at(expires_at: Option<&str>, now_dt: DateTime<Utc>, business_date: &str) -> bool {
    let Some(exp) = expires_at else {
        return false;
    };
    if is_iso_date_only(exp) {
        if !is_iso_date_only(business_date) {
            return true;
        }
        return exp < business_date;
    }
    let Ok(exp_dt) = DateTime::parse_from_rfc3339(exp) else {
        return true;
    };
    exp_dt.with_timezone(&Utc) <= now_dt
}

pub fn activate_expiry_suggestion_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    suggestion_id: &str,
) -> Result<PromotionRow, PromotionError> {
    let locale = resolve_tenant_locale(tx, tenant_id)?;
    let Some(tz) = parse_supported_timezone(&locale.timezone) else {
        return Err(PromotionError::PreconditionFailed {
            error_code: "TENANT_TIMEZONE_INVALID",
            message: "Tenant business timezone is unsupported",
        });
    };
    let now_dt = Utc::now();
    let now_iso = now_dt.to_rfc3339_opts(SecondsFormat::Millis, true);
    let business_date = now_dt.with_timezone(&tz).format("%Y-%m-%d").to_string();

    let settings_raw: Option<String> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?
        .flatten();
    let settings: Value = settings_raw
        .as_deref()
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_else(|| json!({}));

    struct SuggestionJoin {
        id: String,
        status: String,
        promotion_id: Option<String>,
        site_id: String,
        product_id: String,
        lot_id: String,
        lot_number: String,
        lot_status: String,
        on_hand: f64,
        expires_at: Option<String>,
        discount_pct: f64,
        product_name: String,
    }
    let suggestion = tx
        .query_row(
            "SELECT ps.id, ps.status, ps.promotion_id, ps.site_id, ps.product_id, ps.lot_id,
                    il.lot_number, il.status, il.on_hand, il.expires_at, ps.discount_pct, p.name
             FROM price_suggestions ps
             INNER JOIN inventory_lots il ON il.id = ps.lot_id AND il.tenant_id = ?1
             INNER JOIN products p ON p.id = ps.product_id AND p.tenant_id = ?1
             WHERE ps.tenant_id = ?1 AND ps.id = ?2
             LIMIT 1",
            params![tenant_id, suggestion_id],
            |r| {
                Ok(SuggestionJoin {
                    id: r.get(0)?,
                    status: r.get(1)?,
                    promotion_id: r.get(2)?,
                    site_id: r.get(3)?,
                    product_id: r.get(4)?,
                    lot_id: r.get(5)?,
                    lot_number: r.get(6)?,
                    lot_status: r.get(7)?,
                    on_hand: r.get(8)?,
                    expires_at: r.get(9)?,
                    discount_pct: r.get(10)?,
                    product_name: r.get(11)?,
                })
            },
        )
        .optional()?;

    let Some(suggestion) = suggestion else {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "Active price suggestion not found",
            details: None,
        });
    };
    if suggestion.status != "active" || suggestion.promotion_id.is_some() {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "Active price suggestion not found",
            details: None,
        });
    }

    let medicine_profile: Option<String> = tx
        .query_row(
            "SELECT product_id FROM pharmacy_product_profiles
             WHERE tenant_id = ?1 AND product_id = ?2 LIMIT 1",
            params![tenant_id, suggestion.product_id],
            |r| r.get(0),
        )
        .optional()?;
    if settings.get("businessType").and_then(Value::as_str) == Some("pharmacy")
        || medicine_profile.is_some()
    {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_EXPIRY_PHARMACY_FORBIDDEN",
            message: "Expiry suggestions cannot become promotions for pharmacy medicines or tenants",
            details: None,
        });
    }

    let existing_expiry: Option<String> = tx
        .query_row(
            "SELECT id FROM promotions
             WHERE tenant_id = ?1 AND source = 'expiry' AND source_lot_id = ?2 AND status <> 'archived'
             LIMIT 1",
            params![tenant_id, suggestion.lot_id],
            |r| r.get(0),
        )
        .optional()?;
    if existing_expiry.is_some() {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "The lot already has a non-archived expiry promotion",
            details: None,
        });
    }

    if suggestion.lot_status != "active"
        || suggestion.on_hand <= 0.0
        || is_lot_expired_at(suggestion.expires_at.as_deref(), now_dt, &business_date)
    {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "The suggested lot is no longer sellable",
            details: None,
        });
    }

    let ends_at = match suggestion.expires_at.as_deref() {
        None => None,
        Some(exp) if is_iso_date_only(exp) => NaiveDate::parse_from_str(exp, "%Y-%m-%d")
            .ok()
            .and_then(|d| resolve_utc_day_window(d, tz))
            .map(|w| w.end_exclusive_iso),
        Some(exp) => Some(exp.to_string()),
    };

    let promotion_id = nanoid_21();
    let name = format!(
        "Expiry · {} · {}",
        suggestion.product_name, suggestion.lot_number
    );
    tx.execute(
        "INSERT INTO promotions (
            id, tenant_id, name, status, rule_kind, discount_pct, discount_amount,
            buy_quantity, pay_quantity, site_id, product_id, category_id, customer_id,
            min_quantity, starts_at, ends_at, schedule_days, schedule_start_time,
            schedule_end_time, priority, combinable, source, source_price_suggestion_id,
            source_lot_id, version, created_by, updated_by, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, 'active', 'percentage', ?4, NULL,
            NULL, NULL, ?5, ?6, NULL, NULL,
            1, ?7, ?8, NULL, NULL,
            NULL, 1000, 0, 'expiry', ?9,
            ?10, 1, ?11, ?11, ?7, ?7
         )",
        params![
            promotion_id,
            tenant_id,
            name,
            suggestion.discount_pct,
            suggestion.site_id,
            suggestion.product_id,
            now_iso,
            ends_at,
            suggestion.id,
            suggestion.lot_id,
            actor_id,
        ],
    )?;

    let converted = tx.execute(
        "UPDATE price_suggestions
         SET status = 'converted', promotion_id = ?1, updated_at = ?2
         WHERE tenant_id = ?3 AND id = ?4 AND status = 'active' AND promotion_id IS NULL",
        params![promotion_id, now_iso, tenant_id, suggestion.id],
    )?;
    if converted != 1 {
        return Err(PromotionError::BadRequest {
            error_code: "PROMOTION_STATE_INVALID",
            message: "The suggestion changed during approval",
            details: None,
        });
    }

    let before_val = json!({ "suggestionId": suggestion.id, "status": "active" });
    let after_val = json!({
        "promotionId": promotion_id,
        "status": "active",
        "discountPct": suggestion.discount_pct,
    });
    let meta_val = json!({
        "lotId": suggestion.lot_id,
        "productId": suggestion.product_id,
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "inventory.lot.discount_promotion_activated",
            resource_type: "promotion",
            resource_id: &promotion_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: Some(&meta_val),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let created =
        select_promotion(tx, tenant_id, &promotion_id)?.ok_or(PromotionError::BadRequest {
            error_code: "PROMOTION_NOT_FOUND",
            message: "Promotion not found after mutation",
            details: None,
        })?;
    let sync_val = serde_json::to_value(&created).unwrap_or_else(|_| json!({}));
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "promotions",
            entity_id: &promotion_id,
            operation: "create",
            data: &sync_val,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_nxm_and_fixed_amount_promotions() {
        let nxm = normalize_rule(&PromotionRuleInput {
            name: "  3x2 Bebidas  ".to_string(),
            rule_kind: "nxm".to_string(),
            discount_pct: None,
            discount_amount: None,
            buy_quantity: Some(3),
            pay_quantity: Some(2),
            site_id: None,
            product_id: None,
            category_id: None,
            customer_id: None,
            min_quantity: 1.0,
            starts_at: None,
            ends_at: None,
            schedule_days: Some(vec![5, 1, 5]),
            schedule_start_time: Some("09:00".to_string()),
            schedule_end_time: Some("18:00".to_string()),
            priority: 10,
            combinable: false,
        })
        .unwrap();
        assert_eq!(nxm.name, "3x2 Bebidas");
        assert!((nxm.discount_pct - 33.33).abs() < 1e-6);
        assert_eq!(nxm.min_quantity, 3.0);
        assert_eq!(nxm.schedule_days, Some(vec![1, 5]));

        let fixed = normalize_rule(&PromotionRuleInput {
            name: "Desc $5000".to_string(),
            rule_kind: "fixed_amount".to_string(),
            discount_pct: None,
            discount_amount: Some(5000.004),
            buy_quantity: None,
            pay_quantity: None,
            site_id: None,
            product_id: None,
            category_id: None,
            customer_id: None,
            min_quantity: 1.0,
            starts_at: None,
            ends_at: None,
            schedule_days: None,
            schedule_start_time: None,
            schedule_end_time: None,
            priority: 0,
            combinable: true,
        })
        .unwrap();
        assert_eq!(fixed.discount_pct, 100.0);
        assert_eq!(fixed.discount_amount, Some(5000.0));
    }
}
