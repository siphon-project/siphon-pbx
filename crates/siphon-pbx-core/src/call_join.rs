//! A Listen step's listener bringing a voice bot into the call it is listening to.
//!
//! The listener hears a send-only copy of a call's audio and may ask the PBX, on its own session token, to
//! put one of the organisation's voice bots into the running two-party call. There are three ways in, and
//! the request names one:
//!
//!   * [`JoinMode::TakeOver`]: the bot replaces one party. The party it replaced hears the bot, and the
//!     other party hears hold music or silence until the bot lets go.
//!   * [`JoinMode::Join`]: the bot is a third voice on the call, heard by both parties and hearing both.
//!   * [`JoinMode::Whisper`]: the bot speaks to one party only, and the other cannot hear it.
//!
//! **What leaves the machine.** The bot is reached exactly as a voice block's is (the same endpoint, the same
//! screening of its address, the same per-bot secret), so everything a bot on a call is sent, a join sends:
//! the audio of the party or parties it is given, the brief (call id, what the bot's `context` setting
//! allows, and the `reason` the listener gave), and nothing else. A listener that is not itself the bot
//! being joined is therefore choosing which of the organisation's endpoints gets the call's audio, which is
//! why the bot must be one the organisation configured and the request must carry the listener's own token.

use serde::{Deserialize, Serialize};

use crate::voice_sessions::Reply;

/// The longest reason a listener may give for a join, in characters. It goes into the bot's brief and the
/// call's record, so it is bounded where it enters.
pub const MAX_JOIN_REASON: usize = 500;

/// How the bot enters the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinMode {
    /// The bot replaces one party of the call.
    TakeOver,
    /// The bot becomes a third voice both parties hear.
    Join,
    /// The bot speaks to one party only.
    Whisper,
}

impl JoinMode {
    /// The word the request, the bot's brief, the engine and the call's record all use.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TakeOver => "take_over",
            Self::Join => "join",
            Self::Whisper => "whisper",
        }
    }
}

/// One of the two parties of a bridged call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JoinParty {
    /// The party that placed the call: the call's first leg.
    Caller,
    /// The party the call was connected to. On a call to the organisation's own phone this is the phone.
    Callee,
}

impl JoinParty {
    /// The PBX's word for the party, in the API, the call's path and the bot's brief. The control plane's
    /// is `offerer` or `answerer`, which the live adapter maps it to.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Caller => "caller",
            Self::Callee => "callee",
        }
    }

    /// The party that is not this one.
    pub fn other(self) -> Self {
        match self {
            Self::Caller => Self::Callee,
            Self::Callee => Self::Caller,
        }
    }
}

/// What the party a take-over leaves behind hears while the bot has the other one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OtherParty {
    /// The organisation's hold music, looped until the bot lets go.
    #[default]
    Hold,
    /// Nothing at all.
    Silence,
}

/// What the request settles to once the mode has been read against the party: a take-over names the party it
/// replaces, a join names none, and a whisper names its target, defaulting to the organisation's own side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinPlan {
    pub mode: JoinMode,
    /// The party replaced (take-over) or whispered to (whisper); `None` for a three-way join.
    pub party: Option<JoinParty>,
}

/// Why a request's `mode` and `party` do not go together.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PlanError {
    /// A take-over replaces a party, and says which.
    #[error("a take_over names the party it replaces")]
    TakeOverNeedsAParty,
    /// A join is heard by both parties, so there is no party to name.
    #[error("a join is heard by both parties and names none")]
    JoinTakesNoParty,
}

impl JoinPlan {
    /// Read `party` against `mode`: required for a take-over, forbidden for a join, and a whisper's target
    /// (the callee, the organisation's own side, when absent).
    pub fn settle(mode: JoinMode, party: Option<JoinParty>) -> Result<Self, PlanError> {
        let party = match (mode, party) {
            (JoinMode::TakeOver, None) => return Err(PlanError::TakeOverNeedsAParty),
            (JoinMode::TakeOver, Some(party)) => Some(party),
            (JoinMode::Join, Some(_)) => return Err(PlanError::JoinTakesNoParty),
            (JoinMode::Join, None) => None,
            (JoinMode::Whisper, party) => Some(party.unwrap_or(JoinParty::Callee)),
        };
        Ok(Self { mode, party })
    }
}

/// What a bot that has joined a call is told about why, in its brief.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct JoinBrief {
    pub mode: JoinMode,
    /// The party replaced or whispered to; left out of a three-way join's.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub party: Option<JoinParty>,
    /// What the listener said the join is for, so the bot can open with the right sentence. Empty when the
    /// listener gave none.
    pub reason: String,
}

/// A listener's request to bring a bot into the call, and where its answer goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinRequest {
    /// One of the organisation's voice bots by id, or the reserved `operator`.
    pub bot: String,
    pub mode: JoinMode,
    pub party: Option<JoinParty>,
    /// A take-over's treatment of the party left behind; meaningless for the other modes.
    pub other_party: OtherParty,
    pub reason: String,
    pub reply: JoinReply,
}

/// Where a join request is answered.
pub type JoinReply = Reply<JoinAnswer>;

