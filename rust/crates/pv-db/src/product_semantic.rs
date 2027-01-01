//! Semantic product search & embedding health repository mirroring
//! `packages/server/src/trpc/routers/products/semantic.ts` and
//! `packages/server/src/services/ai/embeddings.ts`.

use rusqlite::{Connection, params};
use serde::Serialize;
use serde_json::Value;

use crate::DbError;
use crate::companies::read_tenant_settings_json;

const DEFAULT_OPENAI_EMBEDDING_MODEL: &str = "text-embedding-3-small";
const DEFAULT_OLLAMA_EMBEDDING_MODEL: &str = "embeddinggemma";

/// Resolves the active embedding model ID for a tenant without performing any
/// network calls, matching `resolveActiveEmbeddingModelId` in TS.
pub fn resolve_active_embedding_model_id(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Option<&'static str>, DbError> {
    let settings = read_tenant_settings_json(conn, tenant_id)?;
    let Some(ai) = settings.get("ai").and_then(Value::as_object) else {
        return Ok(None);
    };
    if ai.get("enabled").and_then(Value::as_bool) != Some(true) {
        return Ok(None);
    }

    let provider_id = match ai.get("providerId").and_then(Value::as_str) {
        Some("anthropic") => "anthropic",
        Some("openai") => "openai",
        Some("ollama") => "ollama",
        _ => "anthropic",
    };

    match provider_id {
        "openai" => {
            let configured = std::env::var("OPENAI_API_KEY")
                .ok()
                .is_some_and(|v| !v.trim().is_empty());
            Ok(configured.then_some(DEFAULT_OPENAI_EMBEDDING_MODEL))
        }
        "ollama" => Ok(Some(DEFAULT_OLLAMA_EMBEDDING_MODEL)),
        _ => Ok(None),
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddingHealthDto {
    pub mode: &'static str,
    pub active_model_id: Option<&'static str>,
    pub total_products: i64,
    pub embedded_count: i64,
    pub unembedded_count: i64,
    pub stale_count: i64,
    pub stale_sample_model_ids: Vec<String>,
    pub last_embedded_at: Option<String>,
}

pub fn get_embedding_health(
    conn: &Connection,
    tenant_id: &str,
) -> Result<EmbeddingHealthDto, DbError> {
    let active_model_id = resolve_active_embedding_model_id(conn, tenant_id)?;

    let (total_products, embedded_count, stale_count, last_embedded_at): (
        i64,
        i64,
        i64,
        Option<String>,
    ) = if let Some(active) = active_model_id {
        conn.query_row(
            "SELECT
                count(*),
                count(CASE WHEN embedding_blob IS NOT NULL OR embedding IS NOT NULL THEN 1 END),
                count(CASE WHEN (embedding_blob IS NOT NULL OR embedding IS NOT NULL)
                    AND coalesce(embedding_model, '') <> ?2 THEN 1 END),
                max(embedded_at)
             FROM products
             WHERE tenant_id = ?1",
            params![tenant_id, active],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?
    } else {
        conn.query_row(
            "SELECT
                count(*),
                count(CASE WHEN embedding_blob IS NOT NULL OR embedding IS NOT NULL THEN 1 END),
                0,
                max(embedded_at)
             FROM products
             WHERE tenant_id = ?1",
            params![tenant_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?
    };

    let unembedded_count = (total_products - embedded_count).max(0);

    let mut stale_sample_model_ids = Vec::new();
    if let Some(active) = active_model_id
        && stale_count > 0
    {
        let mut stmt = conn.prepare(
            "SELECT DISTINCT embedding_model
             FROM products
             WHERE tenant_id = ?1
               AND (embedding_blob IS NOT NULL OR embedding IS NOT NULL)
               AND coalesce(embedding_model, '') <> ?2
             LIMIT 3",
        )?;
        let rows = stmt
            .query_map(params![tenant_id, active], |r| {
                r.get::<_, Option<String>>(0)
            })?
            .collect::<Result<Vec<_>, _>>()?;
        for id in rows.into_iter().flatten() {
            if !id.is_empty() {
                stale_sample_model_ids.push(id);
            }
        }
    }

    let Some(active) = active_model_id else {
        return Ok(EmbeddingHealthDto {
            mode: "unavailable",
            active_model_id: None,
            total_products,
            embedded_count,
            unembedded_count,
            stale_count: 0,
            stale_sample_model_ids: Vec::new(),
            last_embedded_at,
        });
    };

    Ok(EmbeddingHealthDto {
        mode: "available",
        active_model_id: Some(active),
        total_products,
        embedded_count,
        unembedded_count,
        stale_count,
        stale_sample_model_ids,
        last_embedded_at,
    })
}

pub fn count_tenant_products(conn: &Connection, tenant_id: &str) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT count(*) FROM products WHERE tenant_id = ?1",
        params![tenant_id],
        |r| r.get(0),
    )?)
}

pub fn count_tenant_categories(conn: &Connection, tenant_id: &str) -> Result<i64, DbError> {
    Ok(conn.query_row(
        "SELECT count(*) FROM categories WHERE tenant_id = ?1",
        params![tenant_id],
        |r| r.get(0),
    )?)
}
