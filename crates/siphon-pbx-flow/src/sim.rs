//! Runs a flow against a scripted caller on a logical clock.
//!
//! The simulator plays the backend's part: it takes the executor's commands, decides what the world
//! does in response (a prompt takes its length to play, a phone answers after a few seconds or is
//! busy, the caller presses 1 at 4.8 s), and feeds the resulting events back in time order. Nothing
//! reads the wall clock, so the same scenario always produces the same trace: that is what makes a
//! flow's test cases, and the editor's "what happens if" answers, trustworthy.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::directory::{Directory, ExtensionState};
use crate::distribution::{Candidate, Day, Ledger, choose};
use crate::executor::{
    CallExecutor, CallInfo, Command, DivertTo, Event, LoadedFlow, Outcome, TRANSFER_RING_MS,
    TimerId, TraceEntry, TransferLeg, TransferVerdict, VoiceBotVisit,
};
use crate::ids::{
    ExtensionId, FlowId, MailboxId, PromptId, QueueId, ScheduleId, ToggleId, TrunkId, VoiceBotId,
};
use crate::model::{Flow, PickUpFrom};
use crate::numbers::NumberPlan;
use crate::queue::{
    CallKey, FailoverReason, QueueAction, QueueAgent, QueueEngine, QueueSettings, QueueTimerId,
    count_scope,
};
use crate::schedule::{Schedule, ScheduleOverride};

/// How long the simulated beep before a voicemail recording lasts.
pub const BEEP_MS: u64 = 500;
/// How long a simulated call may last before the caller is assumed to give up.
pub const DEFAULT_MAX_CALL_MS: u64 = 60 * 60 * 1000;

/// Errors that stop a simulation from producing a result.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SimulationError {
    /// The flow plays a prompt the directory does not know, so its length is unknown.
    #[error("prompt {0} is not in the announcement library")]
    UnknownPrompt(PromptId),
    /// A time in the scenario is outside the representable range.
    #[error("a scenario time is out of range")]
    TimeOutOfRange,
    /// The executor was left waiting with nothing scheduled to wake it. A bug, never a flow problem.
    #[error("the call stalled: nothing left to happen and the flow has not finished")]
    Stalled,
}

/// What a phone does when it rings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhoneState {
    /// Registered and free. Rings; answers after `answer_after_ms` if that is set.
    Available,
    /// On another call.
    Busy,
    /// Not registered, or on do-not-disturb.
    Unavailable,
}

/// A simulated extension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phone {
    pub state: PhoneState,
    /// When an available phone picks up; `None` means it rings until the flow gives up.
    #[serde(default)]
    pub answer_after_ms: Option<u64>,
}

/// A key the caller presses, at a time counted from the start of the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyPress {
    pub at_ms: u64,
    pub key: char,
}

/// Everything the simulated world does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    /// When the call arrives.
    pub start: Timestamp,
    pub caller_number: String,
    #[serde(default)]
    pub caller_name: String,
    /// The caller withheld their identity (`Privacy: id`, an anonymous From), which an extension that rejects
    /// anonymous callers answers with `433 Anonymity Disallowed`.
    #[serde(default)]
    pub caller_withheld: bool,
    pub dialled_number: String,
    /// The far end has already answered when the flow starts: a call this PBX placed to a number that picked
    /// up, whose flow runs from then on. No block answers it again.
    #[serde(default)]
    pub answered_on_arrival: bool,
    #[serde(default)]
    pub keys: Vec<KeyPress>,
    /// Extensions not listed here cannot be reached.
    #[serde(default)]
    pub phones: BTreeMap<ExtensionId, Phone>,
    /// The trunk the call arrives over and the number it was placed to there, for a flow that reads them: a dial
    /// out set to try the inbound trunk first, or to present the called number. Nothing said means the call is
    /// a phone's, with no inbound leg.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbound: Option<crate::executor::InboundLeg>,
    /// When the caller gives up, counted from the start of the call.
    #[serde(default)]
    pub caller_hangs_up_at_ms: Option<u64>,
    /// The caller's voicemail recording ends up with nothing in it.
    ///
    /// Two things look like this on a real call and the flow has to tell them apart by how long the
    /// recording was open, so both are worth a scenario: a caller who hangs up on the beep and leaves
    /// nothing, and a media engine that wrote no audio for a caller who did speak. Set this with
    /// `caller_hangs_up_at_ms` just after the beep for the first, and leave the call running for the
    /// second.
    #[serde(default)]
    pub caller_leaves_no_message: bool,
    /// What the backend says when the flow asks for the call to be transcribed.
    ///
    /// `None` attaches it, which is the ordinary case. `Some(reason)` refuses with that reason, so a
    /// scenario can take the block's `failed` port — nothing configured to do it, a media engine that
    /// would not, a leg a bot has already taken over. Nothing here waits it out: for the timeout there
    /// is [`AttachmentAnswer::Never`].
    #[serde(default)]
    pub transcription: Option<AttachmentAnswer>,
    /// What the backend says when the flow asks for the call's audio to be streamed to a listener.
    ///
    /// `None` starts the copy, which is the ordinary case. `Some(Refused)` refuses with that reason, so a
    /// scenario can take the Listen step's `failed` port; for the deadline there is
    /// [`AttachmentAnswer::Never`].
    #[serde(default)]
    pub listening: Option<AttachmentAnswer>,
    /// What the backend says when the flow asks for the call to be translated.
    ///
    /// `None` says the organisation has a translator, which is the ordinary case. `Some(Refused)` says
    /// it has none, with that reason, so a scenario can take the Translate step's `failed` port; for the
    /// deadline there is [`AttachmentAnswer::Never`].
    #[serde(default)]
    pub translation: Option<AttachmentAnswer>,
    /// What the backend says when the flow asks for the call to be recorded.
    ///
    /// `None` starts it, which is the ordinary case. `Some(Refused)` refuses with that reason, so a
    /// scenario can take the Record step's `failed` port — the live reason being a media engine that
    /// cannot record two encrypted parties it relays without ever decoding. Nothing here waits it out:
    /// for the deadline there is [`AttachmentAnswer::Never`].
    #[serde(default)]
    pub recording: Option<AttachmentAnswer>,
    /// What the backend says when the flow asks for an override to be set.
    ///
    /// `None` writes it, which is the ordinary case. The other two take the block's `failed` port, by
    /// refusing and by never answering.
    #[serde(default)]
    pub override_writes: Option<OverrideAnswer>,
    /// What the backend says when the flow asks for the calling extension's call handling to change.
    ///
    /// `None` changes it, which is the ordinary case. The other two take the block's `failed` port, by
    /// refusing (an emergency number as a forward target, a call that is not from a phone of the
    /// organisation) and by never answering.
    #[serde(default)]
    pub call_handling_writes: Option<CallHandlingAnswer>,
    /// Which dynamic members are logged in to which queue. `None` takes the directory's logins.
    #[serde(default)]
    pub queue_logins: Option<BTreeMap<QueueId, BTreeSet<ExtensionId>>>,
    /// Which members are on a break from which queue. `None` takes the directory's breaks. A member on a break
    /// is offered no caller, and does not count as staffing the queue.
    #[serde(default)]
    pub queue_pauses: Option<BTreeMap<QueueId, BTreeSet<ExtensionId>>>,
    /// Extensions of the organisation that have a call ringing at them *now*, which a Pick up block
    /// could take over — longest-ringing first, which is the order group pickup chooses in.
    ///
    /// A list rather than a set, because the order is what group pickup's own rule is about, and an
    /// unordered scenario could not say which of two ringing calls `*8` must take.
    #[serde(default)]
    pub ringing_elsewhere: Vec<ExtensionId>,
    /// What happens when the flow tries to take one of those calls over. `None` takes it, which is the
    /// ordinary case; the other two take the block's `failed` port.
    ///
    /// Its own enum rather than [`AttachmentAnswer`], although the three cases are the same three, for
    /// the reason [`OverrideAnswer`] has one: a scenario reads as a description of the world, and
    /// answering a pickup with something called an attachment answer would describe the wrong thing.
    #[serde(default)]
    pub pickups: Option<PickUpAnswer>,
    /// What the carrier does with a call placed out through a trunk. Nothing said means the far end
    /// never picks up, the way an extension not in `phones` cannot be reached.
    #[serde(default)]
    pub outside: Option<OutsideAnswer>,
    /// Trunks at one of their call limits, at once or per second. A dial out none of whose trunks has room
    /// is placed through none of them and leaves by `no_route`, before the carrier is asked anything, the
    /// way the live adapter skips a trunk at its limit. A dial out with room on any trunk goes on to
    /// [`Scenario::outside`].
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub trunks_at_limit: BTreeSet<TrunkId>,
    /// What the voice bot does when a voice block hands it the caller. Nothing said means no bot
    /// answers at all, the way an extension not in `phones` cannot be reached.
    ///
    /// It answers for whichever bot the block resolved to, because a simulated world has one bot
    /// behaviour: *which* bot a block reaches is read off the command log, where
    /// [`crate::executor::Command::StartVoiceBot`] names it.
    #[serde(default)]
    pub bot: Option<BotAnswer>,
    /// What the voice bot does when a Prepare bot block tells it about the call. `None` is the ordinary
    /// case: it is ready at once. The other cases take the block's `unavailable` port, by refusing and by
    /// never saying anything.
    ///
    /// Separate from [`Scenario::bot`] because a bot is asked two different questions on one call, are
    /// you ready and then take this caller, and a world where it is quick to say yes to the first and
    /// silent to the second is one worth being able to describe.
    #[serde(default)]
    pub prepare: Option<PrepareAnswer>,
    /// Bots that cannot be reached: handed the call, they never take it, so a block that chose one from a
    /// pool tries the next, and a block that named one takes `unavailable`. A bot not listed here behaves
    /// as [`Scenario::bot`] and [`Scenario::prepare`] say.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unreachable_bots: BTreeSet<VoiceBotId>,
    /// Calls each voice bot already holds, in whichever flow or queue gave them to it: the count a queue
    /// judges a bot agent's maximum by. A bot not listed holds none beyond the queue's own.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bot_calls: BTreeMap<VoiceBotId, u32>,
    /// How long a voice bot agent takes to answer an offer, once its session starts. A bot listed in
    /// [`Scenario::unreachable_bots`] does not answer at all.
    #[serde(default)]
    pub bot_agent_answers_after_ms: u64,
    /// The organisation's time zone, which says what day a pool's calls are counted against. `None` is UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_zone: Option<String>,
    /// What the caller's own side does with a REFER a voice bot's transfer sends it. Nothing said means it
    /// refuses at once, which is what most of them do: carrying out a REFER is something a far side
    /// offers, not something every one does.
    #[serde(default)]
    pub refer: Option<ReferAnswer>,
    /// What the destination of a voice bot's warm transfer says, once its phone has answered the consult
    /// (whether it answers is the phone's or the carrier's, as for any ring). Nothing said means it never
    /// decides, so the consult's own deadline does.
    #[serde(default)]
    pub consult: Option<ConsultAnswer>,
    /// What the announcement endpoint a remote announcement block asks does. Nothing said means it does
    /// not answer, so the block takes its `unavailable` port, the way an extension not in `phones` cannot
    /// be reached. One behaviour for every endpoint, as for the bot: *which* endpoint a block asks is read
    /// off the command log, where [`crate::executor::Command::PlayRemote`] names it.
    #[serde(default)]
    pub remote_announcement: Option<RemoteAnnouncementAnswer>,
    /// The organisation's other flows, as they are live, which a go-to-flow block may hand the call to. A
    /// flow not listed here is one the block cannot have, so it takes `unavailable`, the way an extension
    /// not in `phones` cannot be reached. The simulation API fills this from the organisation's live flows.
    #[serde(default)]
    pub flows: BTreeMap<FlowId, ScenarioFlow>,
    #[serde(default = "default_max_call_ms")]
    pub max_call_ms: u64,
}

