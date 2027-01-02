//! The live voice-bot sessions: one per call a voice block is serving, and the way a bot's report
//! reaches that call.
//!
//! A voice block hands the caller's audio to a bot the media engine dials. The bot then has to say what
//! it made of the conversation, and it says it to **siphon-pbx** — not to siphon-sip. That is deliberate
//! and not a detail: control-plane calls are owned per application, one application cannot touch
//! another's call, and a bot that could would be a media peer holding the authority to hang up or
//! divert anything on the node. So the bot is a media peer and nothing else, and its report is a fact
//! for the flow to act on rather than an instruction it carries out.
//!
//! **What names the call.** The engine dials the bot at an address carrying two things: the SIP Call-ID,
//! which siphon-sip expands into it, and a [`SessionToken`] this registry minted. The token is what the
//! bot presents when it reads the call's brief and when it reports, and it is:
//!
//!   * **not a credential.** It names one live call and grants nothing beyond it — read this call's
//!     brief, report this call's outcome — which is why it may travel in a URL at all while a bot's secret
//!     may not. The secret goes in an `Authorization` header over HTTPS, and is what tells the bot this
//!     session was minted for from anyone else who has seen a token;
//!   * **as long as the call, and no longer.** It is registered when the block hands the audio over and
//!     removed when the call leaves the block, so a token from a finished call names nothing. That is
//!     also the leak test: a store that does not drain to its baseline after a run is a bug.
//!
//! **A session belongs to one bot, not to an organisation.** An organisation may have several, and the
//! bot a session was minted for is recorded with it: [`VoiceSessions::owner`] answers which, so the route a
//! report arrives on opens *that* bot's secret and compares against that. A bot holding its own secret
//! therefore cannot read or report on a session minted for another bot, whether that bot belongs to the same
//! organisation or to a different one — and the refusal is worded identically to an unknown token either
//! way, so nothing can be learnt by guessing.
//!
//! The registry is shared between the HTTP API, where a bot's report arrives, and each call's actor,
//! which is waiting for it — the same shape [`crate::live_calls`] has, and the reason both live in this
//! crate rather than in either of the two that use them.
//!
//! **Which node holds a session.** The registry is in process, so a session lives on the node whose call
//! it serves. Where several nodes share one database behind one name, a bot's request may reach another
//! node, so a node that others can reach (one with a cluster address) mints its tokens as
//! `<hex>.<node id>`: the suffix says where the session is, and [`crate::session_forwarding`] uses it to
//! hand the request on. A token without a suffix (every token a single node mints, and every token minted
//! before the suffix existed) names a session on whichever node it reaches, as it always did.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use siphon_pbx_flow::executor::{DialPorts, TransferVerdict};
use siphon_pbx_flow::ids::TransferDestinationName;

use crate::call_context::CallContext;
use crate::error::Result as CoreResult;
use crate::instances::NodeId;
use crate::transfer_destinations::TransferMode;
use crate::voice_bot_audio::EffectiveAudio;
use crate::voice_bot_media::BotMedia;
use crate::{TenantId, VoiceBotId};

/// Random bytes in a session token, before any node suffix.
///
/// Sixteen, so the name is 128 bits and 32 hex characters. It is not a credential — it names one live
/// call and grants nothing else, and the bot's own secret is what authorises a report about it — but it is
/// guessable in principle, and a guess that landed would let a stranger answer for a call in progress. At
/// this width a sweep is not a thing that happens. The node suffix adds nothing to that: it is public.
pub const SESSION_TOKEN_BYTES: usize = 16;

/// What separates a token's random part from the node that minted it. Never in hex, so the first one
/// found is the separator whatever the node id holds (a node id may itself contain `.`).
const NODE_SEPARATOR: char = '.';

/// How many reports may wait for one call's actor. One is the honest number — a block waits for one
/// report and then leaves — but a bot that says something twice must not block on the second, so the
/// channel takes a couple and drops the rest.
const REPORTS: usize = 4;

/// The opaque name of one live voice session, minted per call.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SessionToken(String);

impl SessionToken {
    /// Wrap a minted token. Callers use [`crate::password::random_hex`] to make one; this takes it so a
    /// test can name a session outright.
    pub fn new(token: impl Into<String>) -> Self {
        Self(token.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The node this token says holds its session, when it says one.
    ///
    /// `None` for a token with no suffix, and for one whose suffix is not a usable node id or whose random
    /// part is empty: such a token names no other node, so it is looked up here and nowhere else, which is
    /// what every token did before the suffix existed.
    pub fn node(&self) -> Option<NodeId> {
        let (random, node) = self.0.split_once(NODE_SEPARATOR)?;
        if random.is_empty() || !random.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        NodeId::parse(node)
            .ok()
            .filter(|parsed| parsed.as_str() == node)
    }
}

impl std::fmt::Display for SessionToken {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// One option a bot may report, as the brief states it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BriefOption {
    /// The word to report to choose this option. Exactly what the executor matches against.
    pub option: String,
    /// What the option covers, for telling the options apart. Empty where the name says it.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub means: String,
}

/// What a bot is told about the call it has been handed.
///
/// This is the whole of what leaves the machine about a call besides the caller's audio: the block's
/// instructions, the options it declares, and the call's own identifiers. No caller number, no name, no
/// organisation detail — a bot that needs none of it is not given it — **unless the bot's own `context`
/// setting asks for them**, and then they are in [`Self::context`], in the versioned shape
/// [`crate::call_context`] defines.
///
/// Two fields are sent to every bot whatever its `context`: [`Self::media`] and [`Self::audio`], how the
/// engine is treating its audio. It says nothing about the caller, and a bot needs it to know whether the speech events and the
/// barge-in it may be waiting for will come. It sits beside `context` rather than in it because `context` is
/// left out for a bot set to `none`, and because it is about the bot's leg, not about whose call it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionBrief {
    /// The SIP Call-ID, so a bot's own logs can be lined up with the PBX's.
    pub call_id: String,
    /// What the bot is for, in words: the block's instructions.
    pub instructions: String,
    /// What the bot may report. Empty for an open conversation, where there is nothing to choose.
    ///
    /// **Advisory, not authoritative.** The PBX checks a report against the block's own list before it
    /// routes anything, so this is here to help the bot answer well rather than to decide where the
    /// call goes. A bot that reports something not on it takes the block's `no_match` port.
    pub options: Vec<BriefOption>,
    /// How long the flow will wait for a report before giving up on the bot.
    pub deadline_secs: u16,
    /// How the media engine treats the bot's audio on this call: the bot's own setting, which chose the
    /// media profile the leg was answered with. Always sent.
    pub media: BotMedia,
    /// Every audio setting as the engine runs it on this call: the engine's defaults, under the `media`
    /// preset, under the bot's own settings ([`crate::voice_bot_audio::effective`]). Always sent, all twelve,
    /// so a bot can log what it was given rather than work it out.
    pub audio: EffectiveAudio,
    /// Whose call it is, for a bot whose setting asks for it. Left out entirely, never sent as `null`, for a
    /// bot set to `none`: a bot written before this existed must not find a field it was never told about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<CallContext>,
    /// What the bot is on this session for: serving a caller, or consulting a destination on a caller's
    /// behalf. Always sent, because the two are answered with different reports.
    pub kind: SessionKind,
    /// The web-call token the call came in on, with the backend's own marker: how a bot behind a button on
    /// the organisation's site knows which order or ticket the visitor is calling about. Left out, never
    /// sent as `null`, of every other call, and at the top level rather than in `context`, which is left out
    /// for a bot set to `none`: it says nothing of whose call it is, only which one. Added within
    /// `CONTEXT_VERSION` 1 as an optional field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_call: Option<crate::calls::WebCallRef>,
    /// The caller's own label for a call it placed through the API (`destination.external_ref`), so the bot
    /// that is dialled can find what was set up for the call before it was placed. Left out, never sent as
    /// `null`, of every other call, and at the top level rather than in `context` for the reason `web_call`
    /// is. Added within `CONTEXT_VERSION` 1 as an optional field.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
    /// On a consult, what the bot that asked for the transfer said the call is about, for this bot to tell
    /// the destination. Left out of every other brief.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// On a session a listener's join opened, how the bot comes into the call and why, so it can open with
    /// the right sentence. Left out of every other brief.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub join: Option<crate::call_join::JoinBrief>,
}

/// What a voice session is for.
///
/// **A consult is the bot calling a destination on a caller's behalf** — the first half of a warm transfer,
/// while the caller hears hold music on the call it came in on. Its bot has one thing to find out, whether
/// the destination takes the call, and reports [`VoiceReport::Accept`] or [`VoiceReport::Decline`]; a
/// session serving a caller reports what the caller wanted instead. Neither may report the other's, which
/// [`VoiceSessions::report`] enforces: a caller's bot that could say "accept" would be connecting the caller
/// to whoever it liked, and a consult's bot that could transfer would be placing calls from a call that is
/// itself only a question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionKind {
    /// Serving the caller of a call: a flow's voice block, or a call placed through the API.
    Call,
    /// Asking a destination whether it takes a caller, before the caller is connected.
    Consult,
    /// Listening to a call through a flow's Listen step: a send-only copy of the call's audio, and nothing
    /// to report. The brief says what call it is and who is on it; the listener is not a party to the call
    /// and takes no part in it, so it may report nothing at all (see [`VoiceReport::is_for`]).
    Listen,
    /// A bot a listener brought into a running call (`POST /voice/sessions/{token}/join`): it takes over a
    /// party, joins as a third voice or whispers to one. It may say it is done or cannot serve
    /// ([`VoiceReport::Finished`], [`VoiceReport::Failed`]), which ends its turn and gives the call back to
    /// its two parties; it may not steer the call (no choice, transfer or call back), because the flow it
    /// came in on is long past and a bot it was not given has no business moving it.
    Join,
}

