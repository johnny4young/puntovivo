//! Native Rust HTTP clients for Anthropic, OpenAI, Ollama, and AWS Textract
//! (SigV4), plus Ollama local-only enforcement and PDF single-page preflight.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock, RwLock};
use std::time::Duration;

use base64::Engine as _;
use chrono::Utc;
use hmac::{Hmac, Mac};
use pv_db::ai::{
    AI_BUDGET_PENDING_TTL_MS, AiProviderId, OllamaModelLocality, TokenUsage,
    classify_ollama_model_in_tags, is_ollama_cloud_host, is_ollama_cloud_model_name,
    normalize_ollama_base_url,
};
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::error::{TrpcCode, TrpcError};

pub const AI_CALL_DEADLINE_SECS: u64 = 60;
/// A 100-line invoice needs about 5,000 tokens. At the 128,000 tokens per hour that Anthropic's SDK
/// assumes, the cap is reached before the deadline, so a long answer ends with a known cost.
const STRUCTURED_CALL_DEADLINE_SECS: u64 = 300;
const STRUCTURED_MAX_OUTPUT_TOKENS: u64 = 10_000;
const _: () =
    assert!(STRUCTURED_MAX_OUTPUT_TOKENS * 3600 / 128_000 < STRUCTURED_CALL_DEADLINE_SECS);
const _: () = assert!(STRUCTURED_CALL_DEADLINE_SECS * 1000 < AI_BUDGET_PENDING_TTL_MS as u64);
pub const AI_EMBEDDING_DEADLINE_SECS: u64 = 10;
pub const AI_EMBEDDING_BATCH_DEADLINE_SECS: u64 = 30;
const OLLAMA_TAGS_TIMEOUT_SECS: u64 = 5;
const OLLAMA_TAGS_CACHE_TTL_MS: i64 = 5_000;
const OLLAMA_MAX_TAGS_BYTES: usize = 5 * 1024 * 1024;
const AI_MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Same schedules as the Node runtime: the AI SDK default for embeddings, its own for `/api/tags`.
const EMBEDDING_RETRY_DELAYS: &[Duration] = &[Duration::from_secs(2), Duration::from_secs(4)];
const OLLAMA_TAGS_RETRY_DELAYS: &[Duration] = &[
    Duration::from_millis(250),
    Duration::from_millis(500),
    Duration::from_secs(1),
    Duration::from_secs(2),
];
const DEFAULT_OLLAMA_BASE_URL: &str = "http://localhost:11434";

const NOT_BILLED_HTTP_STATUSES: &[u16] = &[400, 401, 403, 404, 422, 429];

const TEXTRACT_NOT_BILLED_ERRORS: &[&str] = &[
    "ThrottlingException",
    "ProvisionedThroughputExceededException",
    "AccessDeniedException",
    "UnsupportedDocumentException",
    "BadDocumentException",
    "DocumentTooLargeException",
    "InvalidParameterException",
    "CredentialsProviderError",
];

// ============================================================================
// Provider Call Error Taxonomy
// ============================================================================

#[derive(Debug)]
pub enum ProviderCallError {
    OllamaCloudRefused(String),
    DefinitiveRejection {
        status: Option<u16>,
        message: String,
    },
    ParseFailure {
        usage: Option<TokenUsage>,
        audio_duration_seconds: Option<f64>,
        message: String,
    },
    UncertainFailure {
        status: Option<u16>,
        message: String,
    },
}

impl ProviderCallError {
    pub fn is_ollama_cloud_refusal(&self) -> bool {
        matches!(self, Self::OllamaCloudRefused(_))
    }

    pub fn is_definitive_rejection(&self) -> bool {
        matches!(
            self,
            Self::OllamaCloudRefused(_) | Self::DefinitiveRejection { .. }
        )
    }

    pub fn to_domain_trpc_error(&self) -> Option<TrpcError> {
        match self {
            Self::OllamaCloudRefused(model) => Some(
                TrpcError::new(
                    TrpcCode::BadRequest,
                    format!(
                        "Ollama cloud model \"{model}\" is refused; Ollama is configured for local execution only."
                    ),
                )
                .with_error_code("AI_OLLAMA_CLOUD_MODEL_REFUSED")
                .with_details(json!({ "model": model })),
            ),
            _ => None,
        }
    }

    pub fn error_code(&self, parse_code: &'static str) -> &'static str {
        match self {
            Self::OllamaCloudRefused(_) => "AI_OLLAMA_CLOUD_MODEL_REFUSED",
            Self::ParseFailure { .. } => parse_code,
            Self::DefinitiveRejection { .. } | Self::UncertainFailure { .. } => "AI_PROVIDER_ERROR",
        }
    }
}

// Never follow HTTP redirects on AI provider clients: reqwest does not strip
// `x-api-key` or `x-amz-security-token` on cross-host redirects, and 307/308
// POST redirects risk double-billing.
fn build_http_client(timeout: Duration) -> Result<reqwest::Client, ProviderCallError> {
    reqwest::Client::builder()
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| ProviderCallError::DefinitiveRejection {
            status: None,
            message: format!("HTTP client build failed: {e}"),
        })
}

async fn read_response_bytes_capped(
    mut resp: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, ProviderCallError> {
    let status = resp.status().as_u16();
    if let Some(len) = resp.content_length()
        && len > max_bytes as u64
    {
        return Err(ProviderCallError::UncertainFailure {
            status: Some(status),
            message: format!("{label} response exceeded size limit"),
        });
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(classify_reqwest_error)? {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ProviderCallError::UncertainFailure {
                status: Some(status),
                message: format!("{label} response exceeded size limit"),
            });
        }
        buf.extend_from_slice(&chunk);
    }
    Ok(buf)
}

fn classify_reqwest_error(err: reqwest::Error) -> ProviderCallError {
    if err.is_timeout() {
        return ProviderCallError::UncertainFailure {
            status: None,
            message: "Provider request timed out".to_string(),
        };
    }
    if err.is_connect() {
        return ProviderCallError::DefinitiveRejection {
            status: None,
            message: "Could not connect to AI provider".to_string(),
        };
    }
    ProviderCallError::UncertainFailure {
        status: err.status().map(|s| s.as_u16()),
        message: "AI provider transport error".to_string(),
    }
}

fn classify_http_status(status: u16, label: &str) -> ProviderCallError {
    if NOT_BILLED_HTTP_STATUSES.contains(&status) {
        ProviderCallError::DefinitiveRejection {
            status: Some(status),
            message: format!("{label} rejected request with HTTP {status}"),
        }
    } else {
        ProviderCallError::UncertainFailure {
            status: Some(status),
            message: format!("{label} returned HTTP {status}"),
        }
    }
}

/// Repeats `attempt` after transport failures and the statuses `retry_status` accepts, all within
/// `budget`. A failure that may have been billed outranks a later refusal.
async fn retry_transient<T, Fut>(
    budget: Duration,
    delays: &[Duration],
    retry_status: fn(u16) -> bool,
    attempt: impl Fn() -> Fut,
) -> Result<T, ProviderCallError>
where
    Fut: Future<Output = Result<T, ProviderCallError>>,
{
    let deadline = tokio::time::Instant::now() + budget;
    let mut delays = delays.iter();
    let mut previous: Option<ProviderCallError> = None;
    loop {
        let err = match tokio::time::timeout_at(deadline, attempt()).await {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(err)) => err,
            Err(_) => ProviderCallError::UncertainFailure {
                status: None,
                message: "Provider request timed out".to_string(),
            },
        };
        let transient = match &err {
            ProviderCallError::DefinitiveRejection { status, .. }
            | ProviderCallError::UncertainFailure { status, .. } => status.is_none_or(retry_status),
            _ => false,
        };
        let next_delay = delays
            .next()
            .filter(|d| transient && tokio::time::Instant::now() + **d < deadline);
        let failure = match previous.take() {
            Some(first) if !first.is_definitive_rejection() => first,
            _ => err,
        };
        let Some(delay) = next_delay else {
            return Err(failure);
        };
        previous = Some(failure);
        tokio::time::sleep(*delay).await;
    }
}

// ============================================================================
// Runtime Provider Env Resolution (with safe test override hook)
// ============================================================================

#[derive(Debug, Clone, Default)]
pub struct AiProviderEnvOverrides {
    pub anthropic_base_url: Option<String>,
    pub anthropic_api_key: Option<String>,
    pub openai_base_url: Option<String>,
    pub openai_api_key: Option<String>,
    pub ollama_base_url: Option<String>,
    pub textract_base_url: Option<String>,
    pub textract_prices_usd: Option<String>,
    pub aws_region: Option<String>,
    pub aws_access_key_id: Option<String>,
    pub aws_secret_access_key: Option<String>,
    pub aws_session_token: Option<String>,
}

static PROVIDER_OVERRIDES: OnceLock<RwLock<Option<AiProviderEnvOverrides>>> = OnceLock::new();

fn overrides_lock() -> &'static RwLock<Option<AiProviderEnvOverrides>> {
    PROVIDER_OVERRIDES.get_or_init(|| RwLock::new(None))
}

/// Replaces the process-local provider config overrides (used by contract tests
/// to point at local mock HTTP servers without calling unsafe `set_var`).
pub fn set_ai_provider_env_overrides(overrides: Option<AiProviderEnvOverrides>) {
    if let Ok(mut guard) = overrides_lock().write() {
        *guard = overrides;
    }
    clear_ollama_tags_cache();
}

fn read_override(f: impl FnOnce(&AiProviderEnvOverrides) -> Option<&String>) -> Option<String> {
    let guard = overrides_lock().read().ok()?;
    let ov = guard.as_ref()?;
    f(ov).cloned()
}

