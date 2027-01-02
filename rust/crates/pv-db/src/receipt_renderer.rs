//! Receipt HTML + ESC/POS renderer (`receiptTemplates.renderPreview` and future peripherals).
//!
//! Mirrors `packages/server/src/services/receipt-renderer/` and
//! `packages/server/src/services/template-expression/`:
//! - Safe recursive-descent template expression evaluator (whitelisted functions, no host globals).
//! - Defense-in-depth HTML escaping and scanner URL scheme blocklist.
//! - Thermal-grade 1-bit HTML document + Code 128 SVG + ESC/POS byte stream.

use chrono::{DateTime, Datelike, Local, NaiveDate, NaiveDateTime, NaiveTime, Timelike};
use qrcode::{Color, EcLevel, QrCode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::audit::js_number;
use crate::currency_format::currency_style;
use crate::locale::ResolvedLocale;
use crate::money::to_fixed;
use crate::peripherals::wrap_to_columns;

const PRINT_MONO_FACE: &str =
    "'IBM Plex Mono','JetBrains Mono','Menlo','Consolas',ui-monospace,monospace";
const PRINT_BRAND_FACE: &str =
    "'Inter Tight','Inter',-apple-system,BlinkMacSystemFont,'Segoe UI',sans-serif";
const PRINT_MIN_SIZE: &str = "10pt";
const PRINT_BODY_SIZE: &str = "11pt";
const PRINT_TOTAL_SIZE: &str = "14pt";
const PRINT_INK: &str = "#000";
const PRINT_PAPER: &str = "#fff";

const APP_NAME: &str = "Puntovivo";
const APP_URL: &str = "puntovivo.co";
const APP_SUPPORT: &str = "soporte@puntovivo.co";
const WORDMARK_TAGLINE: &str = "CONSOLA RETAIL";

const ESC: u8 = 0x1b;
const GS: u8 = 0x1d;
const LF: u8 = 0x0a;
const MAX_DECIMALS: usize = 20;
const MAX_RECURSION_DEPTH: usize = 4;

const QR_MODULE_COORDS: &[(u32, u32)] = &[
    (30, 4),
    (42, 4),
    (48, 10),
    (30, 16),
    (36, 22),
    (48, 22),
    (30, 34),
    (42, 34),
    (54, 34),
    (24, 46),
    (36, 46),
    (48, 46),
    (60, 46),
    (30, 58),
    (42, 58),
    (54, 58),
    (66, 58),
    (30, 70),
    (48, 70),
];

const CODE128_PATTERNS: &[&[u8]] = &[
    &[2, 1, 2, 2, 2, 2],
    &[2, 2, 2, 1, 2, 2],
    &[2, 2, 2, 2, 2, 1],
    &[1, 2, 1, 2, 2, 3],
    &[1, 2, 1, 3, 2, 2],
    &[1, 3, 1, 2, 2, 2],
    &[1, 2, 2, 2, 1, 3],
    &[1, 2, 2, 3, 1, 2],
    &[1, 3, 2, 2, 1, 2],
    &[2, 2, 1, 2, 1, 3],
    &[2, 2, 1, 3, 1, 2],
    &[2, 3, 1, 2, 1, 2],
    &[1, 1, 2, 2, 3, 2],
    &[1, 2, 2, 1, 3, 2],
    &[1, 2, 2, 2, 3, 1],
    &[1, 1, 3, 2, 2, 2],
    &[1, 2, 3, 1, 2, 2],
    &[1, 2, 3, 2, 2, 1],
    &[2, 2, 3, 2, 1, 1],
    &[2, 2, 1, 1, 3, 2],
    &[2, 2, 1, 2, 3, 1],
    &[2, 1, 3, 2, 1, 2],
    &[2, 2, 3, 1, 1, 2],
    &[3, 1, 2, 1, 3, 1],
    &[3, 1, 1, 2, 2, 2],
    &[3, 2, 1, 1, 2, 2],
    &[3, 2, 1, 2, 2, 1],
    &[3, 1, 2, 2, 1, 2],
    &[3, 2, 2, 1, 1, 2],
    &[3, 2, 2, 2, 1, 1],
    &[2, 1, 2, 1, 2, 3],
    &[2, 1, 2, 3, 2, 1],
    &[2, 3, 2, 1, 2, 1],
    &[1, 1, 1, 3, 2, 3],
    &[1, 3, 1, 1, 2, 3],
    &[1, 3, 1, 3, 2, 1],
    &[1, 1, 2, 3, 1, 3],
    &[1, 3, 2, 1, 1, 3],
    &[1, 3, 2, 3, 1, 1],
    &[2, 1, 1, 3, 1, 3],
    &[2, 3, 1, 1, 1, 3],
    &[2, 3, 1, 3, 1, 1],
    &[1, 1, 2, 1, 3, 3],
    &[1, 1, 2, 3, 3, 1],
    &[1, 3, 2, 1, 3, 1],
    &[1, 1, 3, 1, 2, 3],
    &[1, 1, 3, 3, 2, 1],
    &[1, 3, 3, 1, 2, 1],
    &[3, 1, 3, 1, 2, 1],
    &[2, 1, 1, 3, 3, 1],
    &[2, 3, 1, 1, 3, 1],
    &[2, 1, 3, 1, 1, 3],
    &[2, 1, 3, 3, 1, 1],
    &[2, 1, 3, 1, 3, 1],
    &[3, 1, 1, 1, 2, 3],
    &[3, 1, 1, 3, 2, 1],
    &[3, 3, 1, 1, 2, 1],
    &[3, 1, 2, 1, 1, 3],
    &[3, 1, 2, 3, 1, 1],
    &[3, 3, 2, 1, 1, 1],
    &[3, 1, 4, 1, 1, 1],
    &[2, 2, 1, 4, 1, 1],
    &[4, 3, 1, 1, 1, 1],
    &[1, 1, 1, 2, 2, 4],
    &[1, 1, 1, 4, 2, 2],
    &[1, 2, 1, 1, 2, 4],
    &[1, 2, 1, 4, 2, 1],
    &[1, 4, 1, 1, 2, 2],
    &[1, 4, 1, 2, 2, 1],
    &[1, 1, 2, 2, 1, 4],
    &[1, 1, 2, 4, 1, 2],
    &[1, 2, 2, 1, 1, 4],
    &[1, 2, 2, 4, 1, 1],
    &[1, 4, 2, 1, 1, 2],
    &[1, 4, 2, 2, 1, 1],
    &[2, 4, 1, 2, 1, 1],
    &[2, 2, 1, 1, 1, 4],
    &[4, 1, 3, 1, 1, 1],
    &[2, 4, 1, 1, 1, 2],
    &[1, 3, 4, 1, 1, 1],
    &[1, 1, 1, 2, 4, 2],
    &[1, 2, 1, 1, 4, 2],
    &[1, 2, 1, 2, 4, 1],
    &[1, 1, 4, 2, 1, 2],
    &[1, 2, 4, 1, 1, 2],
    &[1, 2, 4, 2, 1, 1],
    &[4, 1, 1, 2, 1, 2],
    &[4, 2, 1, 1, 1, 2],
    &[4, 2, 1, 2, 1, 1],
    &[2, 1, 2, 1, 4, 1],
    &[2, 1, 4, 1, 2, 1],
    &[4, 1, 2, 1, 2, 1],
    &[1, 1, 1, 1, 4, 3],
    &[1, 1, 1, 3, 4, 1],
    &[1, 3, 1, 1, 4, 1],
    &[1, 1, 4, 1, 1, 3],
    &[1, 1, 4, 3, 1, 1],
    &[4, 1, 1, 1, 1, 3],
    &[4, 1, 1, 3, 1, 1],
    &[1, 1, 3, 1, 4, 1],
    &[1, 1, 4, 1, 3, 1],
    &[3, 1, 1, 1, 4, 1],
    &[4, 1, 1, 1, 3, 1],
    &[2, 1, 1, 4, 1, 2],
    &[2, 1, 1, 2, 1, 4],
    &[2, 1, 1, 2, 3, 2],
    &[2, 3, 3, 1, 1, 1, 2],
];

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptItemColumnLabels {
    pub name: String,
    pub qty: String,
    pub unit_price: String,
    pub tax_percent: String,
    pub discount: String,
    pub total: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptTotalsLineLabels {
    pub subtotal: String,
    pub discount: String,
    pub tax_total: String,
    pub tax_iva: String,
    pub tax_inc: String,
    pub tip: String,
    pub service_charge: String,
    #[serde(default)]
    pub rounding: Option<String>,
    pub grand_total: String,
}

fn default_points_label() -> String {
    "pts".to_string()
}

fn default_loyalty_label() -> String {
    "Loyalty points".to_string()
}

fn default_store_credit_label() -> String {
    "Store credit".to_string()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptTenderMethodLabels {
    pub cash: String,
    pub card: String,
    pub transfer: String,
    pub credit: String,
    #[serde(default = "default_loyalty_label")]
    pub loyalty: String,
    #[serde(default = "default_store_credit_label")]
    pub store_credit: String,
    pub other: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptTendersTableLabels {
    pub method: String,
    pub reference: String,
    pub amount: String,
    pub change: String,
    #[serde(default)]
    pub received: Option<String>,
    #[serde(default = "default_points_label")]
    pub points: String,
    pub methods: ReceiptTenderMethodLabels,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReceiptRenderLabels {
    pub document_title: String,
    pub item_columns: ReceiptItemColumnLabels,
    pub totals_lines: ReceiptTotalsLineLabels,
    pub tenders_table: ReceiptTendersTableLabels,
}

impl Default for ReceiptRenderLabels {
    fn default() -> Self {
        Self {
            document_title: "Receipt".to_string(),
            item_columns: ReceiptItemColumnLabels {
                name: "Item".to_string(),
                qty: "Qty".to_string(),
                unit_price: "Price".to_string(),
                tax_percent: "Tax %".to_string(),
                discount: "Disc.".to_string(),
                total: "Total".to_string(),
            },
            totals_lines: ReceiptTotalsLineLabels {
                subtotal: "Subtotal".to_string(),
                discount: "Discount".to_string(),
                tax_total: "Tax".to_string(),
                tax_iva: "IVA".to_string(),
                tax_inc: "INC".to_string(),
                tip: "Tip".to_string(),
                service_charge: "Service".to_string(),
                rounding: Some("Rounding".to_string()),
                grand_total: "Total".to_string(),
            },
            tenders_table: ReceiptTendersTableLabels {
                method: "Method".to_string(),
                reference: "Reference".to_string(),
                amount: "Amount".to_string(),
                change: "Change".to_string(),
                received: Some("Cash received".to_string()),
                points: "pts".to_string(),
                methods: ReceiptTenderMethodLabels {
                    cash: "Cash".to_string(),
                    card: "Card".to_string(),
                    transfer: "Transfer".to_string(),
                    credit: "Credit".to_string(),
                    loyalty: "Loyalty points".to_string(),
                    store_credit: "Store credit".to_string(),
                    other: "Other".to_string(),
                },
            },
        }
    }
}

pub struct ReceiptRenderResult {
    pub html: String,
    pub escpos: Vec<u8>,
}

fn escape_html(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn align_class(align: Option<&str>) -> &'static str {
    match align {
        Some("center") => "align-center",
        Some("right") => "align-right",
        _ => "align-left",
    }
}

fn format_number(v: f64) -> String {
    if !v.is_finite() {
        return "0".to_string();
    }
    to_fixed(v, 2)
}

fn format_receipt_amount(
    value: f64,
    locale: Option<&ResolvedLocale>,
    decimals_override: Option<usize>,
) -> String {
    if !value.is_finite() {
        return "0".to_string();
    }
    let Some(loc) = locale else {
        return to_fixed(value, decimals_override.unwrap_or(2));
    };
    let dec = decimals_override.unwrap_or(loc.display_decimals.clamp(0, 6) as usize);
    currency_style(&loc.locale, &loc.currency).format(value, dec)
}

/// Parses like JS `new Date(value)`: a bare date is UTC, a time without an offset is local.
fn parse_js_date(value: &Value) -> Option<DateTime<Local>> {
    if let Value::Number(ms) = value {
        return Some(DateTime::from_timestamp_millis(ms.as_f64()? as i64)?.with_timezone(&Local));
    }
    let text = value.as_str()?.trim();
    if let Ok(instant) = DateTime::parse_from_rfc3339(text) {
        return Some(instant.with_timezone(&Local));
    }
    if let Ok(day) = NaiveDate::parse_from_str(text, "%Y-%m-%d") {
        return Some(day.and_time(NaiveTime::MIN).and_utc().with_timezone(&Local));
    }
    let text = text.replacen('T', " ", 1);
    // RFC 3339 needs seconds and a colon in the offset; JS needs neither.
    let numeric = match text.strip_suffix(['Z', 'z']) {
        Some(utc) => format!("{utc}+0000"),
        None => text.clone(),
    };
    if let Some(instant) = ["%Y-%m-%d %H:%M:%S%.f%z", "%Y-%m-%d %H:%M%z"]
        .iter()
        .find_map(|format| DateTime::parse_from_str(&numeric, format).ok())
    {
        return Some(instant.with_timezone(&Local));
    }
    ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M"]
        .iter()
        .find_map(|format| NaiveDateTime::parse_from_str(&text, format).ok())?
        .and_local_timezone(Local)
        .earliest()
}

fn format_date_pattern(raw: &Value, pattern: &str) -> String {
    let Some(date) = parse_js_date(raw) else {
        return String::new();
    };
    let yyyy = format!("{:04}", date.year());
    let mm = format!("{:02}", date.month());
    let dd = format!("{:02}", date.day());
    let hh = format!("{:02}", date.hour());
    let min = format!("{:02}", date.minute());
    let ss = format!("{:02}", date.second());
    let mut out = String::with_capacity(pattern.len() + 8);
    let bytes = pattern.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if pattern[i..].starts_with("yyyy") {
            out.push_str(&yyyy);
            i += 4;
        } else if pattern[i..].starts_with("MM") {
            out.push_str(&mm);
            i += 2;
        } else if pattern[i..].starts_with("dd") {
            out.push_str(&dd);
            i += 2;
        } else if pattern[i..].starts_with("HH") {
            out.push_str(&hh);
            i += 2;
        } else if pattern[i..].starts_with("mm") {
            out.push_str(&min);
            i += 2;
        } else if pattern[i..].starts_with("ss") {
            out.push_str(&ss);
            i += 2;
        } else {
            let ch = pattern[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn lookup_path<'a>(data: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cur = data;
    for seg in path.split('.') {
        if seg.is_empty() || matches!(seg, "__proto__" | "constructor" | "prototype") {
            return None;
        }
        cur = cur.as_object()?.get(seg)?;
    }
    Some(cur)
}

fn value_to_scalar(val: &Value) -> String {
    match val {
        Value::Null => String::new(),
        Value::Bool(b) => if *b { "true" } else { "false" }.to_string(),
        Value::Number(n) => js_number(n),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

fn value_to_f64(val: &Value) -> f64 {
    match val {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()).unwrap_or(0.0),
        Value::String(s) => s
            .trim()
            .parse::<f64>()
            .ok()
            .filter(|f| f.is_finite())
            .unwrap_or(0.0),
        Value::Bool(true) => 1.0,
        _ => 0.0,
    }
}

fn parse_escaped_string_literal(s: &str) -> Option<String> {
    let mut chars = s.chars();
    let quote = chars.next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let mut out = String::new();
    let mut closed = false;
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            let escaped = chars.next()?;
            match escaped {
                'n' => out.push('\n'),
                't' => out.push('\t'),
                'r' => out.push('\r'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                '\'' => out.push('\''),
                other => out.push(other),
            }
            continue;
        }
        if ch == quote {
            closed = chars.next().is_none();
            break;
        }
        out.push(ch);
    }
    if closed { Some(out) } else { None }
}

fn eval_expr(
    src: &str,
    data: &Value,
    locale: Option<&ResolvedLocale>,
    depth: usize,
) -> Option<Value> {
    if depth > MAX_RECURSION_DEPTH {
        return None;
    }
    let s = src.trim();
    if s.is_empty() {
        return None;
    }
    if (s.starts_with('"') || s.starts_with('\''))
        && let Some(lit) = parse_escaped_string_literal(s)
    {
        return Some(Value::String(lit));
    }
    if let Ok(n) = s.parse::<f64>()
        && n.is_finite()
    {
        return Some(json!(n));
    }
    if let Some(open) = s.find('(')
        && s.ends_with(')')
    {
        let fname = s[..open].trim();
        let inner = &s[open + 1..s.len() - 1];
        let raw_args = split_top_level_args(inner);
        let mut args = Vec::with_capacity(raw_args.len());
        for a in raw_args {
            args.push(eval_expr(&a, data, locale, depth + 1).unwrap_or(Value::Null));
        }
        return Some(eval_func(fname, &args, locale));
    }
    if s.contains('.') {
        return Some(lookup_path(data, s).cloned().unwrap_or(Value::Null));
    }
    None
}

fn split_top_level_args(src: &str) -> Vec<String> {
    if src.trim().is_empty() {
        return Vec::new();
    }
    let mut args = Vec::new();
    let mut cur = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in src.chars() {
        if let Some(q) = quote {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == q {
                quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => {
                quote = Some(ch);
                cur.push(ch);
            }
            '(' => {
                depth += 1;
                cur.push(ch);
            }
            ')' => {
                depth = depth.saturating_sub(1);
                cur.push(ch);
            }
            ',' if depth == 0 => {
                args.push(cur.trim().to_string());
                cur.clear();
            }
            _ => cur.push(ch),
        }
    }
    args.push(cur.trim().to_string());
    args
}

fn eval_func(name: &str, args: &[Value], locale: Option<&ResolvedLocale>) -> Value {
    match name {
        "currency" if (1..=2).contains(&args.len()) => {
            let v = value_to_f64(&args[0]);
            let dec = args
                .get(1)
                .map(|a| value_to_f64(a).clamp(0.0, MAX_DECIMALS as f64).floor() as usize);
            Value::String(format_receipt_amount(v, locale, dec))
        }
        "date" if (1..=2).contains(&args.len()) => {
            let pat = args
                .get(1)
                .map(value_to_scalar)
                .filter(|p| !p.is_empty())
                .or_else(|| locale.map(|l| l.date_format_short.clone()))
                .unwrap_or_else(|| "yyyy-MM-dd".to_string());
            Value::String(format_date_pattern(&args[0], &pat))
        }
        "upper" if args.len() == 1 => Value::String(value_to_scalar(&args[0]).to_uppercase()),
        "lower" if args.len() == 1 => Value::String(value_to_scalar(&args[0]).to_lowercase()),
        "round" if (1..=2).contains(&args.len()) => {
            let v = value_to_f64(&args[0]);
            let dec = args
                .get(1)
                .map(|a| value_to_f64(a).clamp(0.0, MAX_DECIMALS as f64).floor() as i32)
                .unwrap_or(0);
            let factor = 10_f64.powi(dec);
            json!((v * factor).round() / factor)
        }
        "limit" if args.len() == 2 => {
            let chars: Vec<char> = value_to_scalar(&args[0]).chars().collect();
            let max = value_to_f64(&args[1]).max(0.0).floor() as usize;
            if chars.len() <= max {
                Value::String(chars.into_iter().collect())
            } else if max <= 3 {
                Value::String(chars[..max].iter().collect())
            } else {
                let mut s: String = chars[..max - 3].iter().collect();
                s.push_str("...");
                Value::String(s)
            }
        }
        "concat" if !args.is_empty() => Value::String(
            args.iter()
                .map(value_to_scalar)
                .collect::<Vec<_>>()
                .join(""),
        ),
        "default" if args.len() == 2 => {
            let empty = match &args[0] {
                Value::Null => true,
                Value::String(s) => s.trim().is_empty(),
                _ => false,
            };
            if empty {
                args[1].clone()
            } else {
                args[0].clone()
            }
        }
        "abs" if args.len() == 1 => json!(value_to_f64(&args[0]).abs()),
        "max" if !args.is_empty() => json!(
            args.iter()
                .map(value_to_f64)
                .fold(f64::NEG_INFINITY, f64::max)
        ),
        "min" if !args.is_empty() => {
            json!(args.iter().map(value_to_f64).fold(f64::INFINITY, f64::min))
        }
        "sum" if !args.is_empty() => json!(args.iter().map(value_to_f64).sum::<f64>()),
        _ => Value::String(String::new()),
    }
}

fn evaluate_template(template: &str, data: &Value, locale: Option<&ResolvedLocale>) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after_start = &rest[start + 2..];
        let Some(end) = after_start.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let expr = &after_start[..end];
        if let Some(val) = eval_expr(expr, data, locale, 0) {
            out.push_str(&value_to_scalar(&val));
        }
        rest = &after_start[end + 2..];
    }
    out.push_str(rest);
    out
}

fn resolve_and_escape(template: &str, data: &Value, locale: Option<&ResolvedLocale>) -> String {
    escape_html(&evaluate_template(template, data, locale))
}

fn safe_scanner_value(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("javascript:")
        || lower.starts_with("data:")
        || lower.starts_with("vbscript:")
        || lower.starts_with("file:")
    {
        return String::new();
    }
    raw.to_string()
}

fn safe_resolved_scanner(template: &str, data: &Value, locale: Option<&ResolvedLocale>) -> String {
    safe_scanner_value(&evaluate_template(template, data, locale))
}

fn encode_code128_values(source: &str) -> Option<Vec<usize>> {
    if source.trim().is_empty() {
        return None;
    }
    let mut values = Vec::with_capacity(source.len());
    for ch in source.chars() {
        let cp = ch as u32;
        if !(32..=126).contains(&cp) {
            return None;
        }
        values.push((cp - 32) as usize);
    }
    let mut weighted: usize = 104;
    for (idx, &v) in values.iter().enumerate() {
        weighted += v * (idx + 1);
    }
    let checksum = weighted % 103;
    let mut out = Vec::with_capacity(values.len() + 3);
    out.push(104);
    out.extend(values);
    out.push(checksum);
    out.push(106);
    Some(out)
}

fn encode_code128_svg(source: &str) -> Option<String> {
    let values = encode_code128_values(source)?;
    let bar_height = 48u32;
    let hri_height = 14u32;
    let quiet = 10u32;
    let mut cursor = quiet;
    let mut bars = String::new();
    for val in values {
        let pat = *CODE128_PATTERNS.get(val)?;
        for (i, &w) in pat.iter().enumerate() {
            if i % 2 == 0 {
                bars.push_str(&format!("M{cursor},0h{w}v{bar_height}h-{w}z"));
            }
            cursor += w as u32;
        }
    }
    let total_w = cursor + quiet;
    let total_h = bar_height + hri_height;
    let safe = escape_html(source);
    let mid_x = (total_w as f64) / 2.0;
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total_w} {total_h}\" preserveAspectRatio=\"xMidYMid meet\" role=\"img\" aria-label=\"{safe}\" shape-rendering=\"crispEdges\"><rect width=\"100%\" height=\"100%\" fill=\"#fff\"/><path d=\"{bars}\" fill=\"#000\"/><text x=\"{mid_x}\" y=\"{}\" text-anchor=\"middle\" font-family=\"monospace\" font-size=\"10\" fill=\"#000\">{safe}</text></svg>",
        total_h - 2
    ))
}

fn encode_code128_escpos(source: &str, height_dots: u8, max_width_dots: usize) -> Option<Vec<u8>> {
    encode_code128_values(source)?;
    let escaped = source.replace('{', "{{");
    let data = format!("{{B{escaped}");
    if data.len() > 255 {
        return None;
    }
    let module_width = 2usize;
    let symbol_modules = (source.len() + 2) * 11 + 13;
    if (symbol_modules + 20) * module_width > max_width_dots {
        return None;
    }
    let mut out = vec![
        GS,
        0x68,
        height_dots.max(1),
        GS,
        0x77,
        module_width as u8,
        GS,
        0x48,
        0x02,
        GS,
        0x66,
        0x01,
        GS,
        0x6b,
        0x49,
        data.len() as u8,
    ];
    out.extend_from_slice(data.as_bytes());
    out.extend_from_slice(&[GS, 0x48, 0x00]);
    Some(out)
}

const QR_DEFAULT_PIXEL_SIZE: u32 = 78;
const FISCAL_QR_SIZE_MM: f64 = 33.0;
const QR_MM_TO_PX: f64 = 3.78;
const PAPER_58MM_DOTS: usize = 384;
const PAPER_80MM_DOTS: usize = 576;

fn encode_qr_svg(source: &str, pixel_size: u32) -> Option<String> {
    let trimmed = source.trim();
    if trimmed.is_empty() {
        return None;
    }
    let code = QrCode::with_error_correction_level(trimmed.as_bytes(), EcLevel::M).ok()?;
    let margin = 4usize;
    let size = code.width();
    let total_units = size + margin * 2;
    let mut path = String::new();
    for row in 0..size {
        for col in 0..size {
            if code[(col, row)] == Color::Dark {
                let x = col + margin;
                let y = row + margin;
                path.push_str(&format!("M{x},{y}h1v1h-1z"));
            }
        }
    }
    if path.is_empty() {
        return None;
    }
    Some(format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {total_units} {total_units}\" width=\"{pixel_size}\" height=\"{pixel_size}\" shape-rendering=\"crispEdges\"><rect width=\"100%\" height=\"100%\" fill=\"#fff\"/><path d=\"{path}\" fill=\"#000\"/></svg>"
    ))
}

fn escpos_qr_module_size(source: &str, narrow_58mm: bool) -> u8 {
    let preferred: u8 = if narrow_58mm { 5 } else { 6 };
    let printable_dots = if narrow_58mm {
        PAPER_58MM_DOTS
    } else {
        PAPER_80MM_DOTS
    };
    let Ok(code) = QrCode::with_error_correction_level(source.trim().as_bytes(), EcLevel::M) else {
        return preferred;
    };
    let modules = code.width();
    if modules == 0 {
        return preferred;
    }
    let fit = (printable_dots / modules).clamp(1, 16) as u8;
    preferred.min(fit)
}

fn qr_block_size_mm(source: &str, size_mm: Option<f64>, data: &Value) -> Option<f64> {
    let payload = source.trim();
    if payload.is_empty() {
        return size_mm;
    }
    let is_fiscal = data
        .get("fiscalDocuments")
        .and_then(Value::as_array)
        .is_some_and(|docs| {
            docs.iter().any(|doc| {
                doc.get("maturity").and_then(Value::as_str) == Some("certified")
                    && doc.get("qrUrl").and_then(Value::as_str) == Some(payload)
            })
        })
        || (data
            .get("fiscal")
            .and_then(|f| f.get("maturity"))
            .and_then(Value::as_str)
            == Some("certified")
            && data
                .get("fiscal")
                .and_then(|f| f.get("qrUrl"))
                .and_then(Value::as_str)
                == Some(payload));
    if is_fiscal {
        Some(size_mm.unwrap_or(0.0).max(FISCAL_QR_SIZE_MM))
    } else {
        size_mm
    }
}

fn encode_qr_escpos(source: &str, narrow_58mm: bool) -> Option<Vec<u8>> {
    let trimmed = source.trim();
    if trimmed.is_empty() || trimmed.len() > 2953 {
        return None;
    }
    let module_size = escpos_qr_module_size(trimmed, narrow_58mm);
    let data_len = trimmed.len() + 3;
    let mut out = Vec::with_capacity(trimmed.len() + 40);
    out.extend_from_slice(&[GS, 0x28, 0x6b, 0x04, 0x00, 0x31, 0x41, 0x32, 0x00]);
    out.extend_from_slice(&[GS, 0x28, 0x6b, 0x03, 0x00, 0x31, 0x43, module_size]);
    out.extend_from_slice(&[GS, 0x28, 0x6b, 0x03, 0x00, 0x31, 0x45, 0x31]);
    out.extend_from_slice(&[
        GS,
        0x28,
        0x6b,
        (data_len & 0xff) as u8,
        ((data_len >> 8) & 0xff) as u8,
        0x31,
        0x50,
        0x30,
    ]);
    for b in trimmed.chars() {
        let code = b as u32;
        out.push(if code < 128 { code as u8 } else { 0x3f });
    }
    out.extend_from_slice(&[GS, 0x28, 0x6b, 0x03, 0x00, 0x31, 0x51, 0x30]);
    Some(out)
}

pub(crate) fn charset_code(charset: &str) -> u8 {
    match charset {
        "cp437" => 0,
        "cp850" => 2,
        "cp858" | "pc858_euro" => 19,
        _ => 19,
    }
}

fn cp858_override(ch: char) -> Option<u8> {
    Some(match ch {
        'ñ' => 0xa4,
        'Ñ' => 0xa5,
        'á' => 0xa0,
        'é' => 0x82,
        'í' => 0xa1,
        'ó' => 0xa2,
        'ú' => 0xa3,
        'Á' => 0xb5,
        'É' => 0x90,
        'Í' => 0xd6,
        'Ó' => 0xe0,
        'Ú' => 0xe9,
        'ü' => 0x81,
        'Ü' => 0x9a,
        '¿' => 0xa8,
        '¡' => 0xad,
        '€' => 0xd5,
        '°' => 0xf8,
        '·' => 0xfa,
        _ => return None,
    })
}

pub(crate) fn encode_for_charset(text: &str, charset: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    for ch in text.chars() {
        let code = ch as u32;
        if code < 0x80 {
            out.push(code as u8);
        } else if charset == "cp437" {
            out.push(b'?');
        } else {
            out.push(cp858_override(ch).unwrap_or(b'?'));
        }
    }
    out
}

fn escpos_bytes_from_str(value: &str, character_set: Option<&str>) -> Vec<u8> {
    let sanitized: String = value
        .chars()
        .map(|ch| {
            let code = ch as u32;
            if (code < 32 && code != LF as u32) || code == 127 || ch == '\u{00a0}' {
                ' '
            } else {
                ch
            }
        })
        .collect();
    if let Some(cs) = character_set {
        return encode_for_charset(&sanitized, cs);
    }
    sanitized
        .chars()
        .map(|ch| {
            let code = ch as u32;
            if code < 128 { code as u8 } else { 0x3f }
        })
        .collect()
}

/// A line that fits keeps its column padding; only overflow is wrapped, by word.
fn escpos_text_lines(value: &str, cols: usize, character_set: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    let mut push = |line: &str| {
        out.extend(escpos_bytes_from_str(line, character_set));
        out.push(LF);
    };
    for line in value.split('\n') {
        if line.chars().count() <= cols {
            push(line);
        } else {
            wrap_to_columns(line, cols).iter().for_each(|l| push(l));
        }
    }
    out
}

fn escpos_align(align: Option<&str>) -> [u8; 3] {
    let n = match align {
        Some("center") => 1,
        Some("right") => 2,
        _ => 0,
    };
    [ESC, 0x61, n]
}

fn item_col_label<'a>(col: &'a str, labels: &'a ReceiptRenderLabels) -> &'a str {
    match col {
        "name" => &labels.item_columns.name,
        "qty" => &labels.item_columns.qty,
        "unitPrice" => &labels.item_columns.unit_price,
        "taxPercent" => &labels.item_columns.tax_percent,
        "discount" => &labels.item_columns.discount,
        "total" => &labels.item_columns.total,
        other => other,
    }
}

fn format_item_cell(col: &str, item: &Value, locale: Option<&ResolvedLocale>) -> String {
    match col {
        "name" => item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        "qty" => format_number(item.get("qty").and_then(Value::as_f64).unwrap_or(0.0)),
        "unitPrice" => format_receipt_amount(
            item.get("unitPrice").and_then(Value::as_f64).unwrap_or(0.0),
            locale,
            None,
        ),
        "taxPercent" => format!(
            "{}%",
            format_number(
                item.get("taxPercent")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
            )
        ),
        "discount" => format_number(item.get("discount").and_then(Value::as_f64).unwrap_or(0.0)),
        "total" => format_receipt_amount(
            item.get("total").and_then(Value::as_f64).unwrap_or(0.0),
            locale,
            None,
        ),
        _ => String::new(),
    }
}

fn totals_rows_for(
    lines: &[String],
    data: &Value,
    labels: &ReceiptRenderLabels,
) -> Vec<(String, f64, bool)> {
    let sale = &data["sale"];
    let mut rows = Vec::new();
    for line in lines {
        if line == "grandTotal" {
            if let Some(rounding) = sale.get("rounding").and_then(Value::as_f64)
                && rounding != 0.0
            {
                rows.push((
                    labels
                        .totals_lines
                        .rounding
                        .clone()
                        .unwrap_or_else(|| "Rounding".to_string()),
                    rounding,
                    false,
                ));
            }
            rows.push((
                labels.totals_lines.grand_total.clone(),
                sale.get("grandTotal")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
                true,
            ));
            continue;
        }
        if line == "taxTotal"
            && let Some(tb) = sale.get("taxBreakdown").and_then(Value::as_object)
        {
            let mut pushed = false;
            if let Some(iva) = tb.get("iva").and_then(Value::as_f64) {
                rows.push((labels.totals_lines.tax_iva.clone(), iva, false));
                pushed = true;
            }
            if let Some(inc) = tb.get("inc").and_then(Value::as_f64) {
                rows.push((labels.totals_lines.tax_inc.clone(), inc, false));
                pushed = true;
            }
            if pushed {
                continue;
            }
        }
        let (lbl, val) = match line.as_str() {
            "subtotal" => (
                labels.totals_lines.subtotal.clone(),
                sale.get("subtotal").and_then(Value::as_f64).unwrap_or(0.0),
            ),
            "discount" => (
                labels.totals_lines.discount.clone(),
                sale.get("discount").and_then(Value::as_f64).unwrap_or(0.0),
            ),
            "taxTotal" => (
                labels.totals_lines.tax_total.clone(),
                sale.get("taxTotal").and_then(Value::as_f64).unwrap_or(0.0),
            ),
            "tip" => (
                labels.totals_lines.tip.clone(),
                sale.get("tip").and_then(Value::as_f64).unwrap_or(0.0),
            ),
            "serviceCharge" => (
                labels.totals_lines.service_charge.clone(),
                sale.get("serviceCharge")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0),
            ),
            other => (other.to_string(), 0.0),
        };
        rows.push((lbl, val, false));
    }
    rows
}

fn tender_method_label<'a>(method: &'a str, labels: &'a ReceiptRenderLabels) -> &'a str {
    match method {
        "cash" => &labels.tenders_table.methods.cash,
        "card" => &labels.tenders_table.methods.card,
        "transfer" => &labels.tenders_table.methods.transfer,
        "credit" => &labels.tenders_table.methods.credit,
        "loyalty" => &labels.tenders_table.methods.loyalty,
        "store_credit" => &labels.tenders_table.methods.store_credit,
        "other" => &labels.tenders_table.methods.other,
        other => other,
    }
}

/// The rule that priced a line, so a reprint still shows the frozen one.
fn promotion_lines(item: &Value, locale: Option<&ResolvedLocale>) -> Vec<String> {
    let promotions = item.get("promotions").and_then(Value::as_array);
    promotions
        .into_iter()
        .flatten()
        .map(|promotion| {
            format!(
                "{} (v{}) -{}",
                promotion["name"].as_str().unwrap_or(""),
                promotion["version"].as_i64().unwrap_or(1),
                format_receipt_amount(
                    promotion["discountAmount"].as_f64().unwrap_or(0.0),
                    locale,
                    None
                )
            )
        })
        .collect()
}

/// Points a loyalty tender spent: the money alone does not say how many.
fn tender_points(tender: &Value) -> Option<i64> {
    tender["points"].as_i64().filter(|points| *points != 0)
}

/// Label and amount of the cash handed over, when the block shows the change.
fn cash_received_row<'a>(
    block: &Value,
    data: &Value,
    labels: &'a ReceiptRenderLabels,
    locale: Option<&ResolvedLocale>,
) -> Option<(&'a str, String)> {
    if block["showChange"].as_bool() != Some(true) {
        return None;
    }
    let received = data["sale"]["cashReceived"].as_f64()?;
    let table = &labels.tenders_table;
    Some((
        table.received.as_deref().unwrap_or(&table.amount),
        format_receipt_amount(received, locale, None),
    ))
}

