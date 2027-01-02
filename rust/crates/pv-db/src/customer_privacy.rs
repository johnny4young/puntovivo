//! Customer personal-data export, privacy disposition preview/disposal and admin delete
//! (`customers.{exportPersonalData,previewPersonalDataDisposition,disposePersonalData,delete}`).

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params, types::Type};
use serde::Serialize;
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::audit::{
    AuditAnchorKey, WriteAuditLogArgs, parse_js_json, redact_audit_log_payloads_in_tx,
    write_audit_log_in_tx,
};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, now_iso_utc};

pub const CUSTOMER_PERSONAL_DATA_SCHEMA: &str = "puntovivo.customer-personal-data";
pub const CUSTOMER_PERSONAL_DATA_SCHEMA_VERSION: i64 = 5;
pub const ANONYMIZED_CUSTOMER_NAME: &str = "—";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerPrivacyLinkedRecordCounts {
    pub sales: i64,
    pub quotations: i64,
    pub ledger_entries: i64,
    pub delivery_orders: i64,
    pub fiscal_documents: i64,
    pub pharmacy_prescription_evidence: i64,
    pub pharmacy_dispensations: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerPrivacyPreviewCustomer {
    pub id: String,
    pub name: String,
    pub version: i64,
    pub privacy_status: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomerPrivacyDispositionPreview {
    pub customer: CustomerPrivacyPreviewCustomer,
    pub disposition: &'static str,
    pub linked_record_counts: CustomerPrivacyLinkedRecordCounts,
    pub total_linked_records: i64,
    pub exclusive_promotions_count: i64,
    pub retention_reason: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisposeCustomerPrivacyResult {
    pub success: bool,
    pub id: String,
    pub disposition: &'static str,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeleteCustomerResult {
    pub success: bool,
    pub id: String,
}

#[derive(Debug)]
pub enum CustomerPrivacyError {
    NotFound,
    AlreadyAnonymized,
    ConfirmationMismatch,
    ActiveDeliveriesBlock,
    HasLinkedRecords,
    StaleVersion { expected_version: i64 },
    Db(DbError),
}

impl From<DbError> for CustomerPrivacyError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for CustomerPrivacyError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

fn count_customer_table(
    conn: &Connection,
    sql: &str,
    tenant_id: &str,
    customer_id: &str,
) -> Result<i64, DbError> {
    Ok(conn.query_row(sql, params![tenant_id, customer_id], |r| r.get(0))?)
}

fn get_linked_record_counts(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
) -> Result<CustomerPrivacyLinkedRecordCounts, DbError> {
    Ok(CustomerPrivacyLinkedRecordCounts {
        sales: count_customer_table(
            conn,
            "SELECT COUNT(*) FROM sales WHERE tenant_id = ?1 AND customer_id = ?2",
            tenant_id,
            customer_id,
        )?,
        quotations: count_customer_table(
            conn,
            "SELECT COUNT(*) FROM quotations WHERE tenant_id = ?1 AND customer_id = ?2",
            tenant_id,
            customer_id,
        )?,
        ledger_entries: count_customer_table(
            conn,
            "SELECT COUNT(*) FROM customer_ledger_entries WHERE tenant_id = ?1 AND customer_id = ?2",
            tenant_id,
            customer_id,
        )?,
        delivery_orders: count_customer_table(
            conn,
            "SELECT COUNT(*) FROM delivery_orders WHERE tenant_id = ?1 AND customer_id = ?2",
            tenant_id,
            customer_id,
        )?,
        fiscal_documents: count_customer_table(
            conn,
            "SELECT COUNT(*) FROM fiscal_documents WHERE tenant_id = ?1 AND customer_id = ?2",
            tenant_id,
            customer_id,
        )?,
        pharmacy_prescription_evidence: count_customer_table(
            conn,
            "SELECT COUNT(*) FROM pharmacy_prescription_evidence WHERE tenant_id = ?1 AND customer_id = ?2",
            tenant_id,
            customer_id,
        )?,
        pharmacy_dispensations: count_customer_table(
            conn,
            "SELECT COUNT(*) FROM pharmacy_dispensations WHERE tenant_id = ?1 AND customer_id = ?2",
            tenant_id,
            customer_id,
        )?,
    })
}

struct CustomerMetaRow {
    id: String,
    name: String,
    version: i64,
    sync_version: i64,
    privacy_status: String,
}

fn load_customer_meta(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
) -> Result<Option<CustomerMetaRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, name, version, COALESCE(sync_version, 0), privacy_status
             FROM customers
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, customer_id],
            |r| {
                Ok(CustomerMetaRow {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    version: r.get(2)?,
                    sync_version: r.get(3)?,
                    privacy_status: r.get(4)?,
                })
            },
        )
        .optional()?)
}

fn build_preview_internal(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
) -> Result<Option<(CustomerMetaRow, CustomerPrivacyDispositionPreview)>, DbError> {
    let Some(meta) = load_customer_meta(conn, tenant_id, customer_id)? else {
        return Ok(None);
    };
    let counts = get_linked_record_counts(conn, tenant_id, customer_id)?;
    let total_linked = counts.sales
        + counts.quotations
        + counts.ledger_entries
        + counts.delivery_orders
        + counts.fiscal_documents
        + counts.pharmacy_prescription_evidence
        + counts.pharmacy_dispensations;
    let exclusive_promotions_count = count_customer_table(
        conn,
        "SELECT COUNT(*) FROM promotions WHERE tenant_id = ?1 AND customer_id = ?2",
        tenant_id,
        customer_id,
    )?;
    let disposition = if total_linked == 0 {
        "delete"
    } else {
        "anonymize"
    };
    let preview = CustomerPrivacyDispositionPreview {
        customer: CustomerPrivacyPreviewCustomer {
            id: meta.id.clone(),
            name: meta.name.clone(),
            version: meta.version,
            privacy_status: meta.privacy_status.clone(),
        },
        disposition,
        linked_record_counts: counts,
        total_linked_records: total_linked,
        exclusive_promotions_count,
        retention_reason: if disposition == "anonymize" {
            Some("linked_records")
        } else {
            None
        },
    };
    Ok(Some((meta, preview)))
}

pub fn preview_customer_privacy_disposition(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
) -> Result<CustomerPrivacyDispositionPreview, CustomerPrivacyError> {
    let Some((meta, preview)) = build_preview_internal(conn, tenant_id, customer_id)? else {
        return Err(CustomerPrivacyError::NotFound);
    };
    if meta.privacy_status != "active" {
        return Err(CustomerPrivacyError::AlreadyAnonymized);
    }
    Ok(preview)
}

/// Fails on text it cannot read: skipping it would leave personal data behind in silence.
fn parse_json_opt(raw: Option<&str>) -> rusqlite::Result<Option<Value>> {
    raw.map(parse_js_json)
        .transpose()
        .map_err(|e| rusqlite::Error::FromSqlConversionFailure(0, Type::Text, Box::new(e)))
}

fn read_json_number(val: Option<&Value>, key: &str) -> Value {
    val.and_then(Value::as_object)
        .and_then(|o| o.get(key))
        .and_then(Value::as_f64)
        .filter(|n| n.is_finite())
        .map(Value::from)
        .unwrap_or(Value::Null)
}

fn read_json_str(val: Option<&Value>, key: &str) -> Value {
    val.and_then(Value::as_object)
        .and_then(|o| o.get(key))
        .and_then(Value::as_str)
        .map(|s| Value::String(s.to_string()))
        .unwrap_or(Value::Null)
}