/// Why a join was not done. Each leaves the call exactly as it was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JoinRefusal {
    /// The call has not been answered, so there is nothing to join.
    NotAnswered,
    /// The call is answered but has no second party yet: it is in a prompt, a menu or a queue, or still
    /// ringing.
    NoAnswerer,
    /// A voice bot already holds the call's audio.
    BotOnTheCall,
    /// A bot has already been brought in and has not let go.
    AlreadyJoined,
    /// The call is in the middle of something that owns its media: a queue, a transfer's consult, a
    /// translation or a pickup.
    CallBusy,
    /// The bot is not one the organisation can reach: gone, not configured, or the operator provides none.
    BotUnavailable,
    /// The request is not one this call can serve as asked.
    BadRequest,
    /// The media engine of this deployment does not offer joining.
    Unsupported,
    /// The media engine refused for the state the call's media is in (a leg seated, a handshake or a
    /// renegotiation under way, bundled video, a playback that would cut the bot).
    InvalidState,
    /// The call could not be served for a reason that is the deployment's: said in the log.
    NotServed,
}

impl JoinRefusal {
    /// The machine-readable reason a listener reads.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NotAnswered => "not_answered",
            Self::NoAnswerer => "no_answerer",
            Self::BotOnTheCall => "bot_on_the_call",
            Self::AlreadyJoined => "already_joined",
            Self::CallBusy => "call_busy",
            Self::BotUnavailable => "bot_unavailable",
            Self::BadRequest => "bad_request",
            Self::Unsupported => "unsupported",
            Self::InvalidState => "invalid_state",
            Self::NotServed => "not_served",
        }
    }
}

/// What a join request is answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JoinAnswer {
    /// The bot is on the call.
    Started {
        mode: JoinMode,
        party: Option<JoinParty>,
    },
    /// Nothing was done and the call is as it was.
    Refused {
        reason: JoinRefusal,
        message: String,
    },
}

/// How a joined bot's turn on the call ended, as the call's record keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinEnd {
    /// The bot said it was done.
    BotFinished,
    /// The bot said it could not serve the call.
    BotFailed,
    /// The bot's connection closed or failed.
    BotGone,
    /// The call ended with the bot still on it.
    CallEnded,
    /// The media engine said the take-over's bot took a party other than the one asked for, so it was given
    /// back at once.
    WrongParty,
}

impl JoinEnd {
    /// The words the call's record uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::BotFinished => "the bot finished",
            Self::BotFailed => "the bot could not serve the call",
            Self::BotGone => "the bot's connection ended",
            Self::CallEnded => "the call ended",
            Self::WrongParty => "the media engine gave the bot a party it was not asked for",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_take_over_needs_a_party_and_a_join_refuses_one() {
        assert_eq!(
            JoinPlan::settle(JoinMode::TakeOver, None),
            Err(PlanError::TakeOverNeedsAParty)
        );
        assert_eq!(
            JoinPlan::settle(JoinMode::TakeOver, Some(JoinParty::Caller)),
            Ok(JoinPlan {
                mode: JoinMode::TakeOver,
                party: Some(JoinParty::Caller)
            })
        );
        assert_eq!(
            JoinPlan::settle(JoinMode::Join, Some(JoinParty::Callee)),
            Err(PlanError::JoinTakesNoParty)
        );
        assert_eq!(
            JoinPlan::settle(JoinMode::Join, None),
            Ok(JoinPlan {
                mode: JoinMode::Join,
                party: None
            })
        );
    }

    #[test]
    fn a_whisper_defaults_to_the_organisations_own_side_and_keeps_a_named_party() {
        assert_eq!(
            JoinPlan::settle(JoinMode::Whisper, None).map(|plan| plan.party),
            Ok(Some(JoinParty::Callee))
        );
        assert_eq!(
            JoinPlan::settle(JoinMode::Whisper, Some(JoinParty::Caller)).map(|plan| plan.party),
            Ok(Some(JoinParty::Caller))
        );
    }

    #[test]
    fn the_wire_words_are_the_ones_the_control_plane_and_the_request_use() {
        assert_eq!(JoinMode::TakeOver.as_str(), "take_over");
        assert_eq!(JoinMode::Join.as_str(), "join");
        assert_eq!(JoinMode::Whisper.as_str(), "whisper");
        assert_eq!(JoinParty::Caller.as_str(), "caller");
        assert_eq!(JoinParty::Callee.other(), JoinParty::Caller);
        let parsed: JoinMode = serde_json::from_str("\"take_over\"").unwrap();
        assert_eq!(parsed, JoinMode::TakeOver);
        assert_eq!(OtherParty::default(), OtherParty::Hold);
    }

    #[test]
    fn a_brief_leaves_out_the_party_of_a_three_way_join() {
        let brief = JoinBrief {
            mode: JoinMode::Join,
            party: None,
            reason: "keyword heard".to_owned(),
        };
        let value = serde_json::to_value(&brief).unwrap();
        assert_eq!(value["mode"], "join");
        assert!(value.get("party").is_none());
        assert_eq!(value["reason"], "keyword heard");
    }
}
