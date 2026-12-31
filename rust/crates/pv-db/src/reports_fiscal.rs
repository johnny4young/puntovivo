//! Fiscal document inspection & recovery repository:
//! - `reports.fiscal.getXml`
//! - `reports.fiscal.getByCufe`
//! - `reports.fiscal.retryDocument`
//! - `reports.fiscal.retryIntent`

use std::collections::HashMap;

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params, params_from_iter};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::money::round_money;
use crate::reports::{FiscalDocumentListItem, maturity_for_provider, parse_contingency_summary};
use crate::{DbError, nanoid_21, now_iso_utc};

pub const FISCAL_XML_MIME_UTF8: &str = "application/xml;charset=utf-8";
pub const FISCAL_XML_MIME_ISO_8859_1: &str = "application/xml;charset=iso-8859-1";

#[derive(Debug)]
pub enum FiscalReportError {
    NotFound {
        message: &'static str,
    },
    Conflict {
        error_code: &'static str,
        message: &'static str,
    },
    PairedSiteMismatch,
    Db(DbError),
}

impl From<DbError> for FiscalReportError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for FiscalReportError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

fn check_paired_site(
    paired_site_id: Option<&str>,
    record_site_id: Option<&str>,
) -> Result<(), FiscalReportError> {
    if let Some(paired) = paired_site_id
        && record_site_id != Some(paired)
    {
        return Err(FiscalReportError::PairedSiteMismatch);
    }
    Ok(())
}

fn extract_country_code(locale_code: Option<&str>) -> String {
    let Some(raw) = locale_code else {
        return "xx".to_string();
    };
    let bytes = raw.as_bytes();
    for i in 0..bytes.len() {
        if bytes[i] == b'-' && i + 3 <= bytes.len() {
            let a = bytes[i + 1];
            let b = bytes[i + 2];
            let after_ok = i + 3 == bytes.len() || bytes[i + 3] == b'-';
            if a.is_ascii_alphabetic() && b.is_ascii_alphabetic() && after_ok {
                return format!(
                    "{}{}",
                    (a as char).to_ascii_lowercase(),
                    (b as char).to_ascii_lowercase()
                );
            }
        }
    }
    "xx".to_string()
}

pub fn build_fiscal_xml_filename(
    country_code: &str,
    document_number: Option<&str>,
    document_id: &str,
) -> String {
    let country = {
        let t = country_code.trim().to_lowercase();
        if t.is_empty() { "xx".to_string() } else { t }
    };
    let identifier = document_number
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| document_id.trim());

    let mut sanitized = String::with_capacity(identifier.len());
    let mut prev_dash = false;
    for ch in identifier.chars() {
        let is_bad = (ch as u32) <= 0x1F
            || matches!(ch, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            || ch.is_whitespace();
        if is_bad {
            if !prev_dash && !sanitized.is_empty() {
                sanitized.push('-');
                prev_dash = true;
            }
        } else {
            if ch == '-' {
                if !prev_dash && !sanitized.is_empty() {
                    sanitized.push('-');
                    prev_dash = true;
                }
            } else {
                sanitized.push(ch);
                prev_dash = false;
            }
        }
    }
    let clean = sanitized.trim_matches('-');
    let id_part = if clean.is_empty() { document_id } else { clean };
    format!("cfdi-{country}-{id_part}.xml")
}

// ============================================================================
// reports.fiscal.getXml
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalXmlEnvelope {
    pub data: String,
    pub filename: String,
    pub mime_type: &'static str,
}

