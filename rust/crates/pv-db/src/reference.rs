//! Catalog reference repository mirroring `vatRates`, `units`, and `locations`
//! CRUD and search procedures.

use rusqlite::{Connection, OptionalExtension, Transaction, params, types::Value as SqlValue};
use serde::Serialize;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

#[derive(Debug)]
pub enum ReferenceWriteError {
    NotFound(&'static str),
    Conflict {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    Db(DbError),
}

impl From<DbError> for ReferenceWriteError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for ReferenceWriteError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnitStandard {
    pub dimension: &'static str,
    pub standard_code: &'static str,
    pub reference_factor: f64,
}

/// Normalizes a unit abbreviation for standards lookup (`Ltº` -> `LT`, `m³` -> `M3`).
pub fn normalize_unit_key(abbreviation: &str) -> String {
    abbreviation
        .nfkd()
        .filter(|c| !('\u{0300}'..='\u{036F}').contains(c))
        .flat_map(char::to_uppercase)
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

/// Looks up the UN/ECE Rec 20 standard metadata for a unit abbreviation.
pub fn lookup_unit_standard(abbreviation: &str) -> Option<UnitStandard> {
    let key = normalize_unit_key(abbreviation);
    let std = match key.as_str() {
        "UND" | "UN" | "UNID" | "UNIDAD" => UnitStandard {
            dimension: "count",
            standard_code: "C62",
            reference_factor: 1.0,
        },
        "EA" | "PZA" | "PIEZA" => UnitStandard {
            dimension: "count",
            standard_code: "H87",
            reference_factor: 1.0,
        },
        "DOC" | "DOCENA" => UnitStandard {
            dimension: "count",
            standard_code: "DZN",
            reference_factor: 12.0,
        },
        "PAR" => UnitStandard {
            dimension: "count",
            standard_code: "PR",
            reference_factor: 2.0,
        },
        "PQTE" | "PAQ" | "PAQUETE" => UnitStandard {
            dimension: "count",
            standard_code: "XPK",
            reference_factor: 1.0,
        },
        "CAJA" | "BOX" => UnitStandard {
            dimension: "count",
            standard_code: "XBX",
            reference_factor: 1.0,
        },
        "BULTO" => UnitStandard {
            dimension: "count",
            standard_code: "XBG",
            reference_factor: 1.0,
        },
        "GR" | "G" | "GRAMO" => UnitStandard {
            dimension: "mass",
            standard_code: "GRM",
            reference_factor: 1.0,
        },
        "KG" | "KGS" | "KILO" | "KILOGRAMO" => UnitStandard {
            dimension: "mass",
            standard_code: "KGM",
            reference_factor: 1000.0,
        },
        "LB" | "LIBRA" => UnitStandard {
            dimension: "mass",
            standard_code: "LBR",
            reference_factor: 453.592,
        },
        "TON" => UnitStandard {
            dimension: "mass",
            standard_code: "TNE",
            reference_factor: 1_000_000.0,
        },
        "ML" | "MLL" => UnitStandard {
            dimension: "volume",
            standard_code: "MLT",
            reference_factor: 1.0,
        },
        "LT" | "L" | "LITRO" => UnitStandard {
            dimension: "volume",
            standard_code: "LTR",
            reference_factor: 1000.0,
        },
        "GAL" | "GALON" => UnitStandard {
            dimension: "volume",
            standard_code: "GLL",
            reference_factor: 3785.41,
        },
        "MTR" | "M" | "METRO" => UnitStandard {
            dimension: "length",
            standard_code: "MTR",
            reference_factor: 1.0,
        },
        "CM" => UnitStandard {
            dimension: "length",
            standard_code: "CMT",
            reference_factor: 0.01,
        },
        "MM" => UnitStandard {
            dimension: "length",
            standard_code: "MMT",
            reference_factor: 0.001,
        },
        "M2" => UnitStandard {
            dimension: "area",
            standard_code: "MTK",
            reference_factor: 1.0,
        },
        _ => return None,
    };
    Some(std)
}

#[derive(Debug, Clone)]
pub struct ReferenceListInput {
    pub page: i64,
    pub per_page: i64,
    pub search: Option<String>,
    pub is_active: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaginatedList<T> {
    pub items: Vec<T>,
    pub page: i64,
    pub per_page: i64,
    pub total_items: i64,
    pub total_pages: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VatRateRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub rate: f64,
    pub kind: String,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitRow {
    pub id: String,
    pub tenant_id: String,
    pub name: String,
    pub abbreviation: String,
    pub dimension: Option<String>,
    pub standard_code: Option<String>,
    pub reference_factor: Option<f64>,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocationRow {
    pub id: String,
    pub tenant_id: String,
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: Option<bool>,
    pub created_at: String,
    pub updated_at: String,
}

fn calc_total_pages(total_items: i64, per_page: i64) -> i64 {
    if total_items == 0 {
        0
    } else {
        (total_items + per_page - 1) / per_page
    }
}

fn map_vat_rate(r: &rusqlite::Row<'_>) -> rusqlite::Result<VatRateRow> {
    let active: Option<i64> = r.get(5)?;
    Ok(VatRateRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        rate: r.get(3)?,
        kind: r.get(4)?,
        is_active: active.map(|v| v != 0),
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

pub fn list_vat_rates(
    conn: &Connection,
    tenant_id: &str,
    input: &ReferenceListInput,
) -> Result<PaginatedList<VatRateRow>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        conds.push("name LIKE ?".to_string());
        vals.push(SqlValue::Text(format!("%{s}%")));
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    let where_sql = conds.join(" AND ");
    let total_items: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM vat_rates WHERE {where_sql}"),
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, name, rate, kind, is_active, created_at, updated_at
         FROM vat_rates WHERE {where_sql} LIMIT ? OFFSET ?"
    ))?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), map_vat_rate)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PaginatedList {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages: calc_total_pages(total_items, input.per_page),
    })
}

pub fn get_vat_rate_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<VatRateRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, name, rate, kind, is_active, created_at, updated_at
             FROM vat_rates WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            map_vat_rate,
        )
        .optional()?)
}