fn collect_rows<F>(
    conn: &Connection,
    sql: &str,
    tenant_id: &str,
    customer_id: &str,
    mapper: F,
) -> Result<Vec<Value>, DbError>
where
    F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<Value>,
{
    let mut stmt = conn.prepare(sql)?;
    let rows = stmt
        .query_map(params![tenant_id, customer_id], mapper)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn export_customer_personal_data_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    customer_id: &str,
) -> Result<Value, CustomerPrivacyError> {
    let generated_at = now_iso_utc();
    let subject: Option<Value> = tx
        .query_row(
            "SELECT id, name, email, phone, address, city, state, postal_code, country, tax_id,
                    identification_type_id, person_type_id, regime_type_id, client_type_id,
                    commercial_activity_id, notes, credit_limit, credit_limit_currency_code,
                    is_active, created_at, updated_at
             FROM customers
             WHERE tenant_id = ?1 AND id = ?2 AND privacy_status = 'active'
             LIMIT 1",
            params![tenant_id, customer_id],
            |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "name": r.get::<_, String>(1)?,
                    "email": r.get::<_, Option<String>>(2)?,
                    "phone": r.get::<_, Option<String>>(3)?,
                    "address": r.get::<_, Option<String>>(4)?,
                    "city": r.get::<_, Option<String>>(5)?,
                    "state": r.get::<_, Option<String>>(6)?,
                    "postalCode": r.get::<_, Option<String>>(7)?,
                    "country": r.get::<_, Option<String>>(8)?,
                    "taxId": r.get::<_, Option<String>>(9)?,
                    "identificationTypeId": r.get::<_, Option<String>>(10)?,
                    "personTypeId": r.get::<_, Option<String>>(11)?,
                    "regimeTypeId": r.get::<_, Option<String>>(12)?,
                    "clientTypeId": r.get::<_, Option<String>>(13)?,
                    "commercialActivityId": r.get::<_, Option<String>>(14)?,
                    "notes": r.get::<_, Option<String>>(15)?,
                    "creditLimit": r.get::<_, f64>(16)?,
                    "creditLimitCurrencyCode": r.get::<_, Option<String>>(17)?,
                    "isActive": r.get::<_, Option<bool>>(18)?,
                    "createdAt": r.get::<_, String>(19)?,
                    "updatedAt": r.get::<_, String>(20)?,
                }))
            },
        )
        .optional()?;
    let Some(subject) = subject else {
        return Err(CustomerPrivacyError::NotFound);
    };

    let pharmacy_allergies = collect_rows(
        tx,
        "SELECT id, active_ingredient, severity, notes, created_at, updated_at
         FROM pharmacy_customer_allergies
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY created_at ASC, id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "activeIngredient": r.get::<_, String>(1)?,
                "severity": r.get::<_, String>(2)?,
                "notes": r.get::<_, Option<String>>(3)?,
                "createdAt": r.get::<_, String>(4)?,
                "updatedAt": r.get::<_, String>(5)?,
            }))
        },
    )?;

    let pharmacy_evidence = collect_rows(
        tx,
        "SELECT e.id, e.product_id, p.name, e.country_code, e.policy_version,
                e.authorized_quantity, e.dispensed_quantity, e.valid_from, e.expires_at,
                e.status, e.created_at, e.updated_at
         FROM pharmacy_prescription_evidence e
         INNER JOIN products p ON p.id = e.product_id AND p.tenant_id = ?1
         WHERE e.tenant_id = ?1 AND e.customer_id = ?2
         ORDER BY e.created_at ASC, e.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "productId": r.get::<_, String>(1)?,
                "productName": r.get::<_, String>(2)?,
                "countryCode": r.get::<_, String>(3)?,
                "policyVersion": r.get::<_, String>(4)?,
                "authorizedQuantity": r.get::<_, f64>(5)?,
                "dispensedQuantity": r.get::<_, f64>(6)?,
                "validFrom": r.get::<_, Option<String>>(7)?,
                "expiresAt": r.get::<_, Option<String>>(8)?,
                "status": r.get::<_, String>(9)?,
                "createdAt": r.get::<_, String>(10)?,
                "updatedAt": r.get::<_, String>(11)?,
            }))
        },
    )?;

    let pharmacy_dispensations = collect_rows(
        tx,
        "SELECT d.id, d.sale_id, d.sale_item_id, d.product_id, p.name, d.evidence_id,
                d.classification, d.policy_version, d.quantity, d.business_date, d.created_at
         FROM pharmacy_dispensations d
         INNER JOIN products p ON p.id = d.product_id AND p.tenant_id = ?1
         WHERE d.tenant_id = ?1 AND d.customer_id = ?2
         ORDER BY d.created_at ASC, d.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "saleId": r.get::<_, String>(1)?,
                "saleItemId": r.get::<_, String>(2)?,
                "productId": r.get::<_, String>(3)?,
                "productName": r.get::<_, String>(4)?,
                "evidenceId": r.get::<_, Option<String>>(5)?,
                "classification": r.get::<_, String>(6)?,
                "policyVersion": r.get::<_, String>(7)?,
                "quantity": r.get::<_, f64>(8)?,
                "businessDate": r.get::<_, String>(9)?,
                "createdAt": r.get::<_, String>(10)?,
            }))
        },
    )?;

    let sales_rows = collect_rows(
        tx,
        "SELECT id, sale_number, subtotal, tax_amount, discount_amount, tip_amount,
                service_charge_amount, total, currency_code, exchange_rate_at_sale,
                settle_currency_code, payment_method, payment_status, status,
                customer_name_snapshot, customer_tax_id_snapshot, notes,
                checkout_started_at, checkout_completed_at, created_at, updated_at
         FROM sales
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY created_at ASC, id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "saleNumber": r.get::<_, String>(1)?,
                "subtotal": r.get::<_, f64>(2)?,
                "taxAmount": r.get::<_, f64>(3)?,
                "discountAmount": r.get::<_, f64>(4)?,
                "tipAmount": r.get::<_, f64>(5)?,
                "serviceChargeAmount": r.get::<_, f64>(6)?,
                "total": r.get::<_, f64>(7)?,
                "currencyCode": r.get::<_, String>(8)?,
                "exchangeRateAtSale": r.get::<_, Option<f64>>(9)?,
                "settleCurrencyCode": r.get::<_, Option<String>>(10)?,
                "paymentMethod": r.get::<_, String>(11)?,
                "paymentStatus": r.get::<_, String>(12)?,
                "status": r.get::<_, String>(13)?,
                "customerNameSnapshot": r.get::<_, Option<String>>(14)?,
                "customerTaxIdSnapshot": r.get::<_, Option<String>>(15)?,
                "notes": r.get::<_, Option<String>>(16)?,
                "checkoutStartedAt": r.get::<_, Option<String>>(17)?,
                "checkoutCompletedAt": r.get::<_, Option<String>>(18)?,
                "createdAt": r.get::<_, String>(19)?,
                "updatedAt": r.get::<_, String>(20)?,
            }))
        },
    )?;

    let sale_item_rows = collect_rows(
        tx,
        "SELECT si.id, si.sale_id, si.product_id, p.name, p.sku, si.quantity, si.unit_price,
                si.unit_id, si.unit_equivalence, si.manual_discount_rate, si.discount,
                si.tax_rate, si.tax_amount, si.total, si.currency_code,
                si.exchange_rate_at_sale, si.settle_currency_code, si.notes
         FROM sale_items si
         INNER JOIN sales s ON si.sale_id = s.id AND s.tenant_id = ?1
         LEFT JOIN products p ON si.product_id = p.id AND p.tenant_id = ?1
         WHERE s.customer_id = ?2
         ORDER BY s.created_at ASC, si.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "saleId": r.get::<_, String>(1)?,
                "productId": r.get::<_, String>(2)?,
                "productName": r.get::<_, Option<String>>(3)?,
                "productSku": r.get::<_, Option<String>>(4)?,
                "quantity": r.get::<_, f64>(5)?,
                "unitPrice": r.get::<_, f64>(6)?,
                "unitId": r.get::<_, Option<String>>(7)?,
                "unitEquivalence": r.get::<_, f64>(8)?,
                "manualDiscountRate": r.get::<_, Option<f64>>(9)?,
                "discount": r.get::<_, f64>(10)?,
                "taxRate": r.get::<_, f64>(11)?,
                "taxAmount": r.get::<_, f64>(12)?,
                "total": r.get::<_, f64>(13)?,
                "currencyCode": r.get::<_, String>(14)?,
                "exchangeRateAtSale": r.get::<_, Option<f64>>(15)?,
                "settleCurrencyCode": r.get::<_, Option<String>>(16)?,
                "notes": r.get::<_, Option<String>>(17)?,
            }))
        },
    )?;

    let sale_item_promotions = collect_rows(
        tx,
        "SELECT sip.id, sip.sale_item_id, sip.promotion_id, sip.promotion_version,
                sip.name_snapshot, sip.discount_pct, sip.discount_amount, sip.priority,
                sip.combinable, sip.position, sip.source, sip.source_lot_id, sip.created_at
         FROM sale_item_promotions sip
         INNER JOIN sale_items si ON sip.sale_item_id = si.id
         INNER JOIN sales s ON si.sale_id = s.id AND s.tenant_id = ?1
         WHERE sip.tenant_id = ?1 AND s.customer_id = ?2
         ORDER BY s.created_at ASC, sip.sale_item_id ASC, sip.position ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "saleItemId": r.get::<_, String>(1)?,
                "promotionId": r.get::<_, String>(2)?,
                "promotionVersion": r.get::<_, i64>(3)?,
                "nameSnapshot": r.get::<_, String>(4)?,
                "discountPct": r.get::<_, f64>(5)?,
                "discountAmount": r.get::<_, f64>(6)?,
                "priority": r.get::<_, i64>(7)?,
                "combinable": r.get::<_, i64>(8)? != 0,
                "position": r.get::<_, i64>(9)?,
                "source": r.get::<_, String>(10)?,
                "sourceLotId": r.get::<_, Option<String>>(11)?,
                "createdAt": r.get::<_, String>(12)?,
            }))
        },
    )?;

    let sale_item_tax_components = collect_rows(
        tx,
        "SELECT c.sale_item_id, c.component_key, c.tax_kind, c.tax_rate,
                c.taxable_amount, c.tax_amount, c.position
         FROM sale_item_tax_components c
         INNER JOIN sale_items si ON c.sale_item_id = si.id
         INNER JOIN sales s ON si.sale_id = s.id AND s.tenant_id = ?1 AND s.customer_id = ?2
         WHERE c.tenant_id = ?1
         ORDER BY c.sale_item_id ASC, c.position ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "saleItemId": r.get::<_, String>(0)?,
                "componentKey": r.get::<_, String>(1)?,
                "taxKind": r.get::<_, String>(2)?,
                "taxRate": r.get::<_, f64>(3)?,
                "taxableAmount": r.get::<_, f64>(4)?,
                "taxAmount": r.get::<_, f64>(5)?,
                "position": r.get::<_, i64>(6)?,
            }))
        },
    )?;

    let sale_payments = collect_rows(
        tx,
        "SELECT sp.id, sp.sale_id, sp.method, sp.amount, sp.loyalty_points, sp.reference, sp.created_at
         FROM sale_payments sp
         INNER JOIN sales s ON sp.sale_id = s.id AND s.tenant_id = ?1
         WHERE sp.tenant_id = ?1 AND s.customer_id = ?2
         ORDER BY sp.created_at ASC, sp.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "saleId": r.get::<_, String>(1)?,
                "method": r.get::<_, String>(2)?,
                "amount": r.get::<_, f64>(3)?,
                "loyaltyPoints": r.get::<_, Option<i64>>(4)?,
                "reference": r.get::<_, Option<String>>(5)?,
                "createdAt": r.get::<_, String>(6)?,
            }))
        },
    )?;

    let payment_provider_transactions = collect_rows(
        tx,
        "SELECT po.id, po.sale_payment_id, po.rail_id, po.kind, po.status, po.amount,
                po.currency_code, po.reference, po.provider_transaction_id, po.created_at, po.updated_at
         FROM payment_outbox po
         INNER JOIN sale_payments sp ON po.sale_payment_id = sp.id AND sp.tenant_id = ?1
         INNER JOIN sales s ON sp.sale_id = s.id AND s.tenant_id = ?1
         WHERE po.tenant_id = ?1 AND s.customer_id = ?2
         ORDER BY po.created_at ASC, po.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "salePaymentId": r.get::<_, Option<String>>(1)?,
                "railId": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "status": r.get::<_, String>(4)?,
                "amount": r.get::<_, f64>(5)?,
                "currencyCode": r.get::<_, String>(6)?,
                "reference": r.get::<_, String>(7)?,
                "providerTransactionId": r.get::<_, Option<String>>(8)?,
                "createdAt": r.get::<_, String>(9)?,
                "updatedAt": r.get::<_, String>(10)?,
            }))
        },
    )?;

    let sale_returns = collect_rows(
        tx,
        "SELECT sr.id, sr.sale_id, sr.destination, sr.subtotal, sr.tip_amount,
                sr.service_charge_amount, sr.discount_amount, sr.tax_amount, sr.refund_amount,
                sr.currency_code, sr.reason, sr.created_at, sr.updated_at
         FROM sale_returns sr
         INNER JOIN sales s ON sr.sale_id = s.id AND s.tenant_id = ?1
         WHERE sr.tenant_id = ?1 AND s.customer_id = ?2
         ORDER BY sr.created_at ASC, sr.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "saleId": r.get::<_, String>(1)?,
                "destination": r.get::<_, String>(2)?,
                "subtotal": r.get::<_, f64>(3)?,
                "tipAmount": r.get::<_, f64>(4)?,
                "serviceChargeAmount": r.get::<_, f64>(5)?,
                "discountAmount": r.get::<_, f64>(6)?,
                "taxAmount": r.get::<_, f64>(7)?,
                "refundAmount": r.get::<_, f64>(8)?,
                "currencyCode": r.get::<_, String>(9)?,
                "reason": r.get::<_, Option<String>>(10)?,
                "createdAt": r.get::<_, String>(11)?,
                "updatedAt": r.get::<_, String>(12)?,
            }))
        },
    )?;

    let sale_return_items = collect_rows(
        tx,
        "SELECT sri.id, sri.sale_return_id, sri.sale_item_id, sri.product_id,
                sri.product_name_snapshot, sri.product_sku_snapshot, sri.quantity, sri.unit_price,
                sri.discount_rate, sri.tax_kind, sri.tax_rate, sri.subtotal, sri.discount_amount,
                sri.tax_amount, sri.total, sri.currency_code, sri.created_at
         FROM sale_return_items sri
         INNER JOIN sale_returns sr ON sri.sale_return_id = sr.id AND sr.tenant_id = ?1
         INNER JOIN sales s ON sr.sale_id = s.id AND s.tenant_id = ?1
         WHERE sri.tenant_id = ?1 AND s.customer_id = ?2
         ORDER BY sr.created_at ASC, sri.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "saleReturnId": r.get::<_, String>(1)?,
                "saleItemId": r.get::<_, String>(2)?,
                "productId": r.get::<_, String>(3)?,
                "productNameSnapshot": r.get::<_, Option<String>>(4)?,
                "productSkuSnapshot": r.get::<_, Option<String>>(5)?,
                "quantity": r.get::<_, f64>(6)?,
                "unitPrice": r.get::<_, f64>(7)?,
                "discountRate": r.get::<_, f64>(8)?,
                "taxKind": r.get::<_, String>(9)?,
                "taxRate": r.get::<_, f64>(10)?,
                "subtotal": r.get::<_, f64>(11)?,
                "discountAmount": r.get::<_, f64>(12)?,
                "taxAmount": r.get::<_, f64>(13)?,
                "total": r.get::<_, f64>(14)?,
                "currencyCode": r.get::<_, String>(15)?,
                "createdAt": r.get::<_, String>(16)?,
            }))
        },
    )?;

    let sale_return_item_tax_components = collect_rows(
        tx,
        "SELECT c.sale_return_item_id, c.component_key, c.tax_kind, c.tax_rate,
                c.taxable_amount, c.tax_amount, c.position
         FROM sale_return_item_tax_components c
         INNER JOIN sale_return_items sri ON c.sale_return_item_id = sri.id AND sri.tenant_id = ?1
         INNER JOIN sale_returns sr ON sri.sale_return_id = sr.id AND sr.tenant_id = ?1
         INNER JOIN sales s ON sr.sale_id = s.id AND s.tenant_id = ?1
         WHERE c.tenant_id = ?1 AND s.customer_id = ?2
         ORDER BY c.sale_return_item_id ASC, c.position ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "saleReturnItemId": r.get::<_, String>(0)?,
                "componentKey": r.get::<_, String>(1)?,
                "taxKind": r.get::<_, String>(2)?,
                "taxRate": r.get::<_, f64>(3)?,
                "taxableAmount": r.get::<_, f64>(4)?,
                "taxAmount": r.get::<_, f64>(5)?,
                "position": r.get::<_, i64>(6)?,
            }))
        },
    )?;

    let sale_return_payment_allocations = collect_rows(
        tx,
        "SELECT a.id, a.sale_return_id, a.sale_payment_id, a.original_method, a.destination,
                a.amount, a.loyalty_points, a.external_reference, a.created_at
         FROM sale_return_payment_allocations a
         INNER JOIN sale_returns sr ON a.sale_return_id = sr.id AND sr.tenant_id = ?1
         INNER JOIN sales s ON sr.sale_id = s.id AND s.tenant_id = ?1
         WHERE a.tenant_id = ?1 AND s.customer_id = ?2
         ORDER BY sr.created_at ASC, a.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "saleReturnId": r.get::<_, String>(1)?,
                "salePaymentId": r.get::<_, Option<String>>(2)?,
                "originalMethod": r.get::<_, String>(3)?,
                "destination": r.get::<_, String>(4)?,
                "amount": r.get::<_, f64>(5)?,
                "loyaltyPoints": r.get::<_, Option<i64>>(6)?,
                "externalReference": r.get::<_, Option<String>>(7)?,
                "createdAt": r.get::<_, String>(8)?,
            }))
        },
    )?;

    let sale_exchanges = collect_rows(
        tx,
        "SELECT ex.id, ex.sale_return_id, ex.replacement_sale_id, ex.created_at
         FROM sale_exchanges ex
         INNER JOIN sale_returns sr ON ex.sale_return_id = sr.id AND sr.tenant_id = ?1
         INNER JOIN sales s ON sr.sale_id = s.id AND s.tenant_id = ?1
         WHERE ex.tenant_id = ?1 AND s.customer_id = ?2
         ORDER BY ex.created_at ASC, ex.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "saleReturnId": r.get::<_, String>(1)?,
                "replacementSaleId": r.get::<_, String>(2)?,
                "createdAt": r.get::<_, String>(3)?,
            }))
        },
    )?;

    let store_credit_accounts = collect_rows(
        tx,
        "SELECT id, currency_code, balance, created_at, updated_at
         FROM store_credit_accounts
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY currency_code ASC, id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "currencyCode": r.get::<_, String>(1)?,
                "balance": r.get::<_, f64>(2)?,
                "createdAt": r.get::<_, String>(3)?,
                "updatedAt": r.get::<_, String>(4)?,
            }))
        },
    )?;

    let store_credit_movements = collect_rows(
        tx,
        "SELECT id, account_id, sale_return_id, sale_id, sale_payment_id, source_movement_id,
                kind, amount, balance_after, currency_code, note, created_at
         FROM store_credit_movements
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY created_at ASC, id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "accountId": r.get::<_, String>(1)?,
                "saleReturnId": r.get::<_, Option<String>>(2)?,
                "saleId": r.get::<_, Option<String>>(3)?,
                "salePaymentId": r.get::<_, Option<String>>(4)?,
                "sourceMovementId": r.get::<_, Option<String>>(5)?,
                "kind": r.get::<_, String>(6)?,
                "amount": r.get::<_, f64>(7)?,
                "balanceAfter": r.get::<_, f64>(8)?,
                "currencyCode": r.get::<_, String>(9)?,
                "note": r.get::<_, Option<String>>(10)?,
                "createdAt": r.get::<_, String>(11)?,
            }))
        },
    )?;

    let loyalty_accounts = collect_rows(
        tx,
        "SELECT id, points, created_at, updated_at
         FROM loyalty_accounts
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "points": r.get::<_, i64>(1)?,
                "createdAt": r.get::<_, String>(2)?,
                "updatedAt": r.get::<_, String>(3)?,
            }))
        },
    )?;

    let loyalty_movements = collect_rows(
        tx,
        "SELECT lm.id, lm.account_id, lm.sale_id, lm.sale_return_id, lm.sale_payment_id,
                lm.source_movement_id, lm.kind, lm.points, lm.rate_at_earn, lm.value_per_point,
                lm.money_amount, lm.currency_code, lm.note, lm.created_at
         FROM loyalty_movements lm
         INNER JOIN loyalty_accounts la ON lm.account_id = la.id AND la.tenant_id = ?1
         WHERE lm.tenant_id = ?1 AND la.customer_id = ?2
         ORDER BY lm.created_at ASC, lm.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "accountId": r.get::<_, String>(1)?,
                "saleId": r.get::<_, Option<String>>(2)?,
                "saleReturnId": r.get::<_, Option<String>>(3)?,
                "salePaymentId": r.get::<_, Option<String>>(4)?,
                "sourceMovementId": r.get::<_, Option<String>>(5)?,
                "kind": r.get::<_, String>(6)?,
                "points": r.get::<_, i64>(7)?,
                "rateAtEarn": r.get::<_, Option<f64>>(8)?,
                "valuePerPoint": r.get::<_, Option<f64>>(9)?,
                "moneyAmount": r.get::<_, Option<f64>>(10)?,
                "currencyCode": r.get::<_, Option<String>>(11)?,
                "note": r.get::<_, Option<String>>(12)?,
                "createdAt": r.get::<_, String>(13)?,
            }))
        },
    )?;

    let quotations = collect_rows(
        tx,
        "SELECT id, quotation_number, status, subtotal, tax_amount, discount_amount, total,
                currency_code, exchange_rate_at_sale, settle_currency_code, valid_until, notes,
                created_at, updated_at
         FROM quotations
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY created_at ASC, id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "quotationNumber": r.get::<_, String>(1)?,
                "status": r.get::<_, String>(2)?,
                "subtotal": r.get::<_, f64>(3)?,
                "taxAmount": r.get::<_, f64>(4)?,
                "discountAmount": r.get::<_, f64>(5)?,
                "total": r.get::<_, f64>(6)?,
                "currencyCode": r.get::<_, String>(7)?,
                "exchangeRateAtSale": r.get::<_, Option<f64>>(8)?,
                "settleCurrencyCode": r.get::<_, Option<String>>(9)?,
                "validUntil": r.get::<_, Option<String>>(10)?,
                "notes": r.get::<_, Option<String>>(11)?,
                "createdAt": r.get::<_, String>(12)?,
                "updatedAt": r.get::<_, String>(13)?,
            }))
        },
    )?;

    let quotation_items = collect_rows(
        tx,
        "SELECT qi.id, qi.quotation_id, qi.product_id, p.name, p.sku, qi.quantity, qi.unit_price,
                qi.discount, qi.tax_rate, qi.tax_kind, qi.tax_amount, qi.total, qi.currency_code,
                qi.exchange_rate_at_sale, qi.settle_currency_code, qi.created_at
         FROM quotation_items qi
         INNER JOIN quotations q ON qi.quotation_id = q.id AND q.tenant_id = ?1
         LEFT JOIN products p ON qi.product_id = p.id AND p.tenant_id = ?1
         WHERE q.customer_id = ?2
         ORDER BY q.created_at ASC, qi.id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "quotationId": r.get::<_, String>(1)?,
                "productId": r.get::<_, String>(2)?,
                "productName": r.get::<_, Option<String>>(3)?,
                "productSku": r.get::<_, Option<String>>(4)?,
                "quantity": r.get::<_, f64>(5)?,
                "unitPrice": r.get::<_, f64>(6)?,
                "discount": r.get::<_, f64>(7)?,
                "taxRate": r.get::<_, f64>(8)?,
                "taxKind": r.get::<_, String>(9)?,
                "taxAmount": r.get::<_, f64>(10)?,
                "total": r.get::<_, f64>(11)?,
                "currencyCode": r.get::<_, String>(12)?,
                "exchangeRateAtSale": r.get::<_, Option<f64>>(13)?,
                "settleCurrencyCode": r.get::<_, Option<String>>(14)?,
                "createdAt": r.get::<_, String>(15)?,
            }))
        },
    )?;

    let quotation_item_tax_components = collect_rows(
        tx,
        "SELECT c.quotation_item_id, c.component_key, c.tax_kind, c.tax_rate,
                c.taxable_amount, c.tax_amount, c.position
         FROM quotation_item_tax_components c
         INNER JOIN quotation_items qi ON c.quotation_item_id = qi.id
         INNER JOIN quotations q ON qi.quotation_id = q.id AND q.tenant_id = ?1 AND q.customer_id = ?2
         WHERE c.tenant_id = ?1
         ORDER BY c.quotation_item_id ASC, c.position ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "quotationItemId": r.get::<_, String>(0)?,
                "componentKey": r.get::<_, String>(1)?,
                "taxKind": r.get::<_, String>(2)?,
                "taxRate": r.get::<_, f64>(3)?,
                "taxableAmount": r.get::<_, f64>(4)?,
                "taxAmount": r.get::<_, f64>(5)?,
                "position": r.get::<_, i64>(6)?,
            }))
        },
    )?;

    let ledger_entries = collect_rows(
        tx,
        "SELECT id, occurred_at, kind, amount, reference_sale_id, note, created_at
         FROM customer_ledger_entries
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY occurred_at ASC, id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "occurredAt": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "amount": r.get::<_, f64>(3)?,
                "referenceSaleId": r.get::<_, Option<String>>(4)?,
                "note": r.get::<_, Option<String>>(5)?,
                "createdAt": r.get::<_, String>(6)?,
            }))
        },
    )?;

    let delivery_orders = collect_rows(
        tx,
        "SELECT id, customer_name, customer_phone, address, address_notes, status, total_amount,
                items_snapshot, sale_id, accepted_at, preparing_at, dispatched_at, delivered_at,
                cancelled_at, created_at, updated_at
         FROM delivery_orders
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY accepted_at ASC, id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "customerName": r.get::<_, String>(1)?,
                "customerPhone": r.get::<_, Option<String>>(2)?,
                "address": r.get::<_, String>(3)?,
                "addressNotes": r.get::<_, Option<String>>(4)?,
                "status": r.get::<_, String>(5)?,
                "totalAmount": r.get::<_, f64>(6)?,
                "itemsSnapshot": r.get::<_, Option<String>>(7)?,
                "saleId": r.get::<_, Option<String>>(8)?,
                "acceptedAt": r.get::<_, String>(9)?,
                "preparingAt": r.get::<_, Option<String>>(10)?,
                "dispatchedAt": r.get::<_, Option<String>>(11)?,
                "deliveredAt": r.get::<_, Option<String>>(12)?,
                "cancelledAt": r.get::<_, Option<String>>(13)?,
                "createdAt": r.get::<_, String>(14)?,
                "updatedAt": r.get::<_, String>(15)?,
            }))
        },
    )?;

    let fiscal_documents = collect_rows(
        tx,
        "SELECT id, source, source_id, kind, document_number, cufe, status, buyer_tax_id,
                buyer_country_code, buyer_tax_id_type_code, buyer_name, buyer_email, buyer_address,
                buyer_city, buyer_department, buyer_country, subtotal, tax_amount, discount_amount,
                total_amount, currency_code, locale_code, original_cufe, reason_code,
                emitted_at, updated_at
         FROM fiscal_documents
         WHERE tenant_id = ?1 AND customer_id = ?2
         ORDER BY emitted_at ASC, id ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "source": r.get::<_, String>(1)?,
                "sourceId": r.get::<_, String>(2)?,
                "kind": r.get::<_, String>(3)?,
                "documentNumber": r.get::<_, String>(4)?,
                "cufe": r.get::<_, Option<String>>(5)?,
                "status": r.get::<_, String>(6)?,
                "buyerTaxId": r.get::<_, Option<String>>(7)?,
                "buyerCountryCode": r.get::<_, Option<String>>(8)?,
                "buyerTaxIdTypeCode": r.get::<_, Option<String>>(9)?,
                "buyerName": r.get::<_, Option<String>>(10)?,
                "buyerEmail": r.get::<_, Option<String>>(11)?,
                "buyerAddress": r.get::<_, Option<String>>(12)?,
                "buyerCity": r.get::<_, Option<String>>(13)?,
                "buyerDepartment": r.get::<_, Option<String>>(14)?,
                "buyerCountry": r.get::<_, Option<String>>(15)?,
                "subtotal": r.get::<_, f64>(16)?,
                "taxAmount": r.get::<_, f64>(17)?,
                "discountAmount": r.get::<_, f64>(18)?,
                "totalAmount": r.get::<_, f64>(19)?,
                "currencyCode": r.get::<_, String>(20)?,
                "localeCode": r.get::<_, String>(21)?,
                "originalCufe": r.get::<_, Option<String>>(22)?,
                "reasonCode": r.get::<_, Option<String>>(23)?,
                "emittedAt": r.get::<_, String>(24)?,
                "updatedAt": r.get::<_, String>(25)?,
            }))
        },
    )?;

    let fiscal_document_items = collect_rows(
        tx,
        "SELECT fdi.id, fdi.fiscal_document_id, fdi.line_number, fdi.product_id, fdi.product_name,
                fdi.product_sku, fdi.unit_measure_code, fdi.quantity, fdi.unit_price,
                fdi.discount_amount, fdi.tax_rate, fdi.tax_amount, fdi.tax_category_code, fdi.line_total
         FROM fiscal_document_items fdi
         INNER JOIN fiscal_documents fd ON fdi.fiscal_document_id = fd.id AND fd.tenant_id = ?1
         WHERE fd.customer_id = ?2
         ORDER BY fd.emitted_at ASC, fdi.line_number ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "fiscalDocumentId": r.get::<_, String>(1)?,
                "lineNumber": r.get::<_, i64>(2)?,
                "productId": r.get::<_, Option<String>>(3)?,
                "productName": r.get::<_, String>(4)?,
                "productSku": r.get::<_, Option<String>>(5)?,
                "unitMeasureCode": r.get::<_, String>(6)?,
                "quantity": r.get::<_, f64>(7)?,
                "unitPrice": r.get::<_, f64>(8)?,
                "discountAmount": r.get::<_, f64>(9)?,
                "taxRate": r.get::<_, f64>(10)?,
                "taxAmount": r.get::<_, f64>(11)?,
                "taxCategoryCode": r.get::<_, String>(12)?,
                "lineTotal": r.get::<_, f64>(13)?,
            }))
        },
    )?;

    let fiscal_document_item_tax_components = collect_rows(
        tx,
        "SELECT c.fiscal_document_item_id, c.component_key, c.tax_kind, c.tax_category_code,
                c.tax_rate, c.taxable_amount, c.tax_amount, c.position
         FROM fiscal_document_item_tax_components c
         INNER JOIN fiscal_document_items fdi ON c.fiscal_document_item_id = fdi.id
         INNER JOIN fiscal_documents fd ON fdi.fiscal_document_id = fd.id AND fd.tenant_id = ?1 AND fd.customer_id = ?2
         WHERE c.tenant_id = ?1
         ORDER BY c.fiscal_document_item_id ASC, c.position ASC",
        tenant_id,
        customer_id,
        |r| {
            Ok(json!({
                "fiscalDocumentItemId": r.get::<_, String>(0)?,
                "componentKey": r.get::<_, String>(1)?,
                "taxKind": r.get::<_, String>(2)?,
                "taxCategoryCode": r.get::<_, String>(3)?,
                "taxRate": r.get::<_, f64>(4)?,
                "taxableAmount": r.get::<_, f64>(5)?,
                "taxAmount": r.get::<_, f64>(6)?,
                "position": r.get::<_, i64>(7)?,
            }))
        },
    )?;

    let customer_audit_events = collect_rows(
        tx,
        "SELECT action, before, after, metadata, created_at
         FROM audit_logs
         WHERE tenant_id = ?1 AND resource_type = 'customer' AND resource_id = ?2
         ORDER BY created_at ASC, id ASC",
        tenant_id,
        customer_id,
        |r| {
            let before = parse_json_opt(r.get::<_, Option<String>>(1)?.as_deref())?;
            let after = parse_json_opt(r.get::<_, Option<String>>(2)?.as_deref())?;
            let metadata = parse_json_opt(r.get::<_, Option<String>>(3)?.as_deref())?;
            Ok(json!({
                "action": r.get::<_, String>(0)?,
                "createdAt": r.get::<_, String>(4)?,
                "details": {
                    "creditLimitBefore": read_json_number(before.as_ref(), "creditLimit"),
                    "creditLimitAfter": read_json_number(after.as_ref(), "creditLimit"),
                    "customerNameAtEvent": read_json_str(metadata.as_ref(), "customerName"),
                    "customerEmailAtEvent": read_json_str(metadata.as_ref(), "customerEmail"),
                }
            }))
        },
    )?;

    let sections: [(&str, Vec<Value>); 27] = [
        ("pharmacyCustomerAllergies", pharmacy_allergies),
        ("pharmacyPrescriptionEvidence", pharmacy_evidence),
        ("pharmacyDispensations", pharmacy_dispensations),
        ("sales", sales_rows),
        ("saleItems", sale_item_rows),
        ("saleItemPromotions", sale_item_promotions),
        ("saleItemTaxComponents", sale_item_tax_components),
        ("salePayments", sale_payments),
        ("paymentProviderTransactions", payment_provider_transactions),
        ("saleReturns", sale_returns),
        ("saleReturnItems", sale_return_items),
        (
            "saleReturnItemTaxComponents",
            sale_return_item_tax_components,
        ),
        (
            "saleReturnPaymentAllocations",
            sale_return_payment_allocations,
        ),
        ("saleExchanges", sale_exchanges),
        ("storeCreditAccounts", store_credit_accounts),
        ("storeCreditMovements", store_credit_movements),
        ("loyaltyAccounts", loyalty_accounts),
        ("loyaltyMovements", loyalty_movements),
        ("quotations", quotations),
        ("quotationItems", quotation_items),
        ("quotationItemTaxComponents", quotation_item_tax_components),
        ("ledgerEntries", ledger_entries),
        ("deliveryOrders", delivery_orders),
        ("fiscalDocuments", fiscal_documents),
        ("fiscalDocumentItems", fiscal_document_items),
        (
            "fiscalDocumentItemTaxComponents",
            fiscal_document_item_tax_components,
        ),
        ("customerAuditEvents", customer_audit_events),
    ];

    let mut counts_map = Map::new();
    let mut records_map = Map::new();
    for (name, list) in sections {
        counts_map.insert(name.to_string(), json!(list.len()));
        records_map.insert(name.to_string(), Value::Array(list));
    }

    let audit_meta = json!({
        "schemaVersion": CUSTOMER_PERSONAL_DATA_SCHEMA_VERSION,
        "recordCounts": Value::Object(counts_map),
    });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "customer.personal_data.export",
            resource_type: "customer",
            resource_id: customer_id,
            before: None,
            after: None,
            metadata: Some(&audit_meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(json!({
        "schema": CUSTOMER_PERSONAL_DATA_SCHEMA,
        "schemaVersion": CUSTOMER_PERSONAL_DATA_SCHEMA_VERSION,
        "generatedAt": generated_at,
        "subject": subject,
        "records": Value::Object(records_map),
    }))
}