/// What a consult's bot is told to do, in words, for a destination called `to` (a destination's name or a
/// number).
pub fn consult_instructions(to: &str) -> String {
    format!(
        "You are calling {to} on behalf of a caller who is waiting on hold. Say who is calling and why, \
         using the summary, and ask whether they will take the call now. Report accept if they will and \
         decline if they will not; say nothing to them about anything else."
    )
}

/// What a bot reported for one call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VoiceReport {
    /// The bot says the caller asked for this. Untrusted: the executor checks it against the block's
    /// declared options and routes anything else out of `no_match`.
    Chose { option: String },
    /// The conversation is over and there is nothing to choose.
    Finished,
    /// The bot cannot serve the call.
    Failed { reason: String },
    /// On a consult: the destination takes the call, so the caller is to be connected to it.
    Accept,
    /// On a consult: the destination will not take the call, and this is what the caller's bot is told.
    Decline { reason: String },
    /// The bot asks for the caller to be transferred, and is waiting on the answer. Untrusted like every
    /// report: the call's actor checks it against the organisation's own destinations before anything
    /// rings.
    Transfer(TransferRequest),
    /// The bot asks for a new call to be placed, and is waiting on the answer. Untrusted like every report:
    /// the call's actor checks it against the organisation's own destinations, exactly as a transfer is,
    /// before anything is placed.
    Originate(OriginateRequest),
    /// The bot asks for the recording of its call to be stopped, and is waiting on the answer. Acts on the
    /// call's own recording (a Record step's, or the organisation's default recording), which is not the
    /// voicemail a flow may be taking.
    StopRecording(StopRecordingRequest),
    /// The bot reads the state of its latest transfer. Answered at once from the call's own state, never given to
    /// the flow, and taken by a session narrowed to stopping the recording as well as by a live one.
    ReadTransfer(TransferStateRequest),
    /// The bot says it is ready for a call it was told about before the call was answered, naming the
    /// instance that is to take the media connection when it has one. Only ever made by
    /// [`VoiceSessions::ready`], which has checked the session is one being prepared and the address is
    /// one the bot may name; never one a bot can send as a report. `record` is the bot asking for the call
    /// to be recorded, which the Prepare bot block turns into its `ready_record` exit. `dial` is a number the
    /// bot wants the flow to dial instead of taking the call, already checked by the route.
    Ready {
        connect: Option<String>,
        record: bool,
        dial: Option<DialAsked>,
    },
    /// A listener asks for a bot to be brought into the call, and is waiting on the answer. Only a listener's
    /// session takes it, and a listener's session takes nothing else: the one thing a bystander may ask.
    Join(crate::call_join::JoinRequest),
}

/// Where a bot asks for the caller to go: one of the organisation's destinations by name, or a number.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferAsked {
    Destination(TransferDestinationName),
    Number(String),
}

impl TransferAsked {
    /// The destination's name or the number, as the call's record names it.
    pub fn as_str(&self) -> &str {
        match self {
            Self::Destination(name) => name.as_str(),
            Self::Number(number) => number,
        }
    }
}

/// A bot's request to transfer the caller, and the way its answer gets back to the request that is
/// waiting for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferRequest {
    pub to: TransferAsked,
    pub mode: TransferMode,
    /// What the bot says the call is about. Kept for the record of the transfer; a cold transfer and a
    /// REFER tell the destination nothing, so nothing else reads it yet.
    pub summary: String,
    /// A warm transfer's `connect`: the instance of the bot that holds the caller, already checked against the
    /// bot's instance domain. The consult is placed on it and it becomes the caller session's address. Only a
    /// warm transfer carries one.
    pub connect: Option<String>,
    pub reply: TransferReply,
}

/// What a bot's transfer request is answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferAnswer {
    /// The transfer was not allowed, so nothing was placed and the caller is still with the bot. `code` is
    /// the machine-readable reason, `message` the words.
    Refused { code: &'static str, message: String },
    /// It was placed, and this is what came of it.
    Settled {
        verdict: TransferVerdict,
        reason: Option<String>,
    },
}

/// Where a bot's latest transfer stands. Only the words a bot can be told: the engine's own verdicts are
/// mapped onto these by the call's actor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TransferState {
    /// A warm consult is still running, or a queue join has not been answered yet.
    Pending,
    /// The caller waits in a queue.
    Queued,
    /// The caller is with the destination.
    Completed,
    /// The caller pressed the destination's breakout key, left the queue and is back with the bot.
    Breakout,
    /// A queue's wait ran out or its failover fired, and the call left the bot's block.
    Failover,
    Declined,
    NoAnswer,
    Busy,
    /// Not allowed, or the caller's side would not carry out a REFER.
    Refused,
    Failed,
}

impl TransferState {
    /// The word on the wire.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Queued => "queued",
            Self::Completed => "completed",
            Self::Breakout => "breakout",
            Self::Failover => "failover",
            Self::Declined => "declined",
            Self::NoAnswer => "no_answer",
            Self::Busy => "busy",
            Self::Refused => "refused",
            Self::Failed => "failed",
        }
    }
}

/// The latest transfer a bot asked for on its call, as the call's actor holds it and a bot reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferStatus {
    pub state: TransferState,
    /// What the verdict said, when it said anything: a refusal's words, a failure's cause.
    pub reason: Option<String>,
    /// `cold`, `warm` or `refer`, as the bot asked for it.
    pub mode: &'static str,
    /// Where the bot asked for the caller to go.
    pub to: TransferAsked,
}

/// A bot's read of its latest transfer: a cheap look at what the call's actor holds, answered at once from its
/// mailbox. `None` is a session that has asked for no transfer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferStateRequest {
    pub reply: TransferStateReply,
}

/// Where a bot's request is answered: held open until its answer is known.
///
/// One answer and no more: the first [`Self::answer`] takes the channel, so a second is dropped rather
/// than reaching a request that has already been answered. Dropped unanswered — the call ended, the block
/// it was asked from was left — the waiting request learns that from the channel closing, and is never
/// left to time out on its own.
pub struct Reply<Answer>(Arc<Mutex<Option<tokio::sync::oneshot::Sender<Answer>>>>);

/// Where a transfer's answer goes.
pub type TransferReply = Reply<TransferAnswer>;

/// Where the answer to a read of the latest transfer's state goes.
pub type TransferStateReply = Reply<Option<TransferStatus>>;

/// Where a bot's request for a new call is answered.
pub type OriginateReply = Reply<OriginateAnswer>;

/// Where the call's actor answers a number a bot gave a Prepare bot block to dial.
pub type DialReply = Reply<DialAnswer>;

/// A number a bot gave a Prepare bot block to dial instead of taking the call, and where the call's actor
/// says whether it may be. Already checked by the route against the organisation's settings; the actor puts
/// it to the organisation's outbound flow, as a bot's transfer to a number is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DialAsked {
    pub number: String,
    pub reply: DialReply,
}

/// What the call's actor says about a number a bot gave to dial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DialAnswer {
    /// The flow dials it.
    Accepted,
    /// Not dialled, and the block still waits, so the bot may post again. `code` is the machine-readable
    /// reason, `message` the words, this side's own and never the bot's.
    Refused { code: &'static str, message: String },
}

impl<Answer> Reply<Answer> {
    /// A reply, and the receiver the waiting request reads its answer from.
    pub fn new() -> (Self, tokio::sync::oneshot::Receiver<Answer>) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        (Self(Arc::new(Mutex::new(Some(sender)))), receiver)
    }

    /// Answer the request, once. Whether this was the answer that reached it: `false` when it had already
    /// been answered or nobody is waiting any more.
    pub fn answer(&self, answer: Answer) -> bool {
        let sender = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        sender.is_some_and(|sender| sender.send(answer).is_ok())
    }
}

impl<Answer> Clone for Reply<Answer> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<Answer> Default for Reply<Answer> {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }
}

impl<Answer> std::fmt::Debug for Reply<Answer> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Reply")
    }
}

/// Two replies are the same reply when they reach the same request.
impl<Answer> PartialEq for Reply<Answer> {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<Answer> Eq for Reply<Answer> {}

/// A bot's request for a new call: a callback, "I will call them for you". Where it goes is named exactly as
/// a transfer's is, one of the organisation's destinations or a number; what the new call's bot is for is the
/// bot's own words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OriginateRequest {
    pub to: TransferAsked,
    /// What the bot on the new call is for, as the brief of a call placed through the API says it.
    pub instructions: String,
    pub reply: OriginateReply,
}

/// What a bot's request for a new call is answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OriginateAnswer {
    /// The call was accepted and is being placed under this id, which is the id its record is written under.
    Placed { call_id: String },
    /// No call was placed, and the call asking is untouched. `code` is the machine-readable reason.
    Refused {
        code: &'static str,
        message: String,
        kind: OriginateRefusal,
    },
}

/// Where a bot's request to stop recording is answered.
pub type StopRecordingReply = Reply<StopRecordingAnswer>;

/// A bot's request to stop the recording of its call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopRecordingRequest {
    pub reply: StopRecordingReply,
}

/// What a bot's request to stop recording is answered with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopRecordingAnswer {
    /// A recording was running on the call and has been stopped. What it had recorded is kept and delivered
    /// as the call's recording.
    Stopped,
    /// The bot had already stopped it: nothing was running, and nothing was done.
    AlreadyStopped,
    /// The call is not being recorded, and never was.
    NoRecording,
    /// The media engine would not stop it, so it is still running. The bot may ask again.
    Refused { reason: String },
}

/// What kind of refusal an originate was, which decides the status it is answered with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OriginateRefusal {
    /// The organisation does not allow it: an unlisted name, a mode, a number while any number is off, a
    /// number the outbound flow will not place.
    NotAllowed,
    /// The organisation is at one of its limits, and a call may be asked for again after `retry_after_secs`.
    Limit { retry_after_secs: u64 },
    /// This PBX cannot place a call just now.
    Unavailable,
}

