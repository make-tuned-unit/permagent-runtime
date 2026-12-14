use chrono::DateTime;
use schemars::JsonSchema;
use serde::Deserialize;

#[derive(Debug, Deserialize, JsonSchema)]
pub(super) struct DatedPosition {
    /// Symbol from the quoted observation.
    symbol: String,
    /// Currency code used by this quote, for example USD or CAD.
    currency: String,
    /// Observed quote timestamp in RFC 3339 format, including its time zone.
    quoted_at: String,
    /// Number of units or shares requested. Fractional and signed positions are supported.
    quantity: f64,
    /// Price per unit at the quoted time.
    price: f64,
    /// Previous close per unit in the same currency, if the source recorded one.
    previous_close: Option<f64>,
}

/// Suppress binary round-off on cent values while preserving meaningful sub-cent marks.
fn amount(value: f64) -> String {
    if value == 0.0 {
        return "0.00".into();
    }
    let cents = format!("{value:.2}");
    let rounded = cents.parse::<f64>().unwrap_or(value);
    if (value - rounded).abs() <= 1e-10 * value.abs().min(1.0) {
        cents
    } else {
        value.to_string()
    }
}

pub(super) fn calculate(p: DatedPosition) -> Result<String, String> {
    let symbol = p.symbol.trim();
    let currency = p.currency.trim().to_ascii_uppercase();
    if symbol.is_empty() || symbol.len() > 64 || symbol.chars().any(char::is_control) {
        return Err("Supply the quote's symbol.".into());
    }
    if !(2..=10).contains(&currency.len()) || !currency.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return Err("Supply the currency code from the quote.".into());
    }
    DateTime::parse_from_rfc3339(&p.quoted_at)
        .map_err(|_| "Supply the dated quote's RFC 3339 timestamp with time zone.")?;
    if !p.quantity.is_finite() || !p.price.is_finite() || p.price < 0.0 {
        return Err("Quantity and price must be finite; price must be nonnegative.".into());
    }
    let value = p.quantity * p.price;
    if !value.is_finite() {
        return Err("The position value exceeds the supported numeric range.".into());
    }
    let mut result = format!(
        "Dated position calculation from supplied marks (arithmetic only; no live lookup). \
         Report any independent source or corroboration recorded in the saved Finance note.\n\
         Symbol: {symbol}\nQuote time: {}\nCurrency: {currency}\nQuantity: {}\n\
         Price per unit: {} {currency}\nPosition market value: {} {currency}",
        p.quoted_at,
        p.quantity,
        amount(p.price),
        amount(value)
    );
    let Some(prior) = p.previous_close else {
        result.push_str("\nPrevious close unavailable. Daily changes cannot be calculated.");
        return Ok(result);
    };
    if !prior.is_finite() || prior <= 0.0 {
        return Err(
            "Previous close must be a finite positive price, or omitted when unavailable.".into(),
        );
    }
    let per_unit = p.price - prior;
    let movement = p.quantity * per_unit;
    let percent = (per_unit / prior) * 100.0;
    if !movement.is_finite() || !percent.is_finite() {
        return Err("The daily change exceeds the supported numeric range.".into());
    }
    result.push_str(&format!(
        "\nPrevious close per unit: {} {currency}\nDaily change per unit: {} {currency}\n\
         Signed daily change for the whole position: {} {currency}\nPrice change: {percent:.2}%",
        amount(prior),
        amount(per_unit),
        amount(movement)
    ));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quote() -> DatedPosition {
        DatedPosition {
            symbol: "ABC".into(),
            currency: "cad".into(),
            quoted_at: "2026-12-03T15:00:00-04:00".into(),
            quantity: 2.0,
            price: 345.67,
            previous_close: Some(350.95),
        }
    }

    #[test]
    fn signed_daily_move_uses_every_share_and_preserves_the_quote() {
        let result = calculate(quote()).unwrap();
        for expected in [
            "2026-12-03T15:00:00-04:00",
            "345.67 CAD",
            "350.95 CAD",
            "691.34 CAD",
            "-5.28 CAD",
            "-10.56 CAD",
            "-1.50%",
        ] {
            assert!(result.contains(expected), "{result}");
        }
        let short = calculate(DatedPosition {
            quantity: -0.5,
            ..quote()
        })
        .unwrap();
        assert!(short.contains("whole position: 2.64 CAD"));
        let zero = calculate(DatedPosition {
            quantity: 0.0,
            ..quote()
        })
        .unwrap();
        assert!(zero.contains("whole position: 0.00 CAD"));
        let gain = calculate(DatedPosition {
            price: 352.95,
            quantity: 1.5,
            ..quote()
        })
        .unwrap();
        assert!(gain.contains("whole position: 3.00 CAD"));
    }

    #[test]
    fn missing_close_allows_only_value_and_invalid_or_overflowing_marks_are_refused() {
        let value = calculate(DatedPosition {
            previous_close: None,
            ..quote()
        })
        .unwrap();
        assert!(value.contains("691.34 CAD") && !value.contains("Price change:"));
        for invalid in [
            DatedPosition {
                previous_close: Some(0.0),
                ..quote()
            },
            DatedPosition {
                previous_close: Some(-1.0),
                ..quote()
            },
            DatedPosition {
                previous_close: Some(f64::NAN),
                ..quote()
            },
            DatedPosition {
                price: -1.0,
                ..quote()
            },
            DatedPosition {
                quantity: f64::INFINITY,
                ..quote()
            },
            DatedPosition {
                quantity: f64::MAX,
                ..quote()
            },
            DatedPosition {
                quoted_at: "today".into(),
                ..quote()
            },
            DatedPosition {
                currency: "".into(),
                ..quote()
            },
        ] {
            assert!(calculate(invalid).is_err());
        }
    }
}
