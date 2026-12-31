use std::cmp::Ordering;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

// Matches the largest supported fractional bit count, so every decoded
// fixed-point value is also an exact, valid decimal input.
const DECIMAL_SCALE: u128 = 10u128.pow(30);

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixedConfig {
    pub fractional_bits: u32,
}

impl FixedConfig {
    pub fn scale(self) -> Result<u64, FixedError> {
        if !(1..=30).contains(&self.fractional_bits) {
            return Err(FixedError::InvalidFractionalBits);
        }
        Ok(1 << self.fractional_bits)
    }

    pub fn encode(self, value: Decimal) -> Result<i64, FixedError> {
        let scale = u128::from(self.scale()?);
        let mut fraction = value.fraction;
        let mut encoded_fraction = 0;
        for _ in 0..self.fractional_bits {
            fraction *= 2;
            encoded_fraction *= 2;
            if fraction >= DECIMAL_SCALE {
                fraction -= DECIMAL_SCALE;
                encoded_fraction += 1;
            }
        }
        // Round to nearest, with exact ties away from zero.
        let rounded = encoded_fraction + u128::from(fraction * 2 >= DECIMAL_SCALE);
        let magnitude = (u128::from(value.whole) * scale + rounded) as i128;
        let signed = if value.negative {
            -magnitude
        } else {
            magnitude
        };
        i64::try_from(signed).map_err(|_| FixedError::EncodedOutOfRange)
    }

    pub fn decode(self, encoded: i64) -> Result<String, FixedError> {
        let scale = self.scale()?;
        let magnitude = encoded.unsigned_abs();
        let whole = magnitude / scale;
        let remaining = magnitude % scale;
        let sign = if encoded < 0 { "-" } else { "" };
        if remaining == 0 {
            return Ok(format!("{sign}{whole}"));
        }
        let decimal = u128::from(remaining) * 5u128.pow(self.fractional_bits);
        let digits = format!("{decimal:0width$}", width = self.fractional_bits as usize);
        Ok(format!("{sign}{whole}.{}", digits.trim_end_matches('0')))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decimal {
    whole: u64,
    fraction: u128,
    negative: bool,
}

#[derive(Debug, Error)]
pub enum FixedError {
    #[error("expected a decimal with at most 30 fractional digits")]
    InvalidDecimal,
    #[error("fixed_fractional_bits must be between 1 and 30")]
    InvalidFractionalBits,
    #[error("encoded fixed-point value does not fit a signed integer")]
    EncodedOutOfRange,
}

impl FromStr for Decimal {
    type Err = FixedError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let (digits, negative) = match text.as_bytes().first() {
            Some(b'-') => (&text[1..], true),
            Some(b'+') => (&text[1..], false),
            _ => (text, false),
        };
        let (whole, fraction) = match digits.split_once('.') {
            Some((whole, fraction)) if !fraction.is_empty() => (whole, fraction),
            Some(_) => return Err(FixedError::InvalidDecimal),
            None => (digits, ""),
        };
        if whole.is_empty()
            || !whole.bytes().all(|b| b.is_ascii_digit())
            || !fraction.bytes().all(|b| b.is_ascii_digit())
            || fraction.len() > 30
        {
            return Err(FixedError::InvalidDecimal);
        }
        let whole = whole.parse().map_err(|_| FixedError::InvalidDecimal)?;
        let fraction = if fraction.is_empty() {
            0
        } else {
            fraction
                .parse::<u128>()
                .map_err(|_| FixedError::InvalidDecimal)?
                * 10u128.pow(30 - fraction.len() as u32)
        };
        Ok(Self {
            whole,
            fraction,
            negative: negative && (whole != 0 || fraction != 0),
        })
    }
}

impl Ord for Decimal {
    fn cmp(&self, other: &Self) -> Ordering {
        let magnitude = (self.whole, self.fraction).cmp(&(other.whole, other.fraction));
        match (self.negative, other.negative) {
            (true, true) => magnitude.reverse(),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => magnitude,
        }
    }
}

impl PartialOrd for Decimal {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decimal_encoding_rounds_ties_away_and_preserves_sign() {
        let config = FixedConfig { fractional_bits: 3 };
        for (text, raw) in [
            ("0.0625", 1),
            ("-0.0625", -1),
            ("0.0624", 0),
            ("-0.0624", 0),
            ("1.5", 12),
            ("-2.25", -18),
        ] {
            assert_eq!(config.encode(text.parse().unwrap()).unwrap(), raw);
        }
        assert_eq!("-0.0".parse::<Decimal>().unwrap(), "0".parse().unwrap());
        assert!("-1.01".parse::<Decimal>().unwrap() < "-1".parse().unwrap());
        assert!("1e-10".parse::<Decimal>().is_err());
        assert!("1.".parse::<Decimal>().is_err());
        assert!(FixedConfig {
            fractional_bits: 31
        }
        .scale()
        .is_err());
    }

    #[test]
    fn decoded_values_round_trip_without_floating_point() {
        for bits in [1, 8, 20, 30] {
            let config = FixedConfig {
                fractional_bits: bits,
            };
            for raw in [i64::MIN, -129, -1, 0, 1, 129, i64::MAX] {
                let text = config.decode(raw).unwrap();
                assert_eq!(config.encode(text.parse().unwrap()).unwrap(), raw);
            }
        }
    }
}
