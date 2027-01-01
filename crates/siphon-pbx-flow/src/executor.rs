//! Runs one call through a flow.
//!
//! The executor is a state machine with no I/O and no clock. It is fed timestamped [`Event`]s (a key
//! was pressed, a phone answered, a timer fired) and answers with [`Command`]s (answer, play, ring,
//! start a timer, hang up). The live backend turns commands into SIP and media actions and SIP and
//! media happenings into events; the simulator does the same against a scripted caller on a logical
//! clock. Every piece of PBX behaviour, from menu retries to ring timeouts to schedule overrides,
//! lives here once.
//!
//! Every path ends a call explicitly. A missing cable, a missing schedule or a runaway loop becomes a
//! traced [`Outcome::FlowError`] and a hang-up, never a call left with nothing driving it.

mod prepared_dial;

use std::collections::BTreeMap;
use std::sync::Arc;

use jiff::Timestamp;
use serde::Serialize;

use crate::directory::{Directory, ForwardTarget, Forwarding, VoiceBotChoice, choose_voice_bot};
use crate::hold::HoldAudio;
use crate::ids::{
    AnnouncementEndpointId, ExtensionId, FlowId, LanguageTag, MailboxId, NodeId, PortId, PromptId,
    QueueId, ToggleId, TransferDestinationName, TrunkId, VoiceBotId,
};
use crate::model::{
    Block, BlockKind, BotPool, CallHandlingChange, CalleeLanguage, CallerId, DivertReason,
    DivertTarget, Flow, IvrMenu, ListenChannels, ListenDirection, MailboxOwner, OwnMailbox,
    PickUpFrom, RejectCause, RingStrategy, Ringing, ToggleSetting, ValueSource, VoicemailTarget,
    port, variable,
};
use crate::numbers::{self, NumberForm};
use crate::queue::{FailoverReason, QueueAgent};
use crate::schedule::ScheduleOutcome;

pub use prepared_dial::DialPorts;
use prepared_dial::ToDial;

/// How many times one call may be forwarded on from an extension's own settings before the chain is cut.
///
/// Forwards are set per extension by different people, so a ring of them (A to B, B back to A) cannot be
/// refused when it is set, only when the call runs. The call then leaves by the port the forward that was
/// refused would have been the answer to (busy, no answer, or unavailable), as though the last extension
/// had simply not been forwarded.
pub const MAX_FORWARD_HOPS: u8 = 5;

/// How many blocks a call may pass through without waiting for anything. The validator already
/// refuses loops of instant blocks; this bounds a flow that was never validated.
pub const MAX_INSTANT_STEPS: u32 = 256;

/// How many times one call may be handed from flow to flow. Two flows that hand a call to each other
/// would otherwise pass it back and forth for as long as the adapter answers; the validator cannot see
/// that, because it checks one flow at a time against what the organisation has now.
pub const MAX_FLOW_HANDOFFS: u32 = 16;

/// How long a voicemail recording may be open and still hold no audio without that being a fault.
///
/// A caller who hangs up on the beep leaves an empty recording, and so does a media engine that never
/// gets a frame it can put in the file. The two are the same empty WAV, and nothing on the control
/// rail says which: the packet counters that would settle it are in the media engine's own call
/// summary, which never reaches a control application. So the discriminator is the only measure that
/// is available — how long the recording was open, which the backend reports with the event.
///
/// Three seconds, set from both sides. A caller who hears the beep and decides against leaving a
/// message hangs up within a second or two, so anything shorter than that would call an ordinary
/// change of mind a fault. And at the 20 ms packetisation every codec on a SIP call uses, three
/// seconds is a hundred and fifty packets: a recorder that received one of them writes a non-zero
/// length, so an empty file past that mark is not a quiet caller, it is audio that went missing.
/// Against the live fault this was written for it still has room to spare — that recording was open
/// for 10.9 s — and messages that did record on the same deployment ran 4.3 s to 7.1 s.
const EMPTY_RECORDING_GRACE_MS: u64 = 3_000;

/// How long a call waits after being answered before the caller hears the first audio.
///
/// A leg that has just been answered is not carrying audio yet. The far end has to start sending,
/// this side's jitter buffer has to fill, and on a leg behind NAT the relay has nowhere to send until
/// the peer's own packets arrive and it latches onto where they came from — which costs a further
/// round trip after the answer. Audio played into that window is not heard, and what the caller loses
/// is the *front* of it: the first word of a greeting, or the whole of a beep, which is short enough
/// to fall inside the window entirely and leave a caller waiting for a cue that already happened.
///
/// A second and a half. Under a second leaves nothing for the round trip a relayed leg needs on top
/// of the answer; over two and a caller who has just been picked up starts to wonder whether the call
/// dropped, and may say "hello?" over the greeting. A constant rather than a setting: the number
/// follows from how long a media path takes to come up, which is not something an administrator of
/// one organisation knows better than this file does, and a knob here would only ever be turned by
/// someone debugging the media path itself.
pub const MEDIA_SETTLE_MS: u64 = 1_500;

/// How long a block waits for the backend to pick a bot of its pool. The backend reads a few counters and
/// answers at once; this is the backstop for one that does not, so a caller is never left waiting on a
/// choice nothing will make. The block takes `unavailable`.
pub const POOL_CHOICE_MS: u64 = 5_000;

/// How long a mailbox waits between its greeting finishing and the beep.
///
/// The beep is the caller's cue to start speaking, and it only reads as a cue if it arrives as a
/// separate thing from the greeting. A beep on the tail of "leave a message after the tone" is either
/// missed altogether or lands while the caller is still listening to the end of the sentence, so they
/// talk over it and the opening of their message is lost. There is a mechanical side as well: the
/// greeting's last syllable is still in the caller's jitter buffer for a couple of hundred
/// milliseconds after the engine has finished sending it, so a beep sent the instant playback
/// finishes overlaps audio the caller has not heard yet.
///
/// Two seconds, deliberately longer than [`MEDIA_SETTLE_MS`] and deliberately a separate number.
/// That one waits for a media path to come up; this one is the pause a person leaves before the tone.
/// They are different measurements that happen to be close in length, and the moment either needs
/// tuning they move apart, so they are never the same constant.
///
/// It takes nothing off the caller: the mailbox's length limit and the message's recorded duration
/// both start when recording starts, which is after the beep has finished playing.
pub const VOICEMAIL_BEEP_GAP_MS: u64 = 2_000;

// The two pauses are separate numbers answering separate problems, and the beep's is the longer of
// them. Checked at compile time so nobody can quietly tune one past the other, or collapse them into
// a single value, without reading why they are two.
const _: () = {
    if VOICEMAIL_BEEP_GAP_MS <= MEDIA_SETTLE_MS {
        panic!("the gap before a mailbox beep has to be longer than the settling pause");
    }
};

/// How many keys pressed during the settling pause are kept for the audio that follows.
///
/// A caller who knows a menu dials straight through it, and a pause added for everyone else must not
/// swallow what they pressed. Four is more than the longest option any menu here offers; a phone that
/// sends more than that into a second and a half of silence is not a caller making a choice, so the
/// rest are dropped rather than replayed into a menu one at a time.
const MAX_EARLY_KEYS: usize = 4;

/// Who is calling, and what they dialled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallInfo {
    /// The caller's number as the call delivered it. The executor reads it against the organisation's
    /// dialling plan for `caller.number` and `caller.national`, and keeps it as `caller.delivered`.
    pub caller_number: String,
    /// Whether the caller asked for their identity to be withheld. A withheld caller's number is left as
    /// delivered: it is not read into other forms.
    pub caller_withheld: bool,
    pub caller_name: String,
    pub dialled_number: String,
    /// The trunk the call arrived over and the number it was placed to there, when it arrived over one of the
    /// organisation's trunks: what a dial out set to try the inbound trunk first, or to present the called
    /// number, reads. `None` for every other call.
    pub inbound: Option<InboundLeg>,
}

/// The leg a call arrived on, over one of the organisation's trunks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct InboundLeg {
    pub trunk: TrunkId,
    /// The number the caller dialled, as the organisation's inbound lookup matched it (E.164 where it could
    /// be read), which is not the number the flow is dialling out to.
    pub called_number: String,
}

/// A timer the executor asked for; events carry it back so a stale timer is recognised.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(transparent)]
pub struct TimerId(pub u64);

/// Tones the executor can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Tone {
    /// The short tone before a voicemail recording starts.
    Beep,
}

/// How long a cold transfer rings an extension, or a ring of extensions, before it gives up and the
/// caller is back with the bot. A destination names no ring time of its own, so this is the one place
/// it is decided; a number takes the ring time its organisation's outbound flow gives it instead.
pub const TRANSFER_RING_MS: u64 = 30_000;

/// The longest a cold transfer may ring, whatever its outbound flow asks for. The bot is holding a
/// request open for the verdict, and the route that holds it is bounded above this.
pub const MAX_TRANSFER_RING_MS: u64 = 120_000;

/// How long a REFER may go without a verdict before the transfer is given up and the caller is back
/// with the bot. RFC 3515 puts the outcome on the REFER's implicit subscription, which a far side may
/// simply never report on; nothing else ends the wait.
pub const REFER_VERDICT_MS: u64 = 60_000;

/// How long a warm transfer's consult may go on, past its ring, before it is given up and the caller is
/// back with the bot.
///
/// **The whole of a warm transfer is bounded by its ring time plus this**, on one timer the executor keeps
/// from the moment the consult is placed: the destination's phone rings for at most the ring time (the
/// backend's own ring timeout reports a no-answer first), and the bot that answered it then has this long
/// to say who is calling and why and to hear whether the destination takes the call. A caller is on hold
/// for all of it, and a consult that drags on past a minute is a destination that is not deciding; the
/// caller is better served by the bot saying so than by more music. So the timer firing is never a call
/// left on hold: it hangs the consult up and gives the caller back to the bot.
pub const CONSULT_MS: u64 = 60_000;

/// Where a warm transfer's consult goes, already authorised and resolved by the backend: one person,
/// because a consult asks one person whether they take the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum ConsultTarget {
    /// One of the organisation's extensions, rung at every phone registered for it.
    Extension { extension: ExtensionId },
    /// A number outside, through these trunks as the organisation's outbound flow decided.
    Number {
        trunks: Vec<TrunkId>,
        number: String,
        caller_id: CallerId,
    },
}

impl ConsultTarget {
    /// The extension a consult rings, where it rings one: what the call's record names once it connects.
    fn extension(&self) -> Option<&ExtensionId> {
        match self {
            Self::Extension { extension } => Some(extension),
            Self::Number { .. } => None,
        }
    }
}

/// Where a voice bot's transfer goes, already authorised and resolved by the backend.
///
/// **The executor never decides whether a transfer is allowed.** That needs the organisation's
/// destinations, its any-number setting and its outbound flow, all storage the executor has none of;
/// the backend checks the bot's request against them and hands over only what passed, in the form a
/// command can carry. What the executor owns is the rest: placing it beside the bot, the deadline, the
/// verdict and what the call does after it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(tag = "leg", rename_all = "snake_case")]
pub enum TransferLeg {
    /// Ring these extensions together, while the caller stays with the bot (a cold transfer to an
    /// extension or to a ring of extensions).
    Ring { targets: Vec<ExtensionId> },
    /// Place the call out through these trunks, as the organisation's outbound flow decided, while the
    /// caller stays with the bot (a cold transfer to a number).
    DialOut {
        trunks: Vec<TrunkId>,
        number: String,
        caller_id: CallerId,
    },
    /// Ask the caller's own side to place the call itself, with a SIP REFER naming `to`.
    Refer { to: String },
    /// Hold the caller with `hold` looping (a prompt, a ringback tone or silence), and have the bot call
    /// `target` on a consult of its own to ask whether it takes the call, telling it `summary` (a warm
    /// transfer).
    Consult {
        target: ConsultTarget,
        summary: String,
        #[serde(default, alias = "hold_prompt")]
        hold: HoldAudio,
    },
    /// Take the caller off the bot and put them in `queue` (a cold transfer to a queue). The request is answered
    /// [`TransferVerdict::Queued`] at once and the bot's session stays open while the caller waits: an agent
    /// answering is a completed transfer, the wait running out leaves the block by `queue_failover`, and
    /// `breakout_key`, pressed while waiting, gives the caller back to the same bot.
    Queue {
        queue: QueueId,
        #[serde(default)]
        breakout_key: Option<char>,
    },
}

impl TransferLeg {
    /// The mode the transfer is in, as the bot asked for it and as the record keeps it.
    pub fn mode(&self) -> &'static str {
        match self {
            Self::Ring { .. } | Self::DialOut { .. } | Self::Queue { .. } => "cold",
            Self::Refer { .. } => "refer",
            Self::Consult { .. } => "warm",
        }
    }
}

/// Why a caller is handed back to a bot that already had them, told to the bot in the `metadata` of the `start`
/// frame its new socket opens with, so it can tell a returning caller from a new one before any audio flows.
/// A first attach and a warm transfer that did not go through carry none: the frame is as it always was.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Resumed {
    /// The caller pressed a queue's breakout key and left the queue the bot had sent them to.
    Breakout,
}

impl Resumed {
    /// The word the bot reads, as `metadata.resumed`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Breakout => "breakout",
        }
    }
}

/// What became of a voice bot's transfer, as the bot is answered with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferVerdict {
    /// The caller is with the destination now, and no longer with the bot.
    Completed,
    /// The destination refused the call.
    Declined,
    /// The destination rang out.
    NoAnswer,
    /// The destination was busy.
    Busy,
    /// The caller's side would not carry out a REFER, or the transfer was not allowed at all.
    Refused,
    /// The transfer could not be carried out for any other reason.
    Failed,
    /// The caller is waiting in the queue the bot sent them to. The answer to a transfer to a queue, given as soon
    /// as the caller is placed; the transfer is settled later by `Completed`, `Breakout`, `Failover` or `Failed`.
    Queued,
    /// The caller pressed the queue's breakout key, left the queue and is back with the bot.
    Breakout,
    /// The queue's wait ran out (or its failover fired) and the call left the voice block.
    Failover,
}

impl TransferVerdict {
    /// The word on the wire and in the record.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Declined => "declined",
            Self::NoAnswer => "no_answer",
            Self::Busy => "busy",
            Self::Refused => "refused",
            Self::Failed => "failed",
            Self::Queued => "queued",
            Self::Breakout => "breakout",
            Self::Failover => "failover",
        }
    }
}

/// The final response a dial-out port stands for, when the flow leaves it unconnected and the far
/// end's own answer is what the caller is told. A rejection carries the carrier's code instead.
const BUSY_HERE: u16 = 486;
const REQUEST_TIMEOUT: u16 = 408;
const DECLINE: u16 = 603;
const SERVICE_UNAVAILABLE: u16 = 503;

/// Why the executor ends a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum HangupCause {
    /// The flow reached its end.
    Normal,
    /// The flow could not continue (see the trace for why).
    FlowError,
    /// The flow refused the call, and the caller is told why.
    Rejected(RejectCause),
    /// The call was placed to an extension that rejects anonymous callers (TS 24.611), and the caller
    /// withheld their identity: refused `433 Anonymity Disallowed` (RFC 5079). Not a [`RejectCause`], which a
    /// flow's author chooses for a Reject block: the extension's own setting decides this, whatever the flow
    /// says, and no flow may be drawn to send such a caller to a mailbox instead.
    AnonymityDisallowed,
    /// The call went out and the far end refused it, and the flow does not catch that: the caller
    /// hears what the carrier said rather than something this PBX made up in its place. A carrier's
    /// answer is final — there is nowhere else for the call to go — so relaying it is more use to the
    /// caller than any fixed refusal, which is why those ports may be left unconnected.
    Relayed { code: u16 },
}

/// How long the flow waits for the transcription to be attached before carrying on without it.
///
/// Attaching is one control verb to the signalling side and one from there to the media engine, on
/// loopback in the deployment this is built for, so it is milliseconds when it works. This is therefore
/// not a tuning knob but the point at which something is wrong, and the caller must not be held for it:
/// a transcript is worth none of a caller's patience, so the call takes the `failed` port and goes on.
/// Two seconds is long enough that a busy engine is not mistaken for a broken one.
pub const TRANSCRIPTION_START_MS: u64 = 2_000;

/// How long the flow waits for a listener's copy to be started before carrying on without it. The same
/// reasoning as [`TRANSCRIPTION_START_MS`] and the same number: one control verb to the signalling side and
/// one from there to the engine, and the caller is not made to wait on a copy of their own call.
pub const LISTEN_START_MS: u64 = 2_000;

/// How long a Translate step waits to be told the organisation has a translator. Asking is a lookup of
/// the organisation's configuration, so the reasoning of [`TRANSCRIPTION_START_MS`] applies and the
/// number is the same.
pub const TRANSLATION_START_MS: u64 = 2_000;

/// How long the flow waits for an override to be written before carrying on without it.
///
/// One write to the organisation's own storage, so the same reasoning as the transcription deadline
/// above: not a tuning knob, but the point at which something is wrong. What it exists for is the
/// adapter that never answers at all — without it the caller would sit listening to nothing with no
/// block driving the call, and a stuck call is a bug. On expiry the block takes its `failed` port, so a
/// flow that wires it says what the caller hears when the switch did not move.
pub const OVERRIDE_SET_MS: u64 = 2_000;

/// How long the flow waits for an extension's call handling to be changed before taking the block's
/// `failed` port. One transaction in the organisation's own storage, so the same reasoning and the same
/// number as [`OVERRIDE_SET_MS`].
pub const CALL_HANDLING_MS: u64 = 2_000;

/// How long the flow waits for the call's recording to be started before carrying on without it.
///
/// The same reasoning as [`TRANSCRIPTION_START_MS`], and deliberately the same number: starting a
/// recording is one control verb and one engine call on loopback, so this is the point at which
/// something is wrong rather than a knob. The caller is not held for it.
///
/// It is **not** the same decision as what to do when it fails, which is the block's `failed` port and
/// the author's to make: a flow may well carry on unrecorded, and a flow that must not may hang up there.
pub const RECORDING_START_MS: u64 = 2_000;

/// How long the flow waits for a pickup to be carried out before giving up on it.
///
/// Much longer than the other backstops here, and for a reason that is in the mechanism rather than in
/// anybody's taste: taking a ringing call over means stopping the phones that were rung *first*, and the
/// control plane holds its answer to that until the ring it ended has reported — bounded upstream at
/// five seconds — before this call can be answered and the two parties joined. So anything under that
/// would give up on pickups that were going to succeed.
///
/// It is a backstop against an adapter that never answers at all, not a budget: a pickup that works
/// reports in well under a second, and what this prevents is a caller left listening to nothing with no
/// block driving the call.
pub const PICK_UP_MS: u64 = 10_000;
/// One option a voice block offers, as the executor hands it to the backend.
///
/// Both halves travel, because both are needed and for different things: the port is what the executor
/// matches a report against, and the description is what lets whatever is listening tell two options
/// apart. Passing the port alone was a bug — an operator could write a description, the flow stored it and
/// the validator checked it, and nothing ever received it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceOption {
    pub port: PortId,
    /// What the option covers. Empty where the port's own name says it.
    pub description: String,
}

