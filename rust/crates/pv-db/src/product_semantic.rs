//! Semantic product search & embedding health repository mirroring
//! `packages/server/src/trpc/routers/products/semantic.ts` and
//! `packages/server/src/services/ai/embeddings.ts`.

use std::cmp::Ordering;
use std::collections::HashMap;

use rusqlite::{Connection, params};
use serde::Serialize;

use crate::DbError;
use crate::ai::{SEMANTIC_SIMILARITY_FLOOR, cosine_similarity, decode_stored_embedding};
use crate::products::{
    FtsTokens, ProductBaseRow, ProductSearchInput, escape_like_literal, find_exact_product_matches,
    find_fts_product_matches, hydrate_products,
};

/// Hard limit on the vectors one search loads, whatever the catalog size.
const CANDIDATE_LIMIT: i64 = 200;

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
    active_model_id: Option<&'static str>,
) -> Result<EmbeddingHealthDto, DbError> {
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

/// Products worth comparing with `query`, best literal match first: exact codes, then any word,
/// then a substring only when no word matched.
pub fn find_semantic_candidates(
    conn: &Connection,
    tenant_id: &str,
    query: &str,
) -> Result<Vec<String>, DbError> {
    let mut input = ProductSearchInput {
        q: query.to_string(),
        limit: CANDIDATE_LIMIT,
        ..ProductSearchInput::default()
    };
    let mut ids = find_exact_product_matches(conn, tenant_id, &input)?;
    input.limit = CANDIDATE_LIMIT - ids.len() as i64;
    if input.limit == 0 {
        return Ok(ids);
    }

    let mut matches = find_fts_product_matches(conn, tenant_id, &input, FtsTokens::Any)?;
    if matches.is_empty() {
        let pattern = escape_like_literal(query);
        matches = conn
            .prepare_cached(
                "SELECT id FROM products
                 WHERE tenant_id = ?1 AND catalog_type <> 'variant_parent'
                   AND (name LIKE ?2 ESCAPE '!' OR sku LIKE ?2 ESCAPE '!'
                        OR barcode LIKE ?2 ESCAPE '!')
                 ORDER BY name, id LIMIT ?3",
            )?
            .query_map(params![tenant_id, pattern, input.limit], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
    }
    matches.retain(|id| !ids.contains(id));
    ids.append(&mut matches);
    Ok(ids)
}

#[derive(Debug, Clone, Serialize)]
pub struct SemanticProductMatch {
    #[serde(flatten)]
    pub product: ProductBaseRow,
    pub similarity: f64,
}

/// `None` when no candidate has a vector of `model_id`: vectors of two models do not compare.
pub fn rank_semantic_candidates(
    conn: &Connection,
    tenant_id: &str,
    query_vector: &[f64],
    model_id: &str,
    candidate_ids: &[String],
    limit: usize,
) -> Result<Option<Vec<SemanticProductMatch>>, DbError> {
    let ids_json = serde_json::to_string(candidate_ids).unwrap_or_else(|_| "[]".to_string());
    let mut stmt = conn.prepare_cached(
        "SELECT id, embedding, embedding_blob FROM products
         WHERE tenant_id = ?1 AND embedding_model = ?2
           AND id IN (SELECT value FROM json_each(?3))",
    )?;
    let mut rows = stmt.query(params![tenant_id, model_id, ids_json])?;
    let mut comparable = false;
    let mut similarities: HashMap<String, f64> = HashMap::new();
    while let Some(row) = rows.next()? {
        let legacy: Option<String> = row.get(1)?;
        let blob: Option<Vec<u8>> = row.get(2)?;
        let Some(vector) = decode_stored_embedding(blob.as_deref(), legacy.as_deref()) else {
            continue;
        };
        comparable = true;
        let similarity = cosine_similarity(query_vector, &vector);
        if similarity >= SEMANTIC_SIMILARITY_FLOOR {
            similarities.insert(row.get(0)?, similarity);
        }
    }
    if !comparable {
        return Ok(None);
    }

    // The sort is stable, so equal similarities keep the literal order of the candidates.
    let mut ranked: Vec<String> = candidate_ids
        .iter()
        .filter(|id| similarities.contains_key(*id))
        .cloned()
        .collect();
    ranked.sort_by(|a, b| {
        similarities[b]
            .partial_cmp(&similarities[a])
            .unwrap_or(Ordering::Equal)
    });
    ranked.truncate(limit);

    let items = hydrate_products(conn, tenant_id, &ranked, &ProductSearchInput::default())?;
    let matches = items.into_iter().map(|item| SemanticProductMatch {
        similarity: similarities[&item.base.id],
        product: item.base,
    });
    Ok(Some(matches.collect()))
}

#[derive(Debug, Clone)]
pub struct EmbeddableProduct {
    pub id: String,
    /// Changing this text makes every stored vector inconsistent with new ones.
    pub text: String,
}

pub fn load_embeddable_products(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<EmbeddableProduct>, DbError> {
    let mut stmt =
        conn.prepare("SELECT id, name, description, sku FROM products WHERE tenant_id = ?1")?;
    let products = stmt
        .query_map(params![tenant_id], |r| {
            let parts: [Option<String>; 3] = [r.get(1)?, r.get(2)?, r.get(3)?];
            let filled: Vec<&str> = parts
                .iter()
                .flatten()
                .map(String::as_str)
                .filter(|part| !part.is_empty())
                .collect();
            Ok(EmbeddableProduct {
                id: r.get(0)?,
                text: filled.join(" — "),
            })
        })?
        .collect::<Result<_, _>>()?;
    Ok(products)
}

/// Returns how many products still existed. Run it in one transaction, so a failed write leaves
/// no catalog split between two models.
pub fn store_product_embeddings(
    conn: &Connection,
    tenant_id: &str,
    model_id: &str,
    embedded_at: &str,
    vectors: &[(String, Vec<u8>)],
) -> Result<usize, DbError> {
    let mut stmt = conn.prepare(
        "UPDATE products
         SET embedding = NULL, embedding_blob = ?3, embedding_model = ?4, embedded_at = ?5
         WHERE id = ?1 AND tenant_id = ?2",
    )?;
    let mut stored = 0;
    for (product_id, blob) in vectors {
        stored += stmt.execute(params![product_id, tenant_id, blob, model_id, embedded_at])?;
    }
    Ok(stored)
}

/// Every `(id, name)` a product of the tenant can be filed under.
pub fn load_category_options(
    conn: &Connection,
    tenant_id: &str,
) -> Result<Vec<(String, String)>, DbError> {
    let mut stmt = conn.prepare("SELECT id, name FROM categories WHERE tenant_id = ?1")?;
    let options = stmt
        .query_map(params![tenant_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<Result<_, _>>()?;
    Ok(options)
}
