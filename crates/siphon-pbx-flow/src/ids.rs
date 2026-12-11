//! Typed identifiers.
//!
//! Every reference inside a flow is a string on the wire (the editor and the API speak JSON), but a
//! distinct type in Rust, so a prompt id can never be passed where an extension id is expected.

use serde::{Deserialize, Serialize};

macro_rules! string_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(String);

        impl $name {
            /// Wrap a string as this identifier.
            pub fn new(value: impl Into<String>) -> Self {
                Self(value.into())
            }

            /// The identifier as a string slice.
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str(&self.0)
            }
        }

        impl From<&str> for $name {
            fn from(value: &str) -> Self {
                Self(value.to_owned())
            }
        }

        impl From<String> for $name {
            fn from(value: String) -> Self {
                Self(value)
            }
        }
    };
}

string_id!(
    /// A node within one flow. Unique inside that flow, chosen by the editor.
    NodeId
);
string_id!(
    /// An output port of a block: `"next"`, `"inside"`, an IVR option's own id, ...
    PortId
);
string_id!(
    /// One of the organisation's transfer destinations, by the name a voice bot is told and chooses. The
    /// name is the organisation's, unique within it; where it leads is never part of a flow.
    TransferDestinationName
);
string_id!(
    /// An extension in the PBX directory.
    ExtensionId
);
string_id!(
    /// An audio prompt in the announcement library.
    PromptId
);
string_id!(
    /// A voicemail box.
    MailboxId
);
string_id!(
    /// A time schedule (opening hours plus holidays), shared between flows.
    ScheduleId
);
string_id!(
    /// A manual override toggle (a "night mode" switch), flipped by a feature code or from the UI.
    ToggleId
);
string_id!(
    /// A call queue, shared between flows.
    QueueId
);

string_id!(
    /// A flow of the organisation, as its storage knows it. A go-to-flow block names the flow it hands the
    /// call to by this, so renaming a flow leaves every flow that hands calls to it pointing at it.
    FlowId
);

string_id!(
    /// A trunk to a carrier, as the organisation's storage knows it. The flow only ever names one;
    /// how it connects is the adapter's business.
    TrunkId
);

string_id!(
    /// A voice bot of the organisation, as its storage knows it. The flow names which bot it wants;
    /// where that bot is, and what it proves itself with, is the adapter's business.
    VoiceBotId
);

/// The reserved value a voice block's `bot` field takes to mean the bot the deployment's operator
/// provides, whatever bots the organisation has of its own.
///
/// Bot ids are random UUIDs, so this can never be one; every place that accepts a bot id checks for a UUID
/// first (see the placed-call route), and nothing mints this as an id.
pub const OPERATOR_VOICE_BOT: &str = "operator";

impl VoiceBotId {
    /// Whether this is the reserved [`OPERATOR_VOICE_BOT`] value rather than one of the organisation's bots.
    pub fn is_operator(&self) -> bool {
        self.as_str() == OPERATOR_VOICE_BOT
    }
}

string_id!(
    /// An announcement endpoint of the organisation: the HTTPS address a remote announcement asks for
    /// its audio. The flow names which endpoint it wants; where it is, and the token it is asked with,
    /// is the adapter's business.
    AnnouncementEndpointId
);

/// Why a text is not a language tag this PBX accepts.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "{0:?} is not a language tag: write a language, then optionally a script and a region, such as en, zh-Hant, en-GB or es-419"
)]
pub struct LanguageTagError(String);

/// A BCP 47 (RFC 5646) language tag, in the subset a spoken language needs: a language of two or three
/// letters, then optionally a script of four letters, then optionally a region of two letters or three
/// digits (`en`, `zh-Hant`, `en-GB`, `es-419`, `sr-Latn-RS`).
///
/// **Case is normalised on the way in** (language lower, script title-case, region upper), so `EN-gb` and
/// `en-GB` are one tag and compare equal. Variants, extensions, private use and grandfathered tags are
/// refused rather than carried along unchecked: nothing that consumes a spoken language can use them, and a
/// tag that is accepted but never understood is a trap. Validation is hand-written and needs no registry,
/// so a well-formed tag for a language nobody speaks is accepted; this checks the shape, not the subtag
/// registry.
///
/// Serialised as a plain string, and read back through the same check.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct LanguageTag(String);

