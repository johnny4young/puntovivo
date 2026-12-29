//! Declarative receipt templates persistence, template-expression validation,
//! and per-tenant variable availability matching `services/receipt-templates/*`
//! and `services/template-expression/*`.

use rusqlite::{
    Connection, OptionalExtension, Transaction, TransactionBehavior, params,
    types::Value as SqlValue,
};
use serde::Serialize;
use serde_json::{Value, json};
use thiserror::Error;

use crate::{DbError, nanoid_21, now_iso_utc};

pub const RECEIPT_TEMPLATE_KINDS: &[&str] = &["sale", "quotation", "fiscal_dee"];
pub const RECEIPT_PAPER_WIDTHS: &[&str] = &["58mm", "80mm", "letter", "a4"];
const ALLOWED_NAMESPACES: &[&str] = &["company", "sale", "item", "fiscal", "tender"];
const MAX_EXPRESSION_LENGTH: usize = 200;
const MAX_FUNCTION_ARGS: usize = 8;
const MAX_RECURSION_DEPTH: usize = 4;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptTemplateRecord {
    pub id: String,
    pub tenant_id: String,
    pub kind: String,
    pub name: String,
    pub paper_width: String,
    pub layout: Value,
    pub is_default: bool,
    pub is_active: bool,
    pub created_by: String,
    pub updated_by: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Error)]
