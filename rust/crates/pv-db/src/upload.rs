//! Invoice document upload repository mirroring `packages/server/src/trpc/routers/upload.ts`.

use rusqlite::{Transaction, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::{DbError, nanoid_21, now_iso_utc};

/// 10 MB decoded budget matching `INVOICE_OCR_MAX_BYTES`.
pub const INVOICE_OCR_MAX_BYTES: usize = 10 * 1024 * 1024;

/// Maximum accepted raw string length before stripping a `data:...;base64,` prefix.
pub const INVOICE_OCR_MAX_BASE64_LEN: usize = ((INVOICE_OCR_MAX_BYTES * 14) / 10) + 32 * 1024;

/// Textract-compatible MIME types accepted by `upload.uploadInvoice`.
pub const TEXTRACT_INVOICE_MIME_TYPES: &[&str] = &["image/jpeg", "image/png", "application/pdf"];

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadInvoiceResultDto {
    pub upload_id: String,
    pub size_bytes: usize,
    pub payload_hash: String,
}

pub struct UploadInvoiceArgs<'a> {
    pub tenant_id: &'a str,
    pub site_id: &'a str,
    pub user_id: &'a str,
    pub file_name: Option<&'a str>,
    pub mime_type: &'a str,
    pub image_base64: &'a str,
    pub size_bytes: usize,
}

/// Strips a leading `data:<mime>;base64,` prefix if present, mirroring `/^data:[^;]+;base64,/`.
pub fn strip_data_url_prefix(raw: &str) -> &str {
    let Some(rest) = raw.strip_prefix("data:") else {
        return raw;
    };
    let Some(idx) = rest.find(";base64,") else {
        return raw;
    };
    let mime_part = &rest[..idx];
    if mime_part.is_empty() || mime_part.contains(';') {
        return raw;
    }
    &rest[idx + ";base64,".len()..]
}

/// Mirrors `decodedByteLength` in `trpc/routers/upload.ts`.
pub fn decoded_base64_byte_length(base64: &str) -> usize {
    let stripped = base64.trim_end_matches('=').len();
    (stripped * 3) / 4
}

pub fn insert_invoice_upload_tx(
    tx: &Transaction<'_>,
    args: &UploadInvoiceArgs<'_>,
) -> Result<UploadInvoiceResultDto, DbError> {
    let upload_id = nanoid_21();
    let payload_hash = hex::encode(Sha256::digest(args.image_base64.as_bytes()));
    let created_at = now_iso_utc();

    tx.execute(
        "INSERT INTO invoice_uploads (
            id, tenant_id, site_id, user_id, file_name, mime_type,
            size_bytes, payload_base64, payload_hash, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![
            upload_id,
            args.tenant_id,
            args.site_id,
            args.user_id,
            args.file_name,
            args.mime_type,
            args.size_bytes as i64,
            args.image_base64,
            payload_hash,
            created_at,
        ],
    )?;

    Ok(UploadInvoiceResultDto {
        upload_id,
        size_bytes: args.size_bytes,
        payload_hash,
    })
}