fn preview_fiscal_resolution(country_code: &str, co_resolution: &str) -> String {
    match country_code {
        "CO" => co_resolution.to_string(),
        "MX" => "SAT DEMO".to_string(),
        "CL" => "SII DEMO".to_string(),
        other => format!("{other} DEMO"),
    }
}

fn build_preview_data(kind: &str, locale: &ResolvedLocale) -> Value {
    let is_es = locale.language.eq_ignore_ascii_case("es");
    let cufe = "a1b2c3d4e5f6".repeat(8);
    let resolution = preview_fiscal_resolution(&locale.country_code, "DIAN 18764000001 — 2024");
    let authority = match locale.country_code.as_str() {
        "CO" => "DIAN",
        "MX" => "SAT",
        "CL" => "SII",
        _ => "la autoridad fiscal",
    };
    let non_certified_notice = if is_es {
        format!(
            "Solo demostración — este documento no fue transmitido a {authority} y no puede verificarse allí."
        )
    } else {
        format!(
            "Demo only — this document was not transmitted to {authority} and cannot be verified there."
        )
    };
    let fiscal = json!({
        "cufe": cufe,
        "identifierLabel": if is_es { "Identificador fiscal local" } else { "Local fiscal identifier" },
        "qrUrl": Value::Null,
        "verificationLegend": Value::Null,
        "resolution": resolution,
        "creditDueDate": Value::Null,
        "documentNumber": "FE-V-000123",
        "status": "accepted",
        "statusLabel": if is_es { "Aceptado" } else { "Accepted" },
        "maturity": "mock",
        "maturityLabel": if is_es { "Solo demostración" } else { "Demo only" },
        "nonCertifiedNotice": non_certified_notice,
        "countryCode": locale.country_code,
        "evidenceLabels": {
            "document": if is_es { "Documento" } else { "Document" },
            "status": if is_es { "Estado" } else { "Status" },
            "maturity": if is_es { "Modo fiscal" } else { "Fiscal mode" },
            "resolution": if is_es { "Resolución" } else { "Resolution" },
            "dueDate": if is_es { "Vencimiento" } else { "Due date" },
            "identifier": if is_es { "Identificador fiscal local" } else { "Local fiscal identifier" },
        }
    });
    let fiscal_docs = if kind == "fiscal_dee" {
        json!([fiscal.clone()])
    } else {
        json!([])
    };

    json!({
        "company": {
            "name": "Mi Tienda S.A.S.",
            "taxId": "900.123.456-7",
            "address": "Cra 7 # 12-34",
            "phone": "+57 320 555 1234",
            "email": "contacto@mitienda.co",
            "city": Value::Null,
        },
        "sale": {
            "saleNumber": "V-000123",
            "cashier": "Ana López",
            "site": "Sede Centro",
            "customer": "Juan Pérez",
            "customerTaxId": "1.020.456.789",
            "createdAt": "2026-04-22T20:30:00.000Z",
            "subtotal": 84034,
            "discount": 5000,
            "taxTotal": 14966,
            "taxBreakdown": { "iva": 11466, "inc": 3500 },
            "tip": 5000,
            "serviceCharge": 8403,
            "serviceChargeRate": 10,
            "grandTotal": 107403,
            "changeDue": 1000,
            "notes": "Gracias por su compra",
            "items": [
                { "name": "Café 250g", "sku": "CAF-250", "qty": 2, "unitPrice": 22000, "taxPercent": 19, "discount": 0, "total": 44000 },
                { "name": "Pan artesanal", "sku": "PAN-A", "qty": 3, "unitPrice": 8500, "taxPercent": 5, "discount": 1000, "total": 24500 },
                { "name": "Empanada de carne", "sku": "EMP-CAR", "qty": 5, "unitPrice": 3500, "taxPercent": 8, "discount": 0, "total": 17500 },
                { "name": "Botellón de agua", "sku": "AGU-20L", "qty": 1, "unitPrice": 8000, "taxPercent": 0, "discount": 0, "total": 8000 }
            ],
            "tenders": [
                { "method": "cash", "amount": 60000, "reference": Value::Null },
                { "method": "card", "amount": 40000, "reference": "AUTH-887766" }
            ],
        },
        "fiscal": fiscal,
        "fiscalDocuments": fiscal_docs,
        "logoDataUrl": Value::Null,
        "locale": {
            "locale": locale.locale,
            "currency": locale.currency,
            "legalDecimals": locale.legal_decimals,
            "displayDecimals": locale.display_decimals,
            "dateFormat": locale.date_format_short,
        }
    })
}