fn env_or_override(
    env_key: &str,
    getter: impl FnOnce(&AiProviderEnvOverrides) -> Option<&String>,
) -> Option<String> {
    if let Some(val) = read_override(getter) {
        let trimmed = val.trim().to_string();
        return (!trimmed.is_empty()).then_some(trimmed);
    }
    std::env::var(env_key)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn is_provider_configured(provider: AiProviderId) -> bool {
    match provider {
        AiProviderId::Anthropic => {
            env_or_override("ANTHROPIC_API_KEY", |o| o.anthropic_api_key.as_ref()).is_some()
        }
        AiProviderId::Openai => {
            env_or_override("OPENAI_API_KEY", |o| o.openai_api_key.as_ref()).is_some()
        }
        AiProviderId::Ollama => true,
    }
}

/// A configured base URL already carries its version path (`https://proxy/v1`), as the AI SDK
/// expects. Only the official host may be written without it.
fn versioned_base_url(configured: Option<String>, official_host: &str) -> String {
    configured
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty() && s != official_host)
        .unwrap_or_else(|| format!("{official_host}/v1"))
}

fn anthropic_base_url() -> String {
    versioned_base_url(
        env_or_override("ANTHROPIC_BASE_URL", |o| o.anthropic_base_url.as_ref()),
        "https://api.anthropic.com",
    )
}

fn anthropic_api_key() -> Result<String, ProviderCallError> {
    env_or_override("ANTHROPIC_API_KEY", |o| o.anthropic_api_key.as_ref()).ok_or_else(|| {
        ProviderCallError::DefinitiveRejection {
            status: None,
            message: "ANTHROPIC_API_KEY is not set".to_string(),
        }
    })
}

fn openai_base_url() -> String {
    versioned_base_url(
        env_or_override("OPENAI_BASE_URL", |o| o.openai_base_url.as_ref()),
        "https://api.openai.com",
    )
}

fn openai_api_key() -> Result<String, ProviderCallError> {
    env_or_override("OPENAI_API_KEY", |o| o.openai_api_key.as_ref()).ok_or_else(|| {
        ProviderCallError::DefinitiveRejection {
            status: None,
            message: "OPENAI_API_KEY is not set".to_string(),
        }
    })
}

fn ollama_raw_base_url() -> String {
    env_or_override("OLLAMA_BASE_URL", |o| o.ollama_base_url.as_ref())
        .unwrap_or_else(|| DEFAULT_OLLAMA_BASE_URL.to_string())
}

// ============================================================================
// Ollama Local-Only Guard & `/api/tags` Cache
// ============================================================================

struct OllamaTagsCache {
    base_url: String,
    fetched_at_ms: i64,
    payload: Value,
}

static OLLAMA_TAGS_CACHE: OnceLock<Mutex<Option<OllamaTagsCache>>> = OnceLock::new();
static OLLAMA_TAGS_GEN: AtomicU64 = AtomicU64::new(0);

fn tags_cache() -> &'static Mutex<Option<OllamaTagsCache>> {
    OLLAMA_TAGS_CACHE.get_or_init(|| Mutex::new(None))
}

pub fn clear_ollama_tags_cache() {
    OLLAMA_TAGS_GEN.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut guard) = tags_cache().lock() {
        *guard = None;
    }
}

pub fn assert_ollama_local_config(model_id: &str) -> Result<String, ProviderCallError> {
    let raw_base = ollama_raw_base_url();
    if is_ollama_cloud_model_name(model_id) || is_ollama_cloud_host(&raw_base) {
        return Err(ProviderCallError::OllamaCloudRefused(model_id.to_string()));
    }
    normalize_ollama_base_url(&raw_base).map_err(|msg| ProviderCallError::DefinitiveRejection {
        status: None,
        message: msg,
    })
}

pub async fn verify_ollama_model_locality(
    model_id: &str,
    retry: bool,
) -> Result<String, ProviderCallError> {
    let base_url = assert_ollama_local_config(model_id)?;
    let now_ms = Utc::now().timestamp_millis();

    if let Ok(guard) = tags_cache().lock()
        && let Some(ref cached) = *guard
        && cached.base_url == base_url
        && now_ms >= cached.fetched_at_ms
        && now_ms - cached.fetched_at_ms < OLLAMA_TAGS_CACHE_TTL_MS
    {
        match classify_ollama_model_in_tags(model_id, &cached.payload) {
            OllamaModelLocality::Local => return Ok(base_url),
            OllamaModelLocality::Remote => {
                return Err(ProviderCallError::OllamaCloudRefused(model_id.to_string()));
            }
            OllamaModelLocality::Absent | OllamaModelLocality::Invalid => {}
        }
    }

    let req_gen = OLLAMA_TAGS_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let client = build_http_client(Duration::from_secs(OLLAMA_TAGS_TIMEOUT_SECS))?;
    let url = format!("{base_url}/api/tags");
    let body = retry_transient(
        Duration::from_secs(OLLAMA_TAGS_TIMEOUT_SECS),
        if retry { OLLAMA_TAGS_RETRY_DELAYS } else { &[] },
        |status| status >= 500,
        || async {
            let resp = client
                .get(&url)
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if status != 200 {
                return Err(classify_http_status(status, "Ollama /api/tags"));
            }
            read_response_bytes_capped(resp, OLLAMA_MAX_TAGS_BYTES, "Ollama /api/tags").await
        },
    )
    .await?;
    let payload: Value =
        serde_json::from_slice(&body).map_err(|_| ProviderCallError::UncertainFailure {
            status: Some(200),
            message: "Ollama /api/tags returned invalid JSON".to_string(),
        })?;

    let classification = classify_ollama_model_in_tags(model_id, &payload);
    if classification == OllamaModelLocality::Invalid {
        return Err(ProviderCallError::UncertainFailure {
            status: Some(200),
            message: "Ollama /api/tags returned invalid payload".to_string(),
        });
    }

    let completed_ms = Utc::now().timestamp_millis();
    if let Ok(mut guard) = tags_cache().lock()
        && OLLAMA_TAGS_GEN.load(Ordering::SeqCst) == req_gen
    {
        *guard = Some(OllamaTagsCache {
            base_url: base_url.clone(),
            fetched_at_ms: completed_ms,
            payload,
        });
    }

    match classification {
        OllamaModelLocality::Local => Ok(base_url),
        OllamaModelLocality::Remote => {
            Err(ProviderCallError::OllamaCloudRefused(model_id.to_string()))
        }
        OllamaModelLocality::Absent => Err(ProviderCallError::DefinitiveRejection {
            status: None,
            message: "Ollama model is not installed in /api/tags".to_string(),
        }),
        OllamaModelLocality::Invalid => unreachable!(),
    }
}

pub async fn verify_provider_model(
    provider: AiProviderId,
    model_id: &str,
    retry: bool,
) -> Result<(), ProviderCallError> {
    if provider == AiProviderId::Ollama {
        verify_ollama_model_locality(model_id, retry).await?;
    }
    Ok(())
}

// ============================================================================
// Usage Parsing Helpers
// ============================================================================

fn parse_non_neg_i64(v: Option<&Value>) -> Option<i64> {
    let n = v?.as_i64()?;
    (n >= 0).then_some(n)
}

pub fn has_usable_remote_usage(usage: Option<&TokenUsage>) -> bool {
    let Some(u) = usage else {
        return false;
    };
    u.input_tokens >= 0
        && u.output_tokens >= 0
        && u.cache_read_tokens >= 0
        && u.cache_write_tokens >= 0
        && (u.input_tokens + u.output_tokens + u.cache_read_tokens + u.cache_write_tokens) > 0
}

fn parse_anthropic_usage(body: &Value) -> Option<TokenUsage> {
    let u = body.get("usage")?.as_object()?;
    let input_tokens = parse_non_neg_i64(u.get("input_tokens"))?;
    let output_tokens = parse_non_neg_i64(u.get("output_tokens"))?;
    let cache_read_tokens = match u.get("cache_read_input_tokens") {
        None | Some(Value::Null) => 0,
        Some(v) => parse_non_neg_i64(Some(v))?,
    };
    let cache_write_tokens = match u.get("cache_creation_input_tokens") {
        None | Some(Value::Null) => 0,
        Some(v) => parse_non_neg_i64(Some(v))?,
    };
    Some(TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    })
}

fn parse_openai_usage(body: &Value) -> Option<TokenUsage> {
    let u = body.get("usage")?.as_object()?;
    let prompt_tokens =
        parse_non_neg_i64(u.get("prompt_tokens").or_else(|| u.get("input_tokens")))?;
    let output_tokens = parse_non_neg_i64(
        u.get("completion_tokens")
            .or_else(|| u.get("output_tokens")),
    )?;
    let details = u
        .get("prompt_tokens_details")
        .or_else(|| u.get("input_tokens_details"))
        .and_then(Value::as_object);
    let cache_read_tokens = details
        .and_then(|d| d.get("cached_tokens"))
        .and_then(|v| parse_non_neg_i64(Some(v)))
        .unwrap_or(0);
    let cache_write_tokens = details
        .and_then(|d| d.get("cache_write_tokens"))
        .and_then(|v| parse_non_neg_i64(Some(v)))
        .unwrap_or(0);
    let no_cache = (prompt_tokens - cache_read_tokens - cache_write_tokens).max(0);
    Some(TokenUsage {
        input_tokens: no_cache,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
    })
}

fn parse_ollama_usage(body: &Value) -> TokenUsage {
    let input_tokens = body
        .get("prompt_eval_count")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    let output_tokens = body
        .get("eval_count")
        .and_then(Value::as_i64)
        .unwrap_or(0)
        .max(0);
    TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
    }
}

fn strip_json_fences(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = match rest.find('\n') {
            Some(idx) => &rest[idx + 1..],
            None => rest,
        };
        return after_lang
            .trim_end()
            .strip_suffix("```")
            .unwrap_or(after_lang)
            .trim();
    }
    trimmed
}

// ============================================================================
// 1. Plain Text Completion (`ai.completeTest`)
// ============================================================================

pub struct TextCompletionOutput {
    pub text: String,
    pub usage: Option<TokenUsage>,
}