impl LanguageTag {
    /// Check and normalise `text` as a language tag.
    pub fn parse(text: &str) -> Result<Self, LanguageTagError> {
        let refused = || LanguageTagError(text.to_owned());
        let mut subtags = text.split('-');
        let language = subtags.next().ok_or_else(refused)?;
        if !(2..=3).contains(&language.len())
            || !language.bytes().all(|byte| byte.is_ascii_alphabetic())
        {
            return Err(refused());
        }
        let mut tag = language.to_ascii_lowercase();
        let mut next = subtags.next();
        if let Some(script) = next.filter(|subtag| {
            subtag.len() == 4 && subtag.bytes().all(|byte| byte.is_ascii_alphabetic())
        }) {
            let mut letters = script.to_ascii_lowercase();
            letters[..1].make_ascii_uppercase();
            tag.push('-');
            tag.push_str(&letters);
            next = subtags.next();
        }
        if let Some(region) = next {
            let alphabetic =
                region.len() == 2 && region.bytes().all(|byte| byte.is_ascii_alphabetic());
            let numeric = region.len() == 3 && region.bytes().all(|byte| byte.is_ascii_digit());
            if !alphabetic && !numeric {
                return Err(refused());
            }
            tag.push('-');
            tag.push_str(&region.to_ascii_uppercase());
            next = subtags.next();
        }
        if next.is_some() {
            return Err(refused());
        }
        Ok(Self(tag))
    }

    /// The tag as a string slice, in its normal case.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for LanguageTag {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::str::FromStr for LanguageTag {
    type Err = LanguageTagError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl<'de> Deserialize<'de> for LanguageTag {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_as_the_bare_string() {
        assert_eq!(NodeId::new("n1").to_string(), "n1");
        assert_eq!(ExtensionId::from("204").as_str(), "204");
    }

    #[test]
    fn serializes_transparently_as_a_json_string() {
        let json = serde_json::to_string(&PromptId::from("main-menu")).expect("serialize");
        assert_eq!(json, "\"main-menu\"");
        let back: PromptId = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, PromptId::from("main-menu"));
    }

    #[test]
    fn different_id_types_with_the_same_text_are_still_equal_within_their_type() {
        assert_eq!(MailboxId::new("general"), MailboxId::from("general"));
        assert_ne!(ScheduleId::new("a"), ScheduleId::new("b"));
    }

    #[test]
    fn language_tags_that_are_well_formed_are_accepted_and_normalised() {
        for (given, normal) in [
            ("en", "en"),
            ("EN", "en"),
            ("nl", "nl"),
            ("fil", "fil"),
            ("zh-Hant", "zh-Hant"),
            ("zh-hant", "zh-Hant"),
            ("ZH-HANT", "zh-Hant"),
            ("en-GB", "en-GB"),
            ("en-gb", "en-GB"),
            ("es-419", "es-419"),
            ("sr-Latn-RS", "sr-Latn-RS"),
            ("sr-latn-rs", "sr-Latn-RS"),
        ] {
            let tag = LanguageTag::parse(given).unwrap_or_else(|error| panic!("{given}: {error}"));
            assert_eq!(tag.as_str(), normal, "{given}");
            assert_eq!(tag.to_string(), normal);
        }
        assert_eq!(
            LanguageTag::parse("EN-gb").expect("tag"),
            LanguageTag::parse("en-GB").expect("tag")
        );
    }

    #[test]
    fn language_tags_that_are_not_in_the_accepted_subset_are_refused() {
        for bad in [
            "",
            "e",
            "english",
            "e1",
            "en_GB",
            "en-",
            "-en",
            "en--GB",
            "en-G",
            "en-GBR",
            "en-41",
            "en-4194",
            "es-4190",
            "zh-Han",
            "zh-Hant-",
            "zh-Hant-TW-x",
            "en-GB-oxendict",
            "en-US-u-ca-gregory",
            "x-private",
            "i-klingon",
            "en-GB-GB",
            "en-Latn-Latn",
            " en",
            "en ",
            "e\u{301}n",
            "en\n",
        ] {
            assert!(LanguageTag::parse(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn a_language_tag_serialises_as_a_string_and_is_checked_on_the_way_back_in() {
        let tag = LanguageTag::parse("en-gb").expect("tag");
        assert_eq!(serde_json::to_string(&tag).expect("serialize"), "\"en-GB\"");
        let back: LanguageTag = serde_json::from_str("\"EN-gb\"").expect("deserialize");
        assert_eq!(back, tag);
        assert!(serde_json::from_str::<LanguageTag>("\"english\"").is_err());
        assert!(serde_json::from_str::<LanguageTag>("3").is_err());
    }
}
