//! Native Rust tRPC handlers for all 17 `ai.*` procedures:
//! - `ai.settings.{voiceAvailability,get,update}`
//! - `ai.copilot.{setResponseMode,chat}`
//! - `ai.anomalies.{list,snooze}`
//! - `ai.invoiceOcr.{extract,confirm}`
//! - `ai.{usage,usageByBreakdown,extractInvoiceLines,matchInvoiceLines,transcribeAudio,parseCartCommand,completeTest,reconcileBudgetHold}`

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use chrono::{DateTime, SecondsFormat, Utc};
use pv_db::ai::{
    AiBudgetAdmissionOptions, AiBudgetReservation, AiDbError, AiFeatureFlagsPatch, AiProviderId,
    BreakdownScope, ConfirmInvoiceDraftInput, ConfirmOcrLineInput, ConfirmOcrSupplierInput,
    ConfirmOcrTotalsInput, CopilotResponseMode, INVOICE_LINE_SIMILARITY_FLOOR,
    MatchedCartProductDto, MatchedProductSummaryDto, QuotaFeature, RecordAiCallArgs,
    SEMANTIC_SIMILARITY_FLOOR, TokenUsage, WriteAiSettingsPatch, ai_usage_by_breakdown,
    assert_copilot_quotas_for_sites, calculate_cost_usd, confirm_ocr_draft_purchase,
    cosine_similarity, find_invoice_upload, find_provider_id_for_invoice,
    has_explicit_model_pricing, hydrate_cart_products, hydrate_invoice_product_summaries,
    list_ai_usage, list_providers, load_exact_sku_product_ids, load_tenant_product_embeddings,
    normalize_colombian_invoice, project_ai_quotas, project_empty_ai_quotas,
    read_month_cost_summary, reconcile_ai_budget_hold, record_ai_call, require_ai_quota_available,
    reserve_ai_budget, resolve_ai_settings, set_copilot_response_mode_tx, settle_ai_budget,
    transcription_price_per_minute, write_ai_settings,
};
use pv_db::ai_anomalies::{ANALYSIS_WINDOW_DAYS, AnomalyKind, detect_anomalies, snooze_anomaly_tx};
use pv_db::ai_copilot::{
    ALLOWED_TABLES, CopilotChatMessage, CopilotSnapshot, CopilotSqlResultDto, RESULT_ROW_LIMIT,
    build_context_block, build_prompt, build_system_prompt, inject_context_into_messages,
    resolve_copilot_quota_sites, resolve_window,
};
use pv_db::audit::{WriteAuditLogArgs, write_audit_log_in_tx};
use pv_db::js_string_len;
use pv_db::modules::is_module_active_for_tenant;
use pv_db::upload::{
    INVOICE_OCR_MAX_BASE64_LEN, INVOICE_OCR_MAX_BYTES, TEXTRACT_INVOICE_MIME_TYPES,
    decoded_base64_byte_length, strip_data_url_prefix,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::AppState;
use crate::context::{AuthUser, RequestContext, require_tenant};
use crate::error::{TrpcCode, TrpcError};
use crate::procedures::ai_providers::{
    AI_CALL_DEADLINE_SECS, CopilotStepMessage, FileAttachment, InvoiceOcrDto, ProviderCallError,
    ToolResultMessage, assert_single_page_pdf, call_copilot_step, call_embeddings_batch,
    call_openai_transcription, call_structured_json, call_text_completion,
    call_textract_analyze_expense, clear_ollama_tags_cache, has_usable_remote_usage,
    is_provider_configured, resolve_textract_price_config, verify_provider_model,
};
use crate::procedures::{ProcedureOutcome, ProcedureOutput, deserialize_non_null_option};

const INVOICE_OCR_MIME_TYPES: &[&str] =
    &["image/jpeg", "image/png", "image/webp", "application/pdf"];

const VOICE_TRANSCRIBE_MIME_TYPES: &[&str] = &[
    "audio/webm",
    "audio/mp4",
    "audio/mpeg",
    "audio/wav",
    "audio/m4a",
    "audio/ogg",
    "audio/x-m4a",
];

const VOICE_TRANSCRIBE_MAX_BYTES: usize = 10 * 1024 * 1024;
const VOICE_TRANSCRIBE_MAX_BASE64_LEN: usize = ((VOICE_TRANSCRIBE_MAX_BYTES * 14) / 10) + 32 * 1024;
const VOICE_CART_COMMAND_MAX_TRANSCRIPT_CHARS: usize = 1_000;
const COPILOT_SQL_STEP_TIMEOUT_SECS: u64 = 5;

fn settle_completion(
    db: &pv_db::DbPool,
    reservation: &AiBudgetReservation,
    audit: &RecordAiCallArgs<'_>,
    uncertain_remote_cost: bool,
) -> Result<String, TrpcError> {
    settle_ai_budget(db, reservation, audit, uncertain_remote_cost).map_err(|_| {
        tracing::error!(
            tenant_id = %reservation.tenant_id,
            reservation_id = %reservation.id,
            "AI budget settlement failed"
        );
        TrpcError::new(TrpcCode::BadGateway, "AI call could not be recorded")
            .with_error_code("AI_PROVIDER_ERROR")
    })
}

// Once a tenant budget hold is reserved, detach the provider + settlement work
// from the HTTP request future so client disconnects cannot strand `pending`
// rows for the full orphan-recovery TTL.
async fn run_detached_reserved<T, F>(fut: F) -> Result<T, TrpcError>
where
    T: Send + 'static,
    F: std::future::Future<Output = Result<T, TrpcError>> + Send + 'static,
{
    tokio::spawn(fut).await.unwrap_or_else(|_| {
        Err(
            TrpcError::new(TrpcCode::BadGateway, "AI provider call failed")
                .with_error_code("AI_PROVIDER_ERROR"),
        )
    })
}

async fn run_copilot_sql_bounded(
    snapshot: Arc<Mutex<CopilotSnapshot>>,
    query: String,
    timeout: Duration,
) -> Result<CopilotSqlResultDto, AiDbError> {
    let interrupt = {
        let guard = snapshot
            .lock()
            .map_err(|_| AiDbError::bad_request("Analytics SQL failed"))?;
        guard.interrupt_handle()
    };
    let mut handle = tokio::task::spawn_blocking(move || {
        let guard = snapshot
            .lock()
            .map_err(|_| AiDbError::bad_request("Analytics SQL failed"))?;
        guard.execute_model_query(&query)
    });
    match tokio::time::timeout(timeout, &mut handle).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err(AiDbError::bad_request("Analytics SQL failed")),
        Err(_) => {
            interrupt.interrupt();
            let _ = handle.await;
            Err(AiDbError::bad_request_code(
                "AI_COPILOT_SQL_REJECTED",
                "Analytics SQL timed out; narrow the analytics question",
                None,
            ))
        }
    }
}

const EXTRACT_INVOICE_SYSTEM_PROMPT: &str = "You extract structured purchase-invoice data for a Latin American retail point of sale. \
     Read the supplied invoice photograph carefully. Return every line item you can read with confidence. \
     Latin American number formatting matters: COP, CLP, ARS, PYG and similar zero-decimal currencies \
     print prices with a DOT (or space) as the thousand separator and no fractional part — \"1.950\" means \
     one thousand nine hundred fifty pesos, NOT one point nine five. \
     In MXN, PEN, and USD the dot is a decimal mark. When the currency printed on the change is COP/CLP/\
     ARS/PYG, treat every dot/comma inside numeric prices as a thousand separator and return the integer \
     value of the price in the local minor unit. \
     Preserve all output values as plain numbers (no thousand separators in the output, dot as decimal). \
     Use null for any field you cannot read with confidence rather than guessing.";

const EXTRACT_INVOICE_USER_PROMPT: &str = "Extract the supplier metadata and the full line-item list from this purchase invoice photo. \
     Return the result strictly matching the provided JSON schema.";

const VOICE_CART_SYSTEM_PROMPT: &str = "Eres un asistente que interpreta órdenes habladas por un cajero o mesero de un punto de venta en español o inglés. \
     Extrae SOLO las acciones de tipo \"agregar producto al carrito\" y la cantidad. \
     Devuelve null en `quantity` si el cashier no la menciona. \
     Cuando el cashier mencione un modificador libre del producto (por ejemplo \"sin queso\", \"extra picante\", \"sin azúcar\", \"no cheese\"), \
     guárdalo verbatim en el campo `note` del item correspondiente. Devuelve null en `note` cuando no haya modificador. \
     NO inventes productos, cantidades ni modificadores. Si el cashier dice algo que no es una orden de agregar \
     (por ejemplo \"buenos días\"), devuelve items=[] y un mensaje claro en `reason`. \
     Ejemplos: \"agrega dos cocas y un pan\" => items=[{productHint:\"coca cola\", quantity:2, note:null},{productHint:\"pan\", quantity:1, note:null}], confidence:\"high\". \
     \"agrega coca cola\" => items=[{productHint:\"coca cola\", quantity:null, note:null}], confidence:\"high\". \
     \"agrega una hamburguesa sin queso\" => items=[{productHint:\"hamburguesa\", quantity:1, note:\"sin queso\"}], confidence:\"high\". \
     \"add two cokes and one burger no cheese\" => items=[{productHint:\"coke\", quantity:2, note:null},{productHint:\"burger\", quantity:1, note:\"no cheese\"}], confidence:\"high\". \
     \"hola buenos días\" => items=[], reason:\"No identifiqué productos\", confidence:\"low\".";

const VOICE_CART_USER_PROMPT_PREFIX: &str = "Interpreta esta orden hablada por un cajero y devuelve el resultado en el formato JSON definido por el esquema. Transcripción: ";

// ============================================================================
// Shared Error Mapping & Auth/Module Guards
// ============================================================================

fn map_ai_err(err: AiDbError) -> TrpcError {
    match err {
        AiDbError::BadRequest {
            error_code,
            message,
            details,
        } => {
            let mut e = TrpcError::new(TrpcCode::BadRequest, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            if let Some(d) = details {
                e = e.with_details(d);
            }
            e
        }
        AiDbError::NotFound {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::NotFound, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        AiDbError::Conflict {
            error_code,
            message,
        } => {
            let mut e = TrpcError::new(TrpcCode::Conflict, message);
            if let Some(code) = error_code {
                e = e.with_error_code(code);
            }
            e
        }
        AiDbError::TooManyRequests {
            error_code,
            message,
            details,
        } => TrpcError::new(TrpcCode::TooManyRequests, message)
            .with_error_code(error_code)
            .with_details(details),
        AiDbError::BadGateway {
            error_code,
            message,
        } => TrpcError::new(TrpcCode::BadGateway, message).with_error_code(error_code),
        AiDbError::Db(e) => TrpcError::from(e),
    }
}

#[derive(Clone, Copy)]
enum RoleGate {
    Admin,
    ManagerOrAdmin,
    CashierManagerOrAdmin,
}

fn require_role_and_module(
    state: &AppState,
    ctx: &RequestContext,
    procedure: &str,
    role_gate: RoleGate,
    module_id: Option<&'static str>,
) -> Result<(AuthUser, String), TrpcError> {
    let (user, tenant_id) = require_tenant(&state.db, ctx, procedure, None)?;
    match role_gate {
        RoleGate::Admin => {
            if user.role != "admin" {
                return Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "Only administrators can perform this action",
                ));
            }
        }
        RoleGate::ManagerOrAdmin => {
            if !matches!(user.role.as_str(), "admin" | "manager") {
                return Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "Only administrators and managers can perform this action",
                ));
            }
        }
        RoleGate::CashierManagerOrAdmin => {
            if !matches!(user.role.as_str(), "admin" | "manager" | "cashier") {
                return Err(TrpcError::new(
                    TrpcCode::Forbidden,
                    "Only cashiers, managers, and administrators can perform this action",
                ));
            }
        }
    }

    if let Some(mid) = module_id {
        let active = state
            .db
            .with_conn(|conn| is_module_active_for_tenant(conn, tenant_id, mid))?;
        if !active {
            return Err(TrpcError::new(
                TrpcCode::Forbidden,
                format!("Module '{mid}' is not activated for this tenant"),
            )
            .with_error_code("MODULE_NOT_ACTIVATED")
            .with_details(json!({ "moduleId": mid })));
        }
    }

    Ok((user.clone(), tenant_id.to_string()))
}

fn parse_rfc3339_utc(raw: &str, field: &str) -> Result<DateTime<Utc>, TrpcError> {
    DateTime::parse_from_rfc3339(raw)
        .map(|dt| dt.with_timezone(&Utc))
        .map_err(|_| {
            TrpcError::new(TrpcCode::BadRequest, format!("Invalid {field} datetime"))
                .with_zod_field_error(field, "Invalid datetime")
        })
}

fn ok_json<T: Serialize>(value: T) -> ProcedureOutcome {
    ProcedureOutcome::Handled(
        serde_json::to_value(value)
            .map(ProcedureOutput::ok)
            .map_err(|e| TrpcError::new(TrpcCode::InternalServerError, e.to_string())),
    )
}

// ============================================================================
// 1. ai.settings.voiceAvailability
// ============================================================================

pub async fn settings_voice_availability(
    state: &AppState,
    ctx: &RequestContext,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.settings.voiceAvailability",
        RoleGate::CashierManagerOrAdmin,
        Some("semantic-search"),
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let now = Utc::now();
    let settings = match state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, &tenant_id, now))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    ok_json(json!({ "enabled": settings.enabled }))
}

// ============================================================================
// 2. ai.settings.get
// ============================================================================