fn normalize_label(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut prev_space = true;
    for ch in value.nfkd() {
        if unicode_normalization::char::is_combining_mark(ch) {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

struct CustomerNameEraser {
    known: Vec<String>,
    normalized: Vec<String>,
}

impl CustomerNameEraser {
    fn from_tx(tx: &Transaction<'_>, tenant_id: &str, customer_id: &str) -> Result<Self, DbError> {
        let mut raw_names: Vec<String> = Vec::new();
        if let Some(name) = tx
            .query_row(
                "SELECT name FROM customers WHERE tenant_id = ?1 AND id = ?2 LIMIT 1",
                params![tenant_id, customer_id],
                |r| r.get::<_, String>(0),
            )
            .optional()?
        {
            raw_names.push(name);
        }

        let mut sold_stmt = tx.prepare(
            "SELECT DISTINCT customer_name_snapshot FROM sales
             WHERE tenant_id = ?1 AND customer_id = ?2 AND customer_name_snapshot IS NOT NULL",
        )?;
        for name in
            sold_stmt.query_map(params![tenant_id, customer_id], |r| r.get::<_, String>(0))?
        {
            raw_names.push(name?);
        }

        let mut del_stmt = tx.prepare(
            "SELECT DISTINCT customer_name FROM delivery_orders
             WHERE tenant_id = ?1 AND customer_id = ?2",
        )?;
        for name in
            del_stmt.query_map(params![tenant_id, customer_id], |r| r.get::<_, String>(0))?
        {
            raw_names.push(name?);
        }

        let mut audit_stmt = tx.prepare(
            "SELECT metadata FROM audit_logs
             WHERE tenant_id = ?1 AND resource_type = 'customer' AND resource_id = ?2
               AND metadata IS NOT NULL",
        )?;
        for raw in
            audit_stmt.query_map(params![tenant_id, customer_id], |r| r.get::<_, String>(0))?
        {
            if let Some(val) = parse_json_opt(Some(&raw?))?
                && let Some(name) = val.get("customerName").and_then(Value::as_str)
            {
                raw_names.push(name.to_string());
            }
        }

        let mut outbox_stmt = tx.prepare(
            "SELECT payload FROM sync_outbox
             WHERE tenant_id = ?1 AND entity_type = 'customers' AND entity_id = ?2",
        )?;
        for raw in
            outbox_stmt.query_map(params![tenant_id, customer_id], |r| r.get::<_, String>(0))?
        {
            if let Some(val) = parse_json_opt(Some(&raw?))?
                && let Some(name) = val.get("name").and_then(Value::as_str)
            {
                raw_names.push(name.to_string());
            }
        }

        let mut seen = HashSet::new();
        let mut known = Vec::new();
        for name in raw_names {
            if !normalize_label(&name).is_empty() && seen.insert(name.clone()) {
                known.push(name);
            }
        }
        // Longest first so a shorter former name does not leave half of a longer one.
        known.sort_by_key(|b| std::cmp::Reverse(b.encode_utf16().count()));
        let normalized = known.iter().map(|n| normalize_label(n)).collect();
        Ok(Self { known, normalized })
    }

    fn carries_name(&self, label: &str) -> bool {
        let norm = normalize_label(label);
        self.normalized.iter().any(|n| norm.contains(n.as_str()))
    }

    fn erase(&self, label: &str) -> String {
        let mut cleaned = label.to_string();
        for name in &self.known {
            cleaned = cleaned.replace(name, ANONYMIZED_CUSTOMER_NAME);
        }
        if self.carries_name(&cleaned) {
            ANONYMIZED_CUSTOMER_NAME.to_string()
        } else {
            cleaned
        }
    }
}

fn load_sale_item_promotion_json(
    tx: &Transaction<'_>,
    tenant_id: &str,
    id: &str,
) -> Result<Option<Value>, DbError> {
    Ok(tx
        .query_row(
            "SELECT id, tenant_id, sale_item_id, promotion_id, promotion_version,
                    name_snapshot, discount_pct, discount_amount, priority,
                    combinable, position, source, source_lot_id, created_at
             FROM sale_item_promotions
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, id],
            |r| {
                Ok(json!({
                    "id": r.get::<_, String>(0)?,
                    "tenantId": r.get::<_, String>(1)?,
                    "saleItemId": r.get::<_, String>(2)?,
                    "promotionId": r.get::<_, String>(3)?,
                    "promotionVersion": r.get::<_, i64>(4)?,
                    "nameSnapshot": r.get::<_, String>(5)?,
                    "discountPct": r.get::<_, f64>(6)?,
                    "discountAmount": r.get::<_, f64>(7)?,
                    "priority": r.get::<_, i64>(8)?,
                    "combinable": r.get::<_, i64>(9)? != 0,
                    "position": r.get::<_, i64>(10)?,
                    "source": r.get::<_, String>(11)?,
                    "sourceLotId": r.get::<_, Option<String>>(12)?,
                    "createdAt": r.get::<_, String>(13)?,
                }))
            },
        )
        .optional()?)
}

fn load_promotion_row(
    tx: &Transaction<'_>,
    tenant_id: &str,
    id: &str,
) -> Result<Option<(String, i64, Value)>, DbError> {
    Ok(tx
        .query_row(
            "SELECT id, tenant_id, name, status, rule_kind, discount_pct, discount_amount,
                    buy_quantity, pay_quantity, site_id, product_id, category_id, customer_id,
                    min_quantity, starts_at, ends_at, schedule_days, schedule_start_time,
                    schedule_end_time, priority, combinable, source, source_price_suggestion_id,
                    source_lot_id, version, created_by, updated_by, created_at, updated_at
             FROM promotions
             WHERE tenant_id = ?1 AND id = ?2
             LIMIT 1",
            params![tenant_id, id],
            |r| {
                let name: String = r.get(2)?;
                let version: i64 = r.get(24)?;
                let schedule_days = parse_json_opt(r.get::<_, Option<String>>(16)?.as_deref())?;
                let data = json!({
                    "id": r.get::<_, String>(0)?,
                    "tenantId": r.get::<_, String>(1)?,
                    "name": name,
                    "status": r.get::<_, String>(3)?,
                    "ruleKind": r.get::<_, String>(4)?,
                    "discountPct": r.get::<_, f64>(5)?,
                    "discountAmount": r.get::<_, Option<f64>>(6)?,
                    "buyQuantity": r.get::<_, Option<i64>>(7)?,
                    "payQuantity": r.get::<_, Option<i64>>(8)?,
                    "siteId": r.get::<_, Option<String>>(9)?,
                    "productId": r.get::<_, Option<String>>(10)?,
                    "categoryId": r.get::<_, Option<String>>(11)?,
                    "customerId": r.get::<_, Option<String>>(12)?,
                    "minQuantity": r.get::<_, f64>(13)?,
                    "startsAt": r.get::<_, Option<String>>(14)?,
                    "endsAt": r.get::<_, Option<String>>(15)?,
                    "scheduleDays": schedule_days,
                    "scheduleStartTime": r.get::<_, Option<String>>(17)?,
                    "scheduleEndTime": r.get::<_, Option<String>>(18)?,
                    "priority": r.get::<_, i64>(19)?,
                    "combinable": r.get::<_, i64>(20)? != 0,
                    "source": r.get::<_, String>(21)?,
                    "sourcePriceSuggestionId": r.get::<_, Option<String>>(22)?,
                    "sourceLotId": r.get::<_, Option<String>>(23)?,
                    "version": version,
                    "createdBy": r.get::<_, String>(25)?,
                    "updatedBy": r.get::<_, String>(26)?,
                    "createdAt": r.get::<_, String>(27)?,
                    "updatedAt": r.get::<_, String>(28)?,
                });
                Ok((name, version, data))
            },
        )
        .optional()?)
}

fn scrub_sold_promotion_labels(
    tx: &Transaction<'_>,
    tenant_id: &str,
    promotion_ids: &[String],
    names: &CustomerNameEraser,
) -> Result<(), DbError> {
    if promotion_ids.is_empty() {
        return Ok(());
    }
    let ids_json = serde_json::to_string(promotion_ids).unwrap_or_else(|_| "[]".to_string());
    let lines: Vec<(String, String)> = tx
        .prepare(
            "SELECT id, name_snapshot
             FROM sale_item_promotions
             WHERE tenant_id = ?1 AND promotion_id IN (SELECT value FROM json_each(?2))",
        )?
        .query_map(params![tenant_id, ids_json], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    for (line_id, name_snapshot) in lines {
        if !names.carries_name(&name_snapshot) {
            continue;
        }
        let cleaned = names.erase(&name_snapshot);
        tx.execute(
            "UPDATE sale_item_promotions SET name_snapshot = ?1 WHERE tenant_id = ?2 AND id = ?3",
            params![cleaned, tenant_id, line_id],
        )?;
        let Some(data) = load_sale_item_promotion_json(tx, tenant_id, &line_id)? else {
            continue;
        };
        let unsent: Option<String> = tx
            .query_row(
                "SELECT id FROM sync_outbox
                 WHERE tenant_id = ?1 AND entity_type = 'sale_item_promotions' AND entity_id = ?2
                   AND status IN ('queued', 'retrying', 'submitting', 'dead_letter')
                 LIMIT 1",
                params![tenant_id, line_id],
                |r| r.get(0),
            )
            .optional()?;
        let data_str = data.to_string();
        tx.execute(
            "UPDATE sync_outbox SET payload = ?1
             WHERE tenant_id = ?2 AND entity_type = 'sale_item_promotions' AND entity_id = ?3",
            params![data_str, tenant_id, line_id],
        )?;
        if unsent.is_none() {
            enqueue_sync_in_tx(
                tx,
                &EnqueueSyncArgs {
                    tenant_id,
                    entity_type: "sale_item_promotions",
                    entity_id: &line_id,
                    operation: "update",
                    data: &data,
                    device_id: None,
                    idempotency_key: None,
                    operation_id: None,
                },
            )?;
        }
        tx.execute(
            "UPDATE sync_conflicts SET local_data = ?1, remote_data = NULL
             WHERE tenant_id = ?2 AND entity_type = 'sale_item_promotions' AND entity_id = ?3",
            params![data_str, tenant_id, line_id],
        )?;
    }
    Ok(())
}

fn snapshot_carries_customer(
    snapshot: Option<&Value>,
    customer_id: &str,
    names: &CustomerNameEraser,
) -> bool {
    let Some(obj) = snapshot.and_then(Value::as_object) else {
        return false;
    };
    obj.get("customerId").and_then(Value::as_str) == Some(customer_id)
        || obj
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| names.carries_name(name))
}

#[allow(clippy::too_many_arguments)]
fn scrub_reassigned_promotions(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    customer_id: &str,
    actor_id: &str,
    now: &str,
    names: &CustomerNameEraser,
) -> Result<Vec<String>, DbError> {
    let mut linked_ids: HashSet<String> = HashSet::new();
    for id in tx
        .prepare(
            "SELECT resource_id FROM audit_logs
             WHERE tenant_id = ?1 AND resource_type = 'promotion'
               AND (json_extract(before, '$.customerId') = ?2
                    OR json_extract(after, '$.customerId') = ?2)",
        )?
        .query_map(params![tenant_id, customer_id], |r| r.get::<_, String>(0))?
    {
        linked_ids.insert(id?);
    }
    for id in tx
        .prepare(
            "SELECT entity_id FROM sync_outbox
             WHERE tenant_id = ?1 AND entity_type = 'promotions'
               AND json_extract(payload, '$.customerId') = ?2",
        )?
        .query_map(params![tenant_id, customer_id], |r| r.get::<_, String>(0))?
    {
        linked_ids.insert(id?);
    }
    for id in tx
        .prepare(
            "SELECT entity_id FROM sync_conflicts
             WHERE tenant_id = ?1 AND entity_type = 'promotions'
               AND (json_extract(local_data, '$.customerId') = ?2
                    OR json_extract(remote_data, '$.customerId') = ?2)",
        )?
        .query_map(params![tenant_id, customer_id], |r| r.get::<_, String>(0))?
    {
        linked_ids.insert(id?);
    }
    if linked_ids.is_empty() {
        return Ok(Vec::new());
    }

    let linked_vec: Vec<&str> = linked_ids.iter().map(String::as_str).collect();
    let linked_json = serde_json::to_string(&linked_vec).unwrap_or_else(|_| "[]".to_string());
    let former_ids: Vec<String> = tx
        .prepare(
            "SELECT id FROM promotions
             WHERE tenant_id = ?1
               AND id IN (SELECT value FROM json_each(?2))
               AND customer_id IS NOT ?3",
        )?
        .query_map(params![tenant_id, linked_json, customer_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if former_ids.is_empty() {
        return Ok(Vec::new());
    }

    let former_json = serde_json::to_string(&former_ids).unwrap_or_else(|_| "[]".to_string());
    let audit_rows: Vec<(String, Option<String>, Option<String>)> = tx
        .prepare(
            "SELECT id, before, after FROM audit_logs
             WHERE tenant_id = ?1 AND resource_type = 'promotion'
               AND resource_id IN (SELECT value FROM json_each(?2))",
        )?
        .query_map(params![tenant_id, former_json], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut audit_ids = Vec::new();
    for (id, before, after) in audit_rows {
        let before = parse_json_opt(before.as_deref())?;
        let after = parse_json_opt(after.as_deref())?;
        if snapshot_carries_customer(before.as_ref(), customer_id, names)
            || snapshot_carries_customer(after.as_ref(), customer_id, names)
        {
            audit_ids.push(id);
        }
    }

    for id in &former_ids {
        let Some((cur_name, cur_version, mut cur_json)) = load_promotion_row(tx, tenant_id, id)?
        else {
            continue;
        };
        let renamed = names.carries_name(&cur_name);
        if renamed {
            let next_version = cur_version + 1;
            let erased_name = names.erase(&cur_name);
            tx.execute(
                "UPDATE promotions
                 SET name = ?1, version = ?2, updated_by = ?3, updated_at = ?4
                 WHERE tenant_id = ?5 AND id = ?6",
                params![erased_name, next_version, actor_id, now, tenant_id, id],
            )?;
            let before_val = json!({ "version": cur_version });
            let after_val = json!({ "version": next_version });
            let meta_val = json!({ "reason": "customer_privacy_disposition" });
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
                    metadata: Some(&meta_val),
                    operation_id: None,
                    id: None,
                    created_at: None,
                },
            )?;
            if let Some((_, _, refreshed)) = load_promotion_row(tx, tenant_id, id)? {
                cur_json = refreshed;
            }
        }

        let cur_json_str = cur_json.to_string();
        let copies: Vec<(String, String)> = tx
            .prepare(
                "SELECT id, payload FROM sync_outbox
                 WHERE tenant_id = ?1 AND entity_type = 'promotions' AND entity_id = ?2",
            )?
            .query_map(params![tenant_id, id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        for (copy_id, payload_raw) in copies {
            let payload = parse_json_opt(Some(&payload_raw))?;
            if snapshot_carries_customer(payload.as_ref(), customer_id, names) {
                tx.execute(
                    "UPDATE sync_outbox SET payload = ?1 WHERE tenant_id = ?2 AND id = ?3",
                    params![cur_json_str, tenant_id, copy_id],
                )?;
            }
        }
        if renamed {
            enqueue_sync_in_tx(
                tx,
                &EnqueueSyncArgs {
                    tenant_id,
                    entity_type: "promotions",
                    entity_id: id,
                    operation: "update",
                    data: &cur_json,
                    device_id: None,
                    idempotency_key: None,
                    operation_id: None,
                },
            )?;
        }

        let conflicts: Vec<(String, Option<String>, Option<String>)> = tx
            .prepare(
                "SELECT id, local_data, remote_data FROM sync_conflicts
                 WHERE tenant_id = ?1 AND entity_type = 'promotions' AND entity_id = ?2",
            )?
            .query_map(params![tenant_id, id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for (conflict_id, local_raw, remote_raw) in conflicts {
            let local_val = parse_json_opt(local_raw.as_deref())?;
            let remote_val = parse_json_opt(remote_raw.as_deref())?;
            let local_hit = snapshot_carries_customer(local_val.as_ref(), customer_id, names);
            let remote_hit = snapshot_carries_customer(remote_val.as_ref(), customer_id, names);
            if !local_hit && !remote_hit {
                continue;
            }
            let next_local = if local_hit {
                Some(cur_json_str.clone())
            } else {
                local_raw
            };
            let next_remote = if remote_hit {
                let mut obj = remote_val
                    .and_then(|v| v.as_object().cloned())
                    .unwrap_or_default();
                obj.insert("customerId".to_string(), Value::Null);
                obj.insert(
                    "name".to_string(),
                    Value::String(ANONYMIZED_CUSTOMER_NAME.to_string()),
                );
                obj.insert("status".to_string(), Value::String("archived".to_string()));
                Some(Value::Object(obj).to_string())
            } else {
                remote_raw
            };
            tx.execute(
                "UPDATE sync_conflicts SET local_data = ?1, remote_data = ?2
                 WHERE tenant_id = ?3 AND id = ?4",
                params![next_local, next_remote, tenant_id, conflict_id],
            )?;
        }
    }

    scrub_sold_promotion_labels(tx, tenant_id, &former_ids, names)?;
    Ok(audit_ids)
}

fn release_customer_exclusive_promotions(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    customer_id: &str,
    actor_id: &str,
    now: &str,
) -> Result<Vec<String>, DbError> {
    let rows: Vec<(String, String, i64)> = tx
        .prepare(
            "SELECT id, status, version FROM promotions
             WHERE tenant_id = ?1 AND customer_id = ?2",
        )?
        .query_map(params![tenant_id, customer_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let names = CustomerNameEraser::from_tx(tx, tenant_id, customer_id)?;
    let row_ids: Vec<String> = rows.iter().map(|(id, _, _)| id.clone()).collect();
    scrub_sold_promotion_labels(tx, tenant_id, &row_ids, &names)?;
    let reassigned_audit_ids = scrub_reassigned_promotions(
        tx,
        anchor_key,
        tenant_id,
        customer_id,
        actor_id,
        now,
        &names,
    )?;

    let prior_promotion_audit_ids: Vec<String> = if row_ids.is_empty() {
        Vec::new()
    } else {
        let row_ids_json = serde_json::to_string(&row_ids).unwrap_or_else(|_| "[]".to_string());
        tx.prepare(
            "SELECT id FROM audit_logs
             WHERE tenant_id = ?1 AND resource_type = 'promotion'
               AND resource_id IN (SELECT value FROM json_each(?2))",
        )?
        .query_map(params![tenant_id, row_ids_json], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?
    };

    let mut released_ids = Vec::with_capacity(rows.len());
    for (promo_id, status, version) in rows {
        let next_version = version + 1;
        tx.execute(
            "UPDATE promotions
             SET name = ?1, status = 'archived', customer_id = NULL, version = ?2,
                 updated_by = ?3, updated_at = ?4
             WHERE tenant_id = ?5 AND id = ?6 AND customer_id = ?7",
            params![
                ANONYMIZED_CUSTOMER_NAME,
                next_version,
                actor_id,
                now,
                tenant_id,
                promo_id,
                customer_id,
            ],
        )?;

        let had_unsynced_create: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM sync_outbox
                WHERE tenant_id = ?1 AND entity_type = 'promotions' AND entity_id = ?2
                  AND status IN ('queued', 'retrying', 'submitting', 'dead_letter')
                  AND operation = 'create'
             )",
            params![tenant_id, promo_id],
            |r| r.get(0),
        )?;
        let has_synced_row: bool = tx.query_row(
            "SELECT EXISTS(
                SELECT 1 FROM sync_outbox
                WHERE tenant_id = ?1 AND entity_type = 'promotions' AND entity_id = ?2
                  AND status = 'synced'
             )",
            params![tenant_id, promo_id],
            |r| r.get(0),
        )?;

        tx.execute(
            "DELETE FROM sync_outbox
             WHERE tenant_id = ?1 AND entity_type = 'promotions' AND entity_id = ?2",
            params![tenant_id, promo_id],
        )?;

        let updated_json = load_promotion_row(tx, tenant_id, &promo_id)?.map(|(_, _, data)| data);
        let updated_str = updated_json.as_ref().map(Value::to_string);
        tx.execute(
            "UPDATE sync_conflicts
             SET status = 'resolved', resolution = 'local_wins', local_data = ?1,
                 remote_data = NULL, resolved_at = ?2
             WHERE tenant_id = ?3 AND entity_type = 'promotions' AND entity_id = ?4
               AND status = 'pending'",
            params![updated_str, now, tenant_id, promo_id],
        )?;

        let before_val = json!({ "status": status, "version": version });
        let after_val = json!({ "status": "archived", "version": next_version });
        let meta_val = json!({
            "reason": "customer_privacy_disposition",
            "customerUnlinked": true,
        });
        let action = if status == "archived" {
            "promotion.update"
        } else {
            "promotion.status_changed"
        };
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action,
                resource_type: "promotion",
                resource_id: &promo_id,
                before: Some(&before_val),
                after: Some(&after_val),
                metadata: Some(&meta_val),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;

        if let Some(ref updated) = updated_json {
            enqueue_sync_in_tx(
                tx,
                &EnqueueSyncArgs {
                    tenant_id,
                    entity_type: "promotions",
                    entity_id: &promo_id,
                    operation: if had_unsynced_create && !has_synced_row {
                        "create"
                    } else {
                        "update"
                    },
                    data: updated,
                    device_id: None,
                    idempotency_key: None,
                    operation_id: None,
                },
            )?;
        }

        released_ids.push(promo_id);
    }

    if !prior_promotion_audit_ids.is_empty() || !reassigned_audit_ids.is_empty() {
        let mut to_redact =
            Vec::with_capacity(prior_promotion_audit_ids.len() + reassigned_audit_ids.len());
        to_redact.extend(prior_promotion_audit_ids);
        to_redact.extend(reassigned_audit_ids);
        redact_audit_log_payloads_in_tx(tx, anchor_key, tenant_id, &to_redact, now)?;
    }

    Ok(released_ids)
}

pub fn dispose_customer_personal_data_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    customer_id: &str,
    version: i64,
    confirmation: &str,
) -> Result<DisposeCustomerPrivacyResult, CustomerPrivacyError> {
    let Some((meta, preview)) = build_preview_internal(tx, tenant_id, customer_id)? else {
        return Err(CustomerPrivacyError::NotFound);
    };
    if meta.privacy_status != "active" {
        return Err(CustomerPrivacyError::AlreadyAnonymized);
    }
    if confirmation != meta.name {
        return Err(CustomerPrivacyError::ConfirmationMismatch);
    }
    let active_deliveries: i64 = tx.query_row(
        "SELECT COUNT(*) FROM delivery_orders
         WHERE tenant_id = ?1 AND customer_id = ?2
           AND status IN ('accepted', 'preparing', 'dispatched')",
        params![tenant_id, customer_id],
        |r| r.get(0),
    )?;
    if active_deliveries > 0 {
        return Err(CustomerPrivacyError::ActiveDeliveriesBlock);
    }

    let now = now_iso_utc();
    let allergy_ids: Vec<String> = tx
        .prepare(
            "SELECT id FROM pharmacy_customer_allergies
             WHERE tenant_id = ?1 AND customer_id = ?2",
        )?
        .query_map(params![tenant_id, customer_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    if !allergy_ids.is_empty() {
        tx.execute(
            "DELETE FROM pharmacy_customer_allergies WHERE tenant_id = ?1 AND customer_id = ?2",
            params![tenant_id, customer_id],
        )?;
    }

    let released_exclusive_promotion_ids = release_customer_exclusive_promotions(
        tx,
        anchor_key,
        tenant_id,
        customer_id,
        actor_id,
        &now,
    )?;

    let allergy_ids_json = serde_json::to_string(&allergy_ids).unwrap_or_else(|_| "[]".to_string());
    let customer_audit_ids: Vec<String> = tx
        .prepare(
            "SELECT id FROM audit_logs
             WHERE tenant_id = ?1
               AND (
                 (resource_type = 'customer' AND resource_id = ?2)
                 OR (resource_type = 'pharmacy_customer_allergy'
                     AND (
                       resource_id IN (SELECT value FROM json_each(?3))
                       OR json_extract(after, '$.customerId') = ?2
                       OR json_extract(before, '$.customerId') = ?2
                     ))
               )",
        )?
        .query_map(params![tenant_id, customer_id, allergy_ids_json], |r| {
            r.get(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    redact_audit_log_payloads_in_tx(tx, anchor_key, tenant_id, &customer_audit_ids, &now)?;

    tx.execute(
        "DELETE FROM sync_outbox WHERE tenant_id = ?1 AND entity_type = 'customers' AND entity_id = ?2",
        params![tenant_id, customer_id],
    )?;

    if preview.disposition == "delete" {
        let changed = tx.execute(
            "DELETE FROM customers
             WHERE id = ?1 AND tenant_id = ?2 AND version = ?3 AND privacy_status = 'active'",
            params![customer_id, tenant_id, version],
        )?;
        if changed != 1 {
            return Err(CustomerPrivacyError::StaleVersion {
                expected_version: version,
            });
        }

        let mut metadata = json!({
            "disposition": "deleted",
            "linkedRecordCounts": preview.linked_record_counts,
        });
        if !released_exclusive_promotion_ids.is_empty()
            && let Some(obj) = metadata.as_object_mut()
        {
            obj.insert(
                "releasedExclusivePromotionIds".to_string(),
                json!(released_exclusive_promotion_ids),
            );
        }
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id,
                actor_id,
                action: "customer.personal_data.delete",
                resource_type: "customer",
                resource_id: customer_id,
                before: None,
                after: None,
                metadata: Some(&metadata),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;

        let sync_data = json!({ "id": customer_id });
        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "customers",
                entity_id: customer_id,
                operation: "delete",
                data: &sync_data,
                device_id: None,
                idempotency_key: None,
                operation_id: None,
            },
        )?;

        return Ok(DisposeCustomerPrivacyResult {
            success: true,
            id: customer_id.to_string(),
            disposition: "deleted",
        });
    }

    let next_version = version + 1;
    let next_sync_version = meta.sync_version + 1;
    let changed = tx.execute(
        "UPDATE customers
         SET name = ?1,
             email = NULL,
             phone = NULL,
             address = NULL,
             city = NULL,
             state = NULL,
             postal_code = NULL,
             country = NULL,
             tax_id = NULL,
             identification_type_id = NULL,
             person_type_id = NULL,
             regime_type_id = NULL,
             client_type_id = NULL,
             commercial_activity_id = NULL,
             notes = NULL,
             credit_limit = 0,
             credit_limit_currency_code = NULL,
             is_active = 0,
             privacy_status = 'anonymized',
             privacy_disposed_at = ?2,
             version = ?3,
             sync_status = 'pending',
             sync_version = ?4,
             updated_at = ?2
         WHERE id = ?5 AND tenant_id = ?6 AND version = ?7 AND privacy_status = 'active'",
        params![
            ANONYMIZED_CUSTOMER_NAME,
            now,
            next_version,
            next_sync_version,
            customer_id,
            tenant_id,
            version,
        ],
    )?;
    if changed != 1 {
        return Err(CustomerPrivacyError::StaleVersion {
            expected_version: version,
        });
    }

    tx.execute(
        "UPDATE delivery_orders
         SET customer_name = ?1, customer_phone = NULL, address = ?1, address_notes = NULL, updated_at = ?2
         WHERE tenant_id = ?3 AND customer_id = ?4",
        params![ANONYMIZED_CUSTOMER_NAME, now, tenant_id, customer_id],
    )?;

    let mut metadata = json!({
        "disposition": "anonymized",
        "linkedRecordCounts": preview.linked_record_counts,
    });
    if !released_exclusive_promotion_ids.is_empty()
        && let Some(obj) = metadata.as_object_mut()
    {
        obj.insert(
            "releasedExclusivePromotionIds".to_string(),
            json!(released_exclusive_promotion_ids),
        );
    }
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "customer.personal_data.anonymize",
            resource_type: "customer",
            resource_id: customer_id,
            before: None,
            after: None,
            metadata: Some(&metadata),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": customer_id,
        "name": ANONYMIZED_CUSTOMER_NAME,
        "email": Value::Null,
        "phone": Value::Null,
        "address": Value::Null,
        "city": Value::Null,
        "state": Value::Null,
        "postalCode": Value::Null,
        "country": Value::Null,
        "taxId": Value::Null,
        "identificationTypeId": Value::Null,
        "personTypeId": Value::Null,
        "regimeTypeId": Value::Null,
        "clientTypeId": Value::Null,
        "commercialActivityId": Value::Null,
        "notes": Value::Null,
        "creditLimit": 0,
        "creditLimitCurrencyCode": Value::Null,
        "isActive": false,
        "privacyStatus": "anonymized",
        "privacyDisposedAt": now,
        "version": next_version,
        "syncStatus": "pending",
        "syncVersion": next_sync_version,
        "updatedAt": now,
    });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "customers",
            entity_id: customer_id,
            operation: "update",
            data: &sync_data,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    Ok(DisposeCustomerPrivacyResult {
        success: true,
        id: customer_id.to_string(),
        disposition: "anonymized",
    })
}

pub fn delete_unlinked_customer_in_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    customer_id: &str,
) -> Result<DeleteCustomerResult, CustomerPrivacyError> {
    let Some((meta, preview)) = build_preview_internal(tx, tenant_id, customer_id)? else {
        return Err(CustomerPrivacyError::NotFound);
    };
    if meta.privacy_status != "active" {
        return Err(CustomerPrivacyError::AlreadyAnonymized);
    }
    if preview.disposition != "delete" {
        return Err(CustomerPrivacyError::HasLinkedRecords);
    }

    let now = now_iso_utc();
    let released_exclusive_promotion_ids = release_customer_exclusive_promotions(
        tx,
        anchor_key,
        tenant_id,
        customer_id,
        actor_id,
        &now,
    )?;

    let customer_audit_ids: Vec<String> = tx
        .prepare(
            "SELECT id FROM audit_logs
             WHERE tenant_id = ?1 AND resource_type = 'customer' AND resource_id = ?2",
        )?
        .query_map(params![tenant_id, customer_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    redact_audit_log_payloads_in_tx(tx, anchor_key, tenant_id, &customer_audit_ids, &now)?;

    tx.execute(
        "DELETE FROM sync_outbox WHERE tenant_id = ?1 AND entity_type = 'customers' AND entity_id = ?2",
        params![tenant_id, customer_id],
    )?;
    tx.execute(
        "DELETE FROM customers WHERE id = ?1 AND tenant_id = ?2",
        params![customer_id, tenant_id],
    )?;

    let mut metadata = json!({
        "disposition": "deleted",
        "linkedRecordCounts": preview.linked_record_counts,
    });
    if !released_exclusive_promotion_ids.is_empty()
        && let Some(obj) = metadata.as_object_mut()
    {
        obj.insert(
            "releasedExclusivePromotionIds".to_string(),
            json!(released_exclusive_promotion_ids),
        );
    }
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "customer.personal_data.delete",
            resource_type: "customer",
            resource_id: customer_id,
            before: None,
            after: None,
            metadata: Some(&metadata),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({ "id": customer_id });
    enqueue_sync_in_tx(
        tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "customers",
            entity_id: customer_id,
            operation: "delete",
            data: &sync_data,
            device_id: None,
            idempotency_key: None,
            operation_id: None,
        },
    )?;

    Ok(DeleteCustomerResult {
        success: true,
        id: customer_id.to_string(),
    })
}
