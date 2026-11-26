//! The one deployment knob for how the engines write their logs, `SIPHON_PBX_LOG_FORMAT`.
//!
//! `pretty` is what every release wrote and stays the default. `json` is for a log shipper: one JSON
//! object per line with no colour codes. The same value is read by siphon-pbx itself, which installs the
//! matching tracing layer, and by init-telephony, which renders it as siphon-sip's `log.format`, so the
//! two cannot be set apart. siphon-rtp has no such option yet (docs/architecture.md says so).
//!
//! **An unknown value is refused, never read as `pretty`.** A deployment that asked for `JSONL` or `jsn`
//! and silently got coloured text would find out when its shipper's parser started failing.

/// The variable an operator sets.
pub const LOG_FORMAT_VARIABLE: &str = "SIPHON_PBX_LOG_FORMAT";

/// How a process writes its log lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LogFormat {
    /// Human-readable lines, the default.
    #[default]
    Pretty,
    /// One JSON object per line.
    Json,
}

/// A value of [`LOG_FORMAT_VARIABLE`] that is neither `json` nor `pretty`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{LOG_FORMAT_VARIABLE} is \"{value}\", which is not a log format: use json or pretty")]
pub struct UnknownLogFormat {
    value: String,
}

impl LogFormat {
    /// Reads a value. Unset, empty and blank are `pretty`: an unset compose variable arrives as an empty
    /// string. `json` and `pretty` are accepted in either case; anything else is refused.
    pub fn parse(value: Option<&str>) -> Result<Self, UnknownLogFormat> {
        let Some(value) = value.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(Self::Pretty);
        };
        if value.eq_ignore_ascii_case("pretty") {
            Ok(Self::Pretty)
        } else if value.eq_ignore_ascii_case("json") {
            Ok(Self::Json)
        } else {
            Err(UnknownLogFormat {
                value: value.to_owned(),
            })
        }
    }

    /// Reads [`LOG_FORMAT_VARIABLE`] from the process environment.
    pub fn from_environment() -> Result<Self, UnknownLogFormat> {
        Self::parse(std::env::var(LOG_FORMAT_VARIABLE).ok().as_deref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_empty_and_blank_are_the_pretty_format_every_release_wrote() {
        for value in [None, Some(""), Some("   ")] {
            assert_eq!(LogFormat::parse(value), Ok(LogFormat::Pretty), "{value:?}");
        }
    }

    #[test]
    fn the_two_formats_are_read_whatever_their_case() {
        for (value, expected) in [
            ("pretty", LogFormat::Pretty),
            ("Pretty", LogFormat::Pretty),
            ("json", LogFormat::Json),
            ("JSON", LogFormat::Json),
            (" json ", LogFormat::Json),
        ] {
            assert_eq!(LogFormat::parse(Some(value)), Ok(expected), "{value:?}");
        }
    }

    #[test]
    fn a_value_that_is_no_format_is_refused_and_named_not_read_as_pretty() {
        for value in ["jsn", "jsonl", "text", "1", "json,pretty"] {
            let error = LogFormat::parse(Some(value)).expect_err(value);
            let message = error.to_string();
            assert!(message.contains(LOG_FORMAT_VARIABLE), "{message}");
            assert!(message.contains(&format!("\"{value}\"")), "{message}");
            assert!(message.contains("json or pretty"), "{message}");
        }
    }
}