pub async fn call_text_completion(
    provider: AiProviderId,
    model_id: &str,
    system: Option<&str>,
    prompt: &str,
    max_output_tokens: u32,
) -> Result<TextCompletionOutput, ProviderCallError> {
    match provider {
        AiProviderId::Anthropic => {
            let api_key = anthropic_api_key()?;
            let client = build_http_client(Duration::from_secs(AI_CALL_DEADLINE_SECS))?;
            let mut body = json!({
                "model": model_id,
                "max_tokens": max_output_tokens,
                "messages": [{ "role": "user", "content": prompt }],
            });
            if let Some(sys) = system {
                body["system"] = json!([{
                    "type": "text",
                    "text": sys,
                    "cache_control": { "type": "ephemeral" }
                }]);
            }
            if model_id == "claude-haiku-5-5" {
                body["thinking"] = json!({ "type": "disabled" });
            }
            let resp = client
                .post(format!("{}/messages", anthropic_base_url()))
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(classify_http_status(status, "Anthropic"));
            }
            let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "Anthropic").await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "Anthropic returned invalid JSON".to_string(),
                })?;
            let text = parsed
                .get("content")
                .and_then(Value::as_array)
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                        .filter_map(|b| b.get("text").and_then(Value::as_str))
                        .collect::<Vec<_>>()
                        .join("")
                })
                .unwrap_or_default();
            let usage = parse_anthropic_usage(&parsed);
            Ok(TextCompletionOutput { text, usage })
        }
        AiProviderId::Openai => {
            let api_key = openai_api_key()?;
            let client = build_http_client(Duration::from_secs(AI_CALL_DEADLINE_SECS))?;
            let mut messages = Vec::new();
            if let Some(sys) = system {
                messages.push(json!({ "role": "system", "content": sys }));
            }
            messages.push(json!({ "role": "user", "content": prompt }));
            let mut body = json!({
                "model": model_id,
                "messages": messages,
            });
            if model_id == "gpt-6-luna" {
                body["max_completion_tokens"] = json!(max_output_tokens);
                body["reasoning_effort"] = json!("none");
            } else {
                body["max_tokens"] = json!(max_output_tokens);
            }
            let resp = client
                .post(format!("{}/chat/completions", openai_base_url()))
                .header(AUTHORIZATION, format!("Bearer {api_key}"))
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(classify_http_status(status, "OpenAI"));
            }
            let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "OpenAI").await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "OpenAI returned invalid JSON".to_string(),
                })?;
            let text = parsed
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|c| c.get("message"))
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let usage = parse_openai_usage(&parsed);
            Ok(TextCompletionOutput { text, usage })
        }
        AiProviderId::Ollama => {
            let base_url = verify_ollama_model_locality(model_id, false).await?;
            let client = build_http_client(Duration::from_secs(AI_CALL_DEADLINE_SECS))?;
            let mut messages = Vec::new();
            if let Some(sys) = system {
                messages.push(json!({ "role": "system", "content": sys }));
            }
            messages.push(json!({ "role": "user", "content": prompt }));
            let body = json!({
                "model": model_id.trim(),
                "messages": messages,
                "stream": false,
                "options": { "num_predict": max_output_tokens },
            });
            let resp = client
                .post(format!("{base_url}/api/chat"))
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(classify_http_status(status, "Ollama"));
            }
            let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "Ollama").await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "Ollama returned invalid JSON".to_string(),
                })?;
            let text = parsed
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let usage = Some(parse_ollama_usage(&parsed));
            Ok(TextCompletionOutput { text, usage })
        }
    }
}

// ============================================================================
// 2. Multi-Step Tool Calling (`ai.copilot.chat`)
// ============================================================================

#[derive(Debug, Clone)]
pub struct ToolCallRequest {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone)]
pub struct ToolResultMessage {
    pub tool_call_id: String,
    pub name: String,
    pub output_json: String,
}

#[derive(Debug, Clone)]
pub enum CopilotStepMessage {
    User(String),
    Assistant {
        text: Option<String>,
        tool_calls: Vec<ToolCallRequest>,
    },
    ToolResults(Vec<ToolResultMessage>),
}

pub struct CopilotStepOutput {
    pub text: String,
    pub tool_calls: Vec<ToolCallRequest>,
    pub usage: Option<TokenUsage>,
}

fn copilot_tools_anthropic() -> Value {
    json!([
        {
            "name": "getCurrentSiteContext",
            "description": "Return the active site and bounded analytics window for this chat.",
            "input_schema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "runReadOnlySQL",
            "description": "Run one read-only SELECT query against tenant-scoped sales analytics snapshot tables. CTEs are unsupported.",
            "input_schema": {
                "type": "object",
                "properties": {
                    "query": { "type": "string", "minLength": 1, "maxLength": 3000 }
                },
                "required": ["query"],
                "additionalProperties": false
            }
        }
    ])
}

fn copilot_tools_openai() -> Value {
    json!([
        {
            "type": "function",
            "function": {
                "name": "getCurrentSiteContext",
                "description": "Return the active site and bounded analytics window for this chat.",
                "parameters": {
                    "type": "object",
                    "properties": {},
                    "additionalProperties": false
                }
            }
        },
        {
            "type": "function",
            "function": {
                "name": "runReadOnlySQL",
                "description": "Run one read-only SELECT query against tenant-scoped sales analytics snapshot tables. CTEs are unsupported.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": { "type": "string", "minLength": 1, "maxLength": 3000 }
                    },
                    "required": ["query"],
                    "additionalProperties": false
                }
            }
        }
    ])
}

pub async fn call_copilot_step(
    provider: AiProviderId,
    model_id: &str,
    system: &str,
    history: &[CopilotStepMessage],
    max_output_tokens: u32,
    timeout: Duration,
) -> Result<CopilotStepOutput, ProviderCallError> {
    if timeout.is_zero() {
        return Err(ProviderCallError::UncertainFailure {
            status: None,
            message: "Provider request timed out".to_string(),
        });
    }
    match provider {
        AiProviderId::Anthropic => {
            let api_key = anthropic_api_key()?;
            let client = build_http_client(timeout)?;
            let mut api_msgs = Vec::new();
            for msg in history {
                match msg {
                    CopilotStepMessage::User(text) => {
                        api_msgs.push(json!({ "role": "user", "content": text }));
                    }
                    CopilotStepMessage::Assistant { text, tool_calls } => {
                        let mut blocks = Vec::new();
                        if let Some(t) = text
                            && !t.is_empty()
                        {
                            blocks.push(json!({ "type": "text", "text": t }));
                        }
                        for tc in tool_calls {
                            blocks.push(json!({
                                "type": "tool_use",
                                "id": tc.id,
                                "name": tc.name,
                                "input": tc.arguments,
                            }));
                        }
                        api_msgs.push(json!({ "role": "assistant", "content": blocks }));
                    }
                    CopilotStepMessage::ToolResults(results) => {
                        let blocks: Vec<Value> = results
                            .iter()
                            .map(|r| {
                                json!({
                                    "type": "tool_result",
                                    "tool_use_id": r.tool_call_id,
                                    "content": r.output_json,
                                })
                            })
                            .collect();
                        api_msgs.push(json!({ "role": "user", "content": blocks }));
                    }
                }
            }

            let mut body = json!({
                "model": model_id,
                "max_tokens": max_output_tokens,
                "system": [{
                    "type": "text",
                    "text": system,
                    "cache_control": { "type": "ephemeral" }
                }],
                "tools": copilot_tools_anthropic(),
                "messages": api_msgs,
            });
            if model_id == "claude-haiku-5-5" {
                body["thinking"] = json!({ "type": "disabled" });
            }

            let resp = client
                .post(format!("{}/messages", anthropic_base_url()))
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(classify_http_status(status, "Anthropic"));
            }
            let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "Anthropic").await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "Anthropic returned invalid JSON".to_string(),
                })?;
            let mut text_parts = Vec::new();
            let mut tool_calls = Vec::new();
            if let Some(blocks) = parsed.get("content").and_then(Value::as_array) {
                for block in blocks {
                    match block.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(t) = block.get("text").and_then(Value::as_str) {
                                text_parts.push(t);
                            }
                        }
                        Some("tool_use") => {
                            if let (Some(id), Some(name)) = (
                                block.get("id").and_then(Value::as_str),
                                block.get("name").and_then(Value::as_str),
                            ) {
                                tool_calls.push(ToolCallRequest {
                                    id: id.to_string(),
                                    name: name.to_string(),
                                    arguments: block
                                        .get("input")
                                        .cloned()
                                        .unwrap_or_else(|| json!({})),
                                });
                            }
                        }
                        _ => {}
                    }
                }
            }
            let usage = parse_anthropic_usage(&parsed);
            Ok(CopilotStepOutput {
                text: text_parts.join(""),
                tool_calls,
                usage,
            })
        }
        AiProviderId::Openai => {
            let api_key = openai_api_key()?;
            let client = build_http_client(timeout)?;
            let mut api_msgs = vec![json!({ "role": "system", "content": system })];
            for msg in history {
                match msg {
                    CopilotStepMessage::User(text) => {
                        api_msgs.push(json!({ "role": "user", "content": text }));
                    }
                    CopilotStepMessage::Assistant { text, tool_calls } => {
                        let tcs: Vec<Value> = tool_calls
                            .iter()
                            .map(|tc| {
                                json!({
                                    "id": tc.id,
                                    "type": "function",
                                    "function": {
                                        "name": tc.name,
                                        "arguments": tc.arguments.to_string(),
                                    }
                                })
                            })
                            .collect();
                        let mut m = json!({
                            "role": "assistant",
                            "content": text.clone().unwrap_or_default(),
                        });
                        if !tcs.is_empty() {
                            m["tool_calls"] = Value::Array(tcs);
                        }
                        api_msgs.push(m);
                    }
                    CopilotStepMessage::ToolResults(results) => {
                        for r in results {
                            api_msgs.push(json!({
                                "role": "tool",
                                "tool_call_id": r.tool_call_id,
                                "content": r.output_json,
                            }));
                        }
                    }
                }
            }

            let mut body = json!({
                "model": model_id,
                "messages": api_msgs,
                "tools": copilot_tools_openai(),
            });
            if model_id == "gpt-6-luna" {
                body["max_completion_tokens"] = json!(max_output_tokens);
                body["reasoning_effort"] = json!("none");
            } else {
                body["max_tokens"] = json!(max_output_tokens);
            }
            let resp = client
                .post(format!("{}/chat/completions", openai_base_url()))
                .header(AUTHORIZATION, format!("Bearer {api_key}"))
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(classify_http_status(status, "OpenAI"));
            }
            let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "OpenAI").await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "OpenAI returned invalid JSON".to_string(),
                })?;
            let msg = parsed
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|c| c.get("message"));
            let text = msg
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut tool_calls = Vec::new();
            if let Some(tcs) = msg
                .and_then(|m| m.get("tool_calls"))
                .and_then(Value::as_array)
            {
                for tc in tcs {
                    let id = tc
                        .get("id")
                        .and_then(Value::as_str)
                        .unwrap_or("call_1")
                        .to_string();
                    let func = tc.get("function");
                    if let Some(name) = func.and_then(|f| f.get("name")).and_then(Value::as_str) {
                        let args = match func.and_then(|f| f.get("arguments")) {
                            Some(Value::String(s)) => {
                                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                            }
                            Some(other) => other.clone(),
                            None => json!({}),
                        };
                        tool_calls.push(ToolCallRequest {
                            id,
                            name: name.to_string(),
                            arguments: args,
                        });
                    }
                }
            }
            let usage = parse_openai_usage(&parsed);
            Ok(CopilotStepOutput {
                text,
                tool_calls,
                usage,
            })
        }
        AiProviderId::Ollama => {
            let base_url = verify_ollama_model_locality(model_id, false).await?;
            let client = build_http_client(timeout)?;
            let mut api_msgs = vec![json!({ "role": "system", "content": system })];
            for msg in history {
                match msg {
                    CopilotStepMessage::User(text) => {
                        api_msgs.push(json!({ "role": "user", "content": text }));
                    }
                    CopilotStepMessage::Assistant { text, tool_calls } => {
                        let tcs: Vec<Value> = tool_calls
                            .iter()
                            .map(|tc| {
                                json!({
                                    "function": {
                                        "name": tc.name,
                                        "arguments": tc.arguments,
                                    }
                                })
                            })
                            .collect();
                        let mut m = json!({
                            "role": "assistant",
                            "content": text.clone().unwrap_or_default(),
                        });
                        if !tcs.is_empty() {
                            m["tool_calls"] = Value::Array(tcs);
                        }
                        api_msgs.push(m);
                    }
                    CopilotStepMessage::ToolResults(results) => {
                        for r in results {
                            api_msgs.push(json!({
                                "role": "tool",
                                "content": r.output_json,
                            }));
                        }
                    }
                }
            }

            let body = json!({
                "model": model_id.trim(),
                "messages": api_msgs,
                "tools": copilot_tools_openai(),
                "stream": false,
                "options": { "num_predict": max_output_tokens },
            });
            let resp = client
                .post(format!("{base_url}/api/chat"))
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(classify_http_status(status, "Ollama"));
            }
            let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "Ollama").await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "Ollama returned invalid JSON".to_string(),
                })?;
            let msg = parsed.get("message");
            let text = msg
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let mut tool_calls = Vec::new();
            if let Some(tcs) = msg
                .and_then(|m| m.get("tool_calls"))
                .and_then(Value::as_array)
            {
                for (idx, tc) in tcs.iter().enumerate() {
                    if let Some(func) = tc.get("function")
                        && let Some(name) = func.get("name").and_then(Value::as_str)
                    {
                        let args = match func.get("arguments") {
                            Some(Value::String(s)) => {
                                serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!({}))
                            }
                            Some(other) => other.clone(),
                            None => json!({}),
                        };
                        tool_calls.push(ToolCallRequest {
                            id: format!("ollama_call_{idx}"),
                            name: name.to_string(),
                            arguments: args,
                        });
                    }
                }
            }
            let usage = Some(parse_ollama_usage(&parsed));
            Ok(CopilotStepOutput {
                text,
                tool_calls,
                usage,
            })
        }
    }
}

