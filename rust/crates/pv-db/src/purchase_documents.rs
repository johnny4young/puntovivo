//! Purchase document identity and binary attachment persistence matching
//! `packages/server/src/application/purchases/purchase-documents.ts`.

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, nanoid_21, now_iso_utc};

pub const PURCHASE_DOCUMENT_MAX_BYTES: usize = 10 * 1024 * 1024;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseDocumentIdentity {
    pub document_type: Option<String>,
    pub document_number: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AttachedPurchaseDocument {
    pub id: String,
    pub payload_hash: String,
    pub size_bytes: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PurchaseDocumentPayload {
    pub file_name: Option<String>,
    pub mime_type: String,
    pub size_bytes: i64,
    pub document_base64: String,
    pub payload_hash: String,
    pub uploaded_by: String,
    pub created_at: String,
}

#[derive(Debug)]
pub enum PurchaseDocumentError {
    NotFound(&'static str),
    BadRequest(String),
    Conflict(&'static str),
    IntegrityFailed(&'static str),
    Db(DbError),
}

impl From<DbError> for PurchaseDocumentError {
    fn from(e: DbError) -> Self {
        Self::Db(e)
    }
}

impl From<rusqlite::Error> for PurchaseDocumentError {
    fn from(e: rusqlite::Error) -> Self {
        Self::Db(DbError::Sqlite(e))
    }
}

pub fn matches_mime_signature(bytes: &[u8], mime_type: &str) -> bool {
    match mime_type {
        "application/pdf" => bytes.len() >= 5 && &bytes[..5] == b"%PDF-",
        "image/png" => {
            bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
        }
        "image/jpeg" => bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff],
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

fn require_purchase(
    conn: &Connection,
    tenant_id: &str,
    purchase_id: &str,
) -> Result<(), PurchaseDocumentError> {
    let found: Option<String> = conn
        .query_row(
            "SELECT id FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
            params![purchase_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if found.is_none() {
        return Err(PurchaseDocumentError::NotFound("Purchase not found"));
    }
    Ok(())
}

pub fn set_purchase_document_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    purchase_id: &str,
    document_type: Option<&str>,
    document_number: Option<&str>,
) -> Result<PurchaseDocumentIdentity, PurchaseDocumentError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_purchase(&tx, tenant_id, purchase_id)?;

    let (before_type, before_number): (Option<String>, Option<String>) = tx.query_row(
        "SELECT document_type, document_number FROM purchases WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
        params![purchase_id, tenant_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;

    if document_type.is_none() && document_number.is_none() {
        tx.commit()?;
        return Ok(PurchaseDocumentIdentity {
            document_type: before_type,
            document_number: before_number,
        });
    }

    let after_type = document_type
        .map(ToString::to_string)
        .or(before_type.clone());
    let after_number = document_number
        .map(ToString::to_string)
        .or(before_number.clone());
    let now_iso = now_iso_utc();

    tx.execute(
        "UPDATE purchases
         SET document_type = ?1,
             document_number = ?2,
             sync_status = 'pending',
             sync_version = COALESCE(sync_version, 0) + 1,
             updated_at = ?3
         WHERE id = ?4 AND tenant_id = ?5",
        params![after_type, after_number, now_iso, purchase_id, tenant_id],
    )?;

    let before_val = json!({
        "documentType": before_type,
        "documentNumber": before_number,
    });
    let after_val = json!({
        "documentType": after_type,
        "documentNumber": after_number,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "purchase.document_updated",
            resource_type: "purchase",
            resource_id: purchase_id,
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    let sync_data = json!({
        "id": purchase_id,
        "documentType": after_type,
        "documentNumber": after_number,
    });
    enqueue_sync_in_tx(
        &tx,
        &EnqueueSyncArgs {
            tenant_id,
            entity_type: "purchases",
            entity_id: purchase_id,
            operation: "update",
            data: &sync_data,
            device_id: None,
            operation_id: None,
            idempotency_key: None,
        },
    )?;

    tx.commit()?;
    Ok(PurchaseDocumentIdentity {
        document_type: after_type,
        document_number: after_number,
    })
}

pub fn decode_and_verify_purchase_document(
    raw_base64: &str,
    mime_type: &str,
) -> Result<(Vec<u8>, String), PurchaseDocumentError> {
    let without_prefix = if let Some(rest) = raw_base64.strip_prefix("data:") {
        if let Some(semi) = rest.find(";base64,") {
            let media = &rest[..semi];
            if !media.is_empty() && !media.contains(';') {
                &rest[semi + ";base64,".len()..]
            } else {
                raw_base64
            }
        } else {
            raw_base64
        }
    } else {
        raw_base64
    };

    let cleaned: String = without_prefix
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    let eq_count = cleaned.bytes().rev().take_while(|&b| b == b'=').count();
    let body_end = cleaned.len().saturating_sub(eq_count);
    let valid_b64_chars = eq_count <= 2
        && cleaned.as_bytes()[..body_end]
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || *b == b'+' || *b == b'/');
    if !valid_b64_chars {
        return Err(PurchaseDocumentError::BadRequest(
            "Document payload is not valid base64".to_string(),
        ));
    }
    if body_end == 0 {
        return Err(PurchaseDocumentError::BadRequest(
            "Document payload is empty".to_string(),
        ));
    }
    let decoded = BASE64_STANDARD
        .decode(cleaned.as_bytes())
        .or_else(|_| {
            base64::engine::general_purpose::STANDARD_NO_PAD.decode(&cleaned.as_bytes()[..body_end])
        })
        .map_err(|_| {
            PurchaseDocumentError::BadRequest("Document payload is not valid base64".to_string())
        })?;
    if decoded.is_empty() {
        return Err(PurchaseDocumentError::BadRequest(
            "Document payload is empty".to_string(),
        ));
    }
    if decoded.len() > PURCHASE_DOCUMENT_MAX_BYTES {
        let mb = PURCHASE_DOCUMENT_MAX_BYTES / (1024 * 1024);
        return Err(PurchaseDocumentError::BadRequest(format!(
            "Document exceeds the {mb} MB limit"
        )));
    }
    if !matches_mime_signature(&decoded, mime_type) {
        return Err(PurchaseDocumentError::BadRequest(
            "Document content does not match the declared file type".to_string(),
        ));
    }
    let payload_hash = hex::encode(Sha256::digest(&decoded));
    Ok((decoded, payload_hash))
}

#[allow(clippy::too_many_arguments)]
pub fn attach_purchase_document_tx(
    conn: &mut Connection,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    purchase_id: &str,
    file_name: Option<&str>,
    mime_type: &str,
    payload: &[u8],
    payload_hash: &str,
) -> Result<AttachedPurchaseDocument, PurchaseDocumentError> {
    let id = nanoid_21();
    let uploaded_at = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    require_purchase(&tx, tenant_id, purchase_id)?;

    let existing: Option<String> = tx
        .query_row(
            "SELECT id FROM purchase_documents WHERE tenant_id = ?1 AND purchase_id = ?2 LIMIT 1",
            params![tenant_id, purchase_id],
            |r| r.get(0),
        )
        .optional()?;
    if existing.is_some() {
        return Err(PurchaseDocumentError::Conflict(
            "This purchase already has an attached document",
        ));
    }

    let size_bytes = payload.len();
    let insert_res = tx.execute(
        "INSERT INTO purchase_documents (
            id, tenant_id, purchase_id, file_name, mime_type,
            size_bytes, payload, payload_hash, uploaded_by, created_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            id,
            tenant_id,
            purchase_id,
            file_name,
            mime_type,
            size_bytes as i64,
            payload,
            payload_hash,
            actor_id,
            uploaded_at,
        ],
    );
    if let Err(err) = insert_res {
        if let rusqlite::Error::SqliteFailure(se, _) = &err
            && matches!(
                se.extended_code,
                rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
                    | rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY
            )
        {
            return Err(PurchaseDocumentError::Conflict(
                "This purchase already has an attached document",
            ));
        }
        return Err(err.into());
    }

    let after_val = json!({
        "fileName": file_name,
        "mimeType": mime_type,
        "sizeBytes": size_bytes,
        "payloadHash": payload_hash,
    });
    write_audit_log_in_tx(
        &tx,
        anchor_key,
        &WriteAuditLogArgs {
            tenant_id,
            actor_id,
            action: "purchase.document_attached",
            resource_type: "purchase",
            resource_id: purchase_id,
            before: None,
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            id: None,
            created_at: None,
        },
    )?;

    tx.commit()?;
    Ok(AttachedPurchaseDocument {
        id,
        payload_hash: payload_hash.to_string(),
        size_bytes,
    })
}

pub fn get_purchase_document(
    conn: &Connection,
    tenant_id: &str,
    purchase_id: &str,
) -> Result<PurchaseDocumentPayload, PurchaseDocumentError> {
    require_purchase(conn, tenant_id, purchase_id)?;

    struct DocRow {
        file_name: Option<String>,
        mime_type: String,
        size_bytes: i64,
        payload: Vec<u8>,
        payload_hash: String,
        uploaded_by: String,
        created_at: String,
    }

    let row: Option<DocRow> = conn
        .query_row(
            "SELECT file_name, mime_type, size_bytes, payload, payload_hash, uploaded_by, created_at
             FROM purchase_documents
             WHERE tenant_id = ?1 AND purchase_id = ?2
             LIMIT 1",
            params![tenant_id, purchase_id],
            |r| {
                Ok(DocRow {
                    file_name: r.get(0)?,
                    mime_type: r.get(1)?,
                    size_bytes: r.get(2)?,
                    payload: r.get(3)?,
                    payload_hash: r.get(4)?,
                    uploaded_by: r.get(5)?,
                    created_at: r.get(6)?,
                })
            },
        )
        .optional()?;
    let Some(doc) = row else {
        return Err(PurchaseDocumentError::NotFound(
            "Purchase has no attached document",
        ));
    };

    let actual_hash = hex::encode(Sha256::digest(&doc.payload));
    if actual_hash != doc.payload_hash {
        return Err(PurchaseDocumentError::IntegrityFailed(
            "Attached document failed integrity verification",
        ));
    }

    Ok(PurchaseDocumentPayload {
        file_name: doc.file_name,
        mime_type: doc.mime_type,
        size_bytes: doc.size_bytes,
        document_base64: BASE64_STANDARD.encode(&doc.payload),
        payload_hash: doc.payload_hash,
        uploaded_by: doc.uploaded_by,
        created_at: doc.created_at,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_mime_magic_bytes_and_data_url_stripping() {
        let pdf = b"%PDF-1.7\nhello";
        let encoded = format!(
            "data:application/pdf;base64,{}",
            BASE64_STANDARD.encode(pdf)
        );
        let (decoded, hash) =
            decode_and_verify_purchase_document(&encoded, "application/pdf").unwrap();
        assert_eq!(decoded, pdf);
        assert_eq!(hash.len(), 64);

        let wrong_mime = decode_and_verify_purchase_document(&encoded, "image/png");
        assert!(matches!(
            wrong_mime,
            Err(PurchaseDocumentError::BadRequest(_))
        ));
    }

    #[test]
    fn padding_only_payload_reports_empty_and_non_canonical_padding_decodes() {
        for raw in ["==", "="] {
            let err = decode_and_verify_purchase_document(raw, "application/pdf").unwrap_err();
            assert!(
                matches!(err, PurchaseDocumentError::BadRequest(ref msg) if msg == "Document payload is empty"),
                "expected empty error for {raw}, got {err:?}"
            );
        }
        // "%PDF-1.7" is 8 bytes; verify non-canonical trailing '=' still decodes cleanly.
        let pdf_9 = b"%PDF-1.7\n";
        let unpadded = base64::engine::general_purpose::STANDARD_NO_PAD.encode(pdf_9);
        assert_eq!(unpadded.len() % 4, 0);
        let pdf_7 = b"%PDF-1.";
        let non_canonical = format!(
            "{}=",
            base64::engine::general_purpose::STANDARD_NO_PAD.encode(pdf_7)
        );
        let (decoded, _) =
            decode_and_verify_purchase_document(&non_canonical, "application/pdf").unwrap();
        assert_eq!(decoded, pdf_7);
    }

    #[test]
    fn attach_document_only_maps_unique_constraints_to_conflict() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE purchases (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL);
             CREATE TABLE purchase_documents (
                id TEXT PRIMARY KEY,
                tenant_id TEXT NOT NULL,
                purchase_id TEXT NOT NULL,
                file_name TEXT,
                mime_type TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                payload BLOB NOT NULL,
                payload_hash TEXT NOT NULL,
                uploaded_by TEXT NOT NULL,
                created_at TEXT NOT NULL,
                CHECK (size_bytes < 5)
             );
             CREATE TABLE audit_logs (id TEXT PRIMARY KEY);
             INSERT INTO purchases (id, tenant_id) VALUES ('p1', 't1');",
        )
        .unwrap();
        let err = attach_purchase_document_tx(
            &mut conn,
            None,
            "t1",
            "u1",
            "p1",
            Some("inv.pdf"),
            "application/pdf",
            b"%PDF-1.7",
            "0000",
        )
        .unwrap_err();
        assert!(
            matches!(err, PurchaseDocumentError::Db(_)),
            "CHECK constraint must not be mapped to Conflict, got {err:?}"
        );
    }
}
