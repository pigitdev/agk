/// A token count in at most five cells: 950, 18.2k, 1.4M.
pub(crate) fn compact(value: u64) -> String {
    if value >= 1_000_000 {
        format!("{:.1}M", value as f64 / 1_000_000.0)
    } else if value >= 1_000 {
        format!("{:.1}k", value as f64 / 1_000.0)
    } else {
        value.to_string()
    }
}

/// An amount of money, with cents for whole amounts and more digits for the
/// fractions of a cent that single turns cost.
pub(crate) fn money(amount: f64, currency: &str) -> String {
    let amount = if amount.is_finite() { amount } else { 0.0 };
    let digits = if amount != 0.0 && amount.abs() < 0.1 {
        3
    } else {
        2
    };
    match currency {
        "USD" | "usd" => format!("${amount:.digits$}"),
        "EUR" | "eur" => format!("€{amount:.digits$}"),
        "GBP" | "gbp" => format!("£{amount:.digits$}"),
        currency => format!("{amount:.digits$} {}", crate::text::safe_text(currency)),
    }
}

/// A share as a whole percentage, never rounding a non-zero part to zero.
pub(crate) fn share(part: u64, total: u64) -> u64 {
    match (part, total) {
        (_, 0) | (0, _) => 0,
        (part, total) => (part.saturating_mul(100) / total).max(1),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_fit_their_columns() {
        assert_eq!(compact(950), "950");
        assert_eq!(compact(18_200), "18.2k");
        assert_eq!(compact(9_400_000), "9.4M");
        assert_eq!(money(0.18, "USD"), "$0.18");
        assert_eq!(money(0.031, "USD"), "$0.031");
        assert_eq!(money(0.0, "USD"), "$0.00");
        assert_eq!(money(f64::NAN, "USD"), "$0.00");
        assert_eq!(money(2.5, "CNY"), "2.50 CNY");
        assert_eq!(share(1, 1_000), 1);
        assert_eq!(share(0, 10), 0);
        assert_eq!(share(5, 0), 0);
    }
}