// ============================================================================
// 3. Structured JSON Extraction (Vision OCR + Voice Cart Parser)
// ============================================================================

pub struct StructuredJsonOutput {
    pub object: Value,
    pub usage: Option<TokenUsage>,
}

pub struct FileAttachment<'a> {
    pub base64: &'a str,
    pub mime_type: &'a str,
}

/// Limits Claude structured outputs reject (`maxItems`) or ignore (string lengths).
const DESCRIBED_LIMITS: [(&str, &str); 3] = [
    ("minLength", "min length"),
    ("maxLength", "max length"),
    ("maxItems", "max items"),
];

/// Closes every object and, like the AI SDK, moves limits into the description. Callers must
/// check those limits on the parsed answer.
fn anthropic_output_schema(schema: &Value) -> Value {
    match schema {
        Value::Object(fields) => {
            let mut out: Map<String, Value> = fields
                .iter()
                .filter(|(key, _)| DESCRIBED_LIMITS.iter().all(|(limit, _)| key != limit))
                .map(|(key, value)| (key.clone(), anthropic_output_schema(value)))
                .collect();
            let limits: Vec<String> = DESCRIBED_LIMITS
                .iter()
                .filter_map(|(key, label)| Some(format!("{label}: {}", fields.get(*key)?)))
                .collect();
            if !limits.is_empty() {
                out.insert(
                    "description".to_string(),
                    json!(format!("{}.", limits.join("; "))),
                );
            }
            if fields.get("type").and_then(Value::as_str) == Some("object") {
                out.insert("additionalProperties".to_string(), json!(false));
            }
            Value::Object(out)
        }
        Value::Array(items) => items.iter().map(anthropic_output_schema).collect(),
        other => other.clone(),
    }
}

pub async fn call_structured_json(
    provider: AiProviderId,
    model_id: &str,
    system: &str,
    user_text: &str,
    attachment: Option<FileAttachment<'_>>,
    schema_name: &str,
    json_schema: Value,
) -> Result<StructuredJsonOutput, ProviderCallError> {
    match provider {
        AiProviderId::Anthropic => {
            let api_key = anthropic_api_key()?;
            let client = build_http_client(Duration::from_secs(STRUCTURED_CALL_DEADLINE_SECS))?;
            let mut content = vec![json!({ "type": "text", "text": user_text })];
            if let Some(att) = attachment {
                if att.mime_type == "application/pdf" {
                    content.push(json!({
                        "type": "document",
                        "source": {
                            "type": "base64",
                            "media_type": "application/pdf",
                            "data": att.base64
                        }
                    }));
                } else {
                    content.push(json!({
                        "type": "image",
                        "source": {
                            "type": "base64",
                            "media_type": att.mime_type,
                            "data": att.base64
                        }
                    }));
                }
            }
            let mut body = json!({
                "model": model_id,
                "max_tokens": STRUCTURED_MAX_OUTPUT_TOKENS,
                "system": [{
                    "type": "text",
                    "text": system,
                    "cache_control": { "type": "ephemeral" }
                }],
                "output_config": {
                    "format": {
                        "type": "json_schema",
                        "schema": anthropic_output_schema(&json_schema),
                    }
                },
                "messages": [{ "role": "user", "content": content }],
            });
            if model_id == "claude-haiku-5-5" {
                body["thinking"] = json!({ "type": "disabled" });
            }
            let resp = client
                .post(format!("{}/messages", anthropic_base_url()))
                .header("x-api-key", api_key)
                .header("anthropic-version", "2023-06-01")
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(classify_http_status(status, "Anthropic"));
            }
            let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "Anthropic").await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "Anthropic returned invalid JSON".to_string(),
                })?;
            let usage = parse_anthropic_usage(&parsed);
            let complete = !matches!(
                parsed.get("stop_reason").and_then(Value::as_str),
                Some("max_tokens" | "refusal")
            );
            if complete && let Some(blocks) = parsed.get("content").and_then(Value::as_array) {
                let text: String = blocks
                    .iter()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                    .filter_map(|b| b.get("text").and_then(Value::as_str))
                    .collect();
                if let Ok(obj) = serde_json::from_str::<Value>(strip_json_fences(&text)) {
                    return Ok(StructuredJsonOutput { object: obj, usage });
                }
            }
            Err(ProviderCallError::ParseFailure {
                usage,
                audio_duration_seconds: None,
                message: "No object generated".to_string(),
            })
        }
        AiProviderId::Openai => {
            let api_key = openai_api_key()?;
            let client = build_http_client(Duration::from_secs(STRUCTURED_CALL_DEADLINE_SECS))?;
            let user_content = if let Some(att) = attachment {
                if att.mime_type == "application/pdf" {
                    json!([
                        { "type": "text", "text": user_text },
                        {
                            "type": "file",
                            "file": {
                                "filename": "invoice.pdf",
                                "file_data": format!("data:application/pdf;base64,{}", att.base64)
                            }
                        }
                    ])
                } else {
                    json!([
                        { "type": "text", "text": user_text },
                        {
                            "type": "image_url",
                            "image_url": {
                                "url": format!("data:{};base64,{}", att.mime_type, att.base64)
                            }
                        }
                    ])
                }
            } else {
                Value::String(user_text.to_string())
            };
            let mut body = json!({
                "model": model_id,
                "messages": [
                    { "role": "system", "content": system },
                    { "role": "user", "content": user_content }
                ],
                "response_format": {
                    "type": "json_schema",
                    "json_schema": {
                        "name": schema_name,
                        "schema": json_schema,
                    }
                }
            });
            if model_id == "gpt-6-luna" {
                body["reasoning_effort"] = json!("none");
            }
            let resp = client
                .post(format!("{}/chat/completions", openai_base_url()))
                .header(AUTHORIZATION, format!("Bearer {api_key}"))
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(classify_http_status(status, "OpenAI"));
            }
            let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "OpenAI").await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "OpenAI returned invalid JSON".to_string(),
                })?;
            let usage = parse_openai_usage(&parsed);
            let content = parsed
                .get("choices")
                .and_then(Value::as_array)
                .and_then(|arr| arr.first())
                .and_then(|c| c.get("message"))
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let obj = serde_json::from_str::<Value>(strip_json_fences(content)).map_err(|_| {
                ProviderCallError::ParseFailure {
                    usage,
                    audio_duration_seconds: None,
                    message: "No object generated".to_string(),
                }
            })?;
            Ok(StructuredJsonOutput { object: obj, usage })
        }
        AiProviderId::Ollama => {
            let base_url = verify_ollama_model_locality(model_id, false).await?;
            let client = build_http_client(Duration::from_secs(STRUCTURED_CALL_DEADLINE_SECS))?;
            let mut user_msg = json!({
                "role": "user",
                "content": user_text,
            });
            if let Some(att) = attachment {
                user_msg["images"] = json!([att.base64]);
            }
            let body = json!({
                "model": model_id.trim(),
                "messages": [
                    { "role": "system", "content": system },
                    user_msg
                ],
                "format": json_schema,
                "stream": false,
            });
            let resp = client
                .post(format!("{base_url}/api/chat"))
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string())
                .send()
                .await
                .map_err(classify_reqwest_error)?;
            let status = resp.status().as_u16();
            if !(200..300).contains(&status) {
                return Err(classify_http_status(status, "Ollama"));
            }
            let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "Ollama").await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "Ollama returned invalid JSON".to_string(),
                })?;
            let usage = Some(parse_ollama_usage(&parsed));
            let content = parsed
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let obj = serde_json::from_str::<Value>(strip_json_fences(content)).map_err(|_| {
                ProviderCallError::ParseFailure {
                    usage,
                    audio_duration_seconds: None,
                    message: "No object generated".to_string(),
                }
            })?;
            Ok(StructuredJsonOutput { object: obj, usage })
        }
    }
}

