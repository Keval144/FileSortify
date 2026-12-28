//! Pure duration parsing and formatting (e.g. `90s`, `7m`, `1h`, `1d`).

use std::fmt;
use std::time::Duration;

use serde::{de, Deserializer, Serializer};

use crate::error::CoreError;

/// Parse a positive duration string using `s`, `m`, `h`, or `d` suffixes.
///
/// Rejects empty strings, zero durations, negative values, decimals, unknown units, and overflow.
pub fn parse_duration(input: &str) -> Result<Duration, CoreError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(CoreError::InvalidDuration {
            input: input.to_string(),
            reason: "duration cannot be empty",
        });
    }

    let split_at =
        trimmed
            .find(|c: char| !c.is_ascii_digit())
            .ok_or_else(|| CoreError::InvalidDuration {
                input: input.to_string(),
                reason: "missing unit suffix (expected s, m, h, or d)",
            })?;

    if split_at == 0 {
        return Err(CoreError::InvalidDuration {
            input: input.to_string(),
            reason: "expected positive integer before unit suffix",
        });
    }

    let (digits, unit) = trimmed.split_at(split_at);
    let value: u64 = digits.parse().map_err(|_| CoreError::InvalidDuration {
        input: input.to_string(),
        reason: "duration number overflows u64",
    })?;

    if value == 0 {
        return Err(CoreError::InvalidDuration {
            input: input.to_string(),
            reason: "duration must be greater than zero",
        });
    }

    let multiplier: u64 = match unit.trim() {
        "s" | "sec" | "secs" => 1,
        "m" | "min" | "mins" => 60,
        "h" | "hr" | "hrs" => 3_600,
        "d" | "day" | "days" => 86_400,
        _ => {
            return Err(CoreError::InvalidDuration {
                input: input.to_string(),
                reason: "unknown unit suffix (expected s, m, h, or d)",
            });
        }
    };

    let secs = value
        .checked_mul(multiplier)
        .ok_or_else(|| CoreError::InvalidDuration {
            input: input.to_string(),
            reason: "duration overflows seconds",
        })?;

    Ok(Duration::from_secs(secs))
}

/// Parse a duration string that may also be zero (used for `min_age = "0s"` only if explicitly opted in).
pub fn parse_duration_allow_zero(input: &str) -> Result<Duration, CoreError> {
    let trimmed = input.trim();
    if let Some(unit) = trimmed.strip_prefix('0') {
        if matches!(unit.trim(), "s" | "sec" | "secs" | "m" | "h" | "d") {
            return Ok(Duration::ZERO);
        }
    }
    parse_duration(input)
}

/// Format a `Duration` compactly using the largest exact unit (`d`, `h`, `m`, `s`).
pub fn format_duration(duration: Duration) -> String {
    let secs = duration.as_secs();
    if secs == 0 {
        return "0s".to_string();
    }
    if secs.is_multiple_of(86_400) {
        format!("{}d", secs / 86_400)
    } else if secs.is_multiple_of(3_600) {
        format!("{}h", secs / 3_600)
    } else if secs.is_multiple_of(60) {
        format!("{}m", secs / 60)
    } else {
        format!("{secs}s")
    }
}

/// Serde adapter for strictly positive `Duration` strings.
pub mod serde_positive {
    use super::{de, fmt, format_duration, parse_duration, Deserializer, Duration, Serializer};

    /// Serialize a `Duration` as a compact string such as `"7m"`.
    pub fn serialize<S>(value: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&format_duration(*value))
    }

    /// Deserialize a strictly positive duration string such as `"7m"` or `"90s"`.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct DurationVisitor;

        impl de::Visitor<'_> for DurationVisitor {
            type Value = Duration;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a positive duration string like \"90s\", \"7m\", or \"1h\"")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                parse_duration(v).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(DurationVisitor)
    }
}

/// Serde adapter for non-negative `Duration` strings (`0s` allowed for explicit overrides).
pub mod serde_non_negative {
    use super::{
        de, fmt, format_duration, parse_duration_allow_zero, Deserializer, Duration, Serializer,
    };

    /// Serialize a `Duration` as a compact string such as `"3m"`.
    pub fn serialize<S>(value: &Duration, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_str(&format_duration(*value))
    }

    /// Deserialize a non-negative duration string such as `"3m"` or `"0s"`.
    pub fn deserialize<'de, D>(deserializer: D) -> Result<Duration, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct DurationVisitor;

        impl de::Visitor<'_> for DurationVisitor {
            type Value = Duration;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a duration string like \"3m\", \"30s\", or \"0s\"")
            }

            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                parse_duration_allow_zero(v).map_err(E::custom)
            }
        }

        deserializer.deserialize_str(DurationVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_durations() {
        assert_eq!(parse_duration("90s").unwrap(), Duration::from_secs(90));
        assert_eq!(parse_duration("7m").unwrap(), Duration::from_secs(420));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3_600));
        assert_eq!(parse_duration("2d").unwrap(), Duration::from_secs(172_800));
        assert_eq!(parse_duration(" 15m ").unwrap(), Duration::from_secs(900));
    }

    #[test]
    fn rejects_invalid_durations() {
        for bad in [
            "",
            "0s",
            "0m",
            "-5m",
            "10",
            "5w",
            "1.5m",
            "abc",
            "999999999999999999d",
        ] {
            assert!(parse_duration(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn formats_compactly() {
        assert_eq!(format_duration(Duration::from_secs(0)), "0s");
        assert_eq!(format_duration(Duration::from_secs(90)), "90s");
        assert_eq!(format_duration(Duration::from_secs(420)), "7m");
        assert_eq!(format_duration(Duration::from_secs(3_600)), "1h");
        assert_eq!(format_duration(Duration::from_secs(86_400)), "1d");
    }
}