/// One live session: whose call it is, which bot it was minted for, what that bot is told, and where a
/// report goes.
struct Session {
    tenant: TenantId,
    bot: VoiceBotId,
    brief: SessionBrief,
    reports: tokio::sync::mpsc::Sender<VoiceReport>,
    phase: Phase,
    /// The voice block's own subset of the organisation's transfer destinations: the ones this session's bot
    /// may transfer to, and so the ones it may be told the state of. `None` is every one of them, as a block
    /// that names none says. Set by [`VoiceSessions::limit_destinations`] once a block has the call.
    destinations: Option<Vec<TransferDestinationName>>,
}

/// Where a session is in its life.
///
/// **A session may exist before a voice block has the call.** A Prepare bot block tells its bot about a call
/// that is still ringing, and the bot reads its brief and says it is ready while nothing has been handed to
/// it. Until the Voice bot block that takes the call fills the session in ([`VoiceSessions::go_live`]) it is
/// preparing: the bot may read its brief and say it is ready, and may report nothing, because there is no
/// conversation to report on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Serving a conversation, or about to: the only phase every session had before preparing existed.
    Live,
    /// Told about a call that is not handed over yet. `ready` is whether the bot has said it is, and `dial`
    /// where the flow would send a number it gives instead.
    Preparing { ready: bool, dial: DialPorts },
    /// The call the bot served was transferred and is still up, now carrying the bot's recording. The
    /// session answers the one thing a bot may still ask of that call, to stop its recording, and is the
    /// bare miss everything else is. See [`VoiceSessions::restrict_to_stop`].
    StopOnly,
    /// The call's queued transfer ended by the queue's failover, so the bot no longer holds the call and the
    /// call carries on elsewhere. The session answers the one thing a bot may still ask, how that transfer
    /// ended, and is the bare miss everything else is. See [`VoiceSessions::restrict_to_transfer_state`].
    ReadOnly,
}

/// Who a session was minted for: the organisation whose call it is, and which of its bots is serving it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOwner {
    pub tenant: TenantId,
    pub bot: VoiceBotId,
}

/// What a bot's ready callback did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Readied {
    /// The first one: the call's actor has been told.
    First,
    /// The bot had already said it, so nothing was sent a second time.
    Again,
    /// The bot gave a number to dial: the call's actor has been asked, and answers on the number's
    /// [`DialReply`]. Not yet ready: a refused number leaves the block waiting, and the bot may post again.
    Asked,
}

/// Why a report was not delivered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReportError {
    /// No live call answers to that token: it was never minted, or its call has moved on.
    #[error("no live call is waiting on that session")]
    NoSuchSession,
    /// The token names a call another bot is serving — one of this organisation's, or one of somebody
    /// else's. Answered exactly as an unknown one is, so a bot cannot learn that a token exists by being
    /// told it belongs to someone else.
    #[error("no live call is waiting on that session")]
    WrongBot,
    /// The call's actor is not taking reports: it has already left the block, or said everything it
    /// had to say.
    #[error("that call is no longer waiting for a report")]
    NotWaiting,
    /// The report is one this kind of session does not take: a verdict on a session serving a caller, or a
    /// choice or a transfer on a consult. See [`SessionKind`].
    #[error("that report is not one this session takes")]
    NotForThisSession,
}

impl VoiceReport {
    /// Whether a session of `kind` takes this report. Finishing and failing are any bot's to say; a verdict
    /// is a consult's alone, and a choice or a transfer a caller's bot's alone.
    pub fn is_for(&self, kind: SessionKind) -> bool {
        // A listener hears a copy of the call and is not a party to it: its failing or finishing is no
        // outcome of anything the flow is waiting on, and a verdict, a choice or a transfer from it would
        // be a bystander steering the call.
        if kind == SessionKind::Listen {
            return matches!(self, Self::Join(_));
        }
        match self {
            Self::Finished | Self::Failed { .. } => true,
            Self::Accept | Self::Decline { .. } => kind == SessionKind::Consult,
            Self::Chose { .. }
            | Self::Transfer(_)
            | Self::Originate(_)
            | Self::StopRecording(_)
            | Self::ReadTransfer(_) => kind == SessionKind::Call,
            // Never a bot's to send: [`VoiceSessions::ready`] makes it.
            Self::Ready { .. } => false,
            // A listener's alone.
            Self::Join(_) => false,
        }
    }
}

/// Every voice session live on this instance.
#[derive(Default)]
pub struct VoiceSessions {
    sessions: Mutex<HashMap<SessionToken, Session>>,
    /// The node this instance names in the tokens it mints, when other nodes can reach it. `None` on a
    /// node nothing else reaches, whose tokens carry no suffix, exactly as before nodes existed.
    node: Option<NodeId>,
}

impl std::fmt::Debug for VoiceSessions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("VoiceSessions")
            .field("live", &self.live())
            .finish()
    }
}

impl Session {
    /// Whether this session was minted for `owner`. Both halves: an organisation cannot report on another
    /// organisation's call, and within one organisation a bot cannot report on another bot's.
    fn belongs_to(&self, owner: &SessionOwner) -> bool {
        self.tenant == owner.tenant && self.bot == owner.bot
    }
}

impl VoiceSessions {
    /// A registry whose tokens name `node`, or no node at all. Only a node with a cluster address names
    /// itself: a token naming a node nothing can reach would point a request at nowhere.
    pub fn for_node(node: Option<NodeId>) -> Self {
        Self {
            sessions: Mutex::default(),
            node,
        }
    }

    /// A fresh token for a session about to be opened: [`SESSION_TOKEN_BYTES`] random bytes in hex, and
    /// this node's id after a `.` when it names one.
    pub fn mint(&self) -> CoreResult<SessionToken> {
        let random = crate::password::random_hex(SESSION_TOKEN_BYTES)?;
        Ok(SessionToken(match &self.node {
            Some(node) => format!("{random}{NODE_SEPARATOR}{node}"),
            None => random,
        }))
    }

    /// Open a session for one call, and the receiver its reports arrive on.
    ///
    /// The caller mints the token; this takes it so the whole of "what the bot is told" is decided in
    /// one place — the adapter — rather than half here.
    pub fn open(
        &self,
        token: SessionToken,
        owner: &SessionOwner,
        brief: SessionBrief,
    ) -> tokio::sync::mpsc::Receiver<VoiceReport> {
        self.insert(token, owner, brief, Phase::Live)
    }

    /// Open a session for a call that is still ringing: the bot may read its brief and say it is ready, and
    /// the voice block that takes the call fills it in with [`Self::go_live`]. `dial` is which of the block's
    /// dial ports the flow connected, so a bot naming a number the flow cannot use is told at once.
    pub fn open_preparing(
        &self,
        token: SessionToken,
        owner: &SessionOwner,
        brief: SessionBrief,
        dial: DialPorts,
    ) -> tokio::sync::mpsc::Receiver<VoiceReport> {
        self.insert(token, owner, brief, Phase::Preparing { ready: false, dial })
    }

    fn insert(
        &self,
        token: SessionToken,
        owner: &SessionOwner,
        brief: SessionBrief,
        phase: Phase,
    ) -> tokio::sync::mpsc::Receiver<VoiceReport> {
        let (sender, receiver) = tokio::sync::mpsc::channel(REPORTS);
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        sessions.insert(
            token,
            Session {
                tenant: owner.tenant.clone(),
                bot: owner.bot.clone(),
                brief,
                reports: sender,
                phase,
                destinations: None,
            },
        );
        receiver
    }

    /// Whether `token` names a session that is being prepared and has not been handed to a voice block.
    pub fn is_preparing(&self, token: &SessionToken) -> bool {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(token)
            .is_some_and(|session| matches!(session.phase, Phase::Preparing { .. }))
    }

    /// The dial ports of the block that is preparing `token`'s session; `None` when it is not being prepared.
    pub fn dial_ports(&self, token: &SessionToken) -> Option<DialPorts> {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match sessions.get(token)?.phase {
            Phase::Preparing { dial, .. } => Some(dial),
            Phase::Live | Phase::StopOnly | Phase::ReadOnly => None,
        }
    }

    /// A bot says it is ready for the call a preparing session names, asking for the call to be recorded
    /// when `record` is set. `connect` is the address of the
    /// instance that is to take the media connection, **already checked by the caller**: this registry does
    /// not know the bot's instance domain or the deployment's networks, and so cannot check it. `dial` is a
    /// number for the flow to dial instead of handing the bot the call, checked by the caller likewise and then put
    /// to the call's actor, which answers on its reply.
    ///
    /// Answered as an unknown token when the session is not being prepared (a live one, or one already
    /// released), so a late callback after the call moved on is a miss like any other. The first call tells
    /// the call's actor; a second is [`Readied::Again`] and tells it nothing, so a bot that retries is not
    /// two events.
    pub fn ready(
        &self,
        token: &SessionToken,
        owner: &SessionOwner,
        connect: Option<String>,
        record: bool,
        dial: Option<DialAsked>,
    ) -> Result<Readied, ReportError> {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = sessions.get_mut(token).ok_or(ReportError::NoSuchSession)?;
        if !session.belongs_to(owner) {
            return Err(ReportError::WrongBot);
        }
        match session.phase {
            Phase::Live | Phase::StopOnly | Phase::ReadOnly => {
                return Err(ReportError::NoSuchSession);
            }
            Phase::Preparing { ready: true, .. } => return Ok(Readied::Again),
            Phase::Preparing { ready: false, .. } => {}
        }
        // Never blocking while the lock is held, as `report` does not. Marked only once the call's actor
        // has been told, so a callback that could not be delivered can be retried within the wait rather
        // than being the one that was swallowed. A number to dial is not marked at all: the actor may refuse
        // it, and the block then still waits for the bot's next word.
        let asked = dial.is_some();
        session
            .reports
            .try_send(VoiceReport::Ready {
                connect,
                record,
                dial,
            })
            .map_err(|_| ReportError::NotWaiting)?;
        if asked {
            return Ok(Readied::Asked);
        }
        if let Phase::Preparing { ready, .. } = &mut session.phase {
            *ready = true;
        }
        Ok(Readied::First)
    }