pub enum ReceiptTemplateError {
    #[error("{message}")]
    NotFound {
        error_code: &'static str,
        message: String,
        details: Value,
    },
    #[error("{message}")]
    BadRequest {
        error_code: Option<&'static str>,
        message: String,
        details: Option<Value>,
    },
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for ReceiptTemplateError {
    fn from(value: rusqlite::Error) -> Self {
        Self::Db(DbError::from(value))
    }
}

// ============================================================================
// Template expression validator (mirrors `services/template-expression/*`)
// ============================================================================

#[derive(Debug, Clone)]
enum ExprToken {
    Ident(String),
    Number(String),
    Str(String),
    LParen,
    RParen,
    Comma,
    Dot,
}

fn has_disallowed_url_scheme(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
}

fn function_arity(name: &str) -> Option<(usize, usize)> {
    match name {
        "currency" | "date" | "round" => Some((1, 2)),
        "upper" | "lower" | "abs" => Some((1, 1)),
        "limit" | "default" => Some((2, 2)),
        "concat" | "max" | "min" | "sum" => Some((1, MAX_FUNCTION_ARGS)),
        _ => None,
    }
}

fn tokenize_expr(source: &str) -> Result<Vec<ExprToken>, String> {
    let chars: Vec<char> = source.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        match ch {
            '(' => {
                tokens.push(ExprToken::LParen);
                i += 1;
            }
            ')' => {
                tokens.push(ExprToken::RParen);
                i += 1;
            }
            ',' => {
                tokens.push(ExprToken::Comma);
                i += 1;
            }
            '.' => {
                tokens.push(ExprToken::Dot);
                i += 1;
            }
            '"' | '\'' => {
                let quote = ch;
                let start = i;
                i += 1;
                let mut s = String::new();
                while i < chars.len() && chars[i] != quote {
                    if chars[i] == '\\' && i + 1 < chars.len() {
                        match chars[i + 1] {
                            'n' => s.push('\n'),
                            't' => s.push('\t'),
                            'r' => s.push('\r'),
                            '\\' => s.push('\\'),
                            other => s.push(other),
                        }
                        i += 2;
                    } else {
                        s.push(chars[i]);
                        i += 1;
                    }
                }
                if i >= chars.len() {
                    return Err(format!(
                        "Unterminated string literal starting at position {start}"
                    ));
                }
                i += 1;
                tokens.push(ExprToken::Str(s));
            }
            c if c.is_ascii_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len() && (chars[i].is_ascii_alphanumeric() || chars[i] == '_') {
                    i += 1;
                }
                tokens.push(ExprToken::Ident(chars[start..i].iter().collect()));
            }
            c if c.is_ascii_digit()
                || (c == '-' && i + 1 < chars.len() && chars[i + 1].is_ascii_digit()) =>
            {
                let start = i;
                if c == '-' {
                    i += 1;
                }
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
                if i < chars.len()
                    && chars[i] == '.'
                    && i + 1 < chars.len()
                    && chars[i + 1].is_ascii_digit()
                {
                    i += 1;
                    while i < chars.len() && chars[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                tokens.push(ExprToken::Number(chars[start..i].iter().collect()));
            }
            other => {
                return Err(format!("Unexpected character \"{other}\" at position {i}"));
            }
        }
    }
    Ok(tokens)
}

fn validate_expr_node(
    tokens: &[ExprToken],
    cursor: &mut usize,
    depth: usize,
    reject_scheme: bool,
) -> Result<(), String> {
    if depth > MAX_RECURSION_DEPTH {
        return Err(format!(
            "Expression nested deeper than {MAX_RECURSION_DEPTH} levels"
        ));
    }
    let Some(tok) = tokens.get(*cursor) else {
        return Err("Expression expected".to_string());
    };
    match tok {
        ExprToken::Number(raw) => {
            *cursor += 1;
            let parsed = raw.parse::<f64>().ok().filter(|v| v.is_finite());
            if parsed.is_none() {
                return Err(format!("Invalid number literal \"{raw}\""));
            }
            Ok(())
        }
        ExprToken::Str(val) => {
            *cursor += 1;
            if reject_scheme && has_disallowed_url_scheme(val) {
                return Err(format!(
                    "String literal \"{val}\" uses a disallowed URL scheme. javascript:, data:, vbscript: and file: are not permitted."
                ));
            }
            Ok(())
        }
        ExprToken::Ident(head) => {
            *cursor += 1;
            if matches!(tokens.get(*cursor), Some(ExprToken::LParen)) {
                *cursor += 1;
                let Some((min_args, max_args)) = function_arity(head) else {
                    return Err(format!("Unknown function \"{head}\""));
                };
                let mut arg_count = 0usize;
                if matches!(tokens.get(*cursor), Some(ExprToken::RParen)) {
                    *cursor += 1;
                } else {
                    loop {
                        arg_count += 1;
                        if arg_count > MAX_FUNCTION_ARGS {
                            return Err(format!(
                                "Function \"{head}\" cannot exceed {MAX_FUNCTION_ARGS} arguments"
                            ));
                        }
                        validate_expr_node(tokens, cursor, depth + 1, reject_scheme)?;
                        match tokens.get(*cursor) {
                            Some(ExprToken::Comma) => {
                                *cursor += 1;
                            }
                            Some(ExprToken::RParen) => {
                                *cursor += 1;
                                break;
                            }
                            _ => {
                                return Err(format!("Expected ',' or ')' in call to \"{head}\""));
                            }
                        }
                    }
                }
                if arg_count < min_args || arg_count > max_args {
                    return Err(format!(
                        "Function \"{head}\" takes {min_args}-{max_args} argument(s), got {arg_count}"
                    ));
                }
                Ok(())
            } else {
                // Dotted path: namespace.field(.sub...)
                if !matches!(tokens.get(*cursor), Some(ExprToken::Dot)) {
                    return Err(format!(
                        "Identifier \"{head}\" must be a dotted path or function call"
                    ));
                }
                let mut segments = vec![head.as_str()];
                while matches!(tokens.get(*cursor), Some(ExprToken::Dot)) {
                    *cursor += 1;
                    match tokens.get(*cursor) {
                        Some(ExprToken::Ident(seg)) => {
                            segments.push(seg.as_str());
                            *cursor += 1;
                        }
                        _ => return Err("Expected identifier after '.'".to_string()),
                    }
                }
                let ns = segments[0];
                if !ALLOWED_NAMESPACES.contains(&ns) {
                    return Err(format!(
                        "Variable {{{{{}}}}} references unknown namespace \"{ns}\"",
                        segments.join(".")
                    ));
                }
                Ok(())
            }
        }
        _ => Err("Unexpected token in expression".to_string()),
    }
}

pub fn validate_template_string(template: &str, reject_scheme: bool) -> Result<(), String> {
    let mut rest = template;
    while let Some(open_idx) = rest.find("{{") {
        let after_open = &rest[open_idx + 2..];
        let Some(close_idx) = after_open.find("}}") else {
            return Err("Unclosed '{{' substitution".to_string());
        };
        let inner = &after_open[..close_idx];
        if inner.chars().count() > MAX_EXPRESSION_LENGTH {
            return Err(format!(
                "Expression exceeds maximum length of {MAX_EXPRESSION_LENGTH} characters"
            ));
        }
        let expr_raw = inner.trim();
        if expr_raw.is_empty() {
            return Err("Empty '{{}}' substitution".to_string());
        }
        let tokens = tokenize_expr(expr_raw)?;
        let mut cursor = 0usize;
        validate_expr_node(&tokens, &mut cursor, 0, reject_scheme)?;
        if cursor != tokens.len() {
            return Err("Unexpected trailing tokens in expression".to_string());
        }
        rest = &after_open[close_idx + 2..];
    }
    Ok(())
}

fn strip_substitutions(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(open_idx) = rest.find("{{") {
        out.push_str(&rest[..open_idx]);
        let after_open = &rest[open_idx + 2..];
        if let Some(close_idx) = after_open.find("}}") {
            rest = &after_open[close_idx + 2..];
        } else {
            out.push_str(&rest[open_idx..]);
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn validate_optional_align(obj: &serde_json::Map<String, Value>) -> Result<(), String> {
    if let Some(v) = obj.get("align")
        && !matches!(v.as_str(), Some("left" | "center" | "right"))
    {
        return Err("align must be left, center, or right".to_string());
    }
    Ok(())
}

/// Validates a declarative `ReceiptLayout` JSON object matching `receiptLayoutSchema`.
pub fn validate_receipt_layout(layout: &Value) -> Result<String, String> {
    let Some(obj) = layout.as_object() else {
        return Err("layout must be an object".to_string());
    };
    let Some(pw) = obj.get("paperWidth").and_then(Value::as_str) else {
        return Err("layout.paperWidth is required".to_string());
    };
    if !RECEIPT_PAPER_WIDTHS.contains(&pw) {
        return Err(format!("Unsupported paperWidth: {pw}"));
    }
    let Some(blocks) = obj.get("blocks").and_then(Value::as_array) else {
        return Err("layout.blocks must be an array".to_string());
    };
    if blocks.is_empty() || blocks.len() > 50 {
        return Err("A layout must contain between 1 and 50 blocks".to_string());
    }

    for block in blocks {
        let Some(b) = block.as_object() else {
            return Err("Each block must be an object".to_string());
        };
        let Some(btype) = b.get("type").and_then(Value::as_str) else {
            return Err("Block type is required".to_string());
        };
        match btype {
            "logo" => {
                validate_optional_align(b)?;
                if let Some(v) = b.get("maxHeightMm") {
                    let Some(n) = v.as_f64() else {
                        return Err("logo.maxHeightMm must be a number".to_string());
                    };
                    if !n.is_finite() || !(5.0..=50.0).contains(&n) {
                        return Err("logo.maxHeightMm must be between 5 and 50".to_string());
                    }
                }
            }
            "text" => {
                validate_optional_align(b)?;
                let Some(val) = b.get("value").and_then(Value::as_str) else {
                    return Err("text.value must be a string".to_string());
                };
                if val.chars().count() > 500 {
                    return Err("Text block cannot exceed 500 characters".to_string());
                }
                validate_template_string(val, false)?;
                if let Some(st) = b.get("style")
                    && !matches!(
                        st.as_str(),
                        Some("title" | "subtitle" | "normal" | "muted" | "monospace")
                    )
                {
                    return Err("Invalid text.style".to_string());
                }
                if let Some(bold) = b.get("bold")
                    && !bold.is_boolean()
                {
                    return Err("text.bold must be a boolean".to_string());
                }
            }
            "itemsTable" => {
                let Some(cols) = b.get("columns").and_then(Value::as_array) else {
                    return Err("itemsTable.columns must be an array".to_string());
                };
                if cols.is_empty() || cols.len() > 6 {
                    return Err("itemsTable must show between 1 and 6 columns".to_string());
                }
                for col in cols {
                    if !matches!(
                        col.as_str(),
                        Some("name" | "qty" | "unitPrice" | "taxPercent" | "discount" | "total")
                    ) {
                        return Err("Invalid itemsTable column".to_string());
                    }
                }
                if let Some(sh) = b.get("showHeader")
                    && !sh.is_boolean()
                {
                    return Err("itemsTable.showHeader must be a boolean".to_string());
                }
            }
            "totalsBlock" => {
                let Some(show) = b.get("show").and_then(Value::as_array) else {
                    return Err("totalsBlock.show must be an array".to_string());
                };
                if show.is_empty() || show.len() > 6 {
                    return Err("totalsBlock must show between 1 and 6 lines".to_string());
                }
                for line in show {
                    if !matches!(
                        line.as_str(),
                        Some(
                            "subtotal"
                                | "discount"
                                | "taxTotal"
                                | "tip"
                                | "serviceCharge"
                                | "grandTotal"
                        )
                    ) {
                        return Err("Invalid totalsBlock line".to_string());
                    }
                }
            }
            "tendersTable" => {
                if let Some(sc) = b.get("showChange")
                    && !sc.is_boolean()
                {
                    return Err("tendersTable.showChange must be a boolean".to_string());
                }
            }
            "qr" => {
                let Some(src) = b.get("source").and_then(Value::as_str) else {
                    return Err("qr.source must be a string".to_string());
                };
                let len = src.chars().count();
                if len == 0 || len > 200 {
                    return Err("qr.source must be between 1 and 200 characters".to_string());
                }
                validate_template_string(src, true)?;
                let literal = strip_substitutions(src);
                if !literal.trim().is_empty() && has_disallowed_url_scheme(&literal) {
                    return Err(
                        "qr.source uses a disallowed URL scheme. javascript:, data:, vbscript: and file: are not permitted."
                            .to_string(),
                    );
                }
                if let Some(sz) = b.get("sizeMm") {
                    let Some(n) = sz.as_f64() else {
                        return Err("qr.sizeMm must be a number".to_string());
                    };
                    if !n.is_finite() || !(10.0..=60.0).contains(&n) {
                        return Err("qr.sizeMm must be between 10 and 60".to_string());
                    }
                }
            }
            "separator" => {
                if let Some(ch) = b.get("char") {
                    let Some(s) = ch.as_str() else {
                        return Err("separator.char must be a string".to_string());
                    };
                    let len = s.chars().count();
                    if len == 0 || len > 4 {
                        return Err("separator.char must be between 1 and 4 characters".to_string());
                    }
                }
            }
            "barcode128" => {
                let Some(src) = b.get("source").and_then(Value::as_str) else {
                    return Err("barcode128.source must be a string".to_string());
                };
                let len = src.chars().count();
                if len == 0 || len > 200 {
                    return Err(
                        "barcode128.source must be between 1 and 200 characters".to_string()
                    );
                }
                validate_template_string(src, false)?;
                if let Some(hm) = b.get("heightMm") {
                    let Some(n) = hm.as_f64() else {
                        return Err("barcode128.heightMm must be a number".to_string());
                    };
                    if !n.is_finite() || !(8.0..=40.0).contains(&n) {
                        return Err("barcode128.heightMm must be between 8 and 40".to_string());
                    }
                }
            }
            "appFooter" | "wordmark" => {
                validate_optional_align(b)?;
                if let Some(sh) = b.get("show")
                    && !sh.is_boolean()
                {
                    return Err(format!("{btype}.show must be a boolean"));
                }
            }
            "metaTable" => {
                let Some(rows) = b.get("rows").and_then(Value::as_array) else {
                    return Err("metaTable.rows must be an array".to_string());
                };
                if rows.is_empty() || rows.len() > 12 {
                    return Err("metaTable must contain between 1 and 12 rows".to_string());
                }
                for row in rows {
                    let Some(ro) = row.as_object() else {
                        return Err("metaTable row must be an object".to_string());
                    };
                    let Some(k) = ro.get("key").and_then(Value::as_str) else {
                        return Err("metaTable row key must be a string".to_string());
                    };
                    let klen = k.chars().count();
                    if klen == 0 || klen > 50 {
                        return Err(
                            "metaTable row key must be between 1 and 50 characters".to_string()
                        );
                    }
                    validate_template_string(k, false)?;
                    let Some(v) = ro.get("value").and_then(Value::as_str) else {
                        return Err("metaTable row value must be a string".to_string());
                    };
                    if v.chars().count() > 200 {
                        return Err("metaTable row value cannot exceed 200 characters".to_string());
                    }
                    validate_template_string(v, false)?;
                }
            }
            other => return Err(format!("Unsupported block type: {other}")),
        }
    }
    Ok(pw.to_string())
}

// ============================================================================
// Persistence
// ============================================================================

fn map_template_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ReceiptTemplateRecord> {
    let raw_layout: String = r.get(5)?;
    let layout = serde_json::from_str::<Value>(&raw_layout).unwrap_or_else(|_| json!({}));
    Ok(ReceiptTemplateRecord {
        id: r.get(0)?,
        tenant_id: r.get(1)?,
        kind: r.get(2)?,
        name: r.get(3)?,
        paper_width: r.get(4)?,
        layout,
        is_default: r.get::<_, i64>(6)? != 0,
        is_active: r.get::<_, i64>(7)? != 0,
        created_by: r.get(8)?,
        updated_by: r.get(9)?,
        created_at: r.get(10)?,
        updated_at: r.get(11)?,
    })
}

pub fn list_receipt_templates(
    conn: &Connection,
    tenant_id: &str,
    kind: Option<&str>,
    include_inactive: bool,
    limit: i64,
) -> Result<Vec<ReceiptTemplateRecord>, DbError> {
    let clamped = limit.clamp(1, 200);
    let mut conds = vec!["tenant_id = ?".to_string()];
    let mut vals: Vec<SqlValue> = vec![SqlValue::Text(tenant_id.to_string())];
    if let Some(k) = kind {
        conds.push("kind = ?".to_string());
        vals.push(SqlValue::Text(k.to_string()));
    }
    if !include_inactive {
        conds.push("is_active = 1".to_string());
    }
    vals.push(SqlValue::Integer(clamped));
    let sql = format!(
        "SELECT id, tenant_id, kind, name, paper_width, layout,
                COALESCE(is_default, 0), COALESCE(is_active, 1),
                created_by, updated_by, created_at, updated_at
         FROM receipt_templates
         WHERE {}
         ORDER BY is_default DESC, name ASC, updated_at DESC
         LIMIT ?",
        conds.join(" AND ")
    );
    let rows = conn
        .prepare_cached(&sql)?
        .query_map(rusqlite::params_from_iter(vals), map_template_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn get_receipt_template_by_id(
    conn: &Connection,
    tenant_id: &str,
    id: &str,
) -> Result<Option<ReceiptTemplateRecord>, DbError> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, tenant_id, kind, name, paper_width, layout,
                COALESCE(is_default, 0), COALESCE(is_active, 1),
                created_by, updated_by, created_at, updated_at
         FROM receipt_templates
         WHERE tenant_id = ?1 AND id = ?2
         LIMIT 1",
    )?;
    Ok(stmt
        .query_row(params![tenant_id, id], map_template_row)
        .optional()?)
}

#[allow(clippy::too_many_arguments)]
fn create_in_tx(
    tx: &Transaction<'_>,
    tenant_id: &str,
    kind: &str,
    name: &str,
    paper_width: &str,
    layout: &Value,
    is_default: bool,
    is_active: bool,
    created_by: &str,
) -> Result<ReceiptTemplateRecord, ReceiptTemplateError> {
    let existing_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM receipt_templates WHERE tenant_id = ?1 AND kind = ?2",
        params![tenant_id, kind],
        |r| r.get(0),
    )?;
    let should_be_default = is_default || existing_count == 0;
    let now = now_iso_utc();
    if should_be_default {
        tx.execute(
            "UPDATE receipt_templates
             SET is_default = 0, updated_at = ?1
             WHERE tenant_id = ?2 AND kind = ?3 AND is_default = 1",
            params![now, tenant_id, kind],
        )?;
    }

    let id = nanoid_21();
    let layout_json = layout.to_string();
    tx.execute(
        "INSERT INTO receipt_templates (
            id, tenant_id, kind, name, paper_width, layout,
            is_default, is_active, created_by, updated_by, created_at, updated_at
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, ?10, ?10)",
        params![
            id,
            tenant_id,
            kind,
            name,
            paper_width,
            layout_json,
            i64::from(should_be_default),
            i64::from(is_active),
            created_by,
            now,
        ],
    )?;

    let created = tx.query_row(
        "SELECT id, tenant_id, kind, name, paper_width, layout,
                COALESCE(is_default, 0), COALESCE(is_active, 1),
                created_by, updated_by, created_at, updated_at
         FROM receipt_templates
         WHERE id = ?1
         LIMIT 1",
        params![id],
        map_template_row,
    )?;
    Ok(created)
}

#[allow(clippy::too_many_arguments)]
pub fn create_receipt_template_tx(
    conn: &mut Connection,
    tenant_id: &str,
    kind: &str,
    name: &str,
    paper_width: &str,
    layout: &Value,
    is_default: bool,
    is_active: bool,
    created_by: &str,
) -> Result<ReceiptTemplateRecord, ReceiptTemplateError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let created = create_in_tx(
        &tx,
        tenant_id,
        kind,
        name,
        paper_width,
        layout,
        is_default,
        is_active,
        created_by,
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn update_receipt_template_tx(
    conn: &mut Connection,
    tenant_id: &str,
    template_id: &str,
    name: Option<&str>,
    layout: Option<(&Value, &str)>,
    is_active: Option<bool>,
    actor_id: &str,
) -> Result<ReceiptTemplateRecord, ReceiptTemplateError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = tx
        .query_row(
            "SELECT id, tenant_id, kind, name, paper_width, layout,
                    COALESCE(is_default, 0), COALESCE(is_active, 1),
                    created_by, updated_by, created_at, updated_at
             FROM receipt_templates
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![template_id, tenant_id],
            map_template_row,
        )
        .optional()?;
    let Some(existing) = existing else {
        return Err(ReceiptTemplateError::NotFound {
            error_code: "RECEIPT_TEMPLATE_NOT_FOUND",
            message: "Receipt template not found".to_string(),
            details: json!({ "templateId": template_id }),
        });
    };

    if is_active == Some(false) && existing.is_default {
        return Err(ReceiptTemplateError::BadRequest {
            error_code: Some("RECEIPT_TEMPLATE_LAST_FOR_KIND"),
            message: "Cannot deactivate the default template for this kind; promote another template to default first".to_string(),
            details: Some(json!({ "templateId": template_id, "kind": existing.kind })),
        });
    }

    let next_name = name.unwrap_or(&existing.name);
    let (next_layout, next_pw) = match layout {
        Some((l, pw)) => (l.to_string(), pw),
        None => (existing.layout.to_string(), existing.paper_width.as_str()),
    };
    let next_active = is_active.unwrap_or(existing.is_active);
    let now = now_iso_utc();

    tx.execute(
        "UPDATE receipt_templates
         SET name = ?1, layout = ?2, paper_width = ?3, is_active = ?4, updated_by = ?5, updated_at = ?6
         WHERE id = ?7 AND tenant_id = ?8",
        params![
            next_name,
            next_layout,
            next_pw,
            i64::from(next_active),
            actor_id,
            now,
            template_id,
            tenant_id,
        ],
    )?;

    let updated = tx.query_row(
        "SELECT id, tenant_id, kind, name, paper_width, layout,
                COALESCE(is_default, 0), COALESCE(is_active, 1),
                created_by, updated_by, created_at, updated_at
         FROM receipt_templates
         WHERE id = ?1
         LIMIT 1",
        params![template_id],
        map_template_row,
    )?;
    tx.commit()?;
    Ok(updated)
}

pub fn delete_receipt_template_tx(
    conn: &mut Connection,
    tenant_id: &str,
    template_id: &str,
) -> Result<String, ReceiptTemplateError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing = tx
        .query_row(
            "SELECT id, tenant_id, kind, name, paper_width, layout,
                    COALESCE(is_default, 0), COALESCE(is_active, 1),
                    created_by, updated_by, created_at, updated_at
             FROM receipt_templates
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![template_id, tenant_id],
            map_template_row,
        )
        .optional()?;
    let Some(existing) = existing else {
        return Err(ReceiptTemplateError::NotFound {
            error_code: "RECEIPT_TEMPLATE_NOT_FOUND",
            message: "Receipt template not found".to_string(),
            details: json!({ "templateId": template_id }),
        });
    };

    let active_count: i64 = tx.query_row(
        "SELECT COUNT(*) FROM receipt_templates
         WHERE tenant_id = ?1 AND kind = ?2 AND is_active = 1",
        params![tenant_id, existing.kind],
        |r| r.get(0),
    )?;
    if existing.is_active && active_count <= 1 {
        return Err(ReceiptTemplateError::BadRequest {
            error_code: Some("RECEIPT_TEMPLATE_LAST_FOR_KIND"),
            message: "Cannot delete the only active template for this kind; create or activate a replacement first".to_string(),
            details: Some(json!({ "templateId": template_id, "kind": existing.kind })),
        });
    }

    tx.execute(
        "DELETE FROM receipt_templates WHERE id = ?1 AND tenant_id = ?2",
        params![template_id, tenant_id],
    )?;

    if existing.is_default {
        let fallback: Option<String> = tx
            .query_row(
                "SELECT id FROM receipt_templates
                 WHERE tenant_id = ?1 AND kind = ?2 AND is_active = 1
                 ORDER BY updated_at DESC
                 LIMIT 1",
                params![tenant_id, existing.kind],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(fid) = fallback {
            let now = now_iso_utc();
            tx.execute(
                "UPDATE receipt_templates SET is_default = 1, updated_at = ?1 WHERE id = ?2",
                params![now, fid],
            )?;
        }
    }

    tx.commit()?;
    Ok(template_id.to_string())
}

pub fn set_default_receipt_template_tx(
    conn: &mut Connection,
    tenant_id: &str,
    template_id: &str,
) -> Result<ReceiptTemplateRecord, ReceiptTemplateError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let target = tx
        .query_row(
            "SELECT id, tenant_id, kind, name, paper_width, layout,
                    COALESCE(is_default, 0), COALESCE(is_active, 1),
                    created_by, updated_by, created_at, updated_at
             FROM receipt_templates
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![template_id, tenant_id],
            map_template_row,
        )
        .optional()?;
    let Some(target) = target else {
        return Err(ReceiptTemplateError::NotFound {
            error_code: "RECEIPT_TEMPLATE_NOT_FOUND",
            message: "Receipt template not found".to_string(),
            details: json!({ "templateId": template_id }),
        });
    };
    if !target.is_active {
        return Err(ReceiptTemplateError::BadRequest {
            error_code: Some("RECEIPT_TEMPLATE_LAST_FOR_KIND"),
            message: "Cannot promote an inactive template to default; activate it first"
                .to_string(),
            details: Some(json!({ "templateId": template_id })),
        });
    }
    if target.is_default {
        tx.commit()?;
        return Ok(target);
    }

    let now = now_iso_utc();
    tx.execute(
        "UPDATE receipt_templates
         SET is_default = 0, updated_at = ?1
         WHERE tenant_id = ?2 AND kind = ?3 AND is_default = 1",
        params![now, tenant_id, target.kind],
    )?;
    tx.execute(
        "UPDATE receipt_templates SET is_default = 1, updated_at = ?1 WHERE id = ?2",
        params![now, template_id],
    )?;

    let refreshed = tx.query_row(
        "SELECT id, tenant_id, kind, name, paper_width, layout,
                COALESCE(is_default, 0), COALESCE(is_active, 1),
                created_by, updated_by, created_at, updated_at
         FROM receipt_templates
         WHERE id = ?1
         LIMIT 1",
        params![template_id],
        map_template_row,
    )?;
    tx.commit()?;
    Ok(refreshed)
}

pub fn duplicate_receipt_template_tx(
    conn: &mut Connection,
    tenant_id: &str,
    template_id: &str,
    name: Option<&str>,
    actor_id: &str,
) -> Result<ReceiptTemplateRecord, ReceiptTemplateError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let source = tx
        .query_row(
            "SELECT id, tenant_id, kind, name, paper_width, layout,
                    COALESCE(is_default, 0), COALESCE(is_active, 1),
                    created_by, updated_by, created_at, updated_at
             FROM receipt_templates
             WHERE id = ?1 AND tenant_id = ?2
             LIMIT 1",
            params![template_id, tenant_id],
            map_template_row,
        )
        .optional()?;
    let Some(source) = source else {
        return Err(ReceiptTemplateError::NotFound {
            error_code: "RECEIPT_TEMPLATE_NOT_FOUND",
            message: "Receipt template not found".to_string(),
            details: json!({ "templateId": template_id }),
        });
    };