// ============================================================================
// 4. Embeddings (`ai.matchInvoiceLines`, `ai.parseCartCommand`)
// ============================================================================

pub struct EmbeddingsBatchOutput {
    pub embeddings: Vec<Vec<f64>>,
    pub tokens: Option<i64>,
}

pub async fn call_embedding_one(
    provider: AiProviderId,
    model_id: &str,
    value: &str,
) -> Result<EmbeddingsBatchOutput, ProviderCallError> {
    call_embeddings_impl(
        provider,
        model_id,
        &[value.to_string()],
        Duration::from_secs(AI_EMBEDDING_DEADLINE_SECS),
        false,
    )
    .await
}

pub async fn call_embeddings_batch(
    provider: AiProviderId,
    model_id: &str,
    values: &[String],
) -> Result<EmbeddingsBatchOutput, ProviderCallError> {
    call_embeddings_impl(
        provider,
        model_id,
        values,
        Duration::from_secs(AI_EMBEDDING_BATCH_DEADLINE_SECS),
        true,
    )
    .await
}

async fn call_embeddings_impl(
    provider: AiProviderId,
    model_id: &str,
    values: &[String],
    timeout: Duration,
    retry: bool,
) -> Result<EmbeddingsBatchOutput, ProviderCallError> {
    let delays: &[Duration] = if retry { EMBEDDING_RETRY_DELAYS } else { &[] };
    match provider {
        AiProviderId::Openai => {
            let api_key = openai_api_key()?;
            let client = build_http_client(timeout)?;
            let body = json!({
                "model": model_id,
                "input": values,
            });
            let (status, raw) = retry_transient(
                timeout,
                delays,
                |status| matches!(status, 408 | 409 | 429) || status >= 500,
                || async {
                    let resp = client
                        .post(format!("{}/embeddings", openai_base_url()))
                        .header(AUTHORIZATION, format!("Bearer {api_key}"))
                        .header(CONTENT_TYPE, "application/json")
                        .body(body.to_string())
                        .send()
                        .await
                        .map_err(classify_reqwest_error)?;
                    let status = resp.status().as_u16();
                    if !(200..300).contains(&status) {
                        return Err(classify_http_status(status, "OpenAI embeddings"));
                    }
                    let raw = read_response_bytes_capped(
                        resp,
                        AI_MAX_RESPONSE_BYTES,
                        "OpenAI embeddings",
                    )
                    .await?;
                    Ok((status, raw))
                },
            )
            .await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "OpenAI embeddings returned invalid JSON".to_string(),
                })?;
            let data = parsed
                .get("data")
                .and_then(Value::as_array)
                .ok_or_else(|| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "OpenAI embeddings missing data array".to_string(),
                })?;
            let mut indexed: Vec<(usize, Vec<f64>)> = Vec::with_capacity(data.len());
            for (pos, entry) in data.iter().enumerate() {
                let idx = entry
                    .get("index")
                    .and_then(Value::as_u64)
                    .map(|u| u as usize)
                    .unwrap_or(pos);
                let vec: Vec<f64> = entry
                    .get("embedding")
                    .and_then(Value::as_array)
                    .ok_or_else(|| ProviderCallError::UncertainFailure {
                        status: Some(status),
                        message: "OpenAI embedding entry invalid".to_string(),
                    })?
                    .iter()
                    .map(|val| {
                        val.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
                            ProviderCallError::UncertainFailure {
                                status: Some(status),
                                message: "OpenAI embedding entry contains non-numeric value"
                                    .to_string(),
                            }
                        })
                    })
                    .collect::<Result<Vec<f64>, _>>()?;
                indexed.push((idx, vec));
            }
            indexed.sort_by_key(|(idx, _)| *idx);
            let embeddings: Vec<Vec<f64>> = indexed.into_iter().map(|(_, v)| v).collect();
            let tokens = parsed
                .get("usage")
                .and_then(|u| u.get("prompt_tokens").or_else(|| u.get("total_tokens")))
                .and_then(|v| parse_non_neg_i64(Some(v)))
                .filter(|&t| t > 0);
            Ok(EmbeddingsBatchOutput { embeddings, tokens })
        }
        AiProviderId::Ollama => {
            let base_url = verify_ollama_model_locality(model_id, retry).await?;
            let client = build_http_client(timeout)?;
            let body = json!({
                "model": model_id.trim(),
                "input": values,
            });
            let (status, raw) = retry_transient(
                timeout,
                delays,
                |status| matches!(status, 408 | 409 | 429) || status >= 500,
                || async {
                    let resp = client
                        .post(format!("{base_url}/api/embed"))
                        .header(CONTENT_TYPE, "application/json")
                        .body(body.to_string())
                        .send()
                        .await
                        .map_err(classify_reqwest_error)?;
                    let status = resp.status().as_u16();
                    if !(200..300).contains(&status) {
                        return Err(classify_http_status(status, "Ollama embed"));
                    }
                    let raw =
                        read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "Ollama embed")
                            .await?;
                    Ok((status, raw))
                },
            )
            .await?;
            let parsed: Value =
                serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "Ollama embed returned invalid JSON".to_string(),
                })?;
            let arr = parsed
                .get("embeddings")
                .and_then(Value::as_array)
                .ok_or_else(|| ProviderCallError::UncertainFailure {
                    status: Some(status),
                    message: "Ollama embed missing embeddings array".to_string(),
                })?;
            let mut embeddings = Vec::with_capacity(arr.len());
            for row in arr {
                let vec: Vec<f64> = row
                    .as_array()
                    .ok_or_else(|| ProviderCallError::UncertainFailure {
                        status: Some(status),
                        message: "Ollama embedding row invalid".to_string(),
                    })?
                    .iter()
                    .map(|val| {
                        val.as_f64().filter(|n| n.is_finite()).ok_or_else(|| {
                            ProviderCallError::UncertainFailure {
                                status: Some(status),
                                message: "Ollama embedding row contains non-numeric value"
                                    .to_string(),
                            }
                        })
                    })
                    .collect::<Result<Vec<f64>, _>>()?;
                embeddings.push(vec);
            }
            let tokens = parsed
                .get("prompt_eval_count")
                .and_then(Value::as_i64)
                .unwrap_or(0)
                .max(0);
            Ok(EmbeddingsBatchOutput {
                embeddings,
                tokens: Some(tokens),
            })
        }
        AiProviderId::Anthropic => Err(ProviderCallError::DefinitiveRejection {
            status: None,
            message: "Anthropic does not support embeddings".to_string(),
        }),
    }
}

// ============================================================================
// 5. Audio Transcription (OpenAI Whisper via Manual Multipart)
// ============================================================================

pub struct TranscriptionOutput {
    pub transcript: String,
    pub language: Option<String>,
    pub duration_seconds: Option<f64>,
}

fn extension_for_audio_mime(mime_type: &str) -> &'static str {
    match mime_type {
        "audio/webm" => "webm",
        "audio/mp4" => "mp4",
        "audio/mpeg" => "mp3",
        "audio/wav" => "wav",
        "audio/m4a" | "audio/x-m4a" => "m4a",
        "audio/ogg" => "ogg",
        _ => "bin",
    }
}

