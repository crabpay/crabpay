use std::num::IntErrorKind;

/// Token amount in integer base units. Zero is not a payable amount.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BaseUnits(u128);

impl BaseUnits {
    /// Builds a positive amount.
    ///
    /// # Errors
    ///
    /// Returns [`AmountError::Zero`] when `units` is zero.
    pub const fn new(units: u128) -> Result<Self, AmountError> {
        if units == 0 {
            Err(AmountError::Zero)
        } else {
            Ok(Self(units))
        }
    }

    #[must_use]
    pub const fn get(self) -> u128 {
        self.0
    }

    /// Parses a fixed-point decimal into base units.
    ///
    /// `decimals` is the token scale. `"10.5"` with 6 decimals is `10_500_000`.
    /// Scientific notation and extra fractional digits are rejected.
    ///
    /// # Errors
    ///
    /// Returns an error when the text is not a positive fixed-point decimal
    /// that fits in `u128` at the requested scale.
    pub fn from_decimal(input: &str, decimals: u8) -> Result<Self, AmountError> {
        if decimals > 18 {
            return Err(AmountError::Scale);
        }
        let input = input.trim();
        if input.is_empty()
            || input.starts_with('+')
            || input.starts_with('-')
            || input
                .chars()
                .any(|c| c == 'e' || c == 'E' || c.is_whitespace())
        {
            return Err(AmountError::Invalid);
        }

        let (whole, frac) = match input.split_once('.') {
            Some((whole, frac)) => {
                if whole.is_empty() || frac.is_empty() {
                    return Err(AmountError::Invalid);
                }
                (whole, frac)
            }
            None => (input, ""),
        };
        if !whole.bytes().all(|b| b.is_ascii_digit()) || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AmountError::Invalid);
        }
        if frac.len() > usize::from(decimals) {
            return Err(AmountError::Scale);
        }

        let scale = 10u128
            .checked_pow(u32::from(decimals))
            .ok_or(AmountError::Overflow)?;
        let whole_units = parse_u128(whole)?;
        let whole_scaled = whole_units
            .checked_mul(scale)
            .ok_or(AmountError::Overflow)?;
        let frac_units = if decimals == 0 {
            0
        } else {
            let padded = format!("{frac:0<width$}", width = usize::from(decimals));
            parse_u128(&padded)?
        };
        let total = whole_scaled
            .checked_add(frac_units)
            .ok_or(AmountError::Overflow)?;
        Self::new(total)
    }

    /// Renders the amount as a fixed-point decimal.
    #[must_use]
    pub fn format_decimal(self, decimals: u8) -> String {
        let Some(scale) = 10u128.checked_pow(u32::from(decimals)) else {
            return self.0.to_string();
        };
        if decimals == 0 {
            return self.0.to_string();
        }
        let whole = self.0 / scale;
        let frac = self.0 % scale;
        format!("{whole}.{frac:0width$}", width = usize::from(decimals))
    }
}

fn parse_u128(input: &str) -> Result<u128, AmountError> {
    match input.parse::<u128>() {
        Ok(value) => Ok(value),
        Err(err) if err.kind() == &IntErrorKind::PosOverflow => Err(AmountError::Overflow),
        Err(_) => Err(AmountError::Invalid),
    }
}

/// Why an amount string was rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AmountError {
    #[error("amount must be greater than zero")]
    Zero,
    #[error("amount is not a fixed-point decimal")]
    Invalid,
    #[error("amount has more fractional digits than the token scale")]
    Scale,
    #[error("amount does not fit in 128-bit base units")]
    Overflow,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_usdt_scale() {
        let amount = BaseUnits::from_decimal("10.500000", 6).unwrap();
        assert_eq!(amount.get(), 10_500_000);
        assert_eq!(amount.format_decimal(6), "10.500000");
        assert_eq!(
            BaseUnits::from_decimal("10.5", 6).unwrap().get(),
            10_500_000
        );
        assert_eq!(BaseUnits::from_decimal("10", 6).unwrap().get(), 10_000_000);
        assert_eq!(BaseUnits::from_decimal("0.000001", 6).unwrap().get(), 1);
    }

    #[test]
    fn roundtrips_amount_beyond_u64_at_evm_scale() {
        let amount = BaseUnits::from_decimal("19.000000000000000001", 18).unwrap();
        assert_eq!(amount.get(), 19_000_000_000_000_000_001);
        assert_eq!(amount.format_decimal(18), "19.000000000000000001");
    }

    #[test]
    fn rejects_non_positive_and_imprecise_amounts() {
        assert_eq!(BaseUnits::from_decimal("0", 6), Err(AmountError::Zero));
        assert_eq!(
            BaseUnits::from_decimal("0.000000", 6),
            Err(AmountError::Zero)
        );
        assert_eq!(
            BaseUnits::from_decimal("10.1234567", 6),
            Err(AmountError::Scale)
        );
        assert_eq!(BaseUnits::from_decimal("1e6", 6), Err(AmountError::Invalid));
        assert_eq!(BaseUnits::from_decimal("-1", 6), Err(AmountError::Invalid));
        assert_eq!(BaseUnits::from_decimal("10.", 6), Err(AmountError::Invalid));
        assert_eq!(
            BaseUnits::from_decimal("999999999999999999999999999999999999999", 6),
            Err(AmountError::Overflow)
        );
    }
}