    /// Fill in a preparing session with what the voice block that takes the call brings, and make it a live
    /// one: the same token, the same reports channel, a complete brief. Refused for a session that is gone or
    /// is not one being prepared.
    pub fn go_live(
        &self,
        token: &SessionToken,
        owner: &SessionOwner,
        brief: SessionBrief,
    ) -> Result<(), ReportError> {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = sessions.get_mut(token).ok_or(ReportError::NoSuchSession)?;
        if !session.belongs_to(owner) {
            return Err(ReportError::WrongBot);
        }
        if !matches!(session.phase, Phase::Preparing { .. }) {
            return Err(ReportError::NotWaiting);
        }
        session.brief = brief;
        session.phase = Phase::Live;
        Ok(())
    }

    /// Narrow a live session to stopping the call's recording, once the call the bot served has been
    /// transferred and is still up.
    ///
    /// The same session and the same token, so no second store entry and nothing to leak: it is closed by the
    /// same [`Self::close`] when the call ends. From here a brief, a report, a transfer, a request for a call
    /// back and a ready callback are the miss a closed session gives; only [`VoiceReport::StopRecording`] is
    /// delivered. Whether it was narrowed: `false` for a session that is gone or was not live.
    pub fn restrict_to_stop(&self, token: &SessionToken) -> bool {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match sessions.get_mut(token) {
            Some(session) if session.phase == Phase::Live => {
                session.phase = Phase::StopOnly;
                true
            }
            _ => false,
        }
    }

    /// Narrow a live session to reading how the transfer ended, once a queued transfer's failover took the call
    /// out of the bot's block and the call is still up.
    ///
    /// The counterpart of [`Self::restrict_to_stop`] for a call the bot no longer holds and whose recording it
    /// has no say over: the same session and token, closed by the same [`Self::close`] when the call ends, so
    /// nothing leaks. Whether it was narrowed: `false` for a session that is gone or was not live.
    pub fn restrict_to_transfer_state(&self, token: &SessionToken) -> bool {
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match sessions.get_mut(token) {
            Some(session) if session.phase == Phase::Live => {
                session.phase = Phase::ReadOnly;
                true
            }
            _ => false,
        }
    }

    /// Record which of the organisation's transfer destinations the voice block that has this call lets its bot
    /// transfer to (`None` for every one of them). It is what the destinations route lists, so the bot is told
    /// the state of what it could transfer to and of nothing else. A session that is gone is left alone.
    pub fn limit_destinations(
        &self,
        token: &SessionToken,
        destinations: Option<Vec<TransferDestinationName>>,
    ) {
        if let Some(session) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(token)
        {
            session.destinations = destinations;
        }
    }

    /// The destinations the bot holding `token` may transfer to, `None` being every one of the organisation's.
    ///
    /// Refused as a report is, for a session that is gone or another bot's, and **only for a live session
    /// serving a caller**: one still being prepared has no block yet, a consult transfers nobody, and one
    /// narrowed to stopping the recording takes nothing else.
    pub fn destination_scope(
        &self,
        token: &SessionToken,
        owner: &SessionOwner,
    ) -> Result<Option<Vec<TransferDestinationName>>, ReportError> {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = sessions.get(token).ok_or(ReportError::NoSuchSession)?;
        if !session.belongs_to(owner) {
            return Err(ReportError::WrongBot);
        }
        match session.phase {
            Phase::Preparing { .. } => return Err(ReportError::NotWaiting),
            Phase::StopOnly | Phase::ReadOnly => return Err(ReportError::NoSuchSession),
            Phase::Live => {}
        }
        if session.brief.kind != SessionKind::Call {
            return Err(ReportError::NotForThisSession);
        }
        Ok(session.destinations.clone())
    }

    /// Name the SIP Call-ID of the call a session serves, once it is known.
    ///
    /// For a call this PBX places itself: the session has to exist before the call does, because the
    /// address the media engine dials on the answer carries its token, and the Call-ID is siphon-sip's to
    /// choose and arrives with the reply. A session that is gone is left alone.
    pub fn name_call(&self, token: &SessionToken, call_id: &str) {
        if let Some(session) = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_mut(token)
        {
            call_id.clone_into(&mut session.brief.call_id);
        }
    }

    /// Close a session. Called when the call leaves the block, whichever way it left, so a token never
    /// outlives the thing it names.
    pub fn close(&self, token: &SessionToken) {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(token);
    }

    /// What the bot holding `token` is to be told, if that session is live and was minted for `owner`.
    pub fn brief(
        &self,
        token: &SessionToken,
        owner: &SessionOwner,
    ) -> Result<SessionBrief, ReportError> {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let session = sessions.get(token).ok_or(ReportError::NoSuchSession)?;
        if !session.belongs_to(owner) {
            return Err(ReportError::WrongBot);
        }
        if matches!(session.phase, Phase::StopOnly | Phase::ReadOnly) {
            return Err(ReportError::NoSuchSession);
        }
        Ok(session.brief.clone())
    }

    /// Whose call a token names and which of their bots is serving it, so the request can be
    /// authenticated against **that bot's** secret before anything else is read.
    pub fn owner(&self, token: &SessionToken) -> Option<SessionOwner> {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(token)
            .map(|session| SessionOwner {
                tenant: session.tenant.clone(),
                bot: session.bot.clone(),
            })
    }

    /// Deliver a bot's report to the call it names.
    ///
    /// `owner` is checked rather than trusted: a token is a name, and the bot it was minted for decides
    /// whose secret authorises a report about it. A token minted for a different bot — another
    /// organisation's, or another of the same organisation's — is answered exactly as an unknown one, so
    /// nothing can be learnt by guessing.
    pub fn report(
        &self,
        token: &SessionToken,
        owner: &SessionOwner,
        report: VoiceReport,
    ) -> Result<(), ReportError> {
        let reports = {
            let sessions = self
                .sessions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let session = sessions.get(token).ok_or(ReportError::NoSuchSession)?;
            if !session.belongs_to(owner) {
                return Err(ReportError::WrongBot);
            }
            // A call that is still ringing has no conversation to report on.
            if matches!(session.phase, Phase::Preparing { .. }) {
                return Err(ReportError::NotWaiting);
            }
            // A session narrowed to stopping the recording takes that and the read of the transfer's state, and
            // one narrowed to the read takes only that.
            let reading = matches!(report, VoiceReport::ReadTransfer(_));
            let allowed = match session.phase {
                Phase::StopOnly => reading || matches!(report, VoiceReport::StopRecording(_)),
                Phase::ReadOnly => reading,
                Phase::Live | Phase::Preparing { .. } => true,
            };
            if !allowed {
                return Err(ReportError::NoSuchSession);
            }
            // Checked after the owner, so a stranger learns nothing about what a session is for.
            if !report.is_for(session.brief.kind) {
                return Err(ReportError::NotForThisSession);
            }
            session.reports.clone()
        };
        // Never blocking while the lock is held, and never blocking at all: a bot that reports twice
        // must not be able to hold an API request open, and the second report has nowhere to go anyway.
        reports
            .try_send(report)
            .map_err(|_| ReportError::NotWaiting)
    }

    /// How many sessions are live. The leak test's measure: it returns to its baseline once every call
    /// that opened one has left its block.
    pub fn live(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn brief() -> SessionBrief {
        SessionBrief {
            external_ref: None,
            call_id: "b2b-1@example.invalid".to_owned(),
            instructions: "Ask what they want.".to_owned(),
            options: vec![BriefOption {
                option: "sales".to_owned(),
                means: "buying something".to_owned(),
            }],
            deadline_secs: 60,
            media: BotMedia::EngineTurns,
            audio: crate::voice_bot_audio::effective(
                BotMedia::EngineTurns,
                &crate::voice_bot_audio::AudioSettings::default(),
            ),
            context: None,
            kind: SessionKind::Call,
            web_call: None,
            summary: None,
            join: None,
        }
    }

    /// A brief for the same call carrying `organisation`'s context, as a bot set to `organisation` is told.
    fn brief_for(organisation: &TenantId, name: &str) -> SessionBrief {
        SessionBrief {
            external_ref: None,
            context: Some(CallContext {
                version: crate::call_context::CONTEXT_VERSION,
                organisation: crate::call_context::OrganisationContext {
                    id: organisation.clone(),
                    external_ref: None,
                    name: name.to_owned(),
                    time_zone: "Europe/Amsterdam".to_owned(),
                    locale: None,
                },
                called: None,
                caller: None,
                direction: None,
                trunk: None,
                destinations: Vec::new(),
                any_number: false,
                before: Vec::new(),
            }),
            ..brief()
        }
    }

    /// The office and somebody else's organisation.
    fn tenants() -> (TenantId, TenantId) {
        (
            TenantId::new("11111111-1111-1111-1111-111111111111"),
            TenantId::new("22222222-2222-2222-2222-222222222222"),
        )
    }

    /// Two bots of the office, and one of the other organisation.
    fn bots() -> (VoiceBotId, VoiceBotId, VoiceBotId) {
        (
            VoiceBotId::new("aaaaaaaa-0000-4000-8000-000000000001"),
            VoiceBotId::new("aaaaaaaa-0000-4000-8000-000000000002"),
            VoiceBotId::new("bbbbbbbb-0000-4000-8000-000000000001"),
        )
    }

    fn owner(tenant: &TenantId, bot: &VoiceBotId) -> SessionOwner {
        SessionOwner {
            tenant: tenant.clone(),
            bot: bot.clone(),
        }
    }

    #[test]
    fn a_call_placed_here_names_its_call_id_in_the_brief_once_it_has_one() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let placed = SessionToken::new("placed");
        let other = SessionToken::new("other");
        let _reports = sessions.open(
            placed.clone(),
            &owner(&office, &assistant),
            SessionBrief {
                external_ref: None,
                call_id: String::new(),
                ..brief()
            },
        );
        let _others = sessions.open(other.clone(), &owner(&office, &assistant), brief());
        sessions.name_call(&placed, "originated-1@example.invalid");
        let read = |token| {
            sessions
                .brief(token, &owner(&office, &assistant))
                .expect("live")
                .call_id
        };
        assert_eq!(read(&placed), "originated-1@example.invalid");
        // The control: the session that was not named keeps the Call-ID it was opened with.
        assert_eq!(read(&other), "b2b-1@example.invalid");
        // A session already closed is left alone rather than brought back.
        sessions.close(&placed);
        sessions.name_call(&placed, "late@example.invalid");
        assert_eq!(sessions.live(), 1);
    }

