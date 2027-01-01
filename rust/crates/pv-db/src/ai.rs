//! AI settings, provider registry & pricing, durable monthly budget holds,
//! audit logging, quotas, vector codec, Colombian invoice normalization,
//! product hydration, and transactional OCR purchase-draft confirmation.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{DateTime, Datelike, Local, SecondsFormat, TimeZone, Utc};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::audit::{AuditAnchorKey, WriteAuditLogArgs, write_audit_log_in_tx};
use crate::companies::read_tenant_settings_json;
use crate::idempotency::hash_canonical_input;
use crate::inventory_write::{
    InventoryWriteError, assert_aggregate_stock_mutation_allowed, round_quantity,
};
use crate::money::round_money;
use crate::purchasing::{PurchaseDetailRecord, get_purchase_record};
use crate::sync::{EnqueueSyncArgs, enqueue_sync_in_tx};
use crate::{DbError, DbPool, nanoid_21, now_iso_utc};

// ============================================================================
// Constants
// ============================================================================

pub const AI_QUOTA_COPILOT: i64 = 800;
pub const AI_QUOTA_INVOICE_OCR: i64 = 200;

/// Crash-orphaned pending admission TTL (10 minutes).
pub const AI_BUDGET_PENDING_TTL_MS: i64 = 10 * 60 * 1000;
pub const AI_BUDGET_ORPHAN_FEATURE: &str = "budgetHoldRecovery";

pub const INVOICE_LINE_SIMILARITY_FLOOR: f64 = 0.85;
pub const SEMANTIC_SIMILARITY_FLOOR: f64 = 0.30;

const VECTOR_MAGIC: &[u8; 4] = b"PVEC";
const VECTOR_FORMAT_VERSION: u8 = 1;
const FLOAT32_ENCODING: u8 = 1;
const VECTOR_HEADER_BYTES: usize = 12;
const FLOAT32_BYTES: usize = 4;
const MAX_VECTOR_DIMENSIONS: usize = 8192;

const HAIKU_5_5_SHORT_PROMPT_LIMIT: i64 = 100_000;
const GPT_6_LUNA_SHORT_PROMPT_LIMIT: i64 = 272_000;

const DEFAULT_ANTHROPIC_MODEL_ID: &str = "claude-haiku-5-5";
const DEFAULT_OPENAI_MODEL_ID: &str = "gpt-6-luna";
const DEFAULT_OPENAI_EMBEDDING_MODEL_ID: &str = "text-embedding-3-small";
const DEFAULT_OPENAI_TRANSCRIPTION_MODEL_ID: &str = "whisper-1";
const DEFAULT_OLLAMA_MODEL_ID: &str = "llama3.2";
const DEFAULT_OLLAMA_EMBEDDING_MODEL_ID: &str = "embeddinggemma";

// ============================================================================
// Errors
// ============================================================================

#[derive(Debug)]
pub enum AiDbError {
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    NotFound {
        error_code: Option<&'static str>,
        message: String,
    },
    Conflict {
        error_code: Option<&'static str>,
        message: String,
    },
    TooManyRequests {
        error_code: &'static str,
        message: String,
        details: Value,
    },
    BadGateway {
        error_code: &'static str,
        message: String,
    },
    Db(DbError),
}

impl AiDbError {
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self::BadRequest {
            error_code: None,
            message: message.into(),
            details: None,
        }
    }

    pub fn bad_request_code(
        error_code: &'static str,
        message: impl Into<String>,
        details: Option<Value>,
    ) -> Self {
        Self::BadRequest {
            error_code: Some(error_code),
            message: message.into(),
            details,
        }
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::NotFound {
            error_code: None,
            message: message.into(),
        }
    }
}

impl From<DbError> for AiDbError {
    fn from(value: DbError) -> Self {
        Self::Db(value)
    }
}

impl From<InventoryWriteError> for AiDbError {
    fn from(value: InventoryWriteError) -> Self {
        match value {
            InventoryWriteError::NotFound(message) => Self::not_found(message),
            InventoryWriteError::BadRequest {
                error_code,
                message,
                details,
            } => Self::BadRequest {
                error_code,
                message,
                details,
            },
            InventoryWriteError::Forbidden {
                error_code,
                message,
            } => Self::bad_request_code(error_code, message, None),
            InventoryWriteError::Conflict {
                error_code,
                message,
            } => Self::Conflict {
                error_code: Some(error_code),
                message,
            },
            InventoryWriteError::ValueInvalid(message) => Self::bad_request(message),
            InventoryWriteError::Db(err) => Self::Db(err),
        }
    }
}

impl From<rusqlite::Error> for AiDbError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

// ============================================================================
// Providers, Models, Retirements & Pricing
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiProviderId {
    Anthropic,
    Openai,
    Ollama,
}

