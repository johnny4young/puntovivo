//! Site transfer destinations (Bre-B, Nequi, Daviplata, bank accounts) and EMVCo QR
//! payload validation/building mirroring `packages/shared/src/transfer-destinations.ts`
//! and `packages/server/src/services/site-transfer-destinations.ts`.

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::Serialize;
use serde_json::{Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::loyalty::resolve_tenant_currency;
use crate::money::round_money;
use crate::{DbError, ensure_tenant_site, js_string_len, nanoid_21, now_iso_utc};

pub const MAX_SITE_TRANSFER_DESTINATIONS: usize = 6;
pub const LIMIT_LABEL: usize = 40;
pub const LIMIT_ACCOUNT: usize = 100;
pub const LIMIT_BANK_NAME: usize = 60;
pub const LIMIT_HOLDER_NAME: usize = 80;
pub const LIMIT_HOLDER_ID: usize = 20;
pub const LIMIT_QR_PAYLOAD: usize = 512;

#[derive(Debug)]
pub enum TransferDestinationError {
    NotFound {
        error_code: Option<&'static str>,
        message: String,
    },
    BadRequest {
        error_code: &'static str,
        message: String,
        details: Option<Value>,
    },
    Conflict {
        error_code: &'static str,
        message: String,
    },
    Db(DbError),
}

impl From<DbError> for TransferDestinationError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<rusqlite::Error> for TransferDestinationError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(value))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferDestinationRow {
    pub id: String,
    pub position: i64,
    pub kind: String,
    pub label: String,
    pub account: String,
    pub bank_name: Option<String>,
    pub account_type: Option<String>,
    pub holder_name: Option<String>,
    pub holder_id: Option<String>,
    pub qr_payload: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferQrDto {
    pub format: &'static str,
    pub payload: String,
    pub amount_included: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChargeTransferDestinationDto {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub account: String,
    pub holder_name: Option<String>,
    pub qr: TransferQrDto,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChargeTransferDestinationsResponse {
    pub currency: String,
    pub destinations: Vec<ChargeTransferDestinationDto>,
    pub auto_confirm: bool,
}

fn brand_label(kind: &str) -> &'static str {
    match kind {
        "bre_b" => "Bre-B",
        "nequi" => "Nequi",
        "daviplata" => "Daviplata",
        _ => "",
    }
}

fn default_transfer_label(kind: &str, bank_name: Option<&str>) -> String {
    if kind == "bank_account" {
        bank_name.unwrap_or("").to_string()
    } else {
        brand_label(kind).to_string()
    }
}

fn is_valid_email(value: &str) -> bool {
    let mut parts = value.split('@');
    let Some(local) = parts.next() else {
        return false;
    };
    let Some(domain) = parts.next() else {
        return false;
    };
    if parts.next().is_some() || local.is_empty() || domain.is_empty() {
        return false;
    }
    if value.chars().any(char::is_whitespace) {
        return false;
    }
    let Some((d_left, d_right)) = domain.split_once('.') else {
        return false;
    };
    !d_left.is_empty() && !d_right.is_empty() && !domain.ends_with('.')
}

fn is_valid_bre_b_alias(value: &str) -> bool {
    let Some(rest) = value.strip_prefix('@') else {
        return false;
    };
    (3..=40).contains(&rest.len())
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn local_digits(raw: &str, plus_required: bool) -> String {
    let digits: String = raw
        .chars()
        .filter(|c| !matches!(c, ' ' | '\t' | '\n' | '\r' | '.' | '-' | '+' | '(' | ')'))
        .collect();
    let prefixed = !plus_required || raw.trim().starts_with("+57");
    if prefixed
        && digits.len() == 12
        && digits.starts_with("573")
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        digits[2..].to_string()
    } else {
        digits
    }
}

pub fn normalize_transfer_account(kind: &str, raw: &str) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() || js_string_len(value) > LIMIT_ACCOUNT {
        return None;
    }
    match kind {
        "bre_b" => {
            if value.starts_with('@') {
                is_valid_bre_b_alias(value).then(|| value.to_string())
            } else if value.contains('@') {
                is_valid_email(value).then(|| value.to_string())
            } else {
                let digits = local_digits(value, true);
                ((6..=20).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()))
                    .then_some(digits)
            }
        }
        "nequi" | "daviplata" => {
            let digits = local_digits(value, false);
            (digits.len() == 10
                && digits.starts_with('3')
                && digits.bytes().all(|b| b.is_ascii_digit()))
            .then_some(digits)
        }
        "bank_account" => {
            let digits: String = value
                .chars()
                .filter(|c| !c.is_whitespace() && !matches!(c, '.' | '-'))
                .collect();
            ((6..=20).contains(&digits.len()) && digits.bytes().all(|b| b.is_ascii_digit()))
                .then_some(digits)
        }
        _ => None,
    }
}

