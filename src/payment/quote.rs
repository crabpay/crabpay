//! Listed-price conversion for checkout quotes.
//!
//! Listed-price minor units convert to receiving base units with checked integer math.
//! The payable amount rounds up to one base unit.

/// Converts a listed-price total in minor units into receiving base units, rounding up.
///
/// `rate_num / rate_den` is receiving units per listed currency unit.
///
/// # Errors
///
/// Returns an error when the product overflows or the rounded amount is zero.
pub fn quote_base_units(
    amount_minor_units: i64,
    minor_units: u8,
    decimals: u8,
    rate_num: u128,
    rate_den: u128,
) -> Result<u128, QuoteMathError> {
    if amount_minor_units <= 0 || rate_num == 0 || rate_den == 0 || decimals > 18 {
        return Err(QuoteMathError);
    }
    let scale = 10u128
        .checked_pow(u32::from(decimals))
        .ok_or(QuoteMathError)?;
    let amount = u128::try_from(amount_minor_units).map_err(|_| QuoteMathError)?;
    let numerator = amount
        .checked_mul(rate_num)
        .and_then(|value| value.checked_mul(scale))
        .ok_or(QuoteMathError)?;
    let denominator = 10u128
        .checked_pow(u32::from(minor_units))
        .and_then(|scale| rate_den.checked_mul(scale))
        .ok_or(QuoteMathError)?;
    let base = numerator.div_ceil(denominator);
    if base == 0 {
        return Err(QuoteMathError);
    }
    Ok(base)
}

/// Decimal text for display. Repeating rates are truncated after 24 digits,
/// while the payable amount is computed from the original fraction.
#[must_use]
pub fn format_rate(rate_num: u64, rate_den: u64) -> String {
    if rate_den == 0 {
        return "0".to_owned();
    }
    let denominator = u128::from(rate_den);
    let numerator = u128::from(rate_num);
    let mut rate = (numerator / denominator).to_string();
    let mut remainder = numerator % denominator;
    if remainder != 0 {
        rate.push('.');
    }
    for _ in 0..24 {
        if remainder == 0 {
            break;
        }
        remainder *= 10;
        let digit = u8::try_from(remainder / denominator).expect("decimal digit fits in u8");
        rate.push(char::from(b'0' + digit));
        remainder %= denominator;
    }
    rate
}

/// Why a quote could not be converted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuoteMathError;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_to_one_usdc_uses_six_decimals() {
        assert_eq!(quote_base_units(1000, 2, 6, 1, 1).unwrap(), 10_000_000);
    }

    #[test]
    fn fractional_rate_rounds_up() {
        assert_eq!(quote_base_units(100, 2, 6, 1, 3).unwrap(), 333_334);
        assert_eq!(format_rate(1, 3), "0.333333333333333333333333");
        assert_eq!(format_rate(1, 8), "0.125");
    }
}