fn default_max_call_ms() -> u64 {
    DEFAULT_MAX_CALL_MS
}

/// A flow of the organisation that is live in the scenario's world, and which version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioFlow {
    /// The version that is live, which the trace names when a call is handed to it.
    pub version: i32,
    pub flow: Flow,
}

/// What an announcement endpoint does when a remote announcement block asks it for audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum RemoteAnnouncementAnswer {
    /// It answers with audio that plays for `duration_ms`, and the block takes `next` when it has.
    Plays { duration_ms: u64 },
    /// The audio cannot be had, for this reason: the endpoint is gone, its token will not open, it was
    /// refused, timed out, or answered with something that is not playable audio.
    Unavailable { reason: String },
}

/// What the backend does when the flow asks for something to be attached to the call's audio.
///
/// One enum for a transcript's tee and for a recording, because the question is the same one — did the
/// media engine take it, refuse it, or say nothing at all — and the two steps answer it with the same
/// three cases. Two enums would be the same three variants twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum AttachmentAnswer {
    /// It refuses, and this is the reason the flow shows.
    Refused { reason: String },
    /// Nothing answers at all, so the flow's own deadline is what ends the wait. A separate case from a
    /// refusal because a backend that has gone quiet is exactly what a deadline is for, and a scenario
    /// that only ever tested a prompt refusal would leave that deadline unproven.
    Never,
}

/// What the backend does when the flow asks for an override to be set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum OverrideAnswer {
    /// It refuses, and this is the reason the flow shows. A toggle deleted between the call starting
    /// and reaching the block, a database that cannot be written.
    Refused { reason: String },
    /// Nothing answers at all, so the flow's own deadline is what ends the wait. A separate case from a
    /// refusal for the same reason the transcription answer gives one: a backend that has gone quiet is
    /// exactly what [`crate::executor::OVERRIDE_SET_MS`] is for, and a scenario that only ever tested a
    /// refusal would leave that deadline unproven.
    Never,
}

/// What the voice bot says when it is told about a call so it can get ready.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "does", rename_all = "snake_case")]
pub enum PrepareAnswer {
    /// Says it is ready this long after it was told. Later than the block's wait reads as silence: the
    /// block has already left by `unavailable` and the late answer finds nobody waiting for it.
    ReadyAfter {
        after_ms: u64,
        /// The bot asks for the call to be recorded in its ready post.
        #[serde(default)]
        record: bool,
        /// The bot gives a number to dial instead of taking the call. Taken as given: a live call's bot is
        /// first refused a number that may not be dialled.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dial: Option<String>,
    },
    /// Will not take the call, or could not be reached, with the reason the flow shows.
    Refuses {
        #[serde(default)]
        reason: String,
    },
    /// Never says anything, so the block's own wait decides.
    Silent,
}

/// What the backend does when the flow asks for the calling extension's call handling to be changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum CallHandlingAnswer {
    /// It refuses, and this is the reason the flow shows.
    Refused { reason: String },
    /// Nothing answers at all, so [`crate::executor::CALL_HANDLING_MS`] is what ends the wait. A separate
    /// case from a refusal for the reason [`OverrideAnswer::Never`] gives.
    Never,
}

/// What the backend does when the flow tries to take a ringing call over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "snake_case")]
pub enum PickUpAnswer {
    /// There was a call and it could not be taken, and this is the reason the flow shows. The phones
    /// could not be stopped, the caller went away while the pickup was under way, or the picking phone
    /// may not take that call.
    Refused { reason: String },
    /// Nothing answers at all, so the flow's own deadline is what ends the wait. A separate case from a
    /// refusal for the same reason the override answer gives one: a backend that has gone quiet is
    /// exactly what [`crate::executor::PICK_UP_MS`] is for, and a scenario that only ever tested a
    /// refusal would leave that deadline unproven.
    Never,
}

/// A command the executor issued, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimedCommand {
    pub at: Timestamp,
    #[serde(flatten)]
    pub command: Command,
}

/// Something a queue engine did, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TimedQueueAction {
    pub at: Timestamp,
    pub queue: QueueId,
    #[serde(flatten)]
    pub action: QueueAction,
}

/// The result of a simulated call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Simulation {
    pub trace: Vec<TraceEntry>,
    pub outcome: Outcome,
    pub commands: Vec<TimedCommand>,
    pub queue_actions: Vec<TimedQueueAction>,
    pub ended_at: Timestamp,
    /// The voice bots the call was handed to, in order, with what each reported: what the live adapter
    /// writes on the call's record, read off the same executor.
    pub voice_bots: Vec<VoiceBotVisit>,
}

/// The one simulated caller's handle in any queue it joins.
const CALLER: CallKey = CallKey(1);

impl Simulation {
    /// The ids of the nodes the call entered, in order, one entry per visit.
    pub fn path(&self) -> Vec<&str> {
        self.trace
            .iter()
            .filter(|entry| matches!(entry.step, crate::executor::Step::Entered { .. }))
            .filter_map(|entry| entry.node.as_ref().map(|node| node.as_str()))
            .collect()
    }
}

/// Things scheduled to happen, each tagged with the generation it belongs to so a stopped prompt or
/// a cancelled ring cannot deliver a stale event.
#[derive(Debug, Clone)]
enum Pending {
    Key(char),
    PlaybackFinished {
        generation: u64,
    },
    RemoteAnnouncementUnavailable {
        generation: u64,
        reason: String,
    },
    /// The backend's answer to a request for another flow: loaded or not to be had, carrying the event
    /// already built.
    FlowSettled {
        event: Event,
    },
    RingAnswered {
        by: ExtensionId,
        generation: u64,
    },
    RingBusy {
        generation: u64,
    },
    RingUnavailable {
        generation: u64,
    },
    RingNoAnswer {
        generation: u64,
    },
    DialOutSettled {
        generation: u64,
        event: Event,
    },
    DivertSettled {
        generation: u64,
        event: Event,
    },
    ConsultSettled {
        generation: u64,
        event: Event,
    },
    BotReported {
        generation: u64,
        event: Event,
    },
    Timer(TimerId),
    RecordingFinished {
        generation: u64,
        started: Timestamp,
    },
    /// The backend's answer to a request to attach something to the call's audio — a transcript's tee
    /// or a recording — which is either taken or refused. One slot for both: it carries the event
    /// already built, so there is nothing per-kind left to decide when it is delivered.
    AttachmentSettled {
        event: Event,
    },
    /// The backend's answer to a request to set an override, written or refused.
    OverrideSettled {
        event: Event,
    },
    /// The backend's answer to a request to change the calling extension's call handling.
    CallHandlingSettled {
        event: Event,
    },
    /// The backend's answer to a request to take a ringing call over: taken, nothing ringing, or
    /// refused. One slot for all three, carrying the event already built.
    PickUpSettled {
        event: Event,
    },
    /// The bot's answer to being told about the call, carrying the event already built. Delivered
    /// whether or not the block is still waiting, because a bot that answers late is exactly what the
    /// executor has to ignore, and a simulator that quietly dropped it would not test that.
    PrepareSettled {
        event: Event,
    },
    CallerHangsUp,
    QueueOfferAnswered {
        queue: QueueId,
        by: QueueAgent,
        generation: u64,
    },
    QueueOfferFailed {
        queue: QueueId,
        generation: u64,
    },
    QueueTimer {
        queue: QueueId,
        timer: QueueTimerId,
    },
    QueueConnected {
        by: QueueAgent,
    },
    QueueFailover {
        reason: FailoverReason,
    },
}

