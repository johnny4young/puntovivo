//! Customer personal-data export, privacy disposition preview/disposal and admin delete
//! (`customers.{exportPersonalData,previewPersonalDataDisposition,disposePersonalData,delete}`).

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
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
    RequiresFastifyFallback,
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

fn parse_json_opt(raw: Option<String>) -> Option<Value> {
    raw.and_then(|s| serde_json::from_str::<Value>(&s).ok())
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
                    "isActive": r.get::<_, i64>(18)? != 0,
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
                "productNameSnapshot": r.get::<_, String>(4)?,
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
            let items_raw: Option<String> = r.get(7)?;
            let items_val = items_raw
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .unwrap_or_else(|| json!([]));
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "customerName": r.get::<_, String>(1)?,
                "customerPhone": r.get::<_, Option<String>>(2)?,
                "address": r.get::<_, String>(3)?,
                "addressNotes": r.get::<_, Option<String>>(4)?,
                "status": r.get::<_, String>(5)?,
                "totalAmount": r.get::<_, f64>(6)?,
                "itemsSnapshot": items_val,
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
            let before = parse_json_opt(r.get::<_, Option<String>>(1)?);
            let after = parse_json_opt(r.get::<_, Option<String>>(2)?);
            let metadata = parse_json_opt(r.get::<_, Option<String>>(3)?);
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

fn has_chained_audit_targets(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
    include_allergies: bool,
) -> Result<bool, DbError> {
    let customer_chained: i64 = conn.query_row(
        "SELECT COUNT(*) FROM audit_logs
         WHERE tenant_id = ?1 AND resource_type = 'customer' AND resource_id = ?2 AND chain_hash IS NOT NULL",
        params![tenant_id, customer_id],
        |r| r.get(0),
    )?;
    if customer_chained > 0 {
        return Ok(true);
    }
    if include_allergies {
        let allergy_chained: i64 = conn.query_row(
            "SELECT COUNT(*) FROM audit_logs
             WHERE tenant_id = ?1 AND resource_type = 'pharmacy_customer_allergy'
               AND chain_hash IS NOT NULL
               AND (
                 resource_id IN (SELECT id FROM pharmacy_customer_allergies WHERE tenant_id = ?1 AND customer_id = ?2)
                 OR json_extract(after, '$.customerId') = ?2
                 OR json_extract(before, '$.customerId') = ?2
               )",
            params![tenant_id, customer_id],
            |r| r.get(0),
        )?;
        if allergy_chained > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_exclusive_or_reassigned_promotions(
    conn: &Connection,
    tenant_id: &str,
    customer_id: &str,
) -> Result<bool, DbError> {
    let excl: i64 = conn.query_row(
        "SELECT COUNT(*) FROM promotions WHERE tenant_id = ?1 AND customer_id = ?2",
        params![tenant_id, customer_id],
        |r| r.get(0),
    )?;
    if excl > 0 {
        return Ok(true);
    }
    let audit_promo: i64 = conn.query_row(
        "SELECT COUNT(*) FROM audit_logs
         WHERE tenant_id = ?1 AND resource_type = 'promotion'
           AND (json_extract(before, '$.customerId') = ?2 OR json_extract(after, '$.customerId') = ?2)",
        params![tenant_id, customer_id],
        |r| r.get(0),
    )?;
    if audit_promo > 0 {
        return Ok(true);
    }
    let outbox_promo: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sync_outbox
         WHERE tenant_id = ?1 AND entity_type = 'promotions'
           AND json_extract(payload, '$.customerId') = ?2",
        params![tenant_id, customer_id],
        |r| r.get(0),
    )?;
    if outbox_promo > 0 {
        return Ok(true);
    }
    let conflict_promo: i64 = conn.query_row(
        "SELECT COUNT(*) FROM sync_conflicts
         WHERE tenant_id = ?1 AND entity_type = 'promotions'
           AND (json_extract(local_data, '$.customerId') = ?2 OR json_extract(remote_data, '$.customerId') = ?2)",
        params![tenant_id, customer_id],
        |r| r.get(0),
    )?;
    Ok(conflict_promo > 0)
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

    // If chained audit rows or customer-exclusive/reassigned promotions require
    // cryptographic chain rewrite + anchor settlement, delegate to Fastify.
    if has_chained_audit_targets(tx, tenant_id, customer_id, true)?
        || has_exclusive_or_reassigned_promotions(tx, tenant_id, customer_id)?
    {
        return Err(CustomerPrivacyError::RequiresFastifyFallback);
    }

    let now = now_iso_utc();
    // Scrub any unchained customer/allergy audit rows before deleting the allergies
    // so resource_id matching still sees every allergy row belonging to the customer.
    tx.execute(
        "UPDATE audit_logs
         SET before = NULL, after = NULL, metadata = NULL, redacted_at = ?1
         WHERE tenant_id = ?2 AND chain_hash IS NULL
           AND (
             (resource_type = 'customer' AND resource_id = ?3)
             OR (resource_type = 'pharmacy_customer_allergy'
                 AND (
                   resource_id IN (SELECT id FROM pharmacy_customer_allergies WHERE tenant_id = ?2 AND customer_id = ?3)
                   OR json_extract(after, '$.customerId') = ?3
                   OR json_extract(before, '$.customerId') = ?3
                 ))
           )",
        params![now, tenant_id, customer_id],
    )?;

    tx.execute(
        "DELETE FROM pharmacy_customer_allergies WHERE tenant_id = ?1 AND customer_id = ?2",
        params![tenant_id, customer_id],
    )?;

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

        let metadata = json!({
            "disposition": "deleted",
            "linkedRecordCounts": preview.linked_record_counts,
        });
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

    let metadata = json!({
        "disposition": "anonymized",
        "linkedRecordCounts": preview.linked_record_counts,
    });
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

    if has_chained_audit_targets(tx, tenant_id, customer_id, false)?
        || has_exclusive_or_reassigned_promotions(tx, tenant_id, customer_id)?
    {
        return Err(CustomerPrivacyError::RequiresFastifyFallback);
    }

    let now = now_iso_utc();
    tx.execute(
        "UPDATE audit_logs
         SET before = NULL, after = NULL, metadata = NULL, redacted_at = ?1
         WHERE tenant_id = ?2 AND chain_hash IS NULL AND resource_type = 'customer' AND resource_id = ?3",
        params![now, tenant_id, customer_id],
    )?;
    tx.execute(
        "DELETE FROM sync_outbox WHERE tenant_id = ?1 AND entity_type = 'customers' AND entity_id = ?2",
        params![tenant_id, customer_id],
    )?;
    tx.execute(
        "DELETE FROM customers WHERE id = ?1 AND tenant_id = ?2",
        params![customer_id, tenant_id],
    )?;

    let metadata = json!({
        "disposition": "deleted",
        "linkedRecordCounts": preview.linked_record_counts,
    });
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
