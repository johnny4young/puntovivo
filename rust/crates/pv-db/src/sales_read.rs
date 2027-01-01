//! Hydrated sale detail reader mirroring `packages/server/src/application/sales/sale-read.ts`
//! (`getSaleRecord`), draft read privacy (`assertCanViewSaleDraft`), and paired-site
//! lookup (`siteOfSale`).

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::DbError;
use crate::companies::read_tenant_settings_json;
use crate::fiscal_numbering::colombian_day;
use crate::fiscal_settings::{
    read_cl_fiscal_settings, read_co_fiscal_settings, read_mx_fiscal_settings,
    resolve_fiscal_issuer_tax_id,
};
use crate::locale::resolve_tenant_locale;
use crate::money::{is_unit_price_override, round_money};
use crate::payments_reconciliation::{SaleTenderRef, accumulate_sale_deposits};

fn round_quantity_12(val: f64) -> f64 {
    let factor = 1e12_f64;
    (val * factor).round() / factor
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleItemTaxComponentDto {
    pub sale_item_id: String,
    pub component_key: String,
    pub vat_rate_id: Option<String>,
    pub tax_kind: String,
    pub tax_rate: f64,
    pub taxable_amount: f64,
    pub tax_amount: f64,
    pub position: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleItemPromotionDto {
    pub id: String,
    pub tenant_id: String,
    pub sale_item_id: String,
    pub promotion_id: String,
    pub promotion_version: i64,
    pub name_snapshot: String,
    pub discount_pct: f64,
    pub discount_amount: f64,
    pub priority: i64,
    pub combinable: bool,
    pub position: i64,
    pub source: String,
    pub source_lot_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleItemLotDto {
    pub id: String,
    pub sale_item_id: String,
    pub lot_id: String,
    pub lot_number: String,
    pub expires_at: Option<String>,
    pub status: String,
    pub quantity: f64,
    pub unit_cost: f64,
    pub returned_quantity: f64,
    pub remaining_quantity: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleItemSerialDto {
    pub id: String,
    pub sale_item_id: String,
    pub product_serial_id: String,
    pub serial_number: String,
    pub current_status: String,
    pub returned: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleItemDto {
    pub id: String,
    pub sale_id: String,
    pub product_id: String,
    pub product_name: Option<String>,
    pub product_sku: Option<String>,
    pub product_name_snapshot: Option<String>,
    pub product_sku_snapshot: Option<String>,
    pub tracks_stock: Option<bool>,
    pub quantity: f64,
    pub unit_price: f64,
    pub catalog_unit_price1: Option<f64>,
    pub catalog_unit_price2: Option<f64>,
    pub catalog_unit_price3: Option<f64>,
    pub restaurant_modifier_amount: f64,
    pub unit_id: Option<String>,
    pub unit_equivalence: f64,
    pub unit_name: Option<String>,
    pub unit_abbreviation: Option<String>,
    pub unit_is_base: Option<bool>,
    pub manual_discount_rate: Option<f64>,
    pub discount: f64,
    pub tax_rate: f64,
    pub tax_kind: String,
    pub tax_amount: f64,
    pub cost_at_sale: f64,
    pub total: f64,
    pub notes: Option<String>,
    pub price_edited: bool,
    pub serial_numbers: Vec<String>,
    pub promotions: Vec<SaleItemPromotionDto>,
    pub tax_components: Vec<SaleItemTaxComponentDto>,
    pub returned_quantity: f64,
    pub remaining_quantity: f64,
    pub returned_amount: f64,
    pub returnable_amount: f64,
    pub lots: Vec<SaleItemLotDto>,
    pub serials: Vec<SaleItemSerialDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleReturnItemTaxDto {
    pub id: String,
    pub tenant_id: String,
    pub sale_return_item_id: String,
    pub component_key: String,
    pub vat_rate_id: Option<String>,
    pub tax_kind: String,
    pub tax_rate: f64,
    pub taxable_amount: f64,
    pub tax_amount: f64,
    pub position: i64,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleReturnItemLotDto {
    pub id: String,
    pub tenant_id: String,
    pub sale_return_item_id: String,
    pub sale_item_lot_id: String,
    pub lot_id: String,
    pub quantity: f64,
    pub unit_cost: f64,
    pub total_cost_cents: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleReturnItemSerialDto {
    pub id: String,
    pub tenant_id: String,
    pub sale_return_item_id: String,
    pub sale_item_serial_id: String,
    pub product_serial_id: String,
    pub serial_number: String,
    pub cost_cents: Option<i64>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleReturnItemDto {
    pub id: String,
    pub tenant_id: String,
    pub sale_return_id: String,
    pub sale_item_id: String,
    pub product_id: String,
    pub product_name_snapshot: Option<String>,
    pub product_sku_snapshot: Option<String>,
    pub quantity: f64,
    pub base_quantity: f64,
    pub unit_price: f64,
    pub unit_equivalence: f64,
    pub unit_standard_code: Option<String>,
    pub discount_rate: f64,
    pub tax_kind: String,
    pub tax_rate: f64,
    pub subtotal: f64,
    pub discount_amount: f64,
    pub tax_amount: f64,
    pub total: f64,
    pub cost_amount: f64,
    pub inventory_cost_cents: Option<i64>,
    pub currency_code: String,
    pub created_at: String,
    pub tax_components: Vec<SaleReturnItemTaxDto>,
    pub lots: Vec<SaleReturnItemLotDto>,
    pub serials: Vec<SaleReturnItemSerialDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleReturnPaymentAllocationDto {
    pub id: String,
    pub tenant_id: String,
    pub sale_return_id: String,
    pub sale_payment_id: Option<String>,
    pub original_method: String,
    pub destination: String,
    pub amount: f64,
    pub loyalty_points: Option<i64>,
    pub external_reference: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleExchangeDto {
    pub id: String,
    pub tenant_id: String,
    pub sale_return_id: String,
    pub replacement_sale_id: String,
    pub created_by: String,
    pub created_at: String,
    pub replacement_sale_number: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleReturnDto {
    pub id: String,
    pub tenant_id: String,
    pub sale_id: String,
    pub destination: String,
    pub subtotal: f64,
    pub tip_amount: f64,
    pub service_charge_amount: f64,
    pub discount_amount: f64,
    pub tax_amount: f64,
    pub refund_amount: f64,
    pub rounding_adjustment: f64,
    pub currency_code: String,
    pub reason: Option<String>,
    pub created_by: String,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub legacy_full_ticket: bool,
    pub items: Vec<SaleReturnItemDto>,
    pub payment_allocations: Vec<SaleReturnPaymentAllocationDto>,
    pub exchange: Option<SaleExchangeDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SalePaymentDto {
    pub id: String,
    pub method: String,
    pub amount: f64,
    pub loyalty_points: Option<i64>,
    pub reference: Option<String>,
    pub created_at: String,
    pub confirmation_status: Option<String>,
    pub confirmation_source: Option<String>,
    pub confirmed_at: Option<String>,
    pub destination_snapshot: Option<Value>,
    pub returned_amount: f64,
    pub remaining_amount: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied_amount: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub surplus_amount: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleFiscalDocumentDto {
    pub id: String,
    pub source: String,
    pub kind: String,
    pub cufe: String,
    pub document_number: String,
    pub ordinary_document_number: Option<String>,
    pub contingency_type: Option<String>,
    pub status: String,
    pub maturity: &'static str,
    pub xml_ref: Option<String>,
    pub resolution: String,
    pub credit_due_date: Option<String>,
    pub emitted_at: String,
    pub country_code: String,
    pub qr_payload: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SaleRecord {
    pub id: String,
    pub tenant_id: String,
    pub sale_number: String,
    pub currency_code: Option<String>,
    pub customer_id: Option<String>,
    pub price_tier: i64,
    pub customer_name: Option<String>,
    pub customer_name_snapshot: Option<String>,
    pub site_name_snapshot: Option<String>,
    pub cashier_name_snapshot: Option<String>,
    pub receipt_identity_snapshot_version: Option<i64>,
    pub company_name_snapshot: Option<String>,
    pub company_tax_id_snapshot: Option<String>,
    pub company_address_snapshot: Option<String>,
    pub company_phone_snapshot: Option<String>,
    pub company_email_snapshot: Option<String>,
    pub customer_tax_id_snapshot: Option<String>,
    pub receipt_presentation_snapshot_version: Option<i64>,
    pub receipt_template_id_snapshot: Option<String>,
    pub receipt_template_kind_snapshot: Option<String>,
    pub receipt_template_name_snapshot: Option<String>,
    pub receipt_template_layout_snapshot: Option<Value>,
    pub receipt_logo_url_snapshot: Option<String>,
    pub receipt_locale_snapshot: Option<String>,
    pub cash_received_snapshot: Option<f64>,
    pub cash_change_snapshot: Option<f64>,
    pub subtotal: f64,
    pub tax_amount: f64,
    pub discount_amount: f64,
    pub tip_amount: f64,
    pub tip_method: Option<String>,
    pub service_charge_amount: f64,
    pub service_charge_rate: Option<f64>,
    pub total: f64,
    pub rounding_adjustment: f64,
    pub payment_method: String,
    pub payment_status: String,
    pub return_state: Option<String>,
    pub status: String,
    pub cash_session_id: Option<String>,
    pub notes: Option<String>,
    pub created_by: String,
    pub suspended_at: Option<String>,
    pub suspended_by: Option<String>,
    pub suspended_label: Option<String>,
    pub table_id: Option<String>,
    pub reprint_count: i64,
    pub last_reprinted_at: Option<String>,
    pub last_reprinted_by: Option<String>,
    pub sync_status: Option<String>,
    pub sync_version: Option<i64>,
    pub created_at: String,
    pub updated_at: String,
    pub cash_session_status: Option<String>,
    pub cash_session_register_name: Option<String>,
    pub cash_contribution_amount: f64,
    pub return_id: Option<String>,
    pub return_reason: Option<String>,
    pub refund_amount: Option<f64>,
    pub returned_at: Option<String>,
    pub returned_amount: f64,
    pub returnable_amount: f64,
    pub returns: Vec<SaleReturnDto>,
    pub items: Vec<SaleItemDto>,
    pub payments: Vec<SalePaymentDto>,
    pub fiscal_documents: Vec<Value>,
}

pub enum GetSaleRecordOutcome {
    Found(Box<SaleRecord>),
    NotFound,
}

/// Marks a command result stored inside the sale transaction, before the full response
/// exists. Fastify reads and writes the same shape (`commandResultRef.ts`).
pub const COMMAND_RESULT_REF_KEY: &str = "__puntovivoCommandResult";

/// Compact deferred replay reference for single-sale lifecycle commands
/// (`sales.getForReprint`, `sales.suspend`, `sales.resume`, etc.).
pub fn create_sale_resource_command_result_ref(sale_id: &str) -> Value {
    json!({
        COMMAND_RESULT_REF_KEY: {
            "schemaVersion": 1,
            "kind": "sale_resource",
            "saleId": sale_id,
        }
    })
}

/// Compact deferred replay reference for `sales.returnSale`.
pub fn create_sale_return_command_result_ref(sale_id: &str) -> Value {
    json!({
        COMMAND_RESULT_REF_KEY: {
            "schemaVersion": 1,
            "kind": "sale_return",
            "saleId": sale_id,
        }
    })
}

/// Mirrors `createSaleSplitCommandResultRef` in `services/idempotency/commandResultRef.ts`.
pub fn create_sale_split_command_result_ref(source_sale_id: &str, created_sale_id: &str) -> Value {
    json!({
        COMMAND_RESULT_REF_KEY: {
            "schemaVersion": 1,
            "kind": "sale_split",
            "sourceSaleId": source_sale_id,
            "createdSaleId": created_sale_id,
        }
    })
}

fn describe_fiscal_provider(provider_id: &str) -> Option<(&'static str, &'static str)> {
    match provider_id {
        "mock-co" => Some(("mock", "CO")),
        "dian-co-direct" => Some(("draft", "CO")),
        "cfdi-mx" => Some(("draft", "MX")),
        "sii-cl" => Some(("draft", "CL")),
        _ => None,
    }
}

fn resolve_fiscal_document_country_code(locale_code: Option<&str>, fallback: &str) -> String {
    if let Some(code) = locale_code {
        for part in code.split('-').skip(1) {
            if part.len() == 2 && part.bytes().all(|b| b.is_ascii_alphabetic()) {
                return part.to_ascii_uppercase();
            }
        }
    }
    fallback.to_ascii_uppercase()
}

fn resolve_fiscal_verification_environment(
    country_code: &str,
    tenant_settings: &Value,
) -> &'static str {
    let is_prod = match country_code.to_ascii_uppercase().as_str() {
        "CO" => read_co_fiscal_settings(tenant_settings).environment == "produccion",
        "MX" => read_mx_fiscal_settings(tenant_settings).environment == "production",
        "CL" => read_cl_fiscal_settings(tenant_settings).environment == "produccion",
        _ => false,
    };
    if is_prod {
        "production"
    } else {
        "habilitation"
    }
}

fn format_fiscal_resolution(
    number: &str,
    prefix: &str,
    from: i64,
    to: i64,
    valid_from: &str,
    valid_until: &str,
) -> String {
    let from_day = colombian_day(valid_from).unwrap_or_else(|| valid_from.to_string());
    let until_day = colombian_day(valid_until).unwrap_or_else(|| valid_until.to_string());
    format!("{number} | {prefix} {from}-{to} | {from_day} - {until_day}")
}

fn percent_encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        let keep = byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            );
        if keep {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

fn encode_url_search_param(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.bytes() {
        if byte == b' ' {
            out.push('+');
        } else if byte.is_ascii_alphanumeric() || matches!(byte, b'*' | b'-' | b'.' | b'_') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push_str(&format!("{byte:02X}"));
        }
    }
    out
}

fn extract_sello_digital(provider_response: Option<&Value>) -> Option<&str> {
    let obj = provider_response?.as_object()?;
    let sello = obj
        .get("sello")
        .or_else(|| obj.get("selloDigital"))?
        .as_str()?;
    (!sello.is_empty()).then_some(sello)
}

fn build_fiscal_qr_payload(
    country_code: &str,
    maturity: &str,
    environment: &str,
    doc: &RawFiscalDocRow,
    issuer_tax_id: &str,
) -> Option<String> {
    if maturity != "certified" {
        return None;
    }
    if !matches!(doc.status.as_str(), "accepted" | "sent") {
        return None;
    }
    if doc.cufe.is_empty() || doc.cufe.starts_with("pending-") {
        return None;
    }
    match country_code.to_ascii_uppercase().as_str() {
        "CO" => {
            let host = if environment == "habilitation" {
                "catalogo-vpfe-hab.dian.gov.co"
            } else {
                "catalogo-vpfe.dian.gov.co"
            };
            Some(format!(
                "https://{host}/document/searchqr?documentkey={}",
                percent_encode_uri_component(&doc.cufe)
            ))
        }
        "MX" => {
            let tt_raw = format!("{:.6}", doc.total_amount);
            let (tt_int, tt_dec) = tt_raw.split_once('.').unwrap_or((&tt_raw, "000000"));
            let tt = format!("{tt_int:0>10}.{tt_dec}");
            let mut qs = format!(
                "id={}&re={}&rr={}&tt={}",
                encode_url_search_param(&doc.cufe),
                encode_url_search_param(issuer_tax_id),
                encode_url_search_param(&doc.buyer_tax_id),
                encode_url_search_param(&tt),
            );
            if let Some(sello) = extract_sello_digital(doc.provider_response.as_ref()) {
                let chars: Vec<char> = sello.chars().collect();
                if chars.len() >= 8 {
                    let tail: String = chars[chars.len() - 8..].iter().collect();
                    qs.push_str("&fe=");
                    qs.push_str(&encode_url_search_param(&tail));
                }
            }
            Some(format!(
                "https://verificacfdi.facturaelectronica.sat.gob.mx/?{qs}"
            ))
        }
        _ => None,
    }
}

struct RawFiscalDocRow {
    id: String,
    source: String,
    kind: String,
    cufe: String,
    document_number: String,
    ordinary_document_number: Option<String>,
    contingency_type: Option<String>,
    contingency_resolution_number: Option<String>,
    status: String,
    xml_ref: Option<String>,
    provider_response: Option<Value>,
    buyer_tax_id: String,
    total_amount: f64,
    emitted_at: String,
    locale_code: Option<String>,
    provider_id: String,
    resolution_number: String,
    resolution_prefix: String,
    resolution_from: i64,
    resolution_to: i64,
    resolution_valid_from: String,
    resolution_valid_until: String,
}

fn load_fiscal_documents_for_sale(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
    return_ids: &[String],
) -> Result<Vec<Value>, DbError> {
    let return_ids_json = serde_json::to_string(return_ids).unwrap_or_else(|_| "[]".into());
    let mut stmt = conn.prepare_cached(
        "SELECT
            fd.id,
            fd.source,
            fd.kind,
            fd.cufe,
            fd.document_number,
            NULLIF((
                SELECT json_extract(fo.payload, '$.adapterInput.resolution.documentNumber')
                FROM fiscal_outbox fo
                WHERE fo.fiscal_document_id = fd.id AND fo.tenant_id = fd.tenant_id
                ORDER BY fo.created_at
                LIMIT 1
            ), fd.document_number) AS ordinary_document_number,
            json_extract(fd.provider_response, '$.contingencyType') AS contingency_type,
            json_extract(fd.provider_response, '$.contingencyResolutionNumber') AS contingency_resolution_number,
            fd.status,
            fd.xml_ref,
            fd.provider_response,
            fd.buyer_tax_id,
            fd.total_amount,
            fd.emitted_at,
            fd.locale_code,
            fd.provider_id,
            r.resolution_number,
            r.prefix,
            r.from_number,
            r.to_number,
            r.valid_from,
            r.valid_until
         FROM fiscal_documents fd
         INNER JOIN fiscal_numbering_resolutions r
           ON r.id = fd.resolution_id AND r.tenant_id = ?1
         WHERE fd.tenant_id = ?1
           AND (
             (fd.source IN ('sale', 'void') AND fd.source_id = ?2)
             OR (fd.source = 'return' AND fd.source_id IN (SELECT value FROM json_each(?3)))
           )
         ORDER BY fd.emitted_at ASC, fd.id ASC",
    )?;

    let raw_docs: Vec<RawFiscalDocRow> = stmt
        .query_map(params![tenant_id, sale_id, return_ids_json], |r| {
            let provider_resp_raw: Option<String> = r.get(10)?;
            Ok(RawFiscalDocRow {
                id: r.get(0)?,
                source: r.get(1)?,
                kind: r.get(2)?,
                cufe: r.get(3)?,
                document_number: r.get(4)?,
                ordinary_document_number: r.get(5)?,
                contingency_type: r.get(6)?,
                contingency_resolution_number: r.get(7)?,
                status: r.get(8)?,
                xml_ref: r.get(9)?,
                provider_response: provider_resp_raw
                    .and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                buyer_tax_id: r.get(11)?,
                total_amount: r.get(12)?,
                emitted_at: r.get(13)?,
                locale_code: r.get(14)?,
                provider_id: r.get(15)?,
                resolution_number: r.get(16)?,
                resolution_prefix: r.get(17)?,
                resolution_from: r.get(18)?,
                resolution_to: r.get(19)?,
                resolution_valid_from: r.get(20)?,
                resolution_valid_until: r.get(21)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if raw_docs.is_empty() {
        return Ok(Vec::new());
    }

    let locale = resolve_tenant_locale(conn, tenant_id)?;
    let tenant_settings = read_tenant_settings_json(conn, tenant_id)?;

    let mut out = Vec::with_capacity(raw_docs.len());
    for doc in raw_docs {
        let provider = describe_fiscal_provider(&doc.provider_id);
        let country_code = provider.map(|(_, cc)| cc.to_string()).unwrap_or_else(|| {
            resolve_fiscal_document_country_code(doc.locale_code.as_deref(), &locale.country_code)
        });
        let maturity = provider.map(|(m, _)| m).unwrap_or("mock");
        let resolution = match (
            doc.ordinary_document_number
                .as_deref()
                .filter(|s| !s.is_empty()),
            doc.contingency_resolution_number
                .as_deref()
                .filter(|s| !s.is_empty()),
        ) {
            (Some(_), Some(contingency_res)) => contingency_res.to_string(),
            _ => format_fiscal_resolution(
                &doc.resolution_number,
                &doc.resolution_prefix,
                doc.resolution_from,
                doc.resolution_to,
                &doc.resolution_valid_from,
                &doc.resolution_valid_until,
            ),
        };
        let env = resolve_fiscal_verification_environment(&country_code, &tenant_settings);
        let issuer_tax_id =
            resolve_fiscal_issuer_tax_id(&country_code, &tenant_settings, tenant_id);
        let qr_payload =
            build_fiscal_qr_payload(&country_code, maturity, env, &doc, &issuer_tax_id);
        let credit_due_date = if doc.source == "sale" && country_code == "CO" {
            let mut due_stmt = conn.prepare_cached(
                "SELECT MAX(
                    json_extract(payload, '$.adapterInput.creditDueDate'),
                    json_extract(payload, '$.adapterInput.issueDate')
                 )
                 FROM fiscal_outbox
                 WHERE fiscal_document_id = ?1 AND tenant_id = ?2
                 ORDER BY (cufe IS ?3) DESC, rowid DESC
                 LIMIT 1",
            )?;
            due_stmt
                .query_row(params![doc.id, tenant_id, doc.cufe], |r| {
                    r.get::<_, Option<String>>(0)
                })
                .optional()?
                .flatten()
        } else {
            None
        };
        let dto = SaleFiscalDocumentDto {
            id: doc.id,
            source: doc.source,
            kind: doc.kind,
            cufe: doc.cufe,
            document_number: doc.document_number,
            ordinary_document_number: doc.ordinary_document_number,
            contingency_type: doc.contingency_type,
            status: doc.status,
            maturity,
            xml_ref: doc.xml_ref,
            resolution,
            credit_due_date,
            emitted_at: doc.emitted_at,
            country_code,
            qr_payload,
        };
        out.push(serde_json::to_value(dto).unwrap_or(Value::Null));
    }
    Ok(out)
}

/// Rebuilds the response of an already committed sale command from its stored reference.
/// `None` means Fastify has to answer the replay.
pub fn resolve_sale_result_ref(
    conn: &Connection,
    tenant_id: &str,
    result_ref: Value,
) -> Result<Option<Value>, DbError> {
    let Some(payload) = result_ref.get(COMMAND_RESULT_REF_KEY) else {
        return Ok(Some(result_ref));
    };
    let kind = payload["kind"].as_str();
    if payload["schemaVersion"].as_i64() != Some(1) {
        return Ok(None);
    }
    if kind == Some("sale_split") {
        let (Some(source_id), Some(created_id)) = (
            payload["sourceSaleId"].as_str(),
            payload["createdSaleId"].as_str(),
        ) else {
            return Ok(None);
        };
        let (GetSaleRecordOutcome::Found(source), GetSaleRecordOutcome::Found(created)) = (
            get_sale_record(conn, tenant_id, source_id)?,
            get_sale_record(conn, tenant_id, created_id)?,
        ) else {
            return Ok(None);
        };
        return Ok(Some(json!({ "source": source, "created": created })));
    }
    let (Some("sale_completion" | "sale_resource" | "sale_return"), Some(sale_id)) =
        (kind, payload["saleId"].as_str())
    else {
        return Ok(None);
    };
    let GetSaleRecordOutcome::Found(record) = get_sale_record(conn, tenant_id, sale_id)? else {
        return Ok(None);
    };
    let mut sale = json!(record);
    if kind == Some("sale_completion") {
        sale["change"] = payload["change"].clone();
        sale["loyaltyPointsEarned"] = payload["loyaltyPointsEarned"].clone();
    }
    Ok(Some(sale))
}

/// Resolves the site that owns a sale (`cash_sessions.site_id` else open
/// `restaurant_services.site_id`), matching `siteOfSale` in `pairedRecordSite.ts`.
pub fn site_of_sale(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
) -> Result<Option<String>, DbError> {
    let row: Option<(Option<String>, Option<String>)> = conn
        .query_row(
            "SELECT cs.site_id, rs.site_id
             FROM sales s
             LEFT JOIN cash_sessions cs
               ON cs.id = s.cash_session_id AND cs.tenant_id = ?1
             LEFT JOIN restaurant_checks rc
               ON rc.sale_id = s.id AND rc.tenant_id = ?1
             LEFT JOIN restaurant_services rs
               ON rs.id = rc.service_id AND rs.tenant_id = ?1
             WHERE s.id = ?2 AND s.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, sale_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    Ok(row.and_then(|(drawer, service)| drawer.or(service)))
}

#[derive(Debug)]
pub enum DraftAccessError {
    ViewerForbidden,
    CashierNotOwner,
}

/// Mirrors `assertCanViewSaleDraft` in `application/sales/draft-ownership.ts`.
pub fn check_can_view_sale_draft(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    user_id: &str,
    role: &str,
    sale: &SaleRecord,
) -> Result<(), DraftAccessError> {
    if sale.status != "draft" {
        return Ok(());
    }
    if matches!(role, "admin" | "manager") {
        return Ok(());
    }
    if role != "cashier" {
        return Err(DraftAccessError::ViewerForbidden);
    }
    // ownsParkedDraft
    if sale.suspended_at.is_some()
        && (sale.suspended_by.as_deref() == Some(user_id)
            || (sale.suspended_by.is_none() && sale.created_by == user_id))
    {
        return Ok(());
    }

    let resumed_by: Option<String> = conn
        .query_row(
            "SELECT resumed_by FROM sales WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![sale.id, tenant_id],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
        .flatten();

    if sale.suspended_at.is_none() && resumed_by.as_deref() == Some(user_id) {
        return Ok(());
    }

    if sale.suspended_at.is_some()
        && let (Some(table_id), Some(active_site)) = (sale.table_id.as_deref(), site_id)
    {
        let open_check: Option<String> = conn
            .query_row(
                "SELECT rc.id
                 FROM restaurant_checks rc
                 INNER JOIN restaurant_services rs
                   ON rs.id = rc.service_id AND rs.tenant_id = ?1
                 WHERE rc.tenant_id = ?1
                   AND rc.sale_id = ?2
                   AND rc.status = 'open'
                   AND rs.status = 'open'
                   AND rs.site_id = ?3
                   AND rs.table_id = ?4
                 LIMIT 1",
                params![tenant_id, sale.id, active_site, table_id],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten();
        if open_check.is_some() {
            return Ok(());
        }
    }

    Err(DraftAccessError::CashierNotOwner)
}

fn fallback_cash_contribution(
    payment_method: &str,
    payment_status: &str,
    return_state: Option<&str>,
    total: f64,
) -> f64 {
    if payment_method != "cash" {
        return 0.0;
    }
    if payment_status == "pending" || return_state.is_some() || payment_status == "partial" {
        return 0.0;
    }
    total
}

pub fn get_sale_record(
    conn: &Connection,
    tenant_id: &str,
    sale_id: &str,
) -> Result<GetSaleRecordOutcome, DbError> {
    // Check if the sale exists first.
    let header_opt = conn
        .query_row(
            "SELECT
                s.id, s.tenant_id, s.sale_number, s.currency_code, s.customer_id,
                s.price_tier, c.name, s.customer_name_snapshot, s.site_name_snapshot,
                s.cashier_name_snapshot, s.receipt_identity_snapshot_version,
                s.company_name_snapshot, s.company_tax_id_snapshot,
                s.company_address_snapshot, s.company_phone_snapshot,
                s.company_email_snapshot, s.customer_tax_id_snapshot,
                s.receipt_presentation_snapshot_version, s.receipt_template_id_snapshot,
                s.receipt_template_kind_snapshot, s.receipt_template_name_snapshot,
                s.receipt_template_layout_snapshot, s.receipt_logo_url_snapshot,
                s.receipt_locale_snapshot, s.cash_received_snapshot,
                s.cash_change_snapshot, s.subtotal, s.tax_amount, s.discount_amount,
                s.tip_amount, s.tip_method, s.service_charge_amount,
                s.service_charge_rate, s.total, s.rounding_adjustment,
                s.payment_method, s.payment_status, s.return_state, s.status,
                s.cash_session_id, s.notes, s.created_by, s.suspended_at,
                s.suspended_by, s.suspended_label, s.table_id, s.reprint_count,
                s.last_reprinted_at, s.last_reprinted_by, s.sync_status,
                s.sync_version, s.created_at, s.updated_at
             FROM sales s
             LEFT JOIN customers c
               ON s.customer_id = c.id AND c.tenant_id = ?1
             WHERE s.id = ?2 AND s.tenant_id = ?1
             LIMIT 1",
            params![tenant_id, sale_id],
            |r| {
                let raw_tier: Option<i64> = r.get(5)?;
                let price_tier = match raw_tier {
                    Some(1) | Some(2) | Some(3) => raw_tier.unwrap(),
                    _ => 1,
                };
                let layout_raw: Option<String> = r.get(21)?;
                Ok(SaleRecord {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    sale_number: r.get(2)?,
                    currency_code: r.get(3)?,
                    customer_id: r.get(4)?,
                    price_tier,
                    customer_name: r.get(6)?,
                    customer_name_snapshot: r.get(7)?,
                    site_name_snapshot: r.get(8)?,
                    cashier_name_snapshot: r.get(9)?,
                    receipt_identity_snapshot_version: r.get(10)?,
                    company_name_snapshot: r.get(11)?,
                    company_tax_id_snapshot: r.get(12)?,
                    company_address_snapshot: r.get(13)?,
                    company_phone_snapshot: r.get(14)?,
                    company_email_snapshot: r.get(15)?,
                    customer_tax_id_snapshot: r.get(16)?,
                    receipt_presentation_snapshot_version: r.get(17)?,
                    receipt_template_id_snapshot: r.get(18)?,
                    receipt_template_kind_snapshot: r.get(19)?,
                    receipt_template_name_snapshot: r.get(20)?,
                    receipt_template_layout_snapshot: layout_raw
                        .and_then(|s| serde_json::from_str(&s).ok()),
                    receipt_logo_url_snapshot: r.get(22)?,
                    receipt_locale_snapshot: r.get(23)?,
                    cash_received_snapshot: r.get(24)?,
                    cash_change_snapshot: r.get(25)?,
                    subtotal: r.get(26)?,
                    tax_amount: r.get(27)?,
                    discount_amount: r.get(28)?,
                    tip_amount: r.get(29)?,
                    tip_method: r.get(30)?,
                    service_charge_amount: r.get(31)?,
                    service_charge_rate: r.get(32)?,
                    total: r.get(33)?,
                    rounding_adjustment: r.get(34)?,
                    payment_method: r.get(35)?,
                    payment_status: r.get(36)?,
                    return_state: r.get(37)?,
                    status: r.get(38)?,
                    cash_session_id: r.get(39)?,
                    notes: r.get(40)?,
                    created_by: r.get(41)?,
                    suspended_at: r.get(42)?,
                    suspended_by: r.get(43)?,
                    suspended_label: r.get(44)?,
                    table_id: r.get(45)?,
                    reprint_count: r.get(46)?,
                    last_reprinted_at: r.get(47)?,
                    last_reprinted_by: r.get(48)?,
                    sync_status: r.get(49)?,
                    sync_version: r.get(50)?,
                    created_at: r.get(51)?,
                    updated_at: r.get(52)?,
                    cash_session_status: None,
                    cash_session_register_name: None,
                    cash_contribution_amount: 0.0,
                    return_id: None,
                    return_reason: None,
                    refund_amount: None,
                    returned_at: None,
                    returned_amount: 0.0,
                    returnable_amount: 0.0,
                    returns: Vec::new(),
                    items: Vec::new(),
                    payments: Vec::new(),
                    fiscal_documents: Vec::new(),
                })
            },
        )
        .optional()?;

    let Some(mut sale) = header_opt else {
        return Ok(GetSaleRecordOutcome::NotFound);
    };

    // Load sale items in rowid order.
    let mut item_stmt = conn.prepare_cached(
        "SELECT
            si.id, si.sale_id, si.product_id, p.name, p.sku,
            si.product_name_snapshot, si.product_sku_snapshot,
            si.tracks_stock_snapshot, si.quantity, si.unit_price,
            si.catalog_unit_price1, si.catalog_unit_price2, si.catalog_unit_price3,
            si.restaurant_modifier_amount, si.unit_id, si.unit_equivalence,
            u.name, u.abbreviation, uxp.is_base,
            si.manual_discount_rate, si.discount, si.tax_rate, si.tax_kind,
            si.tax_amount, si.cost_at_sale, si.total, si.notes
         FROM sale_items si
         INNER JOIN sales s ON si.sale_id = s.id AND s.tenant_id = ?1
         LEFT JOIN products p ON si.product_id = p.id AND p.tenant_id = ?1
         LEFT JOIN units u ON si.unit_id = u.id AND u.tenant_id = ?1
         LEFT JOIN unit_x_product uxp
           ON uxp.product_id = si.product_id AND uxp.unit_id = si.unit_id
         WHERE si.sale_id = ?2 AND s.id = ?2
         ORDER BY si.rowid",
    )?;
    let mut items: Vec<SaleItemDto> = item_stmt
        .query_map(params![tenant_id, sale_id], |r| {
            let tracks_raw: Option<i64> = r.get(7)?;
            let is_base_raw: Option<i64> = r.get(18)?;
            let quantity: f64 = r.get(8)?;
            let unit_price: f64 = r.get(9)?;
            let cat1: Option<f64> = r.get(10)?;
            let cat2: Option<f64> = r.get(11)?;
            let cat3: Option<f64> = r.get(12)?;
            let modifier_amount: f64 = r.get::<_, Option<f64>>(13)?.unwrap_or(0.0);
            let total: f64 = r.get(25)?;

            let has_complete_snapshot = cat1.is_some() && cat2.is_some() && cat3.is_some();
            let mod_rounded = round_money(modifier_amount);
            let ref_price = match sale.price_tier {
                1 => cat1.map(|p| round_money(p + mod_rounded)),
                2 => cat2.map(|p| round_money(p + mod_rounded)),
                _ => cat3.map(|p| round_money(p + mod_rounded)),
            };
            let retail_price = cat1.map_or(unit_price, |p| round_money(p + mod_rounded));
            let price_edited = !has_complete_snapshot
                || is_unit_price_override(
                    unit_price,
                    ref_price.unwrap_or(unit_price),
                    retail_price,
                );

            Ok(SaleItemDto {
                id: r.get(0)?,
                sale_id: r.get(1)?,
                product_id: r.get(2)?,
                product_name: r.get(3)?,
                product_sku: r.get(4)?,
                product_name_snapshot: r.get(5)?,
                product_sku_snapshot: r.get(6)?,
                tracks_stock: tracks_raw.map(|v| v != 0),
                quantity,
                unit_price,
                catalog_unit_price1: cat1,
                catalog_unit_price2: cat2,
                catalog_unit_price3: cat3,
                restaurant_modifier_amount: modifier_amount,
                unit_id: r.get(14)?,
                unit_equivalence: r.get(15)?,
                unit_name: r.get(16)?,
                unit_abbreviation: r.get(17)?,
                unit_is_base: is_base_raw.map(|v| v != 0),
                manual_discount_rate: r.get(19)?,
                discount: r.get(20)?,
                tax_rate: r.get(21)?,
                tax_kind: r.get(22)?,
                tax_amount: r.get(23)?,
                cost_at_sale: r.get(24)?,
                total,
                notes: r.get(26)?,
                price_edited,
                serial_numbers: Vec::new(),
                promotions: Vec::new(),
                tax_components: Vec::new(),
                returned_quantity: 0.0,
                remaining_quantity: quantity,
                returned_amount: 0.0,
                returnable_amount: total,
                lots: Vec::new(),
                serials: Vec::new(),
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let item_ids: Vec<String> = items.iter().map(|i| i.id.clone()).collect();
    let item_ids_json = serde_json::to_string(&item_ids).unwrap_or_else(|_| "[]".into());

    // Item tax components
    let mut comp_by_item: HashMap<String, Vec<SaleItemTaxComponentDto>> = HashMap::new();
    if !item_ids.is_empty() {
        let mut stmt = conn.prepare(
            "SELECT sale_item_id, component_key, vat_rate_id, tax_kind, tax_rate,
                    taxable_amount, tax_amount, position
             FROM sale_item_tax_components
             WHERE tenant_id = ?1
               AND sale_item_id IN (SELECT value FROM json_each(?2))
             ORDER BY sale_item_id ASC, position ASC",
        )?;
        let rows = stmt.query_map(params![tenant_id, item_ids_json], |r| {
            Ok(SaleItemTaxComponentDto {
                sale_item_id: r.get(0)?,
                component_key: r.get(1)?,
                vat_rate_id: r.get(2)?,
                tax_kind: r.get(3)?,
                tax_rate: r.get(4)?,
                taxable_amount: r.get(5)?,
                tax_amount: r.get(6)?,
                position: r.get(7)?,
            })
        })?;
        for row in rows {
            let c = row?;
            comp_by_item
                .entry(c.sale_item_id.clone())
                .or_default()
                .push(c);
        }
    }

    // Item promotions
    let mut promos_by_item: HashMap<String, Vec<SaleItemPromotionDto>> = HashMap::new();
    if !item_ids.is_empty() {
        let mut stmt = conn.prepare(
            "SELECT id, tenant_id, sale_item_id, promotion_id, promotion_version,
                    name_snapshot, discount_pct, discount_amount, priority,
                    combinable, position, source, source_lot_id, created_at
             FROM sale_item_promotions
             WHERE tenant_id = ?1
               AND sale_item_id IN (SELECT value FROM json_each(?2))
             ORDER BY sale_item_id ASC, position ASC",
        )?;
        let rows = stmt.query_map(params![tenant_id, item_ids_json], |r| {
            Ok(SaleItemPromotionDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                sale_item_id: r.get(2)?,
                promotion_id: r.get(3)?,
                promotion_version: r.get(4)?,
                name_snapshot: r.get(5)?,
                discount_pct: r.get(6)?,
                discount_amount: r.get(7)?,
                priority: r.get(8)?,
                combinable: r.get::<_, i64>(9)? != 0,
                position: r.get(10)?,
                source: r.get(11)?,
                source_lot_id: r.get(12)?,
                created_at: r.get(13)?,
            })
        })?;
        for row in rows {
            let p = row?;
            promos_by_item
                .entry(p.sale_item_id.clone())
                .or_default()
                .push(p);
        }
    }

    // Returns
    let mut ret_stmt = conn.prepare(
        "SELECT id, tenant_id, sale_id, destination, subtotal, tip_amount,
                service_charge_amount, discount_amount, tax_amount, refund_amount,
                rounding_adjustment, currency_code, reason, created_by,
                sync_status, sync_version, created_at, updated_at
         FROM sale_returns
         WHERE tenant_id = ?1 AND sale_id = ?2
         ORDER BY created_at ASC, id ASC",
    )?;
    let mut return_headers: Vec<SaleReturnDto> = ret_stmt
        .query_map(params![tenant_id, sale_id], |r| {
            Ok(SaleReturnDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                sale_id: r.get(2)?,
                destination: r.get(3)?,
                subtotal: r.get(4)?,
                tip_amount: r.get(5)?,
                service_charge_amount: r.get(6)?,
                discount_amount: r.get(7)?,
                tax_amount: r.get(8)?,
                refund_amount: r.get(9)?,
                rounding_adjustment: r.get(10)?,
                currency_code: r.get(11)?,
                reason: r.get(12)?,
                created_by: r.get(13)?,
                sync_status: r.get(14)?,
                sync_version: r.get(15)?,
                created_at: r.get(16)?,
                updated_at: r.get(17)?,
                legacy_full_ticket: true,
                items: Vec::new(),
                payment_allocations: Vec::new(),
                exchange: None,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let return_ids: Vec<String> = return_headers.iter().map(|r| r.id.clone()).collect();
    let return_ids_json = serde_json::to_string(&return_ids).unwrap_or_else(|_| "[]".into());

    let mut returned_by_sale_item: HashMap<String, (f64, f64)> = HashMap::new();
    let mut returned_by_orig_lot: HashMap<String, f64> = HashMap::new();
    let mut returned_orig_serials: HashSet<String> = HashSet::new();
    let mut returned_by_payment: HashMap<String, f64> = HashMap::new();

    if !return_ids.is_empty() {
        let mut rli_stmt = conn.prepare(
            "SELECT id, tenant_id, sale_return_id, sale_item_id, product_id,
                    product_name_snapshot, product_sku_snapshot, quantity, base_quantity,
                    unit_price, unit_equivalence, unit_standard_code, discount_rate,
                    tax_kind, tax_rate, subtotal, discount_amount, tax_amount, total,
                    cost_amount, inventory_cost_cents, currency_code, created_at
             FROM sale_return_items
             WHERE tenant_id = ?1
               AND sale_return_id IN (SELECT value FROM json_each(?2))
             ORDER BY created_at ASC, id ASC",
        )?;
        let mut rli_rows: Vec<SaleReturnItemDto> = rli_stmt
            .query_map(params![tenant_id, return_ids_json], |r| {
                Ok(SaleReturnItemDto {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    sale_return_id: r.get(2)?,
                    sale_item_id: r.get(3)?,
                    product_id: r.get(4)?,
                    product_name_snapshot: r.get(5)?,
                    product_sku_snapshot: r.get(6)?,
                    quantity: r.get(7)?,
                    base_quantity: r.get(8)?,
                    unit_price: r.get(9)?,
                    unit_equivalence: r.get(10)?,
                    unit_standard_code: r.get(11)?,
                    discount_rate: r.get(12)?,
                    tax_kind: r.get(13)?,
                    tax_rate: r.get(14)?,
                    subtotal: r.get(15)?,
                    discount_amount: r.get(16)?,
                    tax_amount: r.get(17)?,
                    total: r.get(18)?,
                    cost_amount: r.get(19)?,
                    inventory_cost_cents: r.get(20)?,
                    currency_code: r.get(21)?,
                    created_at: r.get(22)?,
                    tax_components: Vec::new(),
                    lots: Vec::new(),
                    serials: Vec::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let rli_ids: Vec<String> = rli_rows.iter().map(|r| r.id.clone()).collect();
        let rli_ids_json = serde_json::to_string(&rli_ids).unwrap_or_else(|_| "[]".into());

        if !rli_ids.is_empty() {
            let mut rtax_map: HashMap<String, Vec<SaleReturnItemTaxDto>> = HashMap::new();
            let mut stmt = conn.prepare(
                "SELECT id, tenant_id, sale_return_item_id, component_key, vat_rate_id,
                        tax_kind, tax_rate, taxable_amount, tax_amount, position, created_at
                 FROM sale_return_item_tax_components
                 WHERE tenant_id = ?1
                   AND sale_return_item_id IN (SELECT value FROM json_each(?2))
                 ORDER BY sale_return_item_id ASC, position ASC",
            )?;
            for row in stmt.query_map(params![tenant_id, rli_ids_json], |r| {
                Ok(SaleReturnItemTaxDto {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    sale_return_item_id: r.get(2)?,
                    component_key: r.get(3)?,
                    vat_rate_id: r.get(4)?,
                    tax_kind: r.get(5)?,
                    tax_rate: r.get(6)?,
                    taxable_amount: r.get(7)?,
                    tax_amount: r.get(8)?,
                    position: r.get(9)?,
                    created_at: r.get(10)?,
                })
            })? {
                let t = row?;
                rtax_map
                    .entry(t.sale_return_item_id.clone())
                    .or_default()
                    .push(t);
            }

            let mut rlot_map: HashMap<String, Vec<SaleReturnItemLotDto>> = HashMap::new();
            let mut stmt = conn.prepare(
                "SELECT id, tenant_id, sale_return_item_id, sale_item_lot_id, lot_id,
                        quantity, unit_cost, total_cost_cents, created_at
                 FROM sale_return_item_lots
                 WHERE tenant_id = ?1
                   AND sale_return_item_id IN (SELECT value FROM json_each(?2))
                 ORDER BY sale_return_item_id ASC, id ASC",
            )?;
            for row in stmt.query_map(params![tenant_id, rli_ids_json], |r| {
                Ok(SaleReturnItemLotDto {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    sale_return_item_id: r.get(2)?,
                    sale_item_lot_id: r.get(3)?,
                    lot_id: r.get(4)?,
                    quantity: r.get(5)?,
                    unit_cost: r.get(6)?,
                    total_cost_cents: r.get(7)?,
                    created_at: r.get(8)?,
                })
            })? {
                let l = row?;
                *returned_by_orig_lot
                    .entry(l.sale_item_lot_id.clone())
                    .or_insert(0.0) += l.quantity;
                rlot_map
                    .entry(l.sale_return_item_id.clone())
                    .or_default()
                    .push(l);
            }

            let mut rser_map: HashMap<String, Vec<SaleReturnItemSerialDto>> = HashMap::new();
            let mut stmt = conn.prepare(
                "SELECT id, tenant_id, sale_return_item_id, sale_item_serial_id,
                        product_serial_id, serial_number, cost_cents, created_at
                 FROM sale_return_item_serials
                 WHERE tenant_id = ?1
                   AND sale_return_item_id IN (SELECT value FROM json_each(?2))
                 ORDER BY sale_return_item_id ASC, id ASC",
            )?;
            for row in stmt.query_map(params![tenant_id, rli_ids_json], |r| {
                Ok(SaleReturnItemSerialDto {
                    id: r.get(0)?,
                    tenant_id: r.get(1)?,
                    sale_return_item_id: r.get(2)?,
                    sale_item_serial_id: r.get(3)?,
                    product_serial_id: r.get(4)?,
                    serial_number: r.get(5)?,
                    cost_cents: r.get(6)?,
                    created_at: r.get(7)?,
                })
            })? {
                let s = row?;
                returned_orig_serials.insert(s.sale_item_serial_id.clone());
                rser_map
                    .entry(s.sale_return_item_id.clone())
                    .or_default()
                    .push(s);
            }

            for line in &mut rli_rows {
                let entry = returned_by_sale_item
                    .entry(line.sale_item_id.clone())
                    .or_insert((0.0, 0.0));
                entry.0 = round_quantity_12(entry.0 + line.quantity);
                entry.1 = round_money(entry.1 + line.total);
                line.tax_components = rtax_map.remove(&line.id).unwrap_or_default();
                line.lots = rlot_map.remove(&line.id).unwrap_or_default();
                line.serials = rser_map.remove(&line.id).unwrap_or_default();
            }
        }

        let mut lines_by_ret: HashMap<String, Vec<SaleReturnItemDto>> = HashMap::new();
        for line in rli_rows {
            lines_by_ret
                .entry(line.sale_return_id.clone())
                .or_default()
                .push(line);
        }

        let mut allocs_by_ret: HashMap<String, Vec<SaleReturnPaymentAllocationDto>> =
            HashMap::new();
        let mut alloc_stmt = conn.prepare(
            "SELECT id, tenant_id, sale_return_id, sale_payment_id, original_method,
                    destination, amount, loyalty_points, external_reference, created_at
             FROM sale_return_payment_allocations
             WHERE tenant_id = ?1
               AND sale_return_id IN (SELECT value FROM json_each(?2))
             ORDER BY sale_return_id ASC, id ASC",
        )?;
        for row in alloc_stmt.query_map(params![tenant_id, return_ids_json], |r| {
            Ok(SaleReturnPaymentAllocationDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                sale_return_id: r.get(2)?,
                sale_payment_id: r.get(3)?,
                original_method: r.get(4)?,
                destination: r.get(5)?,
                amount: r.get(6)?,
                loyalty_points: r.get(7)?,
                external_reference: r.get(8)?,
                created_at: r.get(9)?,
            })
        })? {
            let a = row?;
            if let Some(ref pid) = a.sale_payment_id {
                let cur = returned_by_payment.get(pid).copied().unwrap_or(0.0);
                returned_by_payment.insert(pid.clone(), round_money(cur + a.amount));
            }
            allocs_by_ret
                .entry(a.sale_return_id.clone())
                .or_default()
                .push(a);
        }

        let mut exch_by_ret: HashMap<String, SaleExchangeDto> = HashMap::new();
        let mut exch_stmt = conn.prepare(
            "SELECT se.id, se.tenant_id, se.sale_return_id, se.replacement_sale_id,
                    se.created_by, se.created_at, rs.sale_number
             FROM sale_exchanges se
             LEFT JOIN sales rs
               ON rs.id = se.replacement_sale_id AND rs.tenant_id = ?1
             WHERE se.tenant_id = ?1
               AND se.sale_return_id IN (SELECT value FROM json_each(?2))
             ORDER BY se.sale_return_id ASC, se.id ASC",
        )?;
        for row in exch_stmt.query_map(params![tenant_id, return_ids_json], |r| {
            Ok(SaleExchangeDto {
                id: r.get(0)?,
                tenant_id: r.get(1)?,
                sale_return_id: r.get(2)?,
                replacement_sale_id: r.get(3)?,
                created_by: r.get(4)?,
                created_at: r.get(5)?,
                replacement_sale_number: r.get(6)?,
            })
        })? {
            let ex = row?;
            exch_by_ret.insert(ex.sale_return_id.clone(), ex);
        }

        for header in &mut return_headers {
            let lines = lines_by_ret.remove(&header.id).unwrap_or_default();
            header.legacy_full_ticket = lines.is_empty();
            header.items = lines;
            header.payment_allocations = allocs_by_ret.remove(&header.id).unwrap_or_default();
            header.exchange = exch_by_ret.remove(&header.id);
        }
    }

    // Original item lots & serials
    let mut lots_by_item: HashMap<String, Vec<SaleItemLotDto>> = HashMap::new();
    let mut serials_by_item: HashMap<String, Vec<SaleItemSerialDto>> = HashMap::new();
    let mut serial_nums_by_item: HashMap<String, Vec<String>> = HashMap::new();

    if !item_ids.is_empty() {
        let mut stmt = conn.prepare(
            "SELECT sil.id, sil.sale_item_id, sil.lot_id, il.lot_number,
                    il.expires_at, il.status, sil.quantity, sil.unit_cost
             FROM sale_item_lots sil
             INNER JOIN inventory_lots il
               ON sil.lot_id = il.id AND il.tenant_id = ?1
             WHERE sil.tenant_id = ?1
               AND sil.sale_item_id IN (SELECT value FROM json_each(?2))
             ORDER BY sil.sale_item_id ASC, sil.id ASC",
        )?;
        for row in stmt.query_map(params![tenant_id, item_ids_json], |r| {
            let id: String = r.get(0)?;
            let quantity: f64 = r.get(6)?;
            let ret_qty = returned_by_orig_lot.get(&id).copied().unwrap_or(0.0);
            Ok(SaleItemLotDto {
                id,
                sale_item_id: r.get(1)?,
                lot_id: r.get(2)?,
                lot_number: r.get(3)?,
                expires_at: r.get(4)?,
                status: r.get(5)?,
                quantity,
                unit_cost: r.get(7)?,
                returned_quantity: ret_qty,
                remaining_quantity: (quantity - ret_qty).max(0.0),
            })
        })? {
            let l = row?;
            lots_by_item
                .entry(l.sale_item_id.clone())
                .or_default()
                .push(l);
        }

        let mut stmt = conn.prepare(
            "SELECT sis.id, sis.sale_item_id, sis.product_serial_id,
                    sis.serial_number, ps.status
             FROM sale_item_serials sis
             INNER JOIN product_serials ps
               ON sis.product_serial_id = ps.id AND ps.tenant_id = ?1
             WHERE sis.tenant_id = ?1
               AND sis.sale_item_id IN (SELECT value FROM json_each(?2))
             ORDER BY sis.sale_item_id ASC, sis.id ASC",
        )?;
        for row in stmt.query_map(params![tenant_id, item_ids_json], |r| {
            let id: String = r.get(0)?;
            let returned = returned_orig_serials.contains(&id);
            Ok(SaleItemSerialDto {
                id,
                sale_item_id: r.get(1)?,
                product_serial_id: r.get(2)?,
                serial_number: r.get(3)?,
                current_status: r.get(4)?,
                returned,
            })
        })? {
            let s = row?;
            serial_nums_by_item
                .entry(s.sale_item_id.clone())
                .or_default()
                .push(s.serial_number.clone());
            serials_by_item
                .entry(s.sale_item_id.clone())
                .or_default()
                .push(s);
        }
    }

    for item in &mut items {
        item.promotions = promos_by_item.remove(&item.id).unwrap_or_default();
        item.tax_components = comp_by_item.remove(&item.id).unwrap_or_else(|| {
            vec![SaleItemTaxComponentDto {
                sale_item_id: item.id.clone(),
                component_key: format!("legacy:{}:{:.6}", item.tax_kind, item.tax_rate),
                vat_rate_id: None,
                tax_kind: item.tax_kind.clone(),
                tax_rate: item.tax_rate,
                taxable_amount: round_money(item.total - item.tax_amount),
                tax_amount: item.tax_amount,
                position: 0,
            }]
        });
        let (ret_qty, ret_total) = returned_by_sale_item
            .get(&item.id)
            .copied()
            .unwrap_or((0.0, 0.0));
        item.returned_quantity = ret_qty;
        item.remaining_quantity = round_quantity_12((item.quantity - ret_qty).max(0.0));
        item.returned_amount = ret_total;
        item.returnable_amount = round_money((item.total - ret_total).max(0.0));
        item.lots = lots_by_item.remove(&item.id).unwrap_or_default();
        item.serials = serials_by_item.remove(&item.id).unwrap_or_default();
        item.serial_numbers = serial_nums_by_item.remove(&item.id).unwrap_or_default();
    }

    // Payments
    let mut pay_stmt = conn.prepare_cached(
        "SELECT id, method, amount, loyalty_points, reference, created_at,
                confirmation_status, confirmation_source, confirmed_at, destination_snapshot
         FROM sale_payments
         WHERE tenant_id = ?1 AND sale_id = ?2
         ORDER BY created_at ASC, id ASC",
    )?;
    let mut payments: Vec<SalePaymentDto> = pay_stmt
        .query_map(params![tenant_id, sale_id], |r| {
            let id: String = r.get(0)?;
            let amount: f64 = r.get(2)?;
            let dest_raw: Option<String> = r.get(9)?;
            let ret_amt = returned_by_payment.get(&id).copied().unwrap_or(0.0);
            Ok(SalePaymentDto {
                id,
                method: r.get(1)?,
                amount,
                loyalty_points: r.get(3)?,
                reference: r.get(4)?,
                created_at: r.get(5)?,
                confirmation_status: r.get(6)?,
                confirmation_source: r.get(7)?,
                confirmed_at: r.get(8)?,
                destination_snapshot: dest_raw.and_then(|s| serde_json::from_str(&s).ok()),
                returned_amount: ret_amt,
                remaining_amount: round_money((amount - ret_amt).max(0.0)),
                applied_amount: None,
                surplus_amount: None,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let lifecycle_tenders: Vec<SaleTenderRef<'_>> = payments
        .iter()
        .filter(|p| p.method == "transfer" && p.confirmation_status.is_some())
        .map(|p| SaleTenderRef {
            id: p.id.as_str(),
            amount: p.amount,
            confirmation_status: p.confirmation_status.as_deref(),
        })
        .collect();
    if !lifecycle_tenders.is_empty() {
        let deposits_by_tender =
            accumulate_sale_deposits(conn, tenant_id, sale_id, &lifecycle_tenders)?;
        for payment in &mut payments {
            if let Some(acc) = deposits_by_tender.get(&payment.id) {
                payment.applied_amount = Some(acc.applied_amount);
                payment.surplus_amount = Some(acc.surplus_amount);
            }
        }
    }

    // Cash session metadata
    if let Some(ref cs_id) = sale.cash_session_id {
        let cs: Option<(String, String)> = conn
            .query_row(
                "SELECT status, register_name FROM cash_sessions
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![cs_id, tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((st, reg)) = cs {
            sale.cash_session_status = Some(st);
            sale.cash_session_register_name = Some(reg);
        }
    }

    // Persisted cash contribution
    let mut cm_stmt = conn.prepare_cached(
        "SELECT amount FROM cash_movements
         WHERE tenant_id = ?1 AND reference_id = ?2 AND type = 'sale'",
    )?;
    let cm_amounts: Vec<f64> = cm_stmt
        .query_map(params![tenant_id, sale_id], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    sale.cash_contribution_amount = if cm_amounts.is_empty() {
        fallback_cash_contribution(
            &sale.payment_method,
            &sale.payment_status,
            sale.return_state.as_deref(),
            sale.total,
        )
    } else {
        cm_amounts
            .into_iter()
            .fold(0.0, |acc, amt| round_money(acc + amt))
    };

    let returned_amount = return_headers
        .iter()
        .fold(0.0, |sum, r| round_money(sum + r.refund_amount));
    if let Some(latest) = return_headers.last() {
        sale.return_id = Some(latest.id.clone());
        sale.return_reason = latest.reason.clone();
        sale.refund_amount = Some(latest.refund_amount);
        sale.returned_at = Some(latest.created_at.clone());
    }
    let return_ids: Vec<String> = return_headers.iter().map(|r| r.id.clone()).collect();
    let fiscal_documents = load_fiscal_documents_for_sale(conn, tenant_id, sale_id, &return_ids)?;
    sale.returned_amount = returned_amount;
    sale.returnable_amount = round_money((sale.total - returned_amount).max(0.0));
    sale.returns = return_headers;
    sale.items = items;
    sale.payments = payments;
    sale.fiscal_documents = fiscal_documents;

    Ok(GetSaleRecordOutcome::Found(Box::new(sale)))
}