fn map_unit(r: &rusqlite::Row<'_>) -> rusqlite::Result<UnitRow> {
    let active: Option<i64> = r.get(7)?;
    Ok(UnitRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        name: r.get(2)?,
        abbreviation: r.get(3)?,
        dimension: r.get(4)?,
        standard_code: r.get(5)?,
        reference_factor: r.get(6)?,
        is_active: active.map(|v| v != 0),
        created_at: r.get(8)?,
        updated_at: r.get(9)?,
    })
}

pub fn list_units(
    conn: &Connection,
    tenant_id: &str,
    input: &ReferenceListInput,
) -> Result<PaginatedList<UnitRow>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(name LIKE ? OR abbreviation LIKE ?)".to_string());
        vals.push(SqlValue::Text(pat.clone()));
        vals.push(SqlValue::Text(pat));
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    let where_sql = conds.join(" AND ");
    let total_items: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM units WHERE {where_sql}"),
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, name, abbreviation, dimension, standard_code,
                reference_factor, is_active, created_at, updated_at
         FROM units WHERE {where_sql} LIMIT ? OFFSET ?"
    ))?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), map_unit)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PaginatedList {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages: calc_total_pages(total_items, input.per_page),
    })
}

pub fn get_unit_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<UnitRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, name, abbreviation, dimension, standard_code,
                    reference_factor, is_active, created_at, updated_at
             FROM units WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            map_unit,
        )
        .optional()?)
}

fn map_location(r: &rusqlite::Row<'_>) -> rusqlite::Result<LocationRow> {
    let active: Option<i64> = r.get(5)?;
    Ok(LocationRow {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        code: r.get(2)?,
        name: r.get(3)?,
        description: r.get(4)?,
        is_active: active.map(|v| v != 0),
        created_at: r.get(6)?,
        updated_at: r.get(7)?,
    })
}

pub fn list_locations(
    conn: &Connection,
    tenant_id: &str,
    input: &ReferenceListInput,
) -> Result<PaginatedList<LocationRow>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(ref s) = input.search
        && !s.is_empty()
    {
        let pat = format!("%{s}%");
        conds.push("(code LIKE ? OR name LIKE ? OR description LIKE ?)".to_string());
        for _ in 0..3 {
            vals.push(SqlValue::Text(pat.clone()));
        }
    }
    if let Some(active) = input.is_active {
        conds.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    let where_sql = conds.join(" AND ");
    let total_items: i64 = conn.query_row(
        &format!("SELECT COUNT(*) FROM locations WHERE {where_sql}"),
        rusqlite::params_from_iter(vals.iter().cloned()),
        |r| r.get(0),
    )?;
    let offset = (input.page - 1) * input.per_page;
    vals.push(SqlValue::Integer(input.per_page));
    vals.push(SqlValue::Integer(offset));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, code, name, description, is_active, created_at, updated_at
         FROM locations WHERE {where_sql} LIMIT ? OFFSET ?"
    ))?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), map_location)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(PaginatedList {
        items,
        page: input.page,
        per_page: input.per_page,
        total_items,
        total_pages: calc_total_pages(total_items, input.per_page),
    })
}