pub fn format_transfer_account(account: &str) -> String {
    if account.len() == 10
        && account.starts_with('3')
        && account.bytes().all(|b| b.is_ascii_digit())
    {
        format!("{} {} {}", &account[0..3], &account[3..6], &account[6..10])
    } else {
        account.to_string()
    }
}

pub fn crc16_ccitt(input: &str) -> String {
    let mut crc: u16 = 0xFFFF;
    for &byte in input.as_bytes() {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if (crc & 0x8000) != 0 {
                (crc << 1) ^ 0x1021
            } else {
                crc << 1
            };
        }
    }
    format!("{crc:04X}")
}

pub fn is_emvco_qr_payload(payload: &str) -> bool {
    if js_string_len(payload) > LIMIT_QR_PAYLOAD || !payload.starts_with("000201") {
        return false;
    }
    let chars: Vec<char> = payload.chars().collect();
    let mut offset = 0usize;
    while offset < chars.len() {
        if offset + 4 > chars.len() {
            return false;
        }
        let head: String = chars[offset..offset + 4].iter().collect();
        if !head.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        let tag = &head[0..2];
        let Ok(length) = head[2..4].parse::<usize>() else {
            return false;
        };
        let end = offset + 4 + length;
        if end > chars.len() {
            return false;
        }
        if tag == "63" {
            if length != 4 || end != chars.len() {
                return false;
            }
            let prefix: String = chars[0..offset + 4].iter().collect();
            let actual: String = chars[offset + 4..end].iter().collect();
            return actual.eq_ignore_ascii_case(&crc16_ccitt(&prefix));
        }
        offset = end;
    }
    false
}

fn format_amount(amount: f64) -> String {
    let rounded = round_money(amount);
    if rounded.fract() == 0.0 {
        format!("{:.0}", rounded)
    } else {
        format!("{rounded:.2}")
    }
}

pub fn build_transfer_qr(
    row: &TransferDestinationRow,
    amount: Option<f64>,
    currency: &str,
    locale: &str,
) -> TransferQrDto {
    if let Some(ref qr) = row.qr_payload
        && is_emvco_qr_payload(qr)
    {
        return TransferQrDto {
            format: "emvco",
            payload: qr.clone(),
            amount_included: false,
        };
    }

    let heading = if row.kind == "bank_account" {
        let acct_word = match (locale, row.account_type.as_deref()) {
            ("en", Some("savings")) => Some("Savings"),
            ("en", Some("checking")) => Some("Checking"),
            (_, Some("savings")) => Some("Ahorros"),
            (_, Some("checking")) => Some("Corriente"),
            _ => None,
        };
        let mut parts = Vec::new();
        if let Some(ref bank) = row.bank_name
            && !bank.is_empty()
        {
            parts.push(bank.as_str());
        }
        if let Some(w) = acct_word {
            parts.push(w);
        }
        parts.join(" · ")
    } else {
        brand_label(&row.kind).to_string()
    };

    let positive_amount = amount.filter(|&a| a > 0.0);
    let mut lines = Vec::new();
    if !heading.is_empty() {
        lines.push(heading);
    }
    let formatted_acct = format_transfer_account(&row.account);
    if !formatted_acct.is_empty() {
        lines.push(formatted_acct);
    }
    if let Some(ref holder) = row.holder_name
        && !holder.is_empty()
    {
        lines.push(holder.clone());
    }
    if let Some(ref hid) = row.holder_id
        && !hid.is_empty()
    {
        lines.push(hid.clone());
    }
    if let Some(a) = positive_amount {
        lines.push(format!("{currency} {}", format_amount(a)));
    }

    TransferQrDto {
        format: "text",
        payload: lines.join("\n"),
        amount_included: positive_amount.is_some(),
    }
}