pub async fn settings_get(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.settings.get",
        RoleGate::ManagerOrAdmin,
        None,
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let now = Utc::now();
    let loaded = state.db.with_conn(|conn| {
        let settings = resolve_ai_settings(conn, &tenant_id, now)?;
        let cost = read_month_cost_summary(conn, &tenant_id, now)?;
        let quotas = match ctx.site_id.as_deref() {
            Some(sid) => project_ai_quotas(conn, &tenant_id, sid, now)?,
            None => project_empty_ai_quotas(now),
        };
        Ok::<_, pv_db::DbError>((settings, cost, quotas))
    });
    let (settings, cost_summary, quotas) = match loaded {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    let provider = settings.effective_provider();
    let effective_model_id = settings.effective_model_id();

    ok_json(json!({
        "enabled": settings.enabled,
        "monthlyBudgetUsd": settings.monthly_budget_usd,
        "providerId": provider.as_str(),
        "modelId": settings.model_id,
        "defaultModelId": provider.default_model_id(),
        "effectiveModelId": effective_model_id,
        "modelMigratedFrom": settings.model_migrated_from,
        "providerConfigured": is_provider_configured(provider),
        "currentMonthSpendUsd": cost_summary.known_spend_usd,
        "currentMonthUnknownCostCalls": cost_summary.unknown_cost_calls,
        "availableProviders": list_providers(now),
        "transcriptionAvailable": provider.supports_transcription(),
        "features": settings.features,
        "quotas": quotas,
    }))
}

// ============================================================================
// 3. ai.settings.update
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCopilotFlagPatch {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAnomaliesFlagPatch {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    alert_severity_threshold: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawSemanticFlagPatch {
    enabled: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInvoiceOcrFlagPatch {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    enabled: Option<bool>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    provider: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawPrivacyFlagPatch {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    model_location: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawFeaturesPatch {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    copilot: Option<RawCopilotFlagPatch>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    anomalies: Option<RawAnomaliesFlagPatch>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    semantic_search: Option<RawSemanticFlagPatch>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    invoice_ocr: Option<RawInvoiceOcrFlagPatch>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    privacy: Option<RawPrivacyFlagPatch>,
}

pub async fn settings_update(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_role_and_module(state, ctx, "ai.settings.update", RoleGate::Admin, None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let obj = match raw_input {
        Some(Value::Object(m)) => m,
        _ => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid AI settings input",
            )));
        }
    };

    let mut patch = WriteAiSettingsPatch::default();

    if let Some(v) = obj.get("enabled") {
        match v.as_bool() {
            Some(b) => patch.enabled = Some(b),
            None => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "enabled must be a boolean",
                )));
            }
        }
    }

    if let Some(v) = obj.get("monthlyBudgetUsd") {
        match v.as_f64() {
            Some(n) if n.is_finite() && (0.0..=100_000.0).contains(&n) => {
                patch.monthly_budget_usd = Some(n);
            }
            _ => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "monthlyBudgetUsd must be between 0 and 100000",
                )));
            }
        }
    }

    if let Some(v) = obj.get("providerId") {
        if v.is_null() {
            patch.provider_id = Some(None);
        } else if let Some(s) = v.as_str().and_then(AiProviderId::from_str_opt) {
            patch.provider_id = Some(Some(s));
        } else {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "providerId must be 'anthropic', 'openai', 'ollama', or null",
            )));
        }
    }

    if let Some(v) = obj.get("modelId") {
        if v.is_null() {
            patch.model_id = Some(None);
        } else if let Some(s) = v.as_str() {
            let len = js_string_len(s);
            if len == 0 || len > 120 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "modelId must be between 1 and 120 characters",
                )));
            }
            patch.model_id = Some(Some(s.to_string()));
        } else {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "modelId must be a string or null",
            )));
        }
    }

    if let Some(fv) = obj.get("features") {
        let parsed: RawFeaturesPatch = match serde_json::from_value(fv.clone()) {
            Ok(p) => p,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid features patch: {e}"),
                )));
            }
        };
        let mut fp = AiFeatureFlagsPatch::default();
        if let Some(c) = parsed.copilot {
            fp.copilot_enabled = Some(c.enabled);
        }
        if let Some(a) = parsed.anomalies {
            fp.anomalies_enabled = a.enabled;
            if let Some(ref t) = a.alert_severity_threshold {
                if !matches!(t.as_str(), "media" | "alta") {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "alertSeverityThreshold must be 'media' or 'alta'",
                    )));
                }
                fp.anomalies_alert_severity_threshold = Some(t.clone());
            }
        }
        if let Some(s) = parsed.semantic_search {
            fp.semantic_search_enabled = Some(s.enabled);
        }
        if let Some(o) = parsed.invoice_ocr {
            fp.invoice_ocr_enabled = o.enabled;
            if let Some(ref p) = o.provider {
                if !matches!(p.as_str(), "textract" | "docai" | "azure") {
                    return ProcedureOutcome::Handled(Err(TrpcError::new(
                        TrpcCode::BadRequest,
                        "invoiceOcr.provider must be 'textract', 'docai', or 'azure'",
                    )));
                }
                fp.invoice_ocr_provider = Some(p.clone());
            }
        }
        if let Some(p) = parsed.privacy
            && let Some(ref loc) = p.model_location
        {
            if !matches!(loc.as_str(), "us" | "on-prem") {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "privacy.modelLocation must be 'us' or 'on-prem'",
                )));
            }
            fp.privacy_model_location = Some(loc.clone());
        }
        patch.features = Some(fp);
    }

    let now = Utc::now();
    let res = state
        .db
        .with_conn(|conn| write_ai_settings(conn, &tenant_id, &patch, now));
    match res {
        Ok(next) => {
            if next.provider_id == Some(AiProviderId::Ollama) {
                clear_ollama_tags_cache();
            }
            ok_json(json!({ "ok": true }))
        }
        Err(e) => ProcedureOutcome::Handled(Err(map_ai_err(e))),
    }
}

// ============================================================================
// 4. ai.copilot.setResponseMode
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCopilotResponseModeInput {
    response_mode: CopilotResponseMode,
}

pub async fn copilot_set_response_mode(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.copilot.setResponseMode",
        RoleGate::Admin,
        None,
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let input: RawCopilotResponseModeInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };

    let res = state.db.with_immediate_tx(|tx| {
        set_copilot_response_mode_tx(
            tx,
            state.audit_anchor.as_ref(),
            &tenant_id,
            &user.id,
            input.response_mode,
        )
    });
    match res {
        Ok(dto) => ok_json(dto),
        Err(e) => ProcedureOutcome::Handled(Err(map_ai_err(e))),
    }
}

// ============================================================================
// 5. ai.copilot.chat
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCopilotContextInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    from: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    to: Option<String>,
    #[serde(default)]
    site_id: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawCopilotChatInput {
    messages: Vec<CopilotChatMessage>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    context: Option<RawCopilotContextInput>,
}