/// Where an event goes: to the call's executor, or to the engine of a call queue.
enum Delivery {
    Call(Event),
    Queue(QueueId, QueueInput),
}

enum QueueInput {
    OfferAnswered(QueueAgent),
    OfferFailed,
    Timer(QueueTimerId),
}

/// What ringing a set of phones leads to.
enum RingOutcome {
    /// The quickest phone to answer does so after this long.
    Answered { after_ms: u64, by: ExtensionId },
    /// No phone can ring: `busy` if someone was there but on a call.
    NobodyRings { busy: bool },
    /// Phones ring but none will answer; whoever set a timeout decides.
    Ringing,
}

/// What offering a queue's call to a set of agents leads to.
enum OfferOutcome {
    /// The quickest agent to answer does so after this long.
    Answered { after_ms: u64, by: QueueAgent },
    /// Nobody can be reached.
    NobodyRings,
    /// Phones ring but none will answer; the queue's own ring time decides.
    Ringing,
}

/// What the far end of an outbound call does in this scenario.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "does", rename_all = "snake_case")]
pub enum OutsideAnswer {
    /// Picks up this long after the call is placed. Later than the ring timeout reads as no answer.
    Answers {
        after_ms: u64,
    },
    Busy,
    /// Refuses it, with the final response it gave. A scenario naming one is saying what the carrier
    /// answered, which is what an unconnected `rejected` port relays to the caller.
    Rejects {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<u16>,
    },
    NoAnswer,
    /// No trunk takes it: none is configured, or every one refuses it up front.
    NoRoute,
}

/// What the voice bot does with a call a voice block hands it.
///
/// `Reports` deliberately takes any string rather than a port: what a bot sends back is a word off a
/// network connection, so a scenario has to be able to say "it answered `finance`, which this menu does
/// not offer" and "it answered `SALES`" as easily as it says the happy path. Refusing anything but a
/// declared port here would make the one behaviour worth testing untestable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "does", rename_all = "snake_case")]
pub enum BotAnswer {
    /// Reports this option after this long.
    Reports { after_ms: u64, option: String },
    /// Talks to the caller and finishes without naming an option.
    Finishes { after_ms: u64 },
    /// Cannot serve the call: no endpoint, the socket would not open, or it reported a failure.
    Unavailable {
        #[serde(default)]
        reason: String,
    },
    /// Takes the call and never reports, so the block's own deadline decides.
    Silent,
    /// Asks for the caller to be transferred after this long, to `leg` (already authorised: what the
    /// backend's check let through), naming the destination `to` for the record. If the transfer does not
    /// happen, the bot carries on as `then` says, from the moment its verdict arrives; with nothing said it
    /// says nothing more and the block's deadline decides.
    Transfers {
        after_ms: u64,
        to: String,
        leg: TransferLeg,
        #[serde(default)]
        then: Option<Box<BotAnswer>>,
    },
}

/// What the destination of a warm transfer's consult says, this long after it answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "does", rename_all = "snake_case")]
pub enum ConsultAnswer {
    /// Takes the call.
    Accepts { after_ms: u64 },
    /// Will not take it.
    Declines { after_ms: u64 },
    /// Hangs up without saying.
    HangsUp { after_ms: u64 },
    /// Never says anything, so the consult's own deadline decides.
    Never,
}

/// What the caller's own side does with a REFER.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "does", rename_all = "snake_case")]
pub enum ReferAnswer {
    /// Carries the transfer out, and says so this long after the REFER.
    Completes { after_ms: u64 },
    /// Refuses the REFER outright.
    Refuses,
    /// Never says anything, so the transfer's own deadline decides.
    Never,
}

struct World<'scenario> {
    scenario: &'scenario Scenario,
    /// The pools' counters, which outlive one call so a split can be tested over several of them.
    ledger: &'scenario mut Ledger,
    /// The place a pool's choice holds for this call, until the call lets go of it.
    held: Option<HeldPlace>,
    pending: BTreeMap<(Timestamp, u64), Pending>,
    sequence: u64,
    playback: u64,
    ring: u64,
    dial_out: u64,
    divert: u64,
    /// The consult under way, bumped when it is hung up so whatever it had scheduled is dropped.
    consult: u64,
    bot: u64,
    /// The deadline of the voice block now running, for a bot that carries on after a transfer.
    bot_timeout_ms: u64,
    /// What the bot does if the transfer it asked for does not happen.
    bot_after_transfer: Option<BotAnswer>,
    offer: u64,
    recording: u64,
    recording_started: Option<Timestamp>,
    cancelled_timers: BTreeSet<TimerId>,
    call_queues: BTreeMap<QueueId, QueueEngine>,
    cancelled_queue_timers: BTreeSet<(QueueId, QueueTimerId)>,
    waiting_in: Option<QueueId>,
    queue_log: Vec<TimedQueueAction>,
    /// Where the overrides this simulation has written stand, over the directory's own positions.
    ///
    /// Kept so a flip is a flip: a flow that sets the same toggle twice must report the two states it
    /// actually passed through, and reading the directory each time would report the first one twice.
    /// Note that nothing here feeds back into the directory the executor reads, and that is faithful
    /// rather than a shortcut — the live directory is a snapshot taken when the call started, so an
    /// Override block *later in the same call* reads the position the toggle had when the call began.
    overrides: BTreeMap<ToggleId, bool>,
    /// The calls still ringing elsewhere in the organisation, longest-ringing first.
    ///
    /// Kept and taken from rather than read off the scenario each time, because a call that has been
    /// picked up is not ringing any more: a flow that picks up twice must find nothing the second time,
    /// which is the property that stops two pickups being joined to one caller.
    ringing_elsewhere: Vec<ExtensionId>,
}

/// The place on a pool's bot this call holds.
struct HeldPlace {
    pool: String,
    bot: VoiceBotId,
    /// Whether the bot has taken the call, which is when the day's count goes up and not before.
    taken: bool,
}

impl<'scenario> World<'scenario> {
    /// The day a pool's counters are kept for, in the organisation's zone.
    fn day(&self, at: Timestamp) -> Day {
        Day::of(at, self.scenario.time_zone.as_deref().unwrap_or("UTC"))
    }

    /// Let go of the place the call holds on a pool's bot, if it holds one.
    fn let_go(&mut self) {
        if let Some(held) = self.held.take() {
            self.ledger.vacate(held.bot.as_str());
        }
    }

    /// The held bot takes the call: the day's count goes up, once.
    fn taken_by(&mut self, now: Timestamp, bot: &VoiceBotId) {
        let day = self.day(now);
        if let Some(held) = self.held.as_mut()
            && &held.bot == bot
            && !held.taken
        {
            held.taken = true;
            self.ledger.take(&held.pool, bot.as_str(), &day);
        }
    }

    /// What a pool's choice comes to, by the same rule the live adapter applies.
    fn choose_pool_bot(
        &mut self,
        now: Timestamp,
        pool: &crate::model::BotPool,
        excluded: &[VoiceBotId],
    ) -> Event {
        self.let_go();
        let identity = pool.identity();
        let day = self.day(now);
        let candidates: Vec<Candidate> = pool
            .members
            .iter()
            .map(|member| {
                let standing = self.ledger.standing(&identity, member.bot.as_str(), &day);
                Candidate {
                    weight: member.weight,
                    taken: standing.taken,
                    active: standing.active,
                    eligible: !excluded.contains(&member.bot)
                        && member
                            .max_concurrent
                            .is_none_or(|most| standing.active < most),
                }
            })
            .collect();
        match choose(pool.rule, &candidates).and_then(|index| pool.members.get(index)) {
            Some(member) => {
                self.ledger.occupy(member.bot.as_str());
                self.held = Some(HeldPlace {
                    pool: identity,
                    bot: member.bot.clone(),
                    taken: false,
                });
                Event::PoolBotChosen {
                    bot: member.bot.clone(),
                }
            }
            None => Event::PoolBotUnavailable {
                reason: "every bot of the pool is at its maximum or has already been tried"
                    .to_owned(),
            },
        }
    }
    fn at(&self, offset_ms: u64) -> Result<Timestamp, SimulationError> {
        offset(self.scenario.start, offset_ms)
    }

    fn schedule(&mut self, at: Timestamp, pending: Pending) {
        self.sequence += 1;
        self.pending.insert((at, self.sequence), pending);
    }