fn ensure_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<(), TransferDestinationError> {
    if !ensure_tenant_site(conn, tenant_id, site_id)? {
        return Err(TransferDestinationError::NotFound {
            error_code: None,
            message: "Site not found for this tenant".to_string(),
        });
    }
    Ok(())
}

fn select_site_destinations(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<TransferDestinationRow>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, position, kind, label, account, bank_name, account_type,
                holder_name, holder_id, qr_payload
         FROM site_transfer_destinations
         WHERE tenant_id = ?1 AND site_id = ?2
         ORDER BY position ASC",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, site_id], |r| {
            Ok(TransferDestinationRow {
                id: r.get(0)?,
                position: r.get(1)?,
                kind: r.get(2)?,
                label: r.get(3)?,
                account: r.get(4)?,
                bank_name: r.get(5)?,
                account_type: r.get(6)?,
                holder_name: r.get(7)?,
                holder_id: r.get(8)?,
                qr_payload: r.get(9)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn list_site_transfer_destinations(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
) -> Result<Vec<TransferDestinationRow>, TransferDestinationError> {
    ensure_site(conn, tenant_id, site_id)?;
    Ok(select_site_destinations(conn, tenant_id, site_id)?)
}

pub fn list_charge_transfer_destinations(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    amount: Option<f64>,
    locale: &str,
) -> Result<ChargeTransferDestinationsResponse, TransferDestinationError> {
    ensure_site(conn, tenant_id, site_id)?;
    let currency = resolve_tenant_currency(conn, tenant_id)?;
    let rows = select_site_destinations(conn, tenant_id, site_id)?;
    let destinations = rows
        .into_iter()
        .map(|row| {
            let qr = build_transfer_qr(&row, amount, &currency, locale);
            ChargeTransferDestinationDto {
                id: row.id,
                kind: row.kind,
                label: row.label,
                account: format_transfer_account(&row.account),
                holder_name: row.holder_name,
                qr,
            }
        })
        .collect();
    Ok(ChargeTransferDestinationsResponse {
        currency,
        destinations,
        auto_confirm: false,
    })
}

pub struct SetTransferDestinationArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub actor_id: &'a str,
    pub id: Option<&'a str>,
    pub kind: &'a str,
    pub label: Option<&'a str>,
    pub account: &'a str,
    pub bank_name: Option<&'a str>,
    pub account_type: Option<&'a str>,
    pub holder_name: Option<&'a str>,
    pub holder_id: Option<&'a str>,
    pub qr_payload: Option<&'a str>,
}

fn blank_to_none(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn same_destination(a_kind: &str, a_account: &str, b_kind: &str, b_account: &str) -> bool {
    a_kind == b_kind
        && if a_kind == "bre_b" {
            a_account.to_lowercase() == b_account.to_lowercase()
        } else {
            a_account == b_account
        }
}

pub fn set_site_transfer_destination_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    args: &SetTransferDestinationArgs<'_>,
) -> Result<Vec<TransferDestinationRow>, TransferDestinationError> {
    ensure_site(tx, args.tenant_id, args.site_id)?;

    let Some(account) = normalize_transfer_account(args.kind, args.account) else {
        return Err(TransferDestinationError::BadRequest {
            error_code: "TRANSFER_DESTINATION_ACCOUNT_INVALID",
            message: format!("The account is not valid for {}", args.kind),
            details: Some(json!({ "kind": args.kind })),
        });
    };
    let is_bank = args.kind == "bank_account";
    let bank_name = if is_bank {
        blank_to_none(args.bank_name)
    } else {
        None
    };
    let account_type = if is_bank {
        args.account_type.map(ToString::to_string)
    } else {
        None
    };
    if is_bank && (bank_name.is_none() || account_type.is_none()) {
        return Err(TransferDestinationError::BadRequest {
            error_code: "TRANSFER_DESTINATION_BANK_REQUIRED",
            message: "A bank account needs the bank name and the account type".to_string(),
            details: None,
        });
    }
    let qr_payload = blank_to_none(args.qr_payload);
    if let Some(ref qr) = qr_payload
        && !is_emvco_qr_payload(qr)
    {
        return Err(TransferDestinationError::BadRequest {
            error_code: "TRANSFER_DESTINATION_QR_INVALID",
            message: "The QR content is not a complete bank QR".to_string(),
            details: None,
        });
    }
    let label = blank_to_none(args.label)
        .unwrap_or_else(|| default_transfer_label(args.kind, bank_name.as_deref()));
    let holder_name = blank_to_none(args.holder_name);
    let holder_id = blank_to_none(args.holder_id);

    let rows = select_site_destinations(tx, args.tenant_id, args.site_id)?;
    if rows.iter().any(|row| {
        Some(row.id.as_str()) != args.id
            && same_destination(&row.kind, &row.account, args.kind, &account)
    }) {
        return Err(TransferDestinationError::Conflict {
            error_code: "TRANSFER_DESTINATION_DUPLICATE",
            message: "This site already has this destination".to_string(),
        });
    }

    let now = now_iso_utc();
    let meta = json!({ "siteId": args.site_id });

    if let Some(edit_id) = args.id {
        let Some(existing) = rows.iter().find(|r| r.id == edit_id) else {
            return Err(TransferDestinationError::NotFound {
                error_code: Some("TRANSFER_DESTINATION_NOT_FOUND"),
                message: "Transfer destination not found".to_string(),
            });
        };
        tx.execute(
            "UPDATE site_transfer_destinations
             SET kind = ?1, label = ?2, account = ?3, bank_name = ?4, account_type = ?5,
                 holder_name = ?6, holder_id = ?7, qr_payload = ?8, updated_at = ?9, updated_by = ?10
             WHERE id = ?11 AND tenant_id = ?12 AND site_id = ?13",
            params![
                args.kind,
                label,
                account,
                bank_name,
                account_type,
                holder_name,
                holder_id,
                qr_payload,
                now,
                args.actor_id,
                existing.id,
                args.tenant_id,
                args.site_id,
            ],
        )?;
        let next = TransferDestinationRow {
            id: existing.id.clone(),
            position: existing.position,
            kind: args.kind.to_string(),
            label,
            account,
            bank_name,
            account_type,
            holder_name,
            holder_id,
            qr_payload,
        };
        let before_val = serde_json::to_value(existing).unwrap_or_else(|_| json!({}));
        let after_val = serde_json::to_value(&next).unwrap_or_else(|_| json!({}));
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id: args.tenant_id,
                actor_id: args.actor_id,
                action: "transfer_destination.update",
                resource_type: "transfer_destination",
                resource_id: &existing.id,
                before: Some(&before_val),
                after: Some(&after_val),
                metadata: Some(&meta),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
    } else {
        if rows.len() >= MAX_SITE_TRANSFER_DESTINATIONS {
            return Err(TransferDestinationError::BadRequest {
                error_code: "TRANSFER_DESTINATION_LIMIT_REACHED",
                message: format!(
                    "A site can have at most {MAX_SITE_TRANSFER_DESTINATIONS} transfer destinations"
                ),
                details: Some(json!({ "max": MAX_SITE_TRANSFER_DESTINATIONS })),
            });
        }
        let id = nanoid_21();
        let position = rows.last().map_or(0, |r| r.position + 1);
        tx.execute(
            "INSERT INTO site_transfer_destinations (
                id, tenant_id, site_id, position, kind, label, account, bank_name,
                account_type, holder_name, holder_id, qr_payload, created_by, updated_by,
                created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?13, ?14, ?14)",
            params![
                id,
                args.tenant_id,
                args.site_id,
                position,
                args.kind,
                label,
                account,
                bank_name,
                account_type,
                holder_name,
                holder_id,
                qr_payload,
                args.actor_id,
                now,
            ],
        )?;
        let created = TransferDestinationRow {
            id: id.clone(),
            position,
            kind: args.kind.to_string(),
            label,
            account,
            bank_name,
            account_type,
            holder_name,
            holder_id,
            qr_payload,
        };
        let after_val = serde_json::to_value(&created).unwrap_or_else(|_| json!({}));
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                tenant_id: args.tenant_id,
                actor_id: args.actor_id,
                action: "transfer_destination.create",
                resource_type: "transfer_destination",
                resource_id: &id,
                before: None,
                after: Some(&after_val),
                metadata: Some(&meta),
                operation_id: None,
                id: None,
                created_at: None,
            },
        )?;
    }

    Ok(select_site_destinations(tx, args.tenant_id, args.site_id)?)
}