pub async fn copilot_chat(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.copilot.chat",
        RoleGate::ManagerOrAdmin,
        Some("copilot"),
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let mut input: RawCopilotChatInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };

    if input.messages.is_empty() || input.messages.len() > 20 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "messages must contain between 1 and 20 messages",
        )));
    }
    for msg in &mut input.messages {
        if msg.role != "user" && msg.role != "assistant" {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "message role must be 'user' or 'assistant'",
            )));
        }
        msg.content = msg.content.trim().to_string();
        let len = js_string_len(&msg.content);
        if len == 0 || len > 4_000 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "message content must be between 1 and 4000 characters",
            )));
        }
    }
    if let Some(ref c) = input.context {
        if let Some(ref f) = c.from
            && let Err(e) = parse_rfc3339_utc(f, "from")
        {
            return ProcedureOutcome::Handled(Err(e));
        }
        if let Some(ref t) = c.to
            && let Err(e) = parse_rfc3339_utc(t, "to")
        {
            return ProcedureOutcome::Handled(Err(e));
        }
        if let Some(ref sid) = c.site_id
            && sid.is_empty()
        {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "context.siteId must not be empty",
            )));
        }
    }

    let now = Utc::now();
    let settings = match state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, &tenant_id, now))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };
    if !settings.enabled || !settings.features.copilot.enabled {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Co-pilot is disabled for this tenant",
        )
        .with_error_code("AI_DISABLED")));
    }

    let requested_body_site = input.context.as_ref().and_then(|c| c.site_id.as_deref());
    let scope_site_id = requested_body_site.or(ctx.paired_site_id.as_deref());
    if let (Some(paired), Some(req_site)) = (ctx.paired_site_id.as_deref(), scope_site_id)
        && req_site != paired
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::Forbidden,
            "This terminal is paired to a different site and cannot operate on the requested site",
        )
        .with_error_code("DEVICE_PAIRED_SITE_MISMATCH")));
    }

    let quota_site_ids = match state
        .db
        .with_conn(|conn| resolve_copilot_quota_sites(conn, &tenant_id, scope_site_id))
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(map_ai_err(e))),
    };
    if let Err(e) = state
        .db
        .with_conn(|conn| assert_copilot_quotas_for_sites(conn, &tenant_id, &quota_site_ids, now))
    {
        return ProcedureOutcome::Handled(Err(map_ai_err(e)));
    }

    let window = match resolve_window(
        input.context.as_ref().and_then(|c| c.from.as_deref()),
        input.context.as_ref().and_then(|c| c.to.as_deref()),
        now,
    ) {
        Ok(w) => w,
        Err(e) => return ProcedureOutcome::Handled(Err(map_ai_err(e))),
    };

    let provider = settings.effective_provider();
    if !is_provider_configured(provider) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!(
                "Provider {} is not configured (set the API key env var)",
                provider.as_str()
            ),
        )
        .with_error_code("AI_PROVIDER_ERROR")));
    }
    if settings.monthly_budget_usd <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI monthly budget is zero",
        )
        .with_error_code("AI_BUDGET_EXCEEDED")));
    }

    let model_id = settings.effective_model_id();
    let response_mode = settings.features.copilot.response_mode;
    let prompt_site_id = requested_body_site.or(ctx.site_id.as_deref());
    let audit_site_id = requested_body_site;
    let started_at = Utc::now().timestamp_millis();

    if let Err(err) = verify_provider_model(provider, &model_id).await {
        let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
        let err_code = err.error_code("AI_PROVIDER_ERROR");
        let _ = state.db.with_conn(|conn| {
            record_ai_call(
                conn,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id,
                    site_id: audit_site_id,
                    scope_site_ids: audit_site_id.is_none().then_some(&quota_site_ids),
                    user_id: Some(&user.id),
                    feature: "copilot",
                    response_mode: Some(response_mode.as_str()),
                    provider_id: provider.as_str(),
                    model_id: &model_id,
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd: 0.0,
                    cost_state: "not_incurred",
                    duration_ms,
                    error_code: Some(err_code),
                    created_at: None,
                },
            )
        });
        return ProcedureOutcome::Handled(Err(err.to_domain_trpc_error().unwrap_or_else(|| {
            TrpcError::new(TrpcCode::BadGateway, "AI provider call failed")
                .with_error_code("AI_PROVIDER_ERROR")
        })));
    }

    let snapshot = match state.db.with_conn(|conn| {
        CopilotSnapshot::build(
            conn,
            &tenant_id,
            window.clone(),
            requested_body_site,
            Some(&quota_site_ids),
        )
    }) {
        Ok(s) => s,
        Err(e) => {
            let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
            let trpc_err = map_ai_err(e);
            let err_code = trpc_err
                .error_code
                .as_deref()
                .unwrap_or("AI_PROVIDER_ERROR");
            let _ = state.db.with_conn(|conn| {
                record_ai_call(
                    conn,
                    &RecordAiCallArgs {
                        id: None,
                        tenant_id: &tenant_id,
                        site_id: audit_site_id,
                        scope_site_ids: audit_site_id.is_none().then_some(&quota_site_ids),
                        user_id: Some(&user.id),
                        feature: "copilot",
                        response_mode: Some(response_mode.as_str()),
                        provider_id: provider.as_str(),
                        model_id: &model_id,
                        input_tokens: 0,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        cost_usd: 0.0,
                        cost_state: "not_incurred",
                        duration_ms,
                        error_code: Some(err_code),
                        created_at: None,
                    },
                )
            });
            return ProcedureOutcome::Handled(Err(trpc_err));
        }
    };

    let redacted_messages: Vec<CopilotChatMessage> = input
        .messages
        .iter()
        .map(|m| CopilotChatMessage {
            role: m.role.clone(),
            content: snapshot.redact(&m.content),
        })
        .collect();
    let context_block = build_context_block(&window, prompt_site_id);
    let messages_with_ctx = inject_context_into_messages(&redacted_messages, &context_block);
    let initial_prompt = build_prompt(&messages_with_ctx);
    let system_prompt = build_system_prompt(response_mode);

    let reservation = match reserve_ai_budget(
        &state.db,
        &tenant_id,
        now,
        &AiBudgetAdmissionOptions {
            copilot_site_ids: Some(&quota_site_ids),
            invoice_ocr_site_id: None,
            minimum_known_cost_usd: 0.0,
        },
    ) {
        Ok(r) => r,
        Err(e) => return ProcedureOutcome::Handled(Err(map_ai_err(e))),
    };

    let db = state.db.clone();
    let tenant_id_owned = tenant_id.clone();
    let audit_site_id_owned = audit_site_id.map(ToString::to_string);
    let prompt_site_id_owned = prompt_site_id.map(ToString::to_string);
    let user_id_owned = user.id.clone();
    let snapshot_arc = Arc::new(Mutex::new(snapshot));

    let payload = match run_detached_reserved(async move {
        let total_deadline =
            tokio::time::Instant::now() + Duration::from_secs(AI_CALL_DEADLINE_SECS);
        let mut history = vec![CopilotStepMessage::User(initial_prompt)];
        let mut step_usages: Vec<TokenUsage> = Vec::new();
        let mut sql_results: Vec<CopilotSqlResultDto> = Vec::new();
        let mut sql_attempts: usize = 0;
        let mut sql_over_limit = false;
        let mut sql_rejected = false;
        let mut usage_invalid = false;

        for completed_calls in 0..5usize {
            let remaining = total_deadline.saturating_duration_since(tokio::time::Instant::now());
            let step_out = match call_copilot_step(
                provider,
                &model_id,
                &system_prompt,
                &history,
                700,
                remaining,
            )
            .await
            {
                Ok(out) => out,
                Err(err) => {
                    let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
                    let cloud_refused = err.is_ollama_cloud_refusal();
                    let not_incurred = completed_calls == 0 && err.is_definitive_rejection();
                    let uncertain = provider != AiProviderId::Ollama && !not_incurred;
                    let cost_state = if cloud_refused && completed_calls == 0 {
                        "not_incurred"
                    } else if provider == AiProviderId::Ollama {
                        "local_zero"
                    } else if not_incurred {
                        "not_incurred"
                    } else {
                        "unknown"
                    };
                    let err_code = err.error_code("AI_PROVIDER_ERROR");
                    settle_completion(
                        &db,
                        &reservation,
                        &RecordAiCallArgs {
                            id: None,
                            tenant_id: &tenant_id_owned,
                            site_id: audit_site_id_owned.as_deref(),
                            scope_site_ids: audit_site_id_owned
                                .is_none()
                                .then_some(&quota_site_ids),
                            user_id: Some(&user_id_owned),
                            feature: "copilot",
                            response_mode: Some(response_mode.as_str()),
                            provider_id: provider.as_str(),
                            model_id: &model_id,
                            input_tokens: 0,
                            output_tokens: 0,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            cost_usd: 0.0,
                            cost_state,
                            duration_ms,
                            error_code: Some(err_code),
                            created_at: None,
                        },
                        uncertain,
                    )?;
                    return Err(err.to_domain_trpc_error().unwrap_or_else(|| {
                        TrpcError::new(TrpcCode::BadGateway, "AI provider call failed")
                            .with_error_code("AI_PROVIDER_ERROR")
                    }));
                }
            };

            if provider != AiProviderId::Ollama && !has_usable_remote_usage(step_out.usage.as_ref())
            {
                usage_invalid = true;
                break;
            }
            step_usages.push(step_out.usage.unwrap_or_default());

            if step_out.tool_calls.is_empty() {
                break;
            }

            let mut called_sql_tool = false;
            let mut tool_results = Vec::new();
            for tc in &step_out.tool_calls {
                let output_json = match tc.name.as_str() {
                    "getCurrentSiteContext" => json!({
                        "siteId": prompt_site_id_owned.as_deref(),
                        "window": window,
                        "allowedTables": ALLOWED_TABLES,
                        "resultRowLimit": RESULT_ROW_LIMIT,
                    })
                    .to_string(),
                    "runReadOnlySQL" => {
                        called_sql_tool = true;
                        sql_attempts += 1;
                        if sql_attempts > 5 {
                            sql_over_limit = true;
                            json!({ "error": "At most five analytics queries are supported per response" })
                                .to_string()
                        } else {
                            let query = tc
                                .arguments
                                .get("query")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let sql_timeout = Duration::from_secs(COPILOT_SQL_STEP_TIMEOUT_SECS)
                                .min(
                                    total_deadline
                                        .saturating_duration_since(tokio::time::Instant::now())
                                        .max(Duration::from_millis(100)),
                                );
                            match run_copilot_sql_bounded(
                                Arc::clone(&snapshot_arc),
                                query,
                                sql_timeout,
                            )
                            .await
                            {
                                Ok(res) => {
                                    let serialized = serde_json::to_string(&res)
                                        .unwrap_or_else(|_| "{}".to_string());
                                    sql_results.push(res);
                                    serialized
                                }
                                Err(e) => {
                                    sql_rejected = true;
                                    let msg = match e {
                                        AiDbError::BadRequest { message, .. } => message,
                                        _ => "Analytics SQL rejected".to_string(),
                                    };
                                    json!({ "error": msg }).to_string()
                                }
                            }
                        }
                    }
                    other => json!({ "error": format!("Unknown tool {other}") }).to_string(),
                };
                tool_results.push(ToolResultMessage {
                    tool_call_id: tc.id.clone(),
                    name: tc.name.clone(),
                    output_json,
                });
            }

            history.push(CopilotStepMessage::Assistant {
                text: (!step_out.text.is_empty()).then_some(step_out.text),
                tool_calls: step_out.tool_calls,
            });
            history.push(CopilotStepMessage::ToolResults(tool_results));

            if response_mode == CopilotResponseMode::Verified && called_sql_tool {
                break;
            }
        }

        let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
        let total_input: i64 = step_usages.iter().map(|u| u.input_tokens).sum();
        let total_output: i64 = step_usages.iter().map(|u| u.output_tokens).sum();
        let total_cache_read: i64 = step_usages.iter().map(|u| u.cache_read_tokens).sum();
        let total_cache_write: i64 = step_usages.iter().map(|u| u.cache_write_tokens).sum();

        if usage_invalid {
            settle_completion(
                &db,
                &reservation,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id_owned,
                    site_id: audit_site_id_owned.as_deref(),
                    scope_site_ids: audit_site_id_owned.is_none().then_some(&quota_site_ids),
                    user_id: Some(&user_id_owned),
                    feature: "copilot",
                    response_mode: Some(response_mode.as_str()),
                    provider_id: provider.as_str(),
                    model_id: &model_id,
                    input_tokens: total_input,
                    output_tokens: total_output,
                    cache_read_tokens: total_cache_read,
                    cache_write_tokens: total_cache_write,
                    cost_usd: 0.0,
                    cost_state: "unknown",
                    duration_ms,
                    error_code: Some("AI_PROVIDER_ERROR"),
                    created_at: None,
                },
                true,
            )?;
            return Err(TrpcError::new(
                TrpcCode::BadGateway,
                "Co-pilot provider returned no billable usage",
            )
            .with_error_code("AI_PROVIDER_ERROR"));
        }

        let cost_usd: f64 = step_usages
            .iter()
            .map(|u| calculate_cost_usd(provider, &model_id, *u))
            .sum();
        let cost_state = if provider == AiProviderId::Ollama {
            "local_zero"
        } else {
            "estimated"
        };

        if sql_over_limit {
            settle_completion(
                &db,
                &reservation,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id_owned,
                    site_id: audit_site_id_owned.as_deref(),
                    scope_site_ids: audit_site_id_owned.is_none().then_some(&quota_site_ids),
                    user_id: Some(&user_id_owned),
                    feature: "copilot",
                    response_mode: Some(response_mode.as_str()),
                    provider_id: provider.as_str(),
                    model_id: &model_id,
                    input_tokens: total_input,
                    output_tokens: total_output,
                    cache_read_tokens: total_cache_read,
                    cache_write_tokens: total_cache_write,
                    cost_usd,
                    cost_state,
                    duration_ms,
                    error_code: Some("AI_COPILOT_SQL_REJECTED"),
                    created_at: None,
                },
                false,
            )?;
            return Err(TrpcError::new(
                TrpcCode::BadRequest,
                "The request needs too many queries; narrow the analytics question",
            )
            .with_error_code("AI_COPILOT_SQL_REJECTED"));
        }

        let Some(last_sql) = sql_results.last().cloned() else {
            let (code, err_code, msg) = if sql_rejected {
                (
                    TrpcCode::BadRequest,
                    "AI_COPILOT_SQL_REJECTED",
                    "Copilot analytics SQL was rejected; narrow the analytics question",
                )
            } else {
                (
                    TrpcCode::BadGateway,
                    "AI_PROVIDER_ERROR",
                    "Copilot requires a validated SQL result",
                )
            };
            settle_completion(
                &db,
                &reservation,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id_owned,
                    site_id: audit_site_id_owned.as_deref(),
                    scope_site_ids: audit_site_id_owned.is_none().then_some(&quota_site_ids),
                    user_id: Some(&user_id_owned),
                    feature: "copilot",
                    response_mode: Some(response_mode.as_str()),
                    provider_id: provider.as_str(),
                    model_id: &model_id,
                    input_tokens: total_input,
                    output_tokens: total_output,
                    cache_read_tokens: total_cache_read,
                    cache_write_tokens: total_cache_write,
                    cost_usd,
                    cost_state,
                    duration_ms,
                    error_code: Some(err_code),
                    created_at: None,
                },
                false,
            )?;
            return Err(TrpcError::new(code, msg).with_error_code(err_code));
        };

        let audit_log_id = settle_completion(
            &db,
            &reservation,
            &RecordAiCallArgs {
                id: None,
                tenant_id: &tenant_id_owned,
                site_id: audit_site_id_owned.as_deref(),
                scope_site_ids: audit_site_id_owned.is_none().then_some(&quota_site_ids),
                user_id: Some(&user_id_owned),
                feature: "copilot",
                response_mode: Some(response_mode.as_str()),
                provider_id: provider.as_str(),
                model_id: &model_id,
                input_tokens: total_input,
                output_tokens: total_output,
                cache_read_tokens: total_cache_read,
                cache_write_tokens: total_cache_write,
                cost_usd,
                cost_state,
                duration_ms,
                error_code: None,
                created_at: None,
            },
            false,
        )?;

        Ok(json!({
            "sql": last_sql.sql,
            "columns": last_sql.columns,
            "rows": last_sql.rows,
            "rowCount": last_sql.row_count,
            "truncated": last_sql.truncated,
            "chart": last_sql.chart,
            "window": last_sql.window,
            "answer": "",
            "queries": sql_results,
            "responseMode": response_mode.as_str(),
            "costUsd": cost_usd,
            "durationMs": duration_ms,
            "provider": provider.as_str(),
            "model": model_id,
            "auditLogId": audit_log_id,
        }))
    })
    .await
    {
        Ok(p) => p,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    ok_json(payload)
}

// ============================================================================
// 6. ai.anomalies.list
// ============================================================================

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAnomalyListInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    from: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    to: Option<String>,
}

pub async fn anomalies_list(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.anomalies.list",
        RoleGate::ManagerOrAdmin,
        Some("anomaly-detection"),
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let input: RawAnomalyListInput = match raw_input {
        None | Some(Value::Null) => RawAnomalyListInput::default(),
        Some(val) => match serde_json::from_value(val) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        },
    };

    let from_dt = match input.from.as_deref() {
        Some(raw) => match parse_rfc3339_utc(raw, "from") {
            Ok(dt) => Some(dt),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };
    let to_dt = match input.to.as_deref() {
        Some(raw) => match parse_rfc3339_utc(raw, "to") {
            Ok(dt) => Some(dt),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };

    let now = Utc::now();
    let computed_at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let settings = match state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, &tenant_id, now))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    if !settings.enabled || !settings.features.anomalies.enabled {
        return ok_json(json!({
            "enabled": false,
            "alerts": [],
            "totalCount": 0,
            "severityCounts": { "medium": 0, "high": 0 },
            "kindCounts": {
                "ticketsPerHourSpike": 0,
                "voidRate": 0,
                "refundAmount": 0,
                "noSaleSessions": 0
            },
            "computedAt": computed_at,
        }));
    }

    let resolved_to = to_dt.unwrap_or(now);
    let resolved_from =
        from_dt.unwrap_or_else(|| resolved_to - chrono::Duration::days(ANALYSIS_WINDOW_DAYS));
    if resolved_from > resolved_to {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "from must be earlier than or equal to to",
        )));
    }

    let result = match detect_anomalies(
        &state.db,
        state.audit_anchor.as_ref(),
        &tenant_id,
        resolved_from,
        resolved_to,
        ctx.paired_site_id.as_deref(),
        now,
    ) {
        Ok(r) => r,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    ok_json(json!({
        "enabled": true,
        "alerts": result.alerts,
        "totalCount": result.total_count,
        "severityCounts": result.severity_counts,
        "kindCounts": result.kind_counts,
        "computedAt": computed_at,
    }))
}

// ============================================================================
// 7. ai.anomalies.snooze
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAnomalySnoozeInput {
    kind: AnomalyKind,
    cashier_id: Option<String>,
    #[serde(default)]
    evidence_ref: Option<String>,
    duration_days: i64,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    reason: Option<String>,
}

pub async fn anomalies_snooze(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.anomalies.snooze",
        RoleGate::ManagerOrAdmin,
        Some("anomaly-detection"),
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let raw_obj = match raw_input {
        Some(Value::Object(ref m)) if m.contains_key("cashierId") => raw_input.unwrap(),
        _ => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid snooze input: cashierId is required",
            )));
        }
    };
    let input: RawAnomalySnoozeInput = match serde_json::from_value(raw_obj) {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };

    if !(1..=90).contains(&input.duration_days) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "durationDays must be between 1 and 90",
        )));
    }
    if let Some(ref cid) = input.cashier_id
        && cid.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "cashierId must not be empty",
        )));
    }
    if let Some(ref ev) = input.evidence_ref
        && ev.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "evidenceRef must not be empty",
        )));
    }
    let trimmed_reason = match input.reason {
        Some(r) => {
            let t = r.trim().to_string();
            let len = js_string_len(&t);
            if len == 0 || len > 500 {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    "reason must be between 1 and 500 characters",
                )));
            }
            Some(t)
        }
        None => None,
    };

    let now = Utc::now();
    let settings = match state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, &tenant_id, now))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };
    if !settings.enabled || !settings.features.anomalies.enabled {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI anomaly detection is disabled for this tenant",
        )
        .with_error_code("AI_DISABLED")));
    }

    let res = state.db.with_immediate_tx(|tx| {
        snooze_anomaly_tx(
            tx,
            state.audit_anchor.as_ref(),
            &tenant_id,
            &user.id,
            input.kind,
            input.cashier_id.as_deref(),
            input.evidence_ref.as_deref(),
            input.duration_days,
            trimmed_reason.as_deref(),
            now,
        )
    });
    match res {
        Ok(snoozed_until) => ok_json(json!({ "ok": true, "snoozedUntil": snoozed_until })),
        Err(e) => ProcedureOutcome::Handled(Err(map_ai_err(e))),
    }
}

// ============================================================================
// 8. ai.invoiceOcr.extract
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawExtractInvoiceOcrInput {
    upload_id: String,
}