pub fn get_location_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<LocationRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, tenant_id, code, name, description, is_active, created_at, updated_at
             FROM locations WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![id, tenant_id],
            map_location,
        )
        .optional()?)
}

// ============================================================================
// VAT Rates mutations & search
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateVatRateInput {
    pub name: String,
    pub rate: f64,
    pub kind: String,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateVatRateInput {
    pub id: String,
    pub name: Option<String>,
    pub rate: Option<f64>,
    pub kind: Option<String>,
    pub is_active: Option<bool>,
}

fn vat_rate_audit_snapshot(row: &VatRateRow) -> Value {
    json!({
        "name": row.name,
        "rate": row.rate,
        "kind": row.kind,
        "isActive": row.is_active,
    })
}

fn assert_unique_vat_rate_name(
    tx: &Transaction<'_>,
    tenant_id: &str,
    name: &str,
    exclude_id: Option<&str>,
) -> Result<(), ReferenceWriteError> {
    let duplicate: Option<String> = if let Some(eid) = exclude_id {
        tx.query_row(
            "SELECT id FROM vat_rates WHERE tenant_id = ?1 AND name = ?2 AND id <> ?3 LIMIT 1",
            params![tenant_id, name, eid],
            |r| r.get(0),
        )
        .optional()?
    } else {
        tx.query_row(
            "SELECT id FROM vat_rates WHERE tenant_id = ?1 AND name = ?2 LIMIT 1",
            params![tenant_id, name],
            |r| r.get(0),
        )
        .optional()?
    };
    if duplicate.is_some() {
        return Err(ReferenceWriteError::Conflict {
            error_code: Some("VAT_RATE_NAME_DUPLICATE"),
            message: "A tax rate with that name already exists".to_string(),
            details: Some(json!({ "name": name })),
        });
    }
    Ok(())
}

pub fn create_vat_rate_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    input: &CreateVatRateInput,
) -> Result<VatRateRow, ReferenceWriteError> {
    assert_unique_vat_rate_name(tx, tenant_id, &input.name, None)?;
    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO vat_rates (id, tenant_id, name, rate, kind, is_active, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            id,
            tenant_id,
            input.name,
            input.rate,
            input.kind,
            i64::from(input.is_active),
            now,
        ],
    )?;

    let sync_data = json!({
        "id": id,
        "name": input.name,
        "rate": input.rate,
        "kind": input.kind,
        "isActive": input.is_active,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "vat_rates",
            entity_id: &id,
            operation: "create",
            data: &sync_data,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let created = get_vat_rate_by_id(tx, tenant_id, &id)?
        .ok_or(ReferenceWriteError::NotFound("VAT rate not found"))?;
    let after = vat_rate_audit_snapshot(&created);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "vat_rate.create",
            resource_type: "vat_rate",
            resource_id: &id,
            before: None,
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    Ok(created)
}

pub fn update_vat_rate_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    input: &UpdateVatRateInput,
) -> Result<VatRateRow, ReferenceWriteError> {
    let existing = get_vat_rate_by_id(tx, tenant_id, &input.id)?
        .ok_or(ReferenceWriteError::NotFound("VAT rate not found"))?;

    if let Some(ref name) = input.name
        && name != &existing.name
    {
        assert_unique_vat_rate_name(tx, tenant_id, name, Some(&input.id))?;
    }

    let now = now_iso_utc();
    let mut set_clauses = vec!["updated_at = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(now.clone())];
    let mut sync_map = Map::new();
    sync_map.insert("id".to_string(), Value::String(input.id.clone()));
    sync_map.insert("updatedAt".to_string(), Value::String(now.clone()));

    if let Some(ref name) = input.name {
        set_clauses.push("name = ?".to_string());
        vals.push(SqlValue::Text(name.clone()));
        sync_map.insert("name".to_string(), Value::String(name.clone()));
    }
    if let Some(rate) = input.rate {
        set_clauses.push("rate = ?".to_string());
        vals.push(SqlValue::Real(rate));
        sync_map.insert("rate".to_string(), json!(rate));
    }
    if let Some(ref kind) = input.kind {
        set_clauses.push("kind = ?".to_string());
        vals.push(SqlValue::Text(kind.clone()));
        sync_map.insert("kind".to_string(), Value::String(kind.clone()));
    }
    if let Some(is_active) = input.is_active {
        set_clauses.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(is_active)));
        sync_map.insert("isActive".to_string(), Value::Bool(is_active));
    }

    vals.push(SqlValue::Text(input.id.clone()));
    vals.push(SqlValue::Text(tenant_id.to_string()));
    tx.execute(
        &format!(
            "UPDATE vat_rates SET {} WHERE id = ? AND tenant_id = ?",
            set_clauses.join(", ")
        ),
        rusqlite::params_from_iter(vals),
    )?;

    if let Some(ref kind) = input.kind
        && kind != &existing.kind
    {
        tx.execute(
            "UPDATE products SET tax_kind = ?1, updated_at = ?2 WHERE vat_rate_id = ?3 AND tenant_id = ?4",
            params![kind, now, input.id, tenant_id],
        )?;
        tx.execute(
            "UPDATE product_tax_components SET tax_kind = ?1, updated_at = ?2 WHERE vat_rate_id = ?3 AND tenant_id = ?4",
            params![kind, now, input.id, tenant_id],
        )?;
    }

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "vat_rates",
            entity_id: &input.id,
            operation: "update",
            data: &Value::Object(sync_map),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let updated = get_vat_rate_by_id(tx, tenant_id, &input.id)?
        .ok_or(ReferenceWriteError::NotFound("VAT rate not found"))?;
    let before = vat_rate_audit_snapshot(&existing);
    let after = vat_rate_audit_snapshot(&updated);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "vat_rate.update",
            resource_type: "vat_rate",
            resource_id: &input.id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    Ok(updated)
}