pub fn reorder_site_transfer_destinations_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    ids: &[String],
) -> Result<Vec<TransferDestinationRow>, TransferDestinationError> {
    ensure_site(tx, tenant_id, site_id)?;
    let rows = select_site_destinations(tx, tenant_id, site_id)?;
    let id_set: HashSet<&str> = ids.iter().map(String::as_str).collect();
    let same_set = ids.len() == rows.len()
        && id_set.len() == ids.len()
        && rows.iter().all(|r| id_set.contains(r.id.as_str()));
    if !same_set {
        return Err(TransferDestinationError::BadRequest {
            error_code: "TRANSFER_DESTINATION_ORDER_INVALID",
            message: "The new order must list every destination of the site once".to_string(),
            details: None,
        });
    }

    let before: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
    if before.iter().zip(ids.iter()).all(|(a, b)| a == b) {
        return Ok(rows);
    }

    let now = now_iso_utc();
    for (pos, id) in ids.iter().enumerate() {
        if before[pos] == *id {
            continue;
        }
        tx.execute(
            "UPDATE site_transfer_destinations
             SET position = ?1, updated_at = ?2, updated_by = ?3
             WHERE id = ?4 AND tenant_id = ?5 AND site_id = ?6",
            params![pos as i64, now, actor_id, id, tenant_id, site_id],
        )?;
    }

    let before_val = json!({ "order": before });
    let after_val = json!({ "order": ids });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "transfer_destination.reorder",
            resource_type: "site",
            resource_id: site_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(select_site_destinations(tx, tenant_id, site_id)?)
}