fn build_whisper_multipart(
    boundary: &str,
    model_id: &str,
    audio_bytes: &[u8],
    mime_type: &str,
) -> Vec<u8> {
    let ext = extension_for_audio_mime(mime_type);
    let mut body = Vec::with_capacity(audio_bytes.len() + 512);

    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(
        format!(
            "Content-Disposition: form-data; name=\"file\"; filename=\"audio.{ext}\"\r\n\
             Content-Type: {mime_type}\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(audio_bytes);
    body.extend_from_slice(b"\r\n");

    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"model\"\r\n\r\n");
    body.extend_from_slice(model_id.as_bytes());
    body.extend_from_slice(b"\r\n");

    body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
    body.extend_from_slice(b"Content-Disposition: form-data; name=\"response_format\"\r\n\r\n");
    body.extend_from_slice(b"verbose_json\r\n");

    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    body
}

pub async fn call_openai_transcription(
    model_id: &str,
    audio_bytes: &[u8],
    mime_type: &str,
) -> Result<TranscriptionOutput, ProviderCallError> {
    if mime_type.contains('\r') || mime_type.contains('\n') || mime_type.trim().is_empty() {
        return Err(ProviderCallError::DefinitiveRejection {
            status: None,
            message: "Invalid audio MIME type".to_string(),
        });
    }
    let api_key = openai_api_key()?;
    let client = build_http_client(Duration::from_secs(AI_CALL_DEADLINE_SECS))?;
    let boundary = format!("----pvWhisperBoundary{}", pv_db::nanoid_21());
    let multipart_bytes = build_whisper_multipart(&boundary, model_id, audio_bytes, mime_type);

    let resp = client
        .post(format!("{}/audio/transcriptions", openai_base_url()))
        .header(AUTHORIZATION, format!("Bearer {api_key}"))
        .header(
            CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(multipart_bytes)
        .send()
        .await
        .map_err(classify_reqwest_error)?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(classify_http_status(status, "OpenAI transcription"));
    }
    let raw =
        read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "OpenAI transcription").await?;
    let parsed: Value =
        serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
            status: Some(status),
            message: "OpenAI transcription returned invalid JSON".to_string(),
        })?;

    let transcript = parsed
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let language = parsed
        .get("language")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let duration_seconds = parsed.get("duration").and_then(Value::as_f64);

    if transcript.trim().is_empty() {
        return Err(ProviderCallError::ParseFailure {
            usage: None,
            audio_duration_seconds: duration_seconds,
            message: "No transcript generated".to_string(),
        });
    }

    Ok(TranscriptionOutput {
        transcript,
        language,
        duration_seconds,
    })
}

// ============================================================================
// 6. PDF Single-Page Preflight & AWS Textract (Native AWS SigV4)
// ============================================================================

/// Validates a PDF payload before paid Textract extraction:
/// - rejects non-PDF or structurally invalid payloads (`AI_VISION_PDF_INVALID`)
/// - rejects PDFs whose page count is not exactly 1 (`AI_VISION_PDF_PAGE_LIMIT`)
pub fn assert_single_page_pdf(document_base64: &str) -> Result<(), TrpcError> {
    let invalid = || {
        TrpcError::new(
            TrpcCode::BadRequest,
            "Invoice PDF could not be validated before extraction",
        )
        .with_error_code("AI_VISION_PDF_INVALID")
    };
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(document_base64.trim())
        .map_err(|_| invalid())?;
    if bytes.len() < 8 || !bytes.starts_with(b"%PDF-") {
        return Err(invalid());
    }
    if !bytes.windows(5).any(|w| w == b"%%EOF") {
        return Err(invalid());
    }

    // Parse indirect objects (`N G obj ... endobj`) and deduplicate by `(N, G)`
    // so incremental updates (e.g. digitally signed 1-page LATAM invoices) overwrite
    // earlier revisions instead of double-counting `/Type /Page` entries.
    let objects = parse_pdf_indirect_objects(&bytes);
    if objects.is_empty() {
        return Err(invalid());
    }

    let mut page_obj_count = 0usize;
    let mut pages_tree_max_count: Option<usize> = None;
    for body in objects.values() {
        let stripped = strip_pdf_stream_body(body);
        if has_pdf_type_token(stripped, b"/Page") {
            page_obj_count += 1;
        }
        if has_pdf_type_token(stripped, b"/Pages")
            && let Some(count) = extract_pdf_count_in_dict(stripped)
        {
            pages_tree_max_count = Some(pages_tree_max_count.map_or(count, |prev| prev.max(count)));
        }
    }

    let page_count = match (page_obj_count, pages_tree_max_count) {
        (0, None) => return Err(invalid()),
        (0, Some(tree_count)) => tree_count,
        (objs, None) => objs,
        (objs, Some(tree_count)) => {
            if objs != 1 || tree_count != 1 {
                objs.max(tree_count)
            } else {
                1
            }
        }
    };

    if page_count != 1 {
        return Err(TrpcError::new(
            TrpcCode::BadRequest,
            "Synchronous invoice extraction accepts exactly one PDF page",
        )
        .with_error_code("AI_VISION_PDF_PAGE_LIMIT"));
    }
    Ok(())
}

fn is_pdf_delimiter(b: u8) -> bool {
    b.is_ascii_whitespace()
        || matches!(
            b,
            b'/' | b'<' | b'>' | b'[' | b']' | b'(' | b')' | b'{' | b'}' | b'%'
        )
}