pub async fn invoice_ocr_extract(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.invoiceOcr.extract",
        RoleGate::ManagerOrAdmin,
        None,
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let input: RawExtractInvoiceOcrInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    let uid_len = js_string_len(&input.upload_id);
    if uid_len == 0 || uid_len > 100 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "uploadId must be between 1 and 100 characters",
        )));
    }

    let now = Utc::now();
    let settings = match state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, &tenant_id, now))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };
    if !settings.enabled || !settings.features.invoice_ocr.enabled {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invoice OCR is disabled for this tenant",
        )
        .with_error_code("AI_DISABLED")));
    }

    let Some(site_id) = ctx.site_id.as_deref() else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before extracting an invoice",
        )));
    };

    if let Err(e) = state.db.with_conn(|conn| {
        require_ai_quota_available(conn, &tenant_id, site_id, QuotaFeature::InvoiceOcr, now)
    }) {
        return ProcedureOutcome::Handled(Err(map_ai_err(e)));
    }

    let upload = match state
        .db
        .with_conn(|conn| find_invoice_upload(conn, &tenant_id, site_id, &input.upload_id))
    {
        Ok(Some(u)) => u,
        Ok(None) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::NotFound,
                "Invoice upload not found",
            )));
        }
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    let ocr_provider = settings.features.invoice_ocr.provider.as_str();
    if ocr_provider != "textract" {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("{ocr_provider} invoice OCR provider is not wired yet"),
        )
        .with_error_code("AI_PROVIDER_ERROR")));
    }

    if !TEXTRACT_INVOICE_MIME_TYPES.contains(&upload.mime_type.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Textract accepts JPEG, PNG, and single-page PDF invoices",
        )
        .with_error_code("AI_VISION_NOT_AVAILABLE")));
    }

    if upload.mime_type == "application/pdf"
        && let Err(e) = assert_single_page_pdf(&upload.payload_base64)
    {
        return ProcedureOutcome::Handled(Err(e));
    }

    let price_cfg = match resolve_textract_price_config() {
        Ok(p) => p,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let reservation = match reserve_ai_budget(
        &state.db,
        &tenant_id,
        now,
        &AiBudgetAdmissionOptions {
            copilot_site_ids: None,
            invoice_ocr_site_id: Some(site_id),
            minimum_known_cost_usd: price_cfg.usd_per_page,
        },
    ) {
        Ok(r) => r,
        Err(e) => return ProcedureOutcome::Handled(Err(map_ai_err(e))),
    };

    let db = state.db.clone();
    let tenant_id_owned = tenant_id.clone();
    let site_id_owned = site_id.to_string();
    let user_id_owned = user.id.clone();
    let payload_base64 = upload.payload_base64.clone();
    let region = price_cfg.region.clone();
    let usd_per_page = price_cfg.usd_per_page;

    let (textract_out, ai_audit_log_id) = match run_detached_reserved(async move {
        let started_at = Utc::now().timestamp_millis();
        let textract_out =
            match call_textract_analyze_expense(&payload_base64, &region, usd_per_page).await {
                Ok(out) => out,
                Err(err) => {
                    let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
                    let rejected = err.is_definitive_rejection();
                    let cost_state = if rejected { "not_incurred" } else { "unknown" };
                    settle_completion(
                        &db,
                        &reservation,
                        &RecordAiCallArgs {
                            id: None,
                            tenant_id: &tenant_id_owned,
                            site_id: Some(&site_id_owned),
                            scope_site_ids: None,
                            user_id: Some(&user_id_owned),
                            feature: "invoiceOcr",
                            response_mode: None,
                            provider_id: "textract",
                            model_id: "aws-textract-analyze-expense",
                            input_tokens: 0,
                            output_tokens: 0,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            cost_usd: 0.0,
                            cost_state,
                            duration_ms,
                            error_code: Some("AI_PROVIDER_ERROR"),
                            created_at: None,
                        },
                        !rejected,
                    )?;
                    let msg = if rejected {
                        "Textract rejected the invoice request"
                    } else {
                        "Textract invoice extraction failed; billing requires reconciliation"
                    };
                    return Err(TrpcError::new(TrpcCode::BadGateway, msg)
                        .with_error_code("AI_PROVIDER_ERROR"));
                }
            };

        if !textract_out.cost_usd.is_finite() || textract_out.cost_usd <= 0.0 {
            settle_completion(
                &db,
                &reservation,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id_owned,
                    site_id: Some(&site_id_owned),
                    scope_site_ids: None,
                    user_id: Some(&user_id_owned),
                    feature: "invoiceOcr",
                    response_mode: None,
                    provider_id: "textract",
                    model_id: "aws-textract-analyze-expense",
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd: 0.0,
                    cost_state: "unknown",
                    duration_ms: textract_out.duration_ms,
                    error_code: Some("AI_PROVIDER_ERROR"),
                    created_at: None,
                },
                true,
            )?;
            return Err(TrpcError::new(
                TrpcCode::BadGateway,
                "Textract returned an unpriceable page count",
            )
            .with_error_code("AI_PROVIDER_ERROR"));
        }

        let ai_audit_log_id = settle_completion(
            &db,
            &reservation,
            &RecordAiCallArgs {
                id: None,
                tenant_id: &tenant_id_owned,
                site_id: Some(&site_id_owned),
                scope_site_ids: None,
                user_id: Some(&user_id_owned),
                feature: "invoiceOcr",
                response_mode: None,
                provider_id: "textract",
                model_id: "aws-textract-analyze-expense",
                input_tokens: 0,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_usd: textract_out.cost_usd,
                cost_state: "estimated",
                duration_ms: textract_out.duration_ms,
                error_code: None,
                created_at: None,
            },
            false,
        )?;
        Ok((textract_out, ai_audit_log_id))
    })
    .await
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let line_totals: Vec<Option<f64>> = textract_out
        .invoice
        .lines
        .iter()
        .map(|l| l.total_line)
        .collect();
    let normalized = normalize_colombian_invoice(
        textract_out.invoice.supplier_name.as_deref(),
        textract_out.invoice.supplier_tax_id.as_deref(),
        textract_out.invoice.invoice_number.as_deref(),
        textract_out.invoice.subtotal,
        textract_out.invoice.tax_amount,
        &line_totals,
    );

    let matcher_lines: Vec<RawInvoiceLineInput> = textract_out
        .invoice
        .lines
        .iter()
        .map(|l| RawInvoiceLineInput {
            description: l.description.clone(),
            quantity: l.quantity,
            unit_price: l.unit_price,
            total_line: l.total_line,
        })
        .collect();
    let matched_lookup: HashMap<usize, (&MatchedProductSummaryDto, &'static str)> = HashMap::new();
    let best_effort_matches = if !matcher_lines.is_empty() {
        run_invoice_line_matcher(
            state,
            &tenant_id,
            Some(site_id),
            Some(&user.id),
            &matcher_lines,
            true,
        )
        .await
        .ok()
    } else {
        None
    };
    let _ = matched_lookup;
    let mut match_map: HashMap<usize, (MatchedProductSummaryDto, Option<&'static str>)> =
        HashMap::new();
    if let Some(LineMatcherOutput::Matched(matches)) = best_effort_matches {
        for (idx, m) in matches.into_iter().enumerate() {
            if let Some(prod) = m.product {
                match_map.insert(idx, (prod, m.source));
            }
        }
    }

    let provider_id = state
        .db
        .with_conn(|conn| {
            find_provider_id_for_invoice(
                conn,
                &tenant_id,
                &normalized.supplier_name,
                normalized.supplier_nit.as_deref(),
            )
        })
        .ok()
        .flatten();

    let subtotal = textract_out.invoice.subtotal.unwrap_or(0.0);
    let iva = textract_out.invoice.tax_amount.unwrap_or(0.0);
    let total = textract_out.invoice.total.unwrap_or(subtotal + iva);
    let lines_sum = if ((normalized.lines_sum + iva) - total).abs() <= 100.0 {
        normalized.lines_sum + iva
    } else {
        normalized.lines_sum
    };

    let mut matched_line_count = 0usize;
    let draft_lines: Vec<Value> = textract_out
        .invoice
        .lines
        .iter()
        .enumerate()
        .map(|(idx, line)| {
            let m = match_map.get(&idx);
            if m.is_some() {
                matched_line_count += 1;
            }
            json!({
                "description": line.description,
                "quantity": line.quantity.unwrap_or(1.0),
                "unitPrice": line.unit_price.unwrap_or(0.0),
                "netCostConfirmed": false,
                "matchedProductId": m.map(|(p, _)| p.product_id.as_str()),
                "matchedProductName": m.map(|(p, _)| p.product_name.as_str()),
                "matchedProductSku": m.map(|(p, _)| p.product_sku.as_str()),
                "unitId": m.map(|(p, _)| p.unit_id.as_str()),
                "unitName": m.and_then(|(p, _)| p.unit_name.as_deref().or(p.unit_abbreviation.as_deref())),
                "unitEquivalence": m.map(|(p, _)| p.unit_equivalence),
                "matchedBy": m.and_then(|(_, src)| *src),
                "confidence": if m.is_some() { 0.88 } else { 0.7 },
            })
        })
        .collect();

    let audit_meta = json!({
        "provider": "textract",
        "costUsd": textract_out.cost_usd,
        "latencyMs": textract_out.duration_ms,
        "model": "aws-textract-analyze-expense",
        "aiAuditLogId": ai_audit_log_id,
        "payloadHash": upload.payload_hash,
        "mimeType": upload.mime_type,
        "sizeBytes": upload.size_bytes,
        "ivaRate": normalized.iva_rate,
        "lineCount": draft_lines.len(),
        "matchedLineCount": matched_line_count,
    });
    let upload_audit_id = match state.db.with_immediate_tx(|tx| {
        write_audit_log_in_tx(
            tx,
            state.audit_anchor.as_ref(),
            &WriteAuditLogArgs {
                id: None,
                tenant_id: &tenant_id,
                actor_id: &user.id,
                action: "ai.invoice_ocr.extract",
                resource_type: "ai_feature",
                resource_id: &upload.id,
                before: None,
                after: None,
                metadata: Some(&audit_meta),
                operation_id: None,
                created_at: None,
            },
        )
    }) {
        Ok(id) => id,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    ok_json(json!({
        "supplier": {
            "name": normalized.supplier_name,
            "nit": normalized.supplier_nit,
            "confidence": if textract_out.invoice.supplier_name.is_some() { 0.92 } else { 0.55 },
        },
        "providerId": provider_id,
        "invoiceNumber": {
            "value": normalized.invoice_number.unwrap_or_default(),
            "confidence": if textract_out.invoice.invoice_number.is_some() { 0.9 } else { 0.5 },
        },
        "lines": draft_lines,
        "totals": {
            "subtotal": subtotal,
            "iva": iva,
            "total": total,
            "linesSum": lines_sum,
        },
        "warnings": [],
        "meta": {
            "costUsd": textract_out.cost_usd,
            "latencyMs": textract_out.duration_ms,
            "provider": "textract",
        },
        "uploadId": upload.id,
        "extractAuditId": ai_audit_log_id,
        "uploadAuditId": upload_audit_id,
    }))
}

// ============================================================================
// 9. ai.invoiceOcr.confirm
// ============================================================================

pub async fn invoice_ocr_confirm(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.invoiceOcr.confirm",
        RoleGate::ManagerOrAdmin,
        None,
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let Some(site_id) = ctx.site_id.as_deref() else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Select an active site before confirming an invoice",
        )));
    };

    let parsed: ConfirmInvoiceDraftInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };

    // Trim & validate fields matching Zod `confirmInvoiceDraftInput`.
    if parsed.upload_id.is_empty()
        || js_string_len(&parsed.upload_id) > 100
        || parsed.extract_audit_id.is_empty()
        || js_string_len(&parsed.extract_audit_id) > 100
        || parsed.provider_id.is_empty()
        || parsed.lines.is_empty()
        || parsed.lines.len() > 500
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid invoice draft confirmation payload",
        )));
    }
    let supplier_name = parsed.supplier.name.trim().to_string();
    if js_string_len(&supplier_name) > 200 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "supplier.name exceeds 200 characters",
        )));
    }
    let supplier_nit = parsed.supplier.nit.map(|s| s.trim().to_string());
    if let Some(ref nit) = supplier_nit
        && js_string_len(nit) > 50
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "supplier.nit exceeds 50 characters",
        )));
    }
    let invoice_number = parsed.invoice_number.map(|s| s.trim().to_string());
    if let Some(ref inv) = invoice_number
        && js_string_len(inv) > 80
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "invoiceNumber exceeds 80 characters",
        )));
    }
    if !parsed.totals.subtotal.is_finite()
        || parsed.totals.subtotal < 0.0
        || !parsed.totals.iva.is_finite()
        || parsed.totals.iva < 0.0
        || !parsed.totals.total.is_finite()
        || parsed.totals.total < 0.0
        || !parsed.totals.lines_sum.is_finite()
        || parsed.totals.lines_sum < 0.0
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "totals must be non-negative finite numbers",
        )));
    }

    let mut clean_lines = Vec::with_capacity(parsed.lines.len());
    for line in parsed.lines {
        let desc = line.description.trim().to_string();
        let dlen = js_string_len(&desc);
        if dlen == 0
            || dlen > 500
            || !line.quantity.is_finite()
            || line.quantity <= 0.0
            || !line.unit_price.is_finite()
            || line.unit_price < 0.0
            || !line.net_cost_confirmed
            || line.matched_product_id.is_empty()
            || line.unit_id.is_empty()
        {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid invoice line in confirmation payload",
            )));
        }
        clean_lines.push(ConfirmOcrLineInput {
            description: desc,
            quantity: line.quantity,
            unit_price: line.unit_price,
            net_cost_confirmed: true,
            matched_product_id: line.matched_product_id,
            unit_id: line.unit_id,
        });
    }

    let normalized_input = ConfirmInvoiceDraftInput {
        upload_id: parsed.upload_id,
        extract_audit_id: parsed.extract_audit_id,
        provider_id: parsed.provider_id,
        supplier: ConfirmOcrSupplierInput {
            name: supplier_name,
            nit: supplier_nit,
        },
        invoice_number,
        totals: ConfirmOcrTotalsInput {
            subtotal: parsed.totals.subtotal,
            iva: parsed.totals.iva,
            total: parsed.totals.total,
            lines_sum: parsed.totals.lines_sum,
        },
        lines: clean_lines,
    };
    let canonical_val = serde_json::to_value(&normalized_input).expect("confirm input serializes");

    let res = confirm_ocr_draft_purchase(
        &state.db,
        state.audit_anchor.as_ref(),
        &tenant_id,
        site_id,
        &user.id,
        &normalized_input,
        &canonical_val,
    );
    match res {
        Ok(purchase) => ok_json(json!({ "ok": true, "purchase": purchase })),
        Err(e) => ProcedureOutcome::Handled(Err(map_ai_err(e))),
    }
}

// ============================================================================
// 10. ai.usage
// ============================================================================

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAiUsageInput {
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    limit: Option<i64>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    cursor: Option<String>,
}

