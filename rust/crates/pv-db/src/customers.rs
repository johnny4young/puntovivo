//! Customer read and mutation repository mirroring
//! `packages/server/src/trpc/routers/customers.ts` and
//! `packages/server/src/application/customers/createCustomer.ts`.

use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params,
    types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::money::round_money;
use crate::sales_create::resolve_tenant_currency_code;
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx, validated_payload};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
    pub tax_id: Option<String>,
    pub identification_type_id: Option<String>,
    pub person_type_id: Option<String>,
    pub regime_type_id: Option<String>,
    pub client_type_id: Option<String>,
    pub commercial_activity_id: Option<String>,
    pub notes: Option<String>,
    pub credit_limit: f64,
    pub credit_limit_currency_code: Option<String>,
    pub default_credit_term_days: Option<i64>,
    pub price_tier: i64,
    pub is_active: Option<bool>,
    pub privacy_status: String,
    pub privacy_disposed_at: Option<String>,
    pub version: i64,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct ListCustomersInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListCustomersResult {
    pub items: Vec<CustomerRow>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

const CUSTOMER_SELECT: &str = "
    SELECT id, tenant_id, name, email, phone, address, city, state, postal_code,
           country, tax_id, identification_type_id, person_type_id, regime_type_id,
           client_type_id, commercial_activity_id, notes, credit_limit,
           credit_limit_currency_code, default_credit_term_days, price_tier,
           is_active, privacy_status, privacy_disposed_at, version,
           sync_status, sync_version, created_at, updated_at
    FROM customers
";

fn map_customer_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<CustomerRow> {
    let is_active_raw: Option<i64> = r.get(21)?;
    Ok(CustomerRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        email: r.get(3)?,
        phone: r.get(4)?,
        address: r.get(5)?,
        city: r.get(6)?,
        state: r.get(7)?,
        postal_code: r.get(8)?,
        country: r.get(9)?,
        tax_id: r.get(10)?,
        identification_type_id: r.get(11)?,
        person_type_id: r.get(12)?,
        regime_type_id: r.get(13)?,
        client_type_id: r.get(14)?,
        commercial_activity_id: r.get(15)?,
        notes: r.get(16)?,
        credit_limit: r.get(17)?,
        credit_limit_currency_code: r.get(18)?,
        default_credit_term_days: r.get(19)?,
        price_tier: r.get(20)?,
        is_active: is_active_raw.map(|v| v != 0),
        privacy_status: r.get(22)?,
        privacy_disposed_at: r.get(23)?,
        version: r.get(24)?,
        sync_status: r.get(25)?,
        sync_version: r.get(26)?,
        created_at: r.get(27)?,
        updated_at: r.get(28)?,
    })
}

pub fn list_customers(
    conn: &Connection,
    tenant_id: &str,
    input: &ListCustomersInput,
) -> Result<ListCustomersResult, DbError> {
    let mut conds = vec![
        "tenant_id = ?".to_string(),
        "privacy_status = 'active'".to_string(),
    ];
    let mut values: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];

    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(name LIKE ? OR email LIKE ? OR phone LIKE ? OR tax_id LIKE ?)".to_string());
        for _ in 0..4 {
            values.push(SqlValue::Text(pat.clone()));
        }
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        values.push(SqlValue::Integer(i64::from(active)));
    }

    let where_sql = conds.join(" AND ");
    let count_sql = format!("SELECT COUNT(*) FROM customers WHERE {where_sql}");
    let total_items: i64 = conn.query_row(
        &count_sql,
        rusqlite::params_from_iter(values.iter().cloned()),
        |r| r.get(0),
    )?;

    let offset = (input.page - 1) * input.per_page;
    let mut page_values = values;
    page_values.push(SqlValue::Integer(input.per_page));
    page_values.push(SqlValue::Integer(offset));

    let list_sql = format!("{CUSTOMER_SELECT} WHERE {where_sql} LIMIT ? OFFSET ?");
    let mut stmt = conn.prepare(&list_sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(page_values), map_customer_row)?
        .collect::<Result<Vec<_>, _>>()?;

    let total_pages = if total_items == 0 {
        0
    } else {
        (total_items + input.per_page - 1) / input.per_page
    };

    Ok(ListCustomersResult {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages,
    })
}

pub fn get_customer_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<CustomerRow>, DbError> {
    let sql = format!("{CUSTOMER_SELECT} WHERE id = ?1 AND tenant_id = ?2 LIMIT 1");
    Ok(conn
        .query_row(&sql, params![id, tenant_id], map_customer_row)
        .optional()?)
}

