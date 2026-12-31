//! Shared monetary rounding and cash-movement sign conventions mirroring
//! `packages/shared/src/money.ts` and `services/cash-session/movements.ts`.

/// Rounds monetary values to 2 decimals half-away-from-zero, avoiding `-0.0`.
pub fn round_money(value: f64) -> f64 {
    if !value.is_finite() {
        return 0.0;
    }
    let sign = if value < 0.0 {
        -1.0
    } else if value > 0.0 {
        1.0
    } else {
        0.0
    };
    let scaled = (value.abs() + f64::EPSILON) * 100.0;
    let rounded = sign * (scaled.round() / 100.0);
    if rounded == 0.0 { 0.0 } else { rounded }
}

/// How `Intl.NumberFormat` writes a currency for the country's default locale.
pub(crate) struct CurrencyStyle {
    thousands: char,
    decimal: char,
    pub(crate) positive: String,
    pub(crate) negative: String,
}

pub(crate) fn currency_style(currency: &str, country_code: &str) -> CurrencyStyle {
    let (thousands, decimal, positive, negative) = match (currency, country_code) {
        ("USD", "EC") => ('.', ',', "$", "$-"),
        ("USD", "VE") => ('.', ',', "USD\u{a0}", "USD-"),
        ("USD", "PA") => (',', '.', "USD\u{a0}", "-USD\u{a0}"),
        ("MXN" | "USD" | "CAD" | "CUP", _) => (',', '.', "$", "-$"),
        ("COP" | "ARS" | "UYU", _) => ('.', ',', "$\u{a0}", "-$\u{a0}"),
        ("CLP", _) => ('.', ',', "$", "$-"),
        ("PYG", _) => ('.', ',', "Gs.\u{a0}", "Gs.\u{a0}-"),
        ("VES", _) => ('.', ',', "Bs.S\u{a0}", "Bs.S-"),
        ("BOB", _) => ('.', ',', "Bs\u{a0}", "-Bs\u{a0}"),
        ("EUR", _) => ('.', ',', "€\u{a0}", "-€\u{a0}"),
        ("BRL", _) => ('.', ',', "R$\u{a0}", "-R$\u{a0}"),
        ("CRC", _) => ('\u{a0}', ',', "₡", "-₡"),
        ("PEN", _) => (',', '.', "S/\u{a0}", "-S/\u{a0}"),
        ("PAB", _) => (',', '.', "B/.\u{a0}", "-B/.\u{a0}"),
        ("GTQ", _) => (',', '.', "Q\u{a0}", "-Q\u{a0}"),
        ("HNL", _) => (',', '.', "L\u{a0}", "-L\u{a0}"),
        ("NIO", _) => (',', '.', "C$", "-C$"),
        ("DOP", _) => (',', '.', "RD$", "-RD$"),
        _ => {
            let mut style = CurrencyStyle {
                thousands: ',',
                decimal: '.',
                positive: String::new(),
                negative: String::new(),
            };
            style.spell_code(currency);
            return style;
        }
    };
    CurrencyStyle {
        thousands,
        decimal,
        positive: positive.to_string(),
        negative: negative.to_string(),
    }
}

impl CurrencyStyle {
    /// Uses the ISO code where the symbol is unknown or cannot be printed.
    pub(crate) fn spell_code(&mut self, currency: &str) {
        self.positive = format!("{currency}\u{a0}");
        self.negative = format!("-{currency}\u{a0}");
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
        let mut out = if amount < 0.0 {
            self.negative.clone()
        } else {
            self.positive.clone()
        };
        for (idx, ch) in int_part.chars().enumerate() {
            if idx > 0 && (int_part.len() - idx).is_multiple_of(3) {
                out.push(self.thousands);
            }
            out.push(ch);
        }
        if !frac_part.is_empty() {
            out.push(self.decimal);
            out.push_str(frac_part);
        }
        out
    }
}

const PRICE_OVERRIDE_EPSILON: f64 = 0.005;

/// The slack absorbs IEEE-754 error at the boundary: `800 - 799.995` lands just below 0.005.
fn is_at_least_half_cent_apart(value: f64, reference: f64) -> bool {
    let tolerance = 4.0 * f64::EPSILON * value.abs().max(reference.abs()).max(1.0);
    (value - reference).abs() >= PRICE_OVERRIDE_EPSILON - tolerance
}

/// Mirrors `isUnitPriceOverride` in `packages/shared/src/price-tier.ts`.
pub(crate) fn is_unit_price_override(
    unit_price: f64,
    reference_unit_price: f64,
    retail_unit_price: f64,
) -> bool {
    is_at_least_half_cent_apart(unit_price, reference_unit_price)
        && is_at_least_half_cent_apart(unit_price, retail_unit_price)
}