fn parse_pdf_indirect_objects(bytes: &[u8]) -> HashMap<(u32, u32), &[u8]> {
    let mut map = HashMap::new();
    let mut i = 0usize;
    let len = bytes.len();
    while i < len {
        if bytes[i] == b'%' {
            while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            continue;
        }
        if bytes[i].is_ascii_digit() && (i == 0 || is_pdf_delimiter(bytes[i - 1])) {
            let num_start = i;
            while i < len && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let num_end = i;
            if i < len && bytes[i].is_ascii_whitespace() {
                while i < len && bytes[i].is_ascii_whitespace() {
                    i += 1;
                }
                let gen_start = i;
                while i < len && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                let gen_end = i;
                if gen_end > gen_start && i < len && bytes[i].is_ascii_whitespace() {
                    while i < len && bytes[i].is_ascii_whitespace() {
                        i += 1;
                    }
                    if bytes[i..].starts_with(b"obj")
                        && bytes.get(i + 3).is_none_or(|&b| is_pdf_delimiter(b))
                    {
                        let body_start = i + 3;
                        // With no `endobj` left, later headers would only rescan the same tail.
                        let Some(rel_end) =
                            bytes[body_start..].windows(6).position(|w| w == b"endobj")
                        else {
                            return map;
                        };
                        let body_end = body_start + rel_end;
                        if let (Ok(num), Ok(gen_num)) = (
                            std::str::from_utf8(&bytes[num_start..num_end])
                                .unwrap_or("")
                                .parse::<u32>(),
                            std::str::from_utf8(&bytes[gen_start..gen_end])
                                .unwrap_or("")
                                .parse::<u32>(),
                        ) {
                            map.insert((num, gen_num), &bytes[body_start..body_end]);
                        }
                        i = body_end + 6;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    map
}

fn strip_pdf_stream_body(body: &[u8]) -> &[u8] {
    if let Some(pos) = body.windows(6).position(|w| w == b"stream") {
        &body[..pos]
    } else {
        body
    }
}

fn has_pdf_type_token(dict_bytes: &[u8], expected_type: &[u8]) -> bool {
    let mut i = 0usize;
    while i + 5 <= dict_bytes.len() {
        if dict_bytes[i..].starts_with(b"/Type")
            && dict_bytes.get(i + 5).is_none_or(|&b| is_pdf_delimiter(b))
        {
            let mut j = i + 5;
            while j < dict_bytes.len() && dict_bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if dict_bytes[j..].starts_with(expected_type)
                && dict_bytes
                    .get(j + expected_type.len())
                    .is_none_or(|&b| is_pdf_delimiter(b))
            {
                return true;
            }
            i = j;
        } else {
            i += 1;
        }
    }
    false
}

fn extract_pdf_count_in_dict(dict_bytes: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    while i + 6 <= dict_bytes.len() {
        if dict_bytes[i..].starts_with(b"/Count")
            && dict_bytes.get(i + 6).is_none_or(|&b| is_pdf_delimiter(b))
        {
            let mut j = i + 6;
            while j < dict_bytes.len() && dict_bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            let d_start = j;
            while j < dict_bytes.len() && dict_bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > d_start
                && let Ok(n) = std::str::from_utf8(&dict_bytes[d_start..j])
                    .unwrap_or("")
                    .parse::<usize>()
            {
                return Some(n);
            }
            i = j;
        } else {
            i += 1;
        }
    }
    None
}

pub struct TextractPriceConfig {
    pub region: String,
    pub usd_per_page: f64,
}

pub fn resolve_textract_price_config() -> Result<TextractPriceConfig, TrpcError> {
    let region = env_or_override("AWS_REGION", |o| o.aws_region.as_ref())
        .or_else(|| {
            std::env::var("AWS_DEFAULT_REGION")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "us-east-1".to_string());
    let raw = env_or_override("PUNTOVIVO_TEXTRACT_ANALYZE_EXPENSE_PRICES_USD", |o| {
        o.textract_prices_usd.as_ref()
    });
    let usd_per_page = raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| v.as_object()?.get(&region)?.as_f64());

    match usd_per_page {
        Some(p) if p.is_finite() && p > 0.0 => Ok(TextractPriceConfig {
            region,
            usd_per_page: p,
        }),
        _ => Err(TrpcError::new(
            TrpcCode::BadRequest,
            format!("Textract AnalyzeExpense page price is not configured for AWS region {region}"),
        )
        .with_error_code("AI_PROVIDER_ERROR")),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceOcrLineDto {
    pub description: String,
    pub quantity: Option<f64>,
    pub unit_price: Option<f64>,
    pub total_line: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceOcrDto {
    pub supplier_name: Option<String>,
    pub supplier_tax_id: Option<String>,
    pub invoice_number: Option<String>,
    pub invoice_date: Option<String>,
    pub currency_code: Option<String>,
    pub lines: Vec<InvoiceOcrLineDto>,
    pub subtotal: Option<f64>,
    pub tax_amount: Option<f64>,
    pub total: Option<f64>,
}

pub struct TextractExtractionOutput {
    pub invoice: InvoiceOcrDto,
    pub cost_usd: f64,
    pub duration_ms: i64,
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC accepts any key length");
    mac.update(data);
    mac.finalize().into_bytes().to_vec()
}

fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

#[allow(clippy::too_many_arguments)]
fn sign_aws_sigv4_headers(
    host: &str,
    canonical_uri: &str,
    region: &str,
    service: &str,
    target: &str,
    payload: &[u8],
    access_key: &str,
    secret_key: &str,
    session_token: Option<&str>,
) -> Result<HeaderMap, ProviderCallError> {
    let invalid_cfg = |field: &str| ProviderCallError::DefinitiveRejection {
        status: None,
        message: format!("Invalid AWS SigV4 configuration in {field}"),
    };
    let now = Utc::now();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = now.format("%Y%m%d").to_string();
    let payload_hash = sha256_hex(payload);

    let amz_date_hv = HeaderValue::from_str(&amz_date).map_err(|_| invalid_cfg("x-amz-date"))?;
    let target_hv = HeaderValue::from_str(target).map_err(|_| invalid_cfg("x-amz-target"))?;
    let payload_hash_hv =
        HeaderValue::from_str(&payload_hash).map_err(|_| invalid_cfg("x-amz-content-sha256"))?;
    let session_token_hv = match session_token {
        Some(tok) => {
            Some(HeaderValue::from_str(tok).map_err(|_| invalid_cfg("AWS_SESSION_TOKEN"))?)
        }
        None => None,
    };

    let mut canonical_headers_vec: Vec<(&str, String)> = vec![
        ("content-type", "application/x-amz-json-1.1".to_string()),
        ("host", host.to_string()),
        ("x-amz-content-sha256", payload_hash.clone()),
        ("x-amz-date", amz_date.clone()),
        ("x-amz-target", target.to_string()),
    ];
    if let Some(tok) = session_token {
        canonical_headers_vec.push(("x-amz-security-token", tok.to_string()));
    }
    canonical_headers_vec.sort_by(|a, b| a.0.cmp(b.0));

    let canonical_headers: String = canonical_headers_vec
        .iter()
        .map(|(k, v)| format!("{k}:{v}\n"))
        .collect();
    let signed_headers: String = canonical_headers_vec
        .iter()
        .map(|(k, _)| *k)
        .collect::<Vec<_>>()
        .join(";");

    let canonical_request =
        format!("POST\n{canonical_uri}\n\n{canonical_headers}\n{signed_headers}\n{payload_hash}");
    let credential_scope = format!("{date_stamp}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(
        format!("AWS4{secret_key}").as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, region.as_bytes());
    let k_service = hmac_sha256(&k_region, service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex::encode(hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope}, SignedHeaders={signed_headers}, Signature={signature}"
    );
    let auth_hv = HeaderValue::from_str(&authorization)
        .map_err(|_| invalid_cfg("AWS_ACCESS_KEY_ID/AWS_REGION"))?;

    let mut headers = HeaderMap::new();
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/x-amz-json-1.1"),
    );
    headers.insert(HeaderName::from_static("x-amz-date"), amz_date_hv);
    headers.insert(HeaderName::from_static("x-amz-target"), target_hv);
    headers.insert(
        HeaderName::from_static("x-amz-content-sha256"),
        payload_hash_hv,
    );
    if let Some(hv) = session_token_hv {
        headers.insert(HeaderName::from_static("x-amz-security-token"), hv);
    }
    headers.insert(AUTHORIZATION, auth_hv);
    Ok(headers)
}

fn normalize_textract_key(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_underscore = true;
    for ch in raw.chars() {
        let base = match ch {
            'á' | 'à' | 'ä' | 'â' | 'Á' | 'À' | 'Ä' | 'Â' => 'A',
            'é' | 'è' | 'ë' | 'ê' | 'É' | 'È' | 'Ë' | 'Ê' => 'E',
            'í' | 'ì' | 'ï' | 'î' | 'Í' | 'Ì' | 'Ï' | 'Î' => 'I',
            'ó' | 'ò' | 'ö' | 'ô' | 'Ó' | 'Ò' | 'Ö' | 'Ô' => 'O',
            'ú' | 'ù' | 'ü' | 'û' | 'Ú' | 'Ù' | 'Ü' | 'Û' => 'U',
            'ñ' | 'Ñ' => 'N',
            c => c.to_ascii_uppercase(),
        };
        if base.is_ascii_alphanumeric() {
            out.push(base);
            prev_underscore = false;
        } else if !prev_underscore {
            out.push('_');
            prev_underscore = true;
        }
    }
    out.trim_matches('_').to_string()
}

fn parse_textract_money(raw: Option<&str>) -> Option<f64> {
    let raw = raw?;
    let cleaned: String = raw
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, ',' | '.' | '-'))
        .collect();
    if cleaned.is_empty() {
        return None;
    }
    let last_comma = cleaned.rfind(',');
    let last_dot = cleaned.rfind('.');
    let decimal_idx = match (last_comma, last_dot) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };
    if let Some(idx) = decimal_idx
        && cleaned.len() - idx - 1 <= 2
    {
        let int_part: String = cleaned[..idx]
            .chars()
            .filter(|c| c.is_ascii_digit() || *c == '-')
            .collect();
        let dec_part: String = cleaned[idx + 1..]
            .chars()
            .filter(|c| c.is_ascii_digit())
            .collect();
        let parsed = format!("{int_part}.{dec_part}").parse::<f64>().ok()?;
        return parsed.is_finite().then_some(parsed);
    }
    let digits: String = cleaned
        .chars()
        .filter(|c| c.is_ascii_digit() || *c == '-')
        .collect();
    let parsed = digits.parse::<f64>().ok()?;
    parsed.is_finite().then_some(parsed)
}

fn parse_textract_quantity(raw: Option<&str>) -> Option<f64> {
    let raw = raw?;
    let replaced = raw.replace(',', ".");
    let cleaned: String = replaced
        .chars()
        .filter(|c| c.is_ascii_digit() || matches!(c, '.' | '-'))
        .collect();
    let parsed = cleaned.parse::<f64>().ok()?;
    (parsed.is_finite() && parsed > 0.0).then_some(parsed)
}

fn extract_expense_field(field: &Value) -> Option<(String, String)> {
    let key_raw = field
        .get("Type")
        .and_then(|t| t.get("Text"))
        .and_then(Value::as_str)
        .or_else(|| {
            field
                .get("LabelDetection")
                .and_then(|l| l.get("Text"))
                .and_then(Value::as_str)
        })?;
    let key = normalize_textract_key(key_raw);
    let val = field
        .get("ValueDetection")
        .and_then(|v| v.get("Text"))
        .and_then(Value::as_str)?
        .trim();
    if key.is_empty() || val.is_empty() {
        return None;
    }
    Some((key, val.to_string()))
}

fn first_map_value(map: &HashMap<String, String>, keys: &[&str]) -> Option<String> {
    for &k in keys {
        if let Some(v) = map.get(k) {
            return Some(v.clone());
        }
    }
    None
}

fn parse_textract_expense_document(doc: &Value) -> InvoiceOcrDto {
    let mut summary = HashMap::new();
    if let Some(fields) = doc.get("SummaryFields").and_then(Value::as_array) {
        for f in fields {
            if let Some((k, v)) = extract_expense_field(f) {
                summary.insert(k, v);
            }
        }
    }

    let mut lines = Vec::new();
    if let Some(groups) = doc.get("LineItemGroups").and_then(Value::as_array) {
        for g in groups {
            if let Some(items) = g.get("LineItems").and_then(Value::as_array) {
                for item in items {
                    let mut fields = HashMap::new();
                    if let Some(ef) = item.get("LineItemExpenseFields").and_then(Value::as_array) {
                        for f in ef {
                            if let Some((k, v)) = extract_expense_field(f) {
                                fields.insert(k, v);
                            }
                        }
                    }
                    let Some(description) =
                        first_map_value(&fields, &["ITEM", "DESCRIPTION", "PRODUCT_CODE", "NAME"])
                    else {
                        continue;
                    };
                    let quantity = parse_textract_quantity(
                        first_map_value(&fields, &["QUANTITY", "QTY"]).as_deref(),
                    );
                    let unit_price = parse_textract_money(
                        first_map_value(&fields, &["UNIT_PRICE", "PRICE"]).as_deref(),
                    );
                    let total_line = parse_textract_money(
                        first_map_value(&fields, &["EXPENSE_ROW", "TOTAL", "AMOUNT"]).as_deref(),
                    );
                    lines.push(InvoiceOcrLineDto {
                        description,
                        quantity,
                        unit_price,
                        total_line,
                    });
                }
            }
        }
    }

    InvoiceOcrDto {
        supplier_name: first_map_value(
            &summary,
            &["VENDOR_NAME", "SUPPLIER_NAME", "RECEIVER_NAME"],
        ),
        supplier_tax_id: first_map_value(
            &summary,
            &["VENDOR_TAX_ID", "TAX_PAYER_ID", "TAX_ID", "NIT"],
        ),
        invoice_number: first_map_value(
            &summary,
            &[
                "INVOICE_RECEIPT_ID",
                "INVOICE_ID",
                "RECEIPT_ID",
                "DOCUMENT_NUMBER",
            ],
        ),
        invoice_date: first_map_value(
            &summary,
            &["INVOICE_RECEIPT_DATE", "INVOICE_DATE", "RECEIPT_DATE"],
        ),
        currency_code: first_map_value(&summary, &["CURRENCY"]),
        lines,
        subtotal: parse_textract_money(
            first_map_value(&summary, &["SUBTOTAL", "SUB_TOTAL"]).as_deref(),
        ),
        tax_amount: parse_textract_money(
            first_map_value(&summary, &["TAX", "TOTAL_TAX", "IVA"]).as_deref(),
        ),
        total: parse_textract_money(
            first_map_value(&summary, &["TOTAL", "AMOUNT_DUE", "INVOICE_RECEIPT_TOTAL"]).as_deref(),
        ),
    }
}

fn textract_credentials() -> Option<(String, String)> {
    let access_key = env_or_override("AWS_ACCESS_KEY_ID", |o| o.aws_access_key_id.as_ref())?;
    let secret_key = env_or_override("AWS_SECRET_ACCESS_KEY", |o| {
        o.aws_secret_access_key.as_ref()
    })?;
    Some((access_key, secret_key))
}

pub fn require_textract_credentials() -> Result<(), TrpcError> {
    if textract_credentials().is_some() {
        return Ok(());
    }
    Err(TrpcError::new(
        TrpcCode::BadRequest,
        "Textract is not configured (set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY)",
    )
    .with_error_code("AI_PROVIDER_ERROR"))
}

pub async fn call_textract_analyze_expense(
    document_base64: &str,
    region: &str,
    usd_per_page: f64,
) -> Result<TextractExtractionOutput, ProviderCallError> {
    let session_token = env_or_override("AWS_SESSION_TOKEN", |o| o.aws_session_token.as_ref());

    let Some((ak, sk)) = textract_credentials() else {
        // CredentialsProviderError happens before any request is sent -> not billed.
        return Err(ProviderCallError::DefinitiveRejection {
            status: None,
            message: "AWS credentials are not configured for Textract".to_string(),
        });
    };

    let endpoint = env_or_override("TEXTRACT_BASE_URL", |o| o.textract_base_url.as_ref())
        .map(|s| s.trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("https://textract.{region}.amazonaws.com"));

    let parsed_url =
        url::Url::parse(&endpoint).map_err(|_| ProviderCallError::DefinitiveRejection {
            status: None,
            message: "Invalid Textract endpoint URL".to_string(),
        })?;
    let host = match parsed_url.port() {
        Some(p) => format!("{}:{p}", parsed_url.host_str().unwrap_or("")),
        None => parsed_url.host_str().unwrap_or("").to_string(),
    };

    let payload = json!({
        "Document": {
            "Bytes": document_base64
        }
    })
    .to_string();

    let canonical_uri = {
        let p = parsed_url.path();
        if p.ends_with('/') {
            p.to_string()
        } else {
            format!("{p}/")
        }
    };
    let request_url = format!("{endpoint}/");
    let headers = sign_aws_sigv4_headers(
        &host,
        &canonical_uri,
        region,
        "textract",
        "Textract.AnalyzeExpense",
        payload.as_bytes(),
        &ak,
        &sk,
        session_token.as_deref(),
    )?;

    let client = build_http_client(Duration::from_secs(AI_CALL_DEADLINE_SECS))?;
    let started_at = Utc::now().timestamp_millis();
    let resp = client
        .post(request_url)
        .headers(headers)
        .body(payload)
        .send()
        .await
        .map_err(classify_reqwest_error)?;
    let status = resp.status().as_u16();
    let amz_err_type = resp
        .headers()
        .get("x-amzn-errortype")
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let raw = read_response_bytes_capped(resp, AI_MAX_RESPONSE_BYTES, "Textract").await?;

    if !(200..300).contains(&status) {
        let body_type = serde_json::from_slice::<Value>(&raw).ok().and_then(|v| {
            v.get("__type")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });
        let err_name = amz_err_type
            .or(body_type)
            .unwrap_or_default()
            .split('#')
            .next_back()
            .unwrap_or("")
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        if TEXTRACT_NOT_BILLED_ERRORS.contains(&err_name.as_str())
            || NOT_BILLED_HTTP_STATUSES.contains(&status)
        {
            return Err(ProviderCallError::DefinitiveRejection {
                status: Some(status),
                message: format!("Textract rejected request: {err_name}"),
            });
        }
        return Err(ProviderCallError::UncertainFailure {
            status: Some(status),
            message: format!("Textract returned HTTP {status}"),
        });
    }

    let parsed: Value =
        serde_json::from_slice(&raw).map_err(|_| ProviderCallError::UncertainFailure {
            status: Some(status),
            message: "Textract returned invalid JSON".to_string(),
        })?;

    let pages = parsed
        .get("DocumentMetadata")
        .and_then(|m| m.get("Pages"))
        .and_then(Value::as_i64)
        .filter(|&p| p > 0)
        .ok_or_else(|| ProviderCallError::UncertainFailure {
            status: Some(status),
            message: "Textract returned missing or invalid billed page count".to_string(),
        })?;

    let first_doc = parsed
        .get("ExpenseDocuments")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .cloned()
        .unwrap_or_else(|| json!({}));

    let invoice = parse_textract_expense_document(&first_doc);
    let duration_ms = (Utc::now().timestamp_millis() - started_at).max(0);
    Ok(TextractExtractionOutput {
        invoice,
        cost_usd: (pages as f64) * usd_per_page,
        duration_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_preflight_deduplicates_incremental_updates_and_rejects_fakes() {
        // Fake payload with no indirect objects must be rejected as invalid.
        let fake =
            base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4\n/Type /Page\n%%EOF");
        let err = assert_single_page_pdf(&fake).unwrap_err();
        assert_eq!(err.error_code.as_deref(), Some("AI_VISION_PDF_INVALID"));

        // Digitally signed 1-page invoice with incremental update revising obj 2 0.
        let signed_one_page = base64::engine::general_purpose::STANDARD.encode(
            b"%PDF-1.4\n1 0 obj << /Type /Pages /Count 1 >> endobj\n2 0 obj << /Type /Page >> endobj\n%%EOF\n2 0 obj << /Type /Page /Annots [3 0 R] >> endobj\n%%EOF",
        );
        assert!(assert_single_page_pdf(&signed_one_page).is_ok());

        // 2-page PDF with an earlier `/Outlines << /Count 1 >>` must still fail page limit.
        let outlines_plus_two_pages = base64::engine::general_purpose::STANDARD.encode(
            b"%PDF-1.4\n1 0 obj << /Type /Outlines /Count 1 >> endobj\n2 0 obj << /Type /Pages /Count 2 >> endobj\n%%EOF",
        );
        let err = assert_single_page_pdf(&outlines_plus_two_pages).unwrap_err();
        assert_eq!(err.error_code.as_deref(), Some("AI_VISION_PDF_PAGE_LIMIT"));
    }

    #[test]
    fn sigv4_signs_prefixed_uri_and_rejects_invalid_header_chars_without_panicking() {
        let headers = sign_aws_sigv4_headers(
            "proxy.lan",
            "/textract/",
            "us-east-1",
            "textract",
            "Textract.AnalyzeExpense",
            b"{}",
            "AKIA123",
            "SECRET123",
            Some("TOK123"),
        )
        .expect("valid sigv4 headers");
        assert!(headers.get("x-amz-security-token").is_some());
        assert!(
            headers
                .get(AUTHORIZATION)
                .unwrap()
                .to_str()
                .unwrap()
                .contains("x-amz-security-token")
        );

        assert!(
            sign_aws_sigv4_headers(
                "textract.us-east-1.amazonaws.com",
                "/",
                "us-east-1",
                "textract",
                "Textract.AnalyzeExpense",
                b"{}",
                "bad\nkey",
                "SECRET123",
                None,
            )
            .is_err()
        );
        assert!(
            sign_aws_sigv4_headers(
                "textract.us-east-1.amazonaws.com",
                "/",
                "us-east-1",
                "textract",
                "Textract.AnalyzeExpense",
                b"{}",
                "AKIA123",
                "SECRET123",
                Some("bad\rtok"),
            )
            .is_err()
        );
    }

    #[test]
    fn parse_openai_usage_accounts_for_cache_write_tokens() {
        let body = json!({
            "usage": {
                "prompt_tokens": 2000,
                "completion_tokens": 50,
                "prompt_tokens_details": {
                    "cached_tokens": 500,
                    "cache_write_tokens": 1000
                }
            }
        });
        let usage = parse_openai_usage(&body).expect("usage parsed");
        assert_eq!(usage.input_tokens, 500);
        assert_eq!(usage.output_tokens, 50);
        assert_eq!(usage.cache_read_tokens, 500);
        assert_eq!(usage.cache_write_tokens, 1000);
    }

    #[tokio::test]
    async fn openai_transcription_rejects_crlf_in_mime_type() {
        let res = call_openai_transcription("whisper-1", b"audio", "audio/mpeg\r\nX-Test: 1").await;
        assert!(matches!(
            res,
            Err(ProviderCallError::DefinitiveRejection { .. })
        ));
    }

    #[test]
    fn base_urls_follow_the_ai_sdk() {
        const HOST: &str = "https://api.anthropic.com";
        for (configured, expected) in [
            (None, "https://api.anthropic.com/v1"),
            (
                Some("https://api.anthropic.com/"),
                "https://api.anthropic.com/v1",
            ),
            (
                Some("https://api.anthropic.com/v1"),
                "https://api.anthropic.com/v1",
            ),
            (
                Some("https://gateway.test/ai/v1/"),
                "https://gateway.test/ai/v1",
            ),
        ] {
            assert_eq!(
                versioned_base_url(configured.map(str::to_string), HOST),
                expected
            );
        }
    }

    #[test]
    fn unclosed_pdf_objects_are_scanned_once() {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        pdf.extend(b"1 0 obj\n".repeat(40_000));
        pdf.extend(b"%%EOF");
        let encoded = base64::engine::general_purpose::STANDARD.encode(pdf);
        let started = std::time::Instant::now();
        let err = assert_single_page_pdf(&encoded).unwrap_err();
        assert_eq!(err.error_code.as_deref(), Some("AI_VISION_PDF_INVALID"));
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[tokio::test]
    async fn transient_failures_are_retried_and_possible_billing_is_kept() {
        let run = |statuses: &'static [u16]| async move {
            let calls = AtomicU64::new(0);
            let result = retry_transient(
                Duration::from_secs(5),
                &[Duration::from_millis(1), Duration::from_millis(1)],
                |status| status == 429 || status >= 500,
                || {
                    let call = calls.fetch_add(1, Ordering::SeqCst) as usize;
                    async move {
                        match statuses[call] {
                            200 => Ok(()),
                            status => Err(classify_http_status(status, "Test")),
                        }
                    }
                },
            )
            .await;
            (result, calls.load(Ordering::SeqCst))
        };
        assert!(matches!(run(&[503, 429, 200]).await, (Ok(()), 3)));
        assert!(matches!(
            run(&[400]).await,
            (Err(ProviderCallError::DefinitiveRejection { .. }), 1)
        ));
        // The 500 may have been billed, so the later 401 must not release the hold.
        assert!(matches!(
            run(&[500, 401]).await,
            (Err(ProviderCallError::UncertainFailure { .. }), 2)
        ));
    }
}