pub fn delete_vat_rate_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), ReferenceWriteError> {
    let existing = get_vat_rate_by_id(tx, tenant_id, id)?
        .ok_or(ReferenceWriteError::NotFound("VAT rate not found"))?;

    tx.execute(
        "DELETE FROM vat_rates WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "vat_rates",
            entity_id: id,
            operation: "delete",
            data: &json!({ "id": id }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let before = vat_rate_audit_snapshot(&existing);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "vat_rate.delete",
            resource_type: "vat_rate",
            resource_id: id,
            before: Some(&before),
            after: None,
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    Ok(())
}

pub fn search_vat_rates(
    conn: &Connection,
    tenant_id: &str,
    query: &str,
    limit: i64,
) -> Result<Vec<VatRateRow>, DbError> {
    let pat = format!("%{query}%");
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, name, rate, kind, is_active, created_at, updated_at
         FROM vat_rates WHERE tenant_id = ?1 AND name LIKE ?2 LIMIT ?3",
    )?;
    let items = stmt
        .query_map(params![tenant_id, pat, limit], map_vat_rate)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

// ============================================================================
// Units mutations & search
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateUnitInput {
    pub name: String,
    pub abbreviation: String,
    pub dimension: Option<String>,
    pub standard_code: Option<String>,
    pub reference_factor: Option<f64>,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateUnitInput {
    pub id: String,
    pub name: Option<String>,
    pub abbreviation: Option<String>,
    pub dimension: Option<Option<String>>,
    pub standard_code: Option<Option<String>>,
    pub reference_factor: Option<Option<f64>>,
    pub is_active: Option<bool>,
}

fn unit_audit_snapshot(row: &UnitRow) -> Value {
    json!({
        "name": row.name,
        "abbreviation": row.abbreviation,
        "dimension": row.dimension,
        "standardCode": row.standard_code,
        "referenceFactor": row.reference_factor,
        "isActive": row.is_active,
    })
}

fn map_unit_unique_err(err: rusqlite::Error, abbreviation: &str) -> ReferenceWriteError {
    if let rusqlite::Error::SqliteFailure(code, ref msg) = err
        && code.code == rusqlite::ErrorCode::ConstraintViolation
        && msg.as_deref().is_some_and(|m| {
            m.to_ascii_lowercase()
                .contains("units.tenant_id, units.abbreviation")
        })
    {
        return ReferenceWriteError::Conflict {
            error_code: Some("UNIT_ABBREVIATION_CONFLICT"),
            message: "A unit with this abbreviation already exists".to_string(),
            details: Some(json!({ "abbreviation": abbreviation })),
        };
    }
    ReferenceWriteError::Db(DbError::Sqlite(err))
}

pub fn create_unit_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    input: &CreateUnitInput,
) -> Result<UnitRow, ReferenceWriteError> {
    let standard = lookup_unit_standard(&input.abbreviation);
    let dimension = input
        .dimension
        .clone()
        .or_else(|| standard.map(|s| s.dimension.to_string()));
    let standard_code = input
        .standard_code
        .clone()
        .or_else(|| standard.map(|s| s.standard_code.to_string()));
    let reference_factor = input
        .reference_factor
        .or_else(|| standard.map(|s| s.reference_factor));

    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO units (
            id, tenant_id, name, abbreviation, dimension, standard_code,
            reference_factor, is_active, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9)",
        params![
            id,
            tenant_id,
            input.name,
            input.abbreviation,
            dimension,
            standard_code,
            reference_factor,
            i64::from(input.is_active),
            now,
        ],
    )
    .map_err(|e| map_unit_unique_err(e, &input.abbreviation))?;

    let sync_data = json!({
        "id": id,
        "name": input.name,
        "abbreviation": input.abbreviation,
        "dimension": dimension,
        "standardCode": standard_code,
        "referenceFactor": reference_factor,
        "isActive": input.is_active,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "units",
            entity_id: &id,
            operation: "create",
            data: &sync_data,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let created = get_unit_by_id(tx, tenant_id, &id)?
        .ok_or(ReferenceWriteError::NotFound("Unit not found"))?;
    let after = unit_audit_snapshot(&created);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "unit.create",
            resource_type: "unit",
            resource_id: &id,
            before: None,
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    Ok(created)
}

pub fn update_unit_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    input: &UpdateUnitInput,
) -> Result<UnitRow, ReferenceWriteError> {
    let existing = get_unit_by_id(tx, tenant_id, &input.id)?
        .ok_or(ReferenceWriteError::NotFound("Unit not found"))?;

    let now = now_iso_utc();
    let mut set_clauses = vec!["updated_at = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(now.clone())];
    let mut sync_map = Map::new();
    sync_map.insert("id".to_string(), Value::String(input.id.clone()));
    sync_map.insert("updatedAt".to_string(), Value::String(now));

    if let Some(ref name) = input.name {
        set_clauses.push("name = ?".to_string());
        vals.push(SqlValue::Text(name.clone()));
        sync_map.insert("name".to_string(), Value::String(name.clone()));
    }
    if let Some(ref abbr) = input.abbreviation {
        set_clauses.push("abbreviation = ?".to_string());
        vals.push(SqlValue::Text(abbr.clone()));
        sync_map.insert("abbreviation".to_string(), Value::String(abbr.clone()));
    }
    if let Some(ref dim) = input.dimension {
        set_clauses.push("dimension = ?".to_string());
        vals.push(match dim {
            Some(s) => SqlValue::Text(s.clone()),
            None => SqlValue::Null,
        });
        sync_map.insert("dimension".to_string(), json!(dim));
    }
    if let Some(ref code) = input.standard_code {
        set_clauses.push("standard_code = ?".to_string());
        vals.push(match code {
            Some(s) => SqlValue::Text(s.clone()),
            None => SqlValue::Null,
        });
        sync_map.insert("standardCode".to_string(), json!(code));
    }
    if let Some(factor) = input.reference_factor {
        set_clauses.push("reference_factor = ?".to_string());
        vals.push(match factor {
            Some(f) => SqlValue::Real(f),
            None => SqlValue::Null,
        });
        sync_map.insert("referenceFactor".to_string(), json!(factor));
    }
    if let Some(is_active) = input.is_active {
        set_clauses.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(is_active)));
        sync_map.insert("isActive".to_string(), Value::Bool(is_active));
    }

    vals.push(SqlValue::Text(input.id.clone()));
    vals.push(SqlValue::Text(tenant_id.to_string()));
    let abbr_for_err = input
        .abbreviation
        .as_deref()
        .unwrap_or(&existing.abbreviation);
    let changes = tx
        .execute(
            &format!(
                "UPDATE units SET {} WHERE id = ? AND tenant_id = ?",
                set_clauses.join(", ")
            ),
            rusqlite::params_from_iter(vals),
        )
        .map_err(|e| map_unit_unique_err(e, abbr_for_err))?;
    if changes == 0 {
        return Err(ReferenceWriteError::NotFound("Unit not found"));
    }

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "units",
            entity_id: &input.id,
            operation: "update",
            data: &Value::Object(sync_map),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let updated = get_unit_by_id(tx, tenant_id, &input.id)?
        .ok_or(ReferenceWriteError::NotFound("Unit not found"))?;
    let before = unit_audit_snapshot(&existing);
    let after = unit_audit_snapshot(&updated);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "unit.update",
            resource_type: "unit",
            resource_id: &input.id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    Ok(updated)
}

pub fn delete_unit_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), ReferenceWriteError> {
    let existing = get_unit_by_id(tx, tenant_id, id)?
        .ok_or(ReferenceWriteError::NotFound("Unit not found"))?;
    let changes = tx.execute(
        "DELETE FROM units WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;
    if changes == 0 {
        return Err(ReferenceWriteError::NotFound("Unit not found"));
    }

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "units",
            entity_id: id,
            operation: "delete",
            data: &json!({ "id": id }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let before = unit_audit_snapshot(&existing);
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "unit.delete",
            resource_type: "unit",
            resource_id: id,
            before: Some(&before),
            after: None,
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;
    Ok(())
}

pub fn search_units(
    conn: &Connection,
    tenant_id: &str,
    query: &str,
    limit: i64,
) -> Result<Vec<UnitRow>, DbError> {
    let pat = format!("%{query}%");
    let mut stmt = conn.prepare(
        "SELECT id, tenant_id, name, abbreviation, dimension, standard_code,
                reference_factor, is_active, created_at, updated_at
         FROM units WHERE tenant_id = ?1 AND (name LIKE ?2 OR abbreviation LIKE ?2) LIMIT ?3",
    )?;
    let items = stmt
        .query_map(params![tenant_id, pat, limit], map_unit)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

// ============================================================================
// Locations mutations & search
// ============================================================================

#[derive(Debug, Clone)]
pub struct CreateLocationInput {
    pub code: String,
    pub name: String,
    pub description: Option<String>,
    pub is_active: bool,
}

#[derive(Debug, Clone)]
pub struct UpdateLocationInput {
    pub id: String,
    pub code: Option<String>,
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub is_active: Option<bool>,
}

fn ensure_location_uniqueness(
    tx: &Transaction<'_>,
    tenant_id: &str,
    exclude_id: Option<&str>,
    code: Option<&str>,
    name: Option<&str>,
) -> Result<(), ReferenceWriteError> {
    if let Some(code) = code {
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM locations WHERE tenant_id = ?1 AND code = ?2 LIMIT 1",
                params![tenant_id, code],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(eid) = existing
            && exclude_id != Some(eid.as_str())
        {
            return Err(ReferenceWriteError::Conflict {
                error_code: None,
                message: "A location with this code already exists".to_string(),
                details: None,
            });
        }
    }
    if let Some(name) = name {
        let existing: Option<String> = tx
            .query_row(
                "SELECT id FROM locations WHERE tenant_id = ?1 AND name = ?2 LIMIT 1",
                params![tenant_id, name],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(eid) = existing
            && exclude_id != Some(eid.as_str())
        {
            return Err(ReferenceWriteError::Conflict {
                error_code: None,
                message: "A location with this name already exists".to_string(),
                details: None,
            });
        }
    }
    Ok(())
}

pub fn create_location_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &CreateLocationInput,
) -> Result<LocationRow, ReferenceWriteError> {
    ensure_location_uniqueness(tx, tenant_id, None, Some(&input.code), Some(&input.name))?;
    let id = nanoid_21();
    let now = now_iso_utc();
    tx.execute(
        "INSERT INTO locations (id, tenant_id, code, name, description, is_active, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7)",
        params![
            id,
            tenant_id,
            input.code,
            input.name,
            input.description,
            i64::from(input.is_active),
            now,
        ],
    )?;

    let sync_data = json!({
        "id": id,
        "code": input.code,
        "name": input.name,
        "description": input.description,
        "isActive": input.is_active,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "locations",
            entity_id: &id,
            operation: "create",
            data: &sync_data,
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let created = get_location_by_id(tx, tenant_id, &id)?
        .ok_or(ReferenceWriteError::NotFound("Location not found"))?;
    Ok(created)
}

pub fn update_location_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    input: &UpdateLocationInput,
) -> Result<LocationRow, ReferenceWriteError> {
    let _existing = get_location_by_id(tx, tenant_id, &input.id)?
        .ok_or(ReferenceWriteError::NotFound("Location not found"))?;
    ensure_location_uniqueness(
        tx,
        tenant_id,
        Some(&input.id),
        input.code.as_deref(),
        input.name.as_deref(),
    )?;

    let now = now_iso_utc();
    let mut set_clauses = vec!["updated_at = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(now.clone())];
    let mut sync_map = Map::new();
    sync_map.insert("id".to_string(), Value::String(input.id.clone()));
    sync_map.insert("updatedAt".to_string(), Value::String(now));

    if let Some(ref code) = input.code {
        set_clauses.push("code = ?".to_string());
        vals.push(SqlValue::Text(code.clone()));
        sync_map.insert("code".to_string(), Value::String(code.clone()));
    }
    if let Some(ref name) = input.name {
        set_clauses.push("name = ?".to_string());
        vals.push(SqlValue::Text(name.clone()));
        sync_map.insert("name".to_string(), Value::String(name.clone()));
    }
    if let Some(ref desc) = input.description {
        set_clauses.push("description = ?".to_string());
        vals.push(match desc {
            Some(s) => SqlValue::Text(s.clone()),
            None => SqlValue::Null,
        });
        sync_map.insert("description".to_string(), json!(desc));
    }
    if let Some(is_active) = input.is_active {
        set_clauses.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(is_active)));
        sync_map.insert("isActive".to_string(), Value::Bool(is_active));
    }

    vals.push(SqlValue::Text(input.id.clone()));
    vals.push(SqlValue::Text(tenant_id.to_string()));
    tx.execute(
        &format!(
            "UPDATE locations SET {} WHERE id = ? AND tenant_id = ?",
            set_clauses.join(", ")
        ),
        rusqlite::params_from_iter(vals),
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "locations",
            entity_id: &input.id,
            operation: "update",
            data: &Value::Object(sync_map),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    let updated = get_location_by_id(tx, tenant_id, &input.id)?
        .ok_or(ReferenceWriteError::NotFound("Location not found"))?;
    Ok(updated)
}

pub fn delete_location_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    device_id: Option<&str>,
    id: &str,
) -> Result<(), ReferenceWriteError> {
    let _existing = get_location_by_id(tx, tenant_id, id)?
        .ok_or(ReferenceWriteError::NotFound("Location not found"))?;

    let assigned_product: Option<String> = tx
        .query_row(
            "SELECT id FROM products WHERE tenant_id = ?1 AND location_id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| r.get(0),
        )
        .optional()?;
    if assigned_product.is_some() {
        return Err(ReferenceWriteError::Conflict {
            error_code: None,
            message: "This location is assigned to one or more products".to_string(),
            details: None,
        });
    }

    let assigned_site: Option<String> = tx
        .query_row(
            "SELECT id FROM location_x_site WHERE tenant_id = ?1 AND location_id = ?2 LIMIT 1",
            params![tenant_id, id],
            |r| r.get(0),
        )
        .optional()?;
    if assigned_site.is_some() {
        return Err(ReferenceWriteError::Conflict {
            error_code: None,
            message: "This location is assigned to one or more sites".to_string(),
            details: None,
        });
    }

    tx.execute(
        "DELETE FROM locations WHERE id = ?1 AND tenant_id = ?2",
        params![id, tenant_id],
    )?;

    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "locations",
            entity_id: id,
            operation: "delete",
            data: &json!({ "id": id }),
            device_id,
            idempotency_key: None,
            operation_id: None,
        },
    )?;
    Ok(())
}

pub fn search_locations(
    conn: &Connection,
    tenant_id: &str,
    query: &str,
    limit: i64,
    is_active: Option<bool>,
) -> Result<Vec<LocationRow>, DbError> {
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(active) = is_active {
        conds.push("is_active = ?".to_string());
        vals.push(SqlValue::Integer(i64::from(active)));
    }
    let pat = format!("%{query}%");
    conds.push("(code LIKE ? OR name LIKE ? OR description LIKE ?)".to_string());
    for _ in 0..3 {
        vals.push(SqlValue::Text(pat.clone()));
    }
    vals.push(SqlValue::Integer(limit));
    let mut stmt = conn.prepare(&format!(
        "SELECT id, tenant_id, code, name, description, is_active, created_at, updated_at
         FROM locations WHERE {} LIMIT ?",
        conds.join(" AND ")
    ))?;
    let items = stmt
        .query_map(rusqlite::params_from_iter(vals), map_location)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(items)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_standard_lookup_normalizes_accents_and_superscripts() {
        assert_eq!(normalize_unit_key("Ltº"), "LTO");
        assert_eq!(normalize_unit_key("m²"), "M2");
        assert_eq!(normalize_unit_key("galón"), "GALON");
        assert_eq!(
            lookup_unit_standard("kg"),
            Some(UnitStandard {
                dimension: "mass",
                standard_code: "KGM",
                reference_factor: 1000.0,
            })
        );
        assert_eq!(
            lookup_unit_standard("m²"),
            Some(UnitStandard {
                dimension: "area",
                standard_code: "MTK",
                reference_factor: 1.0,
            })
        );
        assert_eq!(lookup_unit_standard("custom-xyz"), None);
    }

    #[test]
    fn vat_rate_kind_update_propagates_to_products_and_components() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE vat_rates (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name TEXT NOT NULL,
                rate REAL NOT NULL, kind TEXT NOT NULL, is_active INTEGER DEFAULT 1,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE products (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, vat_rate_id TEXT,
                tax_kind TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE product_tax_components (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, vat_rate_id TEXT,
                tax_kind TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE sync_outbox (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, status TEXT NOT NULL,
                entity_type TEXT NOT NULL, entity_id TEXT NOT NULL, operation TEXT NOT NULL,
                conflict_policy TEXT NOT NULL, payload TEXT NOT NULL, payload_version INTEGER NOT NULL,
                idempotency_key TEXT, device_id TEXT, depends_on_operation_id TEXT,
                operation_event_id TEXT, attempts INTEGER NOT NULL, priority REAL NOT NULL,
                created_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );
             CREATE TABLE audit_logs (
                id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, actor_id TEXT NOT NULL,
                action TEXT NOT NULL, resource_type TEXT NOT NULL, resource_id TEXT NOT NULL,
                before TEXT, after TEXT, metadata TEXT, operation_id TEXT,
                content_hash TEXT, prev_hash TEXT, chain_hash TEXT, redacted_at TEXT,
                created_at TEXT NOT NULL
             );
             CREATE TABLE audit_chain_heads (
                tenant_id TEXT PRIMARY KEY, head_hash TEXT NOT NULL, head_mac TEXT,
                anchor_counter INTEGER NOT NULL DEFAULT 0, version INTEGER NOT NULL DEFAULT 0,
                adopted_at TEXT NOT NULL, updated_at TEXT NOT NULL
             );",
        )
        .unwrap();

        let tx = conn.transaction().unwrap();
        let created = create_vat_rate_tx(
            &tx,
            None,
            "t1",
            "u1",
            None,
            &CreateVatRateInput {
                name: "INC 8%".to_string(),
                rate: 8.0,
                kind: "iva".to_string(),
                is_active: true,
            },
        )
        .unwrap();
        tx.execute(
            "INSERT INTO products VALUES ('p1', 't1', ?1, 'iva', '2026-01-01T00:00:00.000Z')",
            params![created.id],
        )
        .unwrap();
        tx.execute(
            "INSERT INTO product_tax_components VALUES ('ptc1', 't1', ?1, 'iva', '2026-01-01T00:00:00.000Z')",
            params![created.id],
        )
        .unwrap();

        let updated = update_vat_rate_tx(
            &tx,
            None,
            "t1",
            "u1",
            None,
            &UpdateVatRateInput {
                id: created.id.clone(),
                name: None,
                rate: None,
                kind: Some("inc".to_string()),
                is_active: None,
            },
        )
        .unwrap();
        assert_eq!(updated.kind, "inc");

        let prod_kind: String = tx
            .query_row("SELECT tax_kind FROM products WHERE id = 'p1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let comp_kind: String = tx
            .query_row(
                "SELECT tax_kind FROM product_tax_components WHERE id = 'ptc1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(prod_kind, "inc");
        assert_eq!(comp_kind, "inc");
        tx.commit().unwrap();
    }
}