pub async fn usage(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_role_and_module(state, ctx, "ai.usage", RoleGate::Admin, None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let input: RawAiUsageInput = match raw_input {
        None | Some(Value::Null) => RawAiUsageInput::default(),
        Some(val) => match serde_json::from_value(val) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        },
    };
    let limit = input.limit.unwrap_or(50);
    if !(1..=200).contains(&limit) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "limit must be between 1 and 200",
        )));
    }
    if let Some(ref cur) = input.cursor
        && cur.is_empty()
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "cursor must not be empty",
        )));
    }

    match state
        .db
        .with_conn(|conn| list_ai_usage(conn, &tenant_id, limit, input.cursor.as_deref()))
    {
        Ok(page) => ok_json(page),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    }
}

// ============================================================================
// 11. ai.usageByBreakdown
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawAiBreakdownInput {
    scope: String,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    from: Option<String>,
    #[serde(default, deserialize_with = "deserialize_non_null_option")]
    to: Option<String>,
}

pub async fn usage_by_breakdown(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (_, tenant_id) =
        match require_role_and_module(state, ctx, "ai.usageByBreakdown", RoleGate::Admin, None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let input: RawAiBreakdownInput = match serde_json::from_value(raw_input.unwrap_or(Value::Null))
    {
        Ok(v) => v,
        Err(e) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                format!("Invalid input: {e}"),
            )));
        }
    };

    let Some(scope) = BreakdownScope::from_str_opt(&input.scope) else {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "scope must be one of 'site', 'user', 'feature', 'provider'",
        )));
    };
    let from_iso = match input.from.as_deref() {
        Some(raw) => match parse_rfc3339_utc(raw, "from") {
            Ok(dt) => Some(dt.to_rfc3339_opts(SecondsFormat::Millis, true)),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };
    let to_iso = match input.to.as_deref() {
        Some(raw) => match parse_rfc3339_utc(raw, "to") {
            Ok(dt) => Some(dt.to_rfc3339_opts(SecondsFormat::Millis, true)),
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        },
        None => None,
    };

    match state.db.with_conn(|conn| {
        ai_usage_by_breakdown(
            conn,
            &tenant_id,
            scope,
            from_iso.as_deref(),
            to_iso.as_deref(),
        )
    }) {
        Ok(entries) => ok_json(entries),
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    }
}

// ============================================================================
// 12. ai.extractInvoiceLines (Legacy Vision OCR)
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawExtractInvoiceLinesInput {
    image_base64: String,
    mime_type: String,
}

fn invoice_ocr_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "supplierName": { "type": ["string", "null"] },
            "supplierTaxId": { "type": ["string", "null"] },
            "invoiceNumber": { "type": ["string", "null"] },
            "invoiceDate": { "type": ["string", "null"] },
            "currencyCode": { "type": ["string", "null"] },
            "lines": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "description": { "type": "string" },
                        "quantity": { "type": ["number", "null"] },
                        "unitPrice": { "type": ["number", "null"] },
                        "totalLine": { "type": ["number", "null"] }
                    },
                    "required": ["description", "quantity", "unitPrice", "totalLine"]
                }
            },
            "subtotal": { "type": ["number", "null"] },
            "taxAmount": { "type": ["number", "null"] },
            "total": { "type": ["number", "null"] }
        },
        "required": [
            "supplierName", "supplierTaxId", "invoiceNumber", "invoiceDate",
            "currencyCode", "lines", "subtotal", "taxAmount", "total"
        ]
    })
}

pub async fn extract_invoice_lines(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.extractInvoiceLines",
        RoleGate::ManagerOrAdmin,
        None,
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let input: RawExtractInvoiceLinesInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    if !INVOICE_OCR_MIME_TYPES.contains(&input.mime_type.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Unsupported invoice MIME type",
        )));
    }
    if input.image_base64.is_empty() || input.image_base64.len() > INVOICE_OCR_MAX_BASE64_LEN {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invoice image payload exceeds maximum size",
        )
        .with_error_code("AI_VISION_IMAGE_TOO_LARGE")));
    }
    let clean_base64 = strip_data_url_prefix(&input.image_base64);
    if clean_base64.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invoice image payload is empty",
        )
        .with_error_code("AI_VISION_IMAGE_TOO_LARGE")));
    }
    let raw_bytes = decoded_base64_byte_length(clean_base64);
    if raw_bytes > INVOICE_OCR_MAX_BYTES {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!(
                "Invoice image exceeds the {} MB limit",
                INVOICE_OCR_MAX_BYTES / (1024 * 1024)
            ),
        )
        .with_error_code("AI_VISION_IMAGE_TOO_LARGE")
        .with_details(json!({ "rawBytes": raw_bytes, "limitBytes": INVOICE_OCR_MAX_BYTES }))));
    }

    let now = Utc::now();
    if let Some(sid) = ctx.site_id.as_deref()
        && let Err(e) = state.db.with_conn(|conn| {
            require_ai_quota_available(conn, &tenant_id, sid, QuotaFeature::InvoiceOcr, now)
        })
    {
        return ProcedureOutcome::Handled(Err(map_ai_err(e)));
    }

    let settings = match state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, &tenant_id, now))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };
    if !settings.enabled {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI features are disabled for this tenant",
        )
        .with_error_code("AI_DISABLED")));
    }

    let provider = settings.effective_provider();
    if !provider.supports_vision() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!(
                "Provider {} does not support vision input",
                provider.as_str()
            ),
        )
        .with_error_code("AI_VISION_NOT_AVAILABLE")));
    }
    if !is_provider_configured(provider) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!(
                "Provider {} is not configured (set the API key env var)",
                provider.as_str()
            ),
        )
        .with_error_code("AI_PROVIDER_ERROR")));
    }
    if settings.monthly_budget_usd <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI monthly budget is zero",
        )
        .with_error_code("AI_BUDGET_EXCEEDED")));
    }

    let model_id = settings.effective_model_id();
    let started_pre = Utc::now().timestamp_millis();
    if let Err(err) = verify_provider_model(provider, &model_id).await {
        let _ = state.db.with_conn(|conn| {
            record_ai_call(
                conn,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id,
                    site_id: ctx.site_id.as_deref(),
                    scope_site_ids: None,
                    user_id: Some(&user.id),
                    feature: "invoiceOcr",
                    response_mode: None,
                    provider_id: provider.as_str(),
                    model_id: &model_id,
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd: 0.0,
                    cost_state: "not_incurred",
                    duration_ms: (Utc::now().timestamp_millis() - started_pre).max(0),
                    error_code: Some(err.error_code("AI_PROVIDER_ERROR")),
                    created_at: None,
                },
            )
        });
        return ProcedureOutcome::Handled(Err(err.to_domain_trpc_error().unwrap_or_else(|| {
            TrpcError::new(TrpcCode::BadGateway, "Vision provider call failed")
                .with_error_code("AI_PROVIDER_ERROR")
        })));
    }

    let reservation = match reserve_ai_budget(
        &state.db,
        &tenant_id,
        now,
        &AiBudgetAdmissionOptions::default(),
    ) {
        Ok(r) => r,
        Err(e) => return ProcedureOutcome::Handled(Err(map_ai_err(e))),
    };

    let db = state.db.clone();
    let tenant_id_owned = tenant_id.clone();
    let site_id_owned = ctx.site_id.clone();
    let user_id_owned = user.id.clone();
    let clean_base64_owned = clean_base64.to_string();
    let mime_type_owned = input.mime_type.clone();
    let remote_cost = provider != AiProviderId::Ollama;

    let payload = match run_detached_reserved(async move {
        let started_at = Utc::now().timestamp_millis();

        let raw_out = call_structured_json(
            provider,
            &model_id,
            EXTRACT_INVOICE_SYSTEM_PROMPT,
            EXTRACT_INVOICE_USER_PROMPT,
            Some(FileAttachment {
                base64: &clean_base64_owned,
                mime_type: &mime_type_owned,
            }),
            "extract_invoice_lines",
            invoice_ocr_json_schema(),
        )
        .await;

        let structured = match raw_out {
            Ok(s) => s,
            Err(err) => {
                let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
                if let Some(domain) = err.to_domain_trpc_error() {
                    settle_completion(
                        &db,
                        &reservation,
                        &RecordAiCallArgs {
                            id: None,
                            tenant_id: &tenant_id_owned,
                            site_id: site_id_owned.as_deref(),
                            scope_site_ids: None,
                            user_id: Some(&user_id_owned),
                            feature: "invoiceOcr",
                            response_mode: None,
                            provider_id: provider.as_str(),
                            model_id: &model_id,
                            input_tokens: 0,
                            output_tokens: 0,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            cost_usd: 0.0,
                            cost_state: "not_incurred",
                            duration_ms,
                            error_code: Some("AI_OLLAMA_CLOUD_MODEL_REFUSED"),
                            created_at: None,
                        },
                        false,
                    )?;
                    return Err(domain);
                }
                let (is_schema, usage_opt) = match &err {
                    ProviderCallError::ParseFailure { usage, .. } => (true, *usage),
                    _ => (false, None),
                };
                let error_code = if is_schema {
                    "AI_VISION_PARSE_FAILED"
                } else {
                    "AI_PROVIDER_ERROR"
                };
                let u = usage_opt.unwrap_or_default();
                let (cost_state, cost_usd, uncertain) = if !remote_cost {
                    ("local_zero", 0.0, false)
                } else if is_schema && has_usable_remote_usage(usage_opt.as_ref()) {
                    (
                        "estimated",
                        calculate_cost_usd(provider, &model_id, u),
                        false,
                    )
                } else if err.is_definitive_rejection() {
                    ("not_incurred", 0.0, false)
                } else {
                    ("unknown", 0.0, true)
                };
                settle_completion(
                    &db,
                    &reservation,
                    &RecordAiCallArgs {
                        id: None,
                        tenant_id: &tenant_id_owned,
                        site_id: site_id_owned.as_deref(),
                        scope_site_ids: None,
                        user_id: Some(&user_id_owned),
                        feature: "invoiceOcr",
                        response_mode: None,
                        provider_id: provider.as_str(),
                        model_id: &model_id,
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                        cache_read_tokens: u.cache_read_tokens,
                        cache_write_tokens: u.cache_write_tokens,
                        cost_usd,
                        cost_state,
                        duration_ms,
                        error_code: Some(error_code),
                        created_at: None,
                    },
                    uncertain,
                )?;
                return Err(TrpcError::new(
                    if is_schema {
                        TrpcCode::BadRequest
                    } else {
                        TrpcCode::BadGateway
                    },
                    if is_schema {
                        "Invoice could not be parsed"
                    } else {
                        "Vision provider call failed"
                    },
                )
                .with_error_code(error_code));
            }
        };

        let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
        let usage = structured.usage.unwrap_or_default();
        let invoice: InvoiceOcrDto = match serde_json::from_value(structured.object) {
            Ok(inv) => inv,
            Err(_) => {
                let (cost_state, cost_usd, uncertain) = if !remote_cost {
                    ("local_zero", 0.0, false)
                } else if has_usable_remote_usage(structured.usage.as_ref()) {
                    (
                        "estimated",
                        calculate_cost_usd(provider, &model_id, usage),
                        false,
                    )
                } else {
                    ("unknown", 0.0, true)
                };
                settle_completion(
                    &db,
                    &reservation,
                    &RecordAiCallArgs {
                        id: None,
                        tenant_id: &tenant_id_owned,
                        site_id: site_id_owned.as_deref(),
                        scope_site_ids: None,
                        user_id: Some(&user_id_owned),
                        feature: "invoiceOcr",
                        response_mode: None,
                        provider_id: provider.as_str(),
                        model_id: &model_id,
                        input_tokens: usage.input_tokens,
                        output_tokens: usage.output_tokens,
                        cache_read_tokens: usage.cache_read_tokens,
                        cache_write_tokens: usage.cache_write_tokens,
                        cost_usd,
                        cost_state,
                        duration_ms,
                        error_code: Some("AI_VISION_PARSE_FAILED"),
                        created_at: None,
                    },
                    uncertain,
                )?;
                return Err(
                    TrpcError::new(TrpcCode::BadRequest, "Invoice could not be parsed")
                        .with_error_code("AI_VISION_PARSE_FAILED"),
                );
            }
        };

        if remote_cost && !has_usable_remote_usage(structured.usage.as_ref()) {
            settle_completion(
                &db,
                &reservation,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id_owned,
                    site_id: site_id_owned.as_deref(),
                    scope_site_ids: None,
                    user_id: Some(&user_id_owned),
                    feature: "invoiceOcr",
                    response_mode: None,
                    provider_id: provider.as_str(),
                    model_id: &model_id,
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cache_read_tokens: usage.cache_read_tokens,
                    cache_write_tokens: usage.cache_write_tokens,
                    cost_usd: 0.0,
                    cost_state: "unknown",
                    duration_ms,
                    error_code: Some("AI_PROVIDER_ERROR"),
                    created_at: None,
                },
                true,
            )?;
            return Err(TrpcError::new(
                TrpcCode::BadGateway,
                "Vision provider returned missing or unpriceable token usage",
            )
            .with_error_code("AI_PROVIDER_ERROR"));
        }

        let cost_usd = if remote_cost {
            calculate_cost_usd(provider, &model_id, usage)
        } else {
            0.0
        };
        let audit_log_id = settle_completion(
            &db,
            &reservation,
            &RecordAiCallArgs {
                id: None,
                tenant_id: &tenant_id_owned,
                site_id: site_id_owned.as_deref(),
                scope_site_ids: None,
                user_id: Some(&user_id_owned),
                feature: "invoiceOcr",
                response_mode: None,
                provider_id: provider.as_str(),
                model_id: &model_id,
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                cache_read_tokens: usage.cache_read_tokens,
                cache_write_tokens: usage.cache_write_tokens,
                cost_usd,
                cost_state: if remote_cost {
                    "estimated"
                } else {
                    "local_zero"
                },
                duration_ms,
                error_code: None,
                created_at: None,
            },
            false,
        )?;

        Ok(json!({
            "invoice": invoice,
            "costUsd": cost_usd,
            "durationMs": duration_ms,
            "provider": provider.as_str(),
            "model": model_id,
            "auditLogId": audit_log_id,
        }))
    })
    .await
    {
        Ok(p) => p,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    ok_json(payload)
}