/// What the executor asks the backend to do.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum Command {
    /// Answer the caller (media starts flowing). Issued once, before the first prompt.
    Answer,
    /// Play a prompt to the caller; [`Event::PlaybackFinished`] follows unless it is stopped.
    Play { prompt: PromptId },
    /// Ask one of the organisation's announcement endpoints for audio for this call and play what it
    /// answers. [`Event::PlaybackFinished`] follows when it played to the end, and
    /// [`Event::RemoteAnnouncementUnavailable`] when it could not be had or could not be played.
    ///
    /// **Always answered, one way or the other.** The adapter reads the endpoint for the call's own
    /// organisation, builds the context the endpoint's setting allows, and makes the request; whatever
    /// goes wrong on the way is the unavailable event, never silence.
    PlayRemote { endpoint: AnnouncementEndpointId },
    /// Fetch the live version of one of the organisation's flows, to hand this call to.
    ///
    /// **Always answered, one way or the other:** [`Event::FlowLoaded`] with the flow as it is live now, or
    /// [`Event::FlowUnavailable`] when the organisation has no such flow or it has no live version.
    GoToFlow { flow: FlowId },
    /// Play a tone to the caller; [`Event::PlaybackFinished`] follows.
    PlayTone { tone: Tone },
    /// Stop whatever is playing. No [`Event::PlaybackFinished`] follows for it.
    StopPlayback,
    /// Ring these extensions together for at most `timeout_ms`. The backend owns the ring timeout (the
    /// signalling side rings the phones and reports the outcome), so no answer within it arrives as
    /// [`Event::RingNoAnswer`], not a timer this executor keeps.
    Ring {
        targets: Vec<ExtensionId>,
        timeout_ms: u64,
    },
    /// Stop ringing. Emitted when the flow abandons a ring for its own reason; the backend also stops
    /// ringing on its own timeout, so this is not the no-answer path.
    CancelRing,
    /// Place the call out through the first trunk that takes it, ringing for at most `timeout_ms`.
    /// The number is already in the form the carrier asked for, and the caller ID is what the far
    /// end should be told; how a trunk is reached is the adapter's business.
    DialOut {
        trunks: Vec<TrunkId>,
        number: String,
        caller_id: CallerId,
        timeout_ms: u64,
    },
    /// Place the call to a WhatsApp user, from one of the organisation's business numbers, ringing for at
    /// most `timeout_ms`. `number` is the user's, E.164. The same outcome events a [`Command::DialOut`]
    /// gets follow. The business number is the identity the call presents and the account Meta authenticates;
    /// where its password comes from, and everything about how Meta is reached, is the adapter's business.
    DialWhatsApp {
        business_number: String,
        number: String,
        timeout_ms: u64,
    },
    /// Forward the still-unanswered caller to `target`, ringing it for at most `timeout_ms`, and tell
    /// the far end that the call was diverted: which of our parties diverted it, why, and every hop it
    /// has taken already. Building the headers that say so is the backend's business; what they say is
    /// all here.
    Divert {
        /// The number the call was placed to, which begins the chain of hops.
        original_number: String,
        /// The party whose call is being forwarded: the extension that was ringing, or, where nothing
        /// had rung yet, the number the call was placed to.
        diverting_number: String,
        reason: DivertReason,
        target: DivertTo,
        timeout_ms: u64,
    },
    /// Start transcribing the call: stream a copy of the audio out while the two parties keep talking,
    /// and make a transcript of it when the call ends. [`Event::TranscriptionStarted`] follows, or
    /// [`Event::TranscriptionUnavailable`] with the reason it could not be.
    ///
    /// The copy is additive — the call keeps relaying between its two parties either way — so this never
    /// changes what either of them hears. `summarise` asks for the transcript to be summarised as well,
    /// which is a second provider and a second thing to have agreed to, so it travels with the command
    /// rather than being read from a setting somewhere else.
    StartTranscription { summarise: bool },
    /// Start streaming a copy of the call's audio to `bot`'s WebSocket: the organisation's own listener.
    /// [`Event::ListeningStarted`] follows, or [`Event::ListeningUnavailable`] with the reason it could not be.
    ///
    /// Additive like a transcript's copy, so it never changes what either party hears, and it belongs to
    /// the call until the call ends. The shape of the stream travels with the command rather than being
    /// read from a setting somewhere else, so the adapter asks the media engine for exactly what the step
    /// says.
    StartListening {
        bot: VoiceBotId,
        direction: ListenDirection,
        channels: ListenChannels,
        sample_rate: u32,
    },
    /// Translate the call between its two parties once it connects: a bot sits between them and each
    /// hears only its translation. [`Event::TranslationStarted`] follows, or
    /// [`Event::TranslationUnavailable`] with the reason there is no translator.
    ///
    /// Like a transcript it belongs to the call until the call ends, so there is no command to stop
    /// it, and it takes effect only once a ring, a queue or a dial connects the second party. Both
    /// languages travel with the command rather than being read from a setting somewhere else.
    StartTranslation {
        caller_language: LanguageTag,
        callee_language: CalleeLanguage,
    },
    /// Put one of the organisation's override toggles in a state. Answered with
    /// [`Event::OverrideSet`], or with [`Event::CommandFailed`] when it could not be written.
    SetOverride {
        toggle: ToggleId,
        state: ToggleSetting,
    },
    /// Change how the extension that is calling is handled. Answered with
    /// [`Event::CallHandlingChanged`], or with [`Event::CommandFailed`] when it could not be: an invalid
    /// target, an emergency number, a call that is not from one of the organisation's phones, or storage
    /// that would not take it.
    ///
    /// **Never names an extension.** The adapter applies it to the extension the call came from, which it
    /// knows from the checked registration, so a flow cannot aim it at somebody else's.
    ChangeCallHandling { change: CallHandlingChange },
    /// Take over a call that is ringing elsewhere in the organisation and join this caller to it.
    ///
    /// Answered with [`Event::CallPickedUp`] naming whose call was taken, with
    /// [`Event::NothingToPickUp`] when no call of the organisation was ringing, or with
    /// [`Event::CommandFailed`] when one was and could not be taken.
    ///
    /// **Three things have to happen for one of these and the adapter does them in one act**, because
    /// none of them is separately useful and a half-done pickup is a caller joined to nobody: the phones
    /// that were ringing are stopped, this caller is answered and anchored, and the two are joined. See
    /// `siphon_pbx_control::ringing`.
    PickUpACall { from: PickUpFrom },
    /// Start recording the call itself, one part at a time, each part running at most `max_secs`.
    ///
    /// Answered by [`Event::CallRecordingStarted`] once the media engine is writing, or by
    /// [`Event::CallRecordingUnavailable`] with the reason it is not. Like a transcript's copy this
    /// never changes what either party hears, so its failure is the block's `failed` port and not the
    /// call's problem.
    ///
    /// **There is no command to stop it**, and that is not an omission. A recording runs until the call
    /// ends; nothing in a flow asks for it to stop early, so a verb for that would be a command nothing
    /// emits. The adapter closes the recording as part of its own teardown.
    StartCallRecording { max_secs: u32 },
    /// Record the caller into a mailbox for at most `max_secs`.
    Record { mailbox: MailboxId, max_secs: u32 },
    /// Stop the recording early; [`Event::RecordingFinished`] follows.
    StopRecording,
    /// Hand the caller's audio to one of the organisation's voice bots and wait for it to report.
    ///
    /// The adapter does three things with this: mint the opaque session the bot names this call by,
    /// make the bot the caller's media far side, and tell the bot what it is for. `instructions` is
    /// what the bot is told to do; `options` is what it may report, empty for an open conversation.
    ///
    /// **Which bot is already decided.** A block may name none — every version published before it
    /// could — and resolving that is [`choose_voice_bot`], which the validator asks too. A call that
    /// cannot be resolved to one bot never reaches this command: it takes the block's `unavailable`
    /// port without anything being attached or answered.
    ///
    /// **`options` is carried here, and again checked here.** The adapter passes it to the bot so the
    /// bot knows what to choose from, and [`CallExecutor`] checks the report against the block's own
    /// list before routing. The bot is told the list as a courtesy; it is refused the list as a rule.
    StartVoiceBot {
        /// Which of the organisation's bots takes the call. Resolved here, from the block and the
        /// directory together, so the adapter looks a bot up by id and never decides which one.
        bot: VoiceBotId,
        instructions: String,
        options: Vec<VoiceOption>,
        /// Which of the organisation's transfer destinations the bot is told about: `None` for every one of
        /// them, as the block says. The names travel and never a target, which the adapter reads for the
        /// call's own organisation.
        #[serde(skip_serializing_if = "Option::is_none")]
        destinations: Option<Vec<TransferDestinationName>>,
        timeout_ms: u64,
        /// Whether `bot` is the one an earlier Prepare bot block already told about this call. The
        /// adapter then dials that same bot instance with the session it opened then, rather than
        /// opening a second one. Only ever true for the bot the call was prepared with: a block that
        /// resolves a different bot gets [`Command::ReleasePreparedVoiceBot`] first and `false` here.
        prepared: bool,
    },
    /// Pick one bot of a block's pool for this call, and hold a place on it.
    ///
    /// **The engine never reads the numbers the choice turns on.** Which bot is furthest below its share
    /// of the day's calls, which holds the fewest calls now, which is at its maximum: those are the
    /// backend's to read (the live adapter from Postgres, the simulator from a ledger) and it applies
    /// [`crate::distribution::choose`], the one rule, to them. `excluded` are the bots this call has
    /// already been given and that did not connect; the backend does not offer them again.
    ///
    /// Answered by [`Event::PoolBotChosen`] with the bot, whose place the backend holds until the call
    /// lets go of it, or by [`Event::PoolBotUnavailable`] when every bot is excluded, full, or not there.
    /// The backend counts the call against the bot's day **when the bot takes it** (its session
    /// connects), and never at the call's end.
    ChoosePoolBot {
        pool: BotPool,
        excluded: Vec<VoiceBotId>,
    },
    /// Tell one of the organisation's voice bots about this call so it can get ready, and keep the
    /// call ringing meanwhile.
    ///
    /// Answered by [`Event::VoiceBotReady`] once the bot says it is ready, or by
    /// [`Event::VoiceBotNotPrepared`] with the reason it is not: it refused, it could not be reached.
    /// A bot that never answers is the executor's own timer, which is why it starts one.
    ///
    /// `ring` is whether the caller should hear ringing while it waits, which is exactly whether the
    /// call is still unanswered: the executor knows, so the adapter never has to ask the call. An
    /// answered call is still prepared, it simply has no ringing to give.
    ///
    /// **Never answers the call.** Answering is the first block after this one that needs the caller
    /// to be answered, as it is for every other block.
    ///
    /// `max_wait_secs` is how long the block waits, which the bot is told so it knows how long it has.
    /// The executor's own timer is what ends the wait; the adapter only reports the number.
    PrepareVoiceBot {
        bot: VoiceBotId,
        ring: bool,
        max_wait_secs: u16,
        /// Whether the bot may answer with a number for the flow to dial, which it is told at once.
        dial: DialPorts,
    },
    /// The flow no longer wants the bot it prepared: tell the bot the call is not coming and close
    /// the session that was opened for it.
    ///
    /// Issued when the bot refused or the wait ran out, when a later voice block resolves a different
    /// bot, when a second Prepare bot block replaces the first, and when the caller hangs up while a
    /// bot is prepared or being prepared. **It is explicit there, and implicit elsewhere:** a call that
    /// ends by any other route (a ring that is answered, a flow that hangs up) takes the prepared
    /// session with it, because the adapter closes everything it opened for a call when the call ends.
    /// The explicit command exists for the cases where the call goes on, or where the bot is mid-wait
    /// and should learn at once rather than at its own deadline.
    ReleasePreparedVoiceBot,
    /// Stop a voice bot: the flow has left the block it was serving, so its session is closed and a
    /// report arriving after this names nothing. The socket itself is left where it is; see
    /// [`Command::DetachVoiceBot`] for why that is not the same decision.
    StopVoiceBot,
    /// Take the caller off the bot and put it back on the media engine's own pipeline, so prompts,
    /// keypresses, recording and a dial work on it again.
    ///
    /// **Separate from [`Command::StopVoiceBot`] on purpose, and issued later than it.** Closing a
    /// session is about the bot; handing the audio back is about the call, and the two want different
    /// timing. A bot handing the caller to another bot must *not* hand the audio back: the engine
    /// re-points a bridge in place, carrying the codec, the wire rate, the uplink processing, the source
    /// gate and the keying across, while a detach-then-attach would throw all of that away and come back
    /// on the engine's bare defaults. And a call that is ending wants neither: a BYE is legal whatever
    /// holds the media, so a detach there would be a verb issued on a call that is going away.
    ///
    /// So this is emitted by the one block that needs the engine to hold the caller's media, at the
    /// moment it needs it, and never on the way out of a voice block. See
    /// [`crate::model::BlockKind::needs_the_engines_audio`].
    DetachVoiceBot,
    /// Ring these extensions for a voice bot's cold transfer, **leaving the bot on the caller while they
    /// ring**, and join the caller to whichever answers. The same outcome events a [`Command::Ring`]
    /// gets follow.
    ///
    /// Its own command rather than a flag on `Ring`, because the two join an answer to the caller in
    /// two different ways and the backend must not guess which: an ordinary ring after a bot has had
    /// [`Command::DetachVoiceBot`] first, and one issued on a call the bot still holds is a hand-back
    /// that was forgotten. Only this command says that the bot staying on is the point.
    RingBesideTheBot {
        targets: Vec<ExtensionId>,
        timeout_ms: u64,
    },
    /// Place the call out for a voice bot's cold transfer to a number, leaving the bot on the caller
    /// while it rings. The same outcome events a [`Command::DialOut`] gets follow.
    DialOutBesideTheBot {
        trunks: Vec<TrunkId>,
        number: String,
        caller_id: CallerId,
        timeout_ms: u64,
    },
    /// Send a REFER on the caller's own leg, asking its side to call `to` itself.
    /// [`Event::ReferCompleted`] or [`Event::ReferFailed`] follows.
    Refer { to: String },
    /// Play `prompt` to the caller over and over until [`Command::StopPlayback`]: the hold music of a warm
    /// transfer, while the bot is away consulting. No [`Event::PlaybackFinished`] follows, ever, so nothing
    /// waits for one.
    PlayOnHold { prompt: PromptId },
    /// Play the ringback preset `tone` to the caller over and over until [`Command::StopPlayback`]: the
    /// hold audio of a warm transfer for an organisation with no hold prompt, so the line does not sound
    /// dead while the bot is away consulting. No [`Event::PlaybackFinished`] follows, ever, so nothing waits
    /// for one.
    PlayToneOnHold { tone: String },
    /// Place a warm transfer's consult: call `target` on a leg of its own, answered by **the same bot** on a
    /// new consult session that is told `summary`, while the caller waits on hold. Ringing lasts at most
    /// `timeout_ms`. [`Event::ConsultAnswered`], then [`Event::ConsultAccepted`] or
    /// [`Event::ConsultFailed`], follow.
    PlaceConsult {
        target: ConsultTarget,
        summary: String,
        timeout_ms: u64,
    },
    /// Join the caller to the consult's destination, which accepted: the consult's bot lets go of its leg,
    /// the two legs are bridged, and the consult session closes. [`Event::ConsultConnected`] or
    /// [`Event::ConsultFailed`] follows.
    ConnectConsult,
    /// Hang the consult's leg up and close its session: the destination did not take the call, or the
    /// caller is gone. Nothing follows; a consult already over is left alone.
    HangUpConsult,
    /// Give the caller back to the bot the flow was waiting on, on the session it already has, after a warm
    /// transfer that did not go through, or after the caller left a queue by its breakout key. `resumed` is why,
    /// for the bot's `start` frame: none after a warm transfer, [`Resumed::Breakout`] after a breakout.
    /// [`Event::VoiceUnavailable`] follows only if that fails.
    ReattachVoiceBot { resumed: Option<Resumed> },
    /// Answer the voice bot's transfer request with its verdict. Nothing reaches the call: it is the
    /// bot that is waiting on this, holding a request open.
    AnswerTransfer {
        verdict: TransferVerdict,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Put the caller in a queue; [`Event::QueueConnected`] or [`Event::QueueFailover`] follows.
    JoinQueue { queue: QueueId },
    /// Take the caller out of the queue they are waiting in.
    LeaveQueue,
    /// Fire [`Event::TimerFired`] after `after_ms`.
    StartTimer { timer: TimerId, after_ms: u64 },
    /// Forget a timer; it must not fire.
    CancelTimer { timer: TimerId },
    /// End the call.
    Hangup { cause: HangupCause },
}

/// Where a divert sends the call, with the destination already in the form it goes out in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum DivertTo {
    /// One of the organisation's own extensions, rung through the registrar.
    Extension { extension: ExtensionId },
    /// A number outside, through the first of these trunks that takes it. The number is already in the
    /// form the carrier asked for.
    Number {
        number: String,
        trunks: Vec<TrunkId>,
        caller_id: CallerId,
    },
}

impl DivertTo {
    /// What the destination is called in a trace line.
    fn describe(&self) -> String {
        match self {
            Self::Extension { extension } => format!("extension {extension}"),
            Self::Number { number, .. } => number.clone(),
        }
    }
}

/// What a divert's destination turned out to be, kept while it rings so the call's outcome names it.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DivertedTo {
    Extension(ExtensionId),
    Number(String),
}

impl DivertedTo {
    fn of(target: &DivertTo) -> Self {
        match target {
            DivertTo::Extension { extension } => Self::Extension(extension.clone()),
            DivertTo::Number { number, .. } => Self::Number(number.clone()),
        }
    }

    fn describe(&self) -> String {
        match self {
            Self::Extension(extension) => format!("extension {extension}"),
            Self::Number(number) => number.clone(),
        }
    }
}

/// A flow document the adapter loaded for a call, held by the event that delivers it.
///
/// A newtype so [`Event`] can stay `Eq`: a flow is `PartialEq` only, because its canvas positions are
/// floats. Positions come out of JSON, which cannot carry a NaN, so the equality is total for every flow
/// that has ever been stored, and nothing here compares the floats' bits.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedFlow(pub Arc<Flow>);

impl Eq for LoadedFlow {}

/// Something that happened to the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// The current prompt or tone finished playing.
    PlaybackFinished,
    /// The audio a [`Command::PlayRemote`] asked for could not be had or could not be played, and this
    /// is why: the endpoint is gone, its token will not open, the address is refused, the endpoint did
    /// not answer in time or answered with something other than playable audio. Nothing was played, or
    /// not to the end; the call takes the block's `unavailable` port.
    RemoteAnnouncementUnavailable {
        reason: String,
    },
    /// The flow a [`Command::GoToFlow`] asked for, as it is live now. The call carries on in it, from its
    /// entry, under `version`. Not part of the wire: the flow is a whole document the adapter loaded.
    FlowLoaded {
        flow: FlowId,
        version: i32,
        #[serde(skip_serializing)]
        document: LoadedFlow,
    },
    /// The flow a [`Command::GoToFlow`] asked for cannot be had: the organisation has no such flow, or it
    /// has no live version, or it could not be read. The call takes the block's `unavailable` port.
    FlowUnavailable {
        reason: String,
    },
    /// The caller pressed a key (`0`-`9`, `*`, `#`).
    Digit {
        key: char,
    },
    /// One of the ringing extensions answered; the call is now connected to it.
    RingAnswered {
        by: ExtensionId,
    },
    /// Every ringing extension is busy.
    RingBusy,
    /// None of the ringing extensions can be reached.
    RingUnavailable,
    /// The ring reached its timeout with nobody answering (the backend gave up ringing).
    RingNoAnswer,
    /// The far end answered an outbound call; the call is now connected to it.
    DialOutAnswered,
    /// The far end is busy.
    DialOutBusy,
    /// The far end refused the call.
    DialOutRejected {
        code: Option<u16>,
    },
    /// The outbound call rang out with nobody answering.
    DialOutNoAnswer,
    /// No trunk would take the call: none is configured, or every one of them refused it up front.
    DialOutNoRoute,
    /// The party a call was diverted to answered; the call is now connected to it.
    DivertAnswered,
    /// The party a call was diverted to is busy.
    DivertBusy,
    /// The party a call was diverted to rang out with nobody answering.
    DivertNoAnswer,
    /// The party a call was diverted to could not be reached at all: an extension with no registered
    /// phone, a carrier that refused the call, or no trunk that would take it.
    DivertUnavailable,
    /// A timer fired.
    TimerFired {
        timer: TimerId,
    },
    /// The copy of the call's audio is being streamed out; a transcript will be made when the call ends.
    /// The override was written. `on` is what it *is* now rather than what was asked for, which is the
    /// difference that matters for a flip: the trace then says what the switch became.
    OverrideSet {
        on: bool,
    },
    /// The extension's call handling was changed. `now` says in words what it is now (for the trace), as
    /// [`Self::OverrideSet`] says what the switch became.
    CallHandlingChanged {
        now: String,
    },
    /// The ringing call was taken over, and this caller is now talking to whoever was calling `from`.
    ///
    /// `from` is the extension the taken call was ringing, which is who the pickup took it *from* — the
    /// one fact the call's own trace needs and the one a directed pickup was aimed at. For a group
    /// pickup it is whichever extension the chosen call happened to be ringing, so the trace says what
    /// `*8` actually did rather than only that it did something.
    CallPickedUp {
        from: ExtensionId,
    },
    /// No call of the organisation was ringing, so there was nothing to take.
    ///
    /// The ordinary answer to a pickup code pressed hopefully, and its own event rather than a
    /// [`Self::CommandFailed`]: nothing went wrong, so the block leaves through `nothing_ringing` and
    /// the flow says what the caller hears.
    NothingToPickUp,
    /// The bot a [`Command::ChoosePoolBot`] picked, whose place on the call the backend now holds.
    PoolBotChosen {
        bot: VoiceBotId,
    },
    /// No bot of the pool can take the call: each is excluded, at its maximum, or gone. The block takes
    /// `unavailable`.
    PoolBotUnavailable {
        reason: String,
    },
    /// The bot a pool chose for a [`Command::StartVoiceBot`] never took the call: it could not be reached
    /// or went away before the media engine had its socket open. Only ever said of a bot a pool chose,
    /// and only before it took the call; from then on a failure is [`Event::VoiceUnavailable`]. The
    /// block tries the next bot of the pool. A block that named a single bot treats it as
    /// [`Event::VoiceUnavailable`], which is what it always was.
    VoiceBotNotConnected {
        reason: String,
    },
    /// The voice bot a [`Command::PrepareVoiceBot`] named has said it is ready for the call. `record` is
    /// the bot asking for the call to be recorded: the block leaves by `ready_record` when that port is
    /// connected and by `ready` otherwise. `dial` is a number the bot wants dialled instead of taking the
    /// call: the block then leaves by `dial` or `dial_record`, and the bot is let go.
    VoiceBotReady {
        record: bool,
        dial: Option<String>,
    },
    /// The voice bot a [`Command::PrepareVoiceBot`] named will not be ready: it refused, or it could
    /// not be reached. The block takes `unavailable`.
    VoiceBotNotPrepared {
        reason: String,
    },
    TranscriptionStarted,
    /// The listener's copy of the call's audio is running, or will start the moment the call has audio.
    ListeningStarted,
    /// The call is not being streamed to the listener, and this is why: the organisation has no such bot,
    /// the media engine refused, or nothing answered in [`LISTEN_START_MS`]. The call is unaffected and
    /// takes the block's `failed` port.
    ListeningUnavailable {
        reason: String,
    },
    /// The call will be translated once it connects: the organisation has a translator.
    TranslationStarted,
    /// The call will not be translated, and this is why: the organisation has no translator, or
    /// nothing answered in [`TRANSLATION_START_MS`]. The call is unaffected and takes the block's
    /// `failed` port.
    TranslationUnavailable {
        reason: String,
    },
    /// The call is not being transcribed, and this is why: nothing is configured to do it, the media
    /// engine refused, or nothing answered in [`TRANSCRIPTION_START_MS`]. The call is unaffected and
    /// takes the block's `failed` port.
    TranscriptionUnavailable {
        reason: String,
    },
    /// The call's own recording is running: the media engine is writing its audio.
    CallRecordingStarted,
    /// The call is not being recorded, and this is why: the media engine refused, the deployment has
    /// nowhere to write it, or nothing answered in [`RECORDING_START_MS`]. The call is unaffected and
    /// takes the block's `failed` port.
    ///
    /// **The commonest real reason, stated here because it is the one that will be read most:** the
    /// media engine cannot record a call whose two parties are both encrypted and share a codec, because
    /// it relays their packets without ever decoding them, so there is nothing for a recording to
    /// read. Asked for upstream; until it lands, such a call keeps only the part recorded before its
    /// second party was joined to it.
    CallRecordingUnavailable {
        reason: String,
    },
    /// The recording ended (stopped, limit reached).
    RecordingFinished {
        duration_ms: u64,
    },
    /// The recording ended and there is no audio in it at all, having been open `open_ms`.
    ///
    /// Two very different things look like this: a caller who hangs up on the beep leaves nothing and
    /// that is ordinary, while a recording that stayed open long enough to hold a message and holds
    /// none is a media fault. Only the length tells them apart, and the executor decides which it was.
    ///
    /// The backend reports the length, the way it reports the audio in [`Event::RecordingFinished`],
    /// because it is the backend that opened the recording and saw it end. Timing it from when this
    /// event is *handled* instead would fold in however long the backend then spent reading the file
    /// back — which has nothing to do with how long the caller had, and is enough on its own to push an
    /// ordinary caller over the line.
    RecordingEmpty {
        open_ms: u64,
    },
    /// The voice bot reported that the caller asked for this, in the bot's own words.
    ///
    /// The word is **untrusted**: it is whatever came back over the bot's own connection, which on a
    /// spoken menu means whatever a language model produced from what a stranger said. It is matched
    /// against the block's declared options and nothing else.
    VoiceChose {
        option: String,
    },
    /// The voice bot finished the conversation without naming an option.
    VoiceFinished,
    /// The voice bot could not serve the call: no endpoint configured, the socket would not open, it
    /// died mid-call, or the bot itself reported a failure.
    VoiceUnavailable {
        reason: String,
    },
    /// The voice bot asked for the caller to be transferred, and the backend found it allowed: `leg` is
    /// where it goes, `to` the destination's name or the number, for the record. Ringing, if the leg
    /// rings, lasts at most `timeout_ms`, bounded by [`MAX_TRANSFER_RING_MS`].
    VoiceTransferRequested {
        to: String,
        leg: TransferLeg,
        timeout_ms: u64,
    },
    /// The voice bot asked for a transfer the backend did not allow, so nothing was placed and the caller
    /// stays with the bot. Only for the record: the call goes on exactly as it was.
    VoiceTransferRefused {
        to: String,
        mode: String,
        reason: String,
    },
    /// A warm transfer's consult was answered at the destination, and the bot is talking to it.
    ConsultAnswered,
    /// The destination of a warm transfer's consult takes the call.
    ConsultAccepted,
    /// The caller and the consult's destination are joined.
    ConsultConnected,
    /// A warm transfer's consult did not end in the caller being connected, and this is what to tell the
    /// bot: the destination declined, was busy, never answered, hung up, or its bot ended without a verdict.
    ConsultFailed {
        verdict: TransferVerdict,
        reason: String,
    },
    /// The caller's side carried out the REFER: the caller is with the destination.
    ReferCompleted,
    /// The REFER did not transfer the caller, and this is what to tell the bot.
    ReferFailed {
        verdict: TransferVerdict,
        reason: String,
    },
    /// The caller could not be put in the queue a bot's transfer named (it was deleted, or its directory could not
    /// be read). The transfer did not happen: the caller goes back to the bot, which is told it failed.
    QueueJoinFailed {
        reason: String,
    },
    /// A queue agent answered; the call is now connected to them: a person at an extension, or a voice bot.
    QueueConnected {
        by: QueueAgent,
    },
    /// The queue sent the caller to its failover route.
    QueueFailover {
        reason: FailoverReason,
    },
    /// The caller hung up.
    CallerHungUp,
    /// The extension the caller was connected to hung up.
    CalleeHungUp,
    /// The backend could not carry out a command this call issued: a verb the signalling side does
    /// not offer, or a media action it refused. The flow cannot continue as drawn, so the call ends
    /// as a flow error at the block it was in, with the reason in the trace.
    CommandFailed {
        reason: String,
    },
}

/// How the call ended, as far as the flow is concerned.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    /// Connected to a person.
    Answered { by: ExtensionId },
    /// A queue connected the caller to one of its voice bot agents.
    AnsweredByBot { bot: VoiceBotId },
    /// The call was placed out through a trunk and answered.
    DialledOut { number: String },
    /// The caller left a message.
    VoicemailLeft {
        mailbox: MailboxId,
        duration_ms: u64,
    },
    /// The caller reached the mailbox and left nothing: they hung up while the greeting or the beep
    /// was playing, or in the moment after it. The call did what the flow drew; there is just no
    /// message. Not an error, and deliberately not [`Outcome::VoicemailLeft`] with a zero length,
    /// which would claim a message and light a message-waiting lamp for silence.
    NoMessageLeft { mailbox: MailboxId },
    /// The flow hung up on purpose.
    HungUp { node: NodeId },
    /// The flow refused the call.
    Rejected { node: NodeId, cause: RejectCause },
    /// The call was placed to `extension`, which rejects anonymous callers, by a caller who withheld their
    /// identity: refused `433 Anonymity Disallowed`, at `node`, before anything was rung.
    AnonymousRejected {
        node: NodeId,
        extension: ExtensionId,
    },
    /// The call went out, the far end refused it, and the flow left that port unconnected: the
    /// caller was told what the far end said.
    Relayed { number: String, code: u16 },
    /// The caller hung up before the flow finished.
    CallerHungUp {
        #[serde(skip_serializing_if = "Option::is_none")]
        node: Option<NodeId>,
    },
    /// The flow could not continue.
    FlowError {
        #[serde(skip_serializing_if = "Option::is_none")]
        node: Option<NodeId>,
        message: String,
    },
    /// A voice bot transferred the caller: to `to`, a destination's name or a number, in `mode`
    /// (`cold`, `warm` or `refer`). The call left the flow there.
    Transferred { to: String, mode: String },
}

/// One voice bot a call was handed to, and what the bot made of the conversation.
///
/// A call keeps one per voice block that gave a bot the caller, in the order they ran, because a flow may
/// hand the caller from one bot to another and a record naming only the last would lose the first. A
/// voice block that found no bot to hand the call to (none configured, the named one deleted) is not a
/// visit: nothing was given the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct VoiceBotVisit {
    /// The bot the block settled on: the organisation's own, or the operator's.
    pub bot: VoiceBotId,
    /// What it reported, or `None` when the call left the bot without one: the caller hung up while the
    /// bot had them, or the call ended some other way.
    pub report: Option<BotReport>,
}

/// What a voice bot reported about its conversation, as the call keeps it. Mirrors the bot's own
/// reports, with the transfer settled: only a transfer that took the caller is a report here, one the
/// backend refused or that failed leaves the caller with the bot, which goes on to report something else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BotReport {
    /// The caller asked for this option, in the bot's own words (bounded: it is untrusted).
    Chose { option: String },
    /// The conversation ended without naming an option.
    Finished,
    /// The bot could not serve the call, or reported a failure, or the conversation reached its limit.
    Failed { reason: String },
    /// The bot's transfer took the caller to `to`, a destination's name or a number, in `mode`.
    Transferred { to: String, mode: String },
}

/// How a warm transfer's consult went, as the call's record keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ConsultRecord {
    /// The destination answered the consult's leg.
    pub answered: bool,
    /// The destination took the call.
    pub accepted: bool,
}

/// One line of a call's path through the flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TraceEntry {
    pub at: Timestamp,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeId>,
    #[serde(flatten)]
    pub step: Step,
}

/// How a caller's wait in a queue ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueExit {
    /// An agent took the caller, a person or a voice bot.
    Answered,
    /// The caller hung up while waiting.
    Abandoned,
    /// The queue gave up on the caller: they waited its maximum, or nobody staffs it.
    FailedOver,
    /// The caller pressed the breakout key.
    BrokeOut,
    /// Anything else: the caller could not be put in the line, or the call ended for another reason.
    Ended,
}

/// What happened at a trace line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// The call entered a block. `target` says what the block is as a step of the call's history (who it rings,
    /// which queue it holds the caller in), for a block that is one: see [`crate::path`]. Left out of a trace
    /// line for a block that only routes, and of every line written before it existed.
    Entered {
        block: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        target: Option<crate::path::StepTarget>,
    },
    /// The call was handed to another flow, `version` of it, and carries on from that flow's entry. Every
    /// line after this one, until the next of these, names a block of that flow rather than the one the
    /// call came in on, and a call that was never handed over has none. A line of its own rather than a
    /// field on each, so a trace stored before flows could hand a call over reads exactly as it did.
    EnteredFlow { flow: FlowId, version: i32 },
    /// The call left a block through a port.
    Left { port: PortId, reason: String },
    /// Something worth showing that did not move the call.
    Note { text: String },
    /// The call was connected to an extension.
    Connected { extension: ExtensionId },
    /// A queue connected the call to one of its voice bot agents.
    ConnectedToBot { bot: VoiceBotId },
    /// The call joined a queue's line, from a Queue block or by a voice bot's transfer. The name is the queue's at
    /// that moment, so a record made later does not depend on the queue still being there.
    JoinedQueue {
        queue: QueueId,
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    /// The call left the queue it had joined last. The time between the two lines is how long the caller waited.
    LeftQueue { queue: QueueId, result: QueueExit },
    /// A voice bot's transfer was settled: where to (a destination's name or a number), how, and what
    /// came of it. One line per attempt, a refused or failed one included, so the call's history says
    /// every transfer the bot asked for and not only the one that worked.
    ///
    /// A warm one says as well how its consult went (`consult`): whether the destination answered, and
    /// whether it accepted, so a `declined` the bot heard can be told from a phone nobody picked up.
    Transfer {
        to: String,
        mode: String,
        verdict: TransferVerdict,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        consult: Option<ConsultRecord>,
    },
    /// The call ended.
    Finished { outcome: Outcome },
}