    /// What the bot does from `now`, given a block deadline of `timeout_ms`: schedule its report, or
    /// nothing at all for a bot that stays silent.
    fn bot_does(
        &mut self,
        now: Timestamp,
        answer: Option<&BotAnswer>,
        timeout_ms: u64,
    ) -> Result<(), SimulationError> {
        let generation = self.bot;
        let (after_ms, event) = match answer {
            None => (
                0,
                Event::VoiceUnavailable {
                    reason: "the voice bot could not be reached".to_owned(),
                },
            ),
            Some(BotAnswer::Unavailable { reason }) => (
                0,
                Event::VoiceUnavailable {
                    reason: if reason.is_empty() {
                        "the voice bot could not be reached".to_owned()
                    } else {
                        reason.clone()
                    },
                },
            ),
            // A report later than the block's deadline never lands: the executor's own timer has
            // already taken the unavailable port, and its CancelTimer bumped nothing here, so the
            // generation check is what drops it.
            Some(BotAnswer::Reports { after_ms, option }) if *after_ms <= timeout_ms => (
                *after_ms,
                Event::VoiceChose {
                    option: option.clone(),
                },
            ),
            Some(BotAnswer::Finishes { after_ms }) if *after_ms <= timeout_ms => {
                (*after_ms, Event::VoiceFinished)
            }
            Some(BotAnswer::Transfers {
                after_ms,
                to,
                leg,
                then,
            }) if *after_ms <= timeout_ms => {
                self.bot_after_transfer = then.as_deref().cloned();
                (
                    *after_ms,
                    Event::VoiceTransferRequested {
                        to: to.clone(),
                        leg: leg.clone(),
                        timeout_ms: TRANSFER_RING_MS,
                    },
                )
            }
            // Silent, or a report that would land past the deadline: let the block's own timer
            // decide, exactly as a ring that nobody answers does.
            Some(
                BotAnswer::Silent
                | BotAnswer::Reports { .. }
                | BotAnswer::Finishes { .. }
                | BotAnswer::Transfers { .. },
            ) => return Ok(()),
        };
        self.schedule(
            offset(now, after_ms)?,
            Pending::BotReported { generation, event },
        );
        Ok(())
    }

    /// What a warm transfer's consult comes to: its leg rings as any ring or call out does, and once it is
    /// answered the destination says what [`Scenario::consult`] says it does.
    fn consult_settles(
        &mut self,
        now: Timestamp,
        target: &crate::executor::ConsultTarget,
        timeout_ms: u64,
    ) -> Result<(), SimulationError> {
        self.consult += 1;
        let generation = self.consult;
        let failed = |verdict: TransferVerdict, reason: &str| Event::ConsultFailed {
            verdict,
            reason: reason.to_owned(),
        };
        let answered_after = match target {
            crate::executor::ConsultTarget::Extension { extension } => {
                match self.ring_outcome(std::slice::from_ref(extension)) {
                    RingOutcome::Answered { after_ms, .. } if after_ms <= timeout_ms => {
                        Ok(after_ms)
                    }
                    RingOutcome::NobodyRings { busy: true } => {
                        Err((0, failed(TransferVerdict::Busy, "the destination is busy")))
                    }
                    RingOutcome::NobodyRings { busy: false } => Err((
                        0,
                        failed(
                            TransferVerdict::Failed,
                            "no phone at the destination could be reached",
                        ),
                    )),
                    RingOutcome::Answered { .. } | RingOutcome::Ringing => Err((
                        timeout_ms,
                        failed(
                            TransferVerdict::NoAnswer,
                            "nobody answered at the destination",
                        ),
                    )),
                }
            }
            crate::executor::ConsultTarget::Number { .. } => match self.scenario.outside {
                Some(OutsideAnswer::Answers { after_ms }) if after_ms <= timeout_ms => Ok(after_ms),
                None | Some(OutsideAnswer::Answers { .. }) | Some(OutsideAnswer::NoAnswer) => {
                    Err((
                        timeout_ms,
                        failed(TransferVerdict::NoAnswer, "nobody answered the number"),
                    ))
                }
                Some(OutsideAnswer::Busy) => {
                    Err((0, failed(TransferVerdict::Busy, "the number is busy")))
                }
                Some(OutsideAnswer::Rejects { .. }) | Some(OutsideAnswer::NoRoute) => Err((
                    0,
                    failed(TransferVerdict::Failed, "the number could not be reached"),
                )),
            },
        };
        let answered_after = match answered_after {
            Ok(after_ms) => after_ms,
            Err((after_ms, event)) => {
                self.schedule(
                    offset(now, after_ms)?,
                    Pending::ConsultSettled { generation, event },
                );
                return Ok(());
            }
        };
        let answered = offset(now, answered_after)?;
        self.schedule(
            answered,
            Pending::ConsultSettled {
                generation,
                event: Event::ConsultAnswered,
            },
        );
        let (after_ms, event) = match self.scenario.consult {
            None | Some(ConsultAnswer::Never) => return Ok(()),
            Some(ConsultAnswer::Accepts { after_ms }) => (after_ms, Event::ConsultAccepted),
            Some(ConsultAnswer::Declines { after_ms }) => (
                after_ms,
                failed(
                    TransferVerdict::Declined,
                    "the destination will not take the call",
                ),
            ),
            Some(ConsultAnswer::HangsUp { after_ms }) => (
                after_ms,
                failed(
                    TransferVerdict::Failed,
                    "the destination hung up before saying whether it takes the call",
                ),
            ),
        };
        self.schedule(
            offset(answered, after_ms)?,
            Pending::ConsultSettled { generation, event },
        );
        Ok(())
    }

    /// What the carrier does with a call placed out, ringing for at most `timeout_ms`.
    fn dial_out_settles(&mut self, now: Timestamp, timeout_ms: u64) -> Result<(), SimulationError> {
        self.dial_out += 1;
        let generation = self.dial_out;
        let (after_ms, event) = match self.scenario.outside {
            // Nothing said about the carrier: the far end simply never picks up, and the backend gives
            // up at the timeout it was given.
            None => (timeout_ms, Event::DialOutNoAnswer),
            Some(OutsideAnswer::Answers { after_ms }) if after_ms <= timeout_ms => {
                (after_ms, Event::DialOutAnswered)
            }
            Some(OutsideAnswer::Answers { .. }) | Some(OutsideAnswer::NoAnswer) => {
                (timeout_ms, Event::DialOutNoAnswer)
            }
            Some(OutsideAnswer::Busy) => (0, Event::DialOutBusy),
            Some(OutsideAnswer::Rejects { code }) => (0, Event::DialOutRejected { code }),
            Some(OutsideAnswer::NoRoute) => (0, Event::DialOutNoRoute),
        };
        self.schedule(
            offset(now, after_ms)?,
            Pending::DialOutSettled { generation, event },
        );
        Ok(())
    }