    #[tokio::test]
    async fn a_report_reaches_the_call_that_opened_the_session() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let token = SessionToken::new("abc123");
        let mut reports = sessions.open(token.clone(), &owner(&office, &assistant), brief());
        sessions
            .report(
                &token,
                &owner(&office, &assistant),
                VoiceReport::Chose {
                    option: "sales".to_owned(),
                },
            )
            .expect("delivered");
        assert_eq!(
            reports.recv().await,
            Some(VoiceReport::Chose {
                option: "sales".to_owned()
            })
        );
    }

    #[tokio::test]
    async fn a_session_of_another_organisation_is_refused_exactly_as_an_unknown_one() {
        // Answered the same way on purpose: a bot that could tell "somebody else's session" from "no such
        // session" could enumerate live calls across the whole instance by guessing.
        let sessions = VoiceSessions::default();
        let (office, elsewhere) = tenants();
        let (assistant, _, theirs) = bots();
        let token = SessionToken::new("abc123");
        let _reports = sessions.open(token.clone(), &owner(&office, &assistant), brief());
        let wrong = sessions.report(&token, &owner(&elsewhere, &theirs), VoiceReport::Finished);
        let unknown = sessions.report(
            &SessionToken::new("nothing"),
            &owner(&elsewhere, &theirs),
            VoiceReport::Finished,
        );
        assert_eq!(
            wrong.expect_err("refused").to_string(),
            unknown.expect_err("refused").to_string()
        );
        assert!(sessions.brief(&token, &owner(&elsewhere, &theirs)).is_err());
        // The control, in the same test: the bot it was minted for reads it. Without this the refusal
        // above would pass just as well against a registry in which nothing resolves.
        assert_eq!(
            sessions
                .brief(&token, &owner(&office, &assistant))
                .expect("the brief"),
            brief()
        );
    }

    #[tokio::test]
    async fn one_bot_cannot_read_or_report_on_another_bots_session_in_its_own_organisation() {
        // The refusal the plural bots make possible, and the one an organisation-wide check would miss:
        // both bots are the office's, and the second still gets nothing.
        let sessions = VoiceSessions::default();
        let (office, elsewhere) = tenants();
        let (assistant, after_hours, theirs) = bots();
        let token = SessionToken::new("abc123");
        let _reports = sessions.open(token.clone(), &owner(&office, &assistant), brief());

        let sibling = sessions.report(&token, &owner(&office, &after_hours), VoiceReport::Finished);
        let stranger = sessions.report(&token, &owner(&elsewhere, &theirs), VoiceReport::Finished);
        let unknown = sessions.report(
            &SessionToken::new("nothing"),
            &owner(&office, &assistant),
            VoiceReport::Finished,
        );
        // All three say the same thing, so a bot learns nothing from which refusal it got.
        assert_eq!(
            sibling.expect_err("refused").to_string(),
            unknown.expect_err("refused").to_string()
        );
        assert_eq!(
            stranger.expect_err("refused").to_string(),
            unknown.expect_err("refused").to_string()
        );
        assert!(
            sessions
                .brief(&token, &owner(&office, &after_hours))
                .is_err()
        );

        // The controls, on the same session: the bot it was minted for reads it and reports on it. So the
        // sibling's refusal is about which bot, not about a session nobody can reach.
        assert_eq!(
            sessions
                .brief(&token, &owner(&office, &assistant))
                .expect("the brief"),
            brief()
        );
        sessions
            .report(&token, &owner(&office, &assistant), VoiceReport::Finished)
            .expect("its own bot reports");
        // And the other way round: a session of the office's second bot is read by that bot and not by
        // the first, so neither is privileged over the other.
        let theirs_token = SessionToken::new("def456");
        let _theirs = sessions.open(theirs_token.clone(), &owner(&office, &after_hours), brief());
        assert!(
            sessions
                .brief(&theirs_token, &owner(&office, &assistant))
                .is_err()
        );
        assert!(
            sessions
                .brief(&theirs_token, &owner(&office, &after_hours))
                .is_ok()
        );
    }

    #[tokio::test]
    async fn a_session_does_not_cross_organisations_even_if_two_of_them_named_a_bot_the_same() {
        // The organisation half of the check, exercised by the one state it is there for: the same bot id
        // under two organisations. The database cannot produce that — a bot id is a primary key, unique
        // across the instance — but this registry is a map keyed on a token and gets to assume nothing
        // about ids it is handed, so it holds the organisation as well. Without this test the organisation
        // half would be decorative: every other case here is already refused by the bot id alone.
        let sessions = VoiceSessions::default();
        let (office, elsewhere) = tenants();
        let (assistant, _, _) = bots();
        let token = SessionToken::new("abc123");
        let _reports = sessions.open(token.clone(), &owner(&office, &assistant), brief());
        assert_eq!(
            sessions.report(
                &token,
                &owner(&elsewhere, &assistant),
                VoiceReport::Finished
            ),
            Err(ReportError::WrongBot)
        );
        assert!(
            sessions
                .brief(&token, &owner(&elsewhere, &assistant))
                .is_err()
        );
        // The control: the organisation it was minted for, with the same bot, reads it.
        assert!(sessions.brief(&token, &owner(&office, &assistant)).is_ok());
    }

    #[tokio::test]
    async fn a_live_sessions_destination_scope_is_its_blocks_and_only_for_the_bot_it_was_minted_for()
     {
        let sessions = VoiceSessions::default();
        let (office, elsewhere) = tenants();
        let (assistant, after_hours, _) = bots();
        let token = SessionToken::new("abc123");
        let _reports = sessions.open(token.clone(), &owner(&office, &assistant), brief());
        // Not narrowed until the block says so: every destination.
        assert_eq!(
            sessions.destination_scope(&token, &owner(&office, &assistant)),
            Ok(None)
        );
        let narrowed = vec![TransferDestinationName::new("support")];
        sessions.limit_destinations(&token, Some(narrowed.clone()));
        assert_eq!(
            sessions.destination_scope(&token, &owner(&office, &assistant)),
            Ok(Some(narrowed))
        );
        // The same refusals as every other read of a session: another bot, another organisation, a miss.
        assert_eq!(
            sessions.destination_scope(&token, &owner(&office, &after_hours)),
            Err(ReportError::WrongBot)
        );
        assert_eq!(
            sessions.destination_scope(&token, &owner(&elsewhere, &assistant)),
            Err(ReportError::WrongBot)
        );
        assert_eq!(
            sessions.destination_scope(&SessionToken::new("nope"), &owner(&office, &assistant)),
            Err(ReportError::NoSuchSession)
        );
    }

    #[tokio::test]
    async fn only_a_live_session_serving_a_caller_has_a_destination_scope() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let me = owner(&office, &assistant);
        // Still being prepared: no block has the call, so there is nothing it may transfer to yet.
        let preparing = SessionToken::new("prepared");
        let _held = sessions.open_preparing(preparing.clone(), &me, brief(), DialPorts::default());
        assert_eq!(
            sessions.destination_scope(&preparing, &me),
            Err(ReportError::NotWaiting)
        );
        // A consult places a question to a destination and transfers nobody.
        let consult = SessionToken::new("consult");
        let _consulting = sessions.open(
            consult.clone(),
            &me,
            SessionBrief {
                kind: SessionKind::Consult,
                ..brief()
            },
        );
        assert_eq!(
            sessions.destination_scope(&consult, &me),
            Err(ReportError::NotForThisSession)
        );
        // Once only the recording may be stopped, nothing else is read.
        let stopped = SessionToken::new("stopped");
        let _live = sessions.open(stopped.clone(), &me, brief());
        assert!(sessions.destination_scope(&stopped, &me).is_ok());
        assert!(sessions.restrict_to_stop(&stopped));
        assert_eq!(
            sessions.destination_scope(&stopped, &me),
            Err(ReportError::NoSuchSession)
        );
    }

    #[tokio::test]
    async fn a_session_names_the_bot_it_was_minted_for() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, after_hours, _) = bots();
        let token = SessionToken::new("abc123");
        let _reports = sessions.open(token.clone(), &owner(&office, &after_hours), brief());
        // What the route reads to decide whose secret authorises a report: the bot, not the organisation.
        assert_eq!(
            sessions.owner(&token),
            Some(owner(&office, &after_hours)),
            "the session names the bot it was opened for"
        );
        assert_ne!(sessions.owner(&token), Some(owner(&office, &assistant)));
    }

    #[tokio::test]
    async fn a_transfer_request_is_answered_once_and_a_dropped_one_closes_the_waiting_request() {
        let (reply, waiting) = TransferReply::new();
        let copy = reply.clone();
        assert_eq!(reply, copy, "a copy reaches the same request");
        assert!(reply.answer(TransferAnswer::Settled {
            verdict: TransferVerdict::NoAnswer,
            reason: None,
        }));
        // The second answer has nowhere to go, from either copy.
        assert!(!copy.answer(TransferAnswer::Settled {
            verdict: TransferVerdict::Completed,
            reason: None,
        }));
        assert_eq!(
            waiting.await.expect("answered"),
            TransferAnswer::Settled {
                verdict: TransferVerdict::NoAnswer,
                reason: None
            }
        );
        // Dropped unanswered: the request is told the channel closed rather than waiting out its bound.
        let (reply, waiting) = TransferReply::new();
        drop(reply);
        assert!(waiting.await.is_err());
        // Two separate replies are not the same one.
        assert_ne!(TransferReply::new().0, TransferReply::new().0);
    }

    #[tokio::test]
    async fn a_verdict_is_taken_only_on_a_consult_and_a_choice_or_transfer_only_on_a_callers_session()
     {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let owner = owner(&office, &assistant);
        let caller = SessionToken::new("caller");
        let consult = SessionToken::new("consult");
        let mut callers = sessions.open(caller.clone(), &owner, brief());
        let mut consults = sessions.open(
            consult.clone(),
            &owner,
            SessionBrief {
                external_ref: None,
                kind: SessionKind::Consult,
                summary: Some("wants to change an order".to_owned()),
                ..brief()
            },
        );
        // The caller's session refuses a verdict, of either kind.
        for verdict in [
            VoiceReport::Accept,
            VoiceReport::Decline {
                reason: "busy".to_owned(),
            },
        ] {
            assert_eq!(
                sessions.report(&caller, &owner, verdict),
                Err(ReportError::NotForThisSession)
            );
        }
        // The consult refuses a choice and a transfer, and the transfer's waiting request is closed rather
        // than left to time out.
        assert_eq!(
            sessions.report(
                &consult,
                &owner,
                VoiceReport::Chose {
                    option: "sales".to_owned()
                }
            ),
            Err(ReportError::NotForThisSession)
        );
        let (reply, waiting) = TransferReply::new();
        assert_eq!(
            sessions.report(
                &consult,
                &owner,
                VoiceReport::Transfer(TransferRequest {
                    to: TransferAsked::Number("+15550142".to_owned()),
                    mode: TransferMode::Cold,
                    summary: String::new(),
                    connect: None,
                    reply,
                })
            ),
            Err(ReportError::NotForThisSession)
        );
        assert!(waiting.await.is_err());
        assert!(callers.try_recv().is_err() && consults.try_recv().is_err());
        // The controls: each takes its own, and both take finishing.
        sessions
            .report(&consult, &owner, VoiceReport::Accept)
            .expect("a consult takes its verdict");
        assert_eq!(consults.recv().await, Some(VoiceReport::Accept));
        sessions
            .report(
                &caller,
                &owner,
                VoiceReport::Chose {
                    option: "sales".to_owned(),
                },
            )
            .expect("a caller's session takes a choice");
        assert!(matches!(
            callers.recv().await,
            Some(VoiceReport::Chose { .. })
        ));
        sessions
            .report(&consult, &owner, VoiceReport::Finished)
            .expect("a consult may finish without a verdict");
    }

    #[test]
    fn a_consult_brief_says_so_and_carries_the_summary_and_a_callers_carries_neither() {
        let consult = serde_json::to_value(SessionBrief {
            external_ref: None,
            kind: SessionKind::Consult,
            summary: Some("wants to change an order".to_owned()),
            ..brief()
        })
        .expect("json");
        assert_eq!(consult["kind"], "consult");
        assert_eq!(consult["summary"], "wants to change an order");
        let caller = serde_json::to_value(brief()).expect("json");
        assert_eq!(caller["kind"], "call");
        assert!(caller.get("summary").is_none(), "{caller}");
    }

    #[tokio::test]
    async fn a_closed_session_names_nothing() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let holder = owner(&office, &assistant);
        let token = SessionToken::new("abc123");
        let _reports = sessions.open(token.clone(), &holder, brief());
        assert_eq!(sessions.live(), 1);
        sessions.close(&token);
        assert_eq!(sessions.live(), 0);
        assert_eq!(
            sessions.report(&token, &holder, VoiceReport::Finished),
            Err(ReportError::NoSuchSession)
        );
        assert!(sessions.brief(&token, &holder).is_err());
        assert_eq!(sessions.owner(&token), None);
    }

    #[tokio::test]
    async fn a_call_that_is_no_longer_listening_is_told_so_rather_than_holding_the_request_open() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let holder = owner(&office, &assistant);
        let token = SessionToken::new("abc123");
        let reports = sessions.open(token.clone(), &holder, brief());
        drop(reports);
        assert_eq!(
            sessions.report(&token, &holder, VoiceReport::Finished),
            Err(ReportError::NotWaiting)
        );
    }

    #[tokio::test]
    async fn a_bot_that_reports_over_and_over_cannot_hold_a_request_open() {
        // The channel is small on purpose; past it, a report is refused at once rather than waiting for
        // a call that has already made up its mind.
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let holder = owner(&office, &assistant);
        let token = SessionToken::new("abc123");
        let _reports = sessions.open(token.clone(), &holder, brief());
        for _ in 0..REPORTS {
            assert!(
                sessions
                    .report(&token, &holder, VoiceReport::Finished)
                    .is_ok()
            );
        }
        assert_eq!(
            sessions.report(&token, &holder, VoiceReport::Finished),
            Err(ReportError::NotWaiting)
        );
    }

    #[tokio::test]
    async fn the_store_drains_to_its_baseline_once_every_call_has_left_its_block() {
        // The steady-state leak test every per-call store here ships with.
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        assert_eq!(sessions.live(), 0);
        let tokens: Vec<SessionToken> = (0..64)
            .map(|index| SessionToken::new(format!("token-{index}")))
            .collect();
        let (assistant, _, _) = bots();
        let holder = owner(&office, &assistant);
        let held: Vec<_> = tokens
            .iter()
            .map(|token| sessions.open(token.clone(), &holder, brief()))
            .collect();
        assert_eq!(sessions.live(), 64);
        drop(held);
        for token in &tokens {
            sessions.close(token);
        }
        assert_eq!(sessions.live(), 0);
    }

    #[test]
    fn an_option_with_no_description_is_left_out_of_the_brief_rather_than_sent_blank() {
        // An empty string would be a description that says nothing, and a model reading the brief would
        // weigh it as if it meant something. Leaving the field out says "this option's name is all there
        // is", which is what an author who typed no description meant.
        let brief = SessionBrief {
            external_ref: None,
            call_id: "b2b-1@example.invalid".to_owned(),
            instructions: "Ask.".to_owned(),
            options: vec![
                BriefOption {
                    option: "sales".to_owned(),
                    means: String::new(),
                },
                BriefOption {
                    option: "support".to_owned(),
                    means: "something they already have".to_owned(),
                },
            ],
            deadline_secs: 30,
            media: BotMedia::EngineTurns,
            audio: crate::voice_bot_audio::effective(
                BotMedia::EngineTurns,
                &crate::voice_bot_audio::AudioSettings::default(),
            ),
            context: None,
            kind: SessionKind::Call,
            web_call: None,
            summary: None,
            join: None,
        };
        let json = serde_json::to_value(&brief).expect("serialize");
        assert!(
            json["options"][0].get("means").is_none(),
            "an empty description is left out: {}",
            json["options"][0]
        );
        assert_eq!(json["options"][0]["option"], "sales");
        // The control: one that was written is carried.
        assert_eq!(json["options"][1]["means"], "something they already have");
    }

    #[test]
    fn a_web_call_is_named_at_the_top_of_the_brief_and_left_out_of_every_other() {
        // Positive control first: the call that came in on a token says which one, and what the backend
        // called it, beside `context` rather than inside it.
        let web = SessionBrief {
            external_ref: None,
            web_call: Some(crate::calls::WebCallRef {
                id: "5a7c1d3e-0000-4000-8000-000000000001".to_owned(),
                marker: Some("order-77".to_owned()),
            }),
            ..brief()
        };
        let json = serde_json::to_value(&web).expect("serialize");
        assert_eq!(
            json["web_call"]["id"],
            "5a7c1d3e-0000-4000-8000-000000000001"
        );
        assert_eq!(json["web_call"]["marker"], "order-77");
        assert!(json.get("context").is_none(), "context is a bot setting");
        // A token with no marker names no marker, rather than a null.
        let unmarked = SessionBrief {
            external_ref: None,
            web_call: Some(crate::calls::WebCallRef {
                id: "5a7c1d3e-0000-4000-8000-000000000001".to_owned(),
                marker: None,
            }),
            ..brief()
        };
        let json = serde_json::to_value(&unmarked).expect("serialize");
        assert!(
            json["web_call"].get("marker").is_none(),
            "{}",
            json["web_call"]
        );
        // The brief of any other call has no such field at all, so a bot written before it is unaffected.
        let json = serde_json::to_value(brief()).expect("serialize");
        assert!(json.get("web_call").is_none(), "{json}");
        assert_eq!(crate::call_context::CONTEXT_VERSION, 1);
    }

    #[test]
    fn an_external_ref_is_named_at_the_top_of_the_brief_and_left_out_of_every_other() {
        // Positive control first: a call the backend labelled says so, beside `context` and not inside it, and
        // whatever the bot's own context setting.
        let labelled = SessionBrief {
            external_ref: Some("order-1234".to_owned()),
            ..brief()
        };
        let json = serde_json::to_value(&labelled).expect("serialize");
        assert_eq!(json["external_ref"], "order-1234");
        assert!(json.get("context").is_none(), "context is a bot setting");
        // The brief of any other call has no such field at all, rather than a null, so a bot written before
        // it is unaffected.
        let json = serde_json::to_value(brief()).expect("serialize");
        assert!(json.get("external_ref").is_none(), "{json}");
        assert_eq!(crate::call_context::CONTEXT_VERSION, 1);
    }

    #[test]
    fn a_brief_carries_the_block_and_nothing_about_the_caller() {
        // What leaves the machine is worth a test of its own: adding a field here is a disclosure
        // change, and it should not be possible to make one without this failing.
        let json = serde_json::to_value(brief()).expect("serialize");
        let fields: Vec<&String> = json.as_object().expect("an object").keys().collect();
        assert_eq!(
            fields,
            vec![
                "audio",
                "call_id",
                "deadline_secs",
                "instructions",
                "kind",
                "media",
                "options"
            ]
        );
        assert_eq!(json["options"][0]["option"], "sales");
        assert_eq!(json["options"][0]["means"], "buying something");
    }

    #[test]
    fn a_brief_with_no_context_is_what_it_was_with_the_audio_settings_added_and_no_null_anywhere() {
        // Pinned as text rather than compared as a value: an endpoint bot parses this document. A bot set to
        // `none` gets no `context` key, not even a `null` it could trip on; the fields added since are
        // `media`, `audio` and `kind`, sent to every bot, which a parser that reads the fields it knows
        // passes over.
        assert_eq!(
            serde_json::to_string(&brief()).expect("serialize"),
            concat!(
                r#"{"call_id":"b2b-1@example.invalid","instructions":"Ask what they want.","#,
                r#""options":[{"option":"sales","means":"buying something"}],"deadline_secs":60,"#,
                r#""media":"engine_turns","audio":{"echo_cancellation":true,"echo_delay_search_ms":256,"#,
                r#""echo_long_tail":false,"echo_residual_suppression":false,"noise_suppression":true,"#,
                r#""ws_vad":true,"ws_vad_engine":"neural","ws_vad_min_speech_ms":100,"#,
                r#""ws_vad_threshold":1000000,"ws_vad_hangover_ms":200,"ws_barge_in":true,"#,
                r#""ws_sample_rate":16000},"kind":"call"}"#
            )
        );
    }

    #[test]
    fn the_brief_carries_every_audio_setting_as_the_engine_runs_it_on_the_call() {
        use crate::voice_bot_audio::{self, AudioSettings};
        // A bot on `bot_turns` that turns the canceller off: the brief says the canceller is off, and every
        // other setting is what `bot_turns` runs, so a bot logging its brief logs what it was really given.
        let changed = AudioSettings {
            echo_cancellation: Some(false),
            ..AudioSettings::default()
        };
        let audio = voice_bot_audio::effective(BotMedia::BotTurns, &changed);
        let json = serde_json::to_value(SessionBrief {
            external_ref: None,
            media: BotMedia::BotTurns,
            audio,
            ..brief()
        })
        .expect("serialize");
        assert_eq!(json["media"], "bot_turns");
        assert_eq!(json["audio"]["echo_cancellation"], false);
        assert_eq!(json["audio"]["noise_suppression"], false);
        assert_eq!(json["audio"]["ws_vad"], false);
        assert_eq!(json["audio"]["ws_sample_rate"], 16000);
        assert_eq!(
            json["audio"].as_object().map(serde_json::Map::len),
            Some(12)
        );
        // The control: the same bot with nothing changed is told the canceller is on.
        let unchanged = voice_bot_audio::effective(BotMedia::BotTurns, &AudioSettings::default());
        assert!(unchanged.echo_cancellation);
    }

    #[test]
    fn the_brief_says_how_the_engine_treats_the_bots_audio_whatever_the_context() {
        for media in BotMedia::ALL {
            let json = serde_json::to_value(SessionBrief { media, ..brief() }).expect("serialize");
            assert_eq!(json["media"], media.as_str(), "with no context");
            let json = serde_json::to_value(SessionBrief {
                external_ref: None,
                media,
                ..brief_for(&tenants().0, "Example Office")
            })
            .expect("serialize");
            assert_eq!(json["media"], media.as_str(), "with a context");
            // Beside the context, not inside it: the context's own versioned shape is untouched.
            assert!(json["context"].get("media").is_none(), "{json}");
        }
    }

    #[tokio::test]
    async fn one_bot_reads_only_the_context_of_the_call_it_was_minted_for() {
        // Two live calls of two organisations, each served by its own organisation's bot, each brief carrying
        // its own organisation. Neither bot can read the other's, and what each reads names only its own.
        let sessions = VoiceSessions::default();
        let (office, elsewhere) = tenants();
        let (assistant, _, theirs) = bots();
        let ours = SessionToken::new("ours");
        let other = SessionToken::new("theirs");
        let _ours = sessions.open(
            ours.clone(),
            &owner(&office, &assistant),
            brief_for(&office, "Example Office"),
        );
        let _theirs = sessions.open(
            other.clone(),
            &owner(&elsewhere, &theirs),
            brief_for(&elsewhere, "Somebody Else"),
        );
        assert!(sessions.brief(&other, &owner(&office, &assistant)).is_err());
        assert!(sessions.brief(&ours, &owner(&elsewhere, &theirs)).is_err());
        // The controls: each bot reads its own call, and its context is its own organisation's.
        let read = sessions
            .brief(&ours, &owner(&office, &assistant))
            .expect("our brief");
        let text = serde_json::to_string(&read).expect("serialize");
        assert!(text.contains(office.as_str()), "{text}");
        assert!(!text.contains(elsewhere.as_str()), "{text}");
        assert!(!text.contains("Somebody Else"), "{text}");
        let read = sessions
            .brief(&other, &owner(&elsewhere, &theirs))
            .expect("their brief");
        let text = serde_json::to_string(&read).expect("serialize");
        assert!(text.contains(elsewhere.as_str()), "{text}");
        assert!(!text.contains(office.as_str()), "{text}");
    }

    #[test]
    fn a_node_others_reach_names_itself_in_every_token_it_mints() {
        let sessions =
            VoiceSessions::for_node(Some(NodeId::parse("node-a.example").expect("node")));
        let token = sessions.mint().expect("minted");
        let (random, node) = token.as_str().split_once('.').expect("a suffix");
        assert_eq!(random.len(), 2 * SESSION_TOKEN_BYTES);
        assert!(
            random.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "{token}"
        );
        // The first `.` is the separator, so a node id holding dots of its own comes back whole.
        assert_eq!(node, "node-a.example");
        assert_eq!(
            token.node(),
            Some(NodeId::parse("node-a.example").expect("node"))
        );
        assert_ne!(sessions.mint().expect("minted"), token, "two tokens alike");
    }

    #[test]
    fn a_node_nothing_else_reaches_mints_tokens_naming_no_node_as_before() {
        for sessions in [VoiceSessions::default(), VoiceSessions::for_node(None)] {
            let token = sessions.mint().expect("minted");
            assert_eq!(token.as_str().len(), 2 * SESSION_TOKEN_BYTES, "{token}");
            assert!(!token.as_str().contains('.'), "{token}");
            assert_eq!(token.node(), None);
        }
    }

    #[test]
    fn a_token_names_a_node_only_when_both_halves_are_well_formed() {
        // The positive control first: a hex part and a usable node id.
        assert_eq!(
            SessionToken::new("00ff.e2e-node-b").node(),
            Some(NodeId::parse("e2e-node-b").expect("node"))
        );
        // A token minted before suffixes existed, and every malformed shape, names no node: such a token
        // is looked up where it arrived and nowhere else.
        for token in [
            "0123456789abcdef",
            ".node-b",
            "00ff.",
            "00ff. node-b",
            "00ff.node b",
            "00ff.-node",
            "not-hex.node-b",
            "00ff.node/../b",
        ] {
            assert_eq!(SessionToken::new(token).node(), None, "{token}");
        }
    }
    // ── a session opened before the call is handed over ─────────────────────────────────────────────

    fn preparing(
        sessions: &VoiceSessions,
        token: &SessionToken,
    ) -> tokio::sync::mpsc::Receiver<VoiceReport> {
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        sessions.open_preparing(
            token.clone(),
            &owner(&office, &assistant),
            brief(),
            DialPorts::default(),
        )
    }

    #[tokio::test]
    async fn a_ready_callback_reaches_the_call_once_and_a_repeat_is_not_a_second_event() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let token = SessionToken::new("abc123");
        let mut reports = preparing(&sessions, &token);
        assert!(sessions.is_preparing(&token));
        let first = sessions.ready(
            &token,
            &owner(&office, &assistant),
            Some("wss://a.bots.example.com/stream".to_owned()),
            false,
            None,
        );
        assert_eq!(first, Ok(Readied::First));
        assert_eq!(
            reports.recv().await,
            Some(VoiceReport::Ready {
                connect: Some("wss://a.bots.example.com/stream".to_owned()),
                record: false,
                dial: None
            })
        );
        // The control, in the same test: a repeat is accepted and says nothing more to the call.
        let again = sessions.ready(&token, &owner(&office, &assistant), None, false, None);
        assert_eq!(again, Ok(Readied::Again));
        assert!(reports.try_recv().is_err(), "a second event was sent");
    }

    #[tokio::test]
    async fn a_session_narrowed_to_stopping_the_recording_takes_that_and_nothing_else() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let who = owner(&office, &assistant);
        let token = SessionToken::new("abc123");
        let mut reports = sessions.open(token.clone(), &who, brief());
        let (reply, _answer) = Reply::new();
        let stop = || {
            VoiceReport::StopRecording(StopRecordingRequest {
                reply: reply.clone(),
            })
        };
        // The positive control, before the narrowing: the brief is read, a report and a stop are delivered.
        assert!(sessions.brief(&token, &who).is_ok());
        assert_eq!(sessions.report(&token, &who, VoiceReport::Finished), Ok(()));
        assert_eq!(sessions.report(&token, &who, stop()), Ok(()));
        assert_eq!(reports.recv().await, Some(VoiceReport::Finished));
        assert_eq!(reports.recv().await, Some(stop()));

        assert!(sessions.restrict_to_stop(&token));
        // Still one session, still named by its token, still its bot's.
        assert_eq!(sessions.live(), 1);
        assert!(sessions.owner(&token).is_some());
        // Everything else is the miss a closed session gives.
        assert_eq!(
            sessions.brief(&token, &who),
            Err(ReportError::NoSuchSession)
        );
        assert_eq!(
            sessions.report(&token, &who, VoiceReport::Finished),
            Err(ReportError::NoSuchSession)
        );
        assert_eq!(
            sessions.report(
                &token,
                &who,
                VoiceReport::Chose {
                    option: "sales".to_owned()
                }
            ),
            Err(ReportError::NoSuchSession)
        );
        assert_eq!(
            sessions.ready(&token, &who, None, false, None),
            Err(ReportError::NoSuchSession)
        );
        // Another bot's secret is still not this one's.
        let (_, other) = tenants();
        assert!(
            sessions
                .owner(&token)
                .is_some_and(|o| o != owner(&other, &assistant))
        );
        // The stop is the one thing delivered.
        assert_eq!(sessions.report(&token, &who, stop()), Ok(()));
        assert_eq!(reports.recv().await, Some(stop()));
        assert!(
            reports.try_recv().is_err(),
            "a refused report was delivered"
        );
        // And it goes with the call: closing it empties the store.
        sessions.close(&token);
        assert_eq!(sessions.live(), 0);
        assert_eq!(
            sessions.report(&token, &who, stop()),
            Err(ReportError::NoSuchSession)
        );
        // A session that is gone, or not live, is not narrowed.
        assert!(!sessions.restrict_to_stop(&token));
        let preparing_token = SessionToken::new("def456");
        let _preparing = preparing(&sessions, &preparing_token);
        assert!(!sessions.restrict_to_stop(&preparing_token));
    }

    #[tokio::test]
    async fn the_state_of_a_transfer_is_read_on_a_live_session_and_on_both_narrowed_ones_and_nothing_else_is()
     {
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let who = owner(&office, &assistant);
        let read = || {
            let (reply, _answer) = Reply::new();
            VoiceReport::ReadTransfer(TransferStateRequest { reply })
        };

        // Live: delivered. The positive control for every refusal below.
        let sessions = VoiceSessions::default();
        let token = SessionToken::new("abc123");
        let mut reports = sessions.open(token.clone(), &who, brief());
        assert_eq!(sessions.report(&token, &who, read()), Ok(()));
        assert!(matches!(
            reports.recv().await,
            Some(VoiceReport::ReadTransfer(_))
        ));

        // Narrowed to the recording's stop (a transfer that went through): still delivered, and so is the stop.
        assert!(sessions.restrict_to_stop(&token));
        assert_eq!(sessions.report(&token, &who, read()), Ok(()));
        assert!(matches!(
            reports.recv().await,
            Some(VoiceReport::ReadTransfer(_))
        ));

        // Narrowed to the read alone (a queue's failover): delivered, where a stop is the miss a closed session
        // gives, and so is everything else.
        let failed_over = SessionToken::new("def456");
        let mut failed_reports = sessions.open(failed_over.clone(), &who, brief());
        assert!(sessions.restrict_to_transfer_state(&failed_over));
        assert!(!sessions.restrict_to_transfer_state(&failed_over));
        assert_eq!(sessions.report(&failed_over, &who, read()), Ok(()));
        assert!(matches!(
            failed_reports.recv().await,
            Some(VoiceReport::ReadTransfer(_))
        ));
        let (stop_reply, _stopped) = Reply::new();
        for refused in [
            VoiceReport::StopRecording(StopRecordingRequest { reply: stop_reply }),
            VoiceReport::Finished,
            VoiceReport::Chose {
                option: "sales".to_owned(),
            },
        ] {
            assert_eq!(
                sessions.report(&failed_over, &who, refused),
                Err(ReportError::NoSuchSession)
            );
        }
        assert_eq!(
            sessions.brief(&failed_over, &who),
            Err(ReportError::NoSuchSession)
        );
        assert_eq!(
            sessions.destination_scope(&failed_over, &who),
            Err(ReportError::NoSuchSession)
        );
        assert_eq!(
            sessions.ready(&failed_over, &who, None, false, None),
            Err(ReportError::NoSuchSession)
        );
        assert!(failed_reports.try_recv().is_err());

        // Another bot's read, a consult's read and one on a session still being prepared are misses too.
        let (_, other) = tenants();
        assert_eq!(
            sessions.report(&failed_over, &owner(&other, &assistant), read()),
            Err(ReportError::WrongBot)
        );
        let preparing_token = SessionToken::new("0a0a0a");
        let _preparing = preparing(&sessions, &preparing_token);
        assert_eq!(
            sessions.report(&preparing_token, &who, read()),
            Err(ReportError::NotWaiting)
        );
        let consult = SessionToken::new("c0c0c0");
        let mut consult_brief = brief();
        consult_brief.kind = SessionKind::Consult;
        let _consult = sessions.open(consult.clone(), &who, consult_brief);
        assert_eq!(
            sessions.report(&consult, &who, read()),
            Err(ReportError::NotForThisSession)
        );

        // Both narrowings are the same sessions, so closing them drains the store.
        assert_eq!(sessions.live(), 4);
        for token in [&token, &failed_over, &preparing_token, &consult] {
            sessions.close(token);
        }
        assert_eq!(sessions.live(), 0);
        assert_eq!(
            sessions.report(&failed_over, &who, read()),
            Err(ReportError::NoSuchSession)
        );
    }

    #[tokio::test]
    async fn a_ready_callback_asking_to_record_carries_that_to_the_call() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let token = SessionToken::new("abc123");
        let mut reports = preparing(&sessions, &token);
        assert_eq!(
            sessions.ready(&token, &owner(&office, &assistant), None, true, None),
            Ok(Readied::First)
        );
        assert_eq!(
            reports.recv().await,
            Some(VoiceReport::Ready {
                connect: None,
                record: true,
                dial: None
            })
        );
    }

    /// A number reaches the call as it was given, with the reply the call's actor answers on, and leaves the
    /// session waiting: the actor may refuse it, after which the bot may post again. The ports it could leave
    /// by are only there to be asked about while the call is being prepared.
    #[tokio::test]
    async fn a_ready_callback_carries_a_number_to_dial_and_leaves_the_session_waiting() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let me = owner(&office, &assistant);
        let ports = DialPorts {
            dial: true,
            dial_record: false,
        };
        let token = SessionToken::new("abc123");
        let mut reports = sessions.open_preparing(token.clone(), &me, brief(), ports);
        assert_eq!(sessions.dial_ports(&token), Some(ports));
        let (reply, answered) = DialReply::new();
        let asked = DialAsked {
            number: "+15550142".to_owned(),
            reply,
        };
        assert_eq!(
            sessions.ready(&token, &me, None, false, Some(asked.clone())),
            Ok(Readied::Asked)
        );
        let Some(VoiceReport::Ready {
            connect: None,
            record: false,
            dial: Some(delivered),
        }) = reports.recv().await
        else {
            panic!("the number did not reach the call");
        };
        assert_eq!(
            delivered, asked,
            "the number and its reply reach the call as given"
        );
        delivered.reply.answer(DialAnswer::Refused {
            code: "outbound_flow_refuses",
            message: "not placed".to_owned(),
        });
        assert!(matches!(
            answered.await,
            Ok(DialAnswer::Refused {
                code: "outbound_flow_refuses",
                ..
            })
        ));

        // Still waiting: the bot's next word reaches the call, and a plain ready is the one that marks it.
        assert_eq!(
            sessions.ready(&token, &me, None, false, None),
            Ok(Readied::First)
        );
        assert!(matches!(
            reports.recv().await,
            Some(VoiceReport::Ready { dial: None, .. })
        ));
        assert_eq!(
            sessions.ready(&token, &me, None, false, None),
            Ok(Readied::Again)
        );
        assert!(reports.try_recv().is_err(), "a second event was sent");

        let live = SessionToken::new("live");
        let _live = sessions.open(live.clone(), &me, brief());
        assert_eq!(sessions.dial_ports(&live), None);
        sessions.close(&token);
        assert_eq!(sessions.dial_ports(&token), None);
    }

    #[tokio::test]
    async fn a_ready_callback_is_refused_for_a_live_session_another_bot_and_an_unknown_token() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, after_hours, _) = bots();
        let token = SessionToken::new("abc123");
        let _reports = preparing(&sessions, &token);
        // The control: the bot it was minted for is taken.
        assert_eq!(
            sessions.ready(&token, &owner(&office, &after_hours), None, false, None),
            Err(ReportError::WrongBot)
        );
        assert_eq!(
            sessions.ready(
                &SessionToken::new("nothing"),
                &owner(&office, &assistant),
                None,
                false,
                None
            ),
            Err(ReportError::NoSuchSession)
        );
        let live = SessionToken::new("live");
        let _live = sessions.open(live.clone(), &owner(&office, &assistant), brief());
        assert_eq!(
            sessions.ready(&live, &owner(&office, &assistant), None, false, None),
            Err(ReportError::NoSuchSession),
            "a session already serving a conversation is not one being prepared"
        );
        assert_eq!(
            sessions.ready(&token, &owner(&office, &assistant), None, false, None),
            Ok(Readied::First)
        );
    }

    #[tokio::test]
    async fn a_preparing_session_takes_no_report_until_it_goes_live_with_the_same_token() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let who = owner(&office, &assistant);
        let token = SessionToken::new("abc123");
        let mut reports = preparing(&sessions, &token);
        assert_eq!(
            sessions.report(&token, &who, VoiceReport::Finished),
            Err(ReportError::NotWaiting)
        );
        let filled = SessionBrief {
            external_ref: None,
            instructions: "Now say hello.".to_owned(),
            ..brief()
        };
        sessions
            .go_live(&token, &who, filled.clone())
            .expect("live");
        assert!(!sessions.is_preparing(&token));
        assert_eq!(sessions.brief(&token, &who).expect("brief"), filled);
        // The same channel the call's actor was already reading, so nothing has to be re-wired.
        sessions
            .report(&token, &who, VoiceReport::Finished)
            .expect("a live session takes reports");
        assert_eq!(reports.recv().await, Some(VoiceReport::Finished));
        // A second go-live is refused: the session is no longer being prepared.
        assert_eq!(
            sessions.go_live(&token, &who, filled),
            Err(ReportError::NotWaiting)
        );
    }

    #[test]
    fn a_closed_preparing_session_is_gone_for_brief_and_ready() {
        let sessions = VoiceSessions::default();
        let (office, _) = tenants();
        let (assistant, _, _) = bots();
        let who = owner(&office, &assistant);
        let token = SessionToken::new("abc123");
        let _reports = preparing(&sessions, &token);
        assert!(sessions.brief(&token, &who).is_ok());
        sessions.close(&token);
        assert!(sessions.brief(&token, &who).is_err());
        assert_eq!(
            sessions.ready(&token, &who, None, false, None),
            Err(ReportError::NoSuchSession)
        );
        assert_eq!(sessions.live(), 0);
    }
}