#[derive(Debug)]
enum Phase {
    /// Answered, holding the first audio back while the media path comes up. See [`MEDIA_SETTLE_MS`].
    Settling(SettlingState),
    Announcement {
        node: NodeId,
    },
    /// Waiting for a remote announcement's audio to be fetched and played to the end.
    RemoteAnnouncement {
        node: NodeId,
    },
    /// Waiting for the flow a go-to-flow block named to be loaded.
    HandingOver {
        node: NodeId,
    },
    Menu(MenuState),
    Ringing(RingState),
    Queued {
        node: NodeId,
        breakout: Option<char>,
    },
    /// A voice bot has the caller's audio, and the flow is waiting for it to report.
    Voice(VoiceState),
    Connected,
    DiallingOut {
        node: NodeId,
        number: String,
    },
    Diverting {
        node: NodeId,
        to: DivertedTo,
        /// Set when an extension's own forwarding sent the call here rather than a Divert block, so the
        /// extension it is rung at may forward it on in its turn.
        chain: Option<ForwardChain>,
    },
    /// Waiting for the transcription to be attached. The call is up and the two parties can talk; this
    /// only holds the flow's next step, and only for [`TRANSCRIPTION_START_MS`].
    SettingAnOverride {
        node: NodeId,
        timer: TimerId,
    },
    /// Waiting for the calling extension's call handling to be changed, for at most [`CALL_HANDLING_MS`].
    ChangingCallHandling {
        node: NodeId,
        timer: TimerId,
    },
    /// Waiting for a ringing call to be taken over, for at most [`PICK_UP_MS`].
    PickingUpACall {
        node: NodeId,
        timer: TimerId,
    },
    Transcribing {
        node: NodeId,
        timer: TimerId,
    },
    /// Waiting for the listener's copy to be started, for at most [`LISTEN_START_MS`].
    Listening {
        node: NodeId,
        timer: TimerId,
    },
    /// Waiting to be told whether the organisation has a translator, for at most
    /// [`TRANSLATION_START_MS`].
    Translating {
        node: NodeId,
        timer: TimerId,
    },
    /// Waiting for a voice bot to say it is ready, for at most the block's `max_wait_secs`.
    PreparingABot {
        node: NodeId,
        timer: TimerId,
        bot: VoiceBotId,
        /// Set when the bot was chosen from a pool, so a bot that is not ready is followed by the next.
        pool: Option<PoolTry>,
    },
    /// Waiting for the backend to pick a bot of the block's pool, for at most [`POOL_CHOICE_MS`].
    ChoosingABot {
        node: NodeId,
        timer: TimerId,
        attempt: PoolTry,
    },
    /// Playing the notice that the call is about to be recorded. The recording is asked for when the
    /// notice has finished, so the recording holds the conversation and not the notice about itself.
    AnnouncingTheRecording {
        node: NodeId,
    },
    /// Waiting for the call's recording to start, for at most [`RECORDING_START_MS`].
    StartingTheRecording {
        node: NodeId,
        timer: TimerId,
    },
    Voicemail(VoicemailState),
    Finished,
}

/// The settling pause, and what it is holding back.
#[derive(Debug)]
struct SettlingState {
    /// The block the held audio belongs to, so a call that ends in the pause says where on the canvas
    /// it was.
    node: NodeId,
    timer: TimerId,
    /// The audio to send once the pause is over: a [`Command::Play`] or a [`Command::PlayTone`].
    audio: Command,
    /// Keys the caller pressed before the audio started, replayed into `next` once it has.
    early_keys: Vec<char>,
    /// The phase the held audio belongs to, entered when the pause ends.
    next: Box<Phase>,
}

#[derive(Debug)]
struct MenuState {
    node: NodeId,
    attempt: u8,
    collected: String,
    stage: MenuStage,
    timer: Option<TimerId>,
}

#[derive(Debug, PartialEq)]
enum MenuStage {
    Prompt,
    InvalidPrompt,
    Waiting,
}

/// A call an extension's own forwarding has sent on, and how far along the chain it is.
#[derive(Debug, Clone, Copy)]
struct ForwardChain {
    /// How many forwards the call has taken.
    hops: u8,
    /// How long the next extension rings when it has no no-answer time of its own: the ring block's.
    fallback_timeout_secs: u16,
}

/// What a ring of one extension does if that extension forwards.
#[derive(Debug)]
struct RingForwarding {
    extension: ExtensionId,
    forwarding: Forwarding,
    /// The ring block's own timeout, which the next extension in a chain rings for when it sets none.
    fallback_timeout_secs: u16,
}

#[derive(Debug)]
struct RingState {
    /// Set for a ring of exactly one extension that forwards busy or on no answer.
    forwarding: Option<RingForwarding>,
    node: NodeId,
    members: Vec<ExtensionId>,
    strategy: RingStrategy,
    timeout_ms: u64,
    index: usize,
    any_rang: bool,
    any_busy: bool,
}

/// A voice bot serving one block, and the deadline it has to report by.
#[derive(Debug)]
struct VoiceState {
    node: NodeId,
    /// The deadline the bot has to report by. `None` while a transfer it asked for is under way: the
    /// bot is waiting on the transfer, not the other way round, and a deadline that fired mid-ring
    /// would take the caller off a phone that was about to answer.
    timer: Option<TimerId>,
    /// Kept for the message a timeout writes into the trace, so the number an operator reads is the
    /// one the block was set to rather than a constant.
    timeout_ms: u64,
    /// The transfer the bot asked for, while it is under way.
    transfer: Option<TransferInFlight>,
    /// Set when the bot was chosen from a pool, so a bot that does not connect is followed by the next.
    pool: Option<PoolTry>,
}

/// What a chosen bot is for.
#[derive(Debug, Clone)]
enum BotUse {
    /// A voice bot or spoken menu block: the conversation the bot is handed.
    Conversation(Conversation),
    /// A Prepare bot block: get ready, within `wait_ms` of `since`.
    Preparation { wait_ms: u64, since: Timestamp },
}

/// A voice block's settings, as the conversation a chosen bot is given.
#[derive(Debug, Clone)]
struct Conversation {
    instructions: String,
    options: Vec<VoiceOption>,
    destinations: Option<Vec<TransferDestinationName>>,
    max_secs: u16,
}

/// A block's pool and how far through it this call has got: what it is for, and the bots that were given
/// the call and did not take it, which the backend is told not to offer again.
#[derive(Debug, Clone)]
struct PoolTry {
    pool: BotPool,
    usage: BotUse,
    tried: Vec<VoiceBotId>,
}

/// A voice bot's transfer, from the moment it is placed until its verdict.
#[derive(Debug)]
struct TransferInFlight {
    /// The destination's name or the number, as the record names it.
    to: String,
    kind: TransferKind,
    /// The REFER's own deadline. A cold transfer has none of its own: the backend owns the ring
    /// timeout and reports it as a no-answer, exactly as for a ring.
    timer: Option<TimerId>,
    /// Why the bot went away while the transfer was under way, if it did. The transfer is let finish
    /// — a phone about to answer should still be put through — but a transfer that then fails has no
    /// bot to give the caller back to, so the block takes its unavailable port with this.
    bot_gone: Option<String>,
    /// A warm transfer's own progress; `None` for a cold one or a REFER.
    consult: Option<ConsultInFlight>,
}

/// A warm transfer's consult, from the moment it is placed.
#[derive(Debug)]
struct ConsultInFlight {
    /// The extension it rings, for the record once it connects.
    extension: Option<ExtensionId>,
    /// Whether the caller is hearing hold audio (a prompt or a ringback tone), which has to be stopped
    /// whichever way this ends.
    on_hold_music: bool,
    answered: bool,
    accepted: bool,
}

impl ConsultInFlight {
    fn record(&self) -> ConsultRecord {
        ConsultRecord {
            answered: self.answered,
            accepted: self.accepted,
        }
    }
}

/// Which family of outcome a transfer under way is waiting for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TransferKind {
    Ring,
    DialOut,
    Refer,
    Warm,
    /// The caller waits in a queue, off the bot, which keeps its session. `breakout` is the key that ends the wait.
    Queue {
        breakout: Option<char>,
    },
}

impl TransferKind {
    fn mode(self) -> &'static str {
        match self {
            Self::Ring | Self::DialOut => "cold",
            Self::Refer => "refer",
            Self::Warm => "warm",
            Self::Queue { .. } => "cold",
        }
    }
}

/// How a transfer under way ended, as far as the executor is concerned.
enum TransferSettled {
    /// The caller is with the destination; `by` is the extension that answered a ring, when it was one.
    Completed { by: Option<ExtensionId> },
    /// It did not happen, and the bot is told this.
    NotCompleted {
        verdict: TransferVerdict,
        reason: String,
    },
    /// A queued transfer's caller pressed the breakout key.
    BrokeOut { key: char },
    /// A queued transfer's queue sent the caller to its failover.
    FailedOver { reason: String },
}

/// What a voice block wants of its bot, read off the block as the report arrives.
#[derive(Debug, PartialEq, Eq)]
enum VoiceKind {
    /// An open conversation: there is nothing to choose, so the bot finishing is the outcome.
    Conversation,
    /// A menu: exactly these ports, and nothing else, may be taken.
    Menu(Vec<PortId>),
}

/// How much of a bot's reported option is repeated in a trace line.
///
/// The word comes off a network connection and, on a spoken menu, out of a language model, so its
/// length is not ours to assume: a model that answers with a paragraph, or a peer that answers with a
/// megabyte, would otherwise put all of it in a path trace and a call record. Forty characters is more
/// than any option name and enough to recognise what was said.
const MAX_REPORTED_OPTION: usize = 40;

/// How much of a bot's reported failure a call's record keeps. Longer than an option, since a reason is a
/// sentence, and bounded for the same reason: it is written by the bot.
const MAX_REPORTED_REASON: usize = 200;

/// How long a voice bot agent's conversation may run, in seconds: the limit a Voice bot block sets for itself,
/// which a queue has no block setting for.
const BOT_AGENT_MAX_SECS: u16 = 3600;

/// Why a voice block ended because its timer ran out. The block's `max_secs` is the longest the conversation
/// may last, counted from the answer, and a bot still talking when it passes is cut: the reason says so
/// rather than blaming a bot that was working. The block leaves by `unavailable` all the same, the port a
/// flow already wires for "the bot did not carry the call to its end".
fn conversation_limit_reason(timeout_ms: u64) -> String {
    format!("the conversation reached its {} s limit", timeout_ms / 1000)
}

/// `text` as a record may repeat it: at most `limit` characters, and with nothing in it that is not
/// printable.
fn bounded(text: &str, limit: usize) -> String {
    let mut shown: String = text
        .chars()
        .filter(|character| !character.is_control())
        .take(limit)
        .collect();
    if text.chars().filter(|c| !c.is_control()).count() > limit {
        shown.push('…');
    }
    shown
}

/// `option` as a trace line may repeat it.
fn said(option: &str) -> String {
    bounded(option, MAX_REPORTED_OPTION)
}

/// Why `number` could not be sent, in words that point at what to change: the organisation's settings
/// when it has no dialling plan, the number or the trunk's form otherwise.
fn unwritable_reason(number: &str, unwritable: numbers::Unwritable) -> String {
    match unwritable {
        numbers::Unwritable::NoDiallingPlan => format!(
            "{number:?} cannot be written the way this trunk asked for without a dialling plan; set \
             the organisation's country and its prefixes in Settings"
        ),
        numbers::Unwritable::NoSuchForm => {
            format!("{number:?} cannot be written the way this trunk asked for")
        }
    }
}

/// The trunks a dial out offers the call to: its own list, or every trunk of the organisation that
/// carries calls out, in the order the call's directory holds them. With `inbound_trunk_first` the trunk
/// the call came in on leads, when it is one of those offered and carries calls out itself; the rest keep
/// their order.
fn dial_out_trunks(
    block: &crate::model::DialOut,
    inbound: Option<&InboundLeg>,
    directory: &dyn Directory,
) -> Vec<TrunkId> {
    let mut trunks = if block.every_outbound_trunk {
        directory.forwarding_trunks().to_vec()
    } else {
        block.trunks.clone()
    };
    let carries_calls_out = |trunk: &TrunkId| directory.forwarding_trunks().contains(trunk);
    if let Some(leg) = inbound.filter(|_| block.inbound_trunk_first)
        && let Some(position) = trunks.iter().position(|trunk| *trunk == leg.trunk)
        && carries_calls_out(&leg.trunk)
    {
        let inbound_trunk = trunks.remove(position);
        trunks.insert(0, inbound_trunk);
    }
    trunks
}

/// The caller ID a dial out over `trunks` places its call with. A called-number policy is decided here, where
/// the directory knows which trunk holds the number: the leg through that trunk presents the number, and a
/// call with no inbound leg, or whose number none of `trunks` holds, presents the trunk's own, which is what
/// [`CallerId::Trunk`] does.
fn dial_out_caller_id(
    caller_id: &CallerId,
    inbound: Option<&InboundLeg>,
    trunks: &[TrunkId],
    directory: &dyn Directory,
) -> CallerId {
    let CallerId::CalledNumber { .. } = caller_id else {
        return caller_id.clone();
    };
    let Some(leg) = inbound else {
        return CallerId::Trunk;
    };
    match trunks
        .iter()
        .find(|trunk| directory.trunk_owns_number(trunk, &leg.called_number))
    {
        Some(owner) => CallerId::CalledNumber {
            number: Some(leg.called_number.clone()),
            trunk: Some(owner.clone()),
        },
        None => CallerId::Trunk,
    }
}

/// The trunks of `trunks` a call to `dialled` may be placed over.
///
/// A number the organisation's plan reads as an extension is not a number to dial: it goes only over a
/// trunk set to carry extensions, to another phone system, and an empty answer means none of the named
/// trunks does. Any other number goes over every trunk named. The same reading the resolver uses to refuse a
/// phone's own dial of such a number, so a flow cannot send out what the phone could not.
fn trunks_taking(directory: &dyn Directory, dialled: &str, trunks: &[TrunkId]) -> Vec<TrunkId> {
    let reaches_an_extension = directory.number_plan().is_some_and(|plan| {
        numbers::read(plan, dialled).destination == numbers::Destination::Internal
    });
    if !reaches_an_extension {
        return trunks.to_vec();
    }
    trunks
        .iter()
        .filter(|trunk| directory.trunk_carries_extensions(trunk))
        .cloned()
        .collect()
}

/// The number a dial out to WhatsApp places the call to, or why nothing can be placed.
///
/// Meta takes E.164 and nothing else, so the number is the dialled one read as E.164 against the
/// organisation's plan (the block's own `number` form is E.164 here; the validator holds it to that). A number
/// the plan reads as an extension is the organisation's own phone and is never sent to Meta, and a business
/// number that is not bound to WhatsApp with its SIP password stored cannot place the call at all. Both are
/// refused here, before any command, so the flow takes its `no_route` port with the reason in its trace.
fn whatsapp_number_to_dial(
    dialled: &str,
    delivered: bool,
    directory: &dyn Directory,
) -> Result<String, String> {
    // Whether the business number can place calls (bound, its password stored) is not asked here: the live
    // backend's resolver is the authority, reads it at the moment of the call and logs why it refuses one,
    // and answers with `DialOutNoRoute`. A second answer from the flow's snapshot would refuse a call
    // without a word in the log, and could disagree with the first.
    if directory.number_plan().is_some_and(|plan| {
        numbers::read(plan, dialled).destination == numbers::Destination::Internal
    }) {
        return Err(format!(
            "{dialled:?} is shaped like an extension, which is never sent to WhatsApp, so it was never placed"
        ));
    }
    let number = numbers::outgoing_for_call(
        delivered,
        directory.number_plan(),
        dialled,
        &NumberForm::E164,
    )
    .map_err(|unwritable| unwritable_reason(dialled, unwritable))?;
    if crate::model::NumericNumber::parse(&number).is_none() {
        return Err(format!(
            "{dialled:?} is not a number WhatsApp can be called on: it needs the full international number"
        ));
    }
    Ok(number)
}

fn no_trunk_carries_extensions(number: &str) -> String {
    format!(
        "{number:?} is shaped like an extension and none of the trunks named is set to carry extensions, so          it was never placed"
    )
}

#[derive(Debug)]
struct VoicemailState {
    node: NodeId,
    mailbox: MailboxId,
    stage: VoicemailStage,
}

#[derive(Debug)]
enum VoicemailStage {
    Greeting,
    /// The greeting has finished and the beep is waiting out [`VOICEMAIL_BEEP_GAP_MS`].
    BeepPending {
        timer: TimerId,
    },
    Beep,
    Recording {
        started: Timestamp,
    },
}

/// One call's progress through a flow.
#[derive(Debug)]
pub struct CallExecutor {
    flow: Arc<Flow>,
    variables: BTreeMap<String, String>,
    /// The extension the call rings, or last rang: what a voicemail block sent to its owner's
    /// mailbox records into. Set from [`Block::ringing`] as each block is entered, so the executor
    /// and the validator read one definition of it.
    ringing: Option<ExtensionId>,
    answered: bool,
    /// Whether the flow has given the call to a voice bot and not yet asked for it back.
    ///
    /// Not the same question as whether the call is answered, and not derivable from the phase either: a
    /// bot keeps the leg after the flow has left the block that gave it to it, which is exactly what lets
    /// one voice block hand the caller to another without the engine rebuilding the bridge. It is put
    /// down by [`Self::ensure_the_engine_has_the_audio`] and by nothing else.
    ///
    /// It says what the flow asked for, not what the media engine ended up holding — a bot that could not
    /// be reached, or one that refused the call, leaves this set while nothing has the leg. That is
    /// deliberate: the adapter is the only thing that knows whether a socket was ever opened, and it is
    /// the one that decides whether a hand-back has anything to do.
    bot_holds_the_audio: bool,
    /// Whether the settling pause before the caller's first audio has been spent. It is owed once per
    /// call: by the time a second prompt plays, the media path has already carried one and there is
    /// nothing left to wait for. See [`MEDIA_SETTLE_MS`].
    media_settled: bool,
    /// Whether the caller withheld their identity, for an extension that rejects anonymous callers to read.
    caller_withheld: bool,
    /// The trunk the call arrived over, and the number dialled there. See [`CallInfo::inbound`].
    inbound: Option<InboundLeg>,
    phase: Phase,
    next_timer: u64,
    instant_steps: u32,
    /// How many times the call has been handed to another flow. See [`MAX_FLOW_HANDOFFS`].
    handoffs: u32,
    trace: Vec<TraceEntry>,
    outcome: Option<Outcome>,
    /// Every voice bot the call was handed to, with what it reported. See [`VoiceBotVisit`].
    voice_bots: Vec<VoiceBotVisit>,
    /// The bot a Prepare bot block got ready and no voice block has taken yet. A voice block that
    /// resolves the same bot takes it (and tells the adapter to reuse the session); one that resolves a
    /// different bot releases it first.
    prepared_bot: Option<VoiceBotId>,
    /// The queue block whose voice bot agent has the call, and the bot. Set when a queue connects the caller
    /// to a bot agent and kept to the end of the call. While it is set, that block's ports are not the
    /// bot's ports: a Queue block has no completed or unavailable port to leave by, so whatever ends the
    /// bot's session (it finishes, fails, runs out of time, or a transfer it asked for does not leave it
    /// anywhere to go) ends the call.
    agent_session: Option<(NodeId, VoiceBotId)>,
    /// When the caller joined the queue they are in now, so the bot agent can be told how long they waited.
    queued_since: Option<Timestamp>,
    /// The queue the caller is waiting in now, and the block that put them there.
    in_queue: Option<(QueueId, NodeId)>,
}

/// Which bot a block means, or why none can be had.
///
/// The one place the ways it can fail are spelled out, so a Voice bot, a Spoken menu and a
/// Prepare bot block cannot disagree about them. They all mean the same thing to the call (there is no
/// bot to hand it to), so each takes the block's `unavailable` port with the reason it returns.
fn resolve_voice_bot(
    named: Option<&VoiceBotId>,
    directory: &dyn Directory,
) -> Result<VoiceBotId, String> {
    match choose_voice_bot(named, directory) {
        // The operator's bot is handed the caller exactly as one of the organisation's would be: the
        // command names it by id, and the adapter reaches it and mints its session the same way.
        VoiceBotChoice::This(bot) | VoiceBotChoice::ProvidedByOperator(bot) => Ok(bot),
        VoiceBotChoice::NothingConfigured => Err(
            "no voice bot is configured for this organisation, and the operator provides none"
                .to_owned(),
        ),
        VoiceBotChoice::OperatorBotRequiredButNoneProvided => Err(
            "the operator lets organisations use only the voice bot it provides, and it provides none"
                .to_owned(),
        ),
        VoiceBotChoice::OperatorBotNamedButNoneProvided => Err(
            "this block names the operator's voice bot and the operator provides none".to_owned(),
        ),
        VoiceBotChoice::Gone(bot) => Err(format!("voice bot {bot} is no longer configured")),
        VoiceBotChoice::Ambiguous(bots) => Err(format!(
            "this block does not say which voice bot to use and this organisation has {bots}, so \
             there is nothing to resolve it to"
        )),
    }
}

/// The variables a call starts with.
///
/// The caller's number is read here, against the plan the directory carries, so the simulator and a live
/// call read it the same way: one function, and the plan is the flow's input rather than something looked
/// up. The reading is [`numbers::delivered_forms`], the one a voice bot's brief uses too.
fn call_variables(call: &CallInfo, plan: Option<&numbers::NumberPlan>) -> BTreeMap<String, String> {
    let (number, national) = if call.caller_withheld {
        (None, None)
    } else {
        numbers::delivered_forms(plan, Some(call.caller_number.as_str()))
    };
    let mut variables = BTreeMap::from([
        (
            variable::CALLER_NUMBER.to_owned(),
            number.unwrap_or_else(|| call.caller_number.clone()),
        ),
        (
            variable::CALLER_DELIVERED.to_owned(),
            call.caller_number.clone(),
        ),
        (variable::CALLER_NAME.to_owned(), call.caller_name.clone()),
        (
            variable::DIALLED_NUMBER.to_owned(),
            call.dialled_number.clone(),
        ),
    ]);
    if let Some(national) = national {
        variables.insert(variable::CALLER_NATIONAL.to_owned(), national);
    }
    variables
}