    #[allow(clippy::too_many_lines)] // one match arm per engine command, the simulator twin of the live adapter
    fn apply(
        &mut self,
        now: Timestamp,
        commands: &[Command],
        directory: &dyn Directory,
    ) -> Result<(), SimulationError> {
        for command in commands {
            match command {
                Command::Answer | Command::Hangup { .. } => {}
                Command::CancelRing => self.ring += 1,
                Command::Play { prompt } => {
                    let duration = directory
                        .prompt_duration_ms(prompt)
                        .ok_or_else(|| SimulationError::UnknownPrompt(prompt.clone()))?;
                    self.playback += 1;
                    let generation = self.playback;
                    self.schedule(
                        offset(now, duration)?,
                        Pending::PlaybackFinished { generation },
                    );
                }
                Command::PlayRemote { .. } => {
                    self.playback += 1;
                    let generation = self.playback;
                    match &self.scenario.remote_announcement {
                        Some(RemoteAnnouncementAnswer::Plays { duration_ms }) => self.schedule(
                            offset(now, *duration_ms)?,
                            Pending::PlaybackFinished { generation },
                        ),
                        Some(RemoteAnnouncementAnswer::Unavailable { reason }) => {
                            let reason = reason.clone();
                            self.schedule(
                                now,
                                Pending::RemoteAnnouncementUnavailable { generation, reason },
                            );
                        }
                        None => self.schedule(
                            now,
                            Pending::RemoteAnnouncementUnavailable {
                                generation,
                                reason: "the endpoint did not answer".to_owned(),
                            },
                        ),
                    }
                }
                Command::GoToFlow { flow } => {
                    let event = match self.scenario.flows.get(flow) {
                        Some(live) => Event::FlowLoaded {
                            flow: flow.clone(),
                            version: live.version,
                            document: LoadedFlow(Arc::new(live.flow.clone())),
                        },
                        None => Event::FlowUnavailable {
                            reason: format!("flow {flow} is not live"),
                        },
                    };
                    self.schedule(now, Pending::FlowSettled { event });
                }
                Command::PlayTone { .. } => {
                    self.playback += 1;
                    let generation = self.playback;
                    self.schedule(
                        offset(now, BEEP_MS)?,
                        Pending::PlaybackFinished { generation },
                    );
                }
                Command::StopPlayback => self.playback += 1,
                Command::Ring {
                    targets,
                    timeout_ms,
                } => self.ring_targets(now, targets, *timeout_ms)?,
                // A WhatsApp user is "outside" the organisation as a carrier's callee is: the scenario's
                // `outside` answer decides how the call ends.
                Command::DialOut { trunks, .. }
                    if !trunks.is_empty()
                        && trunks
                            .iter()
                            .all(|trunk| self.scenario.trunks_at_limit.contains(trunk)) =>
                {
                    self.dial_out += 1;
                    let generation = self.dial_out;
                    self.schedule(
                        now,
                        Pending::DialOutSettled {
                            generation,
                            event: Event::DialOutNoRoute,
                        },
                    );
                }
                Command::DialOut { timeout_ms, .. } => self.dial_out_settles(now, *timeout_ms)?,
                // The live resolver refuses a business number that cannot place calls before anything is
                // placed, and the call takes the route's own port; the simulator answers the same way.
                Command::DialWhatsApp {
                    business_number,
                    timeout_ms,
                    ..
                } => {
                    if directory.whatsapp_number_places_calls(business_number) {
                        self.dial_out_settles(now, *timeout_ms)?
                    } else {
                        self.dial_out += 1;
                        let generation = self.dial_out;
                        self.schedule(
                            now,
                            Pending::DialOutSettled {
                                generation,
                                event: Event::DialOutNoRoute,
                            },
                        );
                    }
                }
                Command::Divert {
                    target, timeout_ms, ..
                } => {
                    self.divert += 1;
                    let generation = self.divert;
                    // The same world, read through whichever door the divert went out of: an extension
                    // is one of the scenario's phones, a number outside is whatever the carrier does.
                    // Written this way so a test case says what it means — "204 is busy" — rather than
                    // having to know which of two mechanisms a divert happens to use.
                    let (after_ms, event) = match target {
                        DivertTo::Extension { extension } => {
                            match self.ring_outcome(std::slice::from_ref(extension)) {
                                RingOutcome::Answered { after_ms, .. }
                                    if after_ms <= *timeout_ms =>
                                {
                                    (after_ms, Event::DivertAnswered)
                                }
                                RingOutcome::NobodyRings { busy: true } => (0, Event::DivertBusy),
                                RingOutcome::NobodyRings { busy: false } => {
                                    (0, Event::DivertUnavailable)
                                }
                                RingOutcome::Answered { .. } | RingOutcome::Ringing => {
                                    (*timeout_ms, Event::DivertNoAnswer)
                                }
                            }
                        }
                        DivertTo::Number { .. } => match self.scenario.outside {
                            None => (*timeout_ms, Event::DivertNoAnswer),
                            Some(OutsideAnswer::Answers { after_ms })
                                if after_ms <= *timeout_ms =>
                            {
                                (after_ms, Event::DivertAnswered)
                            }
                            Some(OutsideAnswer::Answers { .. }) | Some(OutsideAnswer::NoAnswer) => {
                                (*timeout_ms, Event::DivertNoAnswer)
                            }
                            Some(OutsideAnswer::Busy) => (0, Event::DivertBusy),
                            // A carrier's refusal and a trunk that would not take it are the one
                            // outcome for a divert: the forwarding did not work.
                            Some(OutsideAnswer::Rejects { .. }) | Some(OutsideAnswer::NoRoute) => {
                                (0, Event::DivertUnavailable)
                            }
                        },
                    };
                    self.schedule(
                        offset(now, after_ms)?,
                        Pending::DivertSettled { generation, event },
                    );
                }
                Command::ChoosePoolBot { pool, excluded } => {
                    let event = self.choose_pool_bot(now, pool, excluded);
                    self.schedule(now, Pending::PrepareSettled { event });
                }
                Command::PrepareVoiceBot { bot, .. }
                    if self.scenario.unreachable_bots.contains(bot) =>
                {
                    self.schedule(
                        now,
                        Pending::PrepareSettled {
                            event: Event::VoiceBotNotPrepared {
                                reason: "the voice bot could not be reached".to_owned(),
                            },
                        },
                    );
                }
                Command::PrepareVoiceBot { bot, .. } => match &self.scenario.prepare {
                    None => {
                        self.taken_by(now, bot);
                        self.schedule(
                            now,
                            Pending::PrepareSettled {
                                event: Event::VoiceBotReady {
                                    record: false,
                                    dial: None,
                                },
                            },
                        );
                    }
                    Some(PrepareAnswer::ReadyAfter {
                        after_ms,
                        record,
                        dial,
                    }) => {
                        // A bot that gives a number does not take the call.
                        if dial.is_none() {
                            self.taken_by(now, bot);
                        }
                        self.schedule(
                            offset(now, *after_ms)?,
                            Pending::PrepareSettled {
                                event: Event::VoiceBotReady {
                                    record: *record,
                                    dial: dial.clone(),
                                },
                            },
                        );
                    }
                    Some(PrepareAnswer::Refuses { reason }) => self.schedule(
                        now,
                        Pending::PrepareSettled {
                            event: Event::VoiceBotNotPrepared {
                                reason: if reason.is_empty() {
                                    "the bot refused the call".to_owned()
                                } else {
                                    reason.clone()
                                },
                            },
                        },
                    ),
                    Some(PrepareAnswer::Silent) => {}
                },
                // The prepared session is closed. Nothing in the simulated world holds one open, so
                // there is nothing to undo; the command log is where a test reads that it was issued.
                Command::ReleasePreparedVoiceBot => self.let_go(),
                Command::StartVoiceBot {
                    bot, timeout_ms, ..
                } => {
                    self.bot += 1;
                    self.bot_timeout_ms = *timeout_ms;
                    // A bot that cannot be reached never takes the call, and says so at once.
                    if self.scenario.unreachable_bots.contains(bot) {
                        let generation = self.bot;
                        self.schedule(
                            now,
                            Pending::BotReported {
                                generation,
                                event: Event::VoiceBotNotConnected {
                                    reason: "the voice bot could not be reached".to_owned(),
                                },
                            },
                        );
                        continue;
                    }
                    self.taken_by(now, bot);
                    // Nothing said about a bot is a bot that cannot be reached: the block takes its
                    // unavailable port at once rather than waiting out its whole deadline, which is
                    // what the live adapter does when the socket will not open.
                    //
                    // **Note what this is no longer.** An organisation with no bot at all never gets
                    // here: the executor resolves which bot before it asks for one, and a call it
                    // cannot resolve takes the unavailable port itself. So a scenario that wants that
                    // case leaves the bot out of the *directory*, not out of the scenario.
                    let answer = self.scenario.bot.clone();
                    self.bot_does(now, answer.as_ref(), *timeout_ms)?;
                }
                Command::RingBesideTheBot {
                    targets,
                    timeout_ms,
                } => self.ring_targets(now, targets, *timeout_ms)?,
                Command::DialOutBesideTheBot { timeout_ms, .. } => {
                    self.dial_out_settles(now, *timeout_ms)?;
                }
                Command::Refer { .. } => {
                    let (after_ms, event) = match self.scenario.refer {
                        None | Some(ReferAnswer::Refuses) => (
                            0,
                            Event::ReferFailed {
                                verdict: TransferVerdict::Refused,
                                reason: "the caller's side refused the transfer".to_owned(),
                            },
                        ),
                        Some(ReferAnswer::Completes { after_ms }) => {
                            (after_ms, Event::ReferCompleted)
                        }
                        Some(ReferAnswer::Never) => continue,
                    };
                    let generation = self.bot;
                    self.schedule(
                        offset(now, after_ms)?,
                        Pending::BotReported { generation, event },
                    );
                }
                // A transfer that did not happen leaves the caller with the bot, which carries on as the
                // scenario says it does after one. A caller waiting in a queue is not with the bot yet (`Queued`),
                // and one the queue failed over has left it for good (`Failover`): neither lets the bot carry on.
                // A breakout gives the caller back, so it does.
                Command::AnswerTransfer { verdict, .. } => {
                    if !matches!(
                        verdict,
                        TransferVerdict::Completed
                            | TransferVerdict::Queued
                            | TransferVerdict::Failover
                    ) && let Some(then) = self.bot_after_transfer.take()
                    {
                        let timeout_ms = self.bot_timeout_ms;
                        self.bot_does(now, Some(&then), timeout_ms)?;
                    }
                }
                // The bot is told to stop; nothing in the simulated world waits on it, and a report
                // already scheduled is dropped by the generation bump.
                Command::StopVoiceBot => {
                    self.bot += 1;
                    self.let_go();
                }
                // Music loops until it is stopped, so it schedules nothing; it is in the command log, which
                // is where a test reads that the caller was held with it.
                Command::PlayOnHold { .. } | Command::PlayToneOnHold { .. } => {}
                Command::PlaceConsult {
                    target, timeout_ms, ..
                } => self.consult_settles(now, target, *timeout_ms)?,
                // Joined at once: the simulated world has no media to refuse a bridge with.
                Command::ConnectConsult => {
                    let generation = self.consult;
                    self.schedule(
                        now,
                        Pending::ConsultSettled {
                            generation,
                            event: Event::ConsultConnected,
                        },
                    );
                }
                Command::HangUpConsult => self.consult += 1,
                // The same bot on the same session: whatever it does next is what the scenario says it does
                // after a transfer that did not happen, scheduled by the verdict that follows.
                Command::ReattachVoiceBot { .. } => {}
                // Nothing in the simulated world holds the caller's audio, so there is nothing to take
                // back. It is in the command log all the same, which is where a test reads it: a
                // hand-back the flow should have asked for and did not is invisible on a live call until
                // the prompt after it plays to nobody.
                Command::DetachVoiceBot => {}
                Command::Record { max_secs, .. } => {
                    self.recording += 1;
                    let generation = self.recording;
                    self.recording_started = Some(now);
                    let end = offset(now, u64::from(*max_secs) * 1000)?;
                    self.schedule(
                        end,
                        Pending::RecordingFinished {
                            generation,
                            started: now,
                        },
                    );
                }
                Command::StopRecording => {
                    if let Some(started) = self.recording_started {
                        self.recording += 1;
                        let generation = self.recording;
                        self.schedule(
                            now,
                            Pending::RecordingFinished {
                                generation,
                                started,
                            },
                        );
                    }
                }
                Command::StartTimer { timer, after_ms } => {
                    self.schedule(offset(now, *after_ms)?, Pending::Timer(*timer));
                }
                Command::CancelTimer { timer } => {
                    self.cancelled_timers.insert(*timer);
                }
                // A control verb and no media: the answer comes back in the same instant rather than
                // after a duration, so nothing about the call's timing moves. `Never` schedules nothing
                // at all, which is what leaves the flow's own deadline to end the wait.
                Command::StartTranscription { .. } => match &self.scenario.transcription {
                    None => self.schedule(
                        now,
                        Pending::AttachmentSettled {
                            event: Event::TranscriptionStarted,
                        },
                    ),
                    Some(AttachmentAnswer::Refused { reason }) => {
                        self.schedule(
                            now,
                            Pending::AttachmentSettled {
                                event: Event::TranscriptionUnavailable {
                                    reason: reason.clone(),
                                },
                            },
                        );
                    }
                    Some(AttachmentAnswer::Never) => {}
                },
                Command::StartListening { .. } => match &self.scenario.listening {
                    None => self.schedule(
                        now,
                        Pending::AttachmentSettled {
                            event: Event::ListeningStarted,
                        },
                    ),
                    Some(AttachmentAnswer::Refused { reason }) => {
                        self.schedule(
                            now,
                            Pending::AttachmentSettled {
                                event: Event::ListeningUnavailable {
                                    reason: reason.clone(),
                                },
                            },
                        );
                    }
                    Some(AttachmentAnswer::Never) => {}
                },
                Command::StartTranslation { .. } => match &self.scenario.translation {
                    None => self.schedule(
                        now,
                        Pending::AttachmentSettled {
                            event: Event::TranslationStarted,
                        },
                    ),
                    Some(AttachmentAnswer::Refused { reason }) => {
                        self.schedule(
                            now,
                            Pending::AttachmentSettled {
                                event: Event::TranslationUnavailable {
                                    reason: reason.clone(),
                                },
                            },
                        );
                    }
                    Some(AttachmentAnswer::Never) => {}
                },
                Command::SetOverride { toggle, state } => {
                    match &self.scenario.override_writes {
                        None => {
                            // What it is now, over what this simulation has already written, so two
                            // flips in one call report two different states.
                            let current = self
                                .overrides
                                .get(toggle)
                                .copied()
                                .unwrap_or_else(|| directory.toggle_on(toggle));
                            let on = state.applied_to(current);
                            self.overrides.insert(toggle.clone(), on);
                            self.schedule(
                                now,
                                Pending::OverrideSettled {
                                    event: Event::OverrideSet { on },
                                },
                            );
                        }
                        Some(OverrideAnswer::Refused { reason }) => self.schedule(
                            now,
                            Pending::OverrideSettled {
                                event: Event::CommandFailed {
                                    reason: reason.clone(),
                                },
                            },
                        ),
                        Some(OverrideAnswer::Never) => {}
                    }
                }
                Command::ChangeCallHandling { change } => match &self.scenario.call_handling_writes
                {
                    None => self.schedule(
                        now,
                        Pending::CallHandlingSettled {
                            event: Event::CallHandlingChanged {
                                now: change.describe(),
                            },
                        },
                    ),
                    Some(CallHandlingAnswer::Refused { reason }) => self.schedule(
                        now,
                        Pending::CallHandlingSettled {
                            event: Event::CommandFailed {
                                reason: reason.clone(),
                            },
                        },
                    ),
                    Some(CallHandlingAnswer::Never) => {}
                },
                // Which call `*8` takes is the whole of what this block decides, so the choice is made
                // here rather than being something the scenario answers: the scenario says what is
                // ringing and in what order, and this applies group pickup's rule to it. The answer
                // below is only about whether taking it works.
                Command::PickUpACall { from } => {
                    let chosen = match from {
                        PickUpFrom::AnyExtension => self.ringing_elsewhere.first().cloned(),
                        PickUpFrom::Extension { extension } => self
                            .ringing_elsewhere
                            .iter()
                            .find(|ringing| *ringing == extension)
                            .cloned(),
                    };
                    let event = match (chosen, &self.scenario.pickups) {
                        // Nothing ringing beats every answer below it: a backend that would have
                        // refused is never asked, because there was nothing to ask it about.
                        (None, _) => Some(Event::NothingToPickUp),
                        (Some(from), None) => {
                            self.ringing_elsewhere.retain(|ringing| ringing != &from);
                            Some(Event::CallPickedUp { from })
                        }
                        (Some(_), Some(PickUpAnswer::Refused { reason })) => {
                            Some(Event::CommandFailed {
                                reason: reason.clone(),
                            })
                        }
                        (Some(_), Some(PickUpAnswer::Never)) => None,
                    };
                    if let Some(event) = event {
                        self.schedule(now, Pending::PickUpSettled { event });
                    }
                }
                // The same shape as a transcript's, and for the same reason: a control verb with no
                // media behind it answers in the same instant, so nothing about the call's timing moves.
                Command::StartCallRecording { .. } => match &self.scenario.recording {
                    None => self.schedule(
                        now,
                        Pending::AttachmentSettled {
                            event: Event::CallRecordingStarted,
                        },
                    ),
                    Some(AttachmentAnswer::Refused { reason }) => {
                        self.schedule(
                            now,
                            Pending::AttachmentSettled {
                                event: Event::CallRecordingUnavailable {
                                    reason: reason.clone(),
                                },
                            },
                        );
                    }
                    Some(AttachmentAnswer::Never) => {}
                },
                Command::JoinQueue { queue } => {
                    let Some(settings) = directory.queue(queue).cloned() else {
                        continue;
                    };
                    let engine = self
                        .call_queues
                        .entry(queue.clone())
                        .or_insert_with(|| QueueEngine::new(queue.clone(), settings));
                    let actions = engine.join(CALLER, now, directory);
                    self.waiting_in = Some(queue.clone());
                    self.apply_queue(now, queue, actions)?;
                }
                Command::LeaveQueue => {
                    if let Some(queue) = self.waiting_in.take()
                        && let Some(engine) = self.call_queues.get_mut(&queue)
                    {
                        let actions = engine.leave(CALLER, now, directory);
                        self.apply_queue(now, &queue, actions)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Carry out what a queue engine asked for: ring its agents, connect or divert the caller, time
    /// things. Hold music and announcements are only logged; nothing waits on them.
    fn apply_queue(
        &mut self,
        now: Timestamp,
        queue: &QueueId,
        actions: Vec<QueueAction>,
    ) -> Result<(), SimulationError> {
        for action in actions {
            match &action {
                QueueAction::StartHoldMusic { .. } | QueueAction::Announce { .. } => {}
                QueueAction::Offer { agents, .. } => {
                    self.offer += 1;
                    let generation = self.offer;
                    match self.offer_outcome(agents) {
                        OfferOutcome::Answered { after_ms, by } => self.schedule(
                            offset(now, after_ms)?,
                            Pending::QueueOfferAnswered {
                                queue: queue.clone(),
                                by,
                                generation,
                            },
                        ),
                        OfferOutcome::NobodyRings => self.schedule(
                            now,
                            Pending::QueueOfferFailed {
                                queue: queue.clone(),
                                generation,
                            },
                        ),
                        OfferOutcome::Ringing => {}
                    }
                }
                QueueAction::CancelOffer { .. } => self.offer += 1,
                QueueAction::Connect { agent, .. } => {
                    self.waiting_in = None;
                    self.schedule(now, Pending::QueueConnected { by: agent.clone() });
                }
                QueueAction::Failover { reason, .. } => {
                    self.waiting_in = None;
                    self.schedule(now, Pending::QueueFailover { reason: *reason });
                }
                QueueAction::StartTimer { timer, after_ms } => self.schedule(
                    offset(now, *after_ms)?,
                    Pending::QueueTimer {
                        queue: queue.clone(),
                        timer: *timer,
                    },
                ),
                QueueAction::CancelTimer { timer } => {
                    self.cancelled_queue_timers.insert((queue.clone(), *timer));
                }
            }
            self.queue_log.push(TimedQueueAction {
                at: now,
                queue: queue.clone(),
                action,
            });
        }
        Ok(())
    }

    /// What offering a queue's call to these agents leads to: its phones ring as [`World::ring_outcome`] says
    /// and its voice bots answer after [`Scenario::bot_agent_answers_after_ms`], unless the scenario says the
    /// bot cannot be reached. The quickest answer wins.
    fn offer_outcome(&self, agents: &[QueueAgent]) -> OfferOutcome {
        let phones: Vec<ExtensionId> = agents
            .iter()
            .filter_map(|agent| agent.extension().cloned())
            .collect();
        let phone_outcome = self.ring_outcome(&phones);
        let bot_answer = agents
            .iter()
            .filter_map(QueueAgent::bot)
            .find(|bot| !self.scenario.unreachable_bots.contains(*bot))
            .map(|bot| (self.scenario.bot_agent_answers_after_ms, bot.clone()));
        match (phone_outcome, bot_answer) {
            (RingOutcome::Answered { after_ms, by }, Some((bot_after, bot))) => {
                if bot_after < after_ms {
                    OfferOutcome::Answered {
                        after_ms: bot_after,
                        by: QueueAgent::Bot(bot),
                    }
                } else {
                    OfferOutcome::Answered {
                        after_ms,
                        by: QueueAgent::Extension(by),
                    }
                }
            }
            (RingOutcome::Answered { after_ms, by }, None) => OfferOutcome::Answered {
                after_ms,
                by: QueueAgent::Extension(by),
            },
            (_, Some((after_ms, bot))) => OfferOutcome::Answered {
                after_ms,
                by: QueueAgent::Bot(bot),
            },
            (RingOutcome::NobodyRings { .. }, None) => OfferOutcome::NobodyRings,
            (RingOutcome::Ringing, None) => OfferOutcome::Ringing,
        }
    }

    /// What ringing these phones leads to: the quickest to answer wins; if none can ring at all the
    /// set is busy (someone was there) or unreachable; phones that ring without answering leave it to
    /// whoever set the timeout.
    fn ring_outcome(&self, targets: &[ExtensionId]) -> RingOutcome {
        let mut first_answer: Option<(u64, &ExtensionId)> = None;
        let mut anyone_rings = false;
        let mut anyone_busy = false;
        for target in targets {
            match self.scenario.phones.get(target) {
                Some(Phone {
                    state: PhoneState::Available,
                    answer_after_ms,
                }) => {
                    anyone_rings = true;
                    if let Some(after) = answer_after_ms
                        && first_answer.is_none_or(|(best, _)| *after < best)
                    {
                        first_answer = Some((*after, target));
                    }
                }
                Some(Phone {
                    state: PhoneState::Busy,
                    ..
                }) => anyone_busy = true,
                Some(Phone {
                    state: PhoneState::Unavailable,
                    ..
                })
                | None => {}
            }
        }
        match first_answer {
            Some((after_ms, by)) => RingOutcome::Answered {
                after_ms,
                by: by.clone(),
            },
            None if !anyone_rings => RingOutcome::NobodyRings { busy: anyone_busy },
            None => RingOutcome::Ringing,
        }
    }

    /// Ring a flow block's targets; the result goes to the call's executor.
    fn ring_targets(
        &mut self,
        now: Timestamp,
        targets: &[ExtensionId],
        timeout_ms: u64,
    ) -> Result<(), SimulationError> {
        self.ring += 1;
        let generation = self.ring;
        match self.ring_outcome(targets) {
            // Answered within the timeout wins; the backend gives up at the timeout, so an answer that
            // would land after it never happens and reads as no answer.
            RingOutcome::Answered { after_ms, by } if after_ms <= timeout_ms => {
                self.schedule(
                    offset(now, after_ms)?,
                    Pending::RingAnswered { by, generation },
                );
            }
            RingOutcome::NobodyRings { busy: true } => {
                self.schedule(now, Pending::RingBusy { generation });
            }
            RingOutcome::NobodyRings { busy: false } => {
                self.schedule(now, Pending::RingUnavailable { generation });
            }
            // Phones ring but none answers in time: the backend gives up at the timeout it was given.
            RingOutcome::Answered { .. } | RingOutcome::Ringing => {
                self.schedule(
                    offset(now, timeout_ms)?,
                    Pending::RingNoAnswer { generation },
                );
            }
        }
        Ok(())
    }

    /// The next event still worth delivering, dropping stale ones.
    fn next_event(&mut self) -> Option<(Timestamp, Delivery)> {
        while let Some(((at, _), pending)) = self.pending.pop_first() {
            let call = |event: Event| Some(Delivery::Call(event));
            let delivery =
                match pending {
                    Pending::Key(key) => call(Event::Digit { key }),
                    Pending::PlaybackFinished { generation } => (generation == self.playback)
                        .then_some(Delivery::Call(Event::PlaybackFinished)),
                    Pending::RemoteAnnouncementUnavailable { generation, reason } => {
                        (generation == self.playback).then_some(Delivery::Call(
                            Event::RemoteAnnouncementUnavailable { reason },
                        ))
                    }
                    Pending::RingAnswered { by, generation } => (generation == self.ring)
                        .then_some(Delivery::Call(Event::RingAnswered { by })),
                    Pending::RingBusy { generation } => {
                        (generation == self.ring).then_some(Delivery::Call(Event::RingBusy))
                    }
                    Pending::RingUnavailable { generation } => {
                        (generation == self.ring).then_some(Delivery::Call(Event::RingUnavailable))
                    }
                    Pending::RingNoAnswer { generation } => {
                        (generation == self.ring).then_some(Delivery::Call(Event::RingNoAnswer))
                    }
                    Pending::DialOutSettled { generation, event } => {
                        (generation == self.dial_out).then_some(Delivery::Call(event))
                    }
                    Pending::DivertSettled { generation, event } => {
                        (generation == self.divert).then_some(Delivery::Call(event))
                    }
                    Pending::ConsultSettled { generation, event } => {
                        (generation == self.consult).then_some(Delivery::Call(event))
                    }
                    Pending::BotReported { generation, event } => {
                        (generation == self.bot).then_some(Delivery::Call(event))
                    }
                    Pending::Timer(timer) => (!self.cancelled_timers.contains(&timer))
                        .then_some(Delivery::Call(Event::TimerFired { timer })),
                    Pending::AttachmentSettled { event } | Pending::FlowSettled { event } => {
                        Some(Delivery::Call(event))
                    }
                    Pending::OverrideSettled { event }
                    | Pending::CallHandlingSettled { event }
                    | Pending::PickUpSettled { event }
                    | Pending::PrepareSettled { event } => Some(Delivery::Call(event)),
                    Pending::RecordingFinished {
                        generation,
                        started,
                    } => (generation == self.recording).then(|| {
                        let open_ms = at
                            .duration_since(started)
                            .as_millis()
                            .try_into()
                            .unwrap_or(0);
                        if self.scenario.caller_leaves_no_message {
                            return Delivery::Call(Event::RecordingEmpty { open_ms });
                        }
                        Delivery::Call(Event::RecordingFinished {
                            duration_ms: open_ms,
                        })
                    }),
                    // A caller who leaves nothing usually ends the recording by hanging up, and what
                    // the flow hears is the recording's end, not the hang-up: the live adapter
                    // reports the caller's end while a recording is open as that recording's
                    // outcome, so the simulator has to as well or the two backends disagree on the
                    // same test case.
                    Pending::CallerHangsUp
                        if self.scenario.caller_leaves_no_message
                            && self.recording_started.is_some() =>
                    {
                        let open_ms = self.recording_started.map_or(0, |started| {
                            at.duration_since(started)
                                .as_millis()
                                .try_into()
                                .unwrap_or(0)
                        });
                        call(Event::RecordingEmpty { open_ms })
                    }
                    Pending::CallerHangsUp => call(Event::CallerHungUp),
                    Pending::QueueConnected { by } => call(Event::QueueConnected { by }),
                    Pending::QueueFailover { reason } => call(Event::QueueFailover { reason }),
                    Pending::QueueOfferAnswered {
                        queue,
                        by,
                        generation,
                    } => (generation == self.offer)
                        .then_some(Delivery::Queue(queue, QueueInput::OfferAnswered(by))),
                    Pending::QueueOfferFailed { queue, generation } => (generation == self.offer)
                        .then_some(Delivery::Queue(queue, QueueInput::OfferFailed)),
                    Pending::QueueTimer { queue, timer } => (!self
                        .cancelled_queue_timers
                        .contains(&(queue.clone(), timer)))
                    .then_some(Delivery::Queue(queue, QueueInput::Timer(timer))),
                };
            if let Some(delivery) = delivery {
                return Some((at, delivery));
            }
        }
        None
    }
}

fn offset(from: Timestamp, milliseconds: u64) -> Result<Timestamp, SimulationError> {
    let milliseconds = i64::try_from(milliseconds).map_err(|_| SimulationError::TimeOutOfRange)?;
    from.checked_add(SignedDuration::from_millis(milliseconds))
        .map_err(|_| SimulationError::TimeOutOfRange)
}

/// The directory as the scenario sees it: extension availability follows the scenario's phones, so
/// an extension-status block and a ring agree about who is there.
struct ScenarioDirectory<'a> {
    inner: &'a dyn Directory,
    phones: &'a BTreeMap<ExtensionId, Phone>,
    bot_calls: &'a BTreeMap<VoiceBotId, u32>,
    queue_logins: Option<&'a BTreeMap<QueueId, BTreeSet<ExtensionId>>>,
    queue_pauses: Option<&'a BTreeMap<QueueId, BTreeSet<ExtensionId>>>,
    /// What each queue's agents have answered on the day the call starts, by (queue scope, agent name): the
    /// ledger's counts as a live queue's directory reads them from the database.
    queue_answered: BTreeMap<(String, String), u64>,
}

impl Directory for ScenarioDirectory<'_> {
    fn has_extension(&self, extension: &ExtensionId) -> bool {
        self.inner.has_extension(extension)
    }

    fn extension_name(&self, extension: &ExtensionId) -> Option<&str> {
        self.inner.extension_name(extension)
    }

    fn extension_state(&self, extension: &ExtensionId) -> ExtensionState {
        // Do-not-disturb is the directory's setting and overrides what the phone would do.
        if self.inner.extension_do_not_disturb(extension) {
            return ExtensionState::Unavailable;
        }
        match self.phones.get(extension).map(|phone| phone.state) {
            Some(PhoneState::Available) => ExtensionState::Available,
            Some(PhoneState::Busy) => ExtensionState::Busy,
            Some(PhoneState::Unavailable) | None => ExtensionState::Unavailable,
        }
    }

    fn prompt_duration_ms(&self, prompt: &PromptId) -> Option<u64> {
        self.inner.prompt_duration_ms(prompt)
    }

    fn has_mailbox(&self, mailbox: &MailboxId) -> bool {
        self.inner.has_mailbox(mailbox)
    }

    fn extension_mailbox(&self, extension: &ExtensionId) -> Option<MailboxId> {
        self.inner.extension_mailbox(extension)
    }

    fn mailbox_greeting(&self, mailbox: &MailboxId) -> Option<PromptId> {
        self.inner.mailbox_greeting(mailbox)
    }

    fn mailbox_max_secs(&self, mailbox: &MailboxId) -> u32 {
        self.inner.mailbox_max_secs(mailbox)
    }

    fn schedule(&self, schedule: &ScheduleId) -> Option<&Schedule> {
        self.inner.schedule(schedule)
    }

    fn schedule_override(&self, schedule: &ScheduleId) -> Option<ScheduleOverride> {
        self.inner.schedule_override(schedule)
    }

    fn has_toggle(&self, toggle: &ToggleId) -> bool {
        self.inner.has_toggle(toggle)
    }

    fn toggle_on(&self, toggle: &ToggleId) -> bool {
        self.inner.toggle_on(toggle)
    }

    fn queue(&self, queue: &QueueId) -> Option<&QueueSettings> {
        self.inner.queue(queue)
    }

    fn has_trunk(&self, trunk: &TrunkId) -> bool {
        self.inner.has_trunk(trunk)
    }

    fn trunk_carries_extensions(&self, trunk: &TrunkId) -> bool {
        self.inner.trunk_carries_extensions(trunk)
    }

    fn number_plan(&self) -> Option<&NumberPlan> {
        self.inner.number_plan()
    }

    fn owned_numbers(&self) -> Option<&crate::directory::OwnedNumbers> {
        self.inner.owned_numbers()
    }

    fn voice_bots(&self) -> &std::collections::BTreeSet<crate::ids::VoiceBotId> {
        self.inner.voice_bots()
    }

    fn bot_active_calls(&self, bot: &VoiceBotId) -> u32 {
        self.bot_calls
            .get(bot)
            .copied()
            .unwrap_or_else(|| self.inner.bot_active_calls(bot))
    }

    fn deployment_voice_bot(&self) -> Option<&crate::ids::VoiceBotId> {
        self.inner.deployment_voice_bot()
    }

    fn organisations_may_add_bots(&self) -> bool {
        self.inner.organisations_may_add_bots()
    }

    fn rings_teams(&self, extension: &ExtensionId) -> bool {
        self.inner.rings_teams(extension)
    }

    /// None, whatever the directory binds: **in a simulation the scenario's phone stands for everything an
    /// extension rings, its app included**, so its state alone says whether the extension rings and
    /// answers. Reporting the app as well would make a queue offer a caller to an agent the scenario says
    /// rings nothing, and the run would diverge from the scenario it was given.
    fn app_identity(&self, _extension: &ExtensionId) -> Option<&str> {
        None
    }

    fn extension_has_ims_line(&self, extension: &ExtensionId) -> bool {
        self.inner.extension_has_ims_line(extension)
    }

    fn has_transfer_destination(&self, name: &crate::ids::TransferDestinationName) -> bool {
        self.inner.has_transfer_destination(name)
    }

    fn has_announcement_endpoint(&self, endpoint: &crate::ids::AnnouncementEndpointId) -> bool {
        self.inner.has_announcement_endpoint(endpoint)
    }

    fn extension_outbound_caller_id(&self, extension: &ExtensionId) -> Option<&str> {
        self.inner.extension_outbound_caller_id(extension)
    }

    fn extension_do_not_disturb(&self, extension: &ExtensionId) -> bool {
        self.inner.extension_do_not_disturb(extension)
    }

    fn extension_rejects_anonymous(&self, extension: &ExtensionId) -> bool {
        self.inner.extension_rejects_anonymous(extension)
    }

    fn extension_forwarding(
        &self,
        extension: &ExtensionId,
    ) -> Option<&crate::directory::Forwarding> {
        self.inner.extension_forwarding(extension)
    }

    fn forwarding_trunks(&self) -> &[crate::ids::TrunkId] {
        self.inner.forwarding_trunks()
    }

    fn trunk_owns_number(&self, trunk: &crate::ids::TrunkId, number: &str) -> bool {
        self.inner.trunk_owns_number(trunk, number)
    }

    fn whatsapp_number_places_calls(&self, number: &str) -> bool {
        self.inner.whatsapp_number_places_calls(number)
    }

    fn flow(&self, flow: &crate::ids::FlowId) -> Option<crate::directory::FlowListing> {
        self.inner.flow(flow)
    }

    fn queue_answered_today(&self, queue: &QueueId, agent: &QueueAgent) -> u64 {
        self.queue_answered
            .get(&(count_scope(queue), agent.count_name()))
            .copied()
            .unwrap_or(0)
    }

    fn queue_member_logged_in(&self, queue: &QueueId, extension: &ExtensionId) -> bool {
        match self.queue_logins {
            Some(logins) => logins
                .get(queue)
                .is_some_and(|members| members.contains(extension)),
            None => self.inner.queue_member_logged_in(queue, extension),
        }
    }

    fn queue_member_paused(&self, queue: &QueueId, extension: &ExtensionId) -> bool {
        match self.queue_pauses {
            Some(pauses) => pauses
                .get(queue)
                .is_some_and(|members| members.contains(extension)),
            None => self.inner.queue_member_paused(queue, extension),
        }
    }
}

/// Run `flow` against `scenario`.
pub fn simulate(
    flow: Arc<Flow>,
    directory: &dyn Directory,
    scenario: &Scenario,
) -> Result<Simulation, SimulationError> {
    simulate_with_ledger(flow, directory, scenario, &mut Ledger::new())
}

/// Run `flow` against `scenario`, with the pools' counters in `ledger`.
///
/// What a pool has taken today and which bots are busy outlive one call, so a split over many calls is
/// tested by passing the same ledger to each. Whatever place the call holds on a bot is let go of when it
/// ends, so the ledger's active counts return to what they were.
pub fn simulate_with_ledger(
    flow: Arc<Flow>,
    directory: &dyn Directory,
    scenario: &Scenario,
    ledger: &mut Ledger,
) -> Result<Simulation, SimulationError> {
    let directory = ScenarioDirectory {
        inner: directory,
        phones: &scenario.phones,
        bot_calls: &scenario.bot_calls,
        queue_logins: scenario.queue_logins.as_ref(),
        queue_pauses: scenario.queue_pauses.as_ref(),
        queue_answered: ledger.taken_on(&Day::of(
            scenario.start,
            scenario.time_zone.as_deref().unwrap_or("UTC"),
        )),
    };
    let mut world = World {
        scenario,
        ledger,
        held: None,
        pending: BTreeMap::new(),
        sequence: 0,
        playback: 0,
        ring: 0,
        dial_out: 0,
        consult: 0,
        divert: 0,
        bot: 0,
        bot_timeout_ms: 0,
        bot_after_transfer: None,
        offer: 0,
        recording: 0,
        recording_started: None,
        cancelled_timers: BTreeSet::new(),
        call_queues: BTreeMap::new(),
        cancelled_queue_timers: BTreeSet::new(),
        waiting_in: None,
        queue_log: Vec::new(),
        overrides: BTreeMap::new(),
        ringing_elsewhere: scenario.ringing_elsewhere.clone(),
    };
    for press in &scenario.keys {
        let at = world.at(press.at_ms)?;
        world.schedule(at, Pending::Key(press.key));
    }
    let give_up_at_ms = scenario
        .caller_hangs_up_at_ms
        .map_or(scenario.max_call_ms, |at| at.min(scenario.max_call_ms));
    let give_up_at = world.at(give_up_at_ms)?;
    world.schedule(give_up_at, Pending::CallerHangsUp);

    let call = CallInfo {
        // What the person simulating types is read as a carrier or phone would deliver it, so a scenario
        // reaches the same `caller.number` a live call with that From would.
        caller_number: scenario.caller_number.clone(),
        caller_withheld: scenario.caller_withheld,
        caller_name: scenario.caller_name.clone(),
        dialled_number: scenario.dialled_number.clone(),
        inbound: scenario.inbound.clone(),
    };
    let (mut executor, commands) = if scenario.answered_on_arrival {
        CallExecutor::start_answered(flow, call, scenario.start, &directory)
    } else {
        CallExecutor::start(flow, call, scenario.start, &directory)
    };
    let mut log: Vec<TimedCommand> = Vec::new();
    let mut now = scenario.start;
    world.apply(now, &commands, &directory)?;
    log.extend(
        commands
            .into_iter()
            .map(|command| TimedCommand { at: now, command }),
    );

    loop {
        let connected = matches!(
            executor.outcome(),
            Some(Outcome::Answered { .. } | Outcome::AnsweredByBot { .. })
        );
        if executor.is_finished() || connected {
            break;
        }
        let Some((at, delivery)) = world.next_event() else {
            return Err(SimulationError::Stalled);
        };
        now = at;
        match delivery {
            Delivery::Call(event) => {
                let commands = executor.handle(now, event, &directory);
                world.apply(now, &commands, &directory)?;
                log.extend(
                    commands
                        .into_iter()
                        .map(|command| TimedCommand { at: now, command }),
                );
            }
            Delivery::Queue(queue, input) => {
                let day = world.day(now);
                let Some(engine) = world.call_queues.get_mut(&queue) else {
                    continue;
                };
                let actions = match input {
                    QueueInput::OfferAnswered(by) => {
                        // Counted as the live host counts it, when the agent answers (a phone and a bot
                        // alike) and before the call ends: the answerer a whole answer, and every agent who
                        // is away its share of one.
                        for (agent, added) in engine.answer_credits(&by, &directory) {
                            world.ledger.credit(
                                &count_scope(&queue),
                                &agent.count_name(),
                                &day,
                                added,
                            );
                        }
                        engine.offer_answered(CALLER, by, now, &directory)
                    }
                    QueueInput::OfferFailed => engine.offer_failed(CALLER, now, &directory),
                    QueueInput::Timer(timer) => engine.timer_fired(timer, now, &directory),
                };
                world.apply_queue(now, &queue, actions)?;
            }
        }
    }

    let outcome = executor
        .outcome()
        .cloned()
        .ok_or(SimulationError::Stalled)?;
    world.let_go();
    Ok(Simulation {
        trace: executor.trace().to_vec(),
        outcome,
        commands: log,
        queue_actions: world.queue_log,
        ended_at: now,
        voice_bots: executor.voice_bots().to_vec(),
    })
}