pub fn payable_decimals(currency_code: Option<&str>) -> u32 {
    match currency_code.map(str::to_ascii_uppercase).as_deref() {
        Some("CLP" | "COP" | "PYG") => 0,
        _ => 2,
    }
}

pub fn default_cash_rounding_step(currency_code: Option<&str>) -> Option<i64> {
    match currency_code.map(str::to_ascii_uppercase).as_deref() {
        Some("CLP") => Some(10),
        Some("COP" | "PYG") => Some(50),
        _ => None,
    }
}

pub fn is_valid_cash_rounding_step(step: i64) -> bool {
    matches!(step, 5 | 10 | 50 | 100)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PayableTotal {
    pub total: f64,
    pub rounding_adjustment: f64,
}

/// Rounds a sale's gross total to the currency's payable unit (or explicit
/// cash-coin step for whole-unit currencies), matching `resolvePayableTotal`.
pub fn resolve_payable_total(
    gross_total: f64,
    currency_code: Option<&str>,
    rounding_step: Option<i64>,
) -> PayableTotal {
    let gross = round_money(gross_total);
    let sign = if gross < 0.0 {
        -1.0
    } else if gross > 0.0 {
        1.0
    } else {
        0.0
    };
    if let Some(step) = rounding_step
        && step > 0
        && default_cash_rounding_step(currency_code).is_some()
    {
        let step_f = step as f64;
        let stepped = ((gross.abs() / step_f) + f64::EPSILON).round() * step_f;
        let total = round_money(sign * stepped);
        return PayableTotal {
            total,
            rounding_adjustment: round_money(total - gross),
        };
    }
    let factor = 10_f64.powi(payable_decimals(currency_code) as i32);
    let total = round_money(sign * (((gross.abs() + f64::EPSILON) * factor).round() / factor));
    PayableTotal {
        total,
        rounding_adjustment: round_money(total - gross),
    }
}

pub fn round_payable(value: f64, currency_code: Option<&str>, rounding_step: Option<i64>) -> f64 {
    resolve_payable_total(value, currency_code, rounding_step).total
}

/// Canonical sign convention for cash drawer movements.
/// Returns `None` if the movement type is unsupported or `amount <= 0` / non-finite.
pub fn cash_movement_signed_amount(movement_type: &str, amount: f64) -> Option<f64> {
    if !amount.is_finite() || amount <= 0.0 {
        return None;
    }
    match movement_type {
        "sale" | "paid_in" | "replenishment" => Some(amount),
        "refund" | "paid_out" | "skim" => Some(-amount),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_money_matches_js_boundaries() {
        assert_eq!(round_money(1.005), 1.01);
        assert_eq!(round_money(-1.005), -1.01);
        assert_eq!(round_money(-0.0001), 0.0);
        assert!(!round_money(-0.0001).is_sign_negative());
    }

    #[test]
    fn unit_price_override_needs_half_a_cent_from_tier_and_retail() {
        // 800 - 799.995 is 0.00499999... in IEEE-754 and still counts as half a cent.
        assert!(is_unit_price_override(799.995, 800.0, 800.0));
        assert!(!is_unit_price_override(799.996, 800.0, 800.0));
        assert!(is_unit_price_override(100.005, 100.0, 100.0));
        assert!(!is_unit_price_override(90.0, 90.0, 100.0));
        assert!(!is_unit_price_override(100.0, 90.0, 100.0));
    }

    #[test]
    fn resolve_payable_handles_cop_usd_and_cash_step() {
        let cop = resolve_payable_total(18_450.6, Some("COP"), None);
        assert_eq!(cop.total, 18_451.0);
        assert_eq!(cop.rounding_adjustment, 0.4);

        let cop_step = resolve_payable_total(18_470.0, Some("COP"), Some(50));
        assert_eq!(cop_step.total, 18_450.0);
        assert_eq!(cop_step.rounding_adjustment, -20.0);

        // Stale cash step must not round USD away from cents.
        let usd = resolve_payable_total(12.345, Some("USD"), Some(50));
        assert_eq!(usd.total, 12.35);
    }

    #[test]
    fn movement_sign_convention_covers_all_types() {
        assert_eq!(cash_movement_signed_amount("sale", 100.0), Some(100.0));
        assert_eq!(cash_movement_signed_amount("paid_in", 50.0), Some(50.0));
        assert_eq!(
            cash_movement_signed_amount("replenishment", 25.0),
            Some(25.0)
        );
        assert_eq!(cash_movement_signed_amount("refund", 10.0), Some(-10.0));
        assert_eq!(cash_movement_signed_amount("paid_out", 20.0), Some(-20.0));
        assert_eq!(cash_movement_signed_amount("skim", 30.0), Some(-30.0));
        assert_eq!(cash_movement_signed_amount("unknown", 10.0), None);
        assert_eq!(cash_movement_signed_amount("sale", 0.0), None);
    }
}