impl CallExecutor {
    /// Start a call at the flow's entry. Returns the executor and its first commands.
    pub fn start(
        flow: Arc<Flow>,
        call: CallInfo,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> (Self, Vec<Command>) {
        Self::start_with(flow, call, now, directory, false)
    }

    /// Start a call whose far end has **already answered**, at the flow's entry: a call this PBX placed and
    /// whose number picked up before any block ran. No block answers it again (an announcement or a recording
    /// would otherwise ask for an answer the call already has, which the control plane refuses), and the
    /// media engine already holds its audio, so a prompt, a recording or a voice bot is carried out on it at
    /// once. Everything else is [`Self::start`].
    pub fn start_answered(
        flow: Arc<Flow>,
        call: CallInfo,
        now: Timestamp,
        directory: &dyn Directory,
    ) -> (Self, Vec<Command>) {
        Self::start_with(flow, call, now, directory, true)
    }

    fn start_with(
        flow: Arc<Flow>,
        call: CallInfo,
        now: Timestamp,
        directory: &dyn Directory,
        answered: bool,
    ) -> (Self, Vec<Command>) {
        let variables = call_variables(&call, directory.number_plan());
        let entry = flow.entries().next().map(|node| node.id.clone());
        let mut executor = Self {
            flow,
            variables,
            ringing: None,
            answered,
            bot_holds_the_audio: false,
            media_settled: false,
            caller_withheld: call.caller_withheld,
            inbound: call.inbound.clone(),
            phase: Phase::Finished,
            next_timer: 0,
            instant_steps: 0,
            handoffs: 0,
            trace: Vec::new(),
            outcome: None,
            voice_bots: Vec::new(),
            prepared_bot: None,
            agent_session: None,
            queued_since: None,
            in_queue: None,
        };
        let mut commands = Vec::new();
        match entry {
            Some(entry) => executor.run_from(entry, now, directory, &mut commands),
            None => executor.fail(
                None,
                "the flow has no inbound block".to_owned(),
                now,
                &mut commands,
            ),
        }
        (executor, commands)
    }

    /// Feed one event; returns the commands it causes.
    pub fn handle(
        &mut self,
        now: Timestamp,
        event: Event,
        directory: &dyn Directory,
    ) -> Vec<Command> {
        let mut commands = Vec::new();
        self.dispatch(now, event, directory, &mut commands);
        commands
    }

    /// One event, appending its commands to `out`. Separate from [`Self::handle`] so the executor can
    /// feed itself an event it held back, which the settling pause does with the keys a caller pressed
    /// before the audio started.
    fn dispatch(
        &mut self,
        now: Timestamp,
        event: Event,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        if matches!(self.phase, Phase::Finished) {
            return;
        }
        self.instant_steps = 0;
        match event {
            Event::CallerHungUp => self.caller_hung_up(now, out),
            Event::CommandFailed { reason } => {
                self.command_failed(reason, now, directory, out);
            }
            Event::CalleeHungUp => {
                if matches!(self.phase, Phase::Connected) {
                    self.close(now);
                }
            }
            event => {
                let phase = std::mem::replace(&mut self.phase, Phase::Finished);
                match phase {
                    Phase::Settling(state) => {
                        self.settling_event(state, event, now, directory, out);
                    }
                    Phase::Announcement { node } => {
                        self.announcement_event(node, event, now, directory, out);
                    }
                    Phase::RemoteAnnouncement { node } => {
                        self.remote_announcement_event(node, event, now, directory, out);
                    }
                    Phase::HandingOver { node } => {
                        self.hand_over_event(node, event, now, directory, out);
                    }
                    Phase::Menu(state) => self.menu_event(state, event, now, directory, out),
                    Phase::Ringing(state) => {
                        self.ring_event(state, event, now, directory, out);
                    }
                    Phase::Voicemail(state) => {
                        self.voicemail_event(state, event, now, directory, out)
                    }
                    Phase::Queued { node, breakout } => {
                        self.queue_event(node, breakout, event, now, directory, out);
                    }
                    Phase::Voice(state) => self.voice_event(state, event, now, directory, out),
                    Phase::DiallingOut { node, number } => {
                        self.dial_out_event(node, number, event, now, directory, out);
                    }
                    Phase::Diverting { node, to, chain } => {
                        self.divert_event(node, to, chain, event, now, directory, out);
                    }
                    Phase::Transcribing { node, timer } => {
                        self.transcribing_event(node, timer, event, now, directory, out);
                    }
                    Phase::Listening { node, timer } => {
                        self.listening_event(node, timer, event, now, directory, out);
                    }
                    Phase::Translating { node, timer } => {
                        self.translating_event(node, timer, event, now, directory, out);
                    }
                    Phase::SettingAnOverride { node, timer } => {
                        self.setting_an_override_event(node, timer, event, now, directory, out);
                    }
                    Phase::ChangingCallHandling { node, timer } => {
                        self.changing_call_handling_event(node, timer, event, now, directory, out);
                    }
                    Phase::PickingUpACall { node, timer } => {
                        self.picking_up_event(node, timer, event, now, directory, out);
                    }
                    Phase::PreparingABot {
                        node,
                        timer,
                        bot,
                        pool,
                    } => {
                        self.preparing_event(node, timer, bot, pool, event, now, directory, out);
                    }
                    Phase::ChoosingABot {
                        node,
                        timer,
                        attempt,
                    } => {
                        self.choosing_event(node, timer, attempt, event, now, directory, out);
                    }
                    Phase::AnnouncingTheRecording { node } => {
                        self.recording_notice_event(node, event, now, out);
                    }
                    Phase::StartingTheRecording { node, timer } => {
                        self.starting_recording_event(node, timer, event, now, directory, out);
                    }
                    other => self.phase = other,
                }
            }
        }
    }

    /// The call's path so far.
    pub fn trace(&self) -> &[TraceEntry] {
        &self.trace
    }

    /// Put a line in the call's path for something that happened to the call beside its flow, and moved
    /// nothing in it: a listener bringing a bot into a call the flow has long since connected.
    ///
    /// Taken in whatever state the flow is in, the finished one included, because the call this describes
    /// outlives the flow's last block. It is a line in the trace and never an event: nothing the flow
    /// decides is changed by it, which is what keeps a bystander out of the flow's routing.
    pub fn note_beside_the_flow(&mut self, now: Timestamp, text: String) {
        self.record(now, None, Step::Note { text });
    }

    /// How the call ended for the flow, once it has (connected counts as ended for the flow).
    pub fn outcome(&self) -> Option<&Outcome> {
        self.outcome.as_ref()
    }

    /// The voice bots the call was handed to so far, in order, each with what it reported.
    pub fn voice_bots(&self) -> &[VoiceBotVisit] {
        &self.voice_bots
    }

    /// Note what the bot now holding the call reported. The last visit is the one the report belongs to:
    /// a report names the session of the block now running, and only one block runs at a time.
    fn report_bot(&mut self, report: BotReport) {
        if let Some(visit) = self.voice_bots.last_mut() {
            visit.report = Some(report);
        }
    }

    /// Whether the call is over and no further events matter.
    pub fn is_finished(&self) -> bool {
        matches!(self.phase, Phase::Finished)
    }

    /// The call's variables, built-in ones included.
    pub fn variables(&self) -> &BTreeMap<String, String> {
        &self.variables
    }

    // ── moving through blocks ───────────────────────────────────────────────────────────────────

    /// Enter `current` and keep going through instant blocks until one waits or the call ends.
    #[allow(clippy::too_many_lines)] // the one block-stepping loop; a match arm per block kind, split would hide the order
    fn run_from(
        &mut self,
        mut current: NodeId,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let flow = Arc::clone(&self.flow);
        loop {
            self.instant_steps += 1;
            if self.instant_steps > MAX_INSTANT_STEPS {
                self.fail(
                    Some(current),
                    format!(
                        "passed through {MAX_INSTANT_STEPS} blocks without waiting; the flow loops"
                    ),
                    now,
                    out,
                );
                return;
            }
            let Some(node) = flow.node(&current) else {
                self.fail(
                    Some(current.clone()),
                    format!("block {current} does not exist"),
                    now,
                    out,
                );
                return;
            };
            self.record(
                now,
                Some(&node.id),
                Step::Entered {
                    block: node.block.kind().as_str(),
                    target: crate::path::StepTarget::of(node, directory),
                },
            );
            // Which phone was ringing when the call arrived at this block, before the block itself has
            // any say. A divert needs that one and not the one below it: a divert to an extension rings
            // that extension, so by the time the block has spoken the phone forwarding the call and the
            // phone being forwarded to are the same, and the far end would be told the call was
            // forwarded by the party it is being offered to.
            let ringing_on_arrival = self.ringing.clone();
            match node.block.ringing() {
                Ringing::One(extension) => self.ringing = Some(extension.clone()),
                Ringing::Several => self.ringing = None,
                Ringing::Unchanged => {}
            }
            // Before the block runs, not after: whatever it asks the engine for is played to, read from
            // or bridged onto the caller's leg, and a bot still holding that leg would take all of it.
            // Asked here rather than in each arm so that a block added to the model is classified in one
            // place and cannot be forgotten in a second.
            self.ensure_the_engine_has_the_audio(node.block.kind(), out);
            let next = match &node.block {
                Block::Inbound(_) => {
                    let reason = format!(
                        "call to {} from {}",
                        self.variable(variable::DIALLED_NUMBER),
                        self.variable(variable::CALLER_NUMBER)
                    );
                    self.follow(&node.id, port::NEXT, reason, now, out)
                }
                Block::Outbound => {
                    let reason = format!(
                        "call to {} from {}",
                        self.variable(variable::DIALLED_NUMBER),
                        self.variable(variable::CALLER_NUMBER)
                    );
                    self.follow(&node.id, port::NEXT, reason, now, out)
                }
                Block::Destination => {
                    let dialled = self.variable(variable::DIALLED_NUMBER).to_owned();
                    let read = match directory.number_plan() {
                        Some(plan) => numbers::read(plan, &dialled),
                        // Without a plan nothing places the number in a country. Saying so beats
                        // guessing one, and the validator warns about it on the canvas.
                        None => numbers::read_without_a_plan(&dialled),
                    };
                    let reason = match &read.e164 {
                        Some(e164) => format!("{dialled} is {e164}, {}", read.destination),
                        None => format!("{dialled} is {}", read.destination),
                    };
                    let port = read.destination.as_str();
                    self.variables.insert(
                        variable::DIALLED_DESTINATION.to_owned(),
                        read.destination.as_str().to_owned(),
                    );
                    self.variables.insert(
                        variable::DIALLED_E164.to_owned(),
                        read.e164.clone().unwrap_or_default(),
                    );
                    self.follow(&node.id, port, reason, now, out)
                }
                Block::TimeSchedule(block) => {
                    let Some(schedule) = directory.schedule(&block.schedule) else {
                        self.fail(
                            Some(node.id.clone()),
                            format!("schedule {} does not exist", block.schedule),
                            now,
                            out,
                        );
                        return;
                    };
                    let override_state = directory.schedule_override(&block.schedule);
                    let evaluation = schedule.effective(now, override_state.as_ref());
                    let port = match evaluation.outcome {
                        ScheduleOutcome::Inside => port::INSIDE,
                        ScheduleOutcome::Outside => port::OUTSIDE,
                        ScheduleOutcome::Holiday => port::HOLIDAY,
                    };
                    let reason = schedule.explain(&evaluation);
                    self.follow(&node.id, port, reason, now, out)
                }
                Block::Override(block) => {
                    let on = directory.toggle_on(&block.toggle);
                    let (port, reason) = if on {
                        (port::OVERRIDE, format!("{} is switched on", block.toggle))
                    } else {
                        (port::NORMAL, format!("{} is off", block.toggle))
                    };
                    self.follow(&node.id, port, reason, now, out)
                }
                Block::SetVariable(block) => {
                    let value = match &block.value {
                        ValueSource::Static { value } => value.clone(),
                        ValueSource::Variable { name } => self.variable(name).to_owned(),
                    };
                    let reason = format!("{} = {value:?}", block.name);
                    self.variables.insert(block.name.clone(), value);
                    self.follow(&node.id, port::NEXT, reason, now, out)
                }
                Block::MatchVariable(block) => {
                    let value = self.variable(&block.name).to_owned();
                    let (port, reason) =
                        match block.cases.iter().find(|case| case.matcher.matches(&value)) {
                            Some(case) => {
                                (case.port.as_str(), format!("{} is {value:?}", block.name))
                            }
                            None => (
                                port::NO_MATCH,
                                format!("{} is {value:?}, no case matches", block.name),
                            ),
                        };
                    let port = port.to_owned();
                    self.follow(&node.id, &port, reason, now, out)
                }
                Block::ExtensionStatus(block) => {
                    let total = block.extensions.len();
                    let available = block
                        .extensions
                        .iter()
                        .filter(|extension| directory.extension_available(extension))
                        .count();
                    let threshold = usize::from(block.threshold_percent);
                    let port = if total > 0 && available == total {
                        port::ALL_AVAILABLE
                    } else if total > 0 && available * 100 >= threshold * total {
                        port::SOME_AVAILABLE
                    } else {
                        port::NONE_AVAILABLE
                    };
                    let reason = format!("{available} of {total} available");
                    self.follow(&node.id, port, reason, now, out)
                }
                Block::SetOverride(block) => {
                    // No `ensure_answered`, deliberately: setting a switch touches the organisation's
                    // storage and not the caller's audio, so answering here would turn a flow that
                    // flips a toggle and then rings into one that cannot ring (a dial on an answered
                    // caller has to bridge rather than connect, and the caller is billed from the
                    // answer). A flow that wants the caller to *hear* the confirmation puts an
                    // announcement after this block, which answers on its own account.
                    out.push(Command::SetOverride {
                        toggle: block.toggle.clone(),
                        state: block.state,
                    });
                    let timer = self.start_timer(OVERRIDE_SET_MS, out);
                    self.phase = Phase::SettingAnOverride {
                        node: node.id.clone(),
                        timer,
                    };
                    return;
                }
                Block::SetCallHandling(block) => {
                    // No `ensure_answered`, for the reason Set override gives: this writes the
                    // extension's settings and says nothing to the caller, and a flow that wants the
                    // caller to hear a confirmation puts an announcement after it.
                    out.push(Command::ChangeCallHandling {
                        change: block.change.clone(),
                    });
                    let timer = self.start_timer(CALL_HANDLING_MS, out);
                    self.phase = Phase::ChangingCallHandling {
                        node: node.id.clone(),
                        timer,
                    };
                    return;
                }
                Block::Transcribe(block) => {
                    // No `ensure_answered`: a tee copies whatever audio the call already has, and a
                    // call that has not been answered has none worth copying. Transcribe is for a
                    // conversation, so it is put after whatever connected the two parties — and
                    // answering here would silently turn a ring into an answered call.
                    //
                    // **Read this before wiring the adapter. The engine is no longer what blocks this;
                    // the two things left are ours.** siphon-rtp 0.10.0 counts a tee among the reasons a
                    // call is decoded rather than bridged (`engine/negotiate.rs`: `needs_decoded_audio =
                    // decodes_for_the_whole_call || profile.ws_tee.is_some()`) and lets a tee attach
                    // mid-call to an SDES or DTLS bridge, taking the plaintext the bridge already holds
                    // between its two transforms. So a secure two-party call can be teed, and the
                    // earlier advice here — render the profile with `noise_suppression` to force the
                    // decode path — is obsolete and has been removed rather than left to be found and
                    // followed.
                    //
                    // What is missing is the transcriber itself: where the organisation's is, a per-call
                    // session it reads its brief from, and a route it posts the transcript back to. That
                    // is the voice bot's shape (`voice_bots`, `voice_sessions`, `/voice/sessions/...`)
                    // and none of it exists for transcription, so the adapter still answers
                    // `Unsupported` and this block takes its `failed` port. Nothing reports success for
                    // work that did not happen.
                    //
                    // **And transcribing a real conversation needs one more thing, which is also ours.**
                    // A tee is addressed to the channel rather than to a media call-id, so the shape
                    // that works is to re-issue it *after* the bridge, on `DialAnswered`: siphon-sip's
                    // `bridge_media_plan` detaches a tee unconditionally when it re-offers the anchored
                    // session onto a fresh call-id. Today the flow cannot get there at all — a ring,
                    // a ring group, a dial-out and a divert have no answered port, and the executor
                    // parks at `Phase::Connected` — so a Transcribe step can only ever run on an
                    // anchored leg (a prompt, a menu, a mailbox). Keeping the executor driving past the
                    // bridge and re-issuing the tee there is the work; no upstream change is needed for
                    // it.
                    out.push(Command::StartTranscription {
                        summarise: block.summarise,
                    });
                    let timer = self.start_timer(TRANSCRIPTION_START_MS, out);
                    self.phase = Phase::Transcribing {
                        node: node.id.clone(),
                        timer,
                    };
                    return;
                }
                Block::Listen(block) => {
                    // No `ensure_answered`, for the reason a Transcribe step has none: a copy of the audio
                    // is of whatever the call already has, and answering here would silently turn a ring
                    // into an answered call. The adapter keeps the intent until there is audio to copy.
                    //
                    // The bot is resolved here, against the snapshot the call started on, by the one
                    // function a voice block asks, so the two cannot disagree about which bot a block
                    // means. Nothing is sent when there is none, and the step takes `failed`.
                    match resolve_voice_bot(block.bot.as_ref(), directory) {
                        Ok(bot) => {
                            out.push(Command::StartListening {
                                bot,
                                direction: block.direction,
                                channels: block.channels,
                                sample_rate: block.sample_rate,
                            });
                            let timer = self.start_timer(LISTEN_START_MS, out);
                            self.phase = Phase::Listening {
                                node: node.id.clone(),
                                timer,
                            };
                        }
                        Err(reason) => {
                            self.record(
                                now,
                                Some(&node.id),
                                Step::Note {
                                    text: format!("the call is not being listened to: {reason}"),
                                },
                            );
                            self.exit(&node.id, port::FAILED, reason, now, directory, out);
                        }
                    }
                    return;
                }
                Block::Translate(block) => {
                    // No `ensure_answered`, for the reason a Transcribe step has none: this declares
                    // that the call is to be translated once it connects, and answering here would
                    // silently turn a ring into an answered call. The step belongs to the call until it
                    // ends, so it is put before the ring, queue or dial that connects the second party.
                    out.push(Command::StartTranslation {
                        caller_language: block.caller_language.clone(),
                        callee_language: block.callee_language.clone(),
                    });
                    let timer = self.start_timer(TRANSLATION_START_MS, out);
                    self.phase = Phase::Translating {
                        node: node.id.clone(),
                        timer,
                    };
                    return;
                }
                Block::RecordCall(block) => {
                    // Unlike a transcript's tee, this DOES answer. A recording is written from the
                    // media engine's session for the call, and an unanswered caller has none — the
                    // verb is refused on a call with no anchored media. So there is nothing to record
                    // from until the call is answered, and the step answers it rather than failing on
                    // a flow that put it first. See `BlockKind::answers_the_call`.
                    self.ensure_answered(out);
                    match &block.announcement {
                        // The notice plays first and the recording is asked for when it finishes, so
                        // the recording holds the conversation rather than the notice about itself.
                        Some(prompt) => {
                            self.settle_then(
                                &node.id,
                                Command::Play {
                                    prompt: prompt.clone(),
                                },
                                Phase::AnnouncingTheRecording {
                                    node: node.id.clone(),
                                },
                                now,
                                out,
                            );
                        }
                        None => {
                            self.start_the_recording(&node.id, block.max_secs, out);
                        }
                    }
                    return;
                }
                Block::Announcement(block) => {
                    self.ensure_answered(out);
                    self.settle_then(
                        &node.id,
                        Command::Play {
                            prompt: block.prompt.clone(),
                        },
                        Phase::Announcement {
                            node: node.id.clone(),
                        },
                        now,
                        out,
                    );
                    return;
                }
                Block::RemoteAnnouncement(block) => {
                    self.ensure_answered(out);
                    self.settle_then(
                        &node.id,
                        Command::PlayRemote {
                            endpoint: block.endpoint.clone(),
                        },
                        Phase::RemoteAnnouncement {
                            node: node.id.clone(),
                        },
                        now,
                        out,
                    );
                    return;
                }
                Block::GoToFlow(block) => {
                    if self.handoffs >= MAX_FLOW_HANDOFFS {
                        self.fail(
                            Some(node.id.clone()),
                            format!(
                                "the call has been handed from flow to flow {MAX_FLOW_HANDOFFS} times; the flows hand it back and forth"
                            ),
                            now,
                            out,
                        );
                        return;
                    }
                    out.push(Command::GoToFlow {
                        flow: block.flow.clone(),
                    });
                    self.phase = Phase::HandingOver {
                        node: node.id.clone(),
                    };
                    return;
                }
                Block::IvrMenu(menu) => {
                    self.ensure_answered(out);
                    self.settle_then(
                        &node.id,
                        Command::Play {
                            prompt: menu.prompt.clone(),
                        },
                        Phase::Menu(MenuState {
                            node: node.id.clone(),
                            attempt: 1,
                            collected: String::new(),
                            stage: MenuStage::Prompt,
                            timer: None,
                        }),
                        now,
                        out,
                    );
                    return;
                }
                Block::VoiceBot(block) => {
                    self.start_voice(
                        node.id.clone(),
                        block.bot.as_ref(),
                        block.pool.as_ref(),
                        Conversation {
                            instructions: block.instructions.clone(),
                            options: Vec::new(),
                            destinations: block.destinations.clone(),
                            max_secs: block.max_secs,
                        },
                        now,
                        directory,
                        out,
                    );
                    return;
                }
                // No `ensure_answered`: the point of the block is that the caller hears ringing while
                // the bot gets ready, so it must leave the call exactly as unanswered as it found it.
                Block::PrepareVoiceBot(block) => {
                    self.start_preparing(
                        node.id.clone(),
                        block.bot.as_ref(),
                        block.pool.as_ref(),
                        block.max_wait_secs,
                        now,
                        directory,
                        out,
                    );
                    return;
                }
                Block::VoiceMenu(block) => {
                    let options = block
                        .options
                        .iter()
                        .map(|option| VoiceOption {
                            port: option.port.clone(),
                            description: option.description.clone(),
                        })
                        .collect();
                    self.start_voice(
                        node.id.clone(),
                        block.bot.as_ref(),
                        block.pool.as_ref(),
                        Conversation {
                            instructions: block.instructions.clone(),
                            options,
                            destinations: block.destinations.clone(),
                            max_secs: block.max_secs,
                        },
                        now,
                        directory,
                        out,
                    );
                    return;
                }
                // No `ensure_answered`, deliberately, although a pickup that succeeds does end up with
                // this caller answered: the answer is the adapter's to make *as part of* joining the two
                // parties, and only once it knows there is a call to join. Answering here would bill a
                // caller who pressed `*8` with nothing ringing, and would leave a flow taking the
                // `nothing_ringing` port on an answered call — where a later ring has to bridge rather
                // than connect. The same reasoning as the Set override block above, reached from the
                // other side.
                Block::PickUp(block) => {
                    out.push(Command::PickUpACall {
                        from: block.from.clone(),
                    });
                    let timer = self.start_timer(PICK_UP_MS, out);
                    self.phase = Phase::PickingUpACall {
                        node: node.id.clone(),
                        timer,
                    };
                    return;
                }
                Block::RingExtension(block) => {
                    self.ring_one_extension(
                        node.id.clone(),
                        &block.extension,
                        block.timeout_secs,
                        now,
                        directory,
                        out,
                    );
                    return;
                }
                Block::RingGroup(block) => {
                    // Do-not-disturb takes a member out of the group, and forwards are not read at all: a
                    // forward is the extension's answer to a call placed to it, and a group's call is placed
                    // to the group. Sending a member's share of it elsewhere would ring a phone nobody
                    // dialled and could take the call somewhere the group was never meant to reach.
                    // A member that rejects anonymous callers is skipped for one, and only that member: the
                    // call is the group's, so the others are rung. The refusal belongs to a call placed to
                    // the extension itself.
                    let members: Vec<ExtensionId> = block
                        .extensions
                        .iter()
                        .filter(|member| !directory.extension_do_not_disturb(member))
                        .filter(|member| {
                            !(self.caller_withheld && directory.extension_rejects_anonymous(member))
                        })
                        .cloned()
                        .collect();
                    if members.is_empty() && !block.extensions.is_empty() {
                        self.exit(
                            &node.id,
                            port::UNAVAILABLE,
                            "every member is on do not disturb or rejects anonymous callers"
                                .to_owned(),
                            now,
                            directory,
                            out,
                        );
                        return;
                    }
                    self.start_ring(
                        node.id.clone(),
                        members,
                        block.strategy,
                        block.timeout_secs,
                        out,
                    );
                    return;
                }
                Block::DialOut(block) => {
                    let ToDial {
                        number: dialled,
                        delivered,
                        own_extension,
                    } = match self.number_to_dial(block, directory) {
                        Ok(to_dial) => to_dial,
                        Err(reason) => {
                            self.exit(&node.id, port::NO_ROUTE, reason, now, directory, out);
                            return;
                        }
                    };
                    if let Some(extension) = own_extension {
                        // `ringing` stays as it was: publishing reads a dial out as ringing nobody's phone.
                        self.ring_one_extension(
                            node.id.clone(),
                            &extension,
                            block.ring_secs,
                            now,
                            directory,
                            out,
                        );
                        return;
                    }
                    if let Some(route) = &block.whatsapp {
                        match whatsapp_number_to_dial(&dialled, delivered, directory) {
                            Ok(number) => {
                                out.push(Command::DialWhatsApp {
                                    business_number: route.business_number.clone(),
                                    number: number.clone(),
                                    timeout_ms: u64::from(block.ring_secs) * 1000,
                                });
                                self.phase = Phase::DiallingOut {
                                    node: node.id.clone(),
                                    number,
                                };
                                return;
                            }
                            // Nothing was placed, so it is the route's own port: the same one a dial out
                            // takes when no trunk can carry the call.
                            Err(reason) => self.follow(&node.id, port::NO_ROUTE, reason, now, out),
                        }
                    } else {
                        let offered = dial_out_trunks(block, self.inbound.as_ref(), directory);
                        let trunks = trunks_taking(directory, &dialled, &offered);
                        if offered.is_empty() {
                            self.follow(
                            &node.id,
                            port::NO_ROUTE,
                            "the organisation has no trunk that carries calls out, so the call was never placed"
                                .to_owned(),
                            now,
                            out,
                        )
                        } else if trunks.is_empty() {
                            self.follow(
                                &node.id,
                                port::NO_ROUTE,
                                no_trunk_carries_extensions(&dialled),
                                now,
                                out,
                            )
                        } else {
                            match numbers::outgoing_for_call(
                                delivered,
                                directory.number_plan(),
                                &dialled,
                                &block.number,
                            ) {
                                Ok(number) => {
                                    let caller_id = dial_out_caller_id(
                                        &block.caller_id,
                                        self.inbound.as_ref(),
                                        &trunks,
                                        directory,
                                    );
                                    out.push(Command::DialOut {
                                        trunks,
                                        number: number.clone(),
                                        caller_id,
                                        timeout_ms: u64::from(block.ring_secs) * 1000,
                                    });
                                    self.phase = Phase::DiallingOut {
                                        node: node.id.clone(),
                                        number,
                                    };
                                    return;
                                }
                                // A number the carrier's chosen form cannot express is not a call we can
                                // place, and guessing another form would send it somewhere nobody asked for.
                                Err(unwritable) => self.follow(
                                    &node.id,
                                    port::NO_ROUTE,
                                    unwritable_reason(&dialled, unwritable),
                                    now,
                                    out,
                                ),
                            }
                        }
                    }
                }
                Block::Divert(block) => {
                    // Whose call is being forwarded. A divert that follows a ring is that phone
                    // forwarding its own call, which is what the far end has to be told: a mailbox
                    // greets the caller as the person who did not answer, not as the main number. With
                    // nothing rung yet — an unconditional divert at the front of a flow — it is the
                    // number the call was placed to.
                    let original_number = self.variable(variable::DIALLED_NUMBER).to_owned();
                    let (diverting_number, whose) = match &ringing_on_arrival {
                        Some(extension) => (extension.as_str().to_owned(), "extension"),
                        None => (original_number.clone(), "the dialled number"),
                    };
                    let target = match &block.target {
                        DivertTarget::Extension(target) => DivertTo::Extension {
                            extension: target.extension.clone(),
                        },
                        DivertTarget::Number(target) => {
                            // The same reading a dial out does, against the organisation's own
                            // dialling plan: the author types a number, the carrier is sent the form
                            // it asked for.
                            //
                            // Loudly, and not through a failure port: a number that cannot be written
                            // the way the trunk asked for is a flow nobody can fix by looking at the
                            // far end, and taking a port here would read as the destination refusing
                            // a call that was never placed.
                            let number = match numbers::outgoing(
                                directory.number_plan(),
                                &target.number,
                                &target.send_as,
                            ) {
                                Ok(number) => number,
                                Err(unwritable) => {
                                    self.fail(
                                        Some(node.id.clone()),
                                        format!(
                                            "{}, so the divert was never placed",
                                            unwritable_reason(&target.number, unwritable)
                                        ),
                                        now,
                                        out,
                                    );
                                    return;
                                }
                            };
                            let trunks = trunks_taking(directory, &target.number, &target.trunks);
                            if trunks.is_empty() {
                                self.fail(
                                    Some(node.id.clone()),
                                    format!(
                                        "{}, so the divert was never placed",
                                        no_trunk_carries_extensions(&target.number)
                                    ),
                                    now,
                                    out,
                                );
                                return;
                            }
                            DivertTo::Number {
                                number,
                                trunks,
                                caller_id: target.caller_id.clone(),
                            }
                        }
                    };
                    self.record(
                        now,
                        Some(&node.id),
                        Step::Note {
                            text: format!(
                                "diverting {whose} {diverting_number} to {} ({})",
                                target.describe(),
                                block.reason
                            ),
                        },
                    );
                    self.phase = Phase::Diverting {
                        node: node.id.clone(),
                        to: DivertedTo::of(&target),
                        chain: None,
                    };
                    out.push(Command::Divert {
                        original_number,
                        diverting_number,
                        reason: block.reason,
                        target,
                        timeout_ms: u64::from(block.ring_secs) * 1000,
                    });
                    return;
                }
                Block::Queue(block) => {
                    let Some(name) = directory
                        .queue(&block.queue)
                        .map(|settings| settings.name.clone())
                    else {
                        self.fail(
                            Some(node.id.clone()),
                            format!("queue {} does not exist", block.queue),
                            now,
                            out,
                        );
                        return;
                    };
                    self.ensure_answered(out);
                    self.joined_queue(&block.queue, Some(name), &node.id, now);
                    out.push(Command::JoinQueue {
                        queue: block.queue.clone(),
                    });
                    self.phase = Phase::Queued {
                        node: node.id.clone(),
                        breakout: block.breakout_key,
                    };
                    return;
                }
                Block::Voicemail(block) => {
                    let mailbox = match &block.mailbox {
                        VoicemailTarget::Mailbox(mailbox) => mailbox.clone(),
                        VoicemailTarget::Own(OwnMailbox {
                            of: MailboxOwner::RingingExtension,
                        }) => {
                            // Both endings are a flow error rather than a quiet hang-up: the caller
                            // was told a message was coming, and an administrator who took a
                            // mailbox away or drew a path where nothing rings has to see it.
                            let Some(extension) = self.ringing.clone() else {
                                self.fail(
                                    Some(node.id.clone()),
                                    "nothing was ringing, so there is no extension whose own \
                                     mailbox to record into"
                                        .to_owned(),
                                    now,
                                    out,
                                );
                                return;
                            };
                            let Some(mailbox) = directory.extension_mailbox(&extension) else {
                                self.fail(
                                    Some(node.id.clone()),
                                    format!("extension {extension} has no mailbox of its own"),
                                    now,
                                    out,
                                );
                                return;
                            };
                            self.record(
                                now,
                                Some(&node.id),
                                Step::Note {
                                    text: format!("extension {extension}'s own mailbox"),
                                },
                            );
                            mailbox
                        }
                    };
                    self.ensure_answered(out);
                    // A mailbox with no greeting goes straight to the beep, and the settling pause
                    // already stands in front of it: there is no greeting tail for it to tread on, so
                    // it does not also wait out the gap the greeting earns.
                    let (audio, stage) = match directory.mailbox_greeting(&mailbox) {
                        Some(greeting) => {
                            (Command::Play { prompt: greeting }, VoicemailStage::Greeting)
                        }
                        None => (Command::PlayTone { tone: Tone::Beep }, VoicemailStage::Beep),
                    };
                    self.settle_then(
                        &node.id,
                        audio,
                        Phase::Voicemail(VoicemailState {
                            node: node.id.clone(),
                            mailbox,
                            stage,
                        }),
                        now,
                        out,
                    );
                    return;
                }
                Block::Reject(block) => {
                    out.push(Command::Hangup {
                        cause: HangupCause::Rejected(block.cause),
                    });
                    self.finish(
                        Outcome::Rejected {
                            node: node.id.clone(),
                            cause: block.cause,
                        },
                        now,
                    );
                    return;
                }
                Block::HangUp => {
                    out.push(Command::Hangup {
                        cause: HangupCause::Normal,
                    });
                    self.finish(
                        Outcome::HungUp {
                            node: node.id.clone(),
                        },
                        now,
                    );
                    return;
                }
            };
            match next {
                Some(next) => current = next,
                None => return,
            }
        }
    }

    /// Leave `node` through `port`: trace it and return the next node, or fail if nothing is plugged in.
    fn follow(
        &mut self,
        node: &NodeId,
        port: &str,
        reason: String,
        now: Timestamp,
        out: &mut Vec<Command>,
    ) -> Option<NodeId> {
        let port = PortId::from(port);
        self.record(
            now,
            Some(node),
            Step::Left {
                port: port.clone(),
                reason,
            },
        );
        let next = self.flow.next(node, &port).cloned();
        match next {
            Some(next) => Some(next),
            // A voice bot agent's session leaves its queue block by a port the block does not have, which
            // is how a bot's own ending reaches here. There is nowhere further to go: the call ends, as
            // a call the bot answered, not as a flow that could not continue.
            None if self
                .agent_session
                .as_ref()
                .is_some_and(|(held, _)| held == node) =>
            {
                self.end_the_bot_agents_call(now, out);
                None
            }
            None => {
                self.fail(
                    Some(node.clone()),
                    format!("output {port} is not connected"),
                    now,
                    out,
                );
                None
            }
        }
    }

    /// Leave a waiting block through `port` and run on from wherever it leads.
    fn exit(
        &mut self,
        node: &NodeId,
        port: &str,
        reason: String,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let Some(port) = self.port_or_relay(node, port, &reason, now, out) else {
            return;
        };
        if let Some(next) = self.follow(node, port, reason, now, out) {
            self.run_from(next, now, directory, out);
        }
    }

    // ── the settling pause before the first audio ────────────────────────────────────────────────

    /// Send the caller's first audio after a settling pause, or straight away once that pause has been
    /// spent. `next` is the phase the audio belongs to, and is entered either way.
    ///
    /// The pause is owed once per call, and only for audio that follows an answer: a later prompt, an
    /// invalid-key retry or a second block's greeting all play down a path that has already carried
    /// audio, and paying again there would be dead air for nothing.
    fn settle_then(
        &mut self,
        node: &NodeId,
        audio: Command,
        next: Phase,
        now: Timestamp,
        out: &mut Vec<Command>,
    ) {
        if self.media_settled {
            out.push(audio);
            self.phase = next;
            return;
        }
        self.media_settled = true;
        let timer = self.start_timer(MEDIA_SETTLE_MS, out);
        // On the canvas and in the call log this is why the call sat still for a moment before it said
        // anything. Without the line, a path trace with a gap in it reads as a stall.
        self.record(
            now,
            Some(node),
            Step::Note {
                text: format!(
                    "waiting {MEDIA_SETTLE_MS} ms for the media path to come up before the first audio"
                ),
            },
        );
        self.phase = Phase::Settling(SettlingState {
            node: node.clone(),
            timer,
            audio,
            early_keys: Vec::new(),
            next: Box::new(next),
        });
    }

    fn settling_event(
        &mut self,
        mut state: SettlingState,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::TimerFired { timer } if timer == state.timer => {
                out.push(state.audio);
                self.phase = *state.next;
                // A key pressed into the pause counts for what it would have counted a moment later,
                // so the caller who dials straight through a menu they know still gets their choice
                // instead of losing it to a delay this PBX added for everybody else.
                for key in state.early_keys {
                    if self.is_finished() {
                        break;
                    }
                    self.dispatch(now, Event::Digit { key }, directory, out);
                }
            }
            Event::Digit { key } => {
                if state.early_keys.len() < MAX_EARLY_KEYS {
                    state.early_keys.push(key);
                }
                self.phase = Phase::Settling(state);
            }
            _ => self.phase = Phase::Settling(state),
        }
    }

