//! Prints money like `Intl.NumberFormat(locale, { style: 'currency' })`. The data comes from
//! `scripts/generate-rust-currency-formats.mjs`.

use std::collections::HashMap;
use std::sync::LazyLock;

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FormatTable {
    currencies: Vec<String>,
    language_aliases: HashMap<String, String>,
    region_aliases: HashMap<String, String>,
    tag_aliases: HashMap<String, String>,
    styles: Vec<LocaleStyle>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LocaleStyle {
    locales: String,
    zero: char,
    group: String,
    decimal: String,
    /// Digits needed before the last group for grouping to start: `es` prints 1234 but 12.345.
    min_group: usize,
    /// Size of the last group and of the ones before it: `en-IN` prints 12,34,567.
    sizes: [usize; 2],
    /// One per currency: `positive` or `positive|negative`, with `#` for the number.
    cells: Vec<String>,
}

static TABLE: LazyLock<FormatTable> = LazyLock::new(|| {
    serde_json::from_str(include_str!("currency_formats.json")).expect("generated currency formats")
});

static STYLES: LazyLock<HashMap<&'static str, &'static LocaleStyle>> = LazyLock::new(|| {
    let table: &'static FormatTable = &TABLE;
    let locales = |style: &'static LocaleStyle| {
        let tags = style.locales.split(' ');
        tags.map(move |tag| (tag, style))
    };
    table.styles.iter().flat_map(locales).collect()
});

/// Finds the locale `Intl` resolves the tag to. An unknown language prints as `en-US`; Node
/// would use the host's own locale there.
fn locale_style(tag: &str) -> &'static LocaleStyle {
    let tag = if tag.is_ascii() { tag } else { "en-US" };
    let (language, subtag) = tag.split_once('-').unwrap_or((tag, ""));
    let subtag = match subtag.len() {
        4 => subtag[..1].to_ascii_uppercase() + &subtag[1..].to_ascii_lowercase(),
        _ => subtag.to_ascii_uppercase(),
    };
    let renamed = TABLE
        .language_aliases
        .get(language)
        .map_or(language, String::as_str);
    if subtag.is_empty() {
        return STYLES
            .get(renamed)
            .copied()
            .unwrap_or_else(|| STYLES["en-US"]);
    }
    let tag = format!("{language}-{subtag}");
    let base = match renamed.rsplit_once('-') {
        Some((base, region)) if region.len() == 2 => base,
        _ => renamed,
    };
    let region = TABLE.region_aliases.get(&subtag).unwrap_or(&subtag);
    TABLE
        .tag_aliases
        .get(&tag)
        .and_then(|locale| STYLES.get(locale.as_str()))
        .or_else(|| STYLES.get(tag.as_str()))
        .or_else(|| STYLES.get(format!("{base}-{region}").as_str()))
        .or_else(|| STYLES.get(base))
        .copied()
        .unwrap_or_else(|| STYLES["en-US"])
}

pub(crate) struct CurrencyStyle {
    numbers: &'static LocaleStyle,
    positive: String,
    negative: String,
}

pub(crate) fn currency_style(locale: &str, currency: &str) -> CurrencyStyle {
    let numbers = locale_style(locale);
    let mut cells = TABLE.currencies.iter().zip(&numbers.cells);
    let cell = match cells.clone().find(|(code, _)| *code == currency) {
        Some((_, cell)) => cell.clone(),
        // Outside the catalog: the ISO code, placed where the locale puts other codes.
        None => cells
            .find(|(code, cell)| cell.contains(code.as_str()))
            .map_or_else(
                || format!("{currency}\u{a0}#"),
                |(code, cell)| cell.replace(code.as_str(), currency),
            ),
    };
    let (positive, negative) = match cell.split_once('|') {
        Some((positive, negative)) => (positive.to_string(), negative.to_string()),
        None => (cell.clone(), format!("-{cell}")),
    };
    CurrencyStyle {
        numbers,
        positive,
        negative,
    }
}

impl CurrencyStyle {
    /// Writes the ISO code in place of a symbol the output cannot print.
    pub(crate) fn spell_code(mut self, currency: &str) -> Self {
        self.positive = format!("{currency}\u{a0}#");
        self.negative = format!("-{currency}\u{a0}#");
        self
    }

    pub(crate) fn format(&self, amount: f64, decimals: usize) -> String {
        let mut abs = amount.abs();
        if decimals <= 6 {
            // `Intl` rounds halves away from zero; `format!` rounds an exact half to even.
            let factor = 10_f64.powi(decimals as i32);
            abs = (abs * factor * (1.0 + f64::EPSILON)).round() / factor;
        }
        let fixed = format!("{abs:.decimals$}");
        let (int_part, frac_part) = fixed.split_once('.').unwrap_or((&fixed, ""));
        let LocaleStyle {
            zero,
            group,
            decimal,
            min_group,
            sizes: [last, rest],
            ..
        } = self.numbers;
        let digit = |ch: char| {
            let offset = ch.to_digit(10).unwrap_or(0);
            char::from_u32(*zero as u32 + offset).unwrap_or(ch)
        };
        let grouped = int_part.len() >= last + min_group;
        let mut number = String::new();
        for (idx, ch) in int_part.chars().enumerate() {
            let left = int_part.len() - idx;
            if grouped && idx > 0 && left >= *last && (left - last).is_multiple_of(*rest) {
                number.push_str(group);
            }
            number.push(digit(ch));
        }
        if !frac_part.is_empty() {
            number.push_str(decimal);
            number.extend(frac_part.chars().map(digit));
        }
        let pattern = if amount < 0.0 {
            &self.negative
        } else {
            &self.positive
        };
        pattern.replacen('#', &number, 1)
    }
}
