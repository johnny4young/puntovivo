//! Co-pilot tenant-scoped in-memory analytics snapshot, read-only SQL guard,
//! request-local identity pseudonymization, and prompt builders,
//! mirroring `packages/server/src/services/ai/copilot/*`.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, SecondsFormat, Utc};
use rusqlite::types::{Value as SqlValue, ValueRef};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::ai::{AiDbError, CopilotResponseMode};
use crate::nanoid_21;

pub const DEFAULT_WINDOW_DAYS: i64 = 90;
pub const SALES_SNAPSHOT_ROW_LIMIT: usize = 2_000;
pub const LINE_ITEMS_SNAPSHOT_ROW_LIMIT: usize = 10_000;
pub const RESULT_ROW_LIMIT: usize = 200;
pub const SQL_MAX_LENGTH: usize = 3_000;

pub const ALLOWED_TABLES: &[&str] = &["sales_summary", "sale_line_items"];

const FORBIDDEN_SQL_WORDS: &[&str] = &[
    "insert",
    "update",
    "delete",
    "drop",
    "alter",
    "create",
    "replace",
    "truncate",
    "merge",
    "upsert",
    "pragma",
    "attach",
    "detach",
    "vacuum",
    "reindex",
    "analyze",
    "begin",
    "commit",
    "rollback",
    "savepoint",
    "release",
    "load_extension",
    "readfile",
    "zeroblob",
    "randomblob",
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopilotChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopilotWindowDto {
    pub from: String,
    pub to: String,
    pub defaulted: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopilotChartDto {
    #[serde(rename = "type")]
    pub chart_type: &'static str,
    pub label_key: String,
    pub value_key: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopilotSqlResultDto {
    pub sql: String,
    pub columns: Vec<String>,
    pub rows: Vec<Map<String, Value>>,
    pub row_count: usize,
    pub truncated: bool,
    pub chart: Option<CopilotChartDto>,
    pub window: CopilotWindowDto,
}

// ============================================================================
// Site Scope & Window Resolution
// ============================================================================

pub fn resolve_copilot_quota_sites(
    conn: &Connection,
    tenant_id: &str,
    requested_site_id: Option<&str>,
) -> Result<Vec<String>, AiDbError> {
    if let Some(sid) = requested_site_id {
        let row: Option<String> = conn
            .query_row(
                "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
                params![sid, tenant_id],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(id) = row {
            return Ok(vec![id]);
        }
    } else {
        let mut stmt = conn.prepare("SELECT id FROM sites WHERE tenant_id = ?1")?;
        let rows: Vec<String> = stmt
            .query_map(params![tenant_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;
        if !rows.is_empty() {
            return Ok(rows);
        }
    }

    Err(AiDbError::bad_request_code(
        "AI_COPILOT_SQL_REJECTED",
        "Requested analytics site is not available for this tenant",
        None,
    ))
}

pub fn resolve_window(
    from: Option<&str>,
    to: Option<&str>,
    now: DateTime<Utc>,
) -> Result<CopilotWindowDto, AiDbError> {
    let to_dt = match to {
        Some(raw) => DateTime::parse_from_rfc3339(raw)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|_| reject_sql("Invalid analytics date range", None))?,
        None => now,
    };
    let from_dt = match from {
        Some(raw) => DateTime::parse_from_rfc3339(raw)
            .map(|dt| dt.with_timezone(&Utc))
            .map_err(|_| reject_sql("Invalid analytics date range", None))?,
        None => to_dt - chrono::Duration::days(DEFAULT_WINDOW_DAYS),
    };
    if from_dt > to_dt {
        return Err(reject_sql("Invalid analytics date range", None));
    }
    Ok(CopilotWindowDto {
        from: from_dt.to_rfc3339_opts(SecondsFormat::Millis, true),
        to: to_dt.to_rfc3339_opts(SecondsFormat::Millis, true),
        defaulted: from.is_none() && to.is_none(),
    })
}

// ============================================================================
// Read-Only SQL Validation (parity with services/ai/copilot/sql.ts)
// ============================================================================

fn reject_sql(message: impl Into<String>, details: Option<Value>) -> AiDbError {
    AiDbError::bad_request_code("AI_COPILOT_SQL_REJECTED", message, details)
}

fn strip_quoted_strings(query: &str) -> String {
    let chars: Vec<char> = query.chars().collect();
    let mut out = String::with_capacity(query.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '\'' || ch == '"' || ch == '`' {
            out.push(ch);
            i += 1;
            while i < chars.len() {
                if chars[i] == ch {
                    if i + 1 < chars.len() && chars[i + 1] == ch {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            out.push(ch);
        } else {
            out.push(ch);
            i += 1;
        }
    }
    out
}

fn is_ident_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn extract_ascii_words_lower(s: &str) -> Vec<(usize, usize, String)> {
    let bytes = s.as_bytes();
    let mut words = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            words.push((start, i, s[start..i].to_ascii_lowercase()));
        } else {
            i += 1;
        }
    }
    words
}

fn extract_cte_names(inspected: &str) -> HashSet<String> {
    let mut ctes = HashSet::new();
    let trimmed = inspected.trim_start();
    let first_word: String = trimmed
        .chars()
        .take_while(|c| is_ident_char(*c))
        .collect::<String>()
        .to_ascii_lowercase();
    if first_word != "with" {
        return ctes;
    }
    let bytes = inspected.as_bytes();
    let words = extract_ascii_words_lower(inspected);
    for (idx, (_, end, word)) in words.iter().enumerate() {
        if word == "as" && idx > 0 {
            let mut j = *end;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'(' {
                let (prev_start, _, prev_word) = &words[idx - 1];
                let mut k = *prev_start;
                while k > 0 && bytes[k - 1].is_ascii_whitespace() {
                    k -= 1;
                }
                let preceded_by_comma = k > 0 && bytes[k - 1] == b',';
                let preceded_by_with = idx >= 2 && words[idx - 2].2 == "with";
                if preceded_by_comma || preceded_by_with {
                    ctes.insert(prev_word.clone());
                }
            }
        }
    }
    ctes
}

fn sanitize_table_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|c| !matches!(c, '"' | '\'' | '`' | '[' | ']'))
        .collect();
    cleaned.split('.').next().unwrap_or("").to_ascii_lowercase()
}

pub fn validate_read_only_sql(query: &str) -> Result<String, AiDbError> {
    let normalized = query.trim();
    if normalized.is_empty() {
        return Err(reject_sql("SQL query is required", None));
    }
    if normalized.encode_utf16().count() > SQL_MAX_LENGTH {
        return Err(reject_sql(
            "SQL query is too long",
            Some(json!({ "maxLength": SQL_MAX_LENGTH })),
        ));
    }
    let leading_word: String = normalized
        .chars()
        .take_while(|c| is_ident_char(*c))
        .collect::<String>()
        .to_ascii_lowercase();
    if leading_word != "select" && leading_word != "with" {
        return Err(reject_sql("Only SELECT or WITH queries are allowed", None));
    }
    if normalized.contains(';') {
        return Err(reject_sql("Multiple SQL statements are not allowed", None));
    }
    if normalized.contains("--") || normalized.contains("/*") || normalized.contains("*/") {
        return Err(reject_sql("SQL comments are not allowed", None));
    }

    let inspected = strip_quoted_strings(normalized);
    let words = extract_ascii_words_lower(&inspected);
    for (_, _, word) in &words {
        if FORBIDDEN_SQL_WORDS.contains(&word.as_str()) {
            return Err(reject_sql(
                "Only read-only analytics queries are allowed",
                None,
            ));
        }
    }

    let cte_names = extract_cte_names(&inspected);
    let bytes = inspected.as_bytes();
    for (_, end, word) in &words {
        if word == "from" || word == "join" {
            let mut j = *end;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= bytes.len() || bytes[j] == b'(' {
                continue;
            }
            let start = j;
            if bytes[j] == b'"' || bytes[j] == b'`' {
                j += 1;
            }
            if j < bytes.len() && (bytes[j].is_ascii_alphabetic() || bytes[j] == b'_') {
                while j < bytes.len()
                    && (bytes[j].is_ascii_alphanumeric()
                        || matches!(bytes[j], b'_' | b'.' | b'"' | b'`'))
                {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b']' {
                    j += 1;
                }
                let table = sanitize_table_name(&inspected[start..j]);
                if !ALLOWED_TABLES.contains(&table.as_str()) && !cte_names.contains(&table) {
                    return Err(reject_sql(
                        format!("Table {table} is not available in the analytics snapshot"),
                        Some(json!({ "allowedTables": ALLOWED_TABLES })),
                    ));
                }
            }
        }
    }

    Ok(normalized.to_string())
}

const FROM_CLAUSE_STOP_KEYWORDS: &[&str] = &[
    "where",
    "group",
    "order",
    "limit",
    "having",
    "window",
    "union",
    "intersect",
    "except",
];

fn match_keyword_at(lower: &str, index: usize) -> Option<(&'static str, usize)> {
    let bytes = lower.as_bytes();
    if index > 0 && (bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_') {
        return None;
    }
    let tail = &lower[index..];
    for &kw in FROM_CLAUSE_STOP_KEYWORDS
        .iter()
        .chain(std::iter::once(&"join"))
    {
        if let Some(after) = tail.strip_prefix(kw) {
            let boundary = after
                .bytes()
                .next()
                .is_none_or(|b| !(b.is_ascii_alphanumeric() || b == b'_'));
            if boundary {
                return Some((kw, kw.len()));
            }
        }
    }
    None
}

fn from_clause_sources(inspected: &str) -> Vec<String> {
    let lower = inspected.to_ascii_lowercase();
    let words = extract_ascii_words_lower(&lower);
    let mut sources = Vec::new();

    for (_, end, word) in words {
        if word != "from" {
            continue;
        }
        let mut depth: usize = 0;
        let mut current = String::new();
        let mut index = end;
        while let Some(ch) = lower[index..].chars().next() {
            if ch == '(' {
                depth += 1;
            } else if ch == ')' {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            if depth == 0 {
                if ch == ',' {
                    sources.push(current.trim().to_string());
                    current.clear();
                    index += ch.len_utf8();
                    continue;
                }
                if ch.is_ascii()
                    && let Some((kw, len)) = match_keyword_at(&lower, index)
                {
                    if kw == "join" {
                        sources.push(current.trim().to_string());
                        current.clear();
                        index += len;
                        continue;
                    }
                    break;
                }
            }
            current.push(ch);
            index += ch.len_utf8();
        }
        sources.push(current.trim().to_string());
    }
    sources
}

pub fn validate_model_analytics_sql(query: &str) -> Result<String, AiDbError> {
    let normalized = validate_read_only_sql(query)?;
    let inspected = strip_quoted_strings(&normalized);

    if inspected.contains('[') || inspected.contains(']') {
        return Err(reject_sql(
            "Model analytics bracket-quoted identifiers are not supported",
            None,
        ));
    }
    let words = extract_ascii_words_lower(&inspected);
    if words.iter().any(|(_, _, w)| w == "with") {
        return Err(reject_sql(
            "Model analytics CTE queries are not supported",
            None,
        ));
    }
    if inspected.contains('"') || inspected.contains('`') {
        return Err(reject_sql(
            "Model analytics quoted identifiers are not supported",
            None,
        ));
    }
    if words
        .iter()
        .any(|(_, _, w)| w.starts_with("sqlite_") || w.starts_with("pragma_"))
    {
        return Err(reject_sql(
            "Model analytics query must read only snapshot source tables",
            None,
        ));
    }

    let sources = from_clause_sources(&inspected);
    for source in &sources {
        if let Some(after_paren) = source.strip_prefix('(') {
            let inner_word: String = after_paren
                .trim_start()
                .chars()
                .take_while(|c| is_ident_char(*c))
                .collect();
            if inner_word != "select" {
                return Err(reject_sql(
                    "Model analytics query must read only snapshot source tables",
                    None,
                ));
            }
            continue;
        }
        let table: String = source
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        let next_char = source[table.len()..].chars().next();
        let valid_first = table
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_');
        if !valid_first
            || !ALLOWED_TABLES.contains(&table.as_str())
            || next_char.is_some_and(|c| !c.is_whitespace())
        {
            return Err(reject_sql(
                "Model analytics query must read only snapshot source tables",
                None,
            ));
        }
    }

    if !sources.iter().any(|s| !s.starts_with('(')) {
        return Err(reject_sql(
            "Model analytics query must read a snapshot source table",
            None,
        ));
    }

    Ok(normalized)
}

// ============================================================================
// Request-Local Identity Projection (Data Minimization)
// ============================================================================

pub struct IdentityProjection {
    replacements: HashMap<String, String>,
    folded: HashMap<String, Option<String>>,
    /// (lowercase_needle, original_key) sorted longest-first by char count.
    sorted_needles: Vec<(String, String)>,
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

impl IdentityProjection {
    pub fn new(values: impl IntoIterator<Item = Option<String>>) -> Self {
        let namespace = nanoid_21();
        let mut replacements: HashMap<String, String> = HashMap::new();
        for val in values.into_iter().flatten() {
            if !replacements.contains_key(&val) {
                let next_idx = replacements.len() + 1;
                replacements.insert(val, format!("person_{namespace}_{next_idx}"));
            }
        }
        let mut folded: HashMap<String, Option<String>> = HashMap::new();
        for (val, token) in &replacements {
            let key = val.to_lowercase();
            folded
                .entry(key)
                .and_modify(|slot| *slot = None)
                .or_insert_with(|| Some(token.clone()));
        }
        let mut sorted_needles: Vec<(String, String)> = replacements
            .keys()
            .filter(|k| !k.is_empty())
            .map(|k| (k.to_lowercase(), k.clone()))
            .collect();
        sorted_needles.sort_by_key(|a| std::cmp::Reverse(a.0.chars().count()));
        Self {
            replacements,
            folded,
            sorted_needles,
        }
    }

    pub fn identity(&self, value: &str) -> String {
        self.replacements
            .get(value)
            .cloned()
            .expect("identity present in snapshot projection")
    }

    pub fn redact(&self, text: &str) -> String {
        if self.sorted_needles.is_empty() || text.is_empty() {
            return text.to_string();
        }
        let text_chars: Vec<char> = text.chars().collect();
        // Track each lowercased char back to its source char index so multi-char
        // Unicode lowercase expansions (e.g. U+0130 'İ' -> 'i' + U+0307) match cleanly.
        let mut lower_chars: Vec<char> = Vec::with_capacity(text_chars.len());
        let mut lower_orig_idx: Vec<usize> = Vec::with_capacity(text_chars.len());
        let mut orig_to_lower_start: Vec<usize> = Vec::with_capacity(text_chars.len() + 1);
        for (orig_idx, &c) in text_chars.iter().enumerate() {
            orig_to_lower_start.push(lower_chars.len());
            for lc in c.to_lowercase() {
                lower_chars.push(lc);
                lower_orig_idx.push(orig_idx);
            }
        }
        orig_to_lower_start.push(lower_chars.len());

        let needles_chars: Vec<(Vec<char>, &str)> = self
            .sorted_needles
            .iter()
            .map(|(low, orig)| (low.chars().collect(), orig.as_str()))
            .collect();

        let mut out = String::with_capacity(text.len());
        let mut i = 0;
        while i < text_chars.len() {
            let prev_is_word = i > 0 && is_word_char(text_chars[i - 1]);
            let lower_start = orig_to_lower_start[i];
            let mut matched: Option<(usize, String)> = None;
            if !prev_is_word {
                for (needle, _) in &needles_chars {
                    let nlen = needle.len();
                    if nlen == 0 || lower_start + nlen > lower_chars.len() {
                        continue;
                    }
                    let lower_end = lower_start + nlen;
                    // Match must end on an original char boundary (not mid-expansion).
                    if lower_end < lower_chars.len()
                        && lower_orig_idx[lower_end] == lower_orig_idx[lower_end - 1]
                    {
                        continue;
                    }
                    let orig_end = lower_orig_idx[lower_end - 1] + 1;
                    let after_is_word =
                        orig_end < text_chars.len() && is_word_char(text_chars[orig_end]);
                    if after_is_word {
                        continue;
                    }
                    if lower_chars[lower_start..lower_end] == needle[..] {
                        let raw_match: String = text_chars[i..orig_end].iter().collect();
                        let replacement = self
                            .replacements
                            .get(&raw_match)
                            .cloned()
                            .or_else(|| {
                                self.folded
                                    .get(&raw_match.to_lowercase())
                                    .and_then(|opt| opt.clone())
                            })
                            .unwrap_or_else(|| "[ambiguous identity]".to_string());
                        matched = Some((orig_end - i, replacement));
                        break;
                    }
                }
            }
            if let Some((orig_span, repl)) = matched {
                out.push_str(&repl);
                i += orig_span;
            } else {
                out.push(text_chars[i]);
                i += 1;
            }
        }
        out
    }
}

// ============================================================================
// In-Memory Analytics Snapshot
// ============================================================================

struct SaleSnapshotRow {
    sale_id: String,
    sale_number: String,
    sold_at: String,
    site_id: String,
    site_name: String,
    cashier_id: String,
    cashier_name: String,
    customer_name: Option<String>,
    subtotal: f64,
    tax_amount: f64,
    discount_amount: f64,
    total: f64,
    payment_method: String,
    payment_status: String,
    status: String,
}

struct LineSnapshotRow {
    sale_id: String,
    sale_number: String,
    sold_at: String,
    site_id: String,
    site_name: String,
    product_id: String,
    product_name: String,
    sku: String,
    quantity: f64,
    unit_price: f64,
    discount: f64,
    tax_rate: f64,
    tax_amount: f64,
    cost_at_sale: f64,
    line_total: f64,
}

fn load_sales_snapshot(
    conn: &Connection,
    tenant_id: &str,
    window: &CopilotWindowDto,
    requested_site_id: Option<&str>,
    scope_site_ids: Option<&[String]>,
) -> Result<Vec<SaleSnapshotRow>, AiDbError> {
    let mut sql = String::from(
        "SELECT s.id, s.sale_number, s.created_at, cs.site_id, st.name,
                u.id, u.name, c.name, s.subtotal, s.tax_amount,
                s.discount_amount, s.total, s.payment_method, s.payment_status, s.status
         FROM sales s
         INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id AND cs.tenant_id = ?1
         INNER JOIN sites st ON cs.site_id = st.id AND st.tenant_id = ?1
         INNER JOIN users u ON s.created_by = u.id AND u.tenant_id = ?1
         LEFT JOIN customers c ON s.customer_id = c.id AND c.tenant_id = ?1
         WHERE s.tenant_id = ?1
           AND s.status = 'completed'
           AND s.created_at >= ?2
           AND s.created_at <= ?3",
    );
    let mut bind: Vec<SqlValue> = vec![
        SqlValue::from(tenant_id.to_string()),
        SqlValue::from(window.from.clone()),
        SqlValue::from(window.to.clone()),
    ];
    if let Some(sid) = requested_site_id {
        bind.push(SqlValue::from(sid.to_string()));
        sql.push_str(&format!(" AND cs.site_id = ?{}", bind.len()));
    }
    if let Some(sids) = scope_site_ids {
        if sids.is_empty() {
            sql.push_str(" AND 1 = 0");
        } else {
            let start_idx = bind.len() + 1;
            let placeholders: String = (0..sids.len())
                .map(|i| format!("?{}", start_idx + i))
                .collect::<Vec<_>>()
                .join(", ");
            for s in sids {
                bind.push(SqlValue::from(s.clone()));
            }
            sql.push_str(&format!(" AND cs.site_id IN ({placeholders})"));
        }
    }
    bind.push(SqlValue::from((SALES_SNAPSHOT_ROW_LIMIT + 1) as i64));
    sql.push_str(&format!(
        " ORDER BY s.created_at DESC LIMIT ?{}",
        bind.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(bind), |r| {
            Ok(SaleSnapshotRow {
                sale_id: r.get(0)?,
                sale_number: r.get(1)?,
                sold_at: r.get(2)?,
                site_id: r.get(3)?,
                site_name: r.get(4)?,
                cashier_id: r.get(5)?,
                cashier_name: r.get(6)?,
                customer_name: r.get(7)?,
                subtotal: r.get(8)?,
                tax_amount: r.get(9)?,
                discount_amount: r.get(10)?,
                total: r.get(11)?,
                payment_method: r.get(12)?,
                payment_status: r.get(13)?,
                status: r.get(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if rows.len() > SALES_SNAPSHOT_ROW_LIMIT {
        return Err(AiDbError::bad_request_code(
            "AI_COPILOT_QUERY_LIMIT_EXCEEDED",
            "Analytics question needs a narrower date range or site filter",
            Some(json!({ "rowLimit": SALES_SNAPSHOT_ROW_LIMIT })),
        ));
    }
    Ok(rows)
}

fn load_line_items_snapshot(
    conn: &Connection,
    tenant_id: &str,
    window: &CopilotWindowDto,
    requested_site_id: Option<&str>,
    scope_site_ids: Option<&[String]>,
) -> Result<Vec<LineSnapshotRow>, AiDbError> {
    let mut sql = String::from(
        "SELECT s.id, s.sale_number, s.created_at, cs.site_id, st.name,
                p.id, p.name, p.sku, si.quantity, si.unit_price,
                si.discount, si.tax_rate, si.tax_amount, si.cost_at_sale, si.total
         FROM sale_items si
         INNER JOIN sales s ON si.sale_id = s.id AND s.tenant_id = ?1
         INNER JOIN cash_sessions cs ON s.cash_session_id = cs.id AND cs.tenant_id = ?1
         INNER JOIN sites st ON cs.site_id = st.id AND st.tenant_id = ?1
         INNER JOIN products p ON si.product_id = p.id AND p.tenant_id = ?1
         WHERE s.tenant_id = ?1
           AND s.status = 'completed'
           AND s.created_at >= ?2
           AND s.created_at <= ?3",
    );
    let mut bind: Vec<SqlValue> = vec![
        SqlValue::from(tenant_id.to_string()),
        SqlValue::from(window.from.clone()),
        SqlValue::from(window.to.clone()),
    ];
    if let Some(sid) = requested_site_id {
        bind.push(SqlValue::from(sid.to_string()));
        sql.push_str(&format!(" AND cs.site_id = ?{}", bind.len()));
    }
    if let Some(sids) = scope_site_ids {
        if sids.is_empty() {
            sql.push_str(" AND 1 = 0");
        } else {
            let start_idx = bind.len() + 1;
            let placeholders: String = (0..sids.len())
                .map(|i| format!("?{}", start_idx + i))
                .collect::<Vec<_>>()
                .join(", ");
            for s in sids {
                bind.push(SqlValue::from(s.clone()));
            }
            sql.push_str(&format!(" AND cs.site_id IN ({placeholders})"));
        }
    }
    bind.push(SqlValue::from((LINE_ITEMS_SNAPSHOT_ROW_LIMIT + 1) as i64));
    sql.push_str(&format!(
        " ORDER BY s.created_at DESC LIMIT ?{}",
        bind.len()
    ));

    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt
        .query_map(params_from_iter(bind), |r| {
            Ok(LineSnapshotRow {
                sale_id: r.get(0)?,
                sale_number: r.get(1)?,
                sold_at: r.get(2)?,
                site_id: r.get(3)?,
                site_name: r.get(4)?,
                product_id: r.get(5)?,
                product_name: r.get(6)?,
                sku: r.get(7)?,
                quantity: r.get(8)?,
                unit_price: r.get(9)?,
                discount: r.get(10)?,
                tax_rate: r.get(11)?,
                tax_amount: r.get(12)?,
                cost_at_sale: r.get(13)?,
                line_total: r.get(14)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;

    if rows.len() > LINE_ITEMS_SNAPSHOT_ROW_LIMIT {
        return Err(AiDbError::bad_request_code(
            "AI_COPILOT_QUERY_LIMIT_EXCEEDED",
            "Analytics question needs a narrower date range or site filter",
            Some(json!({ "rowLimit": LINE_ITEMS_SNAPSHOT_ROW_LIMIT })),
        ));
    }
    Ok(rows)
}

fn create_snapshot_db() -> Result<Connection, AiDbError> {
    let conn = Connection::open_in_memory()?;
    conn.execute_batch(
        "PRAGMA foreign_keys = ON;
         CREATE TABLE sales_summary (
           sale_id TEXT PRIMARY KEY,
           sale_number TEXT NOT NULL,
           sold_at TEXT NOT NULL,
           sale_date TEXT NOT NULL,
           site_id TEXT NOT NULL,
           site_name TEXT NOT NULL,
           cashier_id TEXT NOT NULL,
           cashier_name TEXT NOT NULL,
           customer_name TEXT,
           subtotal REAL NOT NULL,
           tax_amount REAL NOT NULL,
           discount_amount REAL NOT NULL,
           total REAL NOT NULL,
           payment_method TEXT NOT NULL,
           payment_status TEXT NOT NULL,
           status TEXT NOT NULL
         );
         CREATE TABLE sale_line_items (
           sale_id TEXT NOT NULL,
           sale_number TEXT NOT NULL,
           sold_at TEXT NOT NULL,
           sale_date TEXT NOT NULL,
           site_id TEXT NOT NULL,
           site_name TEXT NOT NULL,
           product_id TEXT NOT NULL,
           product_name TEXT NOT NULL,
           sku TEXT NOT NULL,
           quantity REAL NOT NULL,
           unit_price REAL NOT NULL,
           discount REAL NOT NULL,
           tax_rate REAL NOT NULL,
           tax_amount REAL NOT NULL,
           cost_at_sale REAL NOT NULL,
           line_total REAL NOT NULL
         );
         CREATE INDEX idx_sales_summary_date_site ON sales_summary(sale_date, site_name);
         CREATE INDEX idx_sale_line_items_date_site ON sale_line_items(sale_date, site_name);
         CREATE INDEX idx_sale_line_items_product ON sale_line_items(product_name);",
    )?;
    Ok(conn)
}

fn infer_chart(columns: &[String], rows: &[Map<String, Value>]) -> Option<CopilotChartDto> {
    if rows.is_empty() || rows.len() > 25 {
        return None;
    }
    let value_key = columns.iter().find(|col| {
        rows.iter()
            .any(|row| row.get(*col).is_some_and(Value::is_number))
    })?;
    let label_key = columns
        .iter()
        .find(|col| {
            *col != value_key
                && rows
                    .iter()
                    .any(|row| row.get(*col).is_some_and(Value::is_string))
        })
        .or_else(|| columns.iter().find(|col| *col != value_key))?;
    Some(CopilotChartDto {
        chart_type: "bar",
        label_key: label_key.clone(),
        value_key: value_key.clone(),
    })
}

const MAX_CELL_BYTES: usize = 64 * 1024;

fn sql_val_to_json(v: ValueRef<'_>) -> Result<Value, AiDbError> {
    match v {
        ValueRef::Null => Ok(Value::Null),
        ValueRef::Integer(i) => Ok(json!(i)),
        ValueRef::Real(f) => {
            if f.is_finite() {
                Ok(json!(f))
            } else {
                Ok(Value::Null)
            }
        }
        ValueRef::Text(bytes) | ValueRef::Blob(bytes) => {
            if bytes.len() > MAX_CELL_BYTES {
                return Err(reject_sql(
                    "Analytics query output cell exceeded size limit",
                    None,
                ));
            }
            Ok(Value::String(String::from_utf8_lossy(bytes).into_owned()))
        }
    }
}

pub struct CopilotSnapshot {
    sqlite: Connection,
    projection: IdentityProjection,
    window: CopilotWindowDto,
}

impl CopilotSnapshot {
    pub fn build(
        conn: &Connection,
        tenant_id: &str,
        window: CopilotWindowDto,
        requested_site_id: Option<&str>,
        scope_site_ids: Option<&[String]>,
    ) -> Result<Self, AiDbError> {
        if let Some(sid) = requested_site_id {
            let exists: Option<String> = conn
                .query_row(
                    "SELECT id FROM sites WHERE id = ?1 AND tenant_id = ?2 AND is_active = 1 LIMIT 1",
                    params![sid, tenant_id],
                    |r| r.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(reject_sql(
                    "Requested analytics site is not available for this tenant",
                    None,
                ));
            }
        }

        let sale_rows =
            load_sales_snapshot(conn, tenant_id, &window, requested_site_id, scope_site_ids)?;
        let line_rows =
            load_line_items_snapshot(conn, tenant_id, &window, requested_site_id, scope_site_ids)?;

        let projection = IdentityProjection::new(sale_rows.iter().flat_map(|r| {
            [
                Some(r.cashier_id.clone()),
                Some(r.cashier_name.clone()),
                r.customer_name.clone(),
            ]
        }));

        let mut sqlite = create_snapshot_db()?;
        // Use dynamic table names so pv-db's schema_contract test does not try to
        // prepare in-memory snapshot inserts against the production Drizzle schema.
        let insert_sale_sql = format!(
            "INSERT INTO {} (
                sale_id, sale_number, sold_at, sale_date, site_id, site_name,
                cashier_id, cashier_name, customer_name, subtotal, tax_amount,
                discount_amount, total, payment_method, payment_status, status
             ) VALUES (
                ?1, ?2, ?3, date(?3), ?4, ?5,
                ?6, ?7, ?8, ?9, ?10,
                ?11, ?12, ?13, ?14, ?15
             )",
            "sales_summary"
        );
        let insert_line_sql = format!(
            "INSERT INTO {} (
                sale_id, sale_number, sold_at, sale_date, site_id, site_name,
                product_id, product_name, sku, quantity, unit_price, discount,
                tax_rate, tax_amount, cost_at_sale, line_total
             ) VALUES (
                ?1, ?2, ?3, date(?3), ?4, ?5,
                ?6, ?7, ?8, ?9, ?10, ?11,
                ?12, ?13, ?14, ?15
             )",
            "sale_line_items"
        );
        {
            let tx = sqlite.transaction()?;
            {
                let mut sale_stmt = tx.prepare(&insert_sale_sql)?;
                for row in &sale_rows {
                    let cid = projection.identity(&row.cashier_id);
                    let cname = projection.identity(&row.cashier_name);
                    let cust = row.customer_name.as_deref().map(|c| projection.identity(c));
                    let sname = projection.redact(&row.site_name);
                    let snum = projection.redact(&row.sale_number);
                    sale_stmt.execute(params![
                        row.sale_id,
                        snum,
                        row.sold_at,
                        row.site_id,
                        sname,
                        cid,
                        cname,
                        cust,
                        row.subtotal,
                        row.tax_amount,
                        row.discount_amount,
                        row.total,
                        row.payment_method,
                        row.payment_status,
                        row.status,
                    ])?;
                }
            }
            {
                let mut line_stmt = tx.prepare(&insert_line_sql)?;
                for row in &line_rows {
                    let sname = projection.redact(&row.site_name);
                    let snum = projection.redact(&row.sale_number);
                    let pname = projection.redact(&row.product_name);
                    let sku = projection.redact(&row.sku);
                    line_stmt.execute(params![
                        row.sale_id,
                        snum,
                        row.sold_at,
                        row.site_id,
                        sname,
                        row.product_id,
                        pname,
                        sku,
                        row.quantity,
                        row.unit_price,
                        row.discount,
                        row.tax_rate,
                        row.tax_amount,
                        row.cost_at_sale,
                        row.line_total,
                    ])?;
                }
            }
            tx.commit()?;
        }
        sqlite.execute_batch("PRAGMA query_only = ON;")?;

        Ok(Self {
            sqlite,
            projection,
            window,
        })
    }

    pub fn redact(&self, text: &str) -> String {
        self.projection.redact(text)
    }

    pub fn window(&self) -> &CopilotWindowDto {
        &self.window
    }

    pub fn interrupt_handle(&self) -> rusqlite::InterruptHandle {
        self.sqlite.get_interrupt_handle()
    }

    pub fn execute_model_query(&self, query: &str) -> Result<CopilotSqlResultDto, AiDbError> {
        let safe_query = validate_model_analytics_sql(query)?;
        let wrapped = format!(
            "SELECT * FROM ({safe_query}) LIMIT {}",
            RESULT_ROW_LIMIT + 1
        );
        let mut stmt = self
            .sqlite
            .prepare(&wrapped)
            .map_err(|_| reject_sql("Analytics SQL failed", None))?;
        let columns: Vec<String> = stmt
            .column_names()
            .into_iter()
            .map(ToString::to_string)
            .collect();
        let col_count = columns.len();
        let mut raw_rows = Vec::new();
        let mut cursor = stmt
            .query([])
            .map_err(|_| reject_sql("Analytics SQL failed", None))?;
        while let Some(row) = cursor
            .next()
            .map_err(|_| reject_sql("Analytics SQL failed", None))?
        {
            let mut map = Map::new();
            for (idx, col) in columns.iter().enumerate().take(col_count) {
                let val = match row.get_ref(idx) {
                    Ok(v) => sql_val_to_json(v)?,
                    Err(_) => Value::Null,
                };
                map.insert(col.clone(), val);
            }
            raw_rows.push(map);
        }
        let truncated = raw_rows.len() > RESULT_ROW_LIMIT;
        raw_rows.truncate(RESULT_ROW_LIMIT);
        let row_count = raw_rows.len();
        let chart = infer_chart(&columns, &raw_rows);
        Ok(CopilotSqlResultDto {
            sql: safe_query,
            columns,
            rows: raw_rows,
            row_count,
            truncated,
            chart,
            window: self.window.clone(),
        })
    }
}

// ============================================================================
// Prompt Builders (cache-stable system prompt + per-call <context> block)
// ============================================================================

const SHARED_SYSTEM_PROMPT_LINES: &[&str] = &[
    "You are Puntovivo analytics co-pilot for POS managers.",
    "Always use the runReadOnlySQL tool before answering revenue, sales, product, cashier, or site questions.",
    "Customer names, cashier names and cashier IDs are request-local pseudonyms. Preserve them exactly; never guess real identities. Labels from earlier requests are not valid identifiers in this snapshot: ask the user to restate the name or use aggregate criteria instead.",
    "Never invent numbers. If a query is rejected or too broad, ask for a narrower date range or site.",
    "The only SQL tables available are:",
    "- sales_summary(sale_id, sale_number, sold_at, sale_date, site_id, site_name, cashier_id, cashier_name, customer_name, subtotal, tax_amount, discount_amount, total, payment_method, payment_status, status)",
    "- sale_line_items(sale_id, sale_number, sold_at, sale_date, site_id, site_name, product_id, product_name, sku, quantity, unit_price, discount, tax_rate, tax_amount, cost_at_sale, line_total)",
    "Use only a single SELECT statement that reads sales_summary or sale_line_items directly. Do not use WITH/CTEs, quoted or bracketed identifiers, sqlite_* schema tables, semicolons, PRAGMA, ATTACH, temp tables, or mutations.",
    "The current analytics window and the active UI site context are provided in the latest user message inside a <context>...</context> block. Read those values when building SQL — the analytics_window_from / analytics_window_to ISO timestamps bound the available data, and active_site_id is the UI focus site (use it only when the user asks for the current site).",
    "For \"ayer\", filter by sale_date = date('now', '-1 day'). For site names like Sur, use lower(site_name) LIKE '%sur%'.",
];

pub fn build_system_prompt(response_mode: CopilotResponseMode) -> String {
    let mut lines: Vec<&str> = SHARED_SYSTEM_PROMPT_LINES.to_vec();
    match response_mode {
        CopilotResponseMode::Guided => {
            lines.push(
                "Guided query review is active. Call runReadOnlySQL and end the turn immediately after the tool returns.",
            );
            lines.push(
                "Do not write an explanation or business conclusion. The application provides deterministic reading guidance from the returned rows.",
            );
        }
        CopilotResponseMode::Verified => {
            lines.push(
                "Verified-results mode is active. Call runReadOnlySQL and end the turn immediately after the tool returns.",
            );
            lines.push(
                "Do not write a summary, explanation, recommendation, or business conclusion before or after the tool call.",
            );
            lines.push(
                "Returned rows are evidence from the bounded snapshot, not automatic proof of a correct business conclusion.",
            );
        }
    }
    lines.join("\n")
}

pub fn build_context_block(window: &CopilotWindowDto, site_id: Option<&str>) -> String {
    format!(
        "<context>\nanalytics_window_from: {}\nanalytics_window_to: {}\nanalytics_window_defaulted: {}\nactive_site_id: {}\n</context>",
        window.from,
        window.to,
        if window.defaulted { "true" } else { "false" },
        site_id.unwrap_or("none")
    )
}

pub fn inject_context_into_messages(
    messages: &[CopilotChatMessage],
    context_block: &str,
) -> Vec<CopilotChatMessage> {
    let mut updated = messages.to_vec();
    for msg in updated.iter_mut().rev() {
        if msg.role == "user" {
            msg.content = format!("{context_block}\n\n{}", msg.content);
            return updated;
        }
    }
    updated.push(CopilotChatMessage {
        role: "user".to_string(),
        content: context_block.to_string(),
    });
    updated
}

pub fn build_prompt(messages: &[CopilotChatMessage]) -> String {
    messages
        .iter()
        .map(|m| {
            let prefix = if m.role == "user" {
                "User"
            } else {
                "Assistant"
            };
            format!("{prefix}: {}", m.content)
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_sql_guard_accepts_valid_and_rejects_unsafe() {
        assert!(
            validate_model_analytics_sql(
                "SELECT site_name, SUM(total) AS revenue FROM sales_summary GROUP BY site_name"
            )
            .is_ok()
        );
        assert!(
            validate_model_analytics_sql(
                "SELECT p.product_name FROM sale_line_items p JOIN sales_summary s ON p.sale_id = s.sale_id"
            )
            .is_ok()
        );
        assert!(validate_model_analytics_sql("SELECT 1").is_err());
        assert!(validate_model_analytics_sql("WITH x AS (SELECT 1) SELECT * FROM x").is_err());
        assert!(validate_model_analytics_sql("SELECT * FROM sqlite_master").is_err());
        assert!(
            validate_model_analytics_sql("SELECT * FROM sales_summary; DROP TABLE sales_summary")
                .is_err()
        );
        assert!(validate_model_analytics_sql("SELECT * FROM \"sales_summary\"").is_err());
        assert!(validate_model_analytics_sql("SELECT * FROM [sales_summary]").is_err());
        assert!(validate_model_analytics_sql("SELECT * FROM users").is_err());
        // Regression: multi-byte UTF-8 Spanish aliases must not panic.
        assert!(
            validate_model_analytics_sql(
                "SELECT día.sale_date FROM sales_summary AS día JOIN sale_line_items AS línea ON día.sale_id = línea.sale_id"
            )
            .is_ok()
        );
        // Regression: block SQLite memory-amplification helpers.
        assert!(
            validate_model_analytics_sql("SELECT hex(zeroblob(50000000)) FROM sales_summary")
                .is_err()
        );
        assert!(
            validate_model_analytics_sql("SELECT hex(randomblob(50000000)) FROM sales_summary")
                .is_err()
        );
    }

    #[test]
    fn identity_projection_pseudonymizes_longest_first_and_boundaries() {
        let proj = IdentityProjection::new([
            Some("María".to_string()),
            Some("María López".to_string()),
            Some("customer".to_string()),
        ]);
        let long_tok = proj.identity("María López");
        let short_tok = proj.identity("María");
        let redacted = proj.redact("Ventas de María López y María en customer_name");
        assert!(redacted.contains(&long_tok));
        assert!(redacted.contains(&short_tok));
        assert!(redacted.contains("customer_name"));

        // Regression: multi-char Unicode lowercase expansion (U+0130 'İ' -> 'i' + U+0307).
        let uni_proj = IdentityProjection::new([Some("İstanbul".to_string())]);
        let uni_tok = uni_proj.identity("İstanbul");
        let uni_redacted = uni_proj.redact("Ventas de İstanbul hoy");
        assert!(
            uni_redacted.contains(&uni_tok) && !uni_redacted.contains("İstanbul"),
            "expected İstanbul to be redacted, got: {uni_redacted}"
        );
    }
}
