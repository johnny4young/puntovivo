//! Semantic product search & embedding health repository mirroring
//! `packages/server/src/trpc/routers/products/semantic.ts` and
//! `packages/server/src/services/ai/embeddings.ts`.

use std::collections::{HashMap, HashSet};

use rusqlite::{Connection, TransactionBehavior, params};
use serde::Serialize;
use serde_json::Value;

use crate::ai::{ProductEmbeddingRow, decode_stored_embedding};
use crate::companies::read_tenant_settings_json;
use crate::products::{
    PRODUCT_SELECT_COLS, find_exact_product_matches_simple, find_fts_product_matches_or,
    map_product_base_row,
};
use crate::{DbError, now_iso_utc};

pub const SEMANTIC_CANDIDATE_LIMIT: usize = 200;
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

fn append_unique_candidates(
    matches: &mut Vec<String>,
    seen: &mut HashSet<String>,
    ids: Vec<String>,
    max_candidates: usize,
) {
    for id in ids {
        if matches.len() >= max_candidates {
            break;
        }
        if seen.insert(id.clone()) {
            matches.push(id);
        }
    }
}

/// Bounded hybrid literal shortlist mirroring `findSemanticProductCandidates`.
pub fn find_semantic_product_candidates(
    conn: &Connection,
    tenant_id: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<String>, DbError> {
    let max_candidates = limit.clamp(1, SEMANTIC_CANDIDATE_LIMIT);
    let mut matches: Vec<String> = Vec::with_capacity(max_candidates);
    let mut seen: HashSet<String> = HashSet::new();

    let exact = find_exact_product_matches_simple(conn, tenant_id, query, max_candidates as i64)?;
    append_unique_candidates(&mut matches, &mut seen, exact, max_candidates);

    let remaining = max_candidates.saturating_sub(matches.len());
    if remaining == 0 {
        return Ok(matches);
    }

    let fts = find_fts_product_matches_or(conn, tenant_id, query, remaining as i64)?;
    let fts_count = fts.len();
    append_unique_candidates(&mut matches, &mut seen, fts, max_candidates);

    if fts_count > 0 || matches.len() >= max_candidates {
        return Ok(matches);
    }

    let like_limit = (max_candidates - matches.len()) as i64;
    let escaped = query
        .replace('!', "!!")
        .replace('%', "!%")
        .replace('_', "!_");
    let pattern = format!("%{escaped}%");
    let mut stmt = conn.prepare_cached(
        "SELECT id FROM products
         WHERE tenant_id = ?1
           AND catalog_type <> 'variant_parent'
           AND (name LIKE ?2 ESCAPE '!' OR sku LIKE ?2 ESCAPE '!' OR barcode LIKE ?2 ESCAPE '!')
         ORDER BY name ASC, id ASC
         LIMIT ?3",
    )?;
    let substring_ids: Vec<String> = stmt
        .query_map(params![tenant_id, pattern, like_limit], |r| r.get(0))?
        .collect::<Result<Vec<_>, _>>()?;
    append_unique_candidates(&mut matches, &mut seen, substring_ids, max_candidates);
    Ok(matches)
}

/// Loads embeddings only for the bounded candidate shortlist matching `embedding_model`.
pub fn load_semantic_candidate_embeddings(
    conn: &Connection,
    tenant_id: &str,
    candidate_ids: &[String],
    embedding_model: &str,
) -> Result<Vec<ProductEmbeddingRow>, DbError> {
    let mut seen = HashSet::new();
    let mut bounded = Vec::new();
    for id in candidate_ids {
        if bounded.len() >= SEMANTIC_CANDIDATE_LIMIT {
            break;
        }
        if seen.insert(id.as_str()) {
            bounded.push(id.as_str());
        }
    }
    if bounded.is_empty() {
        return Ok(Vec::new());
    }
    let ids_json = serde_json::to_string(&bounded).unwrap_or_else(|_| "[]".into());
    let mut stmt = conn.prepare_cached(
        "SELECT id, embedding_blob, embedding
         FROM products
         WHERE tenant_id = ?1
           AND embedding_model = ?2
           AND id IN (SELECT value FROM json_each(?3))",
    )?;
    let rows = stmt
        .query_map(params![tenant_id, embedding_model, ids_json], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<Vec<u8>>>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut out = Vec::with_capacity(rows.len());
    for (product_id, blob, legacy_json) in rows {
        if let Some(embedding) = decode_stored_embedding(blob.as_deref(), legacy_json.as_deref()) {
            out.push(ProductEmbeddingRow {
                product_id,
                embedding,
            });
        }
    }
    Ok(out)
}

/// Hydrates full `productSelection` rows in ranked order and attaches `similarity`.
pub fn hydrate_semantic_products(
    conn: &Connection,
    tenant_id: &str,
    ranked: &[(String, f64)],
) -> Result<Vec<Value>, DbError> {
    if ranked.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<&str> = ranked.iter().map(|(id, _)| id.as_str()).collect();
    let ids_json = serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into());
    let sql = format!(
        "SELECT {PRODUCT_SELECT_COLS}
         FROM products
         LEFT JOIN categories ON products.category_id = categories.id
         LEFT JOIN locations ON products.location_id = locations.id
         LEFT JOIN providers ON products.provider_id = providers.id
         LEFT JOIN vat_rates ON products.vat_rate_id = vat_rates.id
         LEFT JOIN pharmacy_product_profiles
           ON pharmacy_product_profiles.product_id = products.id
          AND pharmacy_product_profiles.tenant_id = ?1
         WHERE products.tenant_id = ?1
           AND products.id IN (SELECT value FROM json_each(?2))"
    );
    let mut stmt = conn.prepare_cached(&sql)?;
    let rows = stmt
        .query_map(params![tenant_id, ids_json], map_product_base_row)?
        .collect::<Result<Vec<_>, _>>()?;
    let mut by_id: HashMap<String, Value> = HashMap::with_capacity(rows.len());
    for row in rows {
        let id = row.id.clone();
        if let Ok(val) = serde_json::to_value(row) {
            by_id.insert(id, val);
        }
    }
    let mut ordered = Vec::with_capacity(ranked.len());
    for (product_id, similarity) in ranked {
        if let Some(mut val) = by_id.remove(product_id) {
            if let Some(obj) = val.as_object_mut() {
                obj.insert("similarity".to_string(), serde_json::json!(similarity));
            }
            ordered.push(val);
        }
    }
    Ok(ordered)
}

#[derive(Debug, Clone)]
pub struct ProductEmbedSource {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    pub sku: Option<String>,
}

impl ProductEmbedSource {
    pub fn canonical_text(&self) -> String {
        let mut parts = vec![self.name.as_str()];
        if let Some(desc) = self.description.as_deref().filter(|s| !s.is_empty()) {
            parts.push(desc);
        }
        if let Some(sku) = self.sku.as_deref().filter(|s| !s.is_empty()) {
            parts.push(sku);
        }
        parts.join(" — ")
    }
}

pub fn list_products_for_embedding(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<ProductEmbedSource>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, name, description, sku
         FROM products
         WHERE tenant_id = ?1",
    )?;
    let rows = stmt
        .query_map(params![tenant_id], |r| {
            Ok(ProductEmbedSource {
                id: r.get(0)?,
                name: r.get(1)?,
                description: r.get(2)?,
                sku: r.get(3)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Atomically writes regenerated PVEC BLOB embeddings for the tenant's catalog.
pub fn save_product_embeddings_tx(
    conn: &mut Connection,
    tenant_id: &str,
    model_id: &str,
    encoded_rows: &[(String, Vec<u8>)],
) -> Result<usize, DbError> {
    let now = now_iso_utc();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let mut updated = 0usize;
    {
        let mut stmt = tx.prepare_cached(
            "UPDATE products
             SET embedding = NULL,
                 embedding_blob = ?1,
                 embedding_model = ?2,
                 embedded_at = ?3
             WHERE id = ?4 AND tenant_id = ?5",
        )?;
        for (product_id, blob) in encoded_rows {
            updated += stmt.execute(params![blob, model_id, now, product_id, tenant_id])?;
        }
    }
    tx.commit()?;
    Ok(updated)
}

#[derive(Debug, Clone)]
pub struct CategoryCandidate {
    pub id: String,
    pub name: String,
}

pub fn list_tenant_category_candidates(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<CategoryCandidate>, DbError> {
    let mut stmt = conn.prepare_cached("SELECT id, name FROM categories WHERE tenant_id = ?1")?;
    let rows = stmt
        .query_map(params![tenant_id], |r| {
            Ok(CategoryCandidate {
                id: r.get(0)?,
                name: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ai::encode_embedding_vector;

    fn setup_products_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE products (
                 id TEXT PRIMARY KEY,
                 tenant_id TEXT NOT NULL,
                 name TEXT NOT NULL,
                 sku TEXT,
                 barcode TEXT,
                 description TEXT,
                 catalog_type TEXT NOT NULL DEFAULT 'standard',
                 embedding TEXT,
                 embedding_blob BLOB,
                 embedding_model TEXT,
                 embedded_at TEXT
             );
             CREATE VIRTUAL TABLE product_search_fts USING fts5(
                 product_id UNINDEXED,
                 tenant_id UNINDEXED,
                 name,
                 sku,
                 barcode,
                 description,
                 active_ingredient,
                 generic_name,
                 manufacturer,
                 sanitary_registration
             );
             CREATE TABLE unit_x_product (
                 id TEXT PRIMARY KEY,
                 product_id TEXT NOT NULL,
                 barcode TEXT
             );
             CREATE TABLE pharmacy_product_profiles (
                 product_id TEXT PRIMARY KEY,
                 tenant_id TEXT NOT NULL,
                 sanitary_registration_normalized TEXT
             );
             INSERT INTO products (id, tenant_id, name, sku, barcode) VALUES
                 ('p-1', 't1', 'Cafe Molido', 'CAF-1', '1001'),
                 ('p-2', 't1', 'Leche 100% Pura', 'LEC-1', '1002'),
                 ('p-3', 't1', 'Leche 1000ml', 'LEC-2', '1003');",
        )
        .unwrap();
        conn
    }

    #[test]
    fn find_semantic_product_candidates_escapes_like_wildcards() {
        let conn = setup_products_db();
        let pct = find_semantic_product_candidates(&conn, "t1", "%", 50).unwrap();
        assert_eq!(
            pct,
            vec!["p-2".to_string()],
            "wildcard '%' must match only literal '%', not all tenant products"
        );
        let under = find_semantic_product_candidates(&conn, "t1", "___", 50).unwrap();
        assert!(
            under.is_empty(),
            "wildcard '___' must not match arbitrary products: {under:?}"
        );
    }

    #[test]
    fn save_product_embeddings_tx_counts_only_updated_rows() {
        let mut conn = setup_products_db();
        let blob = encode_embedding_vector(&[0.5, 0.5]).unwrap();
        let updated = save_product_embeddings_tx(
            &mut conn,
            "t1",
            "text-embedding-3-small",
            &[
                ("p-1".to_string(), blob.clone()),
                ("deleted-product".to_string(), blob),
            ],
        )
        .unwrap();
        assert_eq!(updated, 1);
    }
}