// ============================================================================
// Shared Embeddings Helper + 13. ai.matchInvoiceLines
// ============================================================================

async fn embed_texts_for_tenant(
    state: &AppState,
    tenant_id: &str,
    site_id: Option<&str>,
    user_id: Option<&str>,
    capability: &str,
    values: &[String],
) -> Option<Vec<Vec<f64>>> {
    let started_resolve = Utc::now().timestamp_millis();
    let now = Utc::now();
    let settings = state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, tenant_id, now))
        .ok()?;
    let provider = settings.effective_provider();
    let model_id = provider
        .default_embedding_model_id()
        .unwrap_or_else(|| provider.default_model_id());

    let record_embed =
        |input_tokens: i64, cost_usd: f64, cost_state: &str, dur: i64, err: Option<&str>| {
            let _ = state.db.with_conn(|conn| {
                record_ai_call(
                    conn,
                    &RecordAiCallArgs {
                        id: None,
                        tenant_id,
                        site_id,
                        scope_site_ids: None,
                        user_id,
                        feature: capability,
                        response_mode: None,
                        provider_id: provider.as_str(),
                        model_id,
                        input_tokens,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        cost_usd,
                        cost_state,
                        duration_ms: dur,
                        error_code: err,
                        created_at: None,
                    },
                )
            });
        };

    if !settings.enabled {
        record_embed(
            0,
            0.0,
            "not_incurred",
            (Utc::now().timestamp_millis() - started_resolve).max(0),
            Some("AI_DISABLED"),
        );
        return None;
    }

    if !provider.supports_embeddings() || !is_provider_configured(provider) {
        record_embed(
            0,
            0.0,
            "not_incurred",
            (Utc::now().timestamp_millis() - started_resolve).max(0),
            Some("AI_EMBEDDING_UNAVAILABLE"),
        );
        return None;
    }

    if settings.monthly_budget_usd <= 0.0 {
        record_embed(
            0,
            0.0,
            "not_incurred",
            (Utc::now().timestamp_millis() - started_resolve).max(0),
            Some("AI_BUDGET_EXCEEDED"),
        );
        return None;
    }

    if let Err(err) = verify_provider_model(provider, model_id).await {
        record_embed(
            0,
            0.0,
            "not_incurred",
            (Utc::now().timestamp_millis() - started_resolve).max(0),
            Some(err.error_code("AI_PROVIDER_ERROR")),
        );
        return None;
    }

    let remote_cost = provider != AiProviderId::Ollama;
    let mut all_embeddings = Vec::with_capacity(values.len());
    for chunk in values.chunks(256) {
        let st = Utc::now().timestamp_millis();
        let reservation = match reserve_ai_budget(
            &state.db,
            tenant_id,
            Utc::now(),
            &AiBudgetAdmissionOptions::default(),
        ) {
            Ok(r) => r,
            Err(err) => {
                let err_code = match &err {
                    AiDbError::BadRequest {
                        error_code: Some(code),
                        ..
                    }
                    | AiDbError::Conflict {
                        error_code: Some(code),
                        ..
                    } => *code,
                    _ => "AI_BUDGET_EXCEEDED",
                };
                record_embed(
                    0,
                    0.0,
                    "not_incurred",
                    (Utc::now().timestamp_millis() - st).max(0),
                    Some(err_code),
                );
                return None;
            }
        };

        let db = state.db.clone();
        let tenant_id_owned = tenant_id.to_string();
        let site_id_owned = site_id.map(ToString::to_string);
        let user_id_owned = user_id.map(ToString::to_string);
        let capability_owned = capability.to_string();
        let chunk_owned = chunk.to_vec();

        let chunk_res = run_detached_reserved(async move {
            match call_embeddings_batch(provider, model_id, &chunk_owned).await {
                Ok(out) => {
                    let dur = (Utc::now().timestamp_millis() - st).max(0);
                    let expected_dims = out.embeddings.first().map(Vec::len).unwrap_or(0);
                    let valid = out.embeddings.len() == chunk_owned.len()
                        && expected_dims > 0
                        && out
                            .embeddings
                            .iter()
                            .all(|v| v.len() == expected_dims && v.iter().all(|x| x.is_finite()));
                    if !valid {
                        let (cs, uncertain) = if remote_cost {
                            ("unknown", true)
                        } else {
                            ("local_zero", false)
                        };
                        let _ = settle_completion(
                            &db,
                            &reservation,
                            &RecordAiCallArgs {
                                id: None,
                                tenant_id: &tenant_id_owned,
                                site_id: site_id_owned.as_deref(),
                                scope_site_ids: None,
                                user_id: user_id_owned.as_deref(),
                                feature: &capability_owned,
                                response_mode: None,
                                provider_id: provider.as_str(),
                                model_id,
                                input_tokens: 0,
                                output_tokens: 0,
                                cache_read_tokens: 0,
                                cache_write_tokens: 0,
                                cost_usd: 0.0,
                                cost_state: cs,
                                duration_ms: dur,
                                error_code: Some("AI_PROVIDER_ERROR"),
                                created_at: None,
                            },
                            uncertain,
                        );
                        return Ok(None);
                    }

                    let (tokens, cost_usd, cost_state, uncertain, err_code) = if !remote_cost {
                        (out.tokens.unwrap_or(0), 0.0, "local_zero", false, None)
                    } else if let Some(toks) = out.tokens
                        && toks > 0
                        && has_explicit_model_pricing(provider, model_id)
                    {
                        let c = calculate_cost_usd(
                            provider,
                            model_id,
                            TokenUsage {
                                input_tokens: toks,
                                ..Default::default()
                            },
                        );
                        if c.is_finite() && c >= 0.0 {
                            (toks, c, "estimated", false, None)
                        } else {
                            (toks, 0.0, "unknown", true, Some("AI_PROVIDER_ERROR"))
                        }
                    } else {
                        (0, 0.0, "unknown", true, Some("AI_PROVIDER_ERROR"))
                    };

                    let settled = settle_completion(
                        &db,
                        &reservation,
                        &RecordAiCallArgs {
                            id: None,
                            tenant_id: &tenant_id_owned,
                            site_id: site_id_owned.as_deref(),
                            scope_site_ids: None,
                            user_id: user_id_owned.as_deref(),
                            feature: &capability_owned,
                            response_mode: None,
                            provider_id: provider.as_str(),
                            model_id,
                            input_tokens: tokens,
                            output_tokens: 0,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            cost_usd,
                            cost_state,
                            duration_ms: dur,
                            error_code: err_code,
                            created_at: None,
                        },
                        uncertain,
                    );
                    if settled.is_err() || err_code.is_some() {
                        return Ok(None);
                    }
                    Ok(Some(out.embeddings))
                }
                Err(err) => {
                    let dur = (Utc::now().timestamp_millis() - st).max(0);
                    let not_incurred = err.is_definitive_rejection();
                    let uncertain = remote_cost && !not_incurred;
                    let cs = if err.is_ollama_cloud_refusal() || (remote_cost && not_incurred) {
                        "not_incurred"
                    } else if !remote_cost {
                        "local_zero"
                    } else {
                        "unknown"
                    };
                    let _ = settle_completion(
                        &db,
                        &reservation,
                        &RecordAiCallArgs {
                            id: None,
                            tenant_id: &tenant_id_owned,
                            site_id: site_id_owned.as_deref(),
                            scope_site_ids: None,
                            user_id: user_id_owned.as_deref(),
                            feature: &capability_owned,
                            response_mode: None,
                            provider_id: provider.as_str(),
                            model_id,
                            input_tokens: 0,
                            output_tokens: 0,
                            cache_read_tokens: 0,
                            cache_write_tokens: 0,
                            cost_usd: 0.0,
                            cost_state: cs,
                            duration_ms: dur,
                            error_code: Some(err.error_code("AI_PROVIDER_ERROR")),
                            created_at: None,
                        },
                        uncertain,
                    );
                    Ok(None)
                }
            }
        })
        .await;

        match chunk_res {
            Ok(Some(vecs)) => all_embeddings.extend(vecs),
            _ => return None,
        }
    }

    Some(all_embeddings)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawInvoiceLineInput {
    description: String,
    quantity: Option<f64>,
    unit_price: Option<f64>,
    total_line: Option<f64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawMatchInvoiceLinesInput {
    lines: Vec<RawInvoiceLineInput>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct InvoiceLineMatchDto {
    line: RawInvoiceLineInput,
    product: Option<MatchedProductSummaryDto>,
    source: Option<&'static str>,
    similarity: Option<f64>,
}

enum LineMatcherOutput {
    Matched(Vec<InvoiceLineMatchDto>),
    Unavailable(&'static str),
}

async fn run_invoice_line_matcher(
    state: &AppState,
    tenant_id: &str,
    site_id: Option<&str>,
    user_id: Option<&str>,
    lines: &[RawInvoiceLineInput],
    best_effort_sku_fallback: bool,
) -> Result<LineMatcherOutput, pv_db::DbError> {
    if lines.is_empty() {
        return Ok(LineMatcherOutput::Matched(Vec::new()));
    }

    let mut matches: Vec<InvoiceLineMatchDto> = lines
        .iter()
        .cloned()
        .map(|line| InvoiceLineMatchDto {
            line,
            product: None,
            source: None,
            similarity: None,
        })
        .collect();

    if best_effort_sku_fallback {
        let descs: Vec<&str> = lines.iter().map(|l| l.description.as_str()).collect();
        let (sku_map, sku_summaries) = state.db.with_conn(|conn| {
            let sm = load_exact_sku_product_ids(conn, tenant_id, &descs)?;
            let ids: Vec<String> = sm
                .values()
                .cloned()
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            let sums = hydrate_invoice_product_summaries(conn, tenant_id, &ids)?;
            Ok::<_, pv_db::DbError>((sm, sums))
        })?;
        for (idx, pid) in sku_map {
            if let Some(prod) = sku_summaries.get(&pid) {
                matches[idx].product = Some(prod.clone());
                matches[idx].source = Some("sku");
                matches[idx].similarity = Some(1.0);
            }
        }
    }

    let remaining_indices: Vec<usize> = matches
        .iter()
        .enumerate()
        .filter_map(|(i, m)| m.product.is_none().then_some(i))
        .collect();
    if remaining_indices.is_empty() {
        return Ok(LineMatcherOutput::Matched(matches));
    }

    let embedded = state
        .db
        .with_conn(|conn| load_tenant_product_embeddings(conn, tenant_id))?;
    if embedded.is_empty() {
        return Ok(if best_effort_sku_fallback {
            LineMatcherOutput::Matched(matches)
        } else {
            LineMatcherOutput::Unavailable("no-embeddings")
        });
    }

    let query_texts: Vec<String> = remaining_indices
        .iter()
        .map(|&i| matches[i].line.description.clone())
        .collect();
    let Some(query_embeddings) = embed_texts_for_tenant(
        state,
        tenant_id,
        site_id,
        user_id,
        "invoiceLineMatch",
        &query_texts,
    )
    .await
    else {
        return Ok(if best_effort_sku_fallback {
            LineMatcherOutput::Matched(matches)
        } else {
            LineMatcherOutput::Unavailable("ai-disabled")
        });
    };

    let winners: Vec<Option<(String, f64)>> = query_embeddings
        .iter()
        .map(|qvec| {
            let mut best: Option<(String, f64)> = None;
            for row in &embedded {
                let sim = cosine_similarity(qvec, &row.embedding);
                if sim < INVOICE_LINE_SIMILARITY_FLOOR {
                    continue;
                }
                if best.as_ref().is_none_or(|(_, bsim)| sim > *bsim) {
                    best = Some((row.product_id.clone(), sim));
                }
            }
            best
        })
        .collect();

    let matched_ids: Vec<String> = winners
        .iter()
        .filter_map(|w| w.as_ref().map(|(id, _)| id.clone()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let summaries = if matched_ids.is_empty() {
        HashMap::new()
    } else {
        state
            .db
            .with_conn(|conn| hydrate_invoice_product_summaries(conn, tenant_id, &matched_ids))?
    };

    for (rem_pos, &idx) in remaining_indices.iter().enumerate() {
        if let Some((pid, sim)) = winners.get(rem_pos).and_then(|o| o.as_ref())
            && let Some(prod) = summaries.get(pid)
        {
            matches[idx].product = Some(prod.clone());
            matches[idx].source = Some("embedding");
            matches[idx].similarity = Some(*sim);
        }
    }

    Ok(LineMatcherOutput::Matched(matches))
}

pub async fn match_invoice_lines(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.matchInvoiceLines",
        RoleGate::ManagerOrAdmin,
        Some("semantic-search"),
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let mut input: RawMatchInvoiceLinesInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    if input.lines.len() > 200 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "At most 200 lines can be matched at once",
        )));
    }
    for line in &mut input.lines {
        line.description = line.description.trim().to_string();
        let len = js_string_len(&line.description);
        if len == 0 || len > 500 {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Each line description must be between 1 and 500 characters",
            )));
        }
    }

    match run_invoice_line_matcher(
        state,
        &tenant_id,
        ctx.site_id.as_deref(),
        Some(&user.id),
        &input.lines,
        false,
    )
    .await
    {
        Ok(LineMatcherOutput::Matched(matches)) => {
            ok_json(json!({ "mode": "matched", "matches": matches }))
        }
        Ok(LineMatcherOutput::Unavailable(reason)) => {
            ok_json(json!({ "mode": "unavailable", "reason": reason, "matches": [] }))
        }
        Err(e) => ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    }
}

// ============================================================================
// 14. ai.transcribeAudio
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawTranscribeAudioInput {
    audio_base64: String,
    mime_type: String,
}