pub fn remove_site_transfer_destination_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    actor_id: &str,
    id: &str,
) -> Result<Vec<TransferDestinationRow>, TransferDestinationError> {
    ensure_site(tx, tenant_id, site_id)?;
    let deleted: Option<TransferDestinationRow> = tx
        .query_row(
            "SELECT id, position, kind, label, account, bank_name, account_type,
                    holder_name, holder_id, qr_payload
             FROM site_transfer_destinations
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3
             LIMIT 1",
            params![id, tenant_id, site_id],
            |r| {
                Ok(TransferDestinationRow {
                    id: r.get(0)?,
                    position: r.get(1)?,
                    kind: r.get(2)?,
                    label: r.get(3)?,
                    account: r.get(4)?,
                    bank_name: r.get(5)?,
                    account_type: r.get(6)?,
                    holder_name: r.get(7)?,
                    holder_id: r.get(8)?,
                    qr_payload: r.get(9)?,
                })
            },
        )
        .optional()?;
    let Some(deleted) = deleted else {
        return Err(TransferDestinationError::NotFound {
            error_code: Some("TRANSFER_DESTINATION_NOT_FOUND"),
            message: "Transfer destination not found".to_string(),
        });
    };

    tx.execute(
        "DELETE FROM site_transfer_destinations
         WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3",
        params![id, tenant_id, site_id],
    )?;

    let now = now_iso_utc();
    tx.execute(
        "UPDATE site_transfer_destinations
         SET position = position - 1, updated_at = ?1, updated_by = ?2
         WHERE tenant_id = ?3 AND site_id = ?4 AND position > ?5",
        params![now, actor_id, tenant_id, site_id, deleted.position],
    )?;

    let before_val = serde_json::to_value(&deleted).unwrap_or_else(|_| json!({}));
    let meta = json!({ "siteId": site_id });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "transfer_destination.delete",
            resource_type: "transfer_destination",
            resource_id: id,
            before: Some(&before_val),
            after: None,
            metadata: Some(&meta),
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    Ok(select_site_destinations(tx, tenant_id, site_id)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_accounts_and_validates_emvco_crc16() {
        assert_eq!(
            normalize_transfer_account("nequi", "+57 300 123 4567").as_deref(),
            Some("3001234567")
        );
        assert_eq!(
            normalize_transfer_account("bre_b", "@Tienda_1").as_deref(),
            Some("@Tienda_1")
        );
        assert_eq!(format_transfer_account("3001234567"), "300 123 4567");
        let base = "0002010102116304";
        let payload = format!("{base}{}", crc16_ccitt(base));
        assert!(is_emvco_qr_payload(&payload));
        assert!(!is_emvco_qr_payload("00020101021163040000"));
    }
}