pub fn get_fiscal_xml(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    paired_site_id: Option<&str>,
    document_id: &str,
    audit_key: Option<&AuditAnchorKey>,
) -> Result<FiscalXmlEnvelope, FiscalReportError> {
    struct XmlRow {
        id: String,
        document_number: String,
        cufe: String,
        xml_ref: Option<String>,
        locale_code: Option<String>,
        site_id: Option<String>,
    }

    let row: Option<XmlRow> = conn
        .query_row(
            "SELECT fd.id, fd.document_number, fd.cufe, fd.xml_ref, fd.locale_code, fnr.site_id
             FROM fiscal_documents fd
             LEFT JOIN fiscal_numbering_resolutions fnr
               ON fnr.id = fd.resolution_id AND fnr.tenant_id = ?1
             WHERE fd.tenant_id = ?1 AND fd.id = ?2",
            params![tenant_id, document_id],
            |r| {
                Ok(XmlRow {
                    id: r.get(0)?,
                    document_number: r.get(1)?,
                    cufe: r.get(2)?,
                    xml_ref: r.get(3)?,
                    locale_code: r.get(4)?,
                    site_id: r.get(5)?,
                })
            },
        )
        .optional()?;

    let Some(row) = row else {
        return Err(FiscalReportError::NotFound {
            message: "Fiscal document XML not available",
        });
    };
    let Some(xml_ref) = row.xml_ref else {
        return Err(FiscalReportError::NotFound {
            message: "Fiscal document XML not available",
        });
    };
    check_paired_site(paired_site_id, row.site_id.as_deref())?;

    let country_code = extract_country_code(row.locale_code.as_deref());
    let filename = build_fiscal_xml_filename(&country_code, Some(&row.document_number), &row.id);
    let mime_type = if country_code == "cl" {
        FISCAL_XML_MIME_ISO_8859_1
    } else {
        FISCAL_XML_MIME_UTF8
    };
    let xml_byte_size = if country_code == "cl" {
        xml_ref.chars().count()
    } else {
        xml_ref.len()
    };

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let meta = json!({
        "cufe": row.cufe,
        "documentNumber": row.document_number,
        "countryCode": country_code,
        "byteSize": xml_byte_size,
    });
    write_audit_log_in_tx(
        &tx,
        audit_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "fiscal.xml.downloaded",
            resource_type: "fiscal_document",
            resource_id: &row.id,
            before: None,
            after: None,
            metadata: Some(&meta),
            operation_id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;

    Ok(FiscalXmlEnvelope {
        data: xml_ref,
        filename,
        mime_type,
    })
}

// ============================================================================
// reports.fiscal.getByCufe
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalDocumentTaxComponentDto {
    pub fiscal_document_item_id: String,
    pub component_key: String,
    pub tax_kind: String,
    pub tax_category_code: String,
    pub tax_rate: f64,
    pub taxable_amount: f64,
    pub tax_amount: f64,
    pub position: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalDocumentLineDto {
    pub id: String,
    pub line_number: i64,
    pub product_name: String,
    pub product_sku: String,
    pub unit_measure_code: String,
    pub quantity: f64,
    pub unit_price: f64,
    pub discount_amount: f64,
    pub tax_rate: f64,
    pub tax_amount: f64,
    pub tax_category_code: String,
    pub line_total: f64,
    pub tax_components: Vec<FiscalDocumentTaxComponentDto>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FiscalDocumentByCufeOutput {
    pub header: FiscalDocumentListItem,
    pub lines: Vec<FiscalDocumentLineDto>,
}

pub fn get_fiscal_document_by_cufe(
    conn: &Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    cufe: &str,
) -> Result<FiscalDocumentByCufeOutput, FiscalReportError> {
    let ordinary_num_sql = "NULLIF((
        SELECT json_extract(fo.payload, '$.adapterInput.resolution.documentNumber')
        FROM fiscal_outbox fo
        WHERE fo.fiscal_document_id = fd.id AND fo.tenant_id = fd.tenant_id
        ORDER BY fo.created_at
        LIMIT 1
    ), fd.document_number)";

    let row: Option<(FiscalDocumentListItem, Option<String>)> = conn
        .query_row(
            &format!(
                "SELECT
                    fd.id, fd.source, fd.source_id, fd.kind, fd.document_number,
                    {ordinary_num_sql} AS ordinary_document_number,
                    fd.consecutive, fd.cufe, fd.status,
                    fd.buyer_tax_id, fd.buyer_tax_id_type_code, fd.buyer_name,
                    fd.subtotal, fd.tax_amount, fd.total_amount, fd.currency_code,
                    fd.emitted_at, fd.provider_id, fd.provider_response, fd.retries,
                    CASE WHEN {ordinary_num_sql} IS NULL
                         THEN fnr.resolution_number
                         ELSE COALESCE(json_extract(fd.provider_response, '$.contingencyResolutionNumber'), fnr.resolution_number)
                    END AS resolution_number,
                    (fd.xml_ref IS NOT NULL) AS xml_ref,
                    fnr.site_id
                 FROM fiscal_documents fd
                 INNER JOIN fiscal_numbering_resolutions fnr
                   ON fnr.id = fd.resolution_id AND fnr.tenant_id = ?1
                 WHERE fd.tenant_id = ?1 AND fd.cufe = ?2"
            ),
            params![tenant_id, cufe],
            |r| {
                let status: String = r.get(8)?;
                let emitted_at: String = r.get(16)?;
                let provider_id: Option<String> = r.get(17)?;
                let provider_response: Option<String> = r.get(18)?;
                let maturity = maturity_for_provider(provider_id.as_deref());
                let contingency = parse_contingency_summary(
                    &status,
                    &emitted_at,
                    provider_response.as_deref(),
                );
                let site_id: Option<String> = r.get(22)?;
                Ok((
                    FiscalDocumentListItem {
                        id: r.get(0)?,
                        source: r.get(1)?,
                        source_id: r.get(2)?,
                        kind: r.get(3)?,
                        document_number: r.get(4)?,
                        ordinary_document_number: r.get(5)?,
                        consecutive: r.get(6)?,
                        cufe: r.get(7)?,
                        status,
                        buyer_tax_id: r.get(9)?,
                        buyer_tax_id_type_code: r.get(10)?,
                        buyer_name: r.get(11)?,
                        subtotal: r.get(12)?,
                        tax_amount: r.get(13)?,
                        total_amount: r.get(14)?,
                        currency_code: r.get(15)?,
                        emitted_at,
                        provider_id,
                        retries: r.get(19)?,
                        resolution_number: r.get(20)?,
                        xml_ref: r.get::<_, i64>(21)? != 0,
                        maturity,
                        contingency,
                    },
                    site_id,
                ))
            },
        )
        .optional()?;

    let Some((header, header_site_id)) = row else {
        return Err(FiscalReportError::NotFound {
            message: "Fiscal document not found",
        });
    };
    check_paired_site(paired_site_id, header_site_id.as_deref())?;

    let mut line_stmt = conn.prepare(
        "SELECT id, line_number, product_name, product_sku, unit_measure_code,
                quantity, unit_price, discount_amount, tax_rate, tax_amount,
                tax_category_code, line_total
         FROM fiscal_document_items
         WHERE fiscal_document_id = ?1
         ORDER BY line_number ASC",
    )?;
    struct RawLine {
        id: String,
        line_number: i64,
        product_name: String,
        product_sku: String,
        unit_measure_code: String,
        quantity: f64,
        unit_price: f64,
        discount_amount: f64,
        tax_rate: f64,
        tax_amount: f64,
        tax_category_code: String,
        line_total: f64,
    }
    let raw_lines: Vec<RawLine> = line_stmt
        .query_map(params![&header.id], |r| {
            Ok(RawLine {
                id: r.get(0)?,
                line_number: r.get(1)?,
                product_name: r.get(2)?,
                product_sku: r.get(3)?,
                unit_measure_code: r.get(4)?,
                quantity: r.get(5)?,
                unit_price: r.get(6)?,
                discount_amount: r.get(7)?,
                tax_rate: r.get(8)?,
                tax_amount: r.get(9)?,
                tax_category_code: r.get(10)?,
                line_total: r.get(11)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut components_by_line: HashMap<String, Vec<FiscalDocumentTaxComponentDto>> =
        HashMap::new();
    if !raw_lines.is_empty() {
        let placeholders: Vec<String> = (0..raw_lines.len())
            .map(|i| format!("?{}", i + 2))
            .collect();
        let mut comp_params: Vec<rusqlite::types::Value> = Vec::with_capacity(raw_lines.len() + 1);
        comp_params.push(rusqlite::types::Value::Text(tenant_id.to_string()));
        for line in &raw_lines {
            comp_params.push(rusqlite::types::Value::Text(line.id.clone()));
        }
        let mut comp_stmt = conn.prepare(&format!(
            "SELECT fiscal_document_item_id, component_key, tax_kind, tax_category_code,
                    tax_rate, taxable_amount, tax_amount, position
             FROM fiscal_document_item_tax_components
             WHERE tenant_id = ?1
               AND fiscal_document_item_id IN ({})
             ORDER BY fiscal_document_item_id ASC, position ASC",
            placeholders.join(",")
        ))?;
        let rows = comp_stmt
            .query_map(params_from_iter(comp_params.iter()), |r| {
                Ok(FiscalDocumentTaxComponentDto {
                    fiscal_document_item_id: r.get(0)?,
                    component_key: r.get(1)?,
                    tax_kind: r.get(2)?,
                    tax_category_code: r.get(3)?,
                    tax_rate: r.get(4)?,
                    taxable_amount: r.get(5)?,
                    tax_amount: r.get(6)?,
                    position: r.get(7)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for comp in rows {
            components_by_line
                .entry(comp.fiscal_document_item_id.clone())
                .or_default()
                .push(comp);
        }
    }

    let lines = raw_lines
        .into_iter()
        .map(|line| {
            let tax_components = components_by_line.remove(&line.id).unwrap_or_else(|| {
                vec![FiscalDocumentTaxComponentDto {
                    fiscal_document_item_id: line.id.clone(),
                    component_key: format!(
                        "legacy:{}:{:.6}",
                        line.tax_category_code, line.tax_rate
                    ),
                    tax_kind: if line.tax_category_code == "04" {
                        "inc".to_string()
                    } else {
                        "iva".to_string()
                    },
                    tax_category_code: line.tax_category_code.clone(),
                    tax_rate: line.tax_rate,
                    taxable_amount: round_money(line.line_total - line.tax_amount),
                    tax_amount: line.tax_amount,
                    position: 0,
                }]
            });
            FiscalDocumentLineDto {
                id: line.id,
                line_number: line.line_number,
                product_name: line.product_name,
                product_sku: line.product_sku,
                unit_measure_code: line.unit_measure_code,
                quantity: line.quantity,
                unit_price: line.unit_price,
                discount_amount: line.discount_amount,
                tax_rate: line.tax_rate,
                tax_amount: line.tax_amount,
                tax_category_code: line.tax_category_code,
                line_total: line.line_total,
                tax_components,
            }
        })
        .collect();

    Ok(FiscalDocumentByCufeOutput { header, lines })
}

// ============================================================================
// reports.fiscal.retryDocument
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryFiscalDocumentOutput {
    pub rearmed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outbox_row_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requeued_as: Option<String>,
}

pub fn retry_fiscal_document(
    conn: &mut Connection,
    tenant_id: &str,
    paired_site_id: Option<&str>,
    fiscal_document_id: &str,
) -> Result<RetryFiscalDocumentOutput, FiscalReportError> {
    let doc_status: Option<String> = conn
        .query_row(
            "SELECT status FROM fiscal_documents WHERE id = ?1 AND tenant_id = ?2",
            params![fiscal_document_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;

    struct OutboxRow {
        id: String,
        status: String,
        kind: String,
        fiscal_document_id: Option<String>,
        provider_id: Option<String>,
        cufe: Option<String>,
        payload: String,
        payload_version: i64,
        last_error: Option<String>,
    }

    let row: Option<OutboxRow> = conn
        .query_row(
            "SELECT id, status, kind, fiscal_document_id, provider_id, cufe, payload, payload_version, last_error
             FROM fiscal_outbox
             WHERE tenant_id = ?1 AND fiscal_document_id = ?2
             ORDER BY rowid DESC
             LIMIT 1",
            params![tenant_id, fiscal_document_id],
            |r| {
                Ok(OutboxRow {
                    id: r.get(0)?,
                    status: r.get(1)?,
                    kind: r.get(2)?,
                    fiscal_document_id: r.get(3)?,
                    provider_id: r.get(4)?,
                    cufe: r.get(5)?,
                    payload: r.get(6)?,
                    payload_version: r.get(7)?,
                    last_error: r.get(8)?,
                })
            },
        )
        .optional()?;

    let (Some(doc_status), Some(row)) = (doc_status, row) else {
        return Err(FiscalReportError::NotFound {
            message: "Fiscal document has no outbox row",
        });
    };

    if paired_site_id.is_some() {
        let doc_site: Option<String> = conn
            .query_row(
                "SELECT fnr.site_id
                 FROM fiscal_documents fd
                 INNER JOIN fiscal_numbering_resolutions fnr
                   ON fnr.id = fd.resolution_id AND fnr.tenant_id = ?1
                 WHERE fd.tenant_id = ?1 AND fd.id = ?2",
                params![tenant_id, fiscal_document_id],
                |r| r.get(0),
            )
            .optional()?;
        check_paired_site(paired_site_id, doc_site.as_deref())?;
    }

    if doc_status == "accepted" {
        return Ok(RetryFiscalDocumentOutput {
            rearmed: false,
            outbox_row_id: None,
            requeued_as: None,
        });
    }

    if matches!(
        row.status.as_str(),
        "retrying" | "contingency" | "awaiting_confirmation"
    ) {
        let now_iso = now_iso_utc();
        let changes = conn.execute(
            "UPDATE fiscal_outbox
             SET next_retry_at = NULL, priority = 1, updated_at = ?1
             WHERE id = ?2 AND tenant_id = ?3 AND claim_token IS NULL
               AND status IN ('retrying', 'contingency', 'awaiting_confirmation')",
            params![now_iso, &row.id, tenant_id],
        )?;
        if changes == 0 {
            return Ok(RetryFiscalDocumentOutput {
                rearmed: false,
                outbox_row_id: None,
                requeued_as: None,
            });
        }
        return Ok(RetryFiscalDocumentOutput {
            rearmed: true,
            outbox_row_id: Some(row.id),
            requeued_as: None,
        });
    }

    if matches!(row.status.as_str(), "dead_letter" | "rejected") {
        let new_outbox_id = nanoid_21();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

        let active_or_accepted: Option<String> = tx
            .query_row(
                "SELECT id FROM fiscal_outbox
                 WHERE tenant_id = ?1 AND fiscal_document_id = ?2
                   AND status IN ('queued', 'submitting', 'awaiting_confirmation', 'retrying', 'contingency', 'accepted')
                 LIMIT 1",
                params![tenant_id, fiscal_document_id],
                |r| r.get(0),
            )
            .optional()?;
        if active_or_accepted.is_some() {
            return Ok(RetryFiscalDocumentOutput {
                rearmed: false,
                outbox_row_id: None,
                requeued_as: None,
            });
        }

        let retryable: Option<String> = tx
            .query_row(
                "SELECT id FROM fiscal_outbox
                 WHERE tenant_id = ?1 AND fiscal_document_id = ?2
                   AND status IN ('dead_letter', 'rejected')
                 LIMIT 1",
                params![tenant_id, fiscal_document_id],
                |r| r.get(0),
            )
            .optional()?;
        if retryable.is_none() {
            return Ok(RetryFiscalDocumentOutput {
                rearmed: false,
                outbox_row_id: None,
                requeued_as: None,
            });
        }

        let current_doc_status: Option<String> = tx
            .query_row(
                "SELECT status FROM fiscal_documents WHERE id = ?1 AND tenant_id = ?2",
                params![fiscal_document_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(current_doc_status) = current_doc_status else {
            return Ok(RetryFiscalDocumentOutput {
                rearmed: false,
                outbox_row_id: None,
                requeued_as: None,
            });
        };
        if current_doc_status == "accepted" {
            return Ok(RetryFiscalDocumentOutput {
                rearmed: false,
                outbox_row_id: None,
                requeued_as: None,
            });
        }

        let next_outbox_status = if current_doc_status == "sent" {
            "awaiting_confirmation"
        } else if current_doc_status == "contingency" {
            "contingency"
        } else {
            "queued"
        };
        let tx_now_iso = now_iso_utc();
        let next_cufe = if current_doc_status == "sent" {
            row.cufe.clone()
        } else {
            None
        };
        let next_last_error = row.last_error.as_ref().and_then(|raw| {
            let parsed: Value = serde_json::from_str(raw).ok()?;
            if parsed.get("errorCode").and_then(Value::as_str) == Some("PROVIDER_REJECTED") {
                None
            } else {
                Some(raw.clone())
            }
        });

        tx.execute(
            "INSERT INTO fiscal_outbox (
                id, tenant_id, status, kind, fiscal_document_id, provider_id, cufe,
                payload, payload_version, attempts, next_retry_at, last_error,
                priority, claim_token, locked_at, created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                ?8, ?9, 0, NULL, ?10,
                1, NULL, NULL, ?11, ?11
             )",
            params![
                &new_outbox_id,
                tenant_id,
                next_outbox_status,
                &row.kind,
                &row.fiscal_document_id,
                &row.provider_id,
                &next_cufe,
                &row.payload,
                row.payload_version,
                &next_last_error,
                &tx_now_iso,
            ],
        )?;

        if current_doc_status != "sent" && current_doc_status != "contingency" {
            tx.execute(
                "UPDATE fiscal_documents SET status = 'pending', updated_at = ?1 WHERE id = ?2 AND tenant_id = ?3",
                params![&tx_now_iso, fiscal_document_id, tenant_id],
            )?;
        }
        tx.commit()?;
        return Ok(RetryFiscalDocumentOutput {
            rearmed: false,
            outbox_row_id: None,
            requeued_as: Some(new_outbox_id),
        });
    }

    Ok(RetryFiscalDocumentOutput {
        rearmed: false,
        outbox_row_id: None,
        requeued_as: None,
    })
}

// ============================================================================
// reports.fiscal.retryIntent
// ============================================================================

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryFiscalIntentOutput {
    pub rearmed: bool,
    pub status: String,
}

#[derive(Debug)]
pub enum RetryFiscalIntentOutcome {
    Handled(RetryFiscalIntentOutput),
    NeedsFastifyFallback,
}

pub fn retry_fiscal_intent(
    conn: &mut Connection,
    tenant_id: &str,
    actor_id: &str,
    paired_site_id: Option<&str>,
    intent_id: &str,
    has_proxy: bool,
    audit_key: Option<&AuditAnchorKey>,
) -> Result<RetryFiscalIntentOutcome, FiscalReportError> {
    let now_iso = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    struct IntentRow {
        id: String,
        status: String,
        attempts: i64,
        last_error: Option<String>,
        site_id: Option<String>,
    }

    let row: Option<IntentRow> = tx
        .query_row(
            "SELECT fei.id, fei.status, fei.attempts, fei.last_error, cs.site_id
             FROM fiscal_emission_intents fei
             LEFT JOIN sales s ON s.id = fei.sale_id AND s.tenant_id = ?1
             LEFT JOIN cash_sessions cs ON cs.id = s.cash_session_id AND cs.tenant_id = ?1
             WHERE fei.id = ?2 AND fei.tenant_id = ?1",
            params![tenant_id, intent_id],
            |r| {
                Ok(IntentRow {
                    id: r.get(0)?,
                    status: r.get(1)?,
                    attempts: r.get(2)?,
                    last_error: r.get(3)?,
                    site_id: r.get(4)?,
                })
            },
        )
        .optional()?;

    let Some(row) = row else {
        return Err(FiscalReportError::NotFound {
            message: "Fiscal emission intent not found",
        });
    };
    check_paired_site(paired_site_id, row.site_id.as_deref())?;

    if matches!(row.status.as_str(), "materialized" | "materializing") {
        return Ok(RetryFiscalIntentOutcome::Handled(RetryFiscalIntentOutput {
            rearmed: false,
            status: row.status,
        }));
    }

    let last_error_reason = row
        .last_error
        .as_deref()
        .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
        .and_then(|v| {
            v.get("reason")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });
    let needs_orchestrator = (row.status == "blocked"
        && last_error_reason.as_deref() == Some("clock_skew_exceeded"))
        || last_error_reason.as_deref() == Some("adapter_configuration_invalid");

    // Blocked or orchestrator-dependent intents need pack-specific issuer
    // contract refresh or clock-skew re-arming owned by the Fastify orchestrator.
    if (needs_orchestrator || row.status == "blocked") && has_proxy {
        return Ok(RetryFiscalIntentOutcome::NeedsFastifyFallback);
    }
    if needs_orchestrator && !has_proxy {
        return Err(FiscalReportError::Conflict {
            error_code: "FISCAL_INTENT_REARM_REQUIRES_UPSTREAM",
            message: "This fiscal intent requires clock-skew re-arming or issuer contract refresh via the upstream orchestrator",
        });
    }

    let next_attempts = if row.status == "dead_letter" {
        0
    } else {
        row.attempts
    };
    let changes = tx.execute(
        "UPDATE fiscal_emission_intents
         SET status = 'queued', attempts = ?1, next_retry_at = NULL,
             claim_token = NULL, locked_at = NULL, updated_at = ?2
         WHERE id = ?3 AND tenant_id = ?4 AND status = ?5",
        params![next_attempts, &now_iso, &row.id, tenant_id, &row.status],
    )?;
    if changes != 1 {
        return Ok(RetryFiscalIntentOutcome::Handled(RetryFiscalIntentOutput {
            rearmed: false,
            status: row.status,
        }));
    }

    let before = json!({ "status": row.status, "attempts": row.attempts });
    let after = json!({
        "status": "queued",
        "attempts": next_attempts,
        "issuerContractRefreshed": false,
    });
    write_audit_log_in_tx(
        &tx,
        audit_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "fiscal.intent.rearmed",
            resource_type: "fiscal_emission_intent",
            resource_id: &row.id,
            before: Some(&before),
            after: Some(&after),
            metadata: None,
            operation_id: None,
            created_at: None,
        },
    )?;
    tx.commit()?;

    Ok(RetryFiscalIntentOutcome::Handled(RetryFiscalIntentOutput {
        rearmed: true,
        status: "queued".to_string(),
    }))
}