impl AiProviderId {
    pub const DEFAULT: Self = Self::Anthropic;
    pub const ALL: [Self; 3] = [Self::Anthropic, Self::Openai, Self::Ollama];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anthropic => "anthropic",
            Self::Openai => "openai",
            Self::Ollama => "ollama",
        }
    }

    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw {
            "anthropic" => Some(Self::Anthropic),
            "openai" => Some(Self::Openai),
            "ollama" => Some(Self::Ollama),
            _ => None,
        }
    }

    pub fn default_model_id(self) -> &'static str {
        match self {
            Self::Anthropic => DEFAULT_ANTHROPIC_MODEL_ID,
            Self::Openai => DEFAULT_OPENAI_MODEL_ID,
            Self::Ollama => DEFAULT_OLLAMA_MODEL_ID,
        }
    }

    pub fn default_embedding_model_id(self) -> Option<&'static str> {
        match self {
            Self::Anthropic => None,
            Self::Openai => Some(DEFAULT_OPENAI_EMBEDDING_MODEL_ID),
            Self::Ollama => Some(DEFAULT_OLLAMA_EMBEDDING_MODEL_ID),
        }
    }

    pub fn default_transcription_model_id(self) -> Option<&'static str> {
        match self {
            Self::Openai => Some(DEFAULT_OPENAI_TRANSCRIPTION_MODEL_ID),
            Self::Anthropic | Self::Ollama => None,
        }
    }

    pub fn supports_vision(self) -> bool {
        true
    }

    pub fn supports_embeddings(self) -> bool {
        matches!(self, Self::Openai | Self::Ollama)
    }

    pub fn supports_transcription(self) -> bool {
        matches!(self, Self::Openai)
    }

    pub fn is_configured(self) -> bool {
        match self {
            Self::Anthropic => std::env::var("ANTHROPIC_API_KEY")
                .ok()
                .is_some_and(|v| !v.trim().is_empty()),
            Self::Openai => std::env::var("OPENAI_API_KEY")
                .ok()
                .is_some_and(|v| !v.trim().is_empty()),
            Self::Ollama => true,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ModelPricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: f64,
    pub cache_write: f64,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TokenUsage {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
}

const HAIKU_5_5_SHORT_PRICING: ModelPricing = ModelPricing {
    input: 0.1,
    output: 0.5,
    cache_read: 0.01,
    cache_write: 0.125,
};
const HAIKU_5_5_LONG_PRICING: ModelPricing = ModelPricing {
    input: 0.5,
    output: 2.5,
    cache_read: 0.05,
    cache_write: 0.625,
};

const ANTHROPIC_PRICING: &[(&str, ModelPricing)] = &[
    ("claude-haiku-5-5", HAIKU_5_5_LONG_PRICING),
    (
        "claude-haiku-4-5",
        ModelPricing {
            input: 1.0,
            output: 5.0,
            cache_read: 0.1,
            cache_write: 1.25,
        },
    ),
    (
        "claude-haiku-4-5-20251001",
        ModelPricing {
            input: 1.0,
            output: 5.0,
            cache_read: 0.1,
            cache_write: 1.25,
        },
    ),
    (
        "claude-sonnet-5-5",
        ModelPricing {
            input: 2.0,
            output: 10.0,
            cache_read: 0.1,
            cache_write: 2.5,
        },
    ),
    (
        "claude-sonnet-5",
        ModelPricing {
            input: 2.0,
            output: 10.0,
            cache_read: 0.2,
            cache_write: 2.5,
        },
    ),
    (
        "claude-sonnet-4-6",
        ModelPricing {
            input: 3.0,
            output: 15.0,
            cache_read: 0.3,
            cache_write: 3.75,
        },
    ),
    (
        "claude-opus-5-5",
        ModelPricing {
            input: 4.0,
            output: 20.0,
            cache_read: 0.2,
            cache_write: 5.0,
        },
    ),
    (
        "claude-opus-5",
        ModelPricing {
            input: 5.0,
            output: 25.0,
            cache_read: 0.5,
            cache_write: 6.25,
        },
    ),
    (
        "claude-opus-4-8",
        ModelPricing {
            input: 5.0,
            output: 25.0,
            cache_read: 0.5,
            cache_write: 6.25,
        },
    ),
    (
        "claude-opus-4-7",
        ModelPricing {
            input: 5.0,
            output: 25.0,
            cache_read: 0.5,
            cache_write: 6.25,
        },
    ),
    (
        "claude-opus-4-6",
        ModelPricing {
            input: 5.0,
            output: 25.0,
            cache_read: 0.5,
            cache_write: 6.25,
        },
    ),
    (
        "claude-opus-4-5",
        ModelPricing {
            input: 5.0,
            output: 25.0,
            cache_read: 0.5,
            cache_write: 6.25,
        },
    ),
    (
        "claude-opus-4-5-20251101",
        ModelPricing {
            input: 5.0,
            output: 25.0,
            cache_read: 0.5,
            cache_write: 6.25,
        },
    ),
    (
        "claude-fable-5-2",
        ModelPricing {
            input: 8.0,
            output: 40.0,
            cache_read: 0.2,
            cache_write: 10.0,
        },
    ),
    (
        "claude-fable-5-1",
        ModelPricing {
            input: 10.0,
            output: 50.0,
            cache_read: 0.25,
            cache_write: 12.5,
        },
    ),
    (
        "claude-fable-5",
        ModelPricing {
            input: 10.0,
            output: 50.0,
            cache_read: 1.0,
            cache_write: 12.5,
        },
    ),
];

const RETIRED_ANTHROPIC_MODEL_IDS: &[&str] = &[
    "claude-sonnet-4-5",
    "claude-sonnet-4-5-20250929",
    "claude-opus-4-1",
    "claude-opus-4-1-20250805",
    "claude-opus-4-0",
    "claude-opus-4-20250514",
    "claude-sonnet-4-0",
    "claude-sonnet-4-20250514",
    "claude-3-7-sonnet-20250219",
    "claude-3-5-haiku-20241022",
    "claude-3-haiku-20240307",
    "claude-3-5-sonnet-20240620",
    "claude-3-5-sonnet-20241022",
    "claude-3-opus-20240229",
    "claude-3-sonnet-20240229",
    "claude-2.1",
    "claude-2.0",
];

const RETIRING_ANTHROPIC_MODELS: &[(&str, &str)] = &[
    ("claude-opus-4-5", "2027-01-22"),
    ("claude-opus-4-5-20251101", "2027-01-22"),
];

const GPT_6_LUNA_SHORT_PRICING: ModelPricing = ModelPricing {
    input: 0.1,
    output: 0.5,
    cache_read: 0.01,
    cache_write: 0.125,
};
const GPT_6_LUNA_LONG_PRICING: ModelPricing = ModelPricing {
    input: 0.2,
    output: 0.75,
    cache_read: 0.02,
    cache_write: 0.25,
};

const OPENAI_PRICING: &[(&str, ModelPricing)] = &[
    ("gpt-6-luna", GPT_6_LUNA_LONG_PRICING),
    (
        "gpt-4.1-mini",
        ModelPricing {
            input: 0.4,
            output: 1.6,
            cache_read: 0.1,
            cache_write: 0.4,
        },
    ),
    (
        "gpt-4.1-mini-2025-04-14",
        ModelPricing {
            input: 0.4,
            output: 1.6,
            cache_read: 0.1,
            cache_write: 0.4,
        },
    ),
    (
        "gpt-4.1",
        ModelPricing {
            input: 2.0,
            output: 8.0,
            cache_read: 0.5,
            cache_write: 2.0,
        },
    ),
    (
        "gpt-4.1-2025-04-14",
        ModelPricing {
            input: 2.0,
            output: 8.0,
            cache_read: 0.5,
            cache_write: 2.0,
        },
    ),
    (
        "gpt-4o",
        ModelPricing {
            input: 2.5,
            output: 10.0,
            cache_read: 1.25,
            cache_write: 2.5,
        },
    ),
    (
        "gpt-4o-2024-08-06",
        ModelPricing {
            input: 2.5,
            output: 10.0,
            cache_read: 1.25,
            cache_write: 2.5,
        },
    ),
    (
        "gpt-4o-mini",
        ModelPricing {
            input: 0.15,
            output: 0.6,
            cache_read: 0.075,
            cache_write: 0.15,
        },
    ),
    (
        "gpt-4o-mini-2024-07-18",
        ModelPricing {
            input: 0.15,
            output: 0.6,
            cache_read: 0.075,
            cache_write: 0.15,
        },
    ),
    (
        "text-embedding-3-small",
        ModelPricing {
            input: 0.02,
            output: 0.0,
            cache_read: 0.02,
            cache_write: 0.02,
        },
    ),
    (
        "text-embedding-3-large",
        ModelPricing {
            input: 0.13,
            output: 0.0,
            cache_read: 0.13,
            cache_write: 0.13,
        },
    ),
];

const RETIRED_OPENAI_MODEL_IDS: &[&str] = &[
    "gpt-3.5-turbo",
    "gpt-3.5-turbo-0125",
    "gpt-3.5-turbo-1106",
    "gpt-4",
    "gpt-4-0613",
    "gpt-4-turbo",
    "gpt-4-turbo-2024-04-09",
    "gpt-4.1-nano",
    "gpt-4.1-nano-2025-04-14",
    "gpt-4o-2024-05-13",
    "gpt-5",
    "gpt-5-2025-08-07",
    "gpt-5-mini",
    "gpt-5-mini-2025-08-07",
    "gpt-5-nano",
    "gpt-5-nano-2025-08-07",
    "o1",
    "o1-2024-12-17",
    "o3",
    "o3-2025-04-16",
    "o3-mini",
    "o3-mini-2025-01-31",
    "o4-mini",
    "o4-mini-2025-04-16",
];

const RETIRING_OPENAI_MODELS: &[(&str, &str)] = &[
    ("gpt-4.1", "2027-01-14"),
    ("gpt-4.1-2025-04-14", "2027-01-14"),
    ("gpt-4.1-mini", "2027-01-14"),
    ("gpt-4.1-mini-2025-04-14", "2027-01-14"),
    ("gpt-4o", "2027-01-14"),
    ("gpt-4o-2024-08-06", "2027-01-14"),
    ("gpt-4o-2024-11-20", "2027-01-14"),
    ("gpt-4o-mini", "2027-01-14"),
    ("gpt-4o-mini-2024-07-18", "2027-01-14"),
];

pub const OPENAI_TRANSCRIPTION_PRICING: &[(&str, f64)] = &[
    ("whisper-1", 0.006),
    ("gpt-4o-mini-transcribe", 0.003),
    ("gpt-4o-transcribe", 0.006),
    ("gpt-4o-transcribe-diarize", 0.006),
];

pub fn transcription_price_per_minute(provider: AiProviderId, model_id: &str) -> Option<f64> {
    if provider != AiProviderId::Openai {
        return None;
    }
    OPENAI_TRANSCRIPTION_PRICING
        .iter()
        .find(|(id, _)| *id == model_id)
        .map(|(_, price)| *price)
}

fn highest_pricing(table: &[(&str, ModelPricing)]) -> ModelPricing {
    table.iter().fold(
        ModelPricing {
            input: 0.0,
            output: 0.0,
            cache_read: 0.0,
            cache_write: 0.0,
        },
        |acc, (_, row)| ModelPricing {
            input: acc.input.max(row.input),
            output: acc.output.max(row.output),
            cache_read: acc.cache_read.max(row.cache_read),
            cache_write: acc.cache_write.max(row.cache_write),
        },
    )
}

pub fn has_explicit_model_pricing(provider: AiProviderId, model_id: &str) -> bool {
    match provider {
        AiProviderId::Anthropic => ANTHROPIC_PRICING.iter().any(|(id, _)| *id == model_id),
        AiProviderId::Openai => OPENAI_PRICING.iter().any(|(id, _)| *id == model_id),
        AiProviderId::Ollama => true,
    }
}

pub fn calculate_cost_usd(provider: AiProviderId, model_id: &str, usage: TokenUsage) -> f64 {
    let row = match provider {
        AiProviderId::Ollama => return 0.0,
        AiProviderId::Anthropic => {
            if model_id == "claude-haiku-5-5" {
                let prompt_tokens =
                    usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
                if prompt_tokens <= HAIKU_5_5_SHORT_PROMPT_LIMIT {
                    HAIKU_5_5_SHORT_PRICING
                } else {
                    HAIKU_5_5_LONG_PRICING
                }
            } else {
                ANTHROPIC_PRICING
                    .iter()
                    .find(|(id, _)| *id == model_id)
                    .map(|(_, p)| *p)
                    .unwrap_or_else(|| highest_pricing(ANTHROPIC_PRICING))
            }
        }
        AiProviderId::Openai => {
            if model_id == "gpt-6-luna" {
                let prompt_tokens =
                    usage.input_tokens + usage.cache_read_tokens + usage.cache_write_tokens;
                if prompt_tokens <= GPT_6_LUNA_SHORT_PROMPT_LIMIT {
                    GPT_6_LUNA_SHORT_PRICING
                } else {
                    GPT_6_LUNA_LONG_PRICING
                }
            } else {
                OPENAI_PRICING
                    .iter()
                    .find(|(id, _)| *id == model_id)
                    .map(|(_, p)| *p)
                    .unwrap_or_else(|| highest_pricing(OPENAI_PRICING))
            }
        }
    };
    (usage.input_tokens as f64 / 1_000_000.0) * row.input
        + (usage.output_tokens as f64 / 1_000_000.0) * row.output
        + (usage.cache_read_tokens as f64 / 1_000_000.0) * row.cache_read
        + (usage.cache_write_tokens as f64 / 1_000_000.0) * row.cache_write
}

pub fn is_retired_model(provider: AiProviderId, model_id: &str, now: DateTime<Utc>) -> bool {
    let today_utc = now.format("%Y-%m-%d").to_string();
    match provider {
        AiProviderId::Anthropic => {
            RETIRED_ANTHROPIC_MODEL_IDS.contains(&model_id)
                || RETIRING_ANTHROPIC_MODELS
                    .iter()
                    .any(|(id, date)| *id == model_id && *date <= today_utc.as_str())
        }
        AiProviderId::Openai => {
            RETIRED_OPENAI_MODEL_IDS.contains(&model_id)
                || RETIRING_OPENAI_MODELS
                    .iter()
                    .any(|(id, date)| *id == model_id && *date <= today_utc.as_str())
        }
        AiProviderId::Ollama => false,
    }
}

pub fn available_model_ids(
    provider: AiProviderId,
    now: DateTime<Utc>,
) -> Option<Vec<&'static str>> {
    match provider {
        AiProviderId::Anthropic => Some(
            ANTHROPIC_PRICING
                .iter()
                .map(|(id, _)| *id)
                .filter(|id| !is_retired_model(provider, id, now))
                .collect(),
        ),
        AiProviderId::Openai => Some(
            OPENAI_PRICING
                .iter()
                .map(|(id, _)| *id)
                .filter(|id| {
                    !id.starts_with("text-embedding-") && !is_retired_model(provider, id, now)
                })
                .collect(),
        ),
        AiProviderId::Ollama => None,
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderListingDto {
    pub id: AiProviderId,
    pub default_model_id: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supported_model_ids: Option<Vec<&'static str>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retiring_models: Option<BTreeMap<&'static str, &'static str>>,
}

pub fn list_providers(now: DateTime<Utc>) -> Vec<ProviderListingDto> {
    AiProviderId::ALL
        .into_iter()
        .map(|provider| {
            let supported = available_model_ids(provider, now);
            let retiring_src: &[(&str, &str)] = match provider {
                AiProviderId::Anthropic => RETIRING_ANTHROPIC_MODELS,
                AiProviderId::Openai => RETIRING_OPENAI_MODELS,
                AiProviderId::Ollama => &[],
            };
            let mut retiring = BTreeMap::new();
            if let Some(ref sup) = supported {
                for &(model_id, date) in retiring_src {
                    if sup.contains(&model_id) {
                        retiring.insert(model_id, date);
                    }
                }
            }
            ProviderListingDto {
                id: provider,
                default_model_id: provider.default_model_id(),
                supported_model_ids: supported,
                retiring_models: (!retiring.is_empty()).then_some(retiring),
            }
        })
        .collect()
}

// ============================================================================
// Pure Ollama Locality Classification
// ============================================================================

fn split_last_segment(normalized: &str) -> (&str, &str) {
    match normalized.rfind('/') {
        Some(idx) => (&normalized[..=idx], &normalized[idx + 1..]),
        None => ("", normalized),
    }
}

fn is_cloud_tag(tag: &str) -> bool {
    tag == "cloud" || tag.ends_with("-cloud")
}

fn is_ollama_domain(hostname: &str) -> bool {
    let host = hostname.to_ascii_lowercase();
    let host = host.trim_end_matches('.');
    ["ollama.com", "ollama.ai"]
        .iter()
        .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
}

fn is_cloud_registry_host(first_segment: &str) -> bool {
    let host = match first_segment.rfind(':') {
        Some(idx) => &first_segment[..idx],
        None => first_segment,
    };
    is_ollama_domain(host) && host.trim_end_matches('.') != "registry.ollama.ai"
}

pub fn is_ollama_cloud_model_name(model_id: &str) -> bool {
    let normalized = model_id.trim().to_ascii_lowercase();
    let normalized = normalized.trim_end_matches('/');
    if normalized.is_empty() {
        return false;
    }
    if let Some(first_slash) = normalized.find('/')
        && is_cloud_registry_host(&normalized[..first_slash])
    {
        return true;
    }
    let (_, component) = split_last_segment(normalized);
    if component.is_empty() {
        return false;
    }
    if let Some(first_at) = component.find('@')
        && is_cloud_tag(&component[first_at + 1..])
    {
        return true;
    }
    for part in component.split(':').skip(1) {
        if is_cloud_tag(part) {
            return true;
        }
        if let Some(at_idx) = part.find('@')
            && (is_cloud_tag(&part[..at_idx]) || is_cloud_tag(&part[at_idx + 1..]))
        {
            return true;
        }
    }
    false
}

pub fn canonical_ollama_model_name(model_id: &str) -> String {
    let mut full = model_id.trim().to_ascii_lowercase();
    if full.is_empty() {
        return String::new();
    }
    if let Some(stripped) = full.strip_prefix("registry.ollama.ai/") {
        full = stripped.to_string();
    }
    if let Some(rest) = full.strip_prefix("library/")
        && !rest.contains('/')
    {
        full = rest.to_string();
    }
    let (_, component) = split_last_segment(&full);
    if !component.is_empty() && !component.contains(':') && !component.contains('@') {
        format!("{full}:latest")
    } else {
        full
    }
}

pub fn is_ollama_cloud_host(base_url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(base_url.trim()) else {
        return false;
    };
    parsed.host_str().is_some_and(is_ollama_domain)
}

pub fn normalize_ollama_base_url(raw_base_url: &str) -> Result<String, String> {
    let trimmed = raw_base_url.trim();
    let parsed = url::Url::parse(trimmed).map_err(|_| "Invalid Ollama base URL".to_string())?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("Unsupported Ollama base URL protocol".to_string());
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("Ollama base URL must not contain credentials".to_string());
    }
    if parsed.query().is_some()
        || parsed.fragment().is_some()
        || trimmed.contains('?')
        || trimmed.contains('#')
    {
        return Err("Ollama base URL must not contain query or fragment".to_string());
    }
    let origin = parsed.origin().ascii_serialization();
    let path = parsed.path().trim_end_matches('/');
    Ok(format!("{origin}{path}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OllamaModelLocality {
    Local,
    Remote,
    Absent,
    Invalid,
}

fn non_empty_trimmed(val: Option<&Value>) -> Option<&str> {
    let s = val?.as_str()?.trim();
    (!s.is_empty()).then_some(s)
}

fn strip_trailing_local_for_remote_lookup(canonical: &str) -> Option<String> {
    let mut stripped = canonical;
    while stripped.ends_with(":local") && stripped.len() > ":local".len() {
        stripped = &stripped[..stripped.len() - ":local".len()];
    }
    if stripped == canonical {
        None
    } else {
        Some(canonical_ollama_model_name(stripped))
    }
}

pub fn classify_ollama_model_in_tags(model_id: &str, payload: &Value) -> OllamaModelLocality {
    let Some(models) = payload
        .as_object()
        .and_then(|o| o.get("models"))
        .and_then(Value::as_array)
    else {
        return OllamaModelLocality::Invalid;
    };
    if is_ollama_cloud_model_name(model_id) {
        return OllamaModelLocality::Remote;
    }
    let target = canonical_ollama_model_name(model_id);
    if target.is_empty() {
        return OllamaModelLocality::Absent;
    }
    let remote_alias_target = strip_trailing_local_for_remote_lookup(&target);
    let can_approve_local = !target.contains('@') && !target.ends_with('/');

    let mut matched_local = false;
    for entry in models {
        let Some(record) = entry.as_object() else {
            continue;
        };
        let mut candidates = Vec::new();
        if let Some(name) = non_empty_trimmed(record.get("name")) {
            candidates.push(name);
        }
        if let Some(model) = non_empty_trimmed(record.get("model")) {
            candidates.push(model);
        }
        let exact_match = candidates
            .iter()
            .any(|c| canonical_ollama_model_name(c) == target);
        let remote_alias_match = remote_alias_target.as_deref().is_some_and(|alias| {
            candidates
                .iter()
                .any(|c| canonical_ollama_model_name(c) == alias)
        });
        if !exact_match && !remote_alias_match {
            continue;
        }
        let has_remote_host = non_empty_trimmed(record.get("remote_host")).is_some();
        let has_remote_model = non_empty_trimmed(record.get("remote_model")).is_some();
        let has_cloud_candidate = candidates.iter().any(|c| is_ollama_cloud_model_name(c));
        if has_remote_host || has_remote_model || has_cloud_candidate {
            return OllamaModelLocality::Remote;
        }
        if exact_match && can_approve_local {
            matched_local = true;
        }
    }
    if matched_local {
        OllamaModelLocality::Local
    } else {
        OllamaModelLocality::Absent
    }
}

// ============================================================================
// AI Settings Resolution & Update
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CopilotResponseMode {
    Guided,
    Verified,
}

impl CopilotResponseMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Guided => "guided",
            Self::Verified => "verified",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopilotFeatureFlags {
    pub enabled: bool,
    pub response_mode: CopilotResponseMode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnomaliesFeatureFlags {
    pub enabled: bool,
    pub alert_severity_threshold: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SemanticSearchFeatureFlags {
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InvoiceOcrFeatureFlags {
    pub enabled: bool,
    pub provider: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PrivacyFeatureFlags {
    pub pii_redaction: bool,
    pub model_location: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiFeatureFlags {
    pub copilot: CopilotFeatureFlags,
    pub anomalies: AnomaliesFeatureFlags,
    pub semantic_search: SemanticSearchFeatureFlags,
    pub invoice_ocr: InvoiceOcrFeatureFlags,
    pub privacy: PrivacyFeatureFlags,
}

impl Default for AiFeatureFlags {
    fn default() -> Self {
        Self {
            copilot: CopilotFeatureFlags {
                enabled: false,
                response_mode: CopilotResponseMode::Guided,
            },
            anomalies: AnomaliesFeatureFlags {
                enabled: false,
                alert_severity_threshold: "media".to_string(),
            },
            semantic_search: SemanticSearchFeatureFlags { enabled: false },
            invoice_ocr: InvoiceOcrFeatureFlags {
                enabled: false,
                provider: "textract".to_string(),
            },
            privacy: PrivacyFeatureFlags {
                pii_redaction: false,
                model_location: "us".to_string(),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AiSettings {
    pub enabled: bool,
    pub monthly_budget_usd: f64,
    pub provider_id: Option<AiProviderId>,
    pub model_id: Option<String>,
    pub model_migrated_from: Option<String>,
    pub features: AiFeatureFlags,
}

impl Default for AiSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            monthly_budget_usd: 0.0,
            provider_id: None,
            model_id: None,
            model_migrated_from: None,
            features: AiFeatureFlags::default(),
        }
    }
}

impl AiSettings {
    pub fn effective_provider(&self) -> AiProviderId {
        self.provider_id.unwrap_or(AiProviderId::DEFAULT)
    }

    pub fn effective_model_id(&self) -> String {
        self.model_id
            .clone()
            .unwrap_or_else(|| self.effective_provider().default_model_id().to_string())
    }
}

fn merge_feature_flags(raw: Option<&Value>) -> AiFeatureFlags {
    let mut flags = AiFeatureFlags::default();
    let Some(obj) = raw.and_then(Value::as_object) else {
        return flags;
    };
    if let Some(c) = obj.get("copilot").and_then(Value::as_object) {
        if let Some(v) = c.get("enabled").and_then(Value::as_bool) {
            flags.copilot.enabled = v;
        }
        match c.get("responseMode").and_then(Value::as_str) {
            Some("verified") => flags.copilot.response_mode = CopilotResponseMode::Verified,
            Some("guided") => flags.copilot.response_mode = CopilotResponseMode::Guided,
            _ => {}
        }
    }
    if let Some(a) = obj.get("anomalies").and_then(Value::as_object) {
        if let Some(v) = a.get("enabled").and_then(Value::as_bool) {
            flags.anomalies.enabled = v;
        }
        if let Some(t @ ("media" | "alta")) =
            a.get("alertSeverityThreshold").and_then(Value::as_str)
        {
            flags.anomalies.alert_severity_threshold = t.to_string();
        }
    }
    if let Some(s) = obj.get("semanticSearch").and_then(Value::as_object)
        && let Some(v) = s.get("enabled").and_then(Value::as_bool)
    {
        flags.semantic_search.enabled = v;
    }
    if let Some(o) = obj.get("invoiceOcr").and_then(Value::as_object) {
        if let Some(v) = o.get("enabled").and_then(Value::as_bool) {
            flags.invoice_ocr.enabled = v;
        }
        if let Some(p @ ("textract" | "docai" | "azure")) =
            o.get("provider").and_then(Value::as_str)
        {
            flags.invoice_ocr.provider = p.to_string();
        }
    }
    if let Some(p) = obj.get("privacy").and_then(Value::as_object)
        && let Some(loc @ ("us" | "on-prem")) = p.get("modelLocation").and_then(Value::as_str)
    {
        flags.privacy.model_location = loc.to_string();
    }
    flags.privacy.pii_redaction = false;
    flags
}

pub fn resolve_ai_settings(
    conn: &Connection,
    tenant_id: &str,
    now: DateTime<Utc>,
) -> Result<AiSettings, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let ai = settings.get("ai").and_then(Value::as_object);
    let Some(ai) = ai else {
        return Ok(AiSettings::default());
    };

    let provider_id = ai
        .get("providerId")
        .and_then(Value::as_str)
        .and_then(AiProviderId::from_str_opt);
    let resolved_provider = provider_id.unwrap_or(AiProviderId::DEFAULT);
    let avail = available_model_ids(resolved_provider, now);

    let raw_model_id = ai
        .get("modelId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let is_unavailable = raw_model_id
        .as_deref()
        .is_some_and(|raw| avail.as_ref().is_some_and(|list| !list.contains(&raw)));

    let stored_migration_from = ai
        .get("modelMigratedFrom")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let enabled = ai.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    let monthly_budget_usd = ai
        .get("monthlyBudgetUsd")
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && *v >= 0.0)
        .unwrap_or(0.0);

    Ok(AiSettings {
        enabled,
        monthly_budget_usd,
        provider_id,
        model_id: if is_unavailable {
            None
        } else {
            raw_model_id.clone()
        },
        model_migrated_from: if is_unavailable {
            raw_model_id
        } else {
            stored_migration_from
        },
        features: merge_feature_flags(ai.get("features")),
    })
}

#[derive(Debug, Default)]
pub struct AiFeatureFlagsPatch {
    pub copilot_enabled: Option<bool>,
    pub anomalies_enabled: Option<bool>,
    pub anomalies_alert_severity_threshold: Option<String>,
    pub semantic_search_enabled: Option<bool>,
    pub invoice_ocr_enabled: Option<bool>,
    pub invoice_ocr_provider: Option<String>,
    pub privacy_model_location: Option<String>,
}

#[derive(Debug, Default)]
pub struct WriteAiSettingsPatch {
    pub enabled: Option<bool>,
    pub monthly_budget_usd: Option<f64>,
    /// `None` = omitted, `Some(None)` = explicit null, `Some(Some(id))` = explicit provider.
    pub provider_id: Option<Option<AiProviderId>>,
    /// `None` = omitted, `Some(None)` = explicit null, `Some(Some(id))` = explicit model.
    pub model_id: Option<Option<String>>,
    pub features: Option<AiFeatureFlagsPatch>,
}

/// Takes a transaction because the settings blob is read, merged and written back.
pub fn write_ai_settings(
    conn: &Transaction<'_>,
    tenant_id: &str,
    patch: &WriteAiSettingsPatch,
    now: DateTime<Utc>,
) -> Result<AiSettings, AiDbError> {
    let current = resolve_ai_settings(conn, tenant_id, now)?;
    let next_provider_id = match patch.provider_id {
        Some(p) => p,
        None => current.provider_id,
    };
    let normalized_patch_model_id: Option<Option<String>> = match &patch.model_id {
        None => None,
        Some(None) => Some(None),
        Some(Some(s)) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                Some(None)
            } else {
                Some(Some(trimmed.to_string()))
            }
        }
    };
    let target_provider = next_provider_id.unwrap_or(AiProviderId::DEFAULT);
    let target_model_ids = available_model_ids(target_provider, now);

    let next_model_id = if let Some(ref patched) = normalized_patch_model_id {
        patched.clone()
    } else if patch.provider_id.is_some()
        && target_provider != current.effective_provider()
        && current.model_id.is_some()
        && !target_model_ids
            .as_ref()
            .is_some_and(|list| list.contains(&current.model_id.as_deref().unwrap_or("")))
    {
        None
    } else {
        current.model_id.clone()
    };

    if normalized_patch_model_id.is_some()
        && let Some(ref m) = next_model_id
        && let Some(ref supported) = target_model_ids
        && !supported.contains(&m.as_str())
    {
        if is_retired_model(target_provider, m, now) {
            return Err(AiDbError::bad_request_code(
                "AI_MODEL_RETIRED",
                format!(
                    "Model \"{m}\" has been retired by {}. Leave blank to use {} or pick a supported model.",
                    target_provider.as_str(),
                    target_provider.default_model_id()
                ),
                Some(json!({
                    "model": m,
                    "provider": target_provider.as_str(),
                    "defaultModel": target_provider.default_model_id(),
                })),
            ));
        }
        return Err(AiDbError::bad_request_code(
            "AI_MODEL_UNKNOWN",
            format!(
                "Unknown model \"{m}\" for provider {}. Supported models: {}",
                target_provider.as_str(),
                supported.join(", ")
            ),
            Some(json!({
                "model": m,
                "provider": target_provider.as_str(),
                "supportedModels": supported.join(", "),
            })),
        ));
    }

    let next_enabled = patch.enabled.unwrap_or(current.enabled);

    if next_provider_id == Some(AiProviderId::Ollama) {
        let introduces_or_enables_cloud = current.provider_id != Some(AiProviderId::Ollama)
            || next_model_id != current.model_id
            || (!current.enabled && next_enabled);
        if let Some(ref m) = next_model_id
            && is_ollama_cloud_model_name(m)
            && introduces_or_enables_cloud
        {
            return Err(AiDbError::bad_request_code(
                "AI_OLLAMA_CLOUD_MODEL_REFUSED",
                format!(
                    "Ollama cloud model \"{m}\" is refused; Ollama is configured for local execution only."
                ),
                Some(json!({ "model": m })),
            ));
        }
    }

    let mut next_features = current.features.clone();
    if let Some(ref fp) = patch.features {
        if let Some(v) = fp.copilot_enabled {
            next_features.copilot.enabled = v;
        }
        if let Some(v) = fp.anomalies_enabled {
            next_features.anomalies.enabled = v;
        }
        if let Some(ref t) = fp.anomalies_alert_severity_threshold {
            next_features.anomalies.alert_severity_threshold = t.clone();
        }
        if let Some(v) = fp.semantic_search_enabled {
            next_features.semantic_search.enabled = v;
        }
        if let Some(v) = fp.invoice_ocr_enabled {
            next_features.invoice_ocr.enabled = v;
        }
        if let Some(ref p) = fp.invoice_ocr_provider {
            next_features.invoice_ocr.provider = p.clone();
        }
        if let Some(ref loc) = fp.privacy_model_location {
            next_features.privacy.model_location = loc.clone();
        }
        next_features.privacy.pii_redaction = false;
    }

    let next = AiSettings {
        enabled: next_enabled,
        monthly_budget_usd: patch
            .monthly_budget_usd
            .unwrap_or(current.monthly_budget_usd),
        provider_id: next_provider_id,
        model_id: next_model_id,
        model_migrated_from: if patch.model_id.is_some() || patch.provider_id.is_some() {
            None
        } else {
            current.model_migrated_from
        },
        features: next_features,
    };

    let mut blob = read_tenant_settings_json(conn, tenant_id)?;
    let obj = blob.as_object_mut().ok_or_else(|| {
        AiDbError::Db(DbError::InvalidTenantSettings(serde_json::Error::io(
            std::io::Error::other("settings root must be object"),
        )))
    })?;
    obj.insert(
        "ai".to_string(),
        serde_json::to_value(&next).expect("AiSettings serializes"),
    );
    let updated_at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
    let raw = serde_json::to_string(&blob).expect("settings json serializes");
    conn.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![raw, updated_at, tenant_id],
    )?;
    Ok(next)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetCopilotResponseModeResult {
    pub response_mode: CopilotResponseMode,
    pub changed: bool,
}

pub fn set_copilot_response_mode_tx(
    tx: &Transaction<'_>,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    response_mode: CopilotResponseMode,
) -> Result<SetCopilotResponseModeResult, AiDbError> {
    let raw_settings: Option<Option<String>> = tx
        .query_row(
            "SELECT settings FROM tenants WHERE id = ?1 LIMIT 1",
            params![tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(raw_opt) = raw_settings else {
        return Err(AiDbError::not_found("Tenant not found"));
    };
    let mut settings: Value = match raw_opt.as_deref() {
        Some(raw) if !raw.trim().is_empty() => {
            serde_json::from_str(raw).unwrap_or_else(|_| Value::Object(Map::new()))
        }
        _ => Value::Object(Map::new()),
    };
    if !settings.is_object() {
        settings = Value::Object(Map::new());
    }
    let raw_ai = settings
        .get("ai")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let features = merge_feature_flags(raw_ai.get("features"));
    let previous_mode = features.copilot.response_mode;
    if previous_mode == response_mode {
        return Ok(SetCopilotResponseModeResult {
            response_mode,
            changed: false,
        });
    }

    let mut next_features = features;
    next_features.copilot.response_mode = response_mode;
    let mut next_ai = raw_ai;
    next_ai.insert(
        "features".to_string(),
        serde_json::to_value(&next_features).expect("features serialize"),
    );
    settings
        .as_object_mut()
        .expect("object")
        .insert("ai".to_string(), Value::Object(next_ai));

    let now = now_iso_utc();
    let serialized = serde_json::to_string(&settings).expect("settings serialize");
    tx.execute(
        "UPDATE tenants SET settings = ?1, updated_at = ?2 WHERE id = ?3",
        params![serialized, now, tenant_id],
    )?;

    let before_val = json!({ "responseMode": previous_mode.as_str() });
    let after_val = json!({ "responseMode": response_mode.as_str() });
    write_audit_log_in_tx(
        tx,
        anchor_key,
        &WriteAuditLogArgs {
            id: None,
            tenant_id,
            actor_id,
            action: "ai.copilot.response_mode.updated",
            resource_type: "ai_feature",
            resource_id: "copilot",
            before: Some(&before_val),
            after: Some(&after_val),
            metadata: None,
            operation_id: None,
            created_at: None,
        },
    )?;

    Ok(SetCopilotResponseModeResult {
        response_mode,
        changed: true,
    })
}

// ============================================================================
// Month Window, Audit Log, Spend, Usage & Breakdown
// ============================================================================

/// Local-calendar month window `[start, end)` formatted as UTC ISO-8601 strings,
/// matching `new Date(now.getFullYear(), now.getMonth(), 1).toISOString()`.
pub fn ai_cost_month_window(now: DateTime<Utc>) -> (String, String) {
    let local_now = now.with_timezone(&Local);
    let y = local_now.year();
    let m = local_now.month();
    let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };

    let start_utc = Local
        .with_ymd_and_hms(y, m, 1, 0, 0, 0)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.with_ymd_and_hms(y, m, 1, 0, 0, 0).unwrap());
    let end_utc = Local
        .with_ymd_and_hms(ny, nm, 1, 0, 0, 0)
        .earliest()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| Utc.with_ymd_and_hms(ny, nm, 1, 0, 0, 0).unwrap());

    (
        start_utc.to_rfc3339_opts(SecondsFormat::Millis, true),
        end_utc.to_rfc3339_opts(SecondsFormat::Millis, true),
    )
}

#[derive(Debug, Clone)]
pub struct RecordAiCallArgs<'a> {
    pub id: Option<String>,
    pub tenant_id: &'a str,
    pub site_id: Option<&'a str>,
    pub scope_site_ids: Option<&'a [String]>,
    pub user_id: Option<&'a str>,
    pub feature: &'a str,
    pub response_mode: Option<&'a str>,
    pub provider_id: &'a str,
    pub model_id: &'a str,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cost_usd: f64,
    pub cost_state: &'a str,
    pub duration_ms: i64,
    pub error_code: Option<&'a str>,
    pub created_at: Option<String>,
}

pub fn record_ai_call(conn: &Connection, args: &RecordAiCallArgs<'_>) -> Result<String, DbError> {
    let id = args.id.clone().unwrap_or_else(nanoid_21);
    let created_at = args.created_at.clone().unwrap_or_else(now_iso_utc);
    let scope_json = args
        .scope_site_ids
        .map(|ids| serde_json::to_string(ids).expect("scope_site_ids serialize"));
    conn.execute(
        "INSERT INTO ai_audit_log (
            id, tenant_id, site_id, scope_site_ids, user_id, feature, response_mode,
            provider_id, model_id, input_tokens, output_tokens, cache_read_tokens,
            cache_write_tokens, cost_usd, cost_state, duration_ms, error_code, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        params![
            id,
            args.tenant_id,
            args.site_id,
            scope_json,
            args.user_id,
            args.feature,
            args.response_mode,
            args.provider_id,
            args.model_id,
            args.input_tokens,
            args.output_tokens,
            args.cache_read_tokens,
            args.cache_write_tokens,
            args.cost_usd,
            args.cost_state,
            args.duration_ms,
            args.error_code,
            created_at,
        ],
    )?;
    Ok(id)
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthCostSummary {
    pub known_spend_usd: f64,
    pub unknown_cost_calls: i64,
}

pub fn read_month_cost_summary(
    conn: &Connection,
    tenant_id: &str,
    now: DateTime<Utc>,
) -> Result<MonthCostSummary, DbError> {
    let (start, end) = ai_cost_month_window(now);
    let (known_spend_usd, unknown_cost_calls): (f64, i64) = conn.query_row(
        "SELECT
            COALESCE(SUM(CASE WHEN cost_state <> 'unknown' THEN cost_usd ELSE 0 END), 0),
            COALESCE(SUM(CASE WHEN cost_state = 'unknown' THEN 1 ELSE 0 END), 0)
         FROM ai_audit_log
         WHERE tenant_id = ?1 AND created_at >= ?2 AND created_at < ?3",
        params![tenant_id, start, end],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    Ok(MonthCostSummary {
        known_spend_usd,
        unknown_cost_calls,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiAuditLogRowDto {
    pub id: String,
    pub tenant_id: String,
    pub site_id: Option<String>,
    pub scope_site_ids: Option<Vec<String>>,
    pub user_id: Option<String>,
    pub feature: String,
    pub response_mode: Option<String>,
    pub provider_id: String,
    pub model_id: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cost_usd: f64,
    pub cost_state: String,
    pub duration_ms: i64,
    pub error_code: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiUsagePageDto {
    pub items: Vec<AiAuditLogRowDto>,
    pub next_cursor: Option<String>,
}

fn encode_uri_component(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for &b in raw.as_bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(
                b,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(b as char);
        } else {
            use std::fmt::Write;
            let _ = write!(&mut out, "%{b:02X}");
        }
    }
    out
}

fn encode_usage_cursor(created_at: &str, id: &str) -> String {
    format!(
        "{}|{}",
        encode_uri_component(created_at),
        encode_uri_component(id)
    )
}

fn decode_component(raw: &str) -> String {
    let mut out = Vec::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex_str, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_usage_cursor(cursor: &str) -> (String, Option<String>) {
    match cursor.rfind('|') {
        None => (cursor.to_string(), None),
        Some(idx) => (
            decode_component(&cursor[..idx]),
            Some(decode_component(&cursor[idx + 1..])),
        ),
    }
}

fn map_audit_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<AiAuditLogRowDto> {
    let scope_raw: Option<String> = r.get(3)?;
    let scope_site_ids = scope_raw
        .as_deref()
        .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok());
    Ok(AiAuditLogRowDto {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        site_id: r.get(2)?,
        scope_site_ids,
        user_id: r.get(4)?,
        feature: r.get(5)?,
        response_mode: r.get(6)?,
        provider_id: r.get(7)?,
        model_id: r.get(8)?,
        input_tokens: r.get(9)?,
        output_tokens: r.get(10)?,
        cache_read_tokens: r.get(11)?,
        cache_write_tokens: r.get(12)?,
        cost_usd: r.get(13)?,
        cost_state: r.get(14)?,
        duration_ms: r.get(15)?,
        error_code: r.get(16)?,
        created_at: r.get(17)?,
    })
}

pub fn list_ai_usage(
    conn: &Connection,
    tenant_id: &str,
    limit: i64,
    cursor: Option<&str>,
) -> Result<AiUsagePageDto, DbError> {
    let safe_limit = limit.clamp(1, 200);
    let fetch_limit = safe_limit + 1;
    let rows: Vec<AiAuditLogRowDto> = match cursor {
        None => {
            let mut stmt = conn.prepare(
                "SELECT id, tenant_id, site_id, scope_site_ids, user_id, feature, response_mode,
                        provider_id, model_id, input_tokens, output_tokens, cache_read_tokens,
                        cache_write_tokens, cost_usd, cost_state, duration_ms, error_code, created_at
                 FROM ai_audit_log
                 WHERE tenant_id = ?1
                 ORDER BY created_at DESC, id DESC
                 LIMIT ?2",
            )?;
            stmt.query_map(params![tenant_id, fetch_limit], map_audit_row)?
                .collect::<Result<Vec<_>, _>>()?
        }
        Some(raw_cursor) => {
            let (cur_created, cur_id) = parse_usage_cursor(raw_cursor);
            match cur_id {
                Some(cid) => {
                    let mut stmt = conn.prepare(
                        "SELECT id, tenant_id, site_id, scope_site_ids, user_id, feature, response_mode,
                                provider_id, model_id, input_tokens, output_tokens, cache_read_tokens,
                                cache_write_tokens, cost_usd, cost_state, duration_ms, error_code, created_at
                         FROM ai_audit_log
                         WHERE tenant_id = ?1
                           AND (created_at < ?2 OR (created_at = ?2 AND id < ?3))
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?4",
                    )?;
                    stmt.query_map(
                        params![tenant_id, cur_created, cid, fetch_limit],
                        map_audit_row,
                    )?
                    .collect::<Result<Vec<_>, _>>()?
                }
                None => {
                    let mut stmt = conn.prepare(
                        "SELECT id, tenant_id, site_id, scope_site_ids, user_id, feature, response_mode,
                                provider_id, model_id, input_tokens, output_tokens, cache_read_tokens,
                                cache_write_tokens, cost_usd, cost_state, duration_ms, error_code, created_at
                         FROM ai_audit_log
                         WHERE tenant_id = ?1 AND created_at < ?2
                         ORDER BY created_at DESC, id DESC
                         LIMIT ?3",
                    )?;
                    stmt.query_map(params![tenant_id, cur_created, fetch_limit], map_audit_row)?
                        .collect::<Result<Vec<_>, _>>()?
                }
            }
        }
    };

    let has_more = rows.len() > safe_limit as usize;
    let items: Vec<AiAuditLogRowDto> = if has_more {
        rows.into_iter().take(safe_limit as usize).collect()
    } else {
        rows
    };
    let next_cursor = if has_more {
        items
            .last()
            .map(|last| encode_usage_cursor(&last.created_at, &last.id))
    } else {
        None
    };

    Ok(AiUsagePageDto { items, next_cursor })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BreakdownScope {
    Site,
    User,
    Feature,
    Provider,
}

impl BreakdownScope {
    pub fn from_str_opt(raw: &str) -> Option<Self> {
        match raw {
            "site" => Some(Self::Site),
            "user" => Some(Self::User),
            "feature" => Some(Self::Feature),
            "provider" => Some(Self::Provider),
            _ => None,
        }
    }

    fn column(self) -> &'static str {
        match self {
            Self::Site => "site_id",
            Self::User => "user_id",
            Self::Feature => "feature",
            Self::Provider => "provider_id",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiBreakdownEntryDto {
    pub scope_key: String,
    pub total_cost_usd: f64,
    pub call_count: i64,
}

pub fn ai_usage_by_breakdown(
    conn: &Connection,
    tenant_id: &str,
    scope: BreakdownScope,
    from: Option<&str>,
    to: Option<&str>,
) -> Result<Vec<AiBreakdownEntryDto>, DbError> {
    let col = scope.column();
    let mut sql = format!(
        "SELECT {col}, COALESCE(SUM(cost_usd), 0) AS total_cost, COUNT(id) AS call_count \
         FROM ai_audit_log WHERE tenant_id = ?1"
    );
    let mut bind: Vec<SqlValue> = vec![SqlValue::from(tenant_id.to_string())];
    if let Some(f) = from {
        bind.push(SqlValue::from(f.to_string()));
        sql.push_str(&format!(" AND created_at >= ?{}", bind.len()));
    }
    if let Some(t) = to {
        bind.push(SqlValue::from(t.to_string()));
        sql.push_str(&format!(" AND created_at <= ?{}", bind.len()));
    }
    sql.push_str(&format!(" GROUP BY {col} ORDER BY total_cost DESC"));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(bind), |r| {
            let key: Option<String> = r.get(0)?;
            Ok(AiBreakdownEntryDto {
                scope_key: key.unwrap_or_default(),
                total_cost_usd: r.get(1)?,
                call_count: r.get(2)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

// ============================================================================
// Per-Site Monthly Quotas
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaFeature {
    Copilot,
    InvoiceOcr,
}

impl QuotaFeature {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Copilot => "copilot",
            Self::InvoiceOcr => "invoiceOcr",
        }
    }

    pub fn limit(self) -> i64 {
        match self {
            Self::Copilot => AI_QUOTA_COPILOT,
            Self::InvoiceOcr => AI_QUOTA_INVOICE_OCR,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaProjectionDto {
    pub feature: &'static str,
    pub used: i64,
    pub limit: i64,
    pub resets_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiQuotasDto {
    pub copilot: QuotaProjectionDto,
    pub invoice_ocr: QuotaProjectionDto,
}

pub fn count_monthly_ai_calls(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    feature: QuotaFeature,
    now: DateTime<Utc>,
) -> Result<i64, DbError> {
    let (start, end) = ai_cost_month_window(now);
    let total: i64 = match feature {
        QuotaFeature::Copilot => conn.query_row(
            "SELECT COUNT(id)
             FROM ai_audit_log
             WHERE tenant_id = ?1
               AND (
                 site_id = ?2
                 OR (
                   site_id IS NULL
                   AND (
                     scope_site_ids IS NULL
                     OR EXISTS (
                       SELECT 1 FROM json_each(scope_site_ids) AS scoped_site
                       WHERE scoped_site.value = ?2
                     )
                   )
                 )
               )
               AND feature = 'copilot'
               AND error_code IS NULL
               AND created_at >= ?3
               AND created_at < ?4",
            params![tenant_id, site_id, start, end],
            |r| r.get(0),
        )?,
        QuotaFeature::InvoiceOcr => conn.query_row(
            "SELECT COUNT(id)
             FROM ai_audit_log
             WHERE tenant_id = ?1
               AND site_id = ?2
               AND feature = 'invoiceOcr'
               AND error_code IS NULL
               AND created_at >= ?3
               AND created_at < ?4",
            params![tenant_id, site_id, start, end],
            |r| r.get(0),
        )?,
    };
    Ok(total)
}

pub fn project_empty_ai_quotas(now: DateTime<Utc>) -> AiQuotasDto {
    let (_, resets_at) = ai_cost_month_window(now);
    AiQuotasDto {
        copilot: QuotaProjectionDto {
            feature: "copilot",
            used: 0,
            limit: AI_QUOTA_COPILOT,
            resets_at: resets_at.clone(),
        },
        invoice_ocr: QuotaProjectionDto {
            feature: "invoiceOcr",
            used: 0,
            limit: AI_QUOTA_INVOICE_OCR,
            resets_at,
        },
    }
}

pub fn project_ai_quotas(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    now: DateTime<Utc>,
) -> Result<AiQuotasDto, DbError> {
    let (_, resets_at) = ai_cost_month_window(now);
    let copilot_used =
        count_monthly_ai_calls(conn, tenant_id, site_id, QuotaFeature::Copilot, now)?;
    let ocr_used = count_monthly_ai_calls(conn, tenant_id, site_id, QuotaFeature::InvoiceOcr, now)?;
    Ok(AiQuotasDto {
        copilot: QuotaProjectionDto {
            feature: "copilot",
            used: copilot_used,
            limit: AI_QUOTA_COPILOT,
            resets_at: resets_at.clone(),
        },
        invoice_ocr: QuotaProjectionDto {
            feature: "invoiceOcr",
            used: ocr_used,
            limit: AI_QUOTA_INVOICE_OCR,
            resets_at,
        },
    })
}

pub fn require_ai_quota_available(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    feature: QuotaFeature,
    now: DateTime<Utc>,
) -> Result<QuotaProjectionDto, AiDbError> {
    let (_, resets_at) = ai_cost_month_window(now);
    let limit = feature.limit();
    let used = count_monthly_ai_calls(conn, tenant_id, site_id, feature, now)?;
    if used >= limit {
        return Err(AiDbError::TooManyRequests {
            error_code: "AI_QUOTA_EXCEEDED",
            message: format!("Monthly {} quota exhausted for this site", feature.as_str()),
            details: json!({
                "feature": feature.as_str(),
                "used": used,
                "limit": limit,
                "resetsAt": resets_at,
            }),
        });
    }
    Ok(QuotaProjectionDto {
        feature: feature.as_str(),
        used,
        limit,
        resets_at,
    })
}

pub fn assert_copilot_quotas_for_sites(
    conn: &Connection,
    tenant_id: &str,
    site_ids: &[String],
    now: DateTime<Utc>,
) -> Result<(), AiDbError> {
    if site_ids.is_empty() {
        return Ok(());
    }
    let (start, end) = ai_cost_month_window(now);
    let target_set: HashSet<&str> = site_ids.iter().map(String::as_str).collect();
    let mut used: HashMap<&str, i64> = site_ids.iter().map(|s| (s.as_str(), 0)).collect();

    let placeholders: String = (0..site_ids.len())
        .map(|i| format!("?{}", i + 4))
        .collect::<Vec<_>>()
        .join(", ");
    let site_sql = format!(
        "SELECT site_id, COUNT(id) \
         FROM ai_audit_log \
         WHERE tenant_id = ?1 AND feature = 'copilot' AND error_code IS NULL \
           AND created_at >= ?2 AND created_at < ?3 \
           AND site_id IN ({placeholders}) \
         GROUP BY site_id"
    );
    let mut site_params: Vec<SqlValue> = vec![
        SqlValue::from(tenant_id.to_string()),
        SqlValue::from(start.clone()),
        SqlValue::from(end.clone()),
    ];
    for sid in site_ids {
        site_params.push(SqlValue::from(sid.clone()));
    }
    let mut stmt = conn.prepare(&site_sql)?;
    let site_rows = stmt
        .query_map(params_from_iter(site_params), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for (sid, count) in site_rows {
        if let Some(slot) = used.get_mut(sid.as_str()) {
            *slot = count;
        }
    }

    let mut tw_stmt = conn.prepare(
        "SELECT scope_site_ids
         FROM ai_audit_log
         WHERE tenant_id = ?1
           AND feature = 'copilot'
           AND error_code IS NULL
           AND created_at >= ?2
           AND created_at < ?3
           AND site_id IS NULL",
    )?;
    let tw_rows = tw_stmt
        .query_map(params![tenant_id, start, end], |r| {
            r.get::<_, Option<String>>(0)
        })?
        .collect::<Result<Vec<_>, _>>()?;
    for scope_raw in tw_rows {
        let parsed = scope_raw
            .as_deref()
            .and_then(|s| serde_json::from_str::<Vec<String>>(s).ok());
        let scoped: Vec<String> = parsed.unwrap_or_else(|| site_ids.to_vec());
        let unique: HashSet<&str> = scoped.iter().map(String::as_str).collect();
        for sid in unique {
            if target_set.contains(sid)
                && let Some(slot) = used.get_mut(sid)
            {
                *slot += 1;
            }
        }
    }

    for sid in site_ids {
        let site_used = *used.get(sid.as_str()).unwrap_or(&0);
        if site_used >= AI_QUOTA_COPILOT {
            return Err(AiDbError::TooManyRequests {
                error_code: "AI_QUOTA_EXCEEDED",
                message: "Monthly copilot quota exhausted for this site".to_string(),
                details: json!({
                    "feature": "copilot",
                    "siteId": sid,
                    "used": site_used,
                    "limit": AI_QUOTA_COPILOT,
                    "resetsAt": end,
                }),
            });
        }
    }
    Ok(())
}

pub fn assert_invoice_ocr_quota_for_site(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    now: DateTime<Utc>,
) -> Result<(), AiDbError> {
    let active_site: Option<String> = conn
        .query_row(
            "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
            params![site_id, tenant_id],
            |r| r.get(0),
        )
        .optional()?;
    if active_site.is_none() {
        return Err(AiDbError::NotFound {
            error_code: Some("AI_INVOICE_OCR_SITE_NOT_FOUND"),
            message: "Active invoice OCR site not found".to_string(),
        });
    }
    let (_, end) = ai_cost_month_window(now);
    let used = count_monthly_ai_calls(conn, tenant_id, site_id, QuotaFeature::InvoiceOcr, now)?;
    if used >= AI_QUOTA_INVOICE_OCR {
        return Err(AiDbError::TooManyRequests {
            error_code: "AI_QUOTA_EXCEEDED",
            message: "Monthly invoice OCR quota exhausted for this site".to_string(),
            details: json!({
                "feature": "invoiceOcr",
                "siteId": site_id,
                "used": used,
                "limit": AI_QUOTA_INVOICE_OCR,
                "resetsAt": end,
            }),
        });
    }
    Ok(())
}

// ============================================================================
// Durable Budget Reservations, Settlement & Reconciliation
// ============================================================================

#[derive(Debug, Clone)]
pub struct AiBudgetReservation {
    pub id: String,
    pub tenant_id: String,
}

#[derive(Debug, Default)]
pub struct AiBudgetAdmissionOptions<'a> {
    pub copilot_site_ids: Option<&'a [String]>,
    pub invoice_ocr_site_id: Option<&'a str>,
    pub minimum_known_cost_usd: f64,
}

fn select_orphaned_holds(
    conn: &Connection,
    tenant_id: &str,
    now: DateTime<Utc>,
) -> Result<Vec<(String, String)>, DbError> {
    let cutoff = (now - chrono::Duration::milliseconds(AI_BUDGET_PENDING_TTL_MS))
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    let mut stmt = conn.prepare(
        "SELECT id, created_at
         FROM ai_budget_reservations
         WHERE tenant_id = ?1 AND state = 'pending' AND created_at <= ?2",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, cutoff], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn expire_orphaned_holds_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    now: DateTime<Utc>,
) -> Result<usize, DbError> {
    let orphaned = select_orphaned_holds(tx, tenant_id, now)?;
    if orphaned.is_empty() {
        return Ok(0);
    }
    let settings = read_tenant_settings_json(tx, tenant_id)?;
    let provider_id = settings
        .get("ai")
        .and_then(|v| v.get("providerId"))
        .and_then(Value::as_str)
        .unwrap_or("unknown");

    for (res_id, created_at) in &orphaned {
        let audit_log_id = nanoid_21();
        let duration_ms = DateTime::parse_from_rfc3339(created_at)
            .map(|dt| (now.timestamp_millis() - dt.timestamp_millis()).max(0))
            .unwrap_or(0);
        tx.execute(
            "INSERT INTO ai_audit_log (
                id, tenant_id, site_id, user_id, feature, provider_id, model_id,
                input_tokens, output_tokens, cache_read_tokens, cache_write_tokens,
                cost_usd, cost_state, duration_ms, error_code, created_at
            ) VALUES (?1, ?2, NULL, NULL, ?3, ?4, 'unknown', 0, 0, 0, 0, 0, 'unknown', ?5, 'AI_PROVIDER_ERROR', ?6)",
            params![
                audit_log_id,
                tenant_id,
                AI_BUDGET_ORPHAN_FEATURE,
                provider_id,
                duration_ms,
                created_at
            ],
        )?;
        tx.execute(
            "UPDATE ai_budget_reservations
             SET state = 'unknown', audit_log_id = ?1
             WHERE id = ?2 AND state = 'pending'",
            params![audit_log_id, res_id],
        )?;
    }
    Ok(orphaned.len())
}

pub fn expire_orphaned_ai_budget_holds(
    pool: &DbPool,
    tenant_id: &str,
    now: DateTime<Utc>,
) -> Result<usize, DbError> {
    let has_any = pool.with_conn(|conn| {
        Ok::<_, DbError>(!select_orphaned_holds(conn, tenant_id, now)?.is_empty())
    })?;
    if !has_any {
        return Ok(0);
    }
    pool.with_immediate_tx(|tx| expire_orphaned_holds_in_tx(tx, tenant_id, now))
}

fn deny_budget(msg: impl Into<String>) -> AiDbError {
    AiDbError::bad_request_code("AI_BUDGET_EXCEEDED", msg, None)
}

fn deny_busy() -> AiDbError {
    AiDbError::Conflict {
        error_code: Some("AI_BUDGET_BUSY"),
        message: "Another AI request for this organization is in progress".to_string(),
    }
}

pub fn reserve_ai_budget(
    pool: &DbPool,
    tenant_id: &str,
    now: DateTime<Utc>,
    options: &AiBudgetAdmissionOptions<'_>,
) -> Result<AiBudgetReservation, AiDbError> {
    let (month_start, _) = ai_cost_month_window(now);
    expire_orphaned_ai_budget_holds(pool, tenant_id, now)?;

    pool.with_immediate_tx(|tx| {
        let settings = read_tenant_settings_json(tx, tenant_id)?;
        let ai = settings.get("ai").and_then(Value::as_object);
        let enabled = ai
            .and_then(|o| o.get("enabled"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !enabled {
            return Err(AiDbError::bad_request_code(
                "AI_DISABLED",
                "AI features are disabled for this tenant",
                None,
            ));
        }
        if options.invoice_ocr_site_id.is_some() {
            let invoice_ocr = ai
                .and_then(|o| o.get("features"))
                .and_then(|f| f.get("invoiceOcr"))
                .and_then(Value::as_object);
            let ocr_enabled = invoice_ocr
                .and_then(|o| o.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !ocr_enabled {
                return Err(AiDbError::bad_request_code(
                    "AI_DISABLED",
                    "Invoice OCR is disabled for this tenant",
                    None,
                ));
            }
            if let Some(p) = invoice_ocr
                .and_then(|o| o.get("provider"))
                .and_then(Value::as_str)
                && p != "textract"
            {
                return Err(AiDbError::bad_request_code(
                    "AI_PROVIDER_ERROR",
                    "Textract is no longer the selected invoice OCR provider",
                    None,
                ));
            }
        }
        if !options.minimum_known_cost_usd.is_finite() || options.minimum_known_cost_usd < 0.0 {
            return Err(deny_budget("AI call has an invalid minimum estimated cost"));
        }
        let budget = ai
            .and_then(|o| o.get("monthlyBudgetUsd"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if !budget.is_finite() || budget <= 0.0 {
            return Err(deny_budget("AI monthly budget is zero"));
        }

        let existing: Option<(String, String)> = tx
            .query_row(
                "SELECT id, state FROM ai_budget_reservations
                 WHERE tenant_id = ?1 AND month_start = ?2 LIMIT 1",
                params![tenant_id, month_start],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((_, state)) = existing {
            if state == "pending" {
                return Err(deny_busy());
            }
            return Err(deny_budget(
                "AI monthly budget is held by an unreconciled call",
            ));
        }

        let summary = read_month_cost_summary(tx, tenant_id, now)?;
        if summary.unknown_cost_calls > 0 {
            return Err(deny_budget(format!(
                "AI monthly budget is held by {} unknown-cost call(s) awaiting reconciliation",
                summary.unknown_cost_calls
            )));
        }
        if summary.known_spend_usd >= budget {
            return Err(deny_budget(format!(
                "AI monthly budget exhausted (${:.4} of ${:.2})",
                summary.known_spend_usd, budget
            )));
        }
        if summary.known_spend_usd + options.minimum_known_cost_usd > budget + 1e-9 {
            return Err(deny_budget(format!(
                "AI monthly budget cannot cover this call (${:.4} of ${:.2})",
                summary.known_spend_usd, budget
            )));
        }

        if let Some(site_ids) = options.copilot_site_ids {
            assert_copilot_quotas_for_sites(tx, tenant_id, site_ids, now)?;
        }
        if let Some(site_id) = options.invoice_ocr_site_id {
            assert_invoice_ocr_quota_for_site(tx, tenant_id, site_id, now)?;
        }

        let id = nanoid_21();
        let created_at = now.to_rfc3339_opts(SecondsFormat::Millis, true);
        tx.execute(
            "INSERT INTO ai_budget_reservations (id, tenant_id, month_start, state, created_at)
             VALUES (?1, ?2, ?3, 'pending', ?4)",
            params![id, tenant_id, month_start, created_at],
        )?;
        Ok(AiBudgetReservation {
            id,
            tenant_id: tenant_id.to_string(),
        })
    })
}

pub fn settle_ai_budget(
    pool: &DbPool,
    reservation: &AiBudgetReservation,
    audit: &RecordAiCallArgs<'_>,
    uncertain_remote_cost: bool,
) -> Result<String, AiDbError> {
    let result: Result<String, DbError> = pool.with_immediate_tx(|tx| {
        let row: Option<(String, String, String)> = tx
            .query_row(
                "SELECT id, state, created_at
                 FROM ai_budget_reservations
                 WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![reservation.id, reservation.tenant_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((_, state, created_at)) = row else {
            return Err(DbError::AuditAnchor(
                "AI budget reservation cannot be settled twice or across tenants",
            ));
        };
        if state != "pending" || audit.tenant_id != reservation.tenant_id {
            return Err(DbError::AuditAnchor(
                "AI budget reservation cannot be settled twice or across tenants",
            ));
        }

        let mut stamped = audit.clone();
        stamped.id = None;
        stamped.created_at = Some(created_at);
        let audit_id = record_ai_call(tx, &stamped)?;

        if uncertain_remote_cost {
            tx.execute(
                "UPDATE ai_budget_reservations
                 SET state = 'unknown', audit_log_id = ?1
                 WHERE id = ?2",
                params![audit_id, reservation.id],
            )?;
        } else {
            tx.execute(
                "DELETE FROM ai_budget_reservations WHERE id = ?1",
                params![reservation.id],
            )?;
        }
        Ok(audit_id)
    });

    result.map_err(|_| AiDbError::BadGateway {
        error_code: "AI_PROVIDER_ERROR",
        message: "AI call could not be recorded".to_string(),
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AiBudgetReconciliationDto {
    pub month_start: String,
    pub reconciled_calls: i64,
    pub released_reservation: bool,
    pub cost_usd: f64,
}

pub fn reconcile_ai_budget_hold(
    pool: &DbPool,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    actor_id: &str,
    cost_usd: f64,
    note: &str,
    now: DateTime<Utc>,
) -> Result<AiBudgetReconciliationDto, AiDbError> {
    let note = note.trim();
    if !cost_usd.is_finite() || cost_usd < 0.0 || note.is_empty() {
        return Err(AiDbError::bad_request(
            "AI budget reconciliation requires a non-negative cost and a note",
        ));
    }
    let (month_start, month_end) = ai_cost_month_window(now);
    pool.with_immediate_tx(|tx| {
        expire_orphaned_holds_in_tx(tx, tenant_id, now)?;
        let reservation: Option<(String, String)> = tx
            .query_row(
                "SELECT id, state FROM ai_budget_reservations
                 WHERE tenant_id = ?1 AND month_start = ?2 LIMIT 1",
                params![tenant_id, month_start],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        if let Some((_, ref state)) = reservation
            && state == "pending"
        {
            return Err(deny_busy());
        }

        let mut stmt = tx.prepare(
            "SELECT id FROM ai_audit_log
             WHERE tenant_id = ?1
               AND cost_state = 'unknown'
               AND created_at >= ?2
               AND created_at < ?3
             ORDER BY created_at ASC, id ASC",
        )?;
        let unknown_ids: Vec<String> = stmt
            .query_map(params![tenant_id, month_start, month_end], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        drop(stmt);

        if reservation.is_none() && unknown_ids.is_empty() {
            return Ok(AiBudgetReconciliationDto {
                month_start,
                reconciled_calls: 0,
                released_reservation: false,
                cost_usd: 0.0,
            });
        }

        for (idx, row_id) in unknown_ids.iter().enumerate() {
            let row_cost = if idx == 0 { cost_usd } else { 0.0 };
            tx.execute(
                "UPDATE ai_audit_log
                 SET cost_state = 'estimated', cost_usd = ?1
                 WHERE id = ?2 AND tenant_id = ?3",
                params![row_cost, row_id, tenant_id],
            )?;
        }

        let (resource_id, reservation_state, released_reservation) = match reservation {
            Some((res_id, state)) => {
                tx.execute(
                    "DELETE FROM ai_budget_reservations WHERE id = ?1",
                    params![res_id],
                )?;
                (res_id, Value::String(state), true)
            }
            None => (format!("ai-budget:{month_start}"), Value::Null, false),
        };

        let before_val = json!({
            "unknownCalls": unknown_ids.len(),
            "reservationState": reservation_state,
        });
        let after_val = json!({
            "costUsd": cost_usd,
            "costState": "estimated",
            "reservationReleased": released_reservation,
        });
        let meta_val = json!({
            "monthStart": month_start,
            "aiAuditLogIds": unknown_ids,
            "note": note,
        });
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                id: None,
                tenant_id,
                actor_id,
                action: "ai.budget_hold.reconciled",
                resource_type: "ai_feature",
                resource_id: &resource_id,
                before: Some(&before_val),
                after: Some(&after_val),
                metadata: Some(&meta_val),
                operation_id: None,
                created_at: None,
            },
        )?;

        Ok(AiBudgetReconciliationDto {
            month_start,
            reconciled_calls: unknown_ids.len() as i64,
            released_reservation,
            cost_usd,
        })
    })
}

// ============================================================================
// Vector Codec & Cosine Similarity
// ============================================================================

pub fn encode_embedding_vector(vector: &[f64]) -> Result<Vec<u8>, String> {
    if vector.is_empty() || vector.len() > MAX_VECTOR_DIMENSIONS {
        return Err(format!(
            "Embedding dimensions must be between 1 and {MAX_VECTOR_DIMENSIONS}"
        ));
    }
    let mut out = Vec::with_capacity(VECTOR_HEADER_BYTES + vector.len() * FLOAT32_BYTES);
    out.extend_from_slice(VECTOR_MAGIC);
    out.push(VECTOR_FORMAT_VERSION);
    out.push(FLOAT32_ENCODING);
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&(vector.len() as u32).to_le_bytes());
    for &val in vector {
        let f = val as f32;
        if !val.is_finite() || !f.is_finite() {
            return Err("Embedding vector must contain only finite float32 values".to_string());
        }
        out.extend_from_slice(&f.to_le_bytes());
    }
    Ok(out)
}

pub fn decode_embedding_vector(raw: Option<&[u8]>) -> Option<Vec<f64>> {
    let bytes = raw?;
    if bytes.len() < VECTOR_HEADER_BYTES {
        return None;
    }
    if &bytes[0..4] != VECTOR_MAGIC {
        return None;
    }
    if bytes[4] != VECTOR_FORMAT_VERSION || bytes[5] != FLOAT32_ENCODING {
        return None;
    }
    if u16::from_le_bytes([bytes[6], bytes[7]]) != 0 {
        return None;
    }
    let dims = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
    if dims == 0 || dims > MAX_VECTOR_DIMENSIONS {
        return None;
    }
    if bytes.len() != VECTOR_HEADER_BYTES + dims * FLOAT32_BYTES {
        return None;
    }
    let mut out = Vec::with_capacity(dims);
    for i in 0..dims {
        let offset = VECTOR_HEADER_BYTES + i * FLOAT32_BYTES;
        let val = f32::from_le_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as f64;
        if !val.is_finite() {
            return None;
        }
        out.push(val);
    }
    Some(out)
}

pub fn decode_legacy_embedding_json(raw: Option<&str>) -> Option<Vec<f64>> {
    let text = raw?;
    let parsed: Vec<f64> = serde_json::from_str(text).ok()?;
    if parsed.is_empty() || parsed.len() > MAX_VECTOR_DIMENSIONS {
        return None;
    }
    if !parsed
        .iter()
        .all(|v| v.is_finite() && (*v as f32).is_finite())
    {
        return None;
    }
    Some(parsed)
}

pub fn decode_stored_embedding(blob: Option<&[u8]>, legacy_json: Option<&str>) -> Option<Vec<f64>> {
    decode_embedding_vector(blob).or_else(|| decode_legacy_embedding_json(legacy_json))
}

pub fn cosine_similarity(a: &[f64], b: &[f64]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0;
    let mut na = 0.0;
    let mut nb = 0.0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

pub struct ProductEmbeddingRow {
    pub product_id: String,
    pub embedding: Vec<f64>,
}

pub fn load_tenant_product_embeddings(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<ProductEmbeddingRow>, DbError> {
    let mut stmt = conn.prepare(
        "SELECT id, embedding, embedding_blob
         FROM products
         WHERE tenant_id = ?1
           AND (embedding_blob IS NOT NULL OR embedding IS NOT NULL)",
    )?;
    let rows = stmt.query_map(params![tenant_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, Option<String>>(1)?,
            r.get::<_, Option<Vec<u8>>>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, legacy, blob) = row?;
        if let Some(vec) = decode_stored_embedding(blob.as_deref(), legacy.as_deref()) {
            out.push(ProductEmbeddingRow {
                product_id: id,
                embedding: vec,
            });
        }
    }
    Ok(out)
}

// ============================================================================
// Invoice Line & Voice Cart Product Hydration
// ============================================================================

fn normalize_sku(value: &str) -> String {
    value
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect()
}

pub fn load_exact_sku_product_ids(
    conn: &Connection,
    tenant_id: &str,
    descriptions: &[&str],
) -> Result<HashMap<usize, String>, DbError> {
    let mut stmt =
        conn.prepare("SELECT id, sku FROM products WHERE tenant_id = ?1 AND is_active = 1")?;
    let products: Vec<(String, String)> = stmt
        .query_map(params![tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<Vec<_>, _>>()?;

    let mut out = HashMap::new();
    for (idx, desc) in descriptions.iter().enumerate() {
        let norm_desc = normalize_sku(desc);
        if let Some((pid, _)) = products.iter().find(|(_, sku)| {
            let ns = normalize_sku(sku);
            ns.len() >= 2 && norm_desc.contains(&ns)
        }) {
            out.insert(idx, pid.clone());
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchedProductSummaryDto {
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub cost: f64,
    pub stock: f64,
    pub unit_id: String,
    pub unit_name: Option<String>,
    pub unit_abbreviation: Option<String>,
    pub unit_equivalence: f64,
}

pub fn hydrate_invoice_product_summaries(
    conn: &Connection,
    tenant_id: &str,
    product_ids: &[String],
) -> Result<HashMap<String, MatchedProductSummaryDto>, DbError> {
    if product_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders: String = (0..product_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut bind: Vec<SqlValue> = vec![SqlValue::from(tenant_id.to_string())];
    for id in product_ids {
        bind.push(SqlValue::from(id.clone()));
    }

    let prod_sql = format!(
        "SELECT p.id, p.name, p.sku, COALESCE(p.cost, 0),
                COALESCE((SELECT SUM(ib.on_hand) FROM inventory_balances ib
                          WHERE ib.tenant_id = p.tenant_id AND ib.product_id = p.id), 0)
         FROM products p
         WHERE p.tenant_id = ?1 AND p.id IN ({placeholders})"
    );
    let mut stmt = conn.prepare(&prod_sql)?;
    let prod_rows: Vec<(String, String, String, f64, f64)> = stmt
        .query_map(params_from_iter(bind.clone()), |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let unit_placeholders: String = (0..product_ids.len())
        .map(|i| format!("?{}", i + 1))
        .collect::<Vec<_>>()
        .join(", ");
    let unit_bind: Vec<SqlValue> = product_ids
        .iter()
        .map(|id| SqlValue::from(id.clone()))
        .collect();
    let unit_sql = format!(
        "SELECT uxp.product_id, uxp.unit_id, u.name, u.abbreviation, uxp.equivalence, uxp.is_base
         FROM unit_x_product uxp
         INNER JOIN units u ON uxp.unit_id = u.id
         WHERE uxp.product_id IN ({unit_placeholders})"
    );
    struct UnitRow {
        product_id: String,
        unit_id: String,
        unit_name: Option<String>,
        unit_abbr: Option<String>,
        equivalence: f64,
        is_base: bool,
    }
    let mut u_stmt = conn.prepare(&unit_sql)?;
    let unit_rows: Vec<UnitRow> = u_stmt
        .query_map(params_from_iter(unit_bind), |r| {
            Ok(UnitRow {
                product_id: r.get(0)?,
                unit_id: r.get(1)?,
                unit_name: r.get(2)?,
                unit_abbr: r.get(3)?,
                equivalence: r.get(4)?,
                is_base: r.get::<_, i64>(5)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut units_by_product: HashMap<String, Vec<UnitRow>> = HashMap::new();
    for row in unit_rows {
        units_by_product
            .entry(row.product_id.clone())
            .or_default()
            .push(row);
    }

    let mut out = HashMap::new();
    for (pid, name, sku, cost, stock) in prod_rows {
        let Some(ulist) = units_by_product.get(&pid) else {
            continue;
        };
        let Some(u) = ulist.iter().find(|u| u.is_base).or_else(|| ulist.first()) else {
            continue;
        };
        out.insert(
            pid.clone(),
            MatchedProductSummaryDto {
                product_id: pid,
                product_name: name,
                product_sku: sku,
                cost,
                stock,
                unit_id: u.unit_id.clone(),
                unit_name: u.unit_name.clone(),
                unit_abbreviation: u.unit_abbr.clone(),
                unit_equivalence: u.equivalence,
            },
        );
    }
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MatchedCartProductDto {
    pub product_id: String,
    pub product_name: String,
    pub product_sku: String,
    pub unit_id: String,
    pub unit_name: Option<String>,
    pub unit_abbreviation: Option<String>,
    pub unit_equivalence: f64,
    pub unit_price: f64,
    pub tax_rate: f64,
    pub stock: f64,
    pub site_stock: Option<f64>,
    pub sell_by_fraction: bool,
    pub fraction_step: Option<f64>,
    pub fraction_minimum: Option<f64>,
    pub similarity: f64,
}

pub fn hydrate_cart_products(
    conn: &Connection,
    tenant_id: &str,
    site_id: Option<&str>,
    product_ids: &[String],
) -> Result<HashMap<String, MatchedCartProductDto>, DbError> {
    if product_ids.is_empty() {
        return Ok(HashMap::new());
    }
    let placeholders: String = (0..product_ids.len())
        .map(|i| format!("?{}", i + 2))
        .collect::<Vec<_>>()
        .join(", ");
    let mut bind: Vec<SqlValue> = vec![SqlValue::from(tenant_id.to_string())];
    for id in product_ids {
        bind.push(SqlValue::from(id.clone()));
    }

    let prod_sql = format!(
        "SELECT p.id, p.name, p.sku, COALESCE(p.price, 0), COALESCE(p.tax_rate, 0),
                COALESCE((SELECT SUM(ib.on_hand) FROM inventory_balances ib
                          WHERE ib.tenant_id = p.tenant_id AND ib.product_id = p.id), 0),
                COALESCE(p.sell_by_fraction, 0), p.fraction_step, p.fraction_minimum
         FROM products p
         WHERE p.tenant_id = ?1 AND p.id IN ({placeholders})"
    );
    struct CartProdRow {
        id: String,
        name: String,
        sku: String,
        price: f64,
        tax_rate: f64,
        stock: f64,
        sell_by_fraction: bool,
        fraction_step: Option<f64>,
        fraction_minimum: Option<f64>,
    }
    let mut stmt = conn.prepare(&prod_sql)?;
    let prod_rows: Vec<CartProdRow> = stmt
        .query_map(params_from_iter(bind.clone()), |r| {
            Ok(CartProdRow {
                id: r.get(0)?,
                name: r.get(1)?,
                sku: r.get(2)?,
                price: r.get(3)?,
                tax_rate: r.get(4)?,
                stock: r.get(5)?,
                sell_by_fraction: r.get::<_, i64>(6)? != 0,
                fraction_step: r.get(7)?,
                fraction_minimum: r.get(8)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut site_stocks: HashMap<String, f64> = HashMap::new();
    if let Some(sid) = site_id {
        let site_placeholders: String = (0..product_ids.len())
            .map(|i| format!("?{}", i + 3))
            .collect::<Vec<_>>()
            .join(", ");
        let mut s_bind: Vec<SqlValue> = vec![
            SqlValue::from(tenant_id.to_string()),
            SqlValue::from(sid.to_string()),
        ];
        for id in product_ids {
            s_bind.push(SqlValue::from(id.clone()));
        }
        let s_sql = format!(
            "SELECT product_id, COALESCE(on_hand, 0)
             FROM inventory_balances
             WHERE tenant_id = ?1 AND site_id = ?2 AND product_id IN ({site_placeholders})"
        );
        let mut s_stmt = conn.prepare(&s_sql)?;
        for row in s_stmt.query_map(params_from_iter(s_bind), |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
        })? {
            let (pid, oh) = row?;
            site_stocks.insert(pid, oh);
        }
    }

    let unit_sql = format!(
        "SELECT uxp.product_id, uxp.unit_id, u.name, u.abbreviation, uxp.equivalence,
                COALESCE(uxp.price, 0), uxp.is_base
         FROM unit_x_product uxp
         INNER JOIN units u ON uxp.unit_id = u.id
         WHERE u.tenant_id = ?1 AND uxp.product_id IN ({placeholders})"
    );
    struct CartUnitRow {
        product_id: String,
        unit_id: String,
        unit_name: Option<String>,
        unit_abbr: Option<String>,
        equivalence: f64,
        price: f64,
        is_base: bool,
    }
    let mut u_stmt = conn.prepare(&unit_sql)?;
    let unit_rows: Vec<CartUnitRow> = u_stmt
        .query_map(params_from_iter(bind), |r| {
            Ok(CartUnitRow {
                product_id: r.get(0)?,
                unit_id: r.get(1)?,
                unit_name: r.get(2)?,
                unit_abbr: r.get(3)?,
                equivalence: r.get(4)?,
                price: r.get(5)?,
                is_base: r.get::<_, i64>(6)? != 0,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let mut units_by_product: HashMap<String, Vec<CartUnitRow>> = HashMap::new();
    for row in unit_rows {
        units_by_product
            .entry(row.product_id.clone())
            .or_default()
            .push(row);
    }

    let mut out = HashMap::new();
    for p in prod_rows {
        let Some(ulist) = units_by_product.get(&p.id) else {
            continue;
        };
        let Some(u) = ulist.iter().find(|u| u.is_base).or_else(|| ulist.first()) else {
            continue;
        };
        let resolved_unit_price = if u.price > 0.0 { u.price } else { p.price };
        let resolved_site_stock = site_id.map(|_| *site_stocks.get(&p.id).unwrap_or(&0.0));
        out.insert(
            p.id.clone(),
            MatchedCartProductDto {
                product_id: p.id,
                product_name: p.name,
                product_sku: p.sku,
                unit_id: u.unit_id.clone(),
                unit_name: u.unit_name.clone(),
                unit_abbreviation: u.unit_abbr.clone(),
                unit_equivalence: u.equivalence,
                unit_price: resolved_unit_price,
                tax_rate: p.tax_rate,
                stock: p.stock,
                site_stock: resolved_site_stock,
                sell_by_fraction: p.sell_by_fraction,
                fraction_step: p.fraction_step,
                fraction_minimum: p.fraction_minimum,
                similarity: 0.0,
            },
        );
    }
    Ok(out)
}

// ============================================================================
// Colombian Invoice Normalization & Upload Lookup
// ============================================================================

#[derive(Debug, Clone)]
pub struct InvoiceUploadRow {
    pub id: String,
    pub mime_type: String,
    pub size_bytes: i64,
    pub payload_base64: String,
    pub payload_hash: String,
}

pub fn find_invoice_upload(
    conn: &Connection,
    tenant_id: &str,
    site_id: &str,
    upload_id: &str,
) -> Result<Option<InvoiceUploadRow>, DbError> {
    Ok(conn
        .query_row(
            "SELECT id, mime_type, size_bytes, payload_base64, payload_hash
             FROM invoice_uploads
             WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3
             LIMIT 1",
            params![upload_id, tenant_id, site_id],
            |r| {
                Ok(InvoiceUploadRow {
                    id: r.get(0)?,
                    mime_type: r.get(1)?,
                    size_bytes: r.get(2)?,
                    payload_base64: r.get(3)?,
                    payload_hash: r.get(4)?,
                })
            },
        )
        .optional()?)
}

fn normalize_tax_digits(raw: Option<&str>) -> String {
    raw.unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_digit())
        .collect()
}

pub fn find_provider_id_for_invoice(
    conn: &Connection,
    tenant_id: &str,
    supplier_name: &str,
    supplier_nit: Option<&str>,
) -> Result<Option<String>, DbError> {
    let mut stmt = conn
        .prepare("SELECT id, name, tax_id FROM providers WHERE tenant_id = ?1 AND is_active = 1")?;
    let rows: Vec<(String, String, Option<String>)> = stmt
        .query_map(params![tenant_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<Result<Vec<_>, _>>()?;

    let target_nit = normalize_tax_digits(supplier_nit);
    if !target_nit.is_empty()
        && let Some((id, _, _)) = rows
            .iter()
            .find(|(_, _, tid)| normalize_tax_digits(tid.as_deref()) == target_nit)
    {
        return Ok(Some(id.clone()));
    }

    let name_lower = supplier_name.trim().to_lowercase();
    if name_lower.is_empty() {
        return Ok(None);
    }
    if let Some((id, _, _)) = rows.iter().find(|(_, cname, _)| {
        let cand = cname.trim().to_lowercase();
        cand == name_lower || name_lower.contains(&cand) || cand.contains(&name_lower)
    }) {
        return Ok(Some(id.clone()));
    }
    Ok(None)
}

pub fn extract_nit(raw: Option<&str>) -> Option<String> {
    let raw = raw?;
    let cleaned: String = raw
        .chars()
        .filter(|c| *c != '.' && !c.is_whitespace())
        .collect();
    let bytes = cleaned.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let len = i - start;
            if len == 9 || len == 10 {
                let base = &cleaned[start..i];
                if i + 2 <= bytes.len()
                    && bytes[i] == b'-'
                    && bytes[i + 1].is_ascii_digit()
                    && (i + 2 == bytes.len() || !bytes[i + 2].is_ascii_digit())
                {
                    return Some(format!("{base}-{}", bytes[i + 1] as char));
                }
                return Some(base.to_string());
            }
        } else {
            i += 1;
        }
    }
    None
}

pub fn detect_colombian_iva_rate(subtotal: Option<f64>, tax_amount: Option<f64>) -> Option<i64> {
    let sub = subtotal?;
    let tax = tax_amount?;
    if sub <= 0.0 || !sub.is_finite() || !tax.is_finite() {
        return None;
    }
    let observed = (tax / sub) * 100.0;
    let mut best: Option<i64> = None;
    let mut best_delta = f64::INFINITY;
    for rate in [0i64, 5, 19] {
        let delta = (observed - rate as f64).abs();
        if delta < best_delta {
            best = Some(rate);
            best_delta = delta;
        }
    }
    if best_delta <= 1.0 { best } else { None }
}

pub fn normalize_invoice_number(raw: Option<&str>) -> Option<String> {
    let cleaned: String = raw?
        .to_ascii_uppercase()
        .chars()
        .filter(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == '-')
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

pub struct NormalizedColombianInvoice {
    pub supplier_name: String,
    pub supplier_nit: Option<String>,
    pub invoice_number: Option<String>,
    pub iva_rate: Option<i64>,
    pub lines_sum: f64,
}

pub fn normalize_colombian_invoice(
    supplier_name: Option<&str>,
    supplier_tax_id: Option<&str>,
    invoice_number: Option<&str>,
    subtotal: Option<f64>,
    tax_amount: Option<f64>,
    line_totals: &[Option<f64>],
) -> NormalizedColombianInvoice {
    let name = supplier_name.unwrap_or("").trim().to_string();
    let nit = extract_nit(supplier_tax_id).or_else(|| extract_nit(Some(&name)));
    let iva_rate = detect_colombian_iva_rate(subtotal, tax_amount);
    let lines_sum = line_totals.iter().flatten().copied().sum();
    NormalizedColombianInvoice {
        supplier_name: name,
        supplier_nit: nit,
        invoice_number: normalize_invoice_number(invoice_number),
        iva_rate,
        lines_sum,
    }
}

// ============================================================================
// Transactional OCR Draft Purchase Confirmation
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmOcrSupplierInput {
    pub name: String,
    pub nit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmOcrTotalsInput {
    pub subtotal: f64,
    pub iva: f64,
    pub total: f64,
    pub lines_sum: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmOcrLineInput {
    pub description: String,
    pub quantity: f64,
    pub unit_price: f64,
    pub net_cost_confirmed: bool,
    pub matched_product_id: String,
    pub unit_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfirmInvoiceDraftInput {
    pub upload_id: String,
    pub extract_audit_id: String,
    pub provider_id: String,
    pub supplier: ConfirmOcrSupplierInput,
    pub invoice_number: Option<String>,
    pub totals: ConfirmOcrTotalsInput,
    pub lines: Vec<ConfirmOcrLineInput>,
}

pub fn confirm_ocr_draft_purchase(
    pool: &DbPool,
    anchor_key: Option<&AuditAnchorKey>,
    tenant_id: &str,
    site_id: &str,
    user_id: &str,
    input: &ConfirmInvoiceDraftInput,
    canonical_input_value: &Value,
) -> Result<PurchaseDetailRecord, AiDbError> {
    let confirmation_hash = hash_canonical_input(canonical_input_value);
    let now_dt = Utc::now();

    let purchase_id = pool.with_immediate_tx(|tx| {
        let existing: Option<(String, String, Option<String>)> = tx
            .query_row(
                "SELECT id, site_id, ocr_confirmation_hash
                 FROM purchases
                 WHERE tenant_id = ?1 AND ocr_extract_audit_id = ?2
                 LIMIT 1",
                params![tenant_id, input.extract_audit_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        if let Some((existing_id, existing_site, existing_hash)) = existing {
            if existing_site != site_id {
                return Err(AiDbError::not_found("Invoice extraction not found"));
            }
            if existing_hash.as_deref() != Some(confirmation_hash.as_str()) {
                return Err(AiDbError::Conflict {
                    error_code: None,
                    message:
                        "This invoice extraction was confirmed with different reviewed data"
                            .to_string(),
                });
            }
            return Ok(existing_id);
        }

        let settings = resolve_ai_settings(tx, tenant_id, now_dt)?;
        if !settings.enabled || !settings.features.invoice_ocr.enabled {
            return Err(AiDbError::bad_request_code(
                "AI_DISABLED",
                "Invoice OCR is disabled for this tenant",
                None,
            ));
        }

        if (input.totals.total - input.totals.lines_sum).abs() > 100.0 {
            return Err(AiDbError::bad_request(
                "Invoice totals do not match the reviewed line totals",
            ));
        }

        let upload = find_invoice_upload(tx, tenant_id, site_id, &input.upload_id)?
            .ok_or_else(|| AiDbError::not_found("Invoice upload not found"))?;

        let extraction_exists: bool = tx
            .query_row(
                "SELECT 1 FROM ai_audit_log
                 WHERE id = ?1 AND tenant_id = ?2 AND site_id = ?3
                   AND feature = 'invoiceOcr' AND error_code IS NULL
                 LIMIT 1",
                params![input.extract_audit_id, tenant_id, site_id],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false);
        let linked_audit: bool = if extraction_exists {
            tx.query_row(
                "SELECT 1 FROM audit_logs
                 WHERE tenant_id = ?1
                   AND action = 'ai.invoice_ocr.extract'
                   AND resource_type = 'ai_feature'
                   AND resource_id = ?2
                   AND json_extract(metadata, '$.aiAuditLogId') = ?3
                   AND json_extract(metadata, '$.payloadHash') = ?4
                 LIMIT 1",
                params![
                    tenant_id,
                    input.upload_id,
                    input.extract_audit_id,
                    upload.payload_hash
                ],
                |_| Ok(true),
            )
            .optional()?
            .unwrap_or(false)
        } else {
            false
        };
        if !linked_audit {
            return Err(AiDbError::not_found("Invoice extraction not found"));
        }

        let provider_active: Option<Option<i64>> = tx
            .query_row(
                "SELECT is_active FROM providers WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![input.provider_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if !matches!(provider_active, Some(Some(1)) | Some(None)) {
            return Err(AiDbError::bad_request(
                "Selected provider was not found or is inactive",
            ));
        }

        let seq_row: Option<(String, String, i64, String)> = tx
            .query_row(
                "SELECT seq.id, seq.prefix, seq.current_value, seq.site_id
                 FROM sequentials seq
                 INNER JOIN sites s ON seq.site_id = s.id
                 WHERE seq.tenant_id = ?1
                   AND seq.document_type = 'purchase'
                   AND s.tenant_id = ?1
                   AND s.is_active = 1
                   AND seq.site_id = ?2
                 LIMIT 1",
                params![tenant_id, site_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let Some((seq_id, seq_prefix, seq_current, seq_site_id)) = seq_row else {
            return Err(AiDbError::bad_request_code(
                "PURCHASE_SEQUENTIAL_MISSING",
                "No active purchase sequential is configured for the selected site",
                Some(json!({ "siteId": site_id })),
            ));
        };

        let site_active: Option<i64> = tx
            .query_row(
                "SELECT is_active FROM sites WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                params![seq_site_id, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if site_active != Some(1) {
            return Err(AiDbError::bad_request(
                "Selected purchase site was not found or is inactive",
            ));
        }

        struct ResolvedDraftItem {
            id: String,
            product_id: String,
            quantity: f64,
            unit_id: String,
            equivalence: f64,
            cost_per_unit: f64,
            base_unit_cost: f64,
            total: f64,
        }
        let mut subtotal = 0.0;
        let mut resolved_rows: Vec<ResolvedDraftItem> = Vec::with_capacity(input.lines.len());

        for line in &input.lines {
            let prod: Option<(String, i64, i64, String, i64)> = tx
                .query_row(
                    "SELECT name, COALESCE(is_active, 1), COALESCE(tracks_stock, 1), COALESCE(catalog_type, 'standard'), COALESCE(tracks_serials, 0)
                     FROM products WHERE id = ?1 AND tenant_id = ?2 LIMIT 1",
                    params![line.matched_product_id, tenant_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let Some((prod_name, is_active, tracks_stock, catalog_type, tracks_serials)) = prod
            else {
                return Err(AiDbError::not_found(format!(
                    "Product {} was not found or is inactive",
                    line.matched_product_id
                )));
            };
            if is_active == 0 {
                return Err(AiDbError::not_found(format!(
                    "Product {} was not found or is inactive",
                    line.matched_product_id
                )));
            }
            assert_aggregate_stock_mutation_allowed(
                "standard",
                tracks_stock != 0,
                false,
                false,
                1.0,
            )?;

            let unit_row: Option<(f64, i64)> = tx
                .query_row(
                    "SELECT uxp.equivalence, COALESCE(u.is_active, 1)
                     FROM unit_x_product uxp
                     INNER JOIN units u ON uxp.unit_id = u.id
                     WHERE uxp.product_id = ?1 AND uxp.unit_id = ?2 AND u.tenant_id = ?3
                     LIMIT 1",
                    params![line.matched_product_id, line.unit_id, tenant_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((equivalence, unit_active)) = unit_row else {
                return Err(AiDbError::bad_request(format!(
                    "Unit selection is invalid for product \"{prod_name}\""
                )));
            };
            if unit_active == 0 {
                return Err(AiDbError::bad_request(format!(
                    "Unit selection is invalid for product \"{prod_name}\""
                )));
            }
            let normalized_qty = round_quantity(line.quantity * equivalence, 12);
            if !normalized_qty.is_finite() || normalized_qty <= 0.0 || equivalence <= 0.0 {
                return Err(AiDbError::bad_request(
                    "The selected quantity must resolve to a positive stock quantity",
                ));
            }
            if tracks_serials != 0 {
                if (normalized_qty - normalized_qty.round()).abs() > 1e-9 || normalized_qty <= 0.0 {
                    return Err(AiDbError::bad_request_code(
                        "PRODUCT_SERIAL_QUANTITY_WHOLE_REQUIRED",
                        "Serialized products must be sold as whole base units",
                        Some(json!({ "quantity": normalized_qty })),
                    ));
                }
                return Err(AiDbError::bad_request_code(
                    "PRODUCT_SERIAL_SELECTION_REQUIRED",
                    "Provide exactly one serial number per received serialized unit",
                    Some(json!({
                        "requiredCount": normalized_qty.round() as i64,
                        "suppliedCount": 0,
                    })),
                ));
            }

            // A draft moves no stock yet, so missing lot details are left for the receipt.
            assert_aggregate_stock_mutation_allowed(
                &catalog_type,
                true,
                false,
                false,
                normalized_qty,
            )?;

            let cost_per_unit = round_money(line.unit_price);
            let base_unit_cost = round_money(cost_per_unit / equivalence);
            let line_total = round_money(cost_per_unit * line.quantity);
            subtotal = round_money(subtotal + line_total);

            resolved_rows.push(ResolvedDraftItem {
                id: nanoid_21(),
                product_id: line.matched_product_id.clone(),
                quantity: line.quantity,
                unit_id: line.unit_id.clone(),
                equivalence,
                cost_per_unit,
                base_unit_cost,
                total: line_total,
            });
        }

        if round_money(subtotal - input.totals.subtotal) != 0.0
            || round_money(round_money(input.totals.subtotal + input.totals.iva) - input.totals.total)
                != 0.0
        {
            return Err(AiDbError::bad_request(
                "Reviewed invoice totals do not match the purchase lines and tax",
            ));
        }

        let now = now_iso_utc();
        let next_val = seq_current + 1;
        tx.execute(
            "UPDATE sequentials SET current_value = ?1, updated_at = ?2 WHERE id = ?3 AND tenant_id = ?4",
            params![next_val, now, seq_id, tenant_id],
        )?;
        let purchase_number = format!("{seq_prefix}{next_val:06}");

        let mut note_parts = vec!["OCR invoice draft".to_string()];
        if let Some(ref inv) = input.invoice_number
            && !inv.is_empty()
        {
            note_parts.push(format!("Invoice {inv}"));
        }
        if !input.supplier.name.is_empty() {
            note_parts.push(format!("Supplier {}", input.supplier.name));
        }
        let notes = note_parts.join(" · ");

        let id = nanoid_21();
        tx.execute(
            "INSERT INTO purchases (
                id, tenant_id, purchase_number, provider_id, order_id,
                ocr_extract_audit_id, ocr_confirmation_hash, site_id, status,
                subtotal, total, notes, created_by, sync_status, sync_version,
                created_at, updated_at
             ) VALUES (
                ?1, ?2, ?3, ?4, NULL,
                ?5, ?6, ?7, 'draft',
                ?8, ?8, ?9, ?10, 'pending', 1,
                ?11, ?11
             )",
            params![
                id,
                tenant_id,
                purchase_number,
                input.provider_id,
                input.extract_audit_id,
                confirmation_hash,
                seq_site_id,
                subtotal,
                notes,
                user_id,
                now
            ],
        )?;

        for item in &resolved_rows {
            tx.execute(
                "INSERT INTO purchase_items (
                    id, purchase_id, product_id, quantity, unit_id,
                    unit_equivalence, cost_per_unit, base_unit_cost, total
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    item.id,
                    id,
                    item.product_id,
                    item.quantity,
                    item.unit_id,
                    item.equivalence,
                    item.cost_per_unit,
                    item.base_unit_cost,
                    item.total
                ],
            )?;
        }

        enqueue_sync_in_tx(
            tx,
            &EnqueueSyncArgs {
                tenant_id,
                entity_type: "purchases",
                entity_id: &id,
                operation: "create",
                data: &json!({
                    "id": id,
                    "purchaseNumber": purchase_number,
                    "providerId": input.provider_id,
                    "total": subtotal,
                    "siteId": seq_site_id,
                    "status": "draft",
                }),
                device_id: None,
                idempotency_key: None,
                operation_id: None,
            },
        )?;

        let meta = json!({
            "extractAuditId": input.extract_audit_id,
            "purchaseId": id,
            "purchaseNumber": purchase_number,
            "supplierName": input.supplier.name,
            "supplierNit": input.supplier.nit,
            "invoiceNumber": input.invoice_number,
            "subtotal": input.totals.subtotal,
            "total": input.totals.total,
            "linesSum": input.totals.lines_sum,
            "netCostReviewed": input.lines.iter().all(|l| l.net_cost_confirmed),
            "payloadHash": upload.payload_hash,
            "mimeType": upload.mime_type,
            "sizeBytes": upload.size_bytes,
            "lineCount": input.lines.len(),
            "matchedLineCount": input.lines.len(),
        });
        write_audit_log_in_tx(
            tx,
            anchor_key,
            &WriteAuditLogArgs {
                id: None,
                tenant_id,
                actor_id: user_id,
                action: "ai.invoice_ocr.confirm",
                resource_type: "ai_feature",
                resource_id: &input.upload_id,
                before: None,
                after: None,
                metadata: Some(&meta),
                operation_id: None,
                created_at: None,
            },
        )?;

        Ok::<_, AiDbError>(id)
    })?;

    let record = pool.with_conn(|conn| get_purchase_record(conn, tenant_id, &purchase_id))?;
    record.ok_or_else(|| AiDbError::not_found("Purchase not found"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_codec_roundtrip_and_cosine() {
        let vec = vec![0.5, -1.25, 3.0, 0.0];
        let encoded = encode_embedding_vector(&vec).unwrap();
        let decoded = decode_embedding_vector(Some(&encoded)).unwrap();
        assert_eq!(decoded.len(), 4);
        assert!((decoded[0] - 0.5).abs() < 1e-6);
        assert!((decoded[1] + 1.25).abs() < 1e-6);
        assert!((cosine_similarity(&vec, &decoded) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn ollama_cloud_classification_matches_ts() {
        assert!(is_ollama_cloud_model_name("llama3.2:cloud"));
        assert!(is_ollama_cloud_model_name("qwen3:8b-cloud"));
        assert!(is_ollama_cloud_model_name("ollama.com/library/llama3.2"));
        assert!(!is_ollama_cloud_model_name(
            "registry.ollama.ai/library/llama3.2"
        ));
        assert!(!is_ollama_cloud_model_name("llama3.2:latest"));
        assert_eq!(
            canonical_ollama_model_name("registry.ollama.ai/library/llama3.2"),
            "llama3.2:latest"
        );
        assert!(is_ollama_cloud_host("https://ollama.com"));
        assert!(is_ollama_cloud_host("https://api.ollama.ai."));
        assert!(!is_ollama_cloud_host("http://127.0.0.1:11434"));
    }

    #[test]
    fn colombian_invoice_normalizer_extracts_nit_and_iva() {
        let norm = normalize_colombian_invoice(
            Some("Distribuidora ABC NIT 900.123.456-7"),
            None,
            Some("fv-00123 "),
            Some(100_000.0),
            Some(19_000.0),
            &[Some(60_000.0), Some(40_000.0)],
        );
        assert_eq!(norm.supplier_nit.as_deref(), Some("900123456-7"));
        assert_eq!(norm.invoice_number.as_deref(), Some("FV-00123"));
        assert_eq!(norm.iva_rate, Some(19));
        assert!((norm.lines_sum - 100_000.0).abs() < 1e-6);
    }

    #[test]
    fn usage_cursor_roundtrips_spaces_without_plus_corruption() {
        let ts = "2026-05-01 12:00:00";
        let id = "audit id+1";
        let cursor = encode_usage_cursor(ts, id);
        assert!(
            cursor.contains("%20") && !cursor.contains("05-01+12"),
            "cursor must percent-encode spaces like JS encodeURIComponent: {cursor}"
        );
        let (decoded_ts, decoded_id) = parse_usage_cursor(&cursor);
        assert_eq!(decoded_ts, ts);
        assert_eq!(decoded_id.as_deref(), Some(id));
    }
}