pub async fn transcribe_audio(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.transcribeAudio",
        RoleGate::CashierManagerOrAdmin,
        Some("semantic-search"),
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let input: RawTranscribeAudioInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    if !VOICE_TRANSCRIBE_MIME_TYPES.contains(&input.mime_type.as_str()) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Unsupported audio MIME type",
        )));
    }
    if input.audio_base64.is_empty() || input.audio_base64.len() > VOICE_TRANSCRIBE_MAX_BASE64_LEN {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Audio payload exceeds maximum size",
        )
        .with_error_code("AI_VOICE_AUDIO_TOO_LARGE")));
    }

    let clean_base64 = strip_data_url_prefix(&input.audio_base64);
    if clean_base64.is_empty() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Audio payload is empty",
        )
        .with_error_code("AI_VOICE_AUDIO_TOO_LARGE")));
    }
    let raw_bytes = decoded_base64_byte_length(clean_base64);
    if raw_bytes > VOICE_TRANSCRIBE_MAX_BYTES {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!(
                "Audio payload exceeds the {} MB limit",
                VOICE_TRANSCRIBE_MAX_BYTES / (1024 * 1024)
            ),
        )
        .with_error_code("AI_VOICE_AUDIO_TOO_LARGE")
        .with_details(
            json!({ "rawBytes": raw_bytes, "limitBytes": VOICE_TRANSCRIBE_MAX_BYTES }),
        )));
    }

    let now = Utc::now();
    let settings = match state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, &tenant_id, now))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };
    if !settings.enabled {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI features are disabled for this tenant",
        )
        .with_error_code("AI_DISABLED")));
    }

    let provider = settings.effective_provider();
    if !provider.supports_transcription() {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!(
                "Provider {} does not support audio transcription",
                provider.as_str()
            ),
        )
        .with_error_code("AI_VOICE_NOT_AVAILABLE")));
    }
    if !is_provider_configured(provider) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!(
                "Provider {} is not configured (set the API key env var)",
                provider.as_str()
            ),
        )
        .with_error_code("AI_PROVIDER_ERROR")));
    }
    if settings.monthly_budget_usd <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI monthly budget is zero",
        )
        .with_error_code("AI_BUDGET_EXCEEDED")));
    }

    let audio_bytes = match base64::engine::general_purpose::STANDARD.decode(clean_base64.trim()) {
        Ok(b) => b,
        Err(_) => {
            return ProcedureOutcome::Handled(Err(TrpcError::new(
                TrpcCode::BadRequest,
                "Invalid base64 audio payload",
            )));
        }
    };

    let model_id = provider
        .default_transcription_model_id()
        .unwrap_or_else(|| provider.default_model_id());
    let per_minute_usd = transcription_price_per_minute(provider, model_id);
    let price_audio = move |secs: Option<f64>| -> Option<f64> {
        let s = secs?;
        let ppm = per_minute_usd?;
        if !s.is_finite() || s <= 0.0 || !ppm.is_finite() || ppm <= 0.0 {
            return None;
        }
        let cost = (s / 60.0) * ppm;
        (cost.is_finite() && cost >= 0.0).then_some(cost)
    };

    let reservation = match reserve_ai_budget(
        &state.db,
        &tenant_id,
        now,
        &AiBudgetAdmissionOptions::default(),
    ) {
        Ok(r) => r,
        Err(e) => return ProcedureOutcome::Handled(Err(map_ai_err(e))),
    };

    let db = state.db.clone();
    let tenant_id_owned = tenant_id.clone();
    let site_id_owned = ctx.site_id.clone();
    let user_id_owned = user.id.clone();
    let mime_type_owned = input.mime_type.clone();

    let payload = match run_detached_reserved(async move {
        let started_at = Utc::now().timestamp_millis();
        let out = match call_openai_transcription(model_id, &audio_bytes, &mime_type_owned).await {
            Ok(v) => v,
            Err(err) => {
                let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
                let (is_parse, reported_secs) = match &err {
                    ProviderCallError::ParseFailure {
                        audio_duration_seconds,
                        ..
                    } => (true, *audio_duration_seconds),
                    _ => (false, None),
                };
                let err_code = if is_parse {
                    "AI_VOICE_PARSE_FAILED"
                } else {
                    "AI_PROVIDER_ERROR"
                };
                let (cost_state, cost_usd, uncertain) =
                    if is_parse && let Some(c) = price_audio(reported_secs) {
                        ("estimated", c, false)
                    } else if err.is_definitive_rejection() {
                        ("not_incurred", 0.0, false)
                    } else {
                        ("unknown", 0.0, true)
                    };
                let rounded_secs = reported_secs
                    .filter(|s| s.is_finite() && *s >= 0.0)
                    .map(|s| s.round() as i64)
                    .unwrap_or(0);
                settle_completion(
                    &db,
                    &reservation,
                    &RecordAiCallArgs {
                        id: None,
                        tenant_id: &tenant_id_owned,
                        site_id: site_id_owned.as_deref(),
                        scope_site_ids: None,
                        user_id: Some(&user_id_owned),
                        feature: "voiceTranscribe",
                        response_mode: None,
                        provider_id: provider.as_str(),
                        model_id,
                        input_tokens: rounded_secs,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        cost_usd,
                        cost_state,
                        duration_ms,
                        error_code: Some(err_code),
                        created_at: None,
                    },
                    uncertain,
                )?;
                return Err(TrpcError::new(
                    if is_parse {
                        TrpcCode::BadRequest
                    } else {
                        TrpcCode::BadGateway
                    },
                    if is_parse {
                        "Voice transcription could not be parsed"
                    } else {
                        "Voice provider call failed"
                    },
                )
                .with_error_code(err_code));
            }
        };

        let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
        let Some(cost_usd) = price_audio(out.duration_seconds) else {
            let rounded_secs = out
                .duration_seconds
                .filter(|s| s.is_finite() && *s >= 0.0)
                .map(|s| s.round() as i64)
                .unwrap_or(0);
            settle_completion(
                &db,
                &reservation,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id_owned,
                    site_id: site_id_owned.as_deref(),
                    scope_site_ids: None,
                    user_id: Some(&user_id_owned),
                    feature: "voiceTranscribe",
                    response_mode: None,
                    provider_id: provider.as_str(),
                    model_id,
                    input_tokens: rounded_secs,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd: 0.0,
                    cost_state: "unknown",
                    duration_ms,
                    error_code: Some("AI_PROVIDER_ERROR"),
                    created_at: None,
                },
                true,
            )?;
            return Err(TrpcError::new(
                TrpcCode::BadGateway,
                "Voice provider returned unpriceable audio duration",
            )
            .with_error_code("AI_PROVIDER_ERROR"));
        };

        let audio_secs = out.duration_seconds.unwrap_or(0.0);
        let audit_log_id = settle_completion(
            &db,
            &reservation,
            &RecordAiCallArgs {
                id: None,
                tenant_id: &tenant_id_owned,
                site_id: site_id_owned.as_deref(),
                scope_site_ids: None,
                user_id: Some(&user_id_owned),
                feature: "voiceTranscribe",
                response_mode: None,
                provider_id: provider.as_str(),
                model_id,
                input_tokens: audio_secs.round() as i64,
                output_tokens: 0,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_usd,
                cost_state: "estimated",
                duration_ms,
                error_code: None,
                created_at: None,
            },
            false,
        )?;

        Ok(json!({
            "transcript": out.transcript,
            "language": out.language,
            "audioDurationSeconds": audio_secs,
            "costUsd": cost_usd,
            "durationMs": duration_ms,
            "provider": provider.as_str(),
            "model": model_id,
            "auditLogId": audit_log_id,
        }))
    })
    .await
    {
        Ok(p) => p,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    ok_json(payload)
}

// ============================================================================
// 15. ai.parseCartCommand
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawParseCartCommandInput {
    transcript: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParsedVoiceCartItem {
    product_hint: String,
    quantity: Option<f64>,
    note: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ParsedVoiceCartCommand {
    items: Vec<ParsedVoiceCartItem>,
    confidence: String,
    reason: Option<String>,
}

fn voice_cart_json_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array",
                "maxItems": 50,
                "items": {
                    "type": "object",
                    "properties": {
                        "productHint": { "type": "string", "minLength": 1, "maxLength": 200 },
                        "quantity": { "type": ["number", "null"] },
                        "note": { "type": ["string", "null"], "maxLength": 200 }
                    },
                    "required": ["productHint", "quantity", "note"]
                }
            },
            "confidence": { "type": "string", "enum": ["high", "medium", "low"] },
            "reason": { "type": ["string", "null"] }
        },
        "required": ["items", "confidence", "reason"]
    })
}

pub async fn parse_cart_command(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.parseCartCommand",
        RoleGate::CashierManagerOrAdmin,
        Some("semantic-search"),
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let input: RawParseCartCommandInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    let transcript = input.transcript.trim();
    let tlen = js_string_len(transcript);
    if tlen == 0 || tlen > VOICE_CART_COMMAND_MAX_TRANSCRIPT_CHARS {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid transcript length",
        )
        .with_error_code("AI_VOICE_COMMAND_UNRECOGNIZED")));
    }

    let now = Utc::now();
    let settings = match state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, &tenant_id, now))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };
    if !settings.enabled {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI features are disabled for this tenant",
        )
        .with_error_code("AI_DISABLED")));
    }

    let provider = settings.effective_provider();
    if !is_provider_configured(provider) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Provider {} is not configured", provider.as_str()),
        )
        .with_error_code("AI_PROVIDER_ERROR")));
    }
    if settings.monthly_budget_usd <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI monthly budget is zero",
        )
        .with_error_code("AI_BUDGET_EXCEEDED")));
    }

    let model_id = settings.effective_model_id();
    let started_at = Utc::now().timestamp_millis();

    if let Err(err) = verify_provider_model(provider, &model_id).await {
        let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
        let _ = state.db.with_conn(|conn| {
            record_ai_call(
                conn,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id,
                    site_id: ctx.site_id.as_deref(),
                    scope_site_ids: None,
                    user_id: Some(&user.id),
                    feature: "voiceCartCommand",
                    response_mode: None,
                    provider_id: provider.as_str(),
                    model_id: &model_id,
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd: 0.0,
                    cost_state: "not_incurred",
                    duration_ms,
                    error_code: Some(err.error_code("AI_PROVIDER_ERROR")),
                    created_at: None,
                },
            )
        });
        return ProcedureOutcome::Handled(Err(err.to_domain_trpc_error().unwrap_or_else(|| {
            TrpcError::new(TrpcCode::BadGateway, "Voice parser call failed")
                .with_error_code("AI_PROVIDER_ERROR")
        })));
    }

    let reservation = match reserve_ai_budget(
        &state.db,
        &tenant_id,
        now,
        &AiBudgetAdmissionOptions::default(),
    ) {
        Ok(r) => r,
        Err(e) => return ProcedureOutcome::Handled(Err(map_ai_err(e))),
    };

    let user_prompt = format!(
        "{VOICE_CART_USER_PROMPT_PREFIX}{}",
        serde_json::to_string(transcript).unwrap_or_else(|_| "\"\"".to_string())
    );
    let db = state.db.clone();
    let tenant_id_owned = tenant_id.clone();
    let site_id_owned = ctx.site_id.clone();
    let user_id_owned = user.id.clone();
    let model_id_owned = model_id.clone();
    let remote_cost = provider != AiProviderId::Ollama;

    let (parsed, cost_usd, duration_ms, audit_log_id) = match run_detached_reserved(async move {
        let structured = match call_structured_json(
            provider,
            &model_id_owned,
            VOICE_CART_SYSTEM_PROMPT,
            &user_prompt,
            None,
            "parse_voice_cart_command",
            voice_cart_json_schema(),
        )
        .await
        {
            Ok(s) => s,
            Err(err) => {
                let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
                let usage_opt = match &err {
                    ProviderCallError::ParseFailure { usage, .. } => *usage,
                    _ => None,
                };
                let u = usage_opt.unwrap_or_default();
                let (cost_state, cost_usd, uncertain) = if err.is_ollama_cloud_refusal() {
                    ("not_incurred", 0.0, false)
                } else if !remote_cost {
                    ("local_zero", 0.0, false)
                } else if has_usable_remote_usage(usage_opt.as_ref()) {
                    (
                        "estimated",
                        calculate_cost_usd(provider, &model_id_owned, u),
                        false,
                    )
                } else if err.is_definitive_rejection() {
                    ("not_incurred", 0.0, false)
                } else {
                    ("unknown", 0.0, true)
                };
                settle_completion(
                    &db,
                    &reservation,
                    &RecordAiCallArgs {
                        id: None,
                        tenant_id: &tenant_id_owned,
                        site_id: site_id_owned.as_deref(),
                        scope_site_ids: None,
                        user_id: Some(&user_id_owned),
                        feature: "voiceCartCommand",
                        response_mode: None,
                        provider_id: provider.as_str(),
                        model_id: &model_id_owned,
                        input_tokens: u.input_tokens,
                        output_tokens: u.output_tokens,
                        cache_read_tokens: u.cache_read_tokens,
                        cache_write_tokens: u.cache_write_tokens,
                        cost_usd,
                        cost_state,
                        duration_ms,
                        error_code: Some(err.error_code("AI_PROVIDER_ERROR")),
                        created_at: None,
                    },
                    uncertain,
                )?;
                return Err(err.to_domain_trpc_error().unwrap_or_else(|| {
                    TrpcError::new(TrpcCode::BadGateway, "Voice parser call failed")
                        .with_error_code("AI_PROVIDER_ERROR")
                }));
            }
        };

        let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
        let usage = structured.usage.unwrap_or_default();
        let usable_remote = !remote_cost || has_usable_remote_usage(structured.usage.as_ref());

        let parsed: ParsedVoiceCartCommand =
            match serde_json::from_value::<ParsedVoiceCartCommand>(structured.object) {
                Ok(p)
                    if matches!(p.confidence.as_str(), "high" | "medium" | "low")
                        && p.items.len() <= 50
                        && p.items.iter().all(|item| {
                            let hint_len = item.product_hint.trim().chars().count();
                            (1..=200).contains(&hint_len)
                                && item.quantity.is_none_or(f64::is_finite)
                                && item
                                    .note
                                    .as_deref()
                                    .is_none_or(|n| n.chars().count() <= 200)
                        }) =>
                {
                    p
                }
                _ => {
                    let (cost_state, cost_usd, uncertain) = if !remote_cost {
                        ("local_zero", 0.0, false)
                    } else if usable_remote {
                        (
                            "estimated",
                            calculate_cost_usd(provider, &model_id_owned, usage),
                            false,
                        )
                    } else {
                        ("unknown", 0.0, true)
                    };
                    settle_completion(
                        &db,
                        &reservation,
                        &RecordAiCallArgs {
                            id: None,
                            tenant_id: &tenant_id_owned,
                            site_id: site_id_owned.as_deref(),
                            scope_site_ids: None,
                            user_id: Some(&user_id_owned),
                            feature: "voiceCartCommand",
                            response_mode: None,
                            provider_id: provider.as_str(),
                            model_id: &model_id_owned,
                            input_tokens: usage.input_tokens,
                            output_tokens: usage.output_tokens,
                            cache_read_tokens: usage.cache_read_tokens,
                            cache_write_tokens: usage.cache_write_tokens,
                            cost_usd,
                            cost_state,
                            duration_ms,
                            error_code: Some("AI_PROVIDER_ERROR"),
                            created_at: None,
                        },
                        uncertain,
                    )?;
                    return Err(
                        TrpcError::new(TrpcCode::BadGateway, "Voice parser call failed")
                            .with_error_code("AI_PROVIDER_ERROR"),
                    );
                }
            };

        if !usable_remote {
            settle_completion(
                &db,
                &reservation,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id_owned,
                    site_id: site_id_owned.as_deref(),
                    scope_site_ids: None,
                    user_id: Some(&user_id_owned),
                    feature: "voiceCartCommand",
                    response_mode: None,
                    provider_id: provider.as_str(),
                    model_id: &model_id_owned,
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cache_read_tokens: usage.cache_read_tokens,
                    cache_write_tokens: usage.cache_write_tokens,
                    cost_usd: 0.0,
                    cost_state: "unknown",
                    duration_ms,
                    error_code: Some("AI_PROVIDER_ERROR"),
                    created_at: None,
                },
                true,
            )?;
            return Err(TrpcError::new(
                TrpcCode::BadGateway,
                "Voice parser returned missing or unpriceable token usage",
            )
            .with_error_code("AI_PROVIDER_ERROR"));
        }

        let cost_usd = if remote_cost {
            calculate_cost_usd(provider, &model_id_owned, usage)
        } else {
            0.0
        };
        let cost_state = if remote_cost {
            "estimated"
        } else {
            "local_zero"
        };
        let audit_log_id = settle_completion(
            &db,
            &reservation,
            &RecordAiCallArgs {
                id: None,
                tenant_id: &tenant_id_owned,
                site_id: site_id_owned.as_deref(),
                scope_site_ids: None,
                user_id: Some(&user_id_owned),
                feature: "voiceCartCommand",
                response_mode: None,
                provider_id: provider.as_str(),
                model_id: &model_id_owned,
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                cache_read_tokens: usage.cache_read_tokens,
                cache_write_tokens: usage.cache_write_tokens,
                cost_usd,
                cost_state,
                duration_ms,
                error_code: None,
                created_at: None,
            },
            false,
        )?;
        Ok((parsed, cost_usd, duration_ms, audit_log_id))
    })
    .await
    {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    if parsed.items.is_empty() {
        return ok_json(json!({
            "mode": "unrecognized",
            "transcript": transcript,
            "reason": parsed.reason.unwrap_or_else(|| "No identifiqué productos".to_string()),
            "costUsd": cost_usd,
            "durationMs": duration_ms,
            "provider": provider.as_str(),
            "model": model_id,
            "auditLogId": audit_log_id,
        }));
    }

    let embedded = match state
        .db
        .with_conn(|conn| load_tenant_product_embeddings(conn, &tenant_id))
    {
        Ok(e) => e,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };

    let mut winners: Vec<Option<(String, f64)>> = vec![None; parsed.items.len()];
    if !embedded.is_empty() {
        let hints: Vec<String> = parsed
            .items
            .iter()
            .map(|i| i.product_hint.trim().to_string())
            .collect();
        if let Some(hint_embeds) = embed_texts_for_tenant(
            state,
            &tenant_id,
            ctx.site_id.as_deref(),
            Some(&user.id),
            "voiceProductMatch",
            &hints,
        )
        .await
        {
            for (idx, qvec) in hint_embeds.iter().enumerate() {
                let mut best: Option<(String, f64)> = None;
                for row in &embedded {
                    let sim = cosine_similarity(qvec, &row.embedding);
                    if sim < SEMANTIC_SIMILARITY_FLOOR {
                        continue;
                    }
                    if best.as_ref().is_none_or(|(_, bsim)| sim > *bsim) {
                        best = Some((row.product_id.clone(), sim));
                    }
                }
                if idx < winners.len() {
                    winners[idx] = best;
                }
            }
        }
    }

    let matched_ids: Vec<String> = winners
        .iter()
        .filter_map(|w| w.as_ref().map(|(id, _)| id.clone()))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let summaries: HashMap<String, MatchedCartProductDto> = if matched_ids.is_empty() {
        HashMap::new()
    } else {
        match state.db.with_conn(|conn| {
            hydrate_cart_products(conn, &tenant_id, ctx.site_id.as_deref(), &matched_ids)
        }) {
            Ok(m) => m,
            Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
        }
    };

    let matches: Vec<Value> = parsed
        .items
        .into_iter()
        .enumerate()
        .map(|(idx, item)| {
            let note = item
                .note
                .map(|n| n.trim().to_string())
                .filter(|n| !n.is_empty());
            let product = winners
                .get(idx)
                .and_then(|w| w.as_ref())
                .and_then(|(pid, sim)| {
                    summaries.get(pid).map(|s| {
                        let mut p = s.clone();
                        p.similarity = *sim;
                        p
                    })
                });
            json!({
                "productHint": item.product_hint.trim(),
                "quantity": item.quantity,
                "note": note,
                "product": product,
            })
        })
        .collect();

    let total_duration_ms = (Utc::now().timestamp_millis() - started_at).max(duration_ms);
    ok_json(json!({
        "mode": "parsed",
        "transcript": transcript,
        "matches": matches,
        "confidence": parsed.confidence,
        "costUsd": cost_usd,
        "durationMs": total_duration_ms,
        "provider": provider.as_str(),
        "model": model_id,
        "auditLogId": audit_log_id,
    }))
}

