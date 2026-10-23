//! How the media engine treats a voice bot's audio: who owns turn taking on the call.
//!
//! Every bot used to get the same treatment: noise suppression, echo cancellation, the engine's neural
//! speech detector reporting the caller's speech edges, barge-in flushing the bot's playout the instant the
//! caller talks, and a 16 kHz wire. That is right for a bot that leans on the engine for its turns, and wrong
//! for one whose model does its own speech detection and interruption (a speech-to-speech model, typically):
//! it then has two detectors on one stream that disagree, the engine's barge-in flushing audio the bot still
//! meant to play, and noise suppression applied twice, which damages speech rather than cleaning it.
//!
//! The split this setting draws: telephony owns what the line needs (echo, timing, the wire rate), and the
//! bot owns conversation behaviour when it says it does. Each setting is a media profile siphon-sip has
//! rendered ([`crate::siphon_sip::voice_bot_profile_name`]), chosen per call at hand-over from the bot's
//! setting and the caller's origin. What the bot is told is carried in its brief
//! ([`crate::voice_sessions::SessionBrief::media`]), so it can check the line is what it was built for.

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Which of the three media treatments a bot's leg gets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotMedia {
    /// The engine owns turn taking: noise suppression, echo cancellation, the neural speech detector,
    /// barge-in and a 16 kHz wire. What every bot had before this setting existed.
    #[default]
    EngineTurns,
    /// The bot owns turn taking: echo cancellation and the 16 kHz wire stay, the suppressor, the detector
    /// and barge-in go.
    BotTurns,
    /// Nothing but the 16 kHz wire: the bot gets the caller's audio as it arrived.
    Raw,
}

impl BotMedia {
    /// Every setting, in the order a picker lists them.
    pub const ALL: [Self; 3] = [Self::EngineTurns, Self::BotTurns, Self::Raw];

    /// The name stored and sent.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EngineTurns => "engine_turns",
            Self::BotTurns => "bot_turns",
            Self::Raw => "raw",
        }
    }

    /// What a bot set to this hears and gets from the engine, in a sentence a console prints as it stands.
    /// Here rather than in the browser, because it describes the profile the renderer writes, and a copy
    /// written anywhere else drifts from it.
    pub fn describes(self) -> &'static str {
        match self {
            Self::EngineTurns => {
                "The media engine runs the turns: it cleans up background noise, cancels echo, tells the bot when the caller starts and stops speaking, and stops the bot's audio the moment the caller talks over it."
            }
            Self::BotTurns => {
                "The bot runs its own turns: the media engine still cancels echo, but sends no speech events, never cuts the bot's audio off, and leaves noise alone. For a model that detects speech and interruptions itself."
            }
            Self::Raw => {
                "The bot gets the caller's audio exactly as it arrived, at 16 kHz: no echo cancellation, no noise suppression, no speech events and no barge-in."
            }
        }
    }

    /// The setting a stored value names. The table's CHECK keeps anything else out, so a value this does not
    /// know is a row written past the release.
    pub fn from_stored(stored: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|media| media.as_str() == stored)
            .ok_or_else(|| Error::Corrupt {
                what: "voice bot media",
                reason: format!("{stored:?} is not a media setting this release knows"),
            })
    }
}

/// One setting as a console offers it: the setting and what it does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct MediaDescription {
    pub media: BotMedia,
    /// [`BotMedia::describes`], printed as it stands.
    pub describes: &'static str,
}

/// Every setting, in the order a picker lists them, with what each does.
pub fn descriptions() -> Vec<MediaDescription> {
    BotMedia::ALL
        .into_iter()
        .map(|media| MediaDescription {
            media,
            describes: media.describes(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_setting_reads_back_as_itself_and_nothing_else_is_taken() {
        for media in BotMedia::ALL {
            assert_eq!(BotMedia::from_stored(media.as_str()).expect("known"), media);
            assert_eq!(
                serde_json::to_value(media).expect("serialize"),
                serde_json::json!(media.as_str()),
                "what is sent is what is stored"
            );
        }
        assert!(BotMedia::from_stored("everything").is_err());
        assert!(serde_json::from_str::<BotMedia>("\"turns\"").is_err());
    }

    #[test]
    fn a_bot_nobody_set_keeps_the_treatment_every_bot_had() {
        assert_eq!(BotMedia::default(), BotMedia::EngineTurns);
    }
}
