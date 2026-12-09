//! What a caller hears while a warm transfer holds them and the voice bot consults the destination.
//!
//! The backend resolves it once per transfer from the organisation's settings and its dialling plan; the
//! executor only plays what it is handed.

use serde::{Deserialize, Serialize};

use crate::ids::PromptId;

/// siphon-rtp's European ringback preset: 425 Hz, one second on and four off.
pub const RINGBACK_EUROPE: &str = "ringback_eu";
/// siphon-rtp's North American ringback preset.
pub const RINGBACK_NORTH_AMERICA: &str = "ringback_na";
/// siphon-rtp's United Kingdom ringback preset.
pub const RINGBACK_UNITED_KINGDOM: &str = "ringback_uk";

/// What a held caller hears.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "HoldAudioWire")]
#[serde(tag = "audio", rename_all = "snake_case")]
pub enum HoldAudio {
    /// The organisation's own prompt, looped.
    Prompt { prompt: PromptId },
    /// A ringback tone, looped: `tone` is a siphon-rtp preset name.
    Ringback { tone: String },
    /// Nothing, because the organisation asked for silence.
    Silence,
}

impl Default for HoldAudio {
    fn default() -> Self {
        Self::Ringback {
            tone: RINGBACK_EUROPE.to_owned(),
        }
    }
}

/// What a document may hold in place of a [`HoldAudio`]: the tagged form, or what the field was before
/// ringback existed, a bare prompt id or `null`, so a stored or scripted transfer written earlier still reads.
#[derive(Deserialize)]
#[serde(untagged)]
enum HoldAudioWire {
    Tagged(TaggedHoldAudio),
    Prompt(PromptId),
    Unset(()),
}

#[derive(Deserialize)]
#[serde(tag = "audio", rename_all = "snake_case")]
enum TaggedHoldAudio {
    Prompt { prompt: PromptId },
    Ringback { tone: String },
    Silence,
}

impl From<HoldAudioWire> for HoldAudio {
    fn from(wire: HoldAudioWire) -> Self {
        match wire {
            HoldAudioWire::Tagged(TaggedHoldAudio::Prompt { prompt })
            | HoldAudioWire::Prompt(prompt) => Self::Prompt { prompt },
            HoldAudioWire::Tagged(TaggedHoldAudio::Ringback { tone }) => Self::Ringback { tone },
            HoldAudioWire::Tagged(TaggedHoldAudio::Silence) => Self::Silence,
            HoldAudioWire::Unset(()) => Self::default(),
        }
    }
}

impl HoldAudio {
    /// What an organisation's settings come to: its prompt if it set one, else silence if it asked for
    /// silence, else the ringback of its country. `country_code` is the dialling plan's calling code without
    /// the `+`; an organisation with no plan gets the European tone.
    pub fn resolve(
        hold_prompt: Option<PromptId>,
        silent_hold: bool,
        country_code: Option<&str>,
    ) -> Self {
        match hold_prompt {
            Some(prompt) => Self::Prompt { prompt },
            None if silent_hold => Self::Silence,
            None => Self::Ringback {
                tone: ringback_for(country_code).to_owned(),
            },
        }
    }

    /// Whether the caller hears something that has to be stopped when the hold ends.
    pub fn plays(&self) -> bool {
        !matches!(self, Self::Silence)
    }
}

/// The ringback preset for a calling code (digits, no `+`): `1` is North American, `44` is British, and
/// every other code, or none, is European.
pub fn ringback_for(country_code: Option<&str>) -> &'static str {
    match country_code {
        Some("1") => RINGBACK_NORTH_AMERICA,
        Some("44") => RINGBACK_UNITED_KINGDOM,
        _ => RINGBACK_EUROPE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_ringback_preset_follows_the_calling_code() {
        let table = [
            (Some("1"), RINGBACK_NORTH_AMERICA),
            (Some("44"), RINGBACK_UNITED_KINGDOM),
            (Some("31"), RINGBACK_EUROPE),
            (Some("49"), RINGBACK_EUROPE),
            (Some(""), RINGBACK_EUROPE),
            (None, RINGBACK_EUROPE),
        ];
        for (code, tone) in table {
            assert_eq!(ringback_for(code), tone, "calling code {code:?}");
        }
    }

    #[test]
    fn a_hold_prompt_wins_over_silence_and_ringback() {
        let prompt = PromptId::from("hold");
        for silent in [false, true] {
            assert_eq!(
                HoldAudio::resolve(Some(prompt.clone()), silent, Some("1")),
                HoldAudio::Prompt {
                    prompt: prompt.clone()
                },
                "silent_hold {silent}"
            );
        }
    }

    #[test]
    fn silent_hold_without_a_prompt_is_silence_and_without_it_the_regional_ringback() {
        assert_eq!(
            HoldAudio::resolve(None, true, Some("44")),
            HoldAudio::Silence
        );
        assert_eq!(
            HoldAudio::resolve(None, false, Some("44")),
            HoldAudio::Ringback {
                tone: RINGBACK_UNITED_KINGDOM.to_owned()
            }
        );
        assert!(!HoldAudio::Silence.plays());
        assert!(HoldAudio::default().plays());
    }

    #[test]
    fn a_transfer_written_before_ringback_existed_still_reads() {
        let prompt: HoldAudio = serde_json::from_str("\"hold\"").expect("bare prompt id");
        assert_eq!(
            prompt,
            HoldAudio::Prompt {
                prompt: PromptId::from("hold")
            }
        );
        let unset: HoldAudio = serde_json::from_str("null").expect("null");
        assert_eq!(unset, HoldAudio::default());
        let tagged = serde_json::to_string(&HoldAudio::Silence).expect("serialise");
        assert_eq!(tagged, r#"{"audio":"silence"}"#);
        let back: HoldAudio = serde_json::from_str(&tagged).expect("tagged");
        assert_eq!(back, HoldAudio::Silence);
        // The public simulate API's own leg, written with the key it had before: a prompt, a null and none.
        let leg = |hold: &str| -> HoldAudio {
            let text = format!(
                r#"{{"leg":"consult","target":{{"to":"extension","extension":"201"}},"summary":"s"{hold}}}"#
            );
            match serde_json::from_str(&text).expect("a consult leg") {
                crate::executor::TransferLeg::Consult { hold, .. } => hold,
                other => panic!("not a consult: {other:?}"),
            }
        };
        assert_eq!(
            leg(r#","hold_prompt":"hold""#),
            HoldAudio::Prompt {
                prompt: PromptId::from("hold")
            }
        );
        assert_eq!(leg(r#","hold_prompt":null"#), HoldAudio::default());
        assert_eq!(leg(""), HoldAudio::default());
        assert_eq!(leg(r#","hold":{"audio":"silence"}"#), HoldAudio::Silence);
    }
}