// ============================================================================
// 16. ai.completeTest
// ============================================================================

pub async fn complete_test(state: &AppState, ctx: &RequestContext) -> ProcedureOutcome {
    let (user, tenant_id) =
        match require_role_and_module(state, ctx, "ai.completeTest", RoleGate::Admin, None) {
            Ok(v) => v,
            Err(e) => return ProcedureOutcome::Handled(Err(e)),
        };

    let now = Utc::now();
    let settings = match state
        .db
        .with_conn(|conn| resolve_ai_settings(conn, &tenant_id, now))
    {
        Ok(s) => s,
        Err(e) => return ProcedureOutcome::Handled(Err(TrpcError::from(e))),
    };
    if !settings.enabled {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI features are disabled for this tenant",
        )
        .with_error_code("AI_DISABLED")));
    }

    let provider = settings.effective_provider();
    if !is_provider_configured(provider) {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!(
                "Provider {} is not configured (set the API key env var)",
                provider.as_str()
            ),
        )
        .with_error_code("AI_PROVIDER_ERROR")));
    }
    if settings.monthly_budget_usd <= 0.0 {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "AI monthly budget is zero",
        )
        .with_error_code("AI_BUDGET_EXCEEDED")));
    }

    let model_id = settings.effective_model_id();
    let started_pre = Utc::now().timestamp_millis();
    if let Err(err) = verify_provider_model(provider, &model_id).await {
        let _ = state.db.with_conn(|conn| {
            record_ai_call(
                conn,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id,
                    site_id: ctx.site_id.as_deref(),
                    scope_site_ids: None,
                    user_id: Some(&user.id),
                    feature: "completeTest",
                    response_mode: None,
                    provider_id: provider.as_str(),
                    model_id: &model_id,
                    input_tokens: 0,
                    output_tokens: 0,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cost_usd: 0.0,
                    cost_state: "not_incurred",
                    duration_ms: (Utc::now().timestamp_millis() - started_pre).max(0),
                    error_code: Some(err.error_code("AI_PROVIDER_ERROR")),
                    created_at: None,
                },
            )
        });
        return ProcedureOutcome::Handled(Err(err.to_domain_trpc_error().unwrap_or_else(|| {
            TrpcError::new(TrpcCode::BadGateway, "AI provider call failed")
                .with_error_code("AI_PROVIDER_ERROR")
        })));
    }

    let reservation = match reserve_ai_budget(
        &state.db,
        &tenant_id,
        now,
        &AiBudgetAdmissionOptions::default(),
    ) {
        Ok(r) => r,
        Err(e) => return ProcedureOutcome::Handled(Err(map_ai_err(e))),
    };

    let db = state.db.clone();
    let tenant_id_owned = tenant_id.clone();
    let site_id_owned = ctx.site_id.clone();
    let user_id_owned = user.id.clone();

    let payload = match run_detached_reserved(async move {
        let started_at = Utc::now().timestamp_millis();
        let out = match call_text_completion(
            provider,
            &model_id,
            Some("You are the connection-test endpoint of the Puntovivo POS. Reply with a one-line confirmation."),
            "Reply with the single word: pong",
            32,
        )
        .await
        {
            Ok(v) => v,
            Err(err) => {
                let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
                let cloud_refused = err.is_ollama_cloud_refusal();
                let not_incurred = err.is_definitive_rejection();
                let uncertain = provider != AiProviderId::Ollama && !not_incurred;
                let cost_state = if cloud_refused {
                    "not_incurred"
                } else if provider == AiProviderId::Ollama {
                    "local_zero"
                } else if not_incurred {
                    "not_incurred"
                } else {
                    "unknown"
                };
                settle_completion(
                    &db,
                    &reservation,
                    &RecordAiCallArgs {
                        id: None,
                        tenant_id: &tenant_id_owned,
                        site_id: site_id_owned.as_deref(),
                        scope_site_ids: None,
                        user_id: Some(&user_id_owned),
                        feature: "completeTest",
                        response_mode: None,
                        provider_id: provider.as_str(),
                        model_id: &model_id,
                        input_tokens: 0,
                        output_tokens: 0,
                        cache_read_tokens: 0,
                        cache_write_tokens: 0,
                        cost_usd: 0.0,
                        cost_state,
                        duration_ms,
                        error_code: Some(err.error_code("AI_PROVIDER_ERROR")),
                        created_at: None,
                    },
                    uncertain,
                )?;
                return Err(err.to_domain_trpc_error().unwrap_or_else(|| {
                    TrpcError::new(TrpcCode::BadGateway, "AI provider call failed")
                        .with_error_code("AI_PROVIDER_ERROR")
                }));
            }
        };

        let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
        let usage = out.usage.unwrap_or_default();
        if provider != AiProviderId::Ollama && !has_usable_remote_usage(out.usage.as_ref()) {
            settle_completion(
                &db,
                &reservation,
                &RecordAiCallArgs {
                    id: None,
                    tenant_id: &tenant_id_owned,
                    site_id: site_id_owned.as_deref(),
                    scope_site_ids: None,
                    user_id: Some(&user_id_owned),
                    feature: "completeTest",
                    response_mode: None,
                    provider_id: provider.as_str(),
                    model_id: &model_id,
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cache_read_tokens: usage.cache_read_tokens,
                    cache_write_tokens: usage.cache_write_tokens,
                    cost_usd: 0.0,
                    cost_state: "unknown",
                    duration_ms,
                    error_code: Some("AI_PROVIDER_ERROR"),
                    created_at: None,
                },
                true,
            )?;
            return Err(TrpcError::new(
                TrpcCode::BadGateway,
                "AI provider returned no billable usage",
            )
            .with_error_code("AI_PROVIDER_ERROR"));
        }

        let cost_usd = calculate_cost_usd(provider, &model_id, usage);
        let cost_state = if provider == AiProviderId::Ollama {
            "local_zero"
        } else {
            "estimated"
        };
        settle_completion(
            &db,
            &reservation,
            &RecordAiCallArgs {
                id: None,
                tenant_id: &tenant_id_owned,
                site_id: site_id_owned.as_deref(),
                scope_site_ids: None,
                user_id: Some(&user_id_owned),
                feature: "completeTest",
                response_mode: None,
                provider_id: provider.as_str(),
                model_id: &model_id,
                input_tokens: usage.input_tokens,
                output_tokens: usage.output_tokens,
                cache_read_tokens: usage.cache_read_tokens,
                cache_write_tokens: usage.cache_write_tokens,
                cost_usd,
                cost_state,
                duration_ms,
                error_code: None,
                created_at: None,
            },
            false,
        )?;

        Ok(json!({
            "text": out.text,
            "costUsd": cost_usd,
            "durationMs": duration_ms,
            "provider": provider.as_str(),
            "model": model_id,
        }))
    })
    .await
    {
        Ok(p) => p,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    ok_json(payload)
}

// ============================================================================
// 17. ai.reconcileBudgetHold
// ============================================================================

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawReconcileBudgetHoldInput {
    cost_usd: f64,
    note: String,
}

pub async fn reconcile_budget_hold(
    state: &AppState,
    ctx: &RequestContext,
    raw_input: Option<Value>,
) -> ProcedureOutcome {
    let (user, tenant_id) = match require_role_and_module(
        state,
        ctx,
        "ai.reconcileBudgetHold",
        RoleGate::Admin,
        None,
    ) {
        Ok(v) => v,
        Err(e) => return ProcedureOutcome::Handled(Err(e)),
    };

    let input: RawReconcileBudgetHoldInput =
        match serde_json::from_value(raw_input.unwrap_or(Value::Null)) {
            Ok(v) => v,
            Err(e) => {
                return ProcedureOutcome::Handled(Err(TrpcError::new(
                    TrpcCode::BadRequest,
                    format!("Invalid input: {e}"),
                )));
            }
        };
    let note = input.note.trim();
    let note_len = js_string_len(note);
    if !input.cost_usd.is_finite()
        || !(0.0..=100_000.0).contains(&input.cost_usd)
        || !(3..=500).contains(&note_len)
    {
        return ProcedureOutcome::Handled(Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Invalid reconciliation costUsd or note",
        )));
    }

    match reconcile_ai_budget_hold(
        &state.db,
        state.audit_anchor.as_ref(),
        &tenant_id,
        &user.id,
        input.cost_usd,
        note,
        Utc::now(),
    ) {
        Ok(dto) => ok_json(dto),
        Err(e) => ProcedureOutcome::Handled(Err(map_ai_err(e))),
    }
}