pub fn search_customers(
    conn: &Connection,
    tenant_id: &str,
    q: &str,
    limit: i64,
    is_active: Option<bool>,
) -> Result<Vec<CustomerRow>, DbError> {
    let pat = format!("%{q}%");
    let mut conds = vec![
        "tenant_id = ?".to_string(),
        "privacy_status = 'active'".to_string(),
        "(name LIKE ? OR email LIKE ? OR phone LIKE ? OR tax_id LIKE ?)".to_string(),
    ];
    let mut values: Vec<SqlValue> = vec![
        SqlValue::Text(tenant_id.to_string()),
        SqlValue::Text(pat.clone()),
        SqlValue::Text(pat.clone()),
        SqlValue::Text(pat.clone()),
        SqlValue::Text(pat),
    ];
    if let Some(active) = is_active {
        conds.push("is_active = ?".to_string());
        values.push(SqlValue::Integer(i64::from(active)));
    }
    values.push(SqlValue::Integer(limit));

    let sql = format!(
        "{CUSTOMER_SELECT} WHERE {} ORDER BY name ASC LIMIT ?",
        conds.join(" AND ")
    );
    let mut stmt = conn.prepare(&sql)?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(values), map_customer_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateCustomerInput {
    pub name: String,
    pub email: Option<String>,
    pub phone: Option<String>,
    pub address: Option<String>,
    pub city: Option<String>,
    pub state: Option<String>,
    pub postal_code: Option<String>,
    pub country: Option<String>,
    pub tax_id: Option<String>,
    pub identification_type_id: Option<String>,
    pub person_type_id: Option<String>,
    pub regime_type_id: Option<String>,
    pub client_type_id: Option<String>,
    pub commercial_activity_id: Option<String>,
    pub notes: Option<String>,
    pub credit_limit: Option<f64>,
    pub default_credit_term_days: Option<i64>,
    pub price_tier: Option<i64>,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateCustomerInput {
    pub id: String,
    pub version: i64,
    pub name: Option<String>,
    pub email: Option<Option<String>>,
    pub phone: Option<Option<String>>,
    pub address: Option<Option<String>>,
    pub city: Option<Option<String>>,
    pub state: Option<Option<String>>,
    pub postal_code: Option<Option<String>>,
    pub country: Option<Option<String>>,
    pub tax_id: Option<Option<String>>,
    pub identification_type_id: Option<Option<String>>,
    pub person_type_id: Option<Option<String>>,
    pub regime_type_id: Option<Option<String>>,
    pub client_type_id: Option<Option<String>>,
    pub commercial_activity_id: Option<Option<String>>,
    pub notes: Option<Option<String>>,
    pub credit_limit: Option<f64>,
    pub default_credit_term_days: Option<Option<i64>>,
    pub price_tier: Option<i64>,
    pub is_active: Option<bool>,
}

#[derive(Debug)]
pub enum CustomerMutationError {
    NotFound,
    StaleVersion { expected: i64 },
    InvalidCatalog { label: &'static str },
    Db(DbError),
}

impl From<DbError> for CustomerMutationError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for CustomerMutationError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

fn validate_customer_catalog_code(
    conn: &Connection,
    tenant_id: &str,
    table: &str,
    code: Option<&str>,
    label: &'static str,
) -> Result<Option<String>, CustomerMutationError> {
    let Some(raw) = code else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    let sql =
        format!("SELECT code, is_active FROM {table} WHERE tenant_id = ?1 AND code = ?2 LIMIT 1");
    let found: Option<(String, Option<i64>)> = conn
        .query_row(&sql, params![tenant_id, raw], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()?;
    match found {
        Some((matched_code, is_active)) if is_active != Some(0) => Ok(Some(matched_code)),
        _ => Err(CustomerMutationError::InvalidCatalog { label }),
    }
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CustomerSyncContext<'a> {
    pub device_id: Option<&'a str>,
    pub idempotency_key: Option<&'a str>,
    pub operation_id: Option<&'a str>,
}

pub fn create_customer_tx(
    conn: &mut Connection,
    tenant_id: &str,
    input: &CreateCustomerInput,
    raw_sync_data: &Value,
) -> Result<CustomerRow, CustomerMutationError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let created = create_customer_in_tx(
        &tx,
        tenant_id,
        input,
        raw_sync_data,
        CustomerSyncContext::default(),
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn create_customer_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    input: &CreateCustomerInput,
    raw_sync_data: &Value,
    sync_ctx: CustomerSyncContext<'_>,
) -> Result<CustomerRow, CustomerMutationError> {
    let identification_type_code = validate_customer_catalog_code(
        tx,
        tenant_id,
        "identification_types",
        input.identification_type_id.as_deref(),
        "identification type",
    )?;
    let person_type_code = validate_customer_catalog_code(
        tx,
        tenant_id,
        "person_types",
        input.person_type_id.as_deref(),
        "person type",
    )?;
    let regime_type_code = validate_customer_catalog_code(
        tx,
        tenant_id,
        "regime_types",
        input.regime_type_id.as_deref(),
        "regime type",
    )?;
    let client_type_code = validate_customer_catalog_code(
        tx,
        tenant_id,
        "client_types",
        input.client_type_id.as_deref(),
        "client type",
    )?;
    let commercial_activity_code = validate_customer_catalog_code(
        tx,
        tenant_id,
        "commercial_activities",
        input.commercial_activity_id.as_deref(),
        "commercial activity",
    )?;

    let normalized_credit_limit = round_money(input.credit_limit.unwrap_or(0.0));
    let credit_limit_currency_code = if normalized_credit_limit > 0.0 {
        Some(resolve_tenant_currency_code(tx, tenant_id)?)
    } else {
        None
    };

    let now = now_iso_utc();
    let id = nanoid_21();
    let price_tier = input.price_tier.unwrap_or(1);

    tx.execute(
        "INSERT INTO customers (
            id, tenant_id, name, email, phone, address, city, state, postal_code,
            country, tax_id, identification_type_id, person_type_id, regime_type_id,
            client_type_id, commercial_activity_id, notes, credit_limit,
            credit_limit_currency_code, default_credit_term_days, price_tier,
            is_active, sync_status, sync_version, created_at, updated_at
         ) VALUES (
            ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9,
            ?10, ?11, ?12, ?13, ?14,
            ?15, ?16, ?17, ?18,
            ?19, ?20, ?21,
            ?22, 'pending', 1, ?23, ?23
         )",
        params![
            id,
            tenant_id,
            input.name,
            input.email,
            input.phone,
            input.address,
            input.city,
            input.state,
            input.postal_code,
            input.country,
            input.tax_id,
            identification_type_code,
            person_type_code,
            regime_type_code,
            client_type_code,
            commercial_activity_code,
            input.notes,
            normalized_credit_limit,
            credit_limit_currency_code,
            input.default_credit_term_days,
            price_tier,
            i64::from(input.is_active),
            now,
        ],
    )?;

    let mut sync_obj = validated_payload(input, raw_sync_data)?;
    sync_obj.insert("id".to_string(), json!(id));
    let sync_payload = Value::Object(sync_obj);
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "customers",
            entity_id: &id,
            operation: "create",
            data: &sync_payload,
            device_id: sync_ctx.device_id,
            idempotency_key: sync_ctx.idempotency_key,
            operation_id: sync_ctx.operation_id,
        },
    )?;

    get_customer_by_id(tx, tenant_id, &id)?.ok_or(CustomerMutationError::NotFound)
}

pub fn update_customer_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    input: &UpdateCustomerInput,
) -> Result<CustomerRow, CustomerMutationError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = get_customer_by_id(&tx, tenant_id, &input.id)?;
    let Some(existing) = existing.filter(|c| c.privacy_status == "active") else {
        return Err(CustomerMutationError::NotFound);
    };
    if existing.version != input.version {
        return Err(CustomerMutationError::StaleVersion {
            expected: input.version,
        });
    }

    let identification_type_code = match &input.identification_type_id {
        Some(opt) => Some(validate_customer_catalog_code(
            &tx,
            tenant_id,
            "identification_types",
            opt.as_deref(),
            "identification type",
        )?),
        None => None,
    };
    let person_type_code = match &input.person_type_id {
        Some(opt) => Some(validate_customer_catalog_code(
            &tx,
            tenant_id,
            "person_types",
            opt.as_deref(),
            "person type",
        )?),
        None => None,
    };
    let regime_type_code = match &input.regime_type_id {
        Some(opt) => Some(validate_customer_catalog_code(
            &tx,
            tenant_id,
            "regime_types",
            opt.as_deref(),
            "regime type",
        )?),
        None => None,
    };
    let client_type_code = match &input.client_type_id {
        Some(opt) => Some(validate_customer_catalog_code(
            &tx,
            tenant_id,
            "client_types",
            opt.as_deref(),
            "client type",
        )?),
        None => None,
    };
    let commercial_activity_code = match &input.commercial_activity_id {
        Some(opt) => Some(validate_customer_catalog_code(
            &tx,
            tenant_id,
            "commercial_activities",
            opt.as_deref(),
            "commercial activity",
        )?),
        None => None,
    };

    let now = now_iso_utc();
    let next_sync_version = existing.sync_version.unwrap_or(0) + 1;
    let next_version = input.version + 1;

    let next_name = input.name.clone().unwrap_or_else(|| existing.name.clone());
    let next_email = input
        .email
        .clone()
        .unwrap_or_else(|| existing.email.clone());
    let next_phone = input
        .phone
        .clone()
        .unwrap_or_else(|| existing.phone.clone());
    let next_address = input
        .address
        .clone()
        .unwrap_or_else(|| existing.address.clone());
    let next_city = input.city.clone().unwrap_or_else(|| existing.city.clone());
    let next_state = input
        .state
        .clone()
        .unwrap_or_else(|| existing.state.clone());
    let next_postal_code = input
        .postal_code
        .clone()
        .unwrap_or_else(|| existing.postal_code.clone());
    let next_country = input
        .country
        .clone()
        .unwrap_or_else(|| existing.country.clone());
    let next_tax_id = input
        .tax_id
        .clone()
        .unwrap_or_else(|| existing.tax_id.clone());
    let next_id_type = identification_type_code
        .clone()
        .unwrap_or_else(|| existing.identification_type_id.clone());
    let next_person_type = person_type_code
        .clone()
        .unwrap_or_else(|| existing.person_type_id.clone());
    let next_regime_type = regime_type_code
        .clone()
        .unwrap_or_else(|| existing.regime_type_id.clone());
    let next_client_type = client_type_code
        .clone()
        .unwrap_or_else(|| existing.client_type_id.clone());
    let next_comm_activity = commercial_activity_code
        .clone()
        .unwrap_or_else(|| existing.commercial_activity_id.clone());
    let next_notes = input
        .notes
        .clone()
        .unwrap_or_else(|| existing.notes.clone());

    let (next_credit_limit, next_credit_currency) = if let Some(raw_lim) = input.credit_limit {
        let lim = round_money(raw_lim);
        let curr = if lim > 0.0 {
            Some(resolve_tenant_currency_code(&tx, tenant_id)?)
        } else {
            None
        };
        (lim, curr)
    } else {
        (
            existing.credit_limit,
            existing.credit_limit_currency_code.clone(),
        )
    };
    let next_credit_term_days = input
        .default_credit_term_days
        .unwrap_or(existing.default_credit_term_days);
    let next_price_tier = input.price_tier.unwrap_or(existing.price_tier);
    let next_is_active = input.is_active.or(existing.is_active).unwrap_or(true);

    let price_tier_changed = input.price_tier.is_some() && next_price_tier != existing.price_tier;
    let credit_limit_changed =
        input.credit_limit.is_some() && (next_credit_limit - existing.credit_limit).abs() > 1e-9;
    let credit_term_changed = input.default_credit_term_days.is_some()
        && next_credit_term_days != existing.default_credit_term_days;
    let name_changed = next_name != existing.name;

    let mut sync_map = Map::new();
    sync_map.insert("id".to_string(), json!(input.id));
    sync_map.insert("updatedAt".to_string(), json!(now));
    sync_map.insert("syncStatus".to_string(), json!("pending"));
    sync_map.insert("syncVersion".to_string(), json!(next_sync_version));
    sync_map.insert("version".to_string(), json!(next_version));
    if let Some(ref v) = input.name {
        sync_map.insert("name".to_string(), json!(v));
    }
    if let Some(ref v) = input.email {
        sync_map.insert("email".to_string(), json!(v));
    }
    if let Some(ref v) = input.phone {
        sync_map.insert("phone".to_string(), json!(v));
    }
    if let Some(ref v) = input.address {
        sync_map.insert("address".to_string(), json!(v));
    }
    if let Some(ref v) = input.city {
        sync_map.insert("city".to_string(), json!(v));
    }
    if let Some(ref v) = input.state {
        sync_map.insert("state".to_string(), json!(v));
    }
    if let Some(ref v) = input.postal_code {
        sync_map.insert("postalCode".to_string(), json!(v));
    }
    if let Some(ref v) = input.country {
        sync_map.insert("country".to_string(), json!(v));
    }
    if let Some(ref v) = input.tax_id {
        sync_map.insert("taxId".to_string(), json!(v));
    }
    if let Some(ref v) = identification_type_code {
        sync_map.insert("identificationTypeId".to_string(), json!(v));
    }
    if let Some(ref v) = person_type_code {
        sync_map.insert("personTypeId".to_string(), json!(v));
    }
    if let Some(ref v) = regime_type_code {
        sync_map.insert("regimeTypeId".to_string(), json!(v));
    }
    if let Some(ref v) = client_type_code {
        sync_map.insert("clientTypeId".to_string(), json!(v));
    }
    if let Some(ref v) = commercial_activity_code {
        sync_map.insert("commercialActivityId".to_string(), json!(v));
    }
    if let Some(ref v) = input.notes {
        sync_map.insert("notes".to_string(), json!(v));
    }
    if input.credit_limit.is_some() {
        sync_map.insert("creditLimit".to_string(), json!(next_credit_limit));
        sync_map.insert(
            "creditLimitCurrencyCode".to_string(),
            json!(next_credit_currency),
        );
    }
    if input.default_credit_term_days.is_some() {
        sync_map.insert(
            "defaultCreditTermDays".to_string(),
            json!(next_credit_term_days),
        );
    }
    if let Some(v) = input.price_tier {
        sync_map.insert("priceTier".to_string(), json!(v));
    }
    if let Some(v) = input.is_active {
        sync_map.insert("isActive".to_string(), json!(v));
    }
    let sync_payload = Value::Object(sync_map);

    let changed = tx.execute(
        "UPDATE customers
         SET name = ?1, email = ?2, phone = ?3, address = ?4, city = ?5,
             state = ?6, postal_code = ?7, country = ?8, tax_id = ?9,
             identification_type_id = ?10, person_type_id = ?11, regime_type_id = ?12,
             client_type_id = ?13, commercial_activity_id = ?14, notes = ?15,
             credit_limit = ?16, credit_limit_currency_code = ?17,
             default_credit_term_days = ?18, price_tier = ?19, is_active = ?20,
             updated_at = ?21, sync_status = 'pending', sync_version = ?22,
             version = ?23
         WHERE id = ?24 AND tenant_id = ?25 AND privacy_status = 'active' AND version = ?26",
        params![
            next_name,
            next_email,
            next_phone,
            next_address,
            next_city,
            next_state,
            next_postal_code,
            next_country,
            next_tax_id,
            next_id_type,
            next_person_type,
            next_regime_type,
            next_client_type,
            next_comm_activity,
            next_notes,
            next_credit_limit,
            next_credit_currency,
            next_credit_term_days,
            next_price_tier,
            i64::from(next_is_active),
            now,
            next_sync_version,
            next_version,
            input.id,
            tenant_id,
            input.version,
        ],
    )?;
    if changed == 0 {
        return Err(CustomerMutationError::StaleVersion {
            expected: input.version,
        });
    }

    if name_changed {
        let before = json!({ "name": existing.name });
        let after = json!({ "name": next_name });
        let meta = json!({ "customerName": existing.name });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "customer.name.update",
                resource_type: "customer",
                resource_id: &input.id,
                before: Some(&before),
                after: Some(&after),
                metadata: Some(&meta),
                operation_id: None,
                id: None,
                created_at: Some(&now),
            },
        )?;
    }
    if price_tier_changed {
        let before = json!({ "priceTier": existing.price_tier });
        let after = json!({ "priceTier": next_price_tier });
        let meta = json!({
            "customerName": existing.name,
            "customerEmail": existing.email,
        });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "customer.price_tier.update",
                resource_type: "customer",
                resource_id: &input.id,
                before: Some(&before),
                after: Some(&after),
                metadata: Some(&meta),
                operation_id: None,
                id: None,
                created_at: Some(&now),
            },
        )?;
    }
    if credit_limit_changed {
        let before = json!({ "creditLimit": existing.credit_limit });
        let after = json!({ "creditLimit": next_credit_limit });
        let meta = json!({
            "customerName": existing.name,
            "customerEmail": existing.email,
        });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "customer.credit_limit.update",
                resource_type: "customer",
                resource_id: &input.id,
                before: Some(&before),
                after: Some(&after),
                metadata: Some(&meta),
                operation_id: None,
                id: None,
                created_at: Some(&now),
            },
        )?;
    }
    if credit_term_changed {
        let before = json!({ "defaultCreditTermDays": existing.default_credit_term_days });
        let after = json!({ "defaultCreditTermDays": next_credit_term_days });
        let meta = json!({
            "customerName": existing.name,
            "customerEmail": existing.email,
        });
        write_audit_log_in_tx(
            &tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "customer.credit_term.update",
                resource_type: "customer",
                resource_id: &input.id,
                before: Some(&before),
                after: Some(&after),
                metadata: Some(&meta),
                operation_id: None,
                id: None,
                created_at: Some(&now),
            },
        )?;
    }

    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "customers",
            entity_id: &input.id,
            operation: "update",
            data: &sync_payload,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    tx.commit()?;

    get_customer_by_id(conn, tenant_id, &input.id)?.ok_or(CustomerMutationError::NotFound)
}