    // ── announcements ───────────────────────────────────────────────────────────────────────────

    fn announcement_event(
        &mut self,
        node: NodeId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::PlaybackFinished => {
                self.exit(&node, port::NEXT, "played".to_owned(), now, directory, out);
            }
            _ => self.phase = Phase::Announcement { node },
        }
    }

    /// Waiting for a remote announcement to play. `next` when it played to the end, `unavailable` when
    /// it could not be had. The reason goes into the trace as a note as well as the port, because the
    /// port only says that it failed and an operator reading the call afterwards needs to know why.
    fn remote_announcement_event(
        &mut self,
        node: NodeId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::PlaybackFinished => {
                self.exit(&node, port::NEXT, "played".to_owned(), now, directory, out);
            }
            Event::RemoteAnnouncementUnavailable { reason } => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the announcement could not be had: {reason}"),
                    },
                );
                self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
            }
            _ => self.phase = Phase::RemoteAnnouncement { node },
        }
    }

    /// Waiting for the flow a go-to-flow block named. Loaded: the call carries on in it, from its entry, with
    /// the variables it has. Not to be had, or one that goes the other way from this flow (a flow changed
    /// after this one was published): the block's `unavailable` port.
    fn hand_over_event(
        &mut self,
        node: NodeId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::FlowLoaded {
                flow,
                version,
                document,
            } => {
                let document = document.0;
                let entry = document.entries().next().map(|entry| entry.id.clone());
                let same_way = document.direction() == self.flow.direction();
                match entry {
                    Some(entry) if same_way => {
                        self.handoffs += 1;
                        self.record(now, Some(&node), Step::EnteredFlow { flow, version });
                        self.flow = document;
                        self.run_from(entry, now, directory, out);
                    }
                    _ => {
                        let reason = format!(
                            "flow {flow} version {version} has no entry or takes calls the other way"
                        );
                        self.hand_over_failed(node, reason, now, directory, out);
                    }
                }
            }
            Event::FlowUnavailable { reason } => {
                self.hand_over_failed(node, reason, now, directory, out);
            }
            _ => self.phase = Phase::HandingOver { node },
        }
    }

    fn hand_over_failed(
        &mut self,
        node: NodeId,
        reason: String,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        self.record(
            now,
            Some(&node),
            Step::Note {
                text: format!("the flow could not be had: {reason}"),
            },
        );
        self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
    }

    // ── transcription ────────────────────────────────────────────────────────

    /// Attached, or not attached and why. Either way the call carries on: `next` when a transcript will
    /// be made, `failed` when it will not.
    ///
    /// Both exits leave through a port rather than ending anything. Transcription is a record of a call
    /// and not a part of it, so there is no failure here worth a caller's call — an author who disagrees
    /// wires `failed` to a refusal, which is exactly what that port is for.
    /// Waiting for an override to be written.
    ///
    /// Two ways out, and both are wired: the write landed, or it did not and the call takes `failed`
    /// with the reason. There is no third way where the call carries on as though the switch had moved,
    /// which is the whole reason this block waits instead of being instant.
    fn setting_an_override_event(
        &mut self,
        node: NodeId,
        timer: TimerId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::OverrideSet { on } => {
                out.push(Command::CancelTimer { timer });
                // What it became, not what was asked for. For a flip those differ, and an operator
                // reading the call afterwards wants to know which way the switch went.
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!(
                            "the override is {}",
                            if on { "switched on" } else { "switched off" }
                        ),
                    },
                );
                let reason = if on { "switched on" } else { "switched off" };
                self.exit(&node, port::NEXT, reason.to_owned(), now, directory, out);
            }
            // Nothing answered. The same exit as a refusal, for the same reason the transcription phase
            // gives: from the flow's point of view they are one thing — the switch did not move — and a
            // port of its own would be a second cable to the same place. The reason says which it was.
            Event::TimerFired { timer: fired } if fired == timer => {
                let reason = format!("nothing answered within {OVERRIDE_SET_MS} ms");
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the override was not set: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
            }
            _ => self.phase = Phase::SettingAnOverride { node, timer },
        }
    }

    /// Waiting for the calling extension's call handling to be changed.
    fn changing_call_handling_event(
        &mut self,
        node: NodeId,
        timer: TimerId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::CallHandlingChanged { now: handling } => {
                out.push(Command::CancelTimer { timer });
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("call handling changed: {handling}"),
                    },
                );
                self.exit(&node, port::NEXT, handling, now, directory, out);
            }
            // Nothing answered: the same exit as a refusal, for the reason the override's phase gives.
            Event::TimerFired { timer: fired } if fired == timer => {
                let reason = format!("nothing answered within {CALL_HANDLING_MS} ms");
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("call handling was not changed: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
            }
            _ => self.phase = Phase::ChangingCallHandling { node, timer },
        }
    }

    /// Waiting for a ringing call to be taken over.
    fn picking_up_event(
        &mut self,
        node: NodeId,
        timer: TimerId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            // The two parties are talking, so this is the end of the flow for the same reason a ring
            // that answers is: there is nothing left for it to decide. Recorded as a connection rather
            // than as a note, so the call log says who the picked-up caller ended up with exactly as it
            // does for a ring.
            Event::CallPickedUp { from } => {
                out.push(Command::CancelTimer { timer });
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call ringing at {from} was picked up"),
                    },
                );
                self.outcome = Some(Outcome::Answered { by: from });
                self.phase = Phase::Connected;
            }
            Event::NothingToPickUp => {
                out.push(Command::CancelTimer { timer });
                let reason = "nothing was ringing".to_owned();
                self.exit(&node, port::NOTHING_RINGING, reason, now, directory, out);
            }
            // Nothing answered at all. The same exit as a pickup that was refused, and the reason says
            // which it was — but **not** the same exit as nothing ringing, deliberately: a caller who
            // pressed `*8` with the office quiet and one whose pickup broke are different facts, and an
            // office that announces the first would be announcing it over a call it had failed to take.
            Event::TimerFired { timer: fired } if fired == timer => {
                let reason = format!("nothing answered within {PICK_UP_MS} ms");
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call could not be picked up: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
            }
            _ => self.phase = Phase::PickingUpACall { node, timer },
        }
    }

    /// A bot told about the call, and the wait for it to say it is ready.
    #[allow(clippy::too_many_arguments)]
    fn preparing_event(
        &mut self,
        node: NodeId,
        timer: TimerId,
        bot: VoiceBotId,
        pool: Option<PoolTry>,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::VoiceBotReady {
                record,
                dial: Some(number),
            } => {
                out.push(Command::CancelTimer { timer });
                self.dial_instead_of_the_bot(&node, &bot, (number, record), now, directory, out);
            }
            Event::VoiceBotReady { record, dial: None } => {
                out.push(Command::CancelTimer { timer });
                // `ready_record` is optional, so a bot that asks for a recording on a flow that never drew
                // the port still takes the call, by `ready`, rather than failing it on a cable that was
                // never required.
                let by_record = record
                    && self
                        .flow
                        .next(&node, &PortId::from(port::READY_RECORD))
                        .is_some();
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: if by_record {
                            format!("voice bot {bot} is ready and asks for the call to be recorded")
                        } else if record {
                            format!(
                                "voice bot {bot} is ready and asks for the call to be recorded, \
                                 but ready_record is not connected; taking ready"
                            )
                        } else {
                            format!("voice bot {bot} is ready")
                        },
                    },
                );
                self.prepared_bot = Some(bot);
                let (port, reason) = if by_record {
                    (port::READY_RECORD, "the bot is ready and asks to record")
                } else {
                    (port::READY, "the bot is ready")
                };
                self.exit(&node, port, reason.to_owned(), now, directory, out);
            }
            Event::VoiceBotNotPrepared { reason } => {
                out.push(Command::CancelTimer { timer });
                out.push(Command::ReleasePreparedVoiceBot);
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("voice bot {bot} could not be prepared: {reason}"),
                    },
                );
                // A bot chosen from a pool that is not ready is skipped and the next one tried, within the
                // wait the block was given; a block naming one bot has no next.
                match pool {
                    Some(attempt) => self.choose_for(node, attempt, now, directory, out),
                    None => self.exit(&node, port::UNAVAILABLE, reason, now, directory, out),
                }
            }
            // The bot never said. The same exit as a refusal, because to the flow a bot that stays
            // silent and one that says no are the same fact: there is no bot to hand the call to.
            Event::TimerFired { timer: fired } if fired == timer => {
                out.push(Command::ReleasePreparedVoiceBot);
                let reason = format!("voice bot {bot} was not ready in time");
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: reason.clone(),
                    },
                );
                self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
            }
            _ => {
                self.phase = Phase::PreparingABot {
                    node,
                    timer,
                    bot,
                    pool,
                }
            }
        }
    }

    fn transcribing_event(
        &mut self,
        node: NodeId,
        timer: TimerId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::TranscriptionStarted => {
                out.push(Command::CancelTimer { timer });
                self.exit(
                    &node,
                    port::NEXT,
                    "transcribing".to_owned(),
                    now,
                    directory,
                    out,
                );
            }
            Event::TranscriptionUnavailable { reason } => {
                out.push(Command::CancelTimer { timer });
                // Recorded as a note as well as a port, because the port only says that it did not
                // start and an operator reading the call afterwards needs to know which of the several
                // reasons it was.
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call is not being transcribed: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
            }
            // Nothing answered. The same exit as a refusal, because from the flow's point of view they
            // are the same thing — the call is not being transcribed — and a port of its own would be a
            // second cable an author has to draw to the same place. The reason says which it was.
            Event::TimerFired { timer: fired } if fired == timer => {
                let reason = format!("nothing answered within {TRANSCRIPTION_START_MS} ms");
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call is not being transcribed: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
            }
            _ => self.phase = Phase::Transcribing { node, timer },
        }
    }

    // ── listening to the call ────────────────────────────────────────────────

    /// The listener's copy started, or did not and why. Either way the call carries on: `next` when the copy
    /// is running (or will be the moment there is audio), `failed` when it is not. As for a transcript, a
    /// copy of a call is not a part of it, so nothing here is worth the call.
    fn listening_event(
        &mut self,
        node: NodeId,
        timer: TimerId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::ListeningStarted => {
                out.push(Command::CancelTimer { timer });
                self.exit(
                    &node,
                    port::NEXT,
                    "listening".to_owned(),
                    now,
                    directory,
                    out,
                );
            }
            Event::ListeningUnavailable { reason } => {
                out.push(Command::CancelTimer { timer });
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call is not being listened to: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
            }
            // Nothing answered: the same exit as a refusal, for the reason the transcript's gives.
            Event::TimerFired { timer: fired } if fired == timer => {
                let reason = format!("nothing answered within {LISTEN_START_MS} ms");
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call is not being listened to: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
            }
            _ => self.phase = Phase::Listening { node, timer },
        }
    }

    // ── translating the call ─────────────────────────────────────────────────

    /// Told whether there is a translator, or not told. Either way the call carries on: `next` when it
    /// will be translated once it connects, `failed` when it will not. An author who must not proceed
    /// untranslated wires `failed` to a refusal.
    fn translating_event(
        &mut self,
        node: NodeId,
        timer: TimerId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::TranslationStarted => {
                out.push(Command::CancelTimer { timer });
                self.exit(
                    &node,
                    port::NEXT,
                    "translating".to_owned(),
                    now,
                    directory,
                    out,
                );
            }
            Event::TranslationUnavailable { reason } => {
                out.push(Command::CancelTimer { timer });
                self.translation_not_available(&node, reason, now, directory, out);
            }
            Event::TimerFired { timer: fired } if fired == timer => {
                let reason = format!("nothing answered within {TRANSLATION_START_MS} ms");
                self.translation_not_available(&node, reason, now, directory, out);
            }
            _ => self.phase = Phase::Translating { node, timer },
        }
    }

    /// Note why the call will not be translated, then leave by `failed`.
    fn translation_not_available(
        &mut self,
        node: &NodeId,
        reason: String,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        self.record(
            now,
            Some(node),
            Step::Note {
                text: format!("the call is not being translated: {reason}"),
            },
        );
        self.exit(node, port::FAILED, reason, now, directory, out);
    }

    // ── recording the call ───────────────────────────────────────────────────

    /// Ask for the call's recording and wait [`RECORDING_START_MS`] for it.
    ///
    /// One function rather than two call sites, because the two paths into it — with a notice and
    /// without — have to arm the same timer and enter the same phase, and the one that is easy to
    /// forget is the timer, whose absence is a flow that waits for a recording for ever.
    fn start_the_recording(&mut self, node: &NodeId, max_secs: u32, out: &mut Vec<Command>) {
        out.push(Command::StartCallRecording { max_secs });
        let timer = self.start_timer(RECORDING_START_MS, out);
        self.phase = Phase::StartingTheRecording {
            node: node.clone(),
            timer,
        };
    }

    /// The notice that the call is about to be recorded has finished playing, so ask for the recording.
    ///
    /// A notice that could not be played takes `failed` rather than recording anyway. That is the safe
    /// direction and the only defensible one: the author asked for the parties to be told, so a call
    /// recorded without them being told is the one outcome this step must never produce.
    fn recording_notice_event(
        &mut self,
        node: NodeId,
        event: Event,
        now: Timestamp,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::PlaybackFinished => {
                let max_secs = self.recording_limit(&node);
                self.start_the_recording(&node, max_secs, out);
            }
            Event::CallerHungUp => self.caller_hung_up(now, out),
            _ => self.phase = Phase::AnnouncingTheRecording { node },
        }
    }

    /// The limit the Record step at `node` carries, read back from the flow.
    ///
    /// Read from the flow rather than carried through the phase so that the phase stays comparable and
    /// small; the node is already there and the flow is immutable for the life of the call, so this
    /// cannot read a different number than the step was entered with.
    fn recording_limit(&self, node: &NodeId) -> u32 {
        self.flow
            .nodes
            .iter()
            .find(|candidate| &candidate.id == node)
            .and_then(|candidate| match &candidate.block {
                Block::RecordCall(block) => Some(block.max_secs),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// Recording, or not recording and why. Either way the call carries on: `next` when its audio is
    /// being written, `failed` when it is not.
    ///
    /// Both exits leave through a port rather than ending anything, for the reason
    /// [`Self::transcribing_event`] gives: a recording is a record of a call and not a part of it, so
    /// there is no failure here worth a caller's call. An author who must not have an unrecorded call
    /// wires `failed` to a refusal, which is what that port is for.
    fn starting_recording_event(
        &mut self,
        node: NodeId,
        timer: TimerId,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::CallRecordingStarted => {
                out.push(Command::CancelTimer { timer });
                self.exit(
                    &node,
                    port::NEXT,
                    "recording".to_owned(),
                    now,
                    directory,
                    out,
                );
            }
            Event::CallRecordingUnavailable { reason } => {
                out.push(Command::CancelTimer { timer });
                // A note as well as a port: the port only says it did not start, and an operator
                // reading the call afterwards needs to know which of the several reasons it was.
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call is not being recorded: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
            }
            // Nothing answered. The same exit as a refusal, because from the flow's point of view they
            // are the same thing — the call is not being recorded — and a port of its own would be a
            // second cable an author has to draw to the same place. The reason says which it was.
            Event::TimerFired { timer: fired } if fired == timer => {
                let reason = format!("nothing answered within {RECORDING_START_MS} ms");
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call is not being recorded: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
            }
            Event::CallerHungUp => self.caller_hung_up(now, out),
            _ => self.phase = Phase::StartingTheRecording { node, timer },
        }
    }

    // ── menus ───────────────────────────────────────────────────────────────────────────────────

    fn menu_event(
        &mut self,
        mut state: MenuState,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let Some(menu) = self.menu_block(&state.node) else {
            self.fail(
                Some(state.node.clone()),
                "the menu block disappeared".to_owned(),
                now,
                out,
            );
            return;
        };
        match event {
            Event::Digit { key } => {
                match state.stage {
                    MenuStage::Prompt => out.push(Command::StopPlayback),
                    MenuStage::InvalidPrompt => {
                        out.push(Command::StopPlayback);
                        state.attempt += 1;
                        state.collected.clear();
                    }
                    MenuStage::Waiting => {
                        if let Some(timer) = state.timer.take() {
                            out.push(Command::CancelTimer { timer });
                        }
                    }
                }
                state.collected.push(key);
                self.menu_evaluate(state, &menu, now, directory, out);
            }
            Event::PlaybackFinished => match state.stage {
                MenuStage::Prompt => {
                    state.stage = MenuStage::Waiting;
                    state.timer = Some(self.start_timer(u64::from(menu.response_timeout_ms), out));
                    self.phase = Phase::Menu(state);
                }
                MenuStage::InvalidPrompt => {
                    state.attempt += 1;
                    state.stage = MenuStage::Prompt;
                    out.push(Command::Play {
                        prompt: menu.prompt.clone(),
                    });
                    self.phase = Phase::Menu(state);
                }
                MenuStage::Waiting => self.phase = Phase::Menu(state),
            },
            Event::TimerFired { timer } if state.timer == Some(timer) => {
                state.timer = None;
                if state.collected.is_empty() {
                    self.menu_no_input(state, &menu, now, directory, out);
                } else {
                    self.menu_invalid(state, &menu, now, directory, out);
                }
            }
            _ => self.phase = Phase::Menu(state),
        }
    }

    fn menu_evaluate(
        &mut self,
        mut state: MenuState,
        menu: &IvrMenu,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        if let Some(option) = menu
            .options
            .iter()
            .find(|option| option.digits == state.collected)
        {
            let reason = format!("pressed {}", state.collected);
            self.exit(
                &state.node,
                option.port.as_str(),
                reason,
                now,
                directory,
                out,
            );
        } else if menu
            .options
            .iter()
            .any(|option| option.digits.starts_with(state.collected.as_str()))
        {
            state.stage = MenuStage::Waiting;
            state.timer = Some(self.start_timer(u64::from(menu.digit_timeout_ms), out));
            self.phase = Phase::Menu(state);
        } else {
            self.menu_invalid(state, menu, now, directory, out);
        }
    }

    fn menu_invalid(
        &mut self,
        mut state: MenuState,
        menu: &IvrMenu,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let pressed = std::mem::take(&mut state.collected);
        if state.attempt >= menu.attempts {
            let reason = format!(
                "pressed {pressed}, no such option, after {} attempts",
                menu.attempts
            );
            self.exit(&state.node, port::INVALID, reason, now, directory, out);
            return;
        }
        self.record(
            now,
            Some(&state.node),
            Step::Note {
                text: format!(
                    "pressed {pressed}, no such option; attempt {} of {}",
                    state.attempt, menu.attempts
                ),
            },
        );
        match &menu.invalid_prompt {
            Some(prompt) => {
                out.push(Command::Play {
                    prompt: prompt.clone(),
                });
                state.stage = MenuStage::InvalidPrompt;
            }
            None => {
                state.attempt += 1;
                out.push(Command::Play {
                    prompt: menu.prompt.clone(),
                });
                state.stage = MenuStage::Prompt;
            }
        }
        self.phase = Phase::Menu(state);
    }

    fn menu_no_input(
        &mut self,
        mut state: MenuState,
        menu: &IvrMenu,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        if state.attempt >= menu.attempts {
            let reason = format!("no key pressed after {} attempts", menu.attempts);
            self.exit(&state.node, port::NO_INPUT, reason, now, directory, out);
            return;
        }
        self.record(
            now,
            Some(&state.node),
            Step::Note {
                text: format!(
                    "no key pressed; attempt {} of {}",
                    state.attempt, menu.attempts
                ),
            },
        );
        state.attempt += 1;
        state.stage = MenuStage::Prompt;
        out.push(Command::Play {
            prompt: menu.prompt.clone(),
        });
        self.phase = Phase::Menu(state);
    }

    fn menu_block(&self, node: &NodeId) -> Option<IvrMenu> {
        match self.flow.node(node).map(|node| &node.block) {
            Some(Block::IvrMenu(menu)) => Some(menu.clone()),
            _ => None,
        }
    }

    // ── ringing ─────────────────────────────────────────────────────────────────────────────────

    /// End the call because it was placed to `extension`, which rejects anonymous callers, by a caller who
    /// withheld their identity: `433 Anonymity Disallowed`, whatever the flow draws for an unavailable
    /// extension. Nothing has been rung, and nothing is forwarded or sent to a mailbox: a mailbox would take
    /// the very call the extension said it does not want.
    fn reject_anonymous_caller(
        &mut self,
        node: &NodeId,
        extension: &ExtensionId,
        now: Timestamp,
        out: &mut Vec<Command>,
    ) {
        self.record(
            now,
            Some(node),
            Step::Note {
                text: format!(
                    "extension {extension} rejects anonymous callers, and this caller withheld their identity"
                ),
            },
        );
        out.push(Command::Hangup {
            cause: HangupCause::AnonymityDisallowed,
        });
        self.finish(
            Outcome::AnonymousRejected {
                node: node.clone(),
                extension: extension.clone(),
            },
            now,
        );
    }

    /// Ring one extension, as its own settings say: not at all on do-not-disturb, somewhere else when it
    /// forwards every call, and otherwise its phone, with the forward it has for a busy or an unanswered
    /// call kept ready.
    ///
    /// **This is the one place an extension's own forwarding is read for a call placed to it**, which is
    /// why a direct dial, a flow's Ring extension block and the simulator all behave alike.
    fn ring_one_extension(
        &mut self,
        node: NodeId,
        extension: &ExtensionId,
        timeout_secs: u16,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        if self.caller_withheld && directory.extension_rejects_anonymous(extension) {
            self.reject_anonymous_caller(&node, extension, now, out);
            return;
        }
        if directory.extension_do_not_disturb(extension) {
            self.exit(
                &node,
                port::UNAVAILABLE,
                format!("extension {extension} is on do not disturb"),
                now,
                directory,
                out,
            );
            return;
        }
        let forwarding = directory
            .extension_forwarding(extension)
            .filter(|forwarding| forwarding.is_set())
            .cloned();
        if let Some(always) = forwarding
            .as_ref()
            .and_then(|forwarding| forwarding.always.clone())
        {
            self.forward(
                node,
                extension,
                always,
                DivertReason::Unconditional,
                ForwardChain {
                    hops: 0,
                    fallback_timeout_secs: timeout_secs,
                },
                now,
                directory,
                out,
            );
            return;
        }
        // The extension's own no-answer time governs when it has a no-answer forward, whether it is
        // shorter or longer than the block's: it is the person's own setting for how long their phone
        // rings before the call goes on.
        let ring_secs = match &forwarding {
            Some(forwarding) if forwarding.no_answer.is_some() => forwarding.no_answer_seconds,
            _ => timeout_secs,
        };
        self.start_ring(
            node,
            vec![extension.clone()],
            RingStrategy::All,
            ring_secs,
            out,
        );
        if let (Phase::Ringing(state), Some(forwarding)) = (&mut self.phase, forwarding) {
            state.forwarding = Some(RingForwarding {
                extension: extension.clone(),
                forwarding,
                fallback_timeout_secs: timeout_secs,
            });
        }
    }

    /// Send the call on from `from` to `target`, because `reason`.
    ///
    /// An extension forwarded to is rung exactly as a call placed to it would be: do-not-disturb takes the
    /// call out through the block's `unavailable` port, a forward of every call is followed without ringing
    /// anything, and its own busy and no-answer forwards are kept ready for the ring. A number outside is
    /// placed through the organisation's outbound trunks with the diversion headers saying whose call it
    /// was. Both go out as [`Command::Divert`], so the far end is told the same thing a Divert block tells.
    ///
    /// Bounded by [`MAX_FORWARD_HOPS`]; past it the call leaves by the port `reason` would have taken had
    /// there been no forward, which says why it could not be placed.
    #[allow(clippy::too_many_arguments)]
    fn forward(
        &mut self,
        node: NodeId,
        from: &ExtensionId,
        target: ForwardTarget,
        reason: DivertReason,
        chain: ForwardChain,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let refused_port = match reason {
            DivertReason::UserBusy => port::BUSY,
            DivertReason::NoAnswer => port::NO_ANSWER,
            DivertReason::Unconditional | DivertReason::Unavailable => port::UNAVAILABLE,
        };
        if chain.hops >= MAX_FORWARD_HOPS {
            self.exit(
                &node,
                refused_port,
                format!(
                    "extension {from} forwards on to {}, but the call has been forwarded {MAX_FORWARD_HOPS} times already; the forwards loop or run too long",
                    target.describe()
                ),
                now,
                directory,
                out,
            );
            return;
        }
        let chain = ForwardChain {
            hops: chain.hops + 1,
            ..chain
        };
        let original_number = self.variable(variable::DIALLED_NUMBER).to_owned();
        let (divert_to, diverted_to, timeout_secs) = match &target {
            ForwardTarget::Extension { extension: next } => {
                if !directory.has_extension(next) {
                    self.exit(
                        &node,
                        refused_port,
                        format!(
                            "extension {from} forwards to extension {next}, which does not exist"
                        ),
                        now,
                        directory,
                        out,
                    );
                    return;
                }
                if self.caller_withheld && directory.extension_rejects_anonymous(next) {
                    self.reject_anonymous_caller(&node, next, now, out);
                    return;
                }
                if directory.extension_do_not_disturb(next) {
                    self.exit(
                        &node,
                        port::UNAVAILABLE,
                        format!(
                            "extension {from} forwards to extension {next}, which is on do not disturb"
                        ),
                        now,
                        directory,
                        out,
                    );
                    return;
                }
                let next_forwarding = directory
                    .extension_forwarding(next)
                    .filter(|forwarding| forwarding.is_set());
                if let Some(always) =
                    next_forwarding.and_then(|forwarding| forwarding.always.clone())
                {
                    // Nothing is rung for an extension that forwards every call, so the hop is only a
                    // note in the trace; the chain it adds to is what stops a loop of them.
                    self.record(
                        now,
                        Some(&node),
                        Step::Note {
                            text: format!(
                                "extension {from} forwards ({reason}) to extension {next}, which forwards every call"
                            ),
                        },
                    );
                    self.forward(
                        node,
                        next,
                        always,
                        DivertReason::Unconditional,
                        chain,
                        now,
                        directory,
                        out,
                    );
                    return;
                }
                let timeout_secs = match next_forwarding {
                    Some(forwarding) if forwarding.no_answer.is_some() => {
                        forwarding.no_answer_seconds
                    }
                    _ => chain.fallback_timeout_secs,
                };
                (
                    DivertTo::Extension {
                        extension: next.clone(),
                    },
                    DivertedTo::Extension(next.clone()),
                    timeout_secs,
                )
            }
            ForwardTarget::Number { number } => {
                let trunks = directory.forwarding_trunks().to_vec();
                // An IMS line's forward leaves through the core, whose BGCF owns the breakout, so it needs
                // no trunk of the organisation's own. The command still carries the trunks there are: a
                // call that did not come through the core (a phone registered here) leaves by them.
                if trunks.is_empty() && !directory.extension_has_ims_line(from) {
                    self.exit(
                        &node,
                        refused_port,
                        format!(
                            "extension {from} forwards to {number}, but the organisation has no trunk that carries calls out"
                        ),
                        now,
                        directory,
                        out,
                    );
                    return;
                }
                let sent =
                    match numbers::outgoing(directory.number_plan(), number, &NumberForm::E164) {
                        Ok(sent) => sent,
                        Err(unwritable) => {
                            self.fail(
                                Some(node),
                                format!(
                                    "{}, so the forward from extension {from} was never placed",
                                    unwritable_reason(number, unwritable)
                                ),
                                now,
                                out,
                            );
                            return;
                        }
                    };
                // The forwarded caller is shown as themselves, and the diversion headers say whose call
                // it was. A caller that is one of our own extensions has no number a carrier can place,
                // so it shows what a call out from that extension shows: its outbound caller ID, or the
                // trunk's own number.
                let caller = self.variable(variable::CALLER_NUMBER).to_owned();
                let caller_id = if directory.has_extension(&ExtensionId::from(caller.as_str())) {
                    match directory
                        .extension_outbound_caller_id(&ExtensionId::from(caller.as_str()))
                    {
                        Some(shown) => CallerId::Fixed {
                            number: shown.to_owned(),
                        },
                        None => CallerId::Trunk,
                    }
                } else {
                    CallerId::Caller
                };
                (
                    DivertTo::Number {
                        number: sent.clone(),
                        trunks,
                        caller_id,
                    },
                    DivertedTo::Number(sent),
                    chain.fallback_timeout_secs,
                )
            }
        };
        self.record(
            now,
            Some(&node),
            Step::Note {
                text: format!(
                    "extension {from} forwards ({reason}): diverting to {}",
                    divert_to.describe()
                ),
            },
        );
        self.phase = Phase::Diverting {
            node,
            to: diverted_to,
            chain: Some(chain),
        };
        out.push(Command::Divert {
            original_number,
            diverting_number: from.as_str().to_owned(),
            reason,
            target: divert_to,
            timeout_ms: u64::from(timeout_secs) * 1000,
        });
    }

    fn start_ring(
        &mut self,
        node: NodeId,
        members: Vec<ExtensionId>,
        strategy: RingStrategy,
        timeout_secs: u16,
        out: &mut Vec<Command>,
    ) {
        let timeout_ms = u64::from(timeout_secs) * 1000;
        let targets = match strategy {
            RingStrategy::All => members.clone(),
            RingStrategy::Sequential => members.first().cloned().into_iter().collect(),
        };
        out.push(Command::Ring {
            targets,
            timeout_ms,
        });
        self.phase = Phase::Ringing(RingState {
            forwarding: None,
            node,
            members,
            strategy,
            timeout_ms,
            index: 0,
            any_rang: false,
            any_busy: false,
        });
    }

    /// What became of an outbound call. Answered ends the flow, as a ring that is answered does;
    /// anything else takes the port that says why, so the flow can try elsewhere or say sorry.
    fn dial_out_event(
        &mut self,
        node: NodeId,
        number: String,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let (port, reason, code) = match event {
            Event::DialOutAnswered => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("{number} answered"),
                    },
                );
                self.outcome = Some(Outcome::DialledOut { number });
                self.phase = Phase::Connected;
                return;
            }
            Event::DialOutBusy => (port::BUSY, format!("{number} is busy"), BUSY_HERE),
            Event::DialOutRejected { code } => (
                port::REJECTED,
                match code {
                    Some(code) => format!("{number} refused the call ({code})"),
                    None => format!("{number} refused the call"),
                },
                code.unwrap_or(DECLINE),
            ),
            Event::DialOutNoAnswer => (
                port::NO_ANSWER,
                format!("{number} did not answer"),
                REQUEST_TIMEOUT,
            ),
            Event::DialOutNoRoute => (
                port::NO_ROUTE,
                format!("no trunk would take a call to {number}"),
                SERVICE_UNAVAILABLE,
            ),
            // Anything else is not about this dial; keep waiting for the one that is.
            other => {
                self.phase = Phase::DiallingOut { node, number };
                let _ = other;
                return;
            }
        };
        // Unconnected, this port relays the far end's answer instead of failing the call: a carrier's
        // refusal is final, so there is nothing for a flow to decide and nowhere else to send it.
        if self.flow.next(&node, &PortId::from(port)).is_none() {
            self.relay(&node, port, reason, (number, code), now, out);
            return;
        }
        self.exit(&node, port, reason, now, directory, out);
    }

    /// What became of a diverted call. Answered ends the flow, as a ring that is answered does; the
    /// three failures take the port that says why, so the flow can take a message or say sorry.
    ///
    /// A carrier's refusal and a trunk that would not take the call both read as unreachable here,
    /// rather than each having a port of its own as a dial out's do. A divert is a decision this PBX
    /// made on the caller's behalf, so what the flow has to decide is the same either way: the
    /// forwarding did not work, and the caller is still holding the line.
    #[allow(clippy::too_many_arguments)]
    fn divert_event(
        &mut self,
        node: NodeId,
        to: DivertedTo,
        chain: Option<ForwardChain>,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let (port, reason) = match event {
            Event::DivertAnswered => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("{} answered the diverted call", to.describe()),
                    },
                );
                self.outcome = Some(match to {
                    // A divert to one of ours is answered by that extension, exactly as a ring is: the
                    // call log shows who took it.
                    DivertedTo::Extension(extension) => Outcome::Answered { by: extension },
                    DivertedTo::Number(number) => Outcome::DialledOut { number },
                });
                self.phase = Phase::Connected;
                return;
            }
            Event::DivertBusy | Event::DivertNoAnswer | Event::DivertUnavailable => {
                // A call an extension's forwarding sent here may be forwarded on by the extension it
                // reached, by that extension's own settings: its busy forward for a busy phone, its
                // no-answer forward for one that did not answer or cannot be reached.
                if let (Some(chain), DivertedTo::Extension(reached)) = (chain, &to) {
                    let (reason, onward) = match event {
                        Event::DivertBusy => (
                            DivertReason::UserBusy,
                            directory
                                .extension_forwarding(reached)
                                .and_then(|forwarding| forwarding.busy.clone()),
                        ),
                        Event::DivertNoAnswer => (
                            DivertReason::NoAnswer,
                            directory
                                .extension_forwarding(reached)
                                .and_then(|forwarding| forwarding.no_answer.clone()),
                        ),
                        _ => (
                            DivertReason::Unavailable,
                            directory
                                .extension_forwarding(reached)
                                .and_then(|forwarding| forwarding.no_answer.clone()),
                        ),
                    };
                    if let Some(onward) = onward {
                        let reached = reached.clone();
                        self.forward(node, &reached, onward, reason, chain, now, directory, out);
                        return;
                    }
                }
                match event {
                    Event::DivertBusy => (port::BUSY, format!("{} is busy", to.describe())),
                    Event::DivertNoAnswer => {
                        (port::NO_ANSWER, format!("{} did not answer", to.describe()))
                    }
                    _ => (
                        port::UNAVAILABLE,
                        format!("{} could not be reached", to.describe()),
                    ),
                }
            }
            // Anything else is not about this divert; keep waiting for the one that is.
            other => {
                self.phase = Phase::Diverting { node, to, chain };
                let _ = other;
                return;
            }
        };
        self.exit(&node, port, reason, now, directory, out);
    }

    fn ring_event(
        &mut self,
        mut state: RingState,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        // The one extension a ring was for may forward the call on when it is busy or does not answer.
        // Not an unreachable phone's own forward (the same no-answer one is taken: nobody can answer it).
        if let Some(ring) = &state.forwarding {
            let (reason, onward) = match event {
                Event::RingBusy => (DivertReason::UserBusy, ring.forwarding.busy.clone()),
                Event::RingNoAnswer => (DivertReason::NoAnswer, ring.forwarding.no_answer.clone()),
                Event::RingUnavailable => {
                    (DivertReason::Unavailable, ring.forwarding.no_answer.clone())
                }
                _ => (DivertReason::Unconditional, None),
            };
            if let Some(onward) = onward {
                let from = ring.extension.clone();
                let fallback_timeout_secs = ring.fallback_timeout_secs;
                self.forward(
                    state.node,
                    &from,
                    onward,
                    reason,
                    ForwardChain {
                        hops: 0,
                        fallback_timeout_secs,
                    },
                    now,
                    directory,
                    out,
                );
                return;
            }
        }
        match event {
            Event::RingAnswered { by } => {
                self.record(
                    now,
                    Some(&state.node),
                    Step::Connected {
                        extension: by.clone(),
                    },
                );
                self.outcome = Some(Outcome::Answered { by });
                self.phase = Phase::Connected;
            }
            Event::RingBusy | Event::RingUnavailable => {
                let busy = matches!(event, Event::RingBusy);
                match state.strategy {
                    RingStrategy::All => {
                        let (port, reason) = if busy {
                            (port::BUSY, "busy".to_owned())
                        } else {
                            (port::UNAVAILABLE, "not reachable".to_owned())
                        };
                        self.exit(&state.node, port, reason, now, directory, out);
                    }
                    RingStrategy::Sequential => {
                        state.any_busy |= busy;
                        self.ring_next_member(state, now, directory, out);
                    }
                }
            }
            Event::RingNoAnswer => match state.strategy {
                RingStrategy::All => {
                    let reason = format!("no answer within {} s", state.timeout_ms / 1000);
                    self.exit(&state.node, port::NO_ANSWER, reason, now, directory, out);
                }
                RingStrategy::Sequential => {
                    state.any_rang = true;
                    self.ring_next_member(state, now, directory, out);
                }
            },
            _ => self.phase = Phase::Ringing(state),
        }
    }

    fn ring_next_member(
        &mut self,
        mut state: RingState,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        state.index += 1;
        if let Some(member) = state.members.get(state.index).cloned() {
            let timeout_ms = state.timeout_ms;
            out.push(Command::Ring {
                targets: vec![member],
                timeout_ms,
            });
            self.phase = Phase::Ringing(state);
            return;
        }
        let (port, reason) = if state.any_rang {
            (port::NO_ANSWER, "nobody answered")
        } else if state.any_busy {
            (port::BUSY, "everyone busy")
        } else {
            (port::UNAVAILABLE, "nobody reachable")
        };
        self.exit(&state.node, port, reason.to_owned(), now, directory, out);
    }

    // ── voice bots ──────────────────────────────────────────────────────────────────────────────

    /// Hand the caller's audio to the bot and start the deadline it has to report by.
    ///
    /// No settling pause in front of this, unlike a prompt ([`MEDIA_SETTLE_MS`]). There is nothing to
    /// hold back: the bot decides when it speaks, and by the time it has recognised silence, asked a
    /// model and synthesised a greeting, the media path has been up for far longer than the pause
    /// would have been. A pause here would only delay the point at which the bot starts listening.
    ///
    /// The call is marked answered because the adapter answers it in the act of attaching the bot —
    /// making the bot the caller's far side *is* the answer, which is why there is no `Command::Answer`
    /// beside this one.
    fn start_voice(
        &mut self,
        node: NodeId,
        named: Option<&VoiceBotId>,
        pool: Option<&BotPool>,
        conversation: Conversation,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match Self::pool_in_effect(named, pool, directory) {
            // One bot, or none named: exactly what a block did before pools existed.
            (named, None) => {
                // Which bot, decided from the block and the organisation's bots together. The three ways it
                // can fail all mean the same thing to the call — there is no bot to hand it to — so they all
                // take the block's unavailable port, each saying which of the three it was. Nothing is
                // attached and the call is **not** marked answered, because nothing answered it: a prompt
                // after this one still answers the call, and a ring after it still rings.
                //
                // Left through `exit`, which is the same way a bot's own report leaves this block, so there
                // is one way out of a voice block rather than two. It drives the rest of the flow itself and
                // the caller returns straight after, and the step budget it is bounded by lives on `self`, so
                // following the path from here counts against the same ceiling the loop does.
                //
                // The operator's bot is handed the caller exactly as one of the organisation's would be: the
                // command names it by id, and the adapter reaches it and mints its session the same way.
                match resolve_voice_bot(named, directory) {
                    Ok(bot) => self.hand_to_bot(node, bot, conversation, None, now, out),
                    Err(reason) => self.exit(&node, port::UNAVAILABLE, reason, now, directory, out),
                }
            }
            (_, Some(pool)) => {
                let attempt = PoolTry {
                    pool: pool.clone(),
                    usage: BotUse::Conversation(conversation.clone()),
                    tried: Vec::new(),
                };
                // A bot an earlier Prepare bot block got ready is used by a pool that names it: the choice
                // was made there, and it is not made again. Any other prepared bot is not coming.
                match self.prepared_bot.clone() {
                    Some(prepared) if pool.names(&prepared) => {
                        self.hand_to_bot(node, prepared, conversation, Some(attempt), now, out);
                    }
                    Some(_) => {
                        self.prepared_bot = None;
                        out.push(Command::ReleasePreparedVoiceBot);
                        self.choose_for(node, attempt, now, directory, out);
                    }
                    None => self.choose_for(node, attempt, now, directory, out),
                }
            }
        }
    }

    /// The bot a block means, once the deployment's rule about bots is applied to what the block named.
    ///
    /// A pool is consulted only while organisations may use bots of their own. When the operator allows
    /// only its own bot, every voice block goes to that bot whatever it names (see
    /// [`choose_voice_bot`]), so a pool collapses to a single named bot and the ordinary resolution
    /// answers for it, saying the operator's bot when that is what it is.
    fn pool_in_effect<'a>(
        named: Option<&'a VoiceBotId>,
        pool: Option<&'a BotPool>,
        directory: &dyn Directory,
    ) -> (Option<&'a VoiceBotId>, Option<&'a BotPool>) {
        match pool {
            Some(pool) if directory.organisations_may_add_bots() => (None, Some(pool)),
            Some(pool) => (pool.members.first().map(|member| &member.bot), None),
            None => (named, None),
        }
    }

    /// Hand the caller to `bot` and start the deadline it has to report by.
    ///
    /// The tail of [`Self::start_voice`] once one bot is settled on, by naming or by a pool's choice, so
    /// there is one way a bot is given a call.
    fn hand_to_bot(
        &mut self,
        node: NodeId,
        bot: VoiceBotId,
        conversation: Conversation,
        mut pool: Option<PoolTry>,
        _now: Timestamp,
        out: &mut Vec<Command>,
    ) {
        // What an earlier Prepare bot block got ready is reused only by the bot it was ready for. A
        // different bot means the prepared one is not coming, so it is let go before the new one starts.
        let prepared = match self.prepared_bot.take() {
            Some(prepared) if prepared == bot => true,
            Some(_) => {
                out.push(Command::ReleasePreparedVoiceBot);
                false
            }
            None => false,
        };
        let Conversation {
            instructions,
            options,
            destinations,
            max_secs,
        } = conversation;
        let timeout_ms = u64::from(max_secs) * 1000;
        if let Some(attempt) = pool.as_mut() {
            attempt.tried.push(bot.clone());
        }
        self.voice_bots.push(VoiceBotVisit {
            bot: bot.clone(),
            report: None,
        });
        out.push(Command::StartVoiceBot {
            bot,
            instructions,
            options,
            destinations,
            timeout_ms,
            prepared,
        });
        self.answered = true;
        // Whether the adapter answers the call with the bot or gives it a leg the engine already holds,
        // the bot is the caller's far side from here until something asks for the audio back.
        self.bot_holds_the_audio = true;
        let timer = self.start_timer(timeout_ms, out);
        self.phase = Phase::Voice(VoiceState {
            node,
            timer: Some(timer),
            timeout_ms,
            transfer: None,
            pool,
        });
    }

    /// Ask the backend for the next bot of the pool, or take `unavailable` when every one has been tried.
    fn choose_for(
        &mut self,
        node: NodeId,
        attempt: PoolTry,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        if attempt
            .pool
            .members
            .iter()
            .all(|member| attempt.tried.contains(&member.bot))
        {
            let reason = "every voice bot of the pool was tried and none took the call".to_owned();
            self.record(
                now,
                Some(&node),
                Step::Note {
                    text: reason.clone(),
                },
            );
            self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
            return;
        }
        out.push(Command::ChoosePoolBot {
            pool: attempt.pool.clone(),
            excluded: attempt.tried.clone(),
        });
        let timer = self.start_timer(POOL_CHOICE_MS, out);
        self.phase = Phase::ChoosingABot {
            node,
            timer,
            attempt,
        };
    }

    /// The backend's answer to [`Command::ChoosePoolBot`].
    fn choosing_event(
        &mut self,
        node: NodeId,
        timer: TimerId,
        attempt: PoolTry,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::PoolBotChosen { bot } => {
                out.push(Command::CancelTimer { timer });
                if !attempt.pool.names(&bot) || attempt.tried.contains(&bot) {
                    // A backend that offers a bot the pool does not name, or one already given the call,
                    // is a broken backend. The call is still answered rather than left waiting.
                    out.push(Command::ReleasePreparedVoiceBot);
                    let reason =
                        format!("the backend chose voice bot {bot}, which this pool cannot use");
                    self.record(
                        now,
                        Some(&node),
                        Step::Note {
                            text: reason.clone(),
                        },
                    );
                    self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
                    return;
                }
                let rule = attempt.pool.rule.as_str();
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("voice bot {bot} chosen from the pool ({rule})"),
                    },
                );
                match attempt.usage.clone() {
                    BotUse::Conversation(conversation) => {
                        self.hand_to_bot(node, bot, conversation, Some(attempt), now, out);
                    }
                    BotUse::Preparation { wait_ms, since } => {
                        let spent = u64::try_from(now.duration_since(since).as_millis())
                            .unwrap_or(u64::MAX);
                        match wait_ms.checked_sub(spent).filter(|left| *left > 0) {
                            Some(left) => self.begin_preparing(node, bot, left, Some(attempt), out),
                            None => {
                                out.push(Command::ReleasePreparedVoiceBot);
                                let reason =
                                    "no voice bot of the pool was ready in time".to_owned();
                                self.record(
                                    now,
                                    Some(&node),
                                    Step::Note {
                                        text: reason.clone(),
                                    },
                                );
                                self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
                            }
                        }
                    }
                }
            }
            Event::PoolBotUnavailable { reason } => {
                out.push(Command::CancelTimer { timer });
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("no voice bot of the pool can take the call: {reason}"),
                    },
                );
                self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
            }
            Event::TimerFired { timer: fired } if fired == timer => {
                out.push(Command::ReleasePreparedVoiceBot);
                let reason = "no voice bot of the pool was chosen in time".to_owned();
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: reason.clone(),
                    },
                );
                self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
            }
            _ => {
                self.phase = Phase::ChoosingABot {
                    node,
                    timer,
                    attempt,
                }
            }
        }
    }

    /// Tell a bot about the call and wait for it to say it is ready, leaving the call as it is.
    fn start_preparing(
        &mut self,
        node: NodeId,
        named: Option<&VoiceBotId>,
        pool: Option<&BotPool>,
        max_wait_secs: u16,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let wait_ms = u64::from(max_wait_secs) * 1000;
        // A number an earlier bot gave is not this bot's answer.
        self.variables.remove(variable::PREPARED_NUMBER);
        match Self::pool_in_effect(named, pool, directory) {
            (named, None) => {
                // Resolved by the same function a voice block asks, so the two cannot disagree about which
                // bot a block means. Nothing is sent and the call is not answered when there is none.
                match resolve_voice_bot(named, directory) {
                    Ok(bot) => self.begin_preparing(node, bot, wait_ms, None, out),
                    Err(reason) => self.exit(&node, port::UNAVAILABLE, reason, now, directory, out),
                }
            }
            (_, Some(pool)) => {
                // A second Prepare bot block while one bot is already ready: only one session is kept, so
                // the earlier one is let go first.
                if self.prepared_bot.take().is_some() {
                    out.push(Command::ReleasePreparedVoiceBot);
                }
                let attempt = PoolTry {
                    pool: pool.clone(),
                    usage: BotUse::Preparation {
                        wait_ms,
                        since: now,
                    },
                    tried: Vec::new(),
                };
                self.choose_for(node, attempt, now, directory, out);
            }
        }
    }

    /// Tell `bot` about the call and start the wait for it to say it is ready.
    fn begin_preparing(
        &mut self,
        node: NodeId,
        bot: VoiceBotId,
        wait_ms: u64,
        mut pool: Option<PoolTry>,
        out: &mut Vec<Command>,
    ) {
        // A second Prepare bot block while one bot is already ready: only one session is kept, so the
        // earlier one is let go first.
        if self.prepared_bot.take().is_some() {
            out.push(Command::ReleasePreparedVoiceBot);
        }
        if let Some(attempt) = pool.as_mut() {
            attempt.tried.push(bot.clone());
        }
        out.push(Command::PrepareVoiceBot {
            bot: bot.clone(),
            ring: !self.answered,
            max_wait_secs: u16::try_from(wait_ms.div_ceil(1000)).unwrap_or(u16::MAX),
            dial: DialPorts::of(&self.flow, &node),
        });
        let timer = self.start_timer(wait_ms, out);
        self.phase = Phase::PreparingABot {
            node,
            timer,
            bot,
            pool,
        };
    }

    /// Place the transfer a bot asked for, leaving the bot on the caller while it is under way.
    ///
    /// The deadline the bot had to report by is called off rather than left running: the bot asked for
    /// something and is waiting on its verdict, so the flow waiting on the bot at the same time would
    /// be two parties each waiting on the other. A transfer that does not happen gives the bot a fresh
    /// deadline of the block's whole length, which is what lets it go on talking to the caller.
    fn start_transfer(
        &mut self,
        mut state: VoiceState,
        to: String,
        leg: TransferLeg,
        timeout_ms: u64,
        now: Timestamp,
        out: &mut Vec<Command>,
    ) {
        if let Some(timer) = state.timer.take() {
            out.push(Command::CancelTimer { timer });
        }
        let timeout_ms = timeout_ms.clamp(1_000, MAX_TRANSFER_RING_MS);
        let mode = leg.mode();
        let mut consult = None;
        let (kind, timer) = match leg {
            TransferLeg::Ring { targets } => {
                out.push(Command::RingBesideTheBot {
                    targets,
                    timeout_ms,
                });
                (TransferKind::Ring, None)
            }
            TransferLeg::DialOut {
                trunks,
                number,
                caller_id,
            } => {
                out.push(Command::DialOutBesideTheBot {
                    trunks,
                    number,
                    caller_id,
                    timeout_ms,
                });
                (TransferKind::DialOut, None)
            }
            // The caller leaves the bot and waits in the queue, which has its own clock (its maximum wait), so
            // no timer is armed here: the queue's failover is the end of the wait. The bot keeps its session,
            // and the answer is given now, before anything is settled, because the request cannot be held
            // open for a wait that may last two hours.
            TransferLeg::Queue {
                queue,
                breakout_key,
            } => {
                out.push(Command::DetachVoiceBot);
                self.bot_holds_the_audio = false;
                out.push(Command::JoinQueue { queue });
                out.push(Command::AnswerTransfer {
                    verdict: TransferVerdict::Queued,
                    reason: None,
                });
                (
                    TransferKind::Queue {
                        breakout: breakout_key,
                    },
                    None,
                )
            }
            TransferLeg::Refer { to } => {
                out.push(Command::Refer { to });
                (
                    TransferKind::Refer,
                    Some(self.start_timer(REFER_VERDICT_MS, out)),
                )
            }
            // A warm transfer: the bot lets go of the caller, who hears the organisation's hold music, and
            // the same bot calls the destination on a consult of its own. The bot is taken off the caller
            // rather than left on it, because the engine cannot play to a leg a bot holds; and the hold is
            // a looping play on the caller's own anchor rather than siphon-sip's `hold`, which (to 1.13 at
            // least) silenced the whole call both ways, music included, and sent no SIP.
            //
            // One timer bounds all of it: the ring, and the consult after it. See [`CONSULT_MS`].
            TransferLeg::Consult {
                target,
                summary,
                hold,
            } => {
                out.push(Command::DetachVoiceBot);
                self.bot_holds_the_audio = false;
                let on_hold_music = match hold {
                    HoldAudio::Prompt { prompt } => {
                        out.push(Command::PlayOnHold { prompt });
                        true
                    }
                    HoldAudio::Ringback { tone } => {
                        out.push(Command::PlayToneOnHold { tone });
                        true
                    }
                    HoldAudio::Silence => {
                        self.record(
                            now,
                            Some(&state.node),
                            Step::Note {
                                text: "the organisation chose silence, so the caller waits in silence \
                                       while the bot consults"
                                    .to_owned(),
                            },
                        );
                        false
                    }
                };
                consult = Some(ConsultInFlight {
                    extension: target.extension().cloned(),
                    on_hold_music,
                    answered: false,
                    accepted: false,
                });
                out.push(Command::PlaceConsult {
                    target,
                    summary,
                    timeout_ms,
                });
                (
                    TransferKind::Warm,
                    Some(self.start_timer(timeout_ms + CONSULT_MS, out)),
                )
            }
        };
        self.record(
            now,
            Some(&state.node),
            Step::Note {
                text: format!("the bot asked for a {mode} transfer to {}", said(&to)),
            },
        );
        state.transfer = Some(TransferInFlight {
            to,
            kind,
            timer,
            bot_gone: None,
            consult,
        });
        self.phase = Phase::Voice(state);
    }

    /// What an event means for a transfer under way: its verdict, or nothing yet.
    fn transfer_event(
        &mut self,
        mut state: VoiceState,
        mut transfer: TransferInFlight,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let not = |verdict: TransferVerdict, reason: &str| TransferSettled::NotCompleted {
            verdict,
            reason: reason.to_owned(),
        };
        let settled = match (transfer.kind, event) {
            (TransferKind::Ring, Event::RingAnswered { by }) => {
                TransferSettled::Completed { by: Some(by) }
            }
            (TransferKind::Ring, Event::RingBusy) => {
                not(TransferVerdict::Busy, "the destination is busy")
            }
            (TransferKind::Ring, Event::RingNoAnswer) => not(
                TransferVerdict::NoAnswer,
                "nobody answered at the destination",
            ),
            (TransferKind::Ring, Event::RingUnavailable) => not(
                TransferVerdict::Failed,
                "no phone at the destination could be reached, or every one declined",
            ),
            (TransferKind::DialOut, Event::DialOutAnswered) => {
                TransferSettled::Completed { by: None }
            }
            (TransferKind::DialOut, Event::DialOutBusy) => {
                not(TransferVerdict::Busy, "the number is busy")
            }
            (TransferKind::DialOut, Event::DialOutNoAnswer) => {
                not(TransferVerdict::NoAnswer, "nobody answered the number")
            }
            (
                TransferKind::DialOut,
                Event::DialOutRejected {
                    code: Some(DECLINE),
                },
            ) => not(TransferVerdict::Declined, "the far end declined the call"),
            (TransferKind::DialOut, Event::DialOutRejected { code }) => {
                TransferSettled::NotCompleted {
                    verdict: TransferVerdict::Failed,
                    reason: match code {
                        Some(code) => format!("the far end refused the call ({code})"),
                        None => "the far end refused the call".to_owned(),
                    },
                }
            }
            (TransferKind::DialOut, Event::DialOutNoRoute) => {
                not(TransferVerdict::Failed, "no trunk would take the call")
            }
            (TransferKind::Warm, Event::ConsultAnswered) => {
                if let Some(consult) = &mut transfer.consult
                    && !consult.answered
                {
                    consult.answered = true;
                    self.record(
                        now,
                        Some(&state.node),
                        Step::Note {
                            text: format!(
                                "{} answered, and the bot is asking whether they take the call",
                                said(&transfer.to)
                            ),
                        },
                    );
                }
                state.transfer = Some(transfer);
                self.phase = Phase::Voice(state);
                return;
            }
            // Accepted: the music stops and the two legs are joined. The verdict waits for the join, because
            // a bridge refused, or a destination that hangs up in the moment between, is not a transfer that
            // went through, and the caller must then go back to the bot rather than be left with nobody.
            (TransferKind::Warm, Event::ConsultAccepted) => {
                if let Some(consult) = &mut transfer.consult
                    && !consult.accepted
                {
                    consult.accepted = true;
                    consult.answered = true;
                    if consult.on_hold_music {
                        consult.on_hold_music = false;
                        out.push(Command::StopPlayback);
                    }
                    out.push(Command::ConnectConsult);
                    self.record(
                        now,
                        Some(&state.node),
                        Step::Note {
                            text: format!(
                                "{} takes the call; connecting the caller",
                                said(&transfer.to)
                            ),
                        },
                    );
                }
                state.transfer = Some(transfer);
                self.phase = Phase::Voice(state);
                return;
            }
            (TransferKind::Warm, Event::ConsultConnected)
                if transfer
                    .consult
                    .as_ref()
                    .is_some_and(|consult| consult.accepted) =>
            {
                TransferSettled::Completed {
                    by: transfer
                        .consult
                        .as_ref()
                        .and_then(|consult| consult.extension.clone()),
                }
            }
            (TransferKind::Warm, Event::ConsultFailed { verdict, reason }) => {
                TransferSettled::NotCompleted { verdict, reason }
            }
            (TransferKind::Warm, Event::TimerFired { timer }) if Some(timer) == transfer.timer => {
                transfer.timer = None;
                let answered = transfer
                    .consult
                    .as_ref()
                    .is_some_and(|consult| consult.answered);
                if answered {
                    TransferSettled::NotCompleted {
                        verdict: TransferVerdict::Failed,
                        reason: format!(
                            "the destination did not say whether it takes the call within {} s",
                            CONSULT_MS / 1000
                        ),
                    }
                } else {
                    not(
                        TransferVerdict::NoAnswer,
                        "nobody answered at the destination",
                    )
                }
            }
            // An agent answered: the caller is bridged to them and the bot's session ends, as a warm transfer that
            // the destination took.
            // An agent answered: the caller is bridged to them. **Breakout hooks in here.** When the agent is a
            // voice bot the caller is still the bot-that-queued-them's caller, and a breakout key pressed while
            // the agent bot has them must hand them back to *that* bot (the one this transfer came from), never
            // to the agent bot. Breakout from a connected queue is not built yet, so a bot agent completes the
            // transfer as any agent does; the arm below is where it settles `BrokeOut` instead once it is.
            (TransferKind::Queue { .. }, Event::QueueConnected { by }) => {
                self.left_queue(QueueExit::Answered, now);
                TransferSettled::Completed {
                    by: by.extension().cloned(),
                }
            }
            (TransferKind::Queue { .. }, Event::QueueJoinFailed { reason }) => {
                self.left_queue(QueueExit::Ended, now);
                TransferSettled::NotCompleted {
                    verdict: TransferVerdict::Failed,
                    reason,
                }
            }
            (TransferKind::Queue { .. }, Event::QueueFailover { reason }) => {
                self.left_queue(QueueExit::FailedOver, now);
                TransferSettled::FailedOver {
                    reason: reason.to_string(),
                }
            }
            (
                TransferKind::Queue {
                    breakout: Some(wanted),
                },
                Event::Digit { key },
            ) if key == wanted => {
                self.left_queue(QueueExit::BrokeOut, now);
                TransferSettled::BrokeOut { key }
            }
            (TransferKind::Refer, Event::ReferCompleted) => TransferSettled::Completed { by: None },
            (TransferKind::Refer, Event::ReferFailed { verdict, reason }) => {
                TransferSettled::NotCompleted { verdict, reason }
            }
            (TransferKind::Refer, Event::TimerFired { timer }) if Some(timer) == transfer.timer => {
                transfer.timer = None;
                TransferSettled::NotCompleted {
                    verdict: TransferVerdict::Failed,
                    reason: format!(
                        "the caller's side gave no verdict on the transfer within {} s",
                        REFER_VERDICT_MS / 1000
                    ),
                }
            }
            // The bot went away while the destination rings. The transfer is let finish: a phone
            // about to answer is still put through, and only a transfer that then fails has to say
            // that there is no bot to give the caller back to.
            (_, Event::VoiceUnavailable { reason }) => {
                self.record(
                    now,
                    Some(&state.node),
                    Step::Note {
                        text: format!(
                            "the bot went away while the transfer was under way: {reason}"
                        ),
                    },
                );
                transfer.bot_gone = Some(reason);
                state.transfer = Some(transfer);
                self.phase = Phase::Voice(state);
                return;
            }
            // A bot that reports while it waits on its own transfer: the transfer is what decides
            // where the call goes, and the report is noted rather than acted on. Acting on it would
            // move the call while a phone it is being offered to rings on.
            (_, Event::VoiceChose { .. } | Event::VoiceFinished) => {
                self.record(
                    now,
                    Some(&state.node),
                    Step::Note {
                        text: "the bot reported while its transfer was under way; the transfer \
                               decides"
                            .to_owned(),
                    },
                );
                state.transfer = Some(transfer);
                self.phase = Phase::Voice(state);
                return;
            }
            (_, Event::VoiceTransferRequested { to, .. }) => {
                self.record(
                    now,
                    Some(&state.node),
                    Step::Note {
                        text: format!(
                            "the bot asked to transfer to {} while a transfer was already under way",
                            said(&to)
                        ),
                    },
                );
                state.transfer = Some(transfer);
                self.phase = Phase::Voice(state);
                return;
            }
            _ => {
                state.transfer = Some(transfer);
                self.phase = Phase::Voice(state);
                return;
            }
        };
        if let Some(timer) = transfer.timer.take() {
            out.push(Command::CancelTimer { timer });
        }
        let mode = transfer.kind.mode();
        let consult = transfer.consult.as_ref().map(ConsultInFlight::record);
        match settled {
            TransferSettled::Completed { by } => {
                self.transfer_completed(&state, transfer, by, now, out);
            }
            TransferSettled::FailedOver { reason } => {
                self.queue_failed_over(&state, transfer, reason, now, directory, out);
            }
            TransferSettled::BrokeOut { key } => {
                self.queue_broke_out(state, transfer, key, now, directory, out);
            }
            TransferSettled::NotCompleted { verdict, reason } => {
                // A warm transfer that did not go through leaves the caller on hold with the bot away, so
                // all of it is undone before the bot hears the verdict: the consult's leg is hung up, the
                // music stopped, and the caller handed back to the bot on the session it already has. Never
                // a caller left listening to music with nothing driving the call.
                if let Some(warm) = &transfer.consult {
                    out.push(Command::HangUpConsult);
                    if warm.on_hold_music {
                        out.push(Command::StopPlayback);
                    }
                    if transfer.bot_gone.is_none() {
                        out.push(Command::ReattachVoiceBot { resumed: None });
                        self.bot_holds_the_audio = true;
                    }
                } else if matches!(transfer.kind, TransferKind::Queue { .. })
                    && transfer.bot_gone.is_none()
                {
                    // The caller could not be put in the queue, so was never in it: the bot, detached for the
                    // join, gets them back.
                    out.push(Command::ReattachVoiceBot { resumed: None });
                    self.bot_holds_the_audio = true;
                }
                out.push(Command::AnswerTransfer {
                    verdict,
                    reason: Some(reason.clone()),
                });
                self.record(
                    now,
                    Some(&state.node),
                    Step::Transfer {
                        to: transfer.to,
                        mode: mode.to_owned(),
                        verdict,
                        reason: Some(reason),
                        consult,
                    },
                );
                match transfer.bot_gone {
                    // Nothing to give the caller back to: the block's port for a bot it lost.
                    Some(gone) => {
                        out.push(Command::StopVoiceBot);
                        self.exit(&state.node, port::UNAVAILABLE, gone, now, directory, out);
                    }
                    None => {
                        state.timer = Some(self.start_timer(state.timeout_ms, out));
                        self.phase = Phase::Voice(state);
                    }
                }
            }
        }
    }

    /// A transfer took the caller: the destination answered, so the bot's session closes and the call is the
    /// transferred party's, not the flow's.
    fn transfer_completed(
        &mut self,
        state: &VoiceState,
        transfer: TransferInFlight,
        by: Option<ExtensionId>,
        now: Timestamp,
        out: &mut Vec<Command>,
    ) {
        let mode = transfer.kind.mode();
        let consult = transfer.consult.as_ref().map(ConsultInFlight::record);
        out.push(Command::AnswerTransfer {
            verdict: TransferVerdict::Completed,
            reason: None,
        });
        // The session closes: the caller is with the destination, and a late report from the
        // bot must name nothing.
        out.push(Command::StopVoiceBot);
        self.bot_holds_the_audio = false;
        self.record(
            now,
            Some(&state.node),
            Step::Transfer {
                to: transfer.to.clone(),
                mode: mode.to_owned(),
                verdict: TransferVerdict::Completed,
                reason: None,
                consult,
            },
        );
        // Left by `transferred`, which leads nowhere: the call is no longer the flow's. The
        // validator refuses a cable from it, so there is nothing here to follow.
        self.record(
            now,
            Some(&state.node),
            Step::Left {
                port: PortId::from(port::TRANSFERRED),
                reason: format!("transferred to {}", said(&transfer.to)),
            },
        );
        self.report_bot(BotReport::Transferred {
            to: transfer.to.clone(),
            mode: mode.to_owned(),
        });
        let outcome = Outcome::Transferred {
            to: transfer.to,
            mode: mode.to_owned(),
        };
        match transfer.kind {
            // The caller is talking to the destination through this PBX, as a ring that was
            // answered is: the flow parks, and the call's end closes it.
            TransferKind::Ring
            | TransferKind::DialOut
            | TransferKind::Warm
            | TransferKind::Queue { .. } => {
                if let Some(extension) = by {
                    self.record(now, None, Step::Connected { extension });
                }
                self.outcome = Some(outcome);
                self.phase = Phase::Connected;
            }
            // The caller's side placed the call itself, so there is nothing left of it here
            // but a leg to an empty bot: it is ended rather than left for the far side to.
            TransferKind::Refer => {
                out.push(Command::Hangup {
                    cause: HangupCause::Normal,
                });
                self.finish(outcome, now);
            }
        }
    }

    /// A queued transfer's queue sent the caller to its failover (its wait ran out, or nobody staffs it).
    ///
    /// The bot's session ends: it is told the verdict `failover` and told to stop. The call leaves the block by
    /// the port the flow draws for it, or by `unavailable` where it draws none, so an undrawn port is never a
    /// caller with nothing driving the call.
    fn queue_failed_over(
        &mut self,
        state: &VoiceState,
        transfer: TransferInFlight,
        reason: String,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        out.push(Command::AnswerTransfer {
            verdict: TransferVerdict::Failover,
            reason: Some(reason.clone()),
        });
        out.push(Command::StopVoiceBot);
        self.record(
            now,
            Some(&state.node),
            Step::Transfer {
                to: transfer.to,
                mode: transfer.kind.mode().to_owned(),
                verdict: TransferVerdict::Failover,
                reason: Some(reason.clone()),
                consult: None,
            },
        );
        self.report_bot(BotReport::Failed {
            reason: bounded(
                &format!("the queue sent the caller to its failover: {reason}"),
                MAX_REPORTED_REASON,
            ),
        });
        let drawn = self
            .flow
            .next(&state.node, &PortId::from(port::QUEUE_FAILOVER))
            .is_some();
        if drawn {
            self.exit(
                &state.node,
                port::QUEUE_FAILOVER,
                format!("the queue sent the caller to its failover: {reason}"),
                now,
                directory,
                out,
            );
        } else {
            self.exit(
                &state.node,
                port::UNAVAILABLE,
                format!(
                    "the queue sent the caller to its failover ({reason}) and queue_failover is not \
                     connected"
                ),
                now,
                directory,
                out,
            );
        }
    }

    /// A queued transfer's caller pressed the key that leaves the queue.
    ///
    /// With the bot still there they are given back to it on the session it has, and it goes on with the same
    /// caller under a fresh deadline of the block's whole length; with none, there is nobody to give them to and
    /// the block takes its `unavailable` port, as for a warm transfer that fails.
    fn queue_broke_out(
        &mut self,
        mut state: VoiceState,
        transfer: TransferInFlight,
        key: char,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        out.push(Command::LeaveQueue);
        let reason = format!("pressed {key}");
        let mode = transfer.kind.mode().to_owned();
        if let Some(gone) = transfer.bot_gone {
            out.push(Command::AnswerTransfer {
                verdict: TransferVerdict::Failed,
                reason: Some(format!(
                    "the bot went away, so there was nobody to give the caller back to: {gone}"
                )),
            });
            out.push(Command::StopVoiceBot);
            self.record(
                now,
                Some(&state.node),
                Step::Transfer {
                    to: transfer.to,
                    mode,
                    verdict: TransferVerdict::Failed,
                    reason: Some(reason),
                    consult: None,
                },
            );
            self.exit(&state.node, port::UNAVAILABLE, gone, now, directory, out);
            return;
        }
        out.push(Command::ReattachVoiceBot {
            resumed: Some(Resumed::Breakout),
        });
        self.bot_holds_the_audio = true;
        out.push(Command::AnswerTransfer {
            verdict: TransferVerdict::Breakout,
            reason: Some(reason.clone()),
        });
        self.record(
            now,
            Some(&state.node),
            Step::Transfer {
                to: transfer.to,
                mode,
                verdict: TransferVerdict::Breakout,
                reason: Some(reason),
                consult: None,
            },
        );
        state.timer = Some(self.start_timer(state.timeout_ms, out));
        self.phase = Phase::Voice(state);
    }

    /// What the block a bot is serving wants of it, read off the flow as its report arrives rather
    /// than remembered: the same reason the menu block is re-read, and it keeps the option list in one
    /// place — the flow — instead of in a copy the bot could have been told about.
    fn voice_kind(&self, node: &NodeId) -> Option<VoiceKind> {
        // A queue's bot agent holds an open conversation, whatever block it was connected from.
        if self
            .agent_session
            .as_ref()
            .is_some_and(|(held, _)| held == node)
        {
            return Some(VoiceKind::Conversation);
        }
        match self.flow.node(node).map(|node| &node.block) {
            Some(Block::VoiceBot(_)) => Some(VoiceKind::Conversation),
            Some(Block::VoiceMenu(menu)) => Some(VoiceKind::Menu(
                menu.options
                    .iter()
                    .map(|option| option.port.clone())
                    .collect(),
            )),
            _ => None,
        }
    }

    /// What a bot reported, turned into the one port the flow allows for it.
    ///
    /// **This is the whole of what makes a spoken menu a menu.** `option` arrived over the bot's own
    /// connection, so on a spoken menu it is whatever a language model made of what a stranger said
    /// into a telephone. It is compared against the block's declared ports and nothing else: an option
    /// that is not on that list — invented, misheard, or talked out of the model by a caller trying to
    /// get somewhere they were not offered — takes `no_match`. There is no path by which a report can
    /// name a port the flow does not draw, because the only ports considered are the ones it draws.
    ///
    /// The comparison ignores surrounding space and ASCII case, because a model asked for `sales` will
    /// sometimes answer `Sales` or ` sales`, and treating that as a hallucination would make the
    /// feature unusable while protecting nothing. Anything beyond that is a different word.
    fn voice_event(
        &mut self,
        mut state: VoiceState,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        if let Event::VoiceTransferRefused { to, mode, reason } = event {
            self.record(
                now,
                Some(&state.node),
                Step::Transfer {
                    to,
                    mode,
                    verdict: TransferVerdict::Refused,
                    reason: Some(reason),
                    consult: None,
                },
            );
            self.phase = Phase::Voice(state);
            return;
        }
        // A bot a pool chose that never took the call is followed by the next bot of the pool. For a block that
        // named one bot this is what a failure to connect always was: the bot is unavailable.
        let event = match event {
            Event::VoiceBotNotConnected { reason } => match state.pool.take() {
                Some(attempt) => {
                    self.report_bot(BotReport::Failed {
                        reason: bounded(&reason, MAX_REPORTED_REASON),
                    });
                    out.push(Command::StopVoiceBot);
                    if let Some(timer) = state.timer {
                        out.push(Command::CancelTimer { timer });
                    }
                    self.record(
                        now,
                        Some(&state.node),
                        Step::Note {
                            text: format!(
                                "voice bot {} did not take the call: {reason}",
                                attempt
                                    .tried
                                    .last()
                                    .map(VoiceBotId::as_str)
                                    .unwrap_or("the bot")
                            ),
                        },
                    );
                    self.choose_for(state.node, attempt, now, directory, out);
                    return;
                }
                None => Event::VoiceUnavailable { reason },
            },
            event => event,
        };
        if let Some(transfer) = state.transfer.take() {
            self.transfer_event(state, transfer, event, now, directory, out);
            return;
        }
        let event = match event {
            Event::VoiceTransferRequested {
                to,
                leg,
                timeout_ms,
            } => {
                if let TransferLeg::Queue { queue, .. } = &leg {
                    let name = directory.queue(queue).map(|settings| settings.name.clone());
                    self.joined_queue(queue, name, &state.node, now);
                }
                self.start_transfer(state, to, leg, timeout_ms, now, out);
                return;
            }
            event => event,
        };
        let Some(kind) = self.voice_kind(&state.node) else {
            self.fail(
                Some(state.node.clone()),
                "the voice block disappeared".to_owned(),
                now,
                out,
            );
            return;
        };
        let report = match &event {
            Event::VoiceChose { option } => Some(BotReport::Chose {
                option: bounded(option.trim(), MAX_REPORTED_OPTION),
            }),
            Event::VoiceFinished => Some(BotReport::Finished),
            Event::VoiceUnavailable { reason } => Some(BotReport::Failed {
                reason: bounded(reason, MAX_REPORTED_REASON),
            }),
            Event::TimerFired { timer } if Some(*timer) == state.timer => Some(BotReport::Failed {
                reason: conversation_limit_reason(state.timeout_ms),
            }),
            _ => None,
        };
        let (port, reason) = match event {
            Event::VoiceChose { option } => match &kind {
                VoiceKind::Menu(declared) => {
                    let asked = option.trim();
                    match declared
                        .iter()
                        .find(|port| port.as_str().eq_ignore_ascii_case(asked))
                    {
                        Some(port) => (
                            port.as_str().to_owned(),
                            format!("asked for {}", said(asked)),
                        ),
                        None => (
                            port::NO_MATCH.to_owned(),
                            format!(
                                "the bot reported {}, which this menu does not offer",
                                said(asked)
                            ),
                        ),
                    }
                }
                // An open conversation has nothing to choose, so a report that names something is
                // still the conversation ending. Noted rather than ignored: a bot reporting options to
                // a block that declares none is a bot pointed at the wrong block.
                VoiceKind::Conversation => {
                    self.record(
                        now,
                        Some(&state.node),
                        Step::Note {
                            text: format!(
                                "the bot reported {}, and this block declares no options",
                                said(option.trim())
                            ),
                        },
                    );
                    (
                        port::COMPLETED.to_owned(),
                        "the conversation ended".to_owned(),
                    )
                }
            },
            Event::VoiceFinished => match &kind {
                VoiceKind::Conversation => (
                    port::COMPLETED.to_owned(),
                    "the conversation ended".to_owned(),
                ),
                // The bot had its turn and named nothing, so the caller was not understood. The same
                // port an unoffered option takes, for the same reason: this menu has no answer for it.
                VoiceKind::Menu(_) => (
                    port::NO_MATCH.to_owned(),
                    "the bot finished without naming an option".to_owned(),
                ),
            },
            Event::VoiceUnavailable { reason } => (port::UNAVAILABLE.to_owned(), reason),
            Event::TimerFired { timer } if Some(timer) == state.timer => (
                port::UNAVAILABLE.to_owned(),
                conversation_limit_reason(state.timeout_ms),
            ),
            // Keypresses reach the bot rather than the flow on a leg the bot has taken over, and
            // nothing else that happens to the call is this block's business.
            _ => {
                self.phase = Phase::Voice(state);
                return;
            }
        };
        if let Some(report) = report {
            self.report_bot(report);
        }
        // The session closes here and the audio does not come back here: the block the call goes on to
        // asks for it if it needs it, which is what lets a bot hand the caller to another bot without the
        // engine throwing the bridge's wire shape away. See `Command::DetachVoiceBot`.
        out.push(Command::StopVoiceBot);
        if let Some(timer) = state.timer {
            out.push(Command::CancelTimer { timer });
        }
        self.exit(&state.node, &port, reason, now, directory, out);
    }

    // ── queues ──────────────────────────────────────────────────────────────────────────────────

    /// A queue offered the caller to one of its voice bots and the bot took them: start its session, with the
    /// queue in its brief, as a Voice bot block would.
    ///
    /// **The session is the call from here.** What the bot does is what it does from a voice block (it talks,
    /// transfers the caller to a destination or into another queue, or finishes), and it has no ports of its
    /// own on a Queue block, so [`Self::follow`] ends the call, as one the bot answered, wherever the bot
    /// would have left the block. A queue that sends the bot's caller back into itself is refused by the
    /// queue ([`crate::queue::FailoverReason::Looped`]), which is why the caller cannot be passed round.
    fn hand_the_caller_to_the_bot_agent(
        &mut self,
        node: NodeId,
        bot: VoiceBotId,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let queue = match self.flow.node(&node).map(|node| &node.block) {
            Some(Block::Queue(block)) => directory
                .queue(&block.queue)
                .map(|settings| settings.name.clone()),
            _ => None,
        };
        let waited_secs = self
            .queued_since
            .map(|since| now.duration_since(since).as_secs().max(0))
            .unwrap_or(0);
        let instructions = match queue {
            Some(name) => format!(
                "You are answering as an agent of the call queue \"{name}\". The caller has waited {waited_secs} s \
                 in that queue and has just been connected to you. Greet them and help them; end the \
                 conversation when they are done."
            ),
            None => format!(
                "You are answering as an agent of a call queue. The caller has waited {waited_secs} s and has \
                 just been connected to you. Greet them and help them; end the conversation when they are done."
            ),
        };
        self.agent_session = Some((node.clone(), bot.clone()));
        let conversation = Conversation {
            instructions,
            options: Vec::new(),
            destinations: None,
            max_secs: BOT_AGENT_MAX_SECS,
        };
        self.hand_to_bot(node, bot, conversation, None, now, out);
    }

    /// The bot agent's session is over and the call has nowhere further to go: hang up and keep the call as
    /// one the bot answered.
    fn end_the_bot_agents_call(&mut self, now: Timestamp, out: &mut Vec<Command>) {
        let Some((_, bot)) = self.agent_session.clone() else {
            return;
        };
        out.push(Command::Hangup {
            cause: HangupCause::Normal,
        });
        self.finish(Outcome::AnsweredByBot { bot }, now);
    }

    /// Note that the caller joined `queue`, and since when they wait.
    fn joined_queue(
        &mut self,
        queue: &QueueId,
        name: Option<String>,
        node: &NodeId,
        now: Timestamp,
    ) {
        self.queued_since = Some(now);
        self.in_queue = Some((queue.clone(), node.clone()));
        self.record(
            now,
            Some(node),
            Step::JoinedQueue {
                queue: queue.clone(),
                name,
            },
        );
    }

    /// Note how the caller's wait ended, if they were waiting.
    fn left_queue(&mut self, result: QueueExit, now: Timestamp) {
        if let Some((queue, node)) = self.in_queue.take() {
            self.record(now, Some(&node), Step::LeftQueue { queue, result });
        }
    }

    fn queue_event(
        &mut self,
        node: NodeId,
        breakout: Option<char>,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        match event {
            Event::QueueConnected { by } => {
                self.left_queue(QueueExit::Answered, now);
                match by {
                    QueueAgent::Extension(extension) => {
                        self.record(
                            now,
                            Some(&node),
                            Step::Connected {
                                extension: extension.clone(),
                            },
                        );
                        self.outcome = Some(Outcome::Answered { by: extension });
                    }
                    QueueAgent::Bot(bot) => {
                        self.record(now, Some(&node), Step::ConnectedToBot { bot: bot.clone() });
                        self.hand_the_caller_to_the_bot_agent(node, bot, now, directory, out);
                        return;
                    }
                }
                self.phase = Phase::Connected;
            }
            Event::QueueFailover { reason } => {
                self.left_queue(QueueExit::FailedOver, now);
                self.exit(
                    &node,
                    port::FAILOVER,
                    reason.to_string(),
                    now,
                    directory,
                    out,
                );
            }
            Event::Digit { key } if Some(key) == breakout => {
                self.left_queue(QueueExit::BrokeOut, now);
                out.push(Command::LeaveQueue);
                self.exit(
                    &node,
                    port::BREAKOUT,
                    format!("pressed {key}"),
                    now,
                    directory,
                    out,
                );
            }
            _ => self.phase = Phase::Queued { node, breakout },
        }
    }

    // ── voicemail ───────────────────────────────────────────────────────────────────────────────

    fn voicemail_event(
        &mut self,
        mut state: VoicemailState,
        event: Event,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let greeting = matches!(state.stage, VoicemailStage::Greeting);
        let beep = matches!(state.stage, VoicemailStage::Beep);
        let recording = matches!(state.stage, VoicemailStage::Recording { .. });
        let beep_pending = match &state.stage {
            VoicemailStage::BeepPending { timer } => Some(*timer),
            VoicemailStage::Greeting | VoicemailStage::Beep | VoicemailStage::Recording { .. } => {
                None
            }
        };
        match event {
            // The greeting has stopped playing, and the beep waits out a gap rather than landing on
            // its tail. See VOICEMAIL_BEEP_GAP_MS for why the cue needs the room.
            Event::PlaybackFinished if greeting => {
                let timer = self.start_timer(VOICEMAIL_BEEP_GAP_MS, out);
                state.stage = VoicemailStage::BeepPending { timer };
            }
            Event::TimerFired { timer } if beep_pending == Some(timer) => {
                out.push(Command::PlayTone { tone: Tone::Beep });
                state.stage = VoicemailStage::Beep;
            }
            // Recording starts when the beep has finished playing, never before it: started any
            // earlier and the beep itself is the first thing in the caller's message. This is also
            // where the mailbox's length limit begins, so neither pause takes time off the message.
            Event::PlaybackFinished if beep => {
                out.push(Command::Record {
                    mailbox: state.mailbox.clone(),
                    max_secs: directory.mailbox_max_secs(&state.mailbox),
                });
                state.stage = VoicemailStage::Recording { started: now };
            }
            Event::Digit { key: '#' } if recording => out.push(Command::StopRecording),
            Event::RecordingEmpty { open_ms } if recording => {
                out.push(Command::Hangup {
                    cause: HangupCause::Normal,
                });
                if open_ms >= EMPTY_RECORDING_GRACE_MS {
                    // The recording was open long enough to hold a message and holds none. Whatever
                    // the cause, a message the caller believes they left is gone, so this stays an
                    // error and says what the symptom actually was — not "the message could not be
                    // saved", which sends the reader to the database and the disk, where nothing is
                    // wrong.
                    self.record(
                        now,
                        Some(&state.node),
                        Step::Note {
                            text: format!(
                                "the recording was open {open_ms} ms and the media engine wrote no \
                                 audio to it"
                            ),
                        },
                    );
                    self.finish(
                        Outcome::FlowError {
                            node: Some(state.node),
                            message: format!(
                                "the media engine recorded no audio in {open_ms} ms, so the \
                                 caller's message is lost"
                            ),
                        },
                        now,
                    );
                } else {
                    self.record(
                        now,
                        Some(&state.node),
                        Step::Note {
                            text: format!("no message left; the recording was open {open_ms} ms"),
                        },
                    );
                    self.finish(
                        Outcome::NoMessageLeft {
                            mailbox: state.mailbox,
                        },
                        now,
                    );
                }
                return;
            }
            Event::RecordingFinished { duration_ms } if recording => {
                out.push(Command::Hangup {
                    cause: HangupCause::Normal,
                });
                self.record(
                    now,
                    Some(&state.node),
                    Step::Note {
                        text: format!("message recorded, {duration_ms} ms"),
                    },
                );
                self.finish(
                    Outcome::VoicemailLeft {
                        mailbox: state.mailbox,
                        duration_ms,
                    },
                    now,
                );
                return;
            }
            _ => {}
        }
        self.phase = Phase::Voicemail(state);
    }

    // ── endings ─────────────────────────────────────────────────────────────────────────────────

    fn caller_hung_up(&mut self, now: Timestamp, out: &mut Vec<Command>) {
        let phase = std::mem::replace(&mut self.phase, Phase::Finished);
        if let Some(timer) = Self::pending_timer(&phase) {
            out.push(Command::CancelTimer { timer });
        }
        // A bot that was got ready and never taken: it is told now, not left to find out from a call
        // that went quiet.
        if self.prepared_bot.take().is_some() {
            out.push(Command::ReleasePreparedVoiceBot);
        }
        let outcome = match phase {
            Phase::Connected => {
                self.close(now);
                return;
            }
            // The bot has been told about a call that is now not coming, so it is told that too.
            Phase::PreparingABot { node, .. } => {
                out.push(Command::ReleasePreparedVoiceBot);
                Outcome::CallerHungUp { node: Some(node) }
            }
            // The backend may have picked a bot and be holding a place on it, so it is told the call is
            // not coming, the same command that lets go of a prepared bot.
            Phase::ChoosingABot { node, .. } => {
                out.push(Command::ReleasePreparedVoiceBot);
                Outcome::CallerHungUp { node: Some(node) }
            }
            Phase::Voicemail(VoicemailState {
                node,
                mailbox,
                stage: VoicemailStage::Recording { started },
            }) => {
                let duration_ms = now
                    .duration_since(started)
                    .as_millis()
                    .try_into()
                    .unwrap_or(0);
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("caller hung up after a {duration_ms} ms message"),
                    },
                );
                Outcome::VoicemailLeft {
                    mailbox,
                    duration_ms,
                }
            }
            // Nothing to undo: the media engine ends the copy when the call ends, and the adapter
            // stops it as part of its own teardown, so there is no verb for the flow to issue here.
            Phase::Settling(SettlingState { node, .. })
            | Phase::Voicemail(VoicemailState { node, .. })
            | Phase::Transcribing { node, .. }
            | Phase::Listening { node, .. }
            | Phase::Translating { node, .. }
            // Nothing to undo here either, and deliberately nothing to cancel: the write is already
            // with the adapter, and whoever dialled the code meant it. Hanging up before the
            // confirmation arrives does not withdraw the intent, so the switch still moves.
            | Phase::SettingAnOverride { node, .. }
            // The same for a change to the extension's call handling: dialling it and hanging up does not
            // withdraw it.
            | Phase::ChangingCallHandling { node, .. }
            // Nothing to undo and nothing to cancel either: the pickup is already with the adapter, and
            // a phone that hung up the instant after pressing the code has not withdrawn it. If the
            // pickup lands, the ringing call finds itself joined to a party that has gone — which the
            // bridge's own peer-hangup policy ends, the same way it ends any call whose far side leaves.
            | Phase::PickingUpACall { node, .. }
            | Phase::AnnouncingTheRecording { node }
            | Phase::StartingTheRecording { node, .. }
            | Phase::Announcement { node }
            // The adapter's fetch or playback is already under way and ends with the call: a reply that
            // arrives for a call that has gone is dropped by the actor, and the play is stopped by the
            // call's teardown, exactly as an announcement's is.
            | Phase::RemoteAnnouncement { node }
            // The load is with the adapter and ends with the call: a flow that arrives for a call that has
            // gone is dropped by the actor, as a remote announcement's audio is.
            | Phase::HandingOver { node }
            | Phase::DiallingOut { node, .. }
            | Phase::Diverting { node, .. } => Outcome::CallerHungUp { node: Some(node) },
            Phase::Menu(state) => Outcome::CallerHungUp {
                node: Some(state.node),
            },
            Phase::Ringing(state) => {
                out.push(Command::CancelRing);
                Outcome::CallerHungUp {
                    node: Some(state.node),
                }
            }
            Phase::Queued { node, .. } => {
                out.push(Command::LeaveQueue);
                Outcome::CallerHungUp { node: Some(node) }
            }
            // The bot's socket closes on its own when the call ends, but say so anyway: the bot is a
            // separate process and a caller who hung up mid-sentence is worth its knowing at once
            // rather than on a read that fails.
            Phase::Voice(state) => {
                if let Some(transfer) = &state.transfer {
                    Self::abandon_transfer(transfer, "the caller hung up", out);
                }
                out.push(Command::StopVoiceBot);
                Outcome::CallerHungUp {
                    node: Some(state.node),
                }
            }
            Phase::Finished => return,
        };
        self.finish(outcome, now);
    }

    /// The backend could not carry out a command. Undo what the waiting block had started, then end
    /// the call as a flow error at that block. A connected call is past the flow: it is hung up and
    /// keeps its answered outcome, with the failure noted in the trace.
    fn command_failed(
        &mut self,
        reason: String,
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        let message = format!("this step could not be carried out: {reason}");
        let phase = std::mem::replace(&mut self.phase, Phase::Finished);
        if let Some(timer) = Self::pending_timer(&phase) {
            out.push(Command::CancelTimer { timer });
        }
        let node = match phase {
            // The one command whose failure is not the call's problem. Everything else the flow asks
            // for is something the caller is waiting on; a copy of the audio for a transcript is not,
            // so a backend that cannot start one sends the call out of the block's `failed` port with
            // the reason, exactly as a refusal from the media engine does. Treating it like any other
            // failed verb would end a working call over a record of it.
            Phase::Transcribing { node, .. } => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call is not being transcribed: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
                return;
            }
            // The same as a transcript: a listener's copy is a copy of the call and not a part of it, so a
            // backend that cannot start one sends the call out of `failed` and does not end it.
            Phase::Listening { node, .. } => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call is not being listened to: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
                return;
            }
            // The same as a transcript: a translator that cannot be had is the step's `failed` port,
            // not a reason to end the call.
            Phase::Translating { node, .. } => {
                self.translation_not_available(&node, reason, now, directory, out);
                return;
            }
            // The other command with a port for its own failure, for the opposite reason to the
            // transcript's: a caller who dialled a code to flip a switch is waiting on exactly this, so
            // the one thing that must not happen is the call carrying on as though it had worked. It
            // takes the block's `failed` port, where the flow says what the caller hears.
            Phase::SettingAnOverride { node, .. } => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the override was not set: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
                return;
            }
            // The same as the override's: whoever dialled is waiting on exactly this, so a change that did
            // not happen takes `failed` and never carries on as though it had.
            Phase::ChangingCallHandling { node, .. } => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("call handling was not changed: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
                return;
            }
            // A call was there to take and it was not taken: the phones could not be stopped, the party
            // went away while the pickup was under way, or this caller may not pick that call up. The
            // block's `failed` port, never `nothing_ringing` — telling a caller "nothing is ringing"
            // when something was and the system fumbled it is the one answer here that is a lie.
            Phase::PickingUpACall { node, .. } => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call could not be picked up: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
                return;
            }
            // A recording is the same category and takes the same exit: a call the two parties are
            // having is not worth ending over a record of it. `AnnouncingTheRecording` is here too,
            // which is the safe direction — a notice that could not be played means the step leaves
            // through `failed` and the call is NOT recorded, rather than recorded unannounced.
            Phase::AnnouncingTheRecording { node } | Phase::StartingTheRecording { node, .. } => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the call is not being recorded: {reason}"),
                    },
                );
                self.exit(&node, port::FAILED, reason, now, directory, out);
                return;
            }
            // The backend could not tell the bot, so there is none to wait for. Not the call's
            // problem: it takes the block's `unavailable` port with the reason, as a refusal does.
            Phase::ChoosingABot { node, .. } => {
                out.push(Command::ReleasePreparedVoiceBot);
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("no voice bot could be chosen: {reason}"),
                    },
                );
                self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
                return;
            }
            Phase::PreparingABot { node, bot, .. } => {
                out.push(Command::ReleasePreparedVoiceBot);
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("voice bot {bot} could not be prepared: {reason}"),
                    },
                );
                self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
                return;
            }
            Phase::Connected => {
                self.record(now, None, Step::Note { text: message });
                out.push(Command::Hangup {
                    cause: HangupCause::FlowError,
                });
                self.close(now);
                return;
            }
            // Audio that could not be played is the same category as audio that could not be had: the block's
            // own `unavailable` port, so a flow that wires it says what the caller hears instead.
            Phase::RemoteAnnouncement { node } => {
                self.record(
                    now,
                    Some(&node),
                    Step::Note {
                        text: format!("the announcement could not be had: {reason}"),
                    },
                );
                self.exit(&node, port::UNAVAILABLE, reason, now, directory, out);
                return;
            }
            // A flow that could not be loaded is the same category as audio that could not be had: the block's
            // own `unavailable` port, so the flow says what the caller hears instead.
            Phase::HandingOver { node } => {
                self.hand_over_failed(node, reason, now, directory, out);
                return;
            }
            Phase::Settling(SettlingState { node, .. })
            | Phase::Announcement { node }
            | Phase::Voicemail(VoicemailState { node, .. })
            | Phase::DiallingOut { node, .. }
            | Phase::Diverting { node, .. } => node,
            Phase::Menu(state) => state.node,
            Phase::Ringing(state) => {
                out.push(Command::CancelRing);
                state.node
            }
            Phase::Queued { node, .. } => {
                out.push(Command::LeaveQueue);
                node
            }
            // The call is about to end as a flow error, so the leg is not wanted back: the hang-up that
            // follows is a BYE, which is legal whatever holds the media.
            Phase::Voice(state) => {
                if let Some(transfer) = &state.transfer {
                    Self::abandon_transfer(transfer, &reason, out);
                }
                out.push(Command::StopVoiceBot);
                state.node
            }
            Phase::Finished => return,
        };
        self.fail(Some(node), message, now, out);
    }

    /// A connected call ended; the outcome (answered) stays as it is.
    fn close(&mut self, now: Timestamp) {
        if let Some(outcome) = self.outcome.clone() {
            self.record(now, None, Step::Finished { outcome });
        }
        self.phase = Phase::Finished;
    }

    fn finish(&mut self, outcome: Outcome, now: Timestamp) {
        // A caller still in line when the call ends: whatever ended it, the wait ends with it.
        self.left_queue(
            if matches!(outcome, Outcome::CallerHungUp { .. }) {
                QueueExit::Abandoned
            } else {
                QueueExit::Ended
            },
            now,
        );
        let node = match &outcome {
            Outcome::HungUp { node }
            | Outcome::Rejected { node, .. }
            | Outcome::AnonymousRejected { node, .. } => Some(node.clone()),
            Outcome::CallerHungUp { node } | Outcome::FlowError { node, .. } => node.clone(),
            Outcome::Answered { .. }
            | Outcome::AnsweredByBot { .. }
            | Outcome::VoicemailLeft { .. }
            | Outcome::NoMessageLeft { .. }
            | Outcome::DialledOut { .. }
            | Outcome::Relayed { .. }
            | Outcome::Transferred { .. } => None,
        };
        self.record(
            now,
            node.as_ref(),
            Step::Finished {
                outcome: outcome.clone(),
            },
        );
        self.outcome = Some(outcome);
        self.phase = Phase::Finished;
    }

    fn fail(
        &mut self,
        node: Option<NodeId>,
        message: String,
        now: Timestamp,
        out: &mut Vec<Command>,
    ) {
        out.push(Command::Hangup {
            cause: HangupCause::FlowError,
        });
        self.finish(Outcome::FlowError { node, message }, now);
    }

    // ── small helpers ───────────────────────────────────────────────────────────────────────────

    fn ensure_answered(&mut self, out: &mut Vec<Command>) {
        if !self.answered {
            out.push(Command::Answer);
            self.answered = true;
        }
    }

    /// Take the caller back from a voice bot if `kind` needs the media engine to be holding the audio,
    /// and nothing if it does not.
    ///
    /// Shaped like [`Self::ensure_answered`] and for the same reason: the flow says what it needs and this
    /// works out whether anything has to happen, so no block carries a copy of the decision. Which kinds
    /// need it is [`BlockKind::needs_the_engines_audio`], one match over the model.
    fn ensure_the_engine_has_the_audio(&mut self, kind: BlockKind, out: &mut Vec<Command>) {
        if self.bot_holds_the_audio && kind.needs_the_engines_audio() {
            out.push(Command::DetachVoiceBot);
            self.bot_holds_the_audio = false;
        }
    }

    /// What an ending does to a transfer still under way: the ring it placed is called off, and the bot
    /// is answered rather than left holding its request until it times out.
    fn abandon_transfer(transfer: &TransferInFlight, reason: &str, out: &mut Vec<Command>) {
        if matches!(transfer.kind, TransferKind::Ring | TransferKind::DialOut) {
            out.push(Command::CancelRing);
        }
        // The consult's own leg, whichever state it is in: a destination left ringing, or talking to the bot
        // about a caller who is gone, would be a call nobody drives.
        if transfer.kind == TransferKind::Warm {
            out.push(Command::HangUpConsult);
        }
        // A caller waiting in a queue is taken out of it, or the queue would go on offering a call that is over.
        if matches!(transfer.kind, TransferKind::Queue { .. }) {
            out.push(Command::LeaveQueue);
        }
        out.push(Command::AnswerTransfer {
            verdict: TransferVerdict::Failed,
            reason: Some(reason.to_owned()),
        });
    }

    /// The timer a waiting block has running, which an ending has to call off. One definition, so a
    /// new kind of wait cannot end a call leaving its timer armed.
    fn pending_timer(phase: &Phase) -> Option<TimerId> {
        match phase {
            Phase::Settling(state) => Some(state.timer),
            Phase::Menu(state) => state.timer,
            Phase::Voicemail(VoicemailState {
                stage: VoicemailStage::BeepPending { timer },
                ..
            }) => Some(*timer),
            Phase::Transcribing { timer, .. }
            | Phase::Listening { timer, .. }
            | Phase::Translating { timer, .. }
            | Phase::PickingUpACall { timer, .. }
            | Phase::PreparingABot { timer, .. }
            | Phase::ChoosingABot { timer, .. }
            | Phase::SettingAnOverride { timer, .. }
            | Phase::ChangingCallHandling { timer, .. }
            | Phase::StartingTheRecording { timer, .. } => Some(*timer),
            Phase::Voice(state) => state
                .timer
                .or_else(|| state.transfer.as_ref().and_then(|transfer| transfer.timer)),
            Phase::Announcement { .. }
            | Phase::RemoteAnnouncement { .. }
            | Phase::HandingOver { .. }
            // The notice is a playback and is ended by its own PlaybackFinished, not by a timer.
            | Phase::AnnouncingTheRecording { .. }
            | Phase::Ringing(_)
            | Phase::Queued { .. }
            | Phase::Connected
            | Phase::DiallingOut { .. }
            | Phase::Diverting { .. }
            | Phase::Voicemail(_)
            | Phase::Finished => None,
        }
    }

    fn start_timer(&mut self, after_ms: u64, out: &mut Vec<Command>) -> TimerId {
        self.next_timer += 1;
        let timer = TimerId(self.next_timer);
        out.push(Command::StartTimer { timer, after_ms });
        timer
    }

    fn variable(&self, name: &str) -> &str {
        self.variables.get(name).map(String::as_str).unwrap_or("")
    }

    fn record(&mut self, at: Timestamp, node: Option<&NodeId>, step: Step) {
        self.trace.push(TraceEntry {
            at,
            node: node.cloned(),
            step,
        });
    }
}
