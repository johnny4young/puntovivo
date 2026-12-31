//! Upload procedure (`upload.uploadInvoice`).

use pv_db::js_string_len;
use pv_db::upload::{
    INVOICE_OCR_MAX_BASE64_LEN, INVOICE_OCR_MAX_BYTES, TEXTRACT_INVOICE_MIME_TYPES,
    UploadInvoiceArgs, decoded_base64_byte_length, insert_invoice_upload_tx, strip_data_url_prefix,
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::{ProcedureOutcome, ProcedureOutput};

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawUploadInvoiceInput {
    #[serde(default)]
    file_name: Option<String>,
    mime_type: String,
    image_base64: String,
}

pub fn upload_invoice(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_tenant(&state.db, ctx, "upload.uploadInvoice", None) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };
    if !matches!(user.role.as_str(), "manager" | "admin") {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "Only administrators and managers can perform this action",
        )));
    }

    let input: RawUploadInvoiceInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };

    let file_name = match input.file_name {
        Some(raw) => {
            let trimmed = raw.trim().to_string();
            let len = js_string_len(&trimmed);
            if len == 0 || len > 240 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "fileName must be between 1 and 240 characters",
                )));
            }
            Some(trimmed)
        }
        None => None,
    };

    if !TEXTRACT_INVOICE_MIME_TYPES.contains(&input.mime_type.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Unsupported invoice mimeType",
        )));
    }

    let raw_len = js_string_len(&input.image_base64);
    if raw_len == 0 || raw_len > INVOICE_OCR_MAX_BASE64_LEN {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid imageBase64 payload length",
        )));
    }

    let image_base64 = strip_data_url_prefix(&input.image_base64);

    let Some(site_id) = ctx.site_id.as_deref() else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before uploading an invoice",
        )));
    };

    let size_bytes = decoded_base64_byte_length(image_base64);
    if size_bytes > INVOICE_OCR_MAX_BYTES {
        let limit_mb = INVOICE_OCR_MAX_BYTES / (1024 * 1024);
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Invoice document exceeds the {limit_mb} MB limit"),
        )
        .with_error_code("AI_VISION_IMAGE_TOO_LARGE")
        .with_details(json!({
            "sizeBytes": size_bytes,
            "limitBytes": INVOICE_OCR_MAX_BYTES,
        }))));
    }

    let result = state.db.with_immediate_tx(|tx| {
        insert_invoice_upload_tx(
            tx,
            &UploadInvoiceArgs {
                tenant_id,
                site_id,
                user_id: &user.id,
                file_name: file_name.as_deref(),
                mime_type: &input.mime_type,
                image_base64,
                size_bytes,
            },
        )
    });

    match result {
        Ok(dto) => ProcedureOutcome::Handled(
            serde_json::to_value(dto)
                .map(ProcedureOutput::ok)
                .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string())),
        ),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    }
}