    let dup_name = name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .unwrap_or_else(|| format!("{} (copy)", source.name));

    let created = create_in_tx(
        &tx,
        tenant_id,
        &source.kind,
        &dup_name,
        &source.paper_width,
        &source.layout,
        false,
        source.is_active,
        actor_id,
    )?;
    tx.commit()?;
    Ok(created)
}

pub fn receipt_variable_availability(conn: &Connection, tenant_id: &str) -> Result<Value, DbError> {
    struct CompanyFields {
        tax_id: Option<String>,
        address: Option<String>,
        phone: Option<String>,
        email: Option<String>,
    }
    let company: Option<CompanyFields> = conn
        .prepare_cached(
            "SELECT tax_id, address, phone, email
             FROM companies
             WHERE tenant_id = ?1
             LIMIT 1",
        )?
        .query_row(params![tenant_id], |r| {
            Ok(CompanyFields {
                tax_id: r.get(0)?,
                address: r.get(1)?,
                phone: r.get(2)?,
                email: r.get(3)?,
            })
        })
        .optional()?;

    let raw_settings: Option<String> = conn
        .prepare_cached("SELECT settings FROM tenants WHERE id = ?1 LIMIT 1")?
        .query_row(params![tenant_id], |r| r.get(0))
        .optional()?
        .flatten();

    let fiscal_enabled = raw_settings
        .as_deref()
        .and_then(|s| serde_json::from_str::<Value>(s).ok())
        .and_then(|v| {
            v.get("fiscal_dian_enabled")
                .filter(|flag| !flag.is_null())
                .or_else(|| v.get("fiscalDianEnabled"))
                .cloned()
        })
        .is_some_and(|flag| match flag {
            Value::Bool(b) => b,
            Value::String(s) => s == "true",
            Value::Number(n) => n.as_i64() == Some(1),
            _ => false,
        });

    let populated = |opt: Option<&str>| opt.is_some_and(|s| !s.trim().is_empty());
    let (tax_id, address, phone, email) = match company {
        Some(c) => (
            populated(c.tax_id.as_deref()),
            populated(c.address.as_deref()),
            populated(c.phone.as_deref()),
            populated(c.email.as_deref()),
        ),
        None => (false, false, false, false),
    };

    Ok(json!({
        "company": {
            "name": true,
            "taxId": tax_id,
            "address": address,
            "phone": phone,
            "email": email,
            "city": false,
        },
        "sale": {
            "saleNumber": true,
            "cashier": true,
            "site": true,
            "customer": true,
            "customerTaxId": true,
            "createdAt": true,
            "subtotal": true,
            "discount": true,
            "taxTotal": true,
            "tip": true,
            "serviceCharge": true,
            "serviceChargeRate": true,
            "grandTotal": true,
            "changeDue": true,
            "notes": true,
        },
        "item": {
            "name": true,
            "sku": true,
            "qty": true,
            "unitPrice": true,
            "taxPercent": true,
            "discount": true,
            "total": true,
        },
        "fiscal": {
            "cufe": fiscal_enabled,
            "identifierLabel": fiscal_enabled,
            "qrUrl": fiscal_enabled,
            "resolution": fiscal_enabled,
            "documentNumber": fiscal_enabled,
        },
        "tender": {
            "method": true,
            "amount": true,
            "reference": true,
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_template_expressions_and_url_schemes() {
        assert!(
            validate_template_string("Total: {{ currency(sale.grandTotal, 0) }}", false).is_ok()
        );
        assert!(validate_template_string("{{ upper(limit(company.name, 20)) }}", false).is_ok());
        assert!(validate_template_string("{{ unknown.field }}", false).is_err());
        assert!(validate_template_string("{{ eval(sale.notes) }}", false).is_err());
        assert!(validate_template_string("{{ concat('javascript:', sale.notes) }}", true).is_err());
        assert!(validate_template_string("{{ fiscal.qrUrl }}", true).is_ok());

        let padded_expr = format!("{{{{{}sale.subtotal}}}}", " ".repeat(200));
        assert!(validate_template_string(&padded_expr, false).is_err());

        let null_align_layout = json!({
            "paperWidth": "80mm",
            "blocks": [{ "type": "text", "value": "Hi", "align": null }]
        });
        assert!(validate_receipt_layout(&null_align_layout).is_err());
    }
}
