//! Resource DTOs and exact monetary values shared with the platform.
mod platform;
pub use platform::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::fmt::{Display, Formatter};
use std::str::FromStr;

/// Canonical signed decimal with exactly six fractional digits.
/// Values cross the API as strings to avoid binary floating-point rounding.
#[derive(Clone, Debug, Eq, JsonSchema, Ord, PartialEq, PartialOrd)]
#[schemars(with = "String", extend("pattern" = r"^-?(0|[1-9][0-9]*)[.][0-9]{6}$", "format" = "fixed-decimal-6"))]
pub struct FixedDecimal {
    canonical: String,
    scaled_value: i128,
}
impl FixedDecimal {
    pub const SCALE: i128 = 1_000_000;
    pub fn parse(value: &str) -> Result<Self, ResourceError> {
        let (negative, unsigned) = value
            .strip_prefix('-')
            .map_or((false, value), |value| (true, value));
        let Some((whole, fractional)) = unsigned.split_once('.') else {
            return Err(ResourceError::InvalidDecimal);
        };
        if whole.is_empty()
            || fractional.len() != 6
            || !whole.bytes().all(|byte| byte.is_ascii_digit())
            || !fractional.bytes().all(|byte| byte.is_ascii_digit())
            || (whole.len() > 1 && whole.starts_with('0'))
            || (negative && whole == "0" && fractional == "000000")
        {
            return Err(ResourceError::InvalidDecimal);
        }
        let scaled_whole = whole
            .parse::<i128>()
            .map_err(|_| ResourceError::InvalidDecimal)?
            .checked_mul(Self::SCALE)
            .ok_or(ResourceError::InvalidDecimal)?;
        let scaled_fraction = fractional
            .parse::<i128>()
            .map_err(|_| ResourceError::InvalidDecimal)?;
        let scaled = scaled_whole
            .checked_add(scaled_fraction)
            .ok_or(ResourceError::InvalidDecimal)?;
        Self::from_scaled(if negative { -scaled } else { scaled })
    }
    pub fn from_scaled(value: i128) -> Result<Self, ResourceError> {
        let scaled_value = value;
        let negative = value < 0;
        let magnitude = value.unsigned_abs();
        let whole = magnitude / Self::SCALE as u128;
        let fractional = magnitude % Self::SCALE as u128;
        // Reject i128::MIN: its unsigned magnitude cannot be parsed back as i128.
        if whole > i128::MAX as u128 / Self::SCALE as u128
            || (whole == i128::MAX as u128 / Self::SCALE as u128
                && fractional > i128::MAX as u128 % Self::SCALE as u128)
        {
            return Err(ResourceError::InvalidDecimal);
        }
        let canonical = if negative {
            format!("-{whole}.{fractional:06}")
        } else {
            format!("{whole}.{fractional:06}")
        };
        Ok(Self {
            canonical,
            scaled_value,
        })
    }
    #[must_use]
    pub fn zero() -> Self {
        Self {
            canonical: "0.000000".to_owned(),
            scaled_value: 0,
        }
    }
    #[must_use]
    pub fn scaled(&self) -> i128 {
        self.scaled_value
    }
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.canonical
    }
}
impl Display for FixedDecimal {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.canonical)
    }
}
impl FromStr for FixedDecimal {
    type Err = ResourceError;
    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Self::parse(value)
    }
}
impl Serialize for FixedDecimal {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.canonical)
    }
}
impl<'de> Deserialize<'de> for FixedDecimal {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::parse(&String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}
/// A fixed-precision amount with an explicit currency code.
#[derive(Clone, Debug, Deserialize, Eq, JsonSchema, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Money {
    pub currency: String,
    pub amount: FixedDecimal,
}
impl Money {
    pub fn validate(&self) -> Result<(), ResourceError> {
        if self.currency.is_empty()
            || self.currency.len() > 32
            || !self
                .currency
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(ResourceError::InvalidMoney);
        }
        Ok(())
    }
}
#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum ResourceError {
    #[error("invalid fixed-precision decimal")]
    InvalidDecimal,
    #[error("invalid money amount")]
    InvalidMoney,
}
#[cfg(test)]
mod tests {
    use super::FixedDecimal;
    #[test]
    fn decimal_wire_values_remain_exact_and_canonical() -> Result<(), Box<dyn std::error::Error>> {
        for value in [0, 1, -1, i128::MAX, -i128::MAX] {
            let decimal = FixedDecimal::from_scaled(value)?;
            assert_eq!(decimal.scaled(), value);
            assert_eq!(FixedDecimal::parse(decimal.as_str())?, decimal);
            assert_eq!(
                serde_json::from_str::<FixedDecimal>(&serde_json::to_string(&decimal)?)?,
                decimal
            );
        }
        for invalid in ["0", "1.0", "01.000000", "-0.000000", "NaN", "1.0000000"] {
            assert!(FixedDecimal::parse(invalid).is_err());
        }
        assert!(FixedDecimal::from_scaled(i128::MIN).is_err());
        Ok(())
    }
}