fn qr_placeholder_spans() -> String {
    QR_MODULE_COORDS
        .iter()
        .map(|(l, t)| format!("<span class=\"qr-module\" style=\"left:{l}px;top:{t}px\"></span>"))
        .collect()
}

fn render_block_html(
    block: &Value,
    data: &Value,
    labels: &ReceiptRenderLabels,
    locale: Option<&ResolvedLocale>,
) -> String {
    let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
    match btype {
        "text" => {
            let val = block.get("value").and_then(Value::as_str).unwrap_or("");
            let safe = resolve_and_escape(val, data, locale);
            let style = block
                .get("style")
                .and_then(Value::as_str)
                .unwrap_or("normal");
            let align = align_class(block.get("align").and_then(Value::as_str));
            let bold = block.get("bold").and_then(Value::as_bool).unwrap_or(false);
            let mut cls = format!("style-{style} {align}");
            if bold {
                cls.push_str(" bold");
            }
            format!("<div class=\"block block-text {cls}\">{safe}</div>")
        }
        "logo" => {
            let align = align_class(block.get("align").and_then(Value::as_str));
            match data.get("logoDataUrl").and_then(Value::as_str) {
                Some(url) if !url.is_empty() => {
                    let h = block
                        .get("maxHeightMm")
                        .and_then(Value::as_f64)
                        .map(|mm| format!(" style=\"max-height: {mm}mm;\""))
                        .unwrap_or_default();
                    format!(
                        "<div class=\"block block-logo {align}\"><img src=\"{}\" alt=\"\"{h} /></div>",
                        escape_html(url)
                    )
                }
                _ => format!("<div class=\"block block-logo block-logo-empty {align}\"></div>"),
            }
        }
        "itemsTable" => {
            let show_header = block
                .get("showHeader")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let cols: Vec<&str> = block
                .get("columns")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            let header = if show_header {
                let ths: String = cols
                    .iter()
                    .map(|c| {
                        format!(
                            "<th class=\"col-{c}\">{}</th>",
                            escape_html(item_col_label(c, labels))
                        )
                    })
                    .collect();
                format!("<thead><tr>{ths}</tr></thead>")
            } else {
                String::new()
            };
            let items = data["sale"]["items"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut rows = String::new();
            for item in items {
                let mut cells = String::new();
                for col in &cols {
                    let txt = format_item_cell(col, item, locale);
                    cells.push_str(&format!(
                        "<td class=\"col-{col}\"><span class=\"item-cell-label\">{}</span><span class=\"item-cell-value\">{}</span></td>",
                        escape_html(item_col_label(col, labels)),
                        escape_html(&txt),
                    ));
                }
                rows.push_str(&format!("<tr class=\"item-row\">{cells}</tr>"));
                for line in promotion_lines(item, locale) {
                    rows.push_str(&format!(
                        "<tr class=\"promotion-row\"><td class=\"promotion-note\" colspan=\"{}\">{}</td></tr>",
                        cols.len(),
                        escape_html(&line),
                    ));
                }
            }
            format!(
                "<div class=\"block block-items\"><table>{header}<tbody>{rows}</tbody></table></div>"
            )
        }
        "totalsBlock" => {
            let show: Vec<String> = block
                .get("show")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            let mut rows = String::new();
            for (lbl, val, is_grand) in totals_rows_for(&show, data, labels) {
                let cls = if is_grand {
                    " class=\"grand-total\""
                } else {
                    ""
                };
                let amt = format_receipt_amount(val, locale, None);
                rows.push_str(&format!(
                    "<tr{cls}><td class=\"totals-label\">{}</td><td class=\"totals-value\" style=\"--receipt-amount-characters:{}\">{}</td></tr>",
                    escape_html(&lbl),
                    amt.chars().count(),
                    escape_html(&amt),
                ));
            }
            format!("<div class=\"block block-totals\"><table><tbody>{rows}</tbody></table></div>")
        }
        "tendersTable" => {
            let show_change = block
                .get("showChange")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let tenders = data["sale"]["tenders"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut rows = String::new();
            for t in tenders {
                let method = t.get("method").and_then(Value::as_str).unwrap_or("other");
                let mut lbl = tender_method_label(method, labels).to_string();
                if let Some(points) = tender_points(t) {
                    lbl = format!("{lbl} ({points} {})", labels.tenders_table.points);
                }
                let ref_html = match t.get("reference").and_then(Value::as_str) {
                    Some(r) if !r.is_empty() => format!(
                        "<span class=\"tender-cell-label\">{}</span>{}",
                        escape_html(&format!("{}: ", labels.tenders_table.reference)),
                        escape_html(r)
                    ),
                    _ => String::new(),
                };
                let amt = format_receipt_amount(
                    t.get("amount").and_then(Value::as_f64).unwrap_or(0.0),
                    locale,
                    None,
                );
                rows.push_str(&format!(
                    "<tr><td>{}</td><td class=\"tender-reference\">{ref_html}</td><td class=\"tender-amount\">{}</td></tr>",
                    escape_html(&lbl),
                    escape_html(&amt),
                ));
            }
            if let Some((label, amount)) = cash_received_row(block, data, labels, locale) {
                rows.push_str(&format!(
                    "<tr class=\"received-row\"><td>{}</td><td></td><td class=\"tender-amount\">{}</td></tr>",
                    escape_html(label),
                    escape_html(&amount),
                ));
            }
            if show_change
                && let Some(chg) = data["sale"].get("changeDue").and_then(Value::as_f64)
                && chg > 0.0
            {
                let amt = format_receipt_amount(chg, locale, None);
                rows.push_str(&format!(
                    "<tr class=\"change-row\"><td>{}</td><td></td><td class=\"tender-amount\">{}</td></tr>",
                    escape_html(&labels.tenders_table.change),
                    escape_html(&amt),
                ));
            }
            format!(
                "<div class=\"block block-tenders\"><table><thead><tr><th>{}</th><th>{}</th><th class=\"tender-amount\">{}</th></tr></thead><tbody>{rows}</tbody></table></div>",
                escape_html(&labels.tenders_table.method),
                escape_html(&labels.tenders_table.reference),
                escape_html(&labels.tenders_table.amount),
            )
        }
        "qr" => {
            let src = safe_resolved_scanner(
                block.get("source").and_then(Value::as_str).unwrap_or(""),
                data,
                locale,
            );
            let safe = escape_html(&src);
            let resolved_mm =
                qr_block_size_mm(&src, block.get("sizeMm").and_then(Value::as_f64), data);
            let size_style = resolved_mm
                .map(|mm| format!(" style=\"width: {mm}mm; height: {mm}mm;\""))
                .unwrap_or_default();
            let inner = if safe.is_empty() {
                format!(
                    "<div class=\"qr-placeholder qr-placeholder-empty\" data-qr-source=\"\"{size_style}></div>"
                )
            } else {
                let pixel_size = resolved_mm
                    .map(|mm| (mm * QR_MM_TO_PX).round().max(1.0) as u32)
                    .unwrap_or(QR_DEFAULT_PIXEL_SIZE);
                match encode_qr_svg(&src, pixel_size) {
                    Some(svg) => {
                        format!(
                            "<div class=\"qr-svg\" data-qr-source=\"{safe}\"{size_style}>{svg}</div>"
                        )
                    }
                    None => format!(
                        "<div class=\"qr-placeholder\" data-qr-source=\"{safe}\"{size_style}>{}<span class=\"qr-finder qr-finder-tl\"></span><span class=\"qr-finder qr-finder-tr\"></span><span class=\"qr-finder qr-finder-bl\"></span></div>",
                        qr_placeholder_spans()
                    ),
                }
            };
            format!("<div class=\"block block-qr\">{inner}</div>")
        }
        "separator" => {
            let ch = block.get("char").and_then(Value::as_str).unwrap_or("-");
            let rep = ch.repeat(32);
            format!(
                "<div class=\"block block-separator\">{}</div>",
                escape_html(&rep)
            )
        }
        "barcode128" => {
            let resolved = safe_resolved_scanner(
                block.get("source").and_then(Value::as_str).unwrap_or(""),
                data,
                locale,
            );
            let safe = escape_html(&resolved);
            let h_mm = block
                .get("heightMm")
                .and_then(Value::as_f64)
                .unwrap_or(12.0);
            let h_style = format!(" style=\"height: {h_mm}mm;\"");
            match encode_code128_svg(&resolved) {
                Some(svg) => format!(
                    "<div class=\"block block-barcode\"><div class=\"barcode-svg\" data-barcode-source=\"{safe}\"{h_style}>{svg}</div></div>"
                ),
                None => format!(
                    "<div class=\"block block-barcode\"><div class=\"barcode-placeholder\" data-barcode-source=\"{safe}\"{h_style}>{safe}</div></div>"
                ),
            }
        }
        "appFooter" => {
            if block.get("show").and_then(Value::as_bool) == Some(false) {
                return String::new();
            }
            let align = align_class(
                block
                    .get("align")
                    .and_then(Value::as_str)
                    .or(Some("center")),
            );
            format!(
                "<div class=\"block block-app-footer {align}\"><div>{}</div><div>{}</div><div>{}</div></div>",
                escape_html(APP_NAME),
                escape_html(APP_URL),
                escape_html(APP_SUPPORT),
            )
        }
        "wordmark" => {
            if block.get("show").and_then(Value::as_bool) == Some(false) {
                return String::new();
            }
            let align = align_class(
                block
                    .get("align")
                    .and_then(Value::as_str)
                    .or(Some("center")),
            );
            format!(
                "<div class=\"block block-wordmark {align}\"><div class=\"wordmark\">punto<b>vivo</b><span class=\"wordmark-dot\"></span></div><div class=\"wordmark-tagline\">{WORDMARK_TAGLINE}</div></div>"
            )
        }
        "metaTable" => {
            let rows_arr = block
                .get("rows")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let mut rows_html = String::new();
            for row in rows_arr {
                let rv = resolve_and_escape(
                    row.get("value").and_then(Value::as_str).unwrap_or(""),
                    data,
                    locale,
                );
                if rv.is_empty() {
                    continue;
                }
                let rk = resolve_and_escape(
                    row.get("key").and_then(Value::as_str).unwrap_or(""),
                    data,
                    locale,
                );
                rows_html.push_str(&format!(
                    "<dt class=\"meta-key\">{rk}</dt><dd class=\"meta-value\">{rv}</dd>"
                ));
            }
            if rows_html.is_empty() {
                String::new()
            } else {
                format!(
                    "<div class=\"block block-meta\"><dl class=\"meta-grid\">{rows_html}</dl></div>"
                )
            }
        }
        _ => String::new(),
    }
}

fn fiscal_documents_from_data(data: &Value) -> Vec<&Value> {
    if let Some(arr) = data.get("fiscalDocuments").and_then(Value::as_array) {
        return arr.iter().collect();
    }
    if let Some(doc) = data.get("fiscal").filter(|v| v.is_object()) {
        return vec![doc];
    }
    Vec::new()
}

fn collect_rendered_qr_payloads(
    blocks: &[Value],
    data: &Value,
    locale: Option<&ResolvedLocale>,
) -> std::collections::HashSet<String> {
    let mut rendered = std::collections::HashSet::new();
    for block in blocks {
        if block.get("type").and_then(Value::as_str) != Some("qr") {
            continue;
        }
        let resolved = safe_resolved_scanner(
            block.get("source").and_then(Value::as_str).unwrap_or(""),
            data,
            locale,
        );
        let trimmed = resolved.trim();
        if !trimmed.is_empty() {
            rendered.insert(trimmed.to_string());
        }
    }
    rendered
}

fn claim_fiscal_appendix_qr(
    doc: &Value,
    emitted: &mut std::collections::HashSet<String>,
) -> Option<String> {
    if doc.get("maturity").and_then(Value::as_str) != Some("certified") {
        return None;
    }
    let raw = doc.get("qrUrl").and_then(Value::as_str)?;
    let safe = safe_scanner_url(raw);
    let trimmed = safe.trim();
    if trimmed.is_empty() || !emitted.insert(trimmed.to_string()) {
        return None;
    }
    Some(trimmed.to_string())
}

fn render_fiscal_evidence_html(
    data: &Value,
    rendered_qr_payloads: &std::collections::HashSet<String>,
) -> String {
    let docs = fiscal_documents_from_data(data);
    if docs.is_empty() {
        return String::new();
    }
    let mut emitted_qr = rendered_qr_payloads.clone();
    let mut out = String::new();
    for doc in docs {
        let lbls = &doc["evidenceLabels"];
        let mut rows = String::new();
        for (lkey, dkey, fallback) in [
            ("document", "documentNumber", "Document"),
            ("status", "statusLabel", "Status"),
            ("maturity", "maturityLabel", "Maturity"),
            ("resolution", "resolution", "Resolution"),
            ("dueDate", "creditDueDate", "Due date"),
        ] {
            if let Some(val) = doc.get(dkey).and_then(Value::as_str)
                && !val.is_empty()
            {
                let lbl = lbls.get(lkey).and_then(Value::as_str).unwrap_or(fallback);
                rows.push_str(&format!(
                    "<div class=\"fiscal-evidence-row\"><span>{}</span><strong>{}</strong></div>",
                    escape_html(lbl),
                    escape_html(val),
                ));
            }
        }
        if let Some(cufe) = doc.get("cufe").and_then(Value::as_str)
            && !cufe.is_empty()
        {
            let lbl = lbls
                .get("identifier")
                .and_then(Value::as_str)
                .or_else(|| doc.get("identifierLabel").and_then(Value::as_str))
                .unwrap_or("Fiscal identifier");
            rows.push_str(&format!(
                "<div class=\"fiscal-evidence-identifier\"><span>{}</span><code>{}</code></div>",
                escape_html(lbl),
                escape_html(cufe),
            ));
        }
        if let Some(notice) = doc.get("nonCertifiedNotice").and_then(Value::as_str)
            && !notice.is_empty()
        {
            rows.push_str(&format!(
                "<p class=\"fiscal-evidence-notice\">{}</p>",
                escape_html(notice)
            ));
        }
        if let Some(qr) = claim_fiscal_appendix_qr(doc, &mut emitted_qr) {
            let safe_qr = escape_html(&qr);
            let pixel_size = (FISCAL_QR_SIZE_MM * QR_MM_TO_PX).round().max(1.0) as u32;
            let size_style =
                format!(" style=\"width: {FISCAL_QR_SIZE_MM}mm; height: {FISCAL_QR_SIZE_MM}mm;\"");
            let inner = match encode_qr_svg(&qr, pixel_size) {
                Some(svg) => format!(
                    "<div class=\"qr-svg\" data-qr-source=\"{safe_qr}\"{size_style}>{svg}</div>"
                ),
                None => format!(
                    "<div class=\"qr-placeholder\" data-qr-source=\"{safe_qr}\"{size_style}>{}<span class=\"qr-finder qr-finder-tl\"></span><span class=\"qr-finder qr-finder-tr\"></span><span class=\"qr-finder qr-finder-bl\"></span></div>",
                    qr_placeholder_spans()
                ),
            };
            rows.push_str(&format!("<div class=\"fiscal-evidence-qr\">{inner}</div>"));
        }
        if let Some(legend) = doc.get("verificationLegend").and_then(Value::as_str)
            && !legend.is_empty()
        {
            rows.push_str(&format!(
                "<p class=\"fiscal-evidence-legend\">{}</p>",
                escape_html(legend)
            ));
        }
        out.push_str(&format!(
            "<section class=\"block block-fiscal-evidence\" data-fiscal-proof=\"true\">{rows}</section>"
        ));
    }
    out
}

fn render_block_escpos(
    block: &Value,
    data: &Value,
    cols: usize,
    labels: &ReceiptRenderLabels,
    locale: Option<&ResolvedLocale>,
    character_set: Option<&str>,
) -> Vec<u8> {
    let mut out = Vec::new();
    let btype = block.get("type").and_then(Value::as_str).unwrap_or("");
    match btype {
        "text" => {
            let text = evaluate_template(
                block.get("value").and_then(Value::as_str).unwrap_or(""),
                data,
                locale,
            );
            out.extend_from_slice(&escpos_align(block.get("align").and_then(Value::as_str)));
            let style = block
                .get("style")
                .and_then(Value::as_str)
                .unwrap_or("normal");
            let bold = block.get("bold").and_then(Value::as_bool).unwrap_or(false)
                || style == "title"
                || style == "subtitle";
            if bold {
                out.extend_from_slice(&[ESC, 0x45, 0x01]);
            }
            out.extend(escpos_text_lines(&text, cols, character_set));
            if bold {
                out.extend_from_slice(&[ESC, 0x45, 0x00]);
            }
        }
        "logo" => out.push(LF),
        "itemsTable" => {
            out.extend_from_slice(&escpos_align(Some("left")));
            let col_list: Vec<&str> = block
                .get("columns")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter_map(Value::as_str).collect())
                .unwrap_or_default();
            for item in data["sale"]["items"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
            {
                for col in &col_list {
                    let val = format_item_cell(col, item, locale);
                    let line = if *col == "name" {
                        val
                    } else {
                        format!("{}: {val}", item_col_label(col, labels))
                    };
                    out.extend(escpos_text_lines(&line, cols, character_set));
                }
                for line in promotion_lines(item, locale) {
                    out.extend(escpos_text_lines(&line, cols, character_set));
                }
            }
        }
        "totalsBlock" => {
            out.extend_from_slice(&escpos_align(Some("right")));
            let show: Vec<String> = block
                .get("show")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(Value::as_str)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();
            for (lbl, val, _) in totals_rows_for(&show, data, labels) {
                let line = format!("{lbl}: {}", format_receipt_amount(val, locale, None));
                out.extend(escpos_text_lines(&line, cols, character_set));
            }
        }
        "tendersTable" => {
            out.extend_from_slice(&escpos_align(Some("left")));
            for t in data["sale"]["tenders"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
            {
                let method = t.get("method").and_then(Value::as_str).unwrap_or("other");
                let mut lbl = tender_method_label(method, labels).to_string();
                if let Some(points) = tender_points(t) {
                    lbl = format!("{lbl} {points}{}", labels.tenders_table.points);
                }
                let amt = format_receipt_amount(
                    t.get("amount").and_then(Value::as_f64).unwrap_or(0.0),
                    locale,
                    None,
                );
                out.extend(escpos_text_lines(
                    &format!("{lbl:<14} {amt:>10}"),
                    cols,
                    character_set,
                ));
                if let Some(r) = t.get("reference").and_then(Value::as_str)
                    && !r.is_empty()
                {
                    out.extend(escpos_text_lines(
                        &format!("{}: {r}", labels.tenders_table.reference),
                        cols,
                        character_set,
                    ));
                }
            }
            if let Some((label, amount)) = cash_received_row(block, data, labels, locale) {
                let line = format!("{label}: {amount}");
                out.extend(escpos_text_lines(&line, cols, character_set));
            }
            if block
                .get("showChange")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                && let Some(chg) = data["sale"].get("changeDue").and_then(Value::as_f64)
                && chg > 0.0
            {
                let amt = format_receipt_amount(chg, locale, None);
                out.extend(escpos_text_lines(
                    &format!("{:<8} {amt:>10}", labels.tenders_table.change),
                    cols,
                    character_set,
                ));
            }
        }
        "qr" => {
            let resolved = safe_resolved_scanner(
                block.get("source").and_then(Value::as_str).unwrap_or(""),
                data,
                locale,
            );
            out.extend_from_slice(&escpos_align(Some("center")));
            if let Some(qr) = encode_qr_escpos(&resolved, cols <= 32) {
                out.extend(qr);
            } else if !resolved.is_empty() {
                out.extend(escpos_bytes_from_str(
                    &format!("[QR: {resolved}]"),
                    character_set,
                ));
            }
            out.push(LF);
            out.extend_from_slice(&escpos_align(Some("left")));
        }
        "separator" => {
            let ch = block.get("char").and_then(Value::as_str).unwrap_or("-");
            out.extend_from_slice(&escpos_align(Some("left")));
            out.extend(escpos_bytes_from_str(&ch.repeat(cols), character_set));
            out.push(LF);
        }
        "barcode128" => {
            let resolved = safe_resolved_scanner(
                block.get("source").and_then(Value::as_str).unwrap_or(""),
                data,
                locale,
            );
            let h_dots = ((block
                .get("heightMm")
                .and_then(Value::as_f64)
                .unwrap_or(12.0))
                * 8.0)
                .round()
                .clamp(1.0, 255.0) as u8;
            let max_dots = if cols <= 32 { 384 } else { 576 };
            out.extend_from_slice(&escpos_align(Some("center")));
            if let Some(bc) = encode_code128_escpos(&resolved, h_dots, max_dots) {
                out.extend(bc);
            } else if !resolved.is_empty() {
                out.extend(escpos_bytes_from_str(
                    &format!("[BC: {resolved}]"),
                    character_set,
                ));
            }
            out.push(LF);
            out.extend_from_slice(&escpos_align(Some("left")));
        }
        "appFooter" => {
            if block.get("show").and_then(Value::as_bool) != Some(false) {
                out.extend_from_slice(&escpos_align(
                    block
                        .get("align")
                        .and_then(Value::as_str)
                        .or(Some("center")),
                ));
                for line in [APP_NAME, APP_URL, APP_SUPPORT] {
                    out.extend(escpos_bytes_from_str(line, character_set));
                    out.push(LF);
                }
            }
        }
        "wordmark" => {
            if block.get("show").and_then(Value::as_bool) != Some(false) {
                out.extend_from_slice(&escpos_align(
                    block
                        .get("align")
                        .and_then(Value::as_str)
                        .or(Some("center")),
                ));
                out.extend_from_slice(&[ESC, 0x45, 0x01]);
                out.extend(escpos_bytes_from_str(
                    &APP_NAME.to_lowercase(),
                    character_set,
                ));
                out.extend_from_slice(&[ESC, 0x45, 0x00, LF]);
                out.extend(escpos_bytes_from_str(WORDMARK_TAGLINE, character_set));
                out.push(LF);
            }
        }
        "metaTable" => {
            out.extend_from_slice(&escpos_align(Some("left")));
            for row in block
                .get("rows")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[])
            {
                let rv = evaluate_template(
                    row.get("value").and_then(Value::as_str).unwrap_or(""),
                    data,
                    locale,
                );
                if rv.is_empty() {
                    continue;
                }
                let rk = evaluate_template(
                    row.get("key").and_then(Value::as_str).unwrap_or(""),
                    data,
                    locale,
                );
                let gap = cols
                    .saturating_sub(rk.chars().count() + rv.chars().count())
                    .max(1);
                let line = format!("{rk}{}{rv}", " ".repeat(gap));
                if line.chars().count() <= cols {
                    out.extend(escpos_bytes_from_str(&line, character_set));
                    out.push(LF);
                } else {
                    out.extend(escpos_text_lines(
                        &format!("{rk}: {rv}"),
                        cols,
                        character_set,
                    ));
                }
            }
        }
        _ => {}
    }
    out
}

fn render_fiscal_evidence_escpos(
    data: &Value,
    cols: usize,
    character_set: Option<&str>,
    rendered_qr_payloads: &std::collections::HashSet<String>,
) -> Vec<u8> {
    let docs = fiscal_documents_from_data(data);
    if docs.is_empty() {
        return Vec::new();
    }
    let mut emitted_qr = rendered_qr_payloads.clone();
    let mut out = escpos_align(Some("left")).to_vec();
    for doc in docs {
        let lbls = &doc["evidenceLabels"];
        out.extend(escpos_bytes_from_str(&"-".repeat(24), character_set));
        out.push(LF);
        for (lkey, dkey, fallback) in [
            ("document", "documentNumber", "Document"),
            ("status", "statusLabel", "Status"),
            ("maturity", "maturityLabel", "Maturity"),
            ("resolution", "resolution", "Resolution"),
            ("dueDate", "creditDueDate", "Due date"),
            ("identifier", "cufe", "Fiscal identifier"),
        ] {
            if let Some(val) = doc.get(dkey).and_then(Value::as_str)
                && !val.is_empty()
            {
                let lbl = lbls
                    .get(lkey)
                    .and_then(Value::as_str)
                    .or_else(|| {
                        if lkey == "identifier" {
                            doc.get("identifierLabel").and_then(Value::as_str)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(fallback);
                out.extend(escpos_text_lines(
                    &format!("{lbl}: {val}"),
                    cols,
                    character_set,
                ));
            }
        }
        if let Some(notice) = doc.get("nonCertifiedNotice").and_then(Value::as_str)
            && !notice.is_empty()
        {
            out.extend_from_slice(&[ESC, 0x45, 0x01]);
            out.extend(escpos_text_lines(notice, cols, character_set));
            out.extend_from_slice(&[ESC, 0x45, 0x00]);
        } else {
            let qr = claim_fiscal_appendix_qr(doc, &mut emitted_qr);
            out.extend_from_slice(&escpos_align(Some("center")));
            if let Some(qr) = qr {
                if let Some(qr_bytes) = encode_qr_escpos(&qr, cols <= 32) {
                    out.extend(qr_bytes);
                } else {
                    out.extend(escpos_bytes_from_str(&format!("[QR: {qr}]"), character_set));
                }
                out.push(LF);
            }
            if let Some(legend) = doc.get("verificationLegend").and_then(Value::as_str)
                && !legend.is_empty()
            {
                out.extend(escpos_text_lines(legend, cols, character_set));
            }
            out.extend_from_slice(&escpos_align(Some("left")));
        }
    }
    out
}

pub fn render_receipt_preview(
    layout: &Value,
    kind: &str,
    locale: &ResolvedLocale,
    labels: &ReceiptRenderLabels,
) -> ReceiptRenderResult {
    let data = build_preview_data(kind, locale);
    render_receipt(layout, &data, locale, labels, false)
}

pub fn encode_qr_escpos_bytes(source: &str, narrow_58mm: bool) -> Option<Vec<u8>> {
    encode_qr_escpos(source, narrow_58mm)
}

pub fn safe_scanner_url(raw: &str) -> String {
    safe_scanner_value(raw)
}

pub fn format_receipt_amount_for_locale(amount: f64, locale: &ResolvedLocale) -> String {
    format_receipt_amount(amount, Some(locale), None)
}

pub fn receipt_labels_for_language(lang: &str) -> ReceiptRenderLabels {
    if lang.eq_ignore_ascii_case("es") {
        ReceiptRenderLabels {
            document_title: "Recibo".to_string(),
            item_columns: ReceiptItemColumnLabels {
                name: "Ítem".to_string(),
                qty: "Cant.".to_string(),
                unit_price: "Precio".to_string(),
                tax_percent: "Imp. %".to_string(),
                discount: "Descuento".to_string(),
                total: "Total".to_string(),
            },
            totals_lines: ReceiptTotalsLineLabels {
                subtotal: "Subtotal".to_string(),
                discount: "Descuento".to_string(),
                tax_total: "Impuesto".to_string(),
                tax_iva: "IVA".to_string(),
                tax_inc: "INC".to_string(),
                tip: "Propina".to_string(),
                service_charge: "Servicio".to_string(),
                rounding: Some("Redondeo".to_string()),
                grand_total: "Total".to_string(),
            },
            tenders_table: ReceiptTendersTableLabels {
                method: "Método".to_string(),
                reference: "Referencia".to_string(),
                amount: "Monto".to_string(),
                change: "Cambio".to_string(),
                received: Some("Efectivo recibido".to_string()),
                points: "pts".to_string(),
                methods: ReceiptTenderMethodLabels {
                    cash: "Efectivo".to_string(),
                    card: "Tarjeta".to_string(),
                    transfer: "Transferencia".to_string(),
                    credit: "Crédito".to_string(),
                    loyalty: "Puntos".to_string(),
                    store_credit: "Crédito de tienda".to_string(),
                    other: "Otro".to_string(),
                },
            },
        }
    } else {
        ReceiptRenderLabels {
            document_title: "Receipt".to_string(),
            item_columns: ReceiptItemColumnLabels {
                name: "Item".to_string(),
                qty: "Qty".to_string(),
                unit_price: "Price".to_string(),
                tax_percent: "Tax %".to_string(),
                discount: "Discount".to_string(),
                total: "Total".to_string(),
            },
            totals_lines: ReceiptTotalsLineLabels {
                subtotal: "Subtotal".to_string(),
                discount: "Discount".to_string(),
                tax_total: "Tax".to_string(),
                tax_iva: "IVA".to_string(),
                tax_inc: "INC".to_string(),
                tip: "Tip".to_string(),
                service_charge: "Service".to_string(),
                rounding: Some("Rounding".to_string()),
                grand_total: "Total".to_string(),
            },
            tenders_table: ReceiptTendersTableLabels {
                method: "Method".to_string(),
                reference: "Reference".to_string(),
                amount: "Amount".to_string(),
                change: "Change".to_string(),
                received: Some("Cash received".to_string()),
                points: "pts".to_string(),
                methods: ReceiptTenderMethodLabels {
                    cash: "Cash".to_string(),
                    card: "Card".to_string(),
                    transfer: "Transfer".to_string(),
                    credit: "Credit".to_string(),
                    loyalty: "Loyalty points".to_string(),
                    store_credit: "Store credit".to_string(),
                    other: "Other".to_string(),
                },
            },
        }
    }
}

pub fn render_receipt(
    layout: &Value,
    data: &Value,
    locale: &ResolvedLocale,
    labels: &ReceiptRenderLabels,
    kick_drawer: bool,
) -> ReceiptRenderResult {
    render_receipt_with_charset(layout, data, locale, labels, kick_drawer, None)
}

pub fn render_receipt_with_charset(
    layout: &Value,
    data: &Value,
    locale: &ResolvedLocale,
    labels: &ReceiptRenderLabels,
    kick_drawer: bool,
    character_set: Option<&str>,
) -> ReceiptRenderResult {
    let paper_width = layout
        .get("paperWidth")
        .and_then(Value::as_str)
        .unwrap_or("80mm");
    let width_css = match paper_width {
        "58mm" => "48mm",
        "80mm" => "72mm",
        "letter" => "8.5in",
        "a4" => "210mm",
        _ => "72mm",
    };
    let is_thermal = matches!(paper_width, "58mm" | "80mm");
    let is_80mm = paper_width == "80mm";
    let cols = match paper_width {
        "58mm" => 32,
        "80mm" => 48,
        "letter" | "a4" => 80,
        _ => 48,
    };

    let blocks = layout
        .get("blocks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let rendered_qr = collect_rendered_qr_payloads(blocks, data, Some(locale));

    let mut html_parts = Vec::with_capacity(blocks.len() + 1);
    let mut escpos = vec![ESC, 0x40];
    if let Some(cs) = character_set {
        escpos.extend_from_slice(&[ESC, 0x74, charset_code(cs)]);
    }
    for b in blocks {
        html_parts.push(render_block_html(b, data, labels, Some(locale)));
        escpos.extend(render_block_escpos(
            b,
            data,
            cols,
            labels,
            Some(locale),
            character_set,
        ));
    }
    html_parts.push(render_fiscal_evidence_html(data, &rendered_qr));
    escpos.extend(render_fiscal_evidence_escpos(
        data,
        cols,
        character_set,
        &rendered_qr,
    ));
    escpos.extend_from_slice(&[LF, LF, LF]);
    if kick_drawer {
        escpos.extend_from_slice(&[ESC, 0x70, 0x00, 0x19, 0xfa]);
    }
    escpos.extend_from_slice(&[GS, 0x56, 0x00]);

    let body = html_parts.join("\n");
    let dot_size = if is_80mm { "8px" } else { "6px" };
    let wordmark_size = if is_80mm { "28px" } else { "22px" };
    let body_cls = if is_thermal { " class=\"thermal\"" } else { "" };
    let html = format!(
        "<!DOCTYPE html>\n<html lang=\"{}\"><head><meta charset=\"utf-8\" /><title>{}</title><style>\n\
         body{{--receipt-text-width:calc({width_css} - 16px);margin:0;padding:8px;box-sizing:border-box;font-family:{PRINT_MONO_FACE};font-size:{PRINT_BODY_SIZE};line-height:1.35;color:{PRINT_INK};background:{PRINT_PAPER};width:{width_css};max-width:100%;font-variant-numeric:tabular-nums;overflow-wrap:anywhere;}}\n\
         .block{{margin-bottom:6px;}}\n\
         .align-left{{text-align:left;}}.align-center{{text-align:center;}}.align-right{{text-align:right;}}\n\
         .style-title{{font-size:13pt;font-weight:700;letter-spacing:0.04em;text-transform:uppercase;}}\n\
         .style-subtitle{{font-size:{PRINT_BODY_SIZE};font-weight:700;}}\n\
         .style-muted{{color:{PRINT_INK};font-size:{PRINT_MIN_SIZE};}}\n\
         .style-monospace{{font-family:{PRINT_MONO_FACE};}}\n\
         .bold{{font-weight:700;}}\n\
         table{{width:100%;border-collapse:collapse;font-variant-numeric:tabular-nums;}}\n\
         td,th{{padding:2px 0;vertical-align:top;}}\n\
         .item-cell-label,.tender-cell-label{{display:none;}}\n\
         .thermal .block-items thead,.thermal .block-tenders thead{{display:none;}}\n\
         .thermal .block-items table,.thermal .block-items tbody,.thermal .block-items tr,.thermal .block-items td,.thermal .block-tenders table,.thermal .block-tenders tbody,.thermal .block-tenders tr,.thermal .block-tenders td{{display:block;width:100%;box-sizing:border-box;}}\n\
         .thermal .block-items .item-row{{margin-bottom:6px;break-inside:avoid;}}\n\
         .thermal .block-items td:not(.col-name){{display:flex;flex-wrap:wrap;justify-content:space-between;column-gap:8px;text-align:left;}}\n\
         .thermal .block-items .item-cell-label{{display:inline;min-width:0;flex:0 0 auto;max-width:100%;}}\n\
         .thermal .block-items .col-name .item-cell-label{{display:none;}}\n\
         .thermal .block-items .col-name{{font-weight:700;}}\n\
         .thermal .block-items .item-cell-value{{min-width:0;text-align:right;flex:0 0 auto;max-width:100%;margin-left:auto;}}\n\
         .thermal .block-items .col-name .item-cell-value{{text-align:left;}}\n\
         .thermal .block-totals tr{{display:flex;flex-wrap:wrap;justify-content:space-between;column-gap:8px;}}\n\
         .thermal .block-totals td{{display:block;max-width:100%;box-sizing:border-box;flex:0 0 auto;}}\n\
         .thermal .block-totals .totals-value{{margin-left:auto;}}\n\
         .thermal .block-totals tr.grand-total{{border-top:1px solid {PRINT_INK};border-bottom:1px solid {PRINT_INK};padding:4px 0;}}\n\
         .thermal .block-totals tr.grand-total td{{border:0;padding-top:0;padding-bottom:0;}}\n\
         .thermal .block-tenders tr{{margin-bottom:6px;break-inside:avoid;}}\n\
         .thermal .block-tenders .tender-amount{{font-weight:700;}}\n\
         .thermal .block-tenders .tender-cell-label{{display:inline;}}\n\
         .thermal .block-tenders td:empty{{display:none;}}\n\
         .col-qty,.col-unitPrice,.col-taxPercent,.col-discount,.col-total,.totals-value,.tender-amount{{text-align:right;font-variant-numeric:tabular-nums;}}\n\
         .block-totals td{{padding-top:1px;padding-bottom:1px;}}\n\
         .block-totals tr.grand-total td{{border-top:1px solid {PRINT_INK};border-bottom:1px solid {PRINT_INK};font-size:{PRINT_TOTAL_SIZE};font-weight:700;padding-top:4px;padding-bottom:4px;letter-spacing:0.02em;}}\n\
         .thermal .block-totals tr.grand-total .totals-value{{letter-spacing:0;font-size:clamp({PRINT_MIN_SIZE},calc(var(--receipt-text-width) / (var(--receipt-amount-characters) * 0.65)),{PRINT_TOTAL_SIZE});}}\n\
         .block-separator{{font-family:{PRINT_MONO_FACE};letter-spacing:0;white-space:nowrap;overflow:hidden;}}\n\
         .qr-svg{{display:inline-block;max-width:100%;height:auto!important;aspect-ratio:1;line-height:0;background:{PRINT_PAPER};color:{PRINT_INK};}}\n\
         .qr-svg svg{{width:100%;height:100%;display:block;shape-rendering:crispEdges;}}\n\
         .qr-placeholder{{display:inline-block;position:relative;width:78px;height:78px;border:4px solid {PRINT_PAPER};outline:1px solid {PRINT_INK};background:{PRINT_PAPER};}}\n\
         .qr-placeholder-empty{{background:{PRINT_PAPER};}}\n\
         .qr-module{{position:absolute;width:6px;height:6px;background:{PRINT_INK};}}\n\
         .qr-finder{{position:absolute;width:18px;height:18px;background:{PRINT_PAPER};border:4px solid {PRINT_INK};box-sizing:border-box;}}\n\
         .qr-finder-tl{{top:4px;left:4px;}}.qr-finder-tr{{top:4px;right:4px;}}.qr-finder-bl{{bottom:4px;left:4px;}}\n\
         .barcode-svg{{display:block;width:100%;line-height:0;background:{PRINT_PAPER};color:{PRINT_INK};}}\n\
         .barcode-svg svg{{display:block;width:100%;height:100%;shape-rendering:crispEdges;}}\n\
         .barcode-placeholder{{display:inline-flex;align-items:center;justify-content:center;max-width:100%;border:1px dashed {PRINT_INK};padding:4px;box-sizing:border-box;font-family:{PRINT_MONO_FACE};font-size:{PRINT_MIN_SIZE};overflow-wrap:anywhere;}}\n\
         .block-logo img{{max-width:100%;image-rendering:pixelated;}}.block-logo-empty{{min-height:8px;}}\n\
         .block-fiscal-evidence{{margin-top:8px;padding-top:8px;border-top:1px dashed {PRINT_INK};font-size:{PRINT_MIN_SIZE};}}\n\
         .fiscal-evidence-row{{display:flex;flex-wrap:wrap;justify-content:space-between;column-gap:8px;margin-bottom:3px;}}\n\
         .fiscal-evidence-identifier{{display:grid;gap:2px;margin-top:5px;}}\n\
         .fiscal-evidence-identifier code{{font-family:{PRINT_MONO_FACE};font-size:9px;overflow-wrap:anywhere;}}\n\
         .fiscal-evidence-notice{{margin:7px 0 0;padding:6px;border:1px solid {PRINT_INK};font-weight:700;}}\n\
         .block-wordmark{{padding-bottom:8px;border-bottom:1px solid {PRINT_INK};margin-bottom:8px;}}\n\
         .wordmark{{font-family:{PRINT_BRAND_FACE};font-weight:400;font-size:{wordmark_size};letter-spacing:0;text-transform:lowercase;line-height:1;display:inline-block;}}\n\
         .wordmark b{{font-weight:700;}}\n\
         .wordmark-dot{{display:inline-block;width:{dot_size};height:{dot_size};background:{PRINT_INK};margin-left:4px;vertical-align:middle;}}\n\
         .wordmark-tagline{{font-family:{PRINT_BRAND_FACE};font-size:{PRINT_MIN_SIZE};font-weight:700;letter-spacing:0;margin-top:4px;}}\n\
         .block-meta .meta-grid{{display:grid;grid-template-columns:auto 1fr;column-gap:8px;row-gap:2px;margin:0;font-size:{PRINT_MIN_SIZE};}}\n\
         .thermal .block-meta .meta-grid{{grid-template-columns:minmax(0,1fr) minmax(0,1fr);}}\n\
         .block-meta .meta-key{{font-weight:700;}}.block-meta .meta-value{{min-width:0;margin:0;text-align:right;font-variant-numeric:tabular-nums;}}\n\
         @media print{{body{{--receipt-text-width:{width_css};padding:0;margin:0 auto;}} .block{{break-inside:avoid;}}.block-items,.block-tenders{{break-inside:auto;}}}}\n\
         </style></head><body{body_cls}>{body}</body></html>",
        escape_html(&locale.locale),
        escape_html(&labels.document_title),
    );
    ReceiptRenderResult { html, escpos }
}

pub fn render_receipt_plain_text(
    layout: &Value,
    data: &Value,
    locale: &ResolvedLocale,
    labels: &ReceiptRenderLabels,
) -> String {
    let blocks = layout
        .get("blocks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut rendered_qr = collect_rendered_qr_payloads(blocks, data, Some(locale));

    let mut lines: Vec<String> = Vec::new();
    for block in blocks {
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "text" => {
                let text = evaluate_template(
                    block.get("value").and_then(Value::as_str).unwrap_or(""),
                    data,
                    Some(locale),
                );
                lines.push(text);
            }
            "logo" => {}
            "itemsTable" => {
                let cols: Vec<String> = block
                    .get("columns")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(ToString::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                if block.get("showHeader").and_then(Value::as_bool) != Some(false) {
                    let header = cols
                        .iter()
                        .map(|c| item_col_label(c, labels))
                        .collect::<Vec<_>>()
                        .join(" | ");
                    lines.push(header);
                }
                if let Some(items) = data["sale"]["items"].as_array() {
                    for item in items {
                        let row = cols
                            .iter()
                            .map(|c| format_item_cell(c, item, Some(locale)))
                            .collect::<Vec<_>>()
                            .join(" | ");
                        lines.push(row);
                        lines.extend(promotion_lines(item, Some(locale)));
                    }
                }
            }
            "totalsBlock" => {
                let show: Vec<String> = block
                    .get("show")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|v| v.as_str().map(ToString::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                for (label, val, _) in totals_rows_for(&show, data, labels) {
                    lines.push(format!(
                        "{label}: {}",
                        format_receipt_amount(val, Some(locale), None)
                    ));
                }
            }
            "tendersTable" => {
                if let Some(tenders) = data["sale"]["tenders"].as_array() {
                    for tender in tenders {
                        let method = tender
                            .get("method")
                            .and_then(Value::as_str)
                            .unwrap_or("other");
                        let amount = tender.get("amount").and_then(Value::as_f64).unwrap_or(0.0);
                        let mut parts = vec![tender_method_label(method, labels).to_string()];
                        if let Some(pts) = tender_points(tender) {
                            parts.push(format!("{pts} {}", labels.tenders_table.points));
                        }
                        if let Some(r) = tender.get("reference").and_then(Value::as_str)
                            && !r.is_empty()
                        {
                            parts.push(r.to_string());
                        }
                        parts.push(format_receipt_amount(amount, Some(locale), None));
                        lines.push(parts.join(" | "));
                    }
                }
                if let Some((label, amount)) = cash_received_row(block, data, labels, Some(locale))
                {
                    lines.push(format!("{label}: {amount}"));
                }
                if block.get("showChange").and_then(Value::as_bool) == Some(true)
                    && let Some(change) = data["sale"]["changeDue"].as_f64()
                    && change > 0.0
                {
                    lines.push(format!(
                        "{}: {}",
                        labels.tenders_table.change,
                        format_receipt_amount(change, Some(locale), None)
                    ));
                }
            }
            "qr" | "barcode128" => {
                let src = safe_resolved_scanner(
                    block.get("source").and_then(Value::as_str).unwrap_or(""),
                    data,
                    Some(locale),
                );
                if !src.is_empty() {
                    lines.push(src);
                }
            }
            "separator" => {
                let ch = block.get("char").and_then(Value::as_str).unwrap_or("-");
                lines.push(ch.repeat(32));
            }
            "appFooter" => {
                if block.get("show").and_then(Value::as_bool) != Some(false) {
                    lines.push(APP_NAME.to_string());
                    lines.push(APP_URL.to_string());
                    lines.push(APP_SUPPORT.to_string());
                }
            }
            "wordmark" => {
                if block.get("show").and_then(Value::as_bool) != Some(false) {
                    lines.push(APP_NAME.to_lowercase());
                    lines.push(WORDMARK_TAGLINE.to_string());
                }
            }
            "metaTable" => {
                if let Some(rows) = block.get("rows").and_then(Value::as_array) {
                    for row in rows {
                        let val = evaluate_template(
                            row.get("value").and_then(Value::as_str).unwrap_or(""),
                            data,
                            Some(locale),
                        );
                        if !val.is_empty() {
                            let key = evaluate_template(
                                row.get("key").and_then(Value::as_str).unwrap_or(""),
                                data,
                                Some(locale),
                            );
                            lines.push(format!("{key}: {val}"));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    let fiscal_docs = fiscal_documents_from_data(data);
    for doc in fiscal_docs {
        let lbls = &doc["evidenceLabels"];
        lines.push("------------------------".to_string());
        for (lkey, dkey, fallback) in [
            ("document", "documentNumber", "Document"),
            ("status", "statusLabel", "Status"),
            ("maturity", "maturityLabel", "Maturity"),
            ("resolution", "resolution", "Resolution"),
            ("dueDate", "creditDueDate", "Due date"),
            ("identifier", "cufe", "Fiscal identifier"),
        ] {
            if let Some(val) = doc.get(dkey).and_then(Value::as_str)
                && !val.is_empty()
            {
                let lbl = lbls
                    .get(lkey)
                    .and_then(Value::as_str)
                    .or_else(|| {
                        if lkey == "identifier" {
                            doc.get("identifierLabel").and_then(Value::as_str)
                        } else {
                            None
                        }
                    })
                    .unwrap_or(fallback);
                lines.push(format!("{lbl}: {val}"));
            }
        }
        if let Some(notice) = doc.get("nonCertifiedNotice").and_then(Value::as_str)
            && !notice.is_empty()
        {
            lines.push(notice.to_string());
        }
        if let Some(qr) = claim_fiscal_appendix_qr(doc, &mut rendered_qr) {
            lines.push(qr);
        }
        if let Some(legend) = doc.get("verificationLegend").and_then(Value::as_str)
            && !legend.is_empty()
        {
            lines.push(legend.to_string());
        }
    }

    lines
        .into_iter()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};

    use super::*;

    #[test]
    fn computed_numbers_print_like_js() {
        let data = json!({ "sale": { "count": 3 } });
        for (template, expected) in [
            ("{{round(2.6)}}", "3"),
            ("{{sum(1, 2)}}", "3"),
            ("{{sum(0.5, 1)}}", "1.5"),
            ("{{concat(\"x\", abs(4))}}", "x4"),
            ("{{sale.count}}", "3"),
        ] {
            assert_eq!(
                evaluate_template(template, &data, None),
                expected,
                "{template}"
            );
        }
    }

    #[test]
    fn plain_amounts_round_like_js_to_fixed() {
        for (value, expected) in [
            (0.125, "0.13"),
            (-0.125, "-0.13"),
            (0.375, "0.38"),
            (0.625, "0.63"),
            // Not exact halves in binary: these sit just below or above one.
            (1.005, "1.00"),
            (1.255, "1.25"),
            (8.345, "8.35"),
            (1234.565, "1234.57"),
            (-0.001, "-0.00"),
            (-0.0, "0.00"),
            (2.5, "2.50"),
        ] {
            assert_eq!(format_number(value), expected, "{value}");
            assert_eq!(format_receipt_amount(value, None, None), expected);
        }
        for (value, decimals, expected) in [(2.5, 0, "3"), (0.5, 0, "1"), (0.0625, 3, "0.063")] {
            assert_eq!(format_receipt_amount(value, None, Some(decimals)), expected);
        }
    }

    // Expected values come from Node 26 Intl.NumberFormat.
    #[test]
    fn money_follows_the_resolved_locale_and_currency() {
        for (country, tag, currency, decimals, amount, expected) in [
            ("CO", "es-CO", "COP", 0, 1234.5, "$\u{a0}1.235"),
            ("CO", "es-CO", "USD", 2, 1234.5, "US$\u{a0}1.234,50"),
            ("CO", "es-CO", "USD", 2, -1234.5, "-US$\u{a0}1.234,50"),
            ("CL", "es-CL", "USD", 2, 1234.5, "US$1.234,50"),
            ("CR", "es-CR", "USD", 2, 1234.5, "USD\u{a0}1\u{a0}234,50"),
            ("CR", "es-CR", "CRC", 2, -1234.5, "-₡1\u{a0}234,50"),
            ("EC", "es-EC", "USD", 2, -1234.5, "$-1.234,50"),
            ("EC", "en-US", "USD", 2, 1234.5, "$1,234.50"),
            ("CO", "en-US", "COP", 0, 1234.5, "COP\u{a0}1,235"),
            // No settings row: the US fallback with the tenant's currency.
            ("US", "en-US", "COP", 0, -1234.5, "-COP\u{a0}1,235"),
            ("CO", "es", "COP", 0, 1234.5, "1235\u{a0}COP"),
            ("CO", "es", "COP", 0, 12345.5, "12.346\u{a0}COP"),
            ("BR", "pt-BR", "BRL", 2, 1234567.5, "R$\u{a0}1.234.567,50"),
            ("BR", "pt-PT", "USD", 2, 1234.5, "1234,50\u{a0}US$"),
            ("US", "fr-FR", "USD", 2, 1234.5, "1\u{202f}234,50\u{a0}$US"),
            ("US", "en-IN", "USD", 2, 1234567.5, "$12,34,567.50"),
            (
                "US",
                "ar-EG",
                "USD",
                2,
                -1234.5,
                "\u{61c}-\u{200f}١٬٢٣٤٫٥٠\u{a0}US$",
            ),
            // Tags the settings accept that name another locale.
            ("CO", "es-co", "COP", 0, 1234.5, "$\u{a0}1.235"),
            ("CO", "es-170", "COP", 0, 1234.5, "$\u{a0}1.235"),
            ("CO", "es-Latn", "COP", 0, 1234.5, "1235\u{a0}COP"),
            ("CO", "xx", "COP", 0, 1234.5, "COP\u{a0}1,235"),
            // Outside the currency catalog: the ISO code in the locale's own layout.
            ("CO", "es-CO", "EUR", 2, 1234.5, "EUR\u{a0}1.234,50"),
            ("CO", "es-ES", "XAF", 2, 1234.5, "1234,50\u{a0}XAF"),
        ] {
            let locale = ResolvedLocale {
                locale: tag.to_string(),
                country_code: country.to_string(),
                currency: currency.to_string(),
                display_decimals: decimals,
                ..crate::locale::fallback_locale()
            };
            assert_eq!(
                format_receipt_amount(amount, Some(&locale), None),
                expected,
                "{tag} {currency}"
            );
        }
    }

    #[test]
    fn dates_parse_and_print_like_js_local_time() {
        let instant = "2026-04-22T20:30:15Z".parse::<DateTime<Utc>>().unwrap();
        let midnight = "2026-04-22T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let local = |at: DateTime<Utc>| {
            at.with_timezone(&Local)
                .format("%Y-%m-%d %H:%M:%S")
                .to_string()
        };
        let data = json!({ "sale": { "ms": instant.timestamp_millis(), "bad": "nope" } });
        for (value, expected) in [
            ("\"2026-04-22T15:30:15-05:00\"", local(instant)),
            ("sale.ms", local(instant)),
            (
                "\"2026-04-22T20:30Z\"",
                local(instant - Duration::seconds(15)),
            ),
            (
                "\"2026-04-22T15:30-05:00\"",
                local(instant - Duration::seconds(15)),
            ),
            (
                "\"2026-04-22 15:30-0500\"",
                local(instant - Duration::seconds(15)),
            ),
            ("\"2026-04-22T15:30:15-0500\"", local(instant)),
            ("\"2026-04-22\"", local(midnight)),
            // Without an offset JS reads local time.
            ("\"2026-04-22 08:05:09\"", "2026-04-22 08:05:09".to_string()),
            ("\"2026-04-22T08:05\"", "2026-04-22 08:05:00".to_string()),
            ("sale.bad", String::new()),
        ] {
            let template = format!("{{{{date({value}, \"yyyy-MM-dd HH:mm:ss\")}}}}");
            assert_eq!(
                evaluate_template(&template, &data, None),
                expected,
                "{value}"
            );
        }
    }

    #[test]
    fn qr_svg_and_dynamic_escpos_module_size() {
        let short = "https://catalogo-vpfe.dian.gov.co/document/searchqr?documentkey=abc";
        let svg = encode_qr_svg(short, 78).expect("real QR SVG");
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
        assert!(svg.contains("<path d=\"M"));
        assert!(encode_qr_svg("   ", 78).is_none());

        assert_eq!(escpos_qr_module_size(short, false), 6);
        assert_eq!(escpos_qr_module_size(short, true), 5);

        let long_payload = "https://catalogo-vpfe.dian.gov.co/document/searchqr?documentkey="
            .to_string()
            + &"a".repeat(480);
        let mod_58 = escpos_qr_module_size(&long_payload, true);
        let mod_80 = escpos_qr_module_size(&long_payload, false);
        assert!(mod_58 < 5, "expected shrunk 58mm module size, got {mod_58}");
        assert!(
            mod_80 <= 6,
            "expected fitted 80mm module size, got {mod_80}"
        );
    }

    #[test]
    fn every_format_prints_promotions_points_and_cash_received() {
        let layout = json!({
            "paperWidth": "80mm",
            "blocks": [
                { "type": "itemsTable", "columns": ["name", "total"] },
                { "type": "tendersTable", "showChange": true }
            ]
        });
        let data = json!({
            "sale": {
                "items": [{
                    "name": "Coffee", "total": 90,
                    "promotions": [{ "name": "2x1 <b>", "version": 3, "discountAmount": 10 }]
                }],
                "tenders": [
                    { "method": "loyalty", "amount": 40, "points": 250 },
                    { "method": "cash", "amount": 50, "points": null }
                ],
                "cashReceived": 60,
                "changeDue": 10
            }
        });
        let locale = crate::locale::fallback_locale();
        let labels = ReceiptRenderLabels::default();
        let rendered = render_receipt(&layout, &data, &locale, &labels, false);

        // Expected markup and lines come from html-blocks.ts and escpos.ts.
        for expected in [
            "</tr><tr class=\"promotion-row\"><td class=\"promotion-note\" colspan=\"2\">2x1 &lt;b&gt; (v3) -$10.00</td></tr>",
            "<tr><td>Loyalty points (250 pts)</td>",
            "<tr><td>Cash</td>",
            "<tr class=\"received-row\"><td>Cash received</td><td></td><td class=\"tender-amount\">$60.00</td></tr><tr class=\"change-row\">",
        ] {
            assert!(
                rendered.html.contains(expected),
                "{expected}\n{}",
                rendered.html
            );
        }
        let escpos = String::from_utf8_lossy(&rendered.escpos);
        for expected in [
            "Total: $90.00\n2x1 <b> (v3) -$10.00\n",
            "Loyalty points 250pts     $40.00\n",
            "Cash               $50.00\n",
            "Cash received: $60.00\nChange       $10.00\n",
        ] {
            assert!(escpos.contains(expected), "{expected}\n{escpos}");
        }

        let mut without = data.clone();
        without["sale"]["cashReceived"] = Value::Null;
        let rendered = render_receipt(&layout, &without, &locale, &labels, false);
        assert!(!rendered.html.contains("class=\"received-row\""));
        assert!(!String::from_utf8_lossy(&rendered.escpos).contains("Cash received"));
    }

    #[test]
    fn narrow_receipt_wraps_by_word_and_never_splits_an_amount() {
        let lines = |text: &str| {
            let bytes = escpos_text_lines(text, 32, Some("cp858"));
            let text = bytes.iter().map(|b| *b as char).collect::<String>();
            text.lines().map(str::to_string).collect::<Vec<_>>()
        };
        // Expected lines come from `textLines` in escpos.ts.
        assert_eq!(
            lines("Happy hour coffee (v3) -$1,240.00"),
            ["Happy hour coffee (v3)", "-$1,240.00"]
        );
        assert_eq!(
            lines(&format!(
                "{:<14} {:>10}",
                "Loyalty points 1250pts", "$12,500.00"
            )),
            ["Loyalty points 1250pts", "$12,500.00"]
        );
        let fits = format!("{:<14} {:>10}", "Cash", "$50.00");
        assert_eq!(lines(&fits), [fits]);
        // One byte and one column per accented letter: 32 columns still fit.
        let accented = "á".repeat(25) + " $40.00";
        assert_eq!(
            lines(&accented),
            [format!("{} $40.00", "\u{a0}".repeat(25))]
        );
    }

    #[test]
    fn fiscal_appendix_emits_qr_and_legend_and_deduplicates_trimmed_qr() {
        let layout = json!({
            "paperWidth": "80mm",
            "blocks": [
                { "type": "text", "value": "{{sale.number}}" }
            ]
        });
        let qr_url = "https://catalogo-vpfe.dian.gov.co/document/searchqr?documentkey=abc123";
        let data = json!({
            "sale": { "number": "FE-1" },
            "fiscal": {
                "maturity": "certified",
                "documentNumber": "FE-1",
                "qrUrl": qr_url,
                "identifierLabel": "CUFE",
                "cufe": "deadbeef",
                "verificationLegend": "Verified with DIAN"
            }
        });
        let locale = ResolvedLocale {
            locale: "es-CO".to_string(),
            language: "es".to_string(),
            country_code: "CO".to_string(),
            currency: "COP".to_string(),
            currency_symbol: "$".to_string(),
            legal_decimals: 2,
            display_decimals: 0,
            timezone: "America/Bogota".to_string(),
            first_day_of_week: 1,
            date_format_short: "dd/MM/yyyy".to_string(),
            locale_override: None,
            currency_override: None,
            timezone_override: None,
            first_day_of_week_override: None,
            version: 1,
            ui_locale_ready: true,
            is_fallback: false,
        };
        let rendered = render_receipt(
            &layout,
            &data,
            &locale,
            &ReceiptRenderLabels::default(),
            false,
        );
        assert!(
            rendered.html.contains("fiscal-evidence-qr"),
            "html missing qr: {}",
            rendered.html
        );
        assert!(
            rendered.html.contains("fiscal-evidence-legend"),
            "html missing legend: {}",
            rendered.html
        );
        assert!(
            rendered.html.contains("CUFE"),
            "html missing identifierLabel fallback"
        );
        let esc_str = String::from_utf8_lossy(&rendered.escpos);
        assert!(
            esc_str.contains("Verified with DIAN"),
            "escpos missing verificationLegend"
        );
        assert!(
            rendered
                .escpos
                .windows(4)
                .any(|w| w == [GS, 0x28, 0x6b, 0x04]),
            "escpos missing QR command"
        );

        // Plain-text share rejects unsafe schemes and non-certified qrUrl, and trims duplicate QR
        let unsafe_data = json!({
            "sale": { "number": "FE-2" },
            "fiscal": {
                "maturity": "draft",
                "qrUrl": "javascript:alert(1)"
            }
        });
        let plain_unsafe = render_receipt_plain_text(
            &layout,
            &unsafe_data,
            &locale,
            &ReceiptRenderLabels::default(),
        );
        assert!(
            !plain_unsafe.contains("javascript:"),
            "plain text leaked unsafe scheme: {plain_unsafe}"
        );

        let dup_layout = json!({
            "paperWidth": "80mm",
            "blocks": [
                { "type": "qr", "source": format!("  {qr_url}  ") }
            ]
        });
        let plain_dup =
            render_receipt_plain_text(&dup_layout, &data, &locale, &ReceiptRenderLabels::default());
        assert_eq!(
            plain_dup.matches(qr_url).count(),
            1,
            "expected trimmed dedup in plain text: {plain_dup}"
        );
    }
}
