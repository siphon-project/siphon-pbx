//! The flow graph: nodes holding blocks, and edges from a block's output port to the next node.
//!
//! This is the shape the editor saves and the API exchanges. A flow is only data; whether it is
//! valid is [`crate::validate`]'s job, and what it does is [`crate::executor`]'s.

use serde::{Deserialize, Serialize};

use crate::ids::{
    AnnouncementEndpointId, ExtensionId, FlowId, LanguageTag, MailboxId, NodeId, PortId, PromptId,
    QueueId, ScheduleId, ToggleId, TransferDestinationName, TrunkId, VoiceBotId,
};
use crate::numbers::NumberForm;

/// Port names shared by several blocks.
pub mod port {
    pub const NEXT: &str = "next";
    pub const INSIDE: &str = "inside";
    pub const OUTSIDE: &str = "outside";
    pub const HOLIDAY: &str = "holiday";
    pub const NORMAL: &str = "normal";
    pub const OVERRIDE: &str = "override";
    pub const NO_MATCH: &str = "no_match";
    pub const ALL_AVAILABLE: &str = "all_available";
    pub const SOME_AVAILABLE: &str = "some_available";
    pub const NONE_AVAILABLE: &str = "none_available";
    pub const NO_INPUT: &str = "no_input";
    pub const INVALID: &str = "invalid";
    pub const NO_ANSWER: &str = "no_answer";
    pub const BUSY: &str = "busy";
    pub const UNAVAILABLE: &str = "unavailable";
    pub const READY: &str = "ready";
    pub const READY_RECORD: &str = "ready_record";
    pub const DIAL: &str = "dial";
    pub const DIAL_RECORD: &str = "dial_record";
    pub const COMPLETED: &str = "completed";
    pub const FAILOVER: &str = "failover";
    /// A voice block's bot put the caller in a queue and the queue's wait ran out (or its failover fired). Optional:
    /// undrawn, the call leaves the block by `unavailable`.
    pub const QUEUE_FAILOVER: &str = "queue_failover";
    pub const BREAKOUT: &str = "breakout";
    pub const EMERGENCY: &str = "emergency";
    pub const INTERNAL: &str = "internal";
    pub const NATIONAL: &str = "national";
    pub const INTERNATIONAL: &str = "international";
    pub const PREMIUM: &str = "premium";
    pub const OTHER: &str = "other";
    pub const REJECTED: &str = "rejected";
    pub const NO_ROUTE: &str = "no_route";
    pub const FAILED: &str = "failed";
    pub const NOTHING_RINGING: &str = "nothing_ringing";
    /// A voice block's bot transferred the caller. Leads nowhere: the call is no longer the flow's.
    pub const TRANSFERRED: &str = "transferred";
}

/// A call flow: one entry block and everything reachable from it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Flow {
    pub name: String,
    pub nodes: Vec<Node>,
    #[serde(default)]
    pub edges: Vec<Edge>,
}

/// A block placed on the canvas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: NodeId,
    /// Where the editor draws it. Irrelevant to behaviour.
    #[serde(default)]
    pub position: Position,
    /// What the editor calls it ("Main menu"); the block's own settings name it otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub block: Block,
}

/// Canvas coordinates.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Position {
    pub x: f64,
    pub y: f64,
}

/// A cable from one block's output port to the next node. A node has a single input that any number
/// of cables may plug into; an output port carries at most one cable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub from: NodeId,
    pub port: PortId,
    pub to: NodeId,
}

/// Everything a node can be.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    /// Entry point: a call to one of these numbers starts the flow here.
    Inbound(Inbound),
    /// Entry point of an outbound flow: a call one of the organisation's own phones places starts
    /// here, as does one an inbound flow diverts back out.
    Outbound,
    /// Branch on where the dialled number goes, read against the organisation's dialling plan.
    Destination,
    /// Branch on a time schedule: inside hours, outside hours, or a holiday.
    TimeSchedule(TimeSchedule),
    /// Branch on a manual toggle: the normal route, or the override route while it is switched on.
    Override(Override),
    /// Put a manual toggle in a state, then carry on. The other half of the override: a block that
    /// reads one, and this one that writes it.
    SetOverride(SetOverride),
    /// Change how the extension that is calling is handled: do-not-disturb, or where its calls go.
    SetCallHandling(SetCallHandling),
    /// Store a value in a call variable.
    SetVariable(SetVariable),
    /// Branch on a call variable's value.
    MatchVariable(MatchVariable),
    /// Branch on how many of a set of extensions are available right now.
    ExtensionStatus(ExtensionStatus),
    /// Forward the call on, to an extension or to a number outside, telling the far end that it was
    /// diverted and why. A call that is answered ends the flow.
    Divert(Divert),
    /// Play a prompt, then continue.
    Announcement(Announcement),
    /// Ask one of the organisation's announcement endpoints for audio, play what it answers, then
    /// continue; or take `unavailable` when it cannot be had.
    RemoteAnnouncement(RemoteAnnouncement),
    /// Hand the call to another flow of the organisation, which carries on from its entry; or take
    /// `unavailable` when that flow cannot be had.
    GoToFlow(GoToFlow),
    /// Play a menu and branch on the key the caller presses.
    IvrMenu(IvrMenu),
    /// Hand the caller's audio to a voice bot and let them talk to it.
    VoiceBot(VoiceBot),
    /// Tell a voice bot about the call while it is still ringing, and carry on once the bot says it is
    /// ready. The call is not answered here.
    PrepareVoiceBot(PrepareVoiceBot),
    /// Ask the caller what they want in their own words, and branch on which of a declared set of
    /// options they asked for.
    VoiceMenu(VoiceMenu),
    /// Take over a call that is ringing somewhere else in the organisation. A call that is taken over
    /// ends the flow, exactly as a ring that is answered does.
    PickUp(PickUp),
    /// Ring one extension. A call that is answered ends the flow.
    RingExtension(RingExtension),
    /// Ring several extensions, together or one after another.
    RingGroup(RingGroup),
    /// Wait in a call queue until an agent answers. A call that is answered ends the flow.
    Queue(QueueBlock),
    /// Place the call out through a trunk, or to a WhatsApp user. A call that is answered ends the flow.
    DialOut(DialOut),
    /// Start transcribing the call. The call carries on; the transcript is made when it ends.
    Transcribe(Transcribe),
    /// Stream a live copy of the call's audio to one of the organisation's own WebSocket listeners. The call
    /// carries on either way. The listener may ask for one of the organisation's voice bots to be brought
    /// into the call (take over a party, join as a third voice, or whisper to one party).
    Listen(Listen),
    /// Translate the call between its two parties from here on, once it connects. The call carries on;
    /// each party hears only the bot's translation.
    Translate(Translate),
    /// Start recording the call's audio. The call carries on; the recording is kept against the call.
    RecordCall(RecordCall),
    /// Let the caller leave a message. Ends the flow.
    Voicemail(Voicemail),
    /// Refuse the call with a reason. Ends the flow.
    Reject(Reject),
    /// Hang up. Ends the flow.
    HangUp,
}

/// What kind of block a node holds, independent of its settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlockKind {
    Inbound,
    Outbound,
    Destination,
    TimeSchedule,
    Override,
    SetOverride,
    SetCallHandling,
    SetVariable,
    MatchVariable,
    ExtensionStatus,
    Divert,
    Announcement,
    RemoteAnnouncement,
    GoToFlow,
    IvrMenu,
    VoiceBot,
    PrepareVoiceBot,
    VoiceMenu,
    PickUp,
    RingExtension,
    RingGroup,
    Queue,
    DialOut,
    Transcribe,
    Listen,
    Translate,
    RecordCall,
    Voicemail,
    Reject,
    HangUp,
}

impl BlockKind {
    /// Every kind of block, in the order the editor lists them.
    pub const ALL: [BlockKind; 30] = [
        Self::Inbound,
        Self::Outbound,
        Self::Destination,
        Self::TimeSchedule,
        Self::Override,
        Self::SetOverride,
        Self::SetVariable,
        Self::MatchVariable,
        Self::ExtensionStatus,
        Self::Divert,
        Self::GoToFlow,
        Self::Announcement,
        Self::RemoteAnnouncement,
        Self::IvrMenu,
        Self::PickUp,
        Self::SetCallHandling,
        Self::RingExtension,
        Self::RingGroup,
        Self::Queue,
        Self::DialOut,
        Self::Voicemail,
        Self::RecordCall,
        Self::Transcribe,
        Self::Listen,
        Self::Translate,
        Self::PrepareVoiceBot,
        Self::VoiceBot,
        Self::VoiceMenu,
        Self::Reject,
        Self::HangUp,
    ];

    /// The editor's name for the block type, matching its JSON `type` tag.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Outbound => "outbound",
            Self::Destination => "destination",
            Self::TimeSchedule => "time_schedule",
            Self::Override => "override",
            Self::SetOverride => "set_override",
            Self::SetCallHandling => "set_call_handling",
            Self::SetVariable => "set_variable",
            Self::MatchVariable => "match_variable",
            Self::ExtensionStatus => "extension_status",
            Self::Divert => "divert",
            Self::Announcement => "announcement",
            Self::RemoteAnnouncement => "remote_announcement",
            Self::GoToFlow => "go_to_flow",
            Self::IvrMenu => "ivr_menu",
            Self::VoiceBot => "voice_bot",
            Self::PrepareVoiceBot => "prepare_voice_bot",
            Self::VoiceMenu => "voice_menu",
            Self::PickUp => "pick_up",
            Self::RingExtension => "ring_extension",
            Self::RingGroup => "ring_group",
            Self::Queue => "queue",
            Self::DialOut => "dial_out",
            Self::Transcribe => "transcribe",
            Self::Listen => "listen",
            Self::Translate => "translate",
            Self::RecordCall => "record_call",
            Self::Voicemail => "voicemail",
            Self::Reject => "reject",
            Self::HangUp => "hang_up",
        }
    }

    /// Whether the block decides and moves on without waiting for anything. A cycle made only of
    /// instant blocks would spin forever, so the validator refuses one and the executor bounds it.
    pub fn is_instant(self) -> bool {
        matches!(
            self,
            Self::Inbound
                | Self::Outbound
                | Self::Destination
                | Self::TimeSchedule
                | Self::Override
                | Self::SetVariable
                | Self::MatchVariable
                | Self::ExtensionStatus
        )
    }

    // `SetOverride` is deliberately NOT instant. It waits for the write to be confirmed, because a
    // toggle that could not be set must take the block's `failed` port rather than carry on as though
    // it had — and a block that waits for an answer cannot be part of a cycle that spins.

    /// Whether the block needs the media engine itself to be holding the caller's audio.
    ///
    /// The one definition of it, exhaustive by construction so a block added to this enum is classified
    /// here or does not compile. It answers one question: if a voice bot has the caller's leg, must it be
    /// given back before this block can do its work?
    ///
    /// Everything that plays, collects, records or places a leg must, because the engine holds a bot's
    /// leg until it is told otherwise — a prompt would be played to a leg the engine no longer drives, a
    /// recording would read from one, and a dial has no anchor to bridge the answering phone onto. A
    /// transcript must too: a tee is a copy taken off the engine's own pipeline, and a taken-over call's
    /// media never reaches it (`a WebSocket-takeover call (ws_uri) has no relay path to tee`,
    /// siphon-rtp's `engine/tee.rs`).
    ///
    /// **The three that must answer `false` are the point of the distinction.** A voice block does not,
    /// because the engine re-points a bridge in place and carries its wire shape across, where a
    /// hand-back first would throw that away. Ending or refusing the call does not, because a BYE and a
    /// final response are legal whatever holds the media. Nor does a block that decides and moves on
    /// without touching the caller.
    ///
    /// This list was until siphon-rtp 0.10.0 the list of blocks a flow was *refused* for putting after a
    /// voice block, because the engine would not hand a negotiated takeover back at all. It now says
    /// what to ask for rather than what to forbid, which is the same knowledge pointed the other way.
    pub fn needs_the_engines_audio(self) -> bool {
        match self {
            Self::Announcement
            | Self::RemoteAnnouncement
            | Self::IvrMenu
            | Self::Voicemail
            // Taking over a ringing call answers and anchors this caller and then joins the two
            // parties at the engine, which is the engine holding the audio of both.
            | Self::PickUp
            | Self::RingExtension
            | Self::RingGroup
            | Self::Queue
            | Self::DialOut
            | Self::Divert
            | Self::Transcribe
            // Translation splits the connected call's two legs through the bot, which the engine does
            // for a call it holds the audio of and refuses for one it answered for a bot.
            | Self::Translate
            // A recording started *after* a bot asks for the engine's own pipeline back first. One
            // started before the bot needs nothing of the sort: siphon-rtp 0.15.4 carries it across
            // the takeover, so a Record step may precede a voice block.
            | Self::RecordCall => true,
            // A listener's copy is taken off the engine's pipeline like a transcript's, but unlike a
            // transcript's it does not ask a bot to hand the leg back first: it pauses while a bot holds
            // the leg (a tee is refused on a taken-over call) and the adapter starts it again when the bot
            // lets go, so a bot may come before or after it.
            Self::Listen
            // Preparing a bot is a webhook and a wait: it neither plays to nor listens to the caller,
            // and it runs while the call is still ringing, before any media is anchored.
            | Self::VoiceBot
            | Self::PrepareVoiceBot
            | Self::VoiceMenu
            | Self::HangUp
            | Self::Reject
            | Self::Inbound
            | Self::Outbound
            | Self::Destination
            | Self::TimeSchedule
            | Self::Override
            // Writing a toggle touches the organisation's own storage and never the caller's audio, so
            // a bot that holds the leg may keep it across this block.
            | Self::SetOverride
            // The same: a call's own extension's settings are stored, not heard.
            | Self::SetCallHandling
            | Self::SetVariable
            | Self::MatchVariable
            // Only fetches another flow's document; whatever that flow's own blocks need, they ask for.
            | Self::GoToFlow
            | Self::ExtensionStatus => false,
        }
    }
}

impl Block {
    /// The kind of block.
    pub fn kind(&self) -> BlockKind {
        match self {
            Self::Inbound(_) => BlockKind::Inbound,
            Self::Outbound => BlockKind::Outbound,
            Self::Destination => BlockKind::Destination,
            Self::TimeSchedule(_) => BlockKind::TimeSchedule,
            Self::Override(_) => BlockKind::Override,
            Self::SetOverride(_) => BlockKind::SetOverride,
            Self::SetCallHandling(_) => BlockKind::SetCallHandling,
            Self::SetVariable(_) => BlockKind::SetVariable,
            Self::MatchVariable(_) => BlockKind::MatchVariable,
            Self::ExtensionStatus(_) => BlockKind::ExtensionStatus,
            Self::Divert(_) => BlockKind::Divert,
            Self::Announcement(_) => BlockKind::Announcement,
            Self::RemoteAnnouncement(_) => BlockKind::RemoteAnnouncement,
            Self::GoToFlow(_) => BlockKind::GoToFlow,
            Self::IvrMenu(_) => BlockKind::IvrMenu,
            Self::VoiceBot(_) => BlockKind::VoiceBot,
            Self::PrepareVoiceBot(_) => BlockKind::PrepareVoiceBot,
            Self::VoiceMenu(_) => BlockKind::VoiceMenu,
            Self::PickUp(_) => BlockKind::PickUp,
            Self::RingExtension(_) => BlockKind::RingExtension,
            Self::RingGroup(_) => BlockKind::RingGroup,
            Self::Queue(_) => BlockKind::Queue,
            Self::DialOut(_) => BlockKind::DialOut,
            Self::Transcribe(_) => BlockKind::Transcribe,
            Self::Listen(_) => BlockKind::Listen,
            Self::Translate(_) => BlockKind::Translate,
            Self::RecordCall(_) => BlockKind::RecordCall,
            Self::Voicemail(_) => BlockKind::Voicemail,
            Self::Reject(_) => BlockKind::Reject,
            Self::HangUp => BlockKind::HangUp,
        }
    }

    /// The ports a flow may leave unconnected, because the block already has an answer for them.
    ///
    /// Only a dial out has any. A carrier's refusal is final — there is nowhere else for the call to
    /// go and nothing left for the flow to decide — so an unconnected one tells the caller what the
    /// far end said. Requiring them to be wired is what makes an author send all four to a single
    /// refusal, which turns a carrier's "unknown number" into whatever that refusal says.
    ///
    /// A voice block's `transferred` is the other kind: it is never connected, because a caller its bot
    /// transferred is with somebody else and no longer the flow's. Drawn so the path and the simulator
    /// can show the call leaving that way, and refused a cable by the validator.
    pub fn optional_ports(&self) -> Vec<PortId> {
        match self {
            Self::DialOut(_) => [port::NO_ANSWER, port::BUSY, port::REJECTED, port::NO_ROUTE]
                .iter()
                .map(|&name| PortId::from(name))
                .collect(),
            // `queue_failover` is optional too: a flow written before a bot could send a caller to a queue has no
            // cable here, and an undrawn one is the block's `unavailable`.
            Self::VoiceBot(_) | Self::VoiceMenu(_) => vec![
                PortId::from(port::TRANSFERRED),
                PortId::from(port::QUEUE_FAILOVER),
            ],
            // A flow written before the bot could ask for a recording has no cable here, and a bot that
            // never asks never leaves by it: an unwired `ready_record` is the block's `ready`.
            // The dial ports are the other kind: a bot that gives a number to a flow with neither is refused.
            Self::PrepareVoiceBot(_) => [port::READY_RECORD, port::DIAL, port::DIAL_RECORD]
                .map(PortId::from)
                .to_vec(),
            _ => Vec::new(),
        }
    }

    /// The block's output ports, in the order the editor draws them.
    pub fn ports(&self) -> Vec<PortId> {
        let fixed = |names: &[&str]| names.iter().map(|&name| PortId::from(name)).collect();
        match self {
            Self::Inbound(_) | Self::Outbound | Self::SetVariable(_) | Self::Announcement(_) => {
                fixed(&[port::NEXT])
            }
            Self::Destination => fixed(&[
                port::EMERGENCY,
                port::INTERNAL,
                port::NATIONAL,
                port::INTERNATIONAL,
                port::PREMIUM,
                port::OTHER,
            ]),
            Self::TimeSchedule(_) => fixed(&[port::INSIDE, port::OUTSIDE, port::HOLIDAY]),
            Self::Override(_) => fixed(&[port::NORMAL, port::OVERRIDE]),
            Self::MatchVariable(block) => block
                .cases
                .iter()
                .map(|case| case.port.clone())
                .chain(std::iter::once(PortId::from(port::NO_MATCH)))
                .collect(),
            Self::ExtensionStatus(_) => fixed(&[
                port::ALL_AVAILABLE,
                port::SOME_AVAILABLE,
                port::NONE_AVAILABLE,
            ]),
            Self::IvrMenu(block) => block
                .options
                .iter()
                .map(|option| option.port.clone())
                .chain([PortId::from(port::NO_INPUT), PortId::from(port::INVALID)])
                .collect(),
            // `unavailable` is required rather than optional, as a transcribe step's `failed` is: audio that
            // cannot be had is a decision the author makes (carry on without it, or say something else), and an
            // unwired port would leave that decision to the block.
            Self::RemoteAnnouncement(_) => fixed(&[port::NEXT, port::UNAVAILABLE]),
            // The only port, and a required one: a call leaves this block by being handed over, so `unavailable`
            // is the case where it could not be (the flow was deleted, has no live version, or turned out to go
            // the other way), and what the caller hears then is the author's to say.
            Self::GoToFlow(_) => fixed(&[port::UNAVAILABLE]),
            Self::VoiceBot(_) => fixed(&[
                port::COMPLETED,
                port::UNAVAILABLE,
                port::TRANSFERRED,
                port::QUEUE_FAILOVER,
            ]),
            // `unavailable` covers all three ways a bot fails to get ready (it refused, it could not be
            // reached, the wait ran out): the flow's answer to each is the same, to carry on without it.
            Self::PrepareVoiceBot(_) => fixed(&[
                port::READY,
                port::READY_RECORD,
                port::DIAL,
                port::DIAL_RECORD,
                port::UNAVAILABLE,
            ]),
            // The declared options and nothing else. What makes this a menu rather than a bot is
            // that a call can only leave it by a port drawn here: the executor matches what the bot
            // reports against this list and sends anything else out of `no_match`, so an option the
            // model invented has no port to take.
            Self::VoiceMenu(block) => block
                .options
                .iter()
                .map(|option| option.port.clone())
                .chain([
                    PortId::from(port::NO_MATCH),
                    PortId::from(port::UNAVAILABLE),
                    PortId::from(port::TRANSFERRED),
                    PortId::from(port::QUEUE_FAILOVER),
                ])
                .collect(),
            Self::RingExtension(_) | Self::RingGroup(_) | Self::Divert(_) => {
                fixed(&[port::NO_ANSWER, port::BUSY, port::UNAVAILABLE])
            }
            // No port for having taken the call, for the same reason a ring has none for being
            // answered: the two parties are talking and there is nothing left for the flow to decide.
            // The two that are here are the two ways it does not happen, and they are deliberately
            // separate — "nobody was ringing" is the ordinary answer to a pickup code pressed
            // hopefully, and an office wants to say so, while `failed` is the call that was there and
            // could not be taken.
            Self::PickUp(_) => fixed(&[port::NOTHING_RINGING, port::FAILED]),
            Self::DialOut(_) => {
                fixed(&[port::NO_ANSWER, port::BUSY, port::REJECTED, port::NO_ROUTE])
            }
            Self::Queue(block) => std::iter::once(PortId::from(port::FAILOVER))
                .chain(block.breakout_key.map(|_| PortId::from(port::BREAKOUT)))
                .collect(),
            // `failed` is deliberately required rather than optional. Transcription failing must not
            // fail the call, so something has to happen on that path, and an author saying what it is
            // beats this block guessing: an office that only wants a record of its calls wires it to
            // the same place as `next`, and one that may not proceed untranscribed does not.
            // `failed` is required rather than optional for the same reason the transcribe step's is:
            // a call that is not being recorded when the author asked for it to be is a decision the
            // author has to make, and leaving it unwired would silently carry on unrecorded. The
            // commonest answer is to carry on anyway, which is one cable to draw and says so.
            Self::Transcribe(_)
            | Self::Listen(_)
            | Self::Translate(_)
            | Self::SetOverride(_)
            | Self::SetCallHandling(_)
            | Self::RecordCall(_) => fixed(&[port::NEXT, port::FAILED]),
            Self::Voicemail(_) | Self::Reject(_) | Self::HangUp => Vec::new(),
        }
    }
}

/// Which way the calls a flow handles are going. Decided by the flow's entry block, never stored
/// beside it: the graph says what it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowDirection {
    /// Calls arriving from outside, on a number the organisation owns.
    Inbound,
    /// Calls the organisation places, and calls an inbound flow diverts back out.
    Outbound,
}

impl FlowDirection {
    /// The name of the direction, matching its JSON value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Outbound => "outbound",
        }
    }

    /// The entry block a flow of this direction starts with.
    pub fn entry(self) -> Block {
        match self {
            Self::Inbound => Block::Inbound(Inbound {
                numbers: Vec::new(),
                ..Inbound::default()
            }),
            Self::Outbound => Block::Outbound,
        }
    }
}

impl std::fmt::Display for FlowDirection {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Entry point for calls to one or more numbers.
///
/// A flow claims numbers three ways, and a call takes the most specific claim that matches it: a
/// number named outright, then a block of consecutive numbers, then the organisation's catch-all. An
/// organisation acquiring a block of numbers would otherwise need a row per number, and every number
/// it has not got round to claiming answers its carrier `404` in the meantime.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Inbound {
    /// Dialled numbers that start this flow, digits with an optional leading `+`.
    pub numbers: Vec<String>,
    /// Blocks of consecutive numbers this flow claims, each a number a call may be dialled to even
    /// though nothing names it. A number one of [`Self::numbers`] names wins over any block holding it,
    /// so a direct line inside a department's block stays a direct line.
    ///
    /// Read from a document written before blocks existed as none, which is what such a flow claimed.
    #[serde(default)]
    pub ranges: Vec<NumberRange>,
    /// Whether every other number of the organisation reaches this flow: one a carrier offers that
    /// neither a number nor a block of any of its flows claims. One flow per organisation, and the
    /// least specific claim there is, so nothing that is claimed is affected by it.
    ///
    /// It never widens who may reach the organisation: the call still has to arrive over one of its own
    /// trunks, so a stranger placing a call gets exactly what it got before.
    #[serde(default)]
    pub catch_all: bool,
}

/// A block of consecutive numbers, both ends included.
///
/// Both ends are written as a dialled number would be — digits, optionally with a leading `+` — and
/// read as [`NumericNumber`], so a carrier delivering `15550140` and an operator who wrote
/// `+15550149` describe the same block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NumberRange {
    /// The first number of the block.
    pub from: String,
    /// The last number of the block, which the block includes.
    pub to: String,
}

/// How many digits a number in a block may have.
///
/// The floor is deliberately above the longest extension number (6 digits, `extensions::NUMBER_DIGITS`
/// in the core crate, which a test there holds this to): a block over extension-length numbers would
/// claim every extension of the organisation and shadow the internal ring each of them resolves to,
/// which is precisely the silent mis-routing blocks must not introduce. The ceiling is E.164's own
/// maximum, and keeps a block's ends inside an `int8range` in Postgres.
pub const RANGE_DIGITS: std::ops::RangeInclusive<usize> = 7..=15;

/// A dialled number read as a number: what a block of consecutive numbers is compared against.
///
/// Both the value and the count of digits are carried, because the value alone does not say which
/// number it is: `015550140` and `15550140` are different numbers of different lengths that share a
/// value. A block only ever spans numbers of one length, so the count is part of every comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct NumericNumber {
    /// The digits as a number, the leading `+` and nothing else removed.
    pub value: i64,
    /// How many digits it was written with.
    pub digit_count: u8,
}

impl NumericNumber {
    /// `number` as a number, or `None` when it cannot be one end of a block or inside one: anything
    /// that is not digits with at most one leading `+`, anything outside [`RANGE_DIGITS`], and anything
    /// starting with `0`.
    ///
    /// A leading zero is refused because it would make the pair ambiguous in the other direction: with
    /// one allowed, two numbers of the same length could share a value, and a block's ends would no
    /// longer say which numbers they are.
    pub fn parse(number: &str) -> Option<Self> {
        let digits = number.strip_prefix('+').unwrap_or(number);
        if !RANGE_DIGITS.contains(&digits.len())
            || digits.starts_with('0')
            || !digits.bytes().all(|byte| byte.is_ascii_digit())
        {
            return None;
        }
        Some(Self {
            value: digits.parse().ok()?,
            // `RANGE_DIGITS` bounds the length well inside a u8.
            digit_count: u8::try_from(digits.len()).ok()?,
        })
    }
}

impl NumberRange {
    /// The block's ends as numbers, or why it is not a block: both ends must be numbers of the same
    /// length, and the first no higher than the last.
    pub fn bounds(&self) -> Result<(NumericNumber, NumericNumber), RangeFault> {
        let first = NumericNumber::parse(&self.from).ok_or(RangeFault::FirstNotANumber)?;
        let last = NumericNumber::parse(&self.to).ok_or(RangeFault::LastNotANumber)?;
        if first.digit_count != last.digit_count {
            return Err(RangeFault::DifferentLengths);
        }
        if first.value > last.value {
            return Err(RangeFault::Descending);
        }
        Ok((first, last))
    }
}

/// Why a written block of numbers is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RangeFault {
    FirstNotANumber,
    LastNotANumber,
    DifferentLengths,
    Descending,
}

impl std::fmt::Display for RangeFault {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let digits = format!(
            "{} to {} digits, not starting with 0",
            RANGE_DIGITS.start(),
            RANGE_DIGITS.end()
        );
        match self {
            Self::FirstNotANumber => {
                write!(formatter, "the first number of the block needs {digits}")
            }
            Self::LastNotANumber => {
                write!(formatter, "the last number of the block needs {digits}")
            }
            Self::DifferentLengths => write!(
                formatter,
                "a block spans numbers of one length, so both ends need the same number of digits"
            ),
            Self::Descending => write!(
                formatter,
                "the block's first number is higher than its last"
            ),
        }
    }
}

/// Branch on a shared time schedule.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeSchedule {
    pub schedule: ScheduleId,
}

/// Branch on a manual toggle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Override {
    pub toggle: ToggleId,
}

/// Put a manual override toggle in a state.
///
/// The write half of the override. `Override` reads a toggle and branches; this sets it, and the two
/// name the same kind of thing so one flow can put itself into night mode and another read it.
///
/// A block rather than a setting on the feature code that usually reaches it: a dialled code is only one
/// of the ways an organisation wants to flip a switch. An IVR option ("press 9 to close early"), a
/// schedule-driven flow and a code all want the same effect, and giving the effect to the one engine that
/// already runs them is what keeps there from being a second, hidden way to change a toggle.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetOverride {
    /// Which toggle to set.
    pub toggle: ToggleId,
    /// What to put it in.
    pub state: ToggleSetting,
}

/// Change how the extension that placed this call is handled: put it on or off do-not-disturb, set where
/// its calls forward, or cancel a forward.
///
/// **It acts on the calling extension and on no other.** There is deliberately no field naming one: the
/// extension is the one the call came from, as the call already knows it from the registration that was
/// checked, never anything the call or the flow says. That is what lets a desk phone's user change their
/// own settings from the keypad (see `siphon_pbx_core::feature_codes`) without the same feature code
/// reaching a colleague's. A call that is not from one of the organisation's phones, a carrier's for one,
/// has no such extension and leaves by `failed`.
///
/// A block rather than something only a feature code does, for the reason [`SetOverride`] is one: an
/// IVR option and a code want the same effect, and giving it to the engine that runs both keeps there from
/// being a second way to change an extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetCallHandling {
    pub change: CallHandlingChange,
}

/// What a [`SetCallHandling`] block changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CallHandlingChange {
    /// Put do-not-disturb in a state.
    DoNotDisturb { state: ToggleSetting },
    /// Forward `when` to `target`, replacing any forward already set for that case.
    ///
    /// `target` is written as it is dialled: an extension number of the organisation, or a number
    /// outside. A number outside has no `+` on a keypad, so it is read against the organisation's
    /// dialling plan when it is stored, and kept in international form. It is read then and not here
    /// because that needs the organisation's plan, and so that an emergency number is refused by the one
    /// check every forward goes through.
    Forward { when: ForwardKind, target: String },
    /// Take away a forward, or all three.
    CancelForward { when: ForwardScope },
}

impl CallHandlingChange {
    /// What the change is, in words, for a trace or a log. Carries the target as written, which for a
    /// forward is a number or an extension of the organisation, so it is for the organisation's own
    /// operators and not for anything public.
    pub fn describe(&self) -> String {
        match self {
            Self::DoNotDisturb { state } => match state {
                ToggleSetting::On => "do not disturb on".to_owned(),
                ToggleSetting::Off => "do not disturb off".to_owned(),
                ToggleSetting::Flip => "do not disturb flipped".to_owned(),
            },
            Self::Forward { when, target } => {
                format!("forward {} to {target}", when.as_str())
            }
            Self::CancelForward { when } => format!("cancel forward {}", when.as_str()),
        }
    }
}

/// Which of an extension's three forwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardKind {
    /// Every call, without ringing the phone.
    Always,
    /// A call that finds the phone on another call.
    Busy,
    /// A call the phone rings without being answered, or cannot ring at all.
    NoAnswer,
}

impl ForwardKind {
    /// The name as it is stored and written.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Busy => "busy",
            Self::NoAnswer => "no_answer",
        }
    }
}

/// Which forwards a cancel takes away.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ForwardScope {
    Always,
    Busy,
    NoAnswer,
    /// All three.
    All,
}

impl ForwardScope {
    /// The name as it is stored and written.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::Busy => "busy",
            Self::NoAnswer => "no_answer",
            Self::All => "all",
        }
    }

    /// Whether this scope takes away the forward `kind`.
    pub fn covers(self, kind: ForwardKind) -> bool {
        matches!(
            (self, kind),
            (Self::All, _)
                | (Self::Always, ForwardKind::Always)
                | (Self::Busy, ForwardKind::Busy)
                | (Self::NoAnswer, ForwardKind::NoAnswer)
        )
    }
}

/// What a Set override block does to the toggle it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToggleSetting {
    /// Turn it on, whatever it was. Running it twice leaves it on.
    On,
    /// Turn it off, whatever it was.
    Off,
    /// Turn it to the opposite of what it is.
    ///
    /// Worse than [`Self::On`] for anything that matters, and offered because one key for "night mode"
    /// is what people ask for: whoever runs it has to already know the state to predict the outcome, and
    /// two people running it in the same minute leave the toggle where it started. Two blocks, or two
    /// codes, set to `on` and `off` is the arrangement to recommend.
    Flip,
}

impl ToggleSetting {
    /// What the toggle becomes, given what it is now.
    pub fn applied_to(self, current: bool) -> bool {
        match self {
            Self::On => true,
            Self::Off => false,
            Self::Flip => !current,
        }
    }
}

/// Built-in, read-only call variables every call starts with.
pub mod variable {
    /// The caller's number in E.164 (`+`, the country code, the national number) where the number the call
    /// delivered reads as one without guessing, so a case written `+99…` matches a carrier that left the
    /// `+` off. Otherwise (an extension, a short code, a national number with no dialling plan to place
    /// it) the number as delivered. A withheld caller's is always as delivered.
    pub const CALLER_NUMBER: &str = "caller.number";
    /// The caller's number exactly as the call delivered it (the From header's user part), before any
    /// reading. This is what the call's record keeps.
    pub const CALLER_DELIVERED: &str = "caller.delivered";
    /// The caller's number as someone in the organisation's own country says it (the national prefix,
    /// then the national number), for a caller in that country. Absent for a caller abroad, an
    /// extension, a withheld caller, and without a dialling plan.
    pub const CALLER_NATIONAL: &str = "caller.national";
    /// The caller's display name, empty when none was sent.
    pub const CALLER_NAME: &str = "caller.name";
    /// The number the caller dialled.
    pub const DIALLED_NUMBER: &str = "dialled.number";
    /// Where the dialled number goes, once a Destination block has read it: `emergency`, `internal`,
    /// `national`, `international`, `premium` or `other`. Empty before then.
    pub const DIALLED_DESTINATION: &str = "dialled.destination";
    /// The dialled number in E.164, once a Destination block has read it. Empty when it does not
    /// normalise, and before the block has run.
    pub const DIALLED_E164: &str = "dialled.e164";
    /// The number a voice bot gave a Prepare bot block to dial. Empty before then.
    pub const PREPARED_NUMBER: &str = "prepared.number";
    /// Prefixes reserved for built-in variables.
    pub const RESERVED_PREFIXES: [&str; 3] = ["caller.", "dialled.", "prepared."];
}

/// Where a variable's value comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum ValueSource {
    /// A fixed value.
    Static { value: String },
    /// A copy of another variable, built-in or set earlier in the call.
    Variable { name: String },
}

/// Store a value in a call variable for the rest of the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetVariable {
    pub name: String,
    pub value: ValueSource,
}

/// How a case compares the variable's value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Matcher {
    /// Exactly this value.
    Equals { value: String },
    /// Starts with this prefix.
    StartsWith { prefix: String },
    /// Any one of these values.
    OneOf { values: Vec<String> },
}

impl Matcher {
    /// Whether `value` satisfies this matcher.
    pub fn matches(&self, value: &str) -> bool {
        match self {
            Self::Equals { value: expected } => value == expected,
            Self::StartsWith { prefix } => value.starts_with(prefix.as_str()),
            Self::OneOf { values } => values.iter().any(|candidate| candidate == value),
        }
    }
}

/// One outcome of a [`MatchVariable`] block: its own port, taken when the matcher matches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchCase {
    pub port: PortId,
    pub matcher: Matcher,
}

/// Branch on a variable. Cases are tried in order; the first match wins, otherwise `no_match`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatchVariable {
    pub name: String,
    pub cases: Vec<MatchCase>,
}

/// Branch on availability: all of them, at least `threshold_percent` of them, or fewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionStatus {
    pub extensions: Vec<ExtensionId>,
    /// 1..=99. `some_available` when at least this share is available but not all of them.
    pub threshold_percent: u8,
}

/// Play one prompt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Announcement {
    pub prompt: PromptId,
}

/// Play whatever one of the organisation's announcement endpoints answers for this call.
///
/// The endpoint is asked once, when the call reaches the block, and told as much of the call as the
/// endpoint's own `context` setting allows. What it answers is played as an uploaded prompt is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteAnnouncement {
    /// Which of the organisation's announcement endpoints is asked.
    pub endpoint: AnnouncementEndpointId,
}

/// Hand the call to another flow of the same organisation.
///
/// The other flow is the one that is **live when the call reaches the block**, entered from its own entry
/// block as a call that has just arrived: the call keeps its variables, and everything it has done so far
/// (answered, rung, played) stays done. Nothing leaves this block except by the hand-over, so the one
/// output is for the hand-over failing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoToFlow {
    /// Which of the organisation's flows takes the call.
    pub flow: FlowId,
}

/// One key (or short key sequence) in a menu, with its own output port.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IvrOption {
    pub port: PortId,
    /// `0`-`9`, `*`, `#`; one or more.
    pub digits: String,
}

/// A spoken menu.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IvrMenu {
    pub prompt: PromptId,
    /// How many times the caller hears the menu before `no_input` / `invalid` is taken. 1..=10.
    pub attempts: u8,
    /// How long to wait for the first key after the prompt ends.
    pub response_timeout_ms: u32,
    /// How long to wait between keys of a multi-key option.
    pub digit_timeout_ms: u32,
    /// Played after a wrong key, before the menu repeats.
    #[serde(default)]
    pub invalid_prompt: Option<PromptId>,
    pub options: Vec<IvrOption>,
}

/// Several bots that share a voice block's calls, and the rule that shares them.
///
/// A block names **either** one bot (`bot`) **or** a pool, never both: the validator refuses the pair. A
/// block that names one bot is exactly what it was before pools existed, and its stored JSON has no
/// `pool` in it, so no published flow needs a migration.
///
/// The choice itself is [`crate::distribution::choose`], and the numbers it reads (calls taken today,
/// calls active now) come from the backend, never from the flow engine. A Prepare bot block makes the
/// choice and a later voice block naming the same pool uses the bot that was prepared; see
/// [`BotPool::identity`] for what "the same pool" means.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BotPool {
    /// How the calls are spread.
    pub rule: crate::distribution::Rule,
    /// The bots, in the order that breaks a tie.
    pub members: Vec<PoolMember>,
}

/// One bot of a [`BotPool`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PoolMember {
    /// The organisation's bot. The reserved `"operator"` bot cannot be pooled: it is whatever the deployment
    /// provides, so it has no id to count calls against.
    pub bot: VoiceBotId,
    /// The bot's relative weight under [`crate::distribution::Rule::Percentage`]. They need not add up to
    /// 100: the console shows each as its share of the total. Ignored by the load rule.
    #[serde(default = "default_pool_weight")]
    pub weight: u32,
    /// The most calls the bot may hold at once, across every flow of the organisation and every node. A bot
    /// at its maximum is skipped. `None` is no limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_concurrent: Option<u32>,
}

pub(crate) fn default_pool_weight() -> u32 {
    1
}

/// The most bots one pool may name.
pub const MAX_POOL_MEMBERS: usize = 10;
/// The largest weight a member may have.
pub const MAX_POOL_WEIGHT: u32 = 1000;
/// The largest maximum a member may be given.
pub const MAX_POOL_CONCURRENT: u32 = 10_000;

impl BotPool {
    /// Whether `bot` is one of the pool's members.
    pub fn names(&self, bot: &VoiceBotId) -> bool {
        self.members.iter().any(|member| &member.bot == bot)
    }

    /// What names this pool's day counts: the members, sorted, so the order a block lists them in and the
    /// weights it gives them do not matter, and two blocks over the same bots share their day's shares.
    /// Changing which bots the pool has starts its shares afresh, which is the right thing to happen.
    pub fn identity(&self) -> String {
        let mut bots: Vec<&str> = self
            .members
            .iter()
            .map(|member| member.bot.as_str())
            .collect();
        bots.sort_unstable();
        bots.dedup();
        format!("bots:{}", bots.join(","))
    }
}

/// Hand the caller's audio to a voice bot and let them talk to it.
///
/// The bot is a media peer and nothing more: it hears the caller and speaks back, and when it is done
/// it says so. It never touches the call itself — siphon-pbx owns the call from the first packet to
/// the last, and the bot's report is a fact for the flow to act on rather than an instruction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceBot {
    /// Which of the organisation's bots takes the call.
    ///
    /// `None` is a version published before a flow could say, and it resolves to the organisation's bot
    /// while it has exactly one. The reserved value `"operator"` is the bot the deployment's operator
    /// provides, whatever bots the organisation has. See [`crate::directory::choose_voice_bot`], which is the whole of that
    /// rule and is what both the validator and the executor ask.
    #[serde(default)]
    pub bot: Option<VoiceBotId>,
    /// Several bots that share this block's calls instead of one. Exclusive with `bot`: a block names one
    /// bot or a pool. Absent in every flow published before pools existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<BotPool>,
    /// What the bot is told to do, in words. It reaches the bot as the conversation's system prompt,
    /// and it is the only thing about this call that leaves the machine besides the caller's audio.
    pub instructions: String,
    /// How long the conversation may run before the flow stops waiting and takes `unavailable`.
    pub max_secs: u16,
    /// Which of the organisation's transfer destinations the bot is told about, by name. `None`, the
    /// default, is every one of them; an empty list is none. A name the organisation does not list is
    /// refused at publish, and removing a destination a block names is refused while it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destinations: Option<Vec<TransferDestinationName>>,
}

/// Tell a voice bot about the call while it is still ringing, so it is ready when the caller is put
/// through to it.
///
/// **Why it is a block of its own.** The Voice bot block answers the call and attaches the bot in the
/// same moment, so the bot only learns who is calling once the caller is already connected and waiting
/// in silence for it to warm up. Placed ahead of the first answer, this block lets the caller hear
/// ringing while the bot looks the caller up and opens its model session, and leaves by `ready` only
/// once the bot has said it is. A later Voice bot or Spoken menu block that names the same bot reuses
/// what was prepared rather than starting over.
///
/// It never answers the call. On a call that is already answered it still prepares the bot, it just has
/// no ringing to give the caller.
///
/// **Three ways out for a call the bot may take.** `ready` is the bot saying it is ready. `ready_record` is the bot saying it is
/// ready *and* that the call is to be recorded (`{"record": true}` in its ready post), so a flow can
/// route that call through a Record step. `ready_record` is optional: left unconnected, a bot that asks
/// for a recording takes `ready`, which is what keeps every flow and bot written before it unchanged.
///
/// **And two for a call the bot does not take.** `dial` is the bot giving a number instead
/// (`{"dial": "+15550142"}`), kept in `prepared.number` for a Dial out to place; `dial_record` is the same
/// with a recording asked for, and falls back to `dial`. Both are optional. The bot is let go either way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrepareVoiceBot {
    /// Which of the organisation's bots is prepared. `None` resolves exactly as it does for a Voice
    /// bot block; see [`VoiceBot::bot`].
    #[serde(default)]
    pub bot: Option<VoiceBotId>,
    /// Several bots that share this block's calls instead of one. Exclusive with `bot`: a block names one
    /// bot or a pool. Absent in every flow published before pools existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<BotPool>,
    /// How long to wait for the bot to say it is ready before taking `unavailable`. 1..=60. A caller
    /// hears ringing the whole time, so this is how long a bot may keep a phone ringing.
    #[serde(default = "default_prepare_wait_secs")]
    pub max_wait_secs: u16,
}

/// The wait a Prepare bot block gets when a flow does not say.
fn default_prepare_wait_secs() -> u16 {
    10
}

/// One thing a caller may ask for, with an output port of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpokenOption {
    /// The port this option leaves by, and the word the bot reports to choose it. Named by whoever
    /// drew the flow, as an IVR menu's ports are.
    pub port: PortId,
    /// What the option covers, for telling the options apart: "a problem with something they already
    /// have". Empty where the port's own name says it.
    #[serde(default)]
    pub description: String,
}

/// A menu the caller answers in words instead of keypresses.
///
/// **The option set is the flow's, not the bot's.** The bot is told which options exist and reports
/// one of them; the executor then checks that report against `options` and routes anything else out of
/// `no_match`. So a model that invents an option, misreads the question or is talked into naming
/// something else cannot send a call anywhere the flow was not drawn to send it. That check is the
/// difference between a menu and a conversation, and it lives in the executor rather than in the
/// prompt because a prompt is advice and a port list is not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceMenu {
    /// Which of the organisation's bots asks the question. `None` resolves the same way a conversation
    /// block's does; see [`VoiceBot::bot`].
    #[serde(default)]
    pub bot: Option<VoiceBotId>,
    /// Several bots that share this block's calls instead of one. Exclusive with `bot`: a block names one
    /// bot or a pool. Absent in every flow published before pools existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pool: Option<BotPool>,
    /// What the bot is told: what to ask the caller, and how to behave while asking. The options are
    /// passed separately, so an instruction that forgets to list them still works.
    pub instructions: String,
    /// What the caller may ask for. One port each, and `no_match` for everything else.
    pub options: Vec<SpokenOption>,
    /// How long to wait for the caller to be understood before taking `unavailable`.
    pub max_secs: u16,
    /// Which of the organisation's transfer destinations the bot is told about, by name. `None`, the
    /// default, is every one of them; an empty list is none. A name the organisation does not list is
    /// refused at publish, and removing a destination a block names is refused while it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destinations: Option<Vec<TransferDestinationName>>,
}

/// Take over a call that is ringing somewhere else in the organisation.
///
/// **This is the call-pickup feature, and it is one block rather than two.** Directed pickup ("the call
/// ringing at 201") and group pickup ("whatever is ringing") differ only in which ringing call is
/// chosen, and everything after that choice — stopping the phones that were rung, answering this
/// caller, joining the two — is identical. Two blocks would be two copies of that.
///
/// The usual way to reach it is a feature code: a phone dials `*8` and takes whatever is ringing, or
/// `*8201` and takes the call ringing at 201, which is what a busy-lamp key sends. See
/// `siphon_pbx_core::feature_codes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PickUp {
    /// Whose ringing call to take.
    pub from: PickUpFrom,
}

/// Which ringing call a [`PickUp`] takes.
///
/// A tagged enum rather than an optional extension, because the two arms are different *policies* and
/// not a present-or-absent setting: one takes a named extension's call and refuses to take anybody
/// else's, the other takes whatever is ringing. An `Option` would read as "a default", and the default
/// would be the wider of the two.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum PickUpFrom {
    /// Whatever is ringing in the organisation, longest-ringing first — group pickup.
    ///
    /// Bounded to the organisation and never beyond it: the call taken is one of the organisation whose
    /// registration the picking phone belongs to, which the executor is run against.
    AnyExtension,
    /// The call ringing at one named extension — directed pickup.
    Extension { extension: ExtensionId },
}

/// Ring one extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RingExtension {
    pub extension: ExtensionId,
    pub timeout_secs: u16,
}

/// How a ring group rings its members.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RingStrategy {
    /// All members at once; the first to answer takes the call.
    All,
    /// One member at a time, in order, each for the timeout.
    Sequential,
}

/// Ring several extensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RingGroup {
    pub extensions: Vec<ExtensionId>,
    pub strategy: RingStrategy,
    /// For `all`, how long the group rings; for `sequential`, how long each member rings.
    pub timeout_secs: u16,
}

/// Wait in a queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QueueBlock {
    pub queue: QueueId,
    /// A key that lets a waiting caller leave the queue through the `breakout` port.
    #[serde(default)]
    pub breakout_key: Option<char>,
}

/// Place the call out through a trunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialOut {
    /// The trunks to try, in the order they are tried. The first that takes the call wins, so a
    /// second is a fallback for a carrier that is down, not a second call. Empty when
    /// `every_outbound_trunk` is set.
    pub trunks: Vec<TrunkId>,
    /// Try every trunk of the organisation that carries calls out, in name order, as the call's
    /// directory holds them, instead of a list. Names no trunk, so a trunk can be replaced under it
    /// without touching the flow.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub every_outbound_trunk: bool,
    /// Try the trunk the call came in on first, then the others in the order above. Only a call that arrived
    /// over one of the organisation's trunks has such a trunk, and only one that carries calls out (and, where
    /// the block names its trunks, that is named) is tried first; any other call, a phone's or one placed
    /// through the API, keeps the order above exactly.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inbound_trunk_first: bool,
    /// Send the call to a WhatsApp user instead of through a trunk: the dialled number is the user's,
    /// and the call is placed from one of the organisation's bound business numbers. Beside it the block
    /// names no trunk, the number goes out in E.164 (Meta takes no other form) and the caller ID is `trunk`,
    /// which here means the business number itself; the validator refuses anything else, so no setting of the
    /// block is one the route ignores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub whatsapp: Option<DialOutWhatsApp>,
    /// Which number is dialled. Absent, the number the caller dialled, as in every flow published before
    /// this existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<DialTo>,
    /// The form the number goes out in, which is the carrier's choice rather than the caller's.
    pub number: NumberForm,
    /// What the far end is told the call is from.
    pub caller_id: CallerId,
    /// How long to ring before giving up on the far end.
    pub ring_secs: u16,
}

/// The number a dial out places instead of the one the caller dialled.
///
/// A number that is one of the organisation's own extensions rings that extension, as a bot's transfer to
/// it does, and needs no trunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum DialTo {
    /// The number in a call variable. Only `prepared.number`, the one a voice bot gave.
    Variable { name: String },
}

impl DialTo {
    /// The variable the number is read from.
    pub fn name(&self) -> &str {
        match self {
            Self::Variable { name } => name,
        }
    }
}

/// Where a dial out to a WhatsApp user is placed from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialOutWhatsApp {
    /// The business number the call presents and Meta authenticates, E.164: one the organisation has bound
    /// to WhatsApp, with the SIP password Meta issued for it stored. A number that is not bound, or holds no
    /// password, takes the block's `no_route` port when the call reaches it.
    pub business_number: String,
}

/// Forward the call on, telling the far end it was diverted and why.
///
/// A divert is not a dial out with a destination typed in. What makes it its own block is the
/// signalling: the far end is told which of our parties diverted the call, why, and — where the call
/// has been diverted before — every hop it has taken. That is what lets the far end's own voicemail
/// greet the caller as the original callee's, and what stops a forwarding loop going round for ever.
///
/// The call is diverted while it is still ringing, never after it has been answered: the signalling
/// side rings a B-leg only for a caller that is still waiting. The validator refuses a flow that puts
/// a divert after a prompt, a menu or a queue for that reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Divert {
    /// Where the call goes.
    pub target: DivertTarget,
    /// Why it is being diverted, which the far end reads to decide what to do with it.
    pub reason: DivertReason,
    /// How long the new destination rings before the call gives up on it.
    pub ring_secs: u16,
}

/// Where a divert sends the call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "snake_case")]
pub enum DivertTarget {
    /// An extension of the organisation, rung through the registrar the way any ring is.
    Extension(DivertToExtension),
    /// A number outside, sent through a trunk.
    Number(DivertToNumber),
}

/// A divert to one of the organisation's own extensions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DivertToExtension {
    pub extension: ExtensionId,
}

/// A divert to a number outside, through a trunk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DivertToNumber {
    /// The number to divert to, digits with an optional leading `+`.
    pub number: String,
    /// The trunks to try, in the order they are tried. The first that takes the call wins, so a
    /// second is a fallback for a carrier that is down, not a second call.
    pub trunks: Vec<TrunkId>,
    /// The form the number goes out in, which is the carrier's choice rather than the author's.
    pub send_as: NumberForm,
    /// What the far end is told the call is from. On a divert the interesting choice is `caller`: the
    /// original caller is presented and the diversion headers say whose call it was. Whether the
    /// carrier accepts that number at all is its own rule, and the trunk's `From` setting decides
    /// which of the two goes in the `From` user.
    pub caller_id: CallerId,
}

/// Why a call is being diverted. The far end keys its own behaviour on this: a mailbox greets the
/// caller differently for a busy party than for one who did not answer, and a carrier reads it to
/// decide whether to divert it on again.
///
/// Each maps to one RFC 4458 cause code, carried in `History-Info`, and one RFC 5806 `reason` token,
/// carried in `Diversion`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DivertReason {
    /// Every call, whatever the state of the diverting party.
    Unconditional,
    /// The diverting party is on another call.
    UserBusy,
    /// The diverting party's phone rang and nobody picked it up.
    NoAnswer,
    /// The diverting party cannot be reached at all: nothing registered, or do-not-disturb.
    Unavailable,
}

impl DivertReason {
    /// Every reason, in the order the editor lists them.
    pub const ALL: [DivertReason; 4] = [
        Self::Unconditional,
        Self::UserBusy,
        Self::NoAnswer,
        Self::Unavailable,
    ];

    /// The name of the reason, matching its JSON value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unconditional => "unconditional",
            Self::UserBusy => "user_busy",
            Self::NoAnswer => "no_answer",
            Self::Unavailable => "unavailable",
        }
    }

    /// The cause code `History-Info` carries for this reason (RFC 4458 §5, table 1). A SIP response
    /// code, and deliberately the one a party in that state would itself have answered with, which is
    /// what makes the code readable to a far end that has never heard of this PBX.
    pub fn cause_code(self) -> u16 {
        match self {
            // 302 Moved Temporarily: the call was redirected before the party was even tried.
            Self::Unconditional => 302,
            Self::UserBusy => 486,
            // 408 Request Timeout, which is what a ring that nobody answers ends as.
            Self::NoAnswer => 408,
            Self::Unavailable => 503,
        }
    }

    /// The `reason` token `Diversion` carries for this reason, from RFC 5806 §4.1's own list. Its
    /// spelling is the RFC's, which is not this block's: `user-busy`, not `user_busy`.
    pub fn diversion_token(self) -> &'static str {
        match self {
            Self::Unconditional => "unconditional",
            Self::UserBusy => "user-busy",
            Self::NoAnswer => "no-answer",
            Self::Unavailable => "unavailable",
        }
    }
}

impl std::fmt::Display for DivertReason {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// What a carrier is told an outbound call is from. A carrier will not present a number it did not
/// assign, so anything but the trunk's own may arrive withheld instead.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "from", rename_all = "snake_case")]
pub enum CallerId {
    /// The number the trunk itself is known by. The carrier always accepts this one.
    Trunk,
    /// A number of the organisation's own.
    Fixed { number: String },
    /// The number of whoever is being sent out: the extension placing the call, or, on a diverted
    /// call, the original caller. The diversion headers say where it really came from.
    Caller,
    /// Ask the carrier to withhold the number.
    Withheld,
    /// The number of the organisation's own that the inbound caller dialled, when that number is assigned to
    /// the trunk the leg leaves through. Any other leg (the call has no inbound leg, the number is not the
    /// organisation's, or it is assigned to another trunk) presents what [`Self::Trunk`] does, so a carrier is
    /// never shown a number it did not assign.
    ///
    /// A flow's block sets it bare. The executor fills `number` and `trunk` when it places the call, so the
    /// command carries the decision to the adapter that builds each trunk's leg; the validator refuses a block
    /// that sets either.
    CalledNumber {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        number: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        trunk: Option<TrunkId>,
    },
}

impl CallerId {
    /// The caller ID the leg through `leg_trunk` presents: what the executor decided for a called-number
    /// policy (the number on the trunk that owns it, the trunk's own everywhere else), and every other policy
    /// unchanged.
    #[must_use]
    pub fn on_trunk(&self, leg_trunk: &TrunkId) -> CallerId {
        match self {
            Self::CalledNumber {
                number: Some(number),
                trunk: Some(owner),
            } if owner == leg_trunk => Self::Fixed {
                number: number.clone(),
            },
            Self::CalledNumber { .. } => Self::Trunk,
            other => other.clone(),
        }
    }
}

/// Transcribe the call from here on.
///
/// The step starts the transcription and the call carries straight on through `next`; it does not hold
/// the caller while anything is recognised. A copy of the audio is streamed out while the two parties
/// talk, and the transcript is made when the call ends, which is the only moment there is a whole call
/// to transcribe.
///
/// **This step is the consent.** Nothing transcribes a call unless a flow it ran through has one of
/// these in it, there is no organisation-wide setting that turns it on, and a flow without the step
/// sends nothing anywhere. That is why the option below is about the summary and not about whether to
/// transcribe: a Transcribe step that did not transcribe would be a setting pretending to be a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Transcribe {
    /// Whether to also ask a language model to summarise the transcript once the call has ended.
    ///
    /// Off by default, and a separate decision from transcribing: a summary sends the transcript to a
    /// second provider, so an organisation that is content for its calls to be recognised has not
    /// thereby agreed to that. `default` so a flow drawn before this existed reads back unchanged.
    #[serde(default)]
    pub summarise: bool,
}

/// Which party's audio a Listen step streams.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListenDirection {
    /// The caller's audio only.
    Caller,
    /// The audio of whoever the call connects to, only.
    Callee,
    /// Both parties.
    #[default]
    Both,
}

impl ListenDirection {
    /// The name the media engine's `stream_start` takes.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Caller => "caller",
            Self::Callee => "callee",
            Self::Both => "both",
        }
    }
}

/// How a Listen step lays the audio out on the socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListenChannels {
    /// One party on each channel, the caller on channel 0 and the callee on channel 1, so which of them
    /// spoke is read off the channel. Only meaningful for [`ListenDirection::Both`].
    #[default]
    Stereo,
    /// Everything mixed to one channel.
    Mono,
}

impl ListenChannels {
    /// How many channels the media engine is asked for.
    pub fn count(self) -> u8 {
        match self {
            Self::Stereo => 2,
            Self::Mono => 1,
        }
    }
}

/// The wire rate a Listen step streams at when a flow does not say.
pub const DEFAULT_LISTEN_SAMPLE_RATE: u32 = 16_000;
/// The lowest wire rate the media engine takes for a tee.
pub const MIN_LISTEN_SAMPLE_RATE: u32 = 8_000;
/// The highest wire rate the media engine takes for a tee.
pub const MAX_LISTEN_SAMPLE_RATE: u32 = 48_000;
/// Wire rates are whole multiples of this, so a frame holds a whole number of samples a millisecond.
pub const LISTEN_SAMPLE_RATE_STEP: u32 = 1_000;

fn default_listen_sample_rate() -> u32 {
    DEFAULT_LISTEN_SAMPLE_RATE
}

/// Stream a live copy of the call's audio to a WebSocket listener of the organisation's own.
///
/// The step starts the copy and the call carries straight on through `next`; it never holds the caller
/// and never changes what either party hears. The listener is one of the organisation's voice bots,
/// registered the way a voice bot is (address, signing secret, a session token for the call), and it
/// reads the audio send-only. A listener that is slow or goes away loses frames, never the call.
///
/// **This step is the consent, and the only switch.** Nothing is streamed anywhere unless a flow the
/// call ran through has one of these in it, there is no organisation-wide setting that turns it on, and
/// a flow without the step sends nothing anywhere. Adding it is the decision to let the organisation's
/// listener hear the call, and whoever adds it is deciding for the parties who are not asked.
///
/// `failed` is the copy not starting: the organisation has no such bot, or the media engine would not
/// start it. The call carries on either way.
///
/// **Beside a transcript.** The copy is a tee of its own, so a call can be listened to and transcribed
/// at once; the media engine holds up to four tees per call.
///
/// **The listener may bring a bot in.** With the session token it is given, the listener may ask the PBX
/// to put one of the organisation's voice bots into the running two-party call: to take one party over,
/// to join as a third voice, or to whisper to one party. The bot is reached exactly as a voice block's
/// is, so what it is sent is the audio of the party or parties it is given and the reason the listener
/// stated; adding this step is the consent for that too. The listener's copy keeps running while the bot
/// is on, and the call goes on between its two parties when the bot lets go.
///
/// **Paused under a voice bot.** A voice bot that holds the caller's leg takes it off the engine's
/// pipeline, which the copy is taken from, so the copy stops while a bot has the leg and starts again
/// when it lets go and when the call is bridged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Listen {
    /// Which of the organisation's bots listens. `None` resolves to the organisation's bot while it has
    /// exactly one, exactly as a voice block's does; see [`VoiceBot::bot`].
    #[serde(default)]
    pub bot: Option<VoiceBotId>,
    /// Whose audio is streamed. Both parties unless a flow says otherwise.
    #[serde(default)]
    pub direction: ListenDirection,
    /// Stereo with one party on each channel, or everything mixed to mono.
    #[serde(default)]
    pub channels: ListenChannels,
    /// The wire rate in hertz: a multiple of 1000 from 8000 to 48000. The audio is resampled to it, so it
    /// is the listener's own rate and not the call's.
    #[serde(default = "default_listen_sample_rate")]
    pub sample_rate: u32,
}

/// Translate the call between its two parties, from the moment it connects.
///
/// A bot sits between the caller and whoever answers, and each hears only the bot's translation of what
/// the other said. The step does not connect anything itself: it declares that the call is to be
/// translated and carries straight on through `next`, and the translation takes effect once a ring, a
/// queue or a dial that follows it connects. It belongs to the call until the call ends.
///
/// **This step is the consent.** Nothing translates a call unless a flow it ran through has one of
/// these in it, and a translation sends both parties' speech to the organisation's translator. `failed`
/// is the organisation having no translator to send it to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Translate {
    /// The language the caller speaks.
    pub caller_language: LanguageTag,
    /// The language of the party the call connects to.
    pub callee_language: CalleeLanguage,
}

/// Which language the party who answers speaks.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum CalleeLanguage {
    /// Whatever the user who answers the ring speaks, from their own spoken language, which is known
    /// only once somebody answers. `fallback` is used for a user who has none set.
    AnsweringUser { fallback: LanguageTag },
    /// One language, whoever answers.
    Fixed { language: LanguageTag },
}

/// Record the call's audio from here on.
///
/// The step starts the recording and the call carries straight on through `next`. It does not hold the
/// caller while anything is set up, beyond the announcement if one is configured.
///
/// **This step is the consent, and the only switch.** There is no organisation-wide setting, no
/// per-extension setting and no per-trunk setting that turns recording on: a call is recorded exactly
/// where a flow it ran through has one of these in it. That is deliberate. Recording is the setting most
/// likely to be legally contested after the fact, and the question "was this call recorded, and why" has
/// to be answerable from the flow the call took, which is versioned, immutable once published and pinned
/// per call. A switch somewhere else would answer it from state nobody can reconstruct.
///
/// **The recording answers the call**, because a recording is written from the media engine's session
/// for it and an unanswered caller has none. The consequence worth stating: a flow that records before
/// it rings rings by bridging a phone onto that answer rather than by connecting it, so the caller
/// hears this PBX's ringback rather than the phone's own and is billed from here on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordCall {
    /// A prompt played to both parties before the recording starts, when one is chosen.
    ///
    /// Telling the parties is a legal requirement in many places and a courtesy everywhere, so it is
    /// offered here rather than left to an author to remember to put a separate Announcement step in
    /// front. It is **not** mandatory, because where the obligation falls and whom it binds differ by
    /// jurisdiction and by who is calling whom, and a PBX that forced an announcement onto a call that
    /// does not need one would be making a legal judgement it is not in a position to make. Unset plays
    /// nothing and starts recording at once.
    ///
    /// It is played before the recording starts rather than into it, so the recording holds the
    /// conversation and not the notice about itself.
    #[serde(default)]
    pub announcement: Option<PromptId>,
    /// The longest one part of the recording may run, in seconds.
    ///
    /// A ceiling the media engine enforces itself, so a call nobody ever hangs up cannot write until the
    /// disk is full. It bounds a *part* and not the call: a call longer than this stops being recorded
    /// at that point, which is visible as a call whose parts end before it did.
    pub max_secs: u32,
}

/// Leave a message in a mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Voicemail {
    /// Which mailbox the message goes in.
    pub mailbox: VoicemailTarget,
}

/// The mailbox a voicemail block records into.
///
/// Written either as the mailbox's own id, the shape every flow drawn before a personal mailbox
/// existed has, or as `{"of": "ringing_extension"}`. Untagged for that reason: a published flow
/// version is immutable, so a document stored before this existed has to read back unchanged, and a
/// named mailbox has to keep serialising as the bare id it always was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum VoicemailTarget {
    /// One mailbox, chosen when the flow was drawn. Right for a mailbox a team shares; a person's
    /// own mailbox can be named this way too, since every extension's mailbox is a mailbox.
    Mailbox(MailboxId),
    /// The mailbox of a party of the call, whoever that turns out to be, resolved while it runs.
    Own(OwnMailbox),
}

/// Somebody's own mailbox, as a voicemail block names it: `{"of": "ringing_extension"}`. A type of
/// its own so that a misspelt field inside it is refused rather than read as a named mailbox.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnMailbox {
    pub of: MailboxOwner,
}

impl VoicemailTarget {
    /// The mailbox of the extension the call was ringing.
    pub const RINGING_EXTENSION: Self = Self::Own(OwnMailbox {
        of: MailboxOwner::RingingExtension,
    });

    /// The mailbox this target names outright, or `None` when it is somebody's own: what the flow
    /// depends on existing, and what the editor shows as chosen.
    pub fn named(&self) -> Option<&MailboxId> {
        match self {
            Self::Mailbox(mailbox) => Some(mailbox),
            Self::Own(_) => None,
        }
    }
}

/// Whose own mailbox a message goes in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxOwner {
    /// The extension the call was ringing when it gave up: the one phone that was ringing, which in
    /// a group rung one at a time is the last member to ring. Every extension has a mailbox of its
    /// own unless an administrator took it away.
    RingingExtension,
}

impl MailboxOwner {
    /// Every owner a block can name, in the order the editor lists them.
    pub const ALL: [MailboxOwner; 1] = [Self::RingingExtension];

    /// The name of the owner, matching its JSON value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RingingExtension => "ringing_extension",
        }
    }
}

impl std::fmt::Display for MailboxOwner {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Which extension a call that leaves a block was ringing, as far as a later block can tell. It is
/// what a voicemail block aimed at [`MailboxOwner::RingingExtension`] records into, and the one
/// definition of it: the executor sets the call's ringing extension from this, and the validator
/// refuses a flow whose paths cannot establish one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ringing<'a> {
    /// The block does not ring, so whatever rang before it still stands.
    Unchanged,
    /// The block rings this one extension at a time, so a call leaving it through a failure port was
    /// ringing exactly this one.
    One(&'a ExtensionId),
    /// The block rang something other than a single phone — several at once, or a queue's agents —
    /// so no single extension was ringing when it gave up.
    Several,
}

/// Refuse the call, telling the caller why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reject {
    pub cause: RejectCause,
}

/// Why a call is refused. Each is answered with the final response that says so, chosen so a caller
/// and a trunk both read the refusal the way it was meant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RejectCause {
    /// There is no one free to take it.
    Busy,
    /// The caller may not reach this destination.
    NotAllowed,
    /// Nothing here answers on that number.
    UnknownNumber,
}

impl RejectCause {
    /// Every cause, in the order the editor lists them.
    pub const ALL: [RejectCause; 3] = [Self::Busy, Self::NotAllowed, Self::UnknownNumber];

    /// The name of the cause, matching its JSON value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Busy => "busy",
            Self::NotAllowed => "not_allowed",
            Self::UnknownNumber => "unknown_number",
        }
    }

    /// The final response the caller is answered with. A 4xx and never a 6xx: a 6xx is global and
    /// would stop an upstream trunk from trying anywhere else (RFC 3261 §21.6).
    pub fn status_code(self) -> u16 {
        match self {
            Self::Busy => 486,
            Self::NotAllowed => 403,
            Self::UnknownNumber => 404,
        }
    }

    /// The reason phrase that goes with [`RejectCause::status_code`].
    pub fn reason_phrase(self) -> &'static str {
        match self {
            Self::Busy => "Busy Here",
            Self::NotAllowed => "Forbidden",
            Self::UnknownNumber => "Not Found",
        }
    }
}

impl std::fmt::Display for RejectCause {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Something outside the flow that a block names, and must keep existing for the flow to work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reference<'a> {
    Extension(&'a ExtensionId),
    Prompt(&'a PromptId),
    Mailbox(&'a MailboxId),
    Schedule(&'a ScheduleId),
    Toggle(&'a ToggleId),
    Queue(&'a QueueId),
    Trunk(&'a TrunkId),
    VoiceBot(&'a VoiceBotId),
    /// One of the organisation's announcement endpoints, which a remote announcement asks for audio.
    AnnouncementEndpoint(&'a AnnouncementEndpointId),
    /// One of the organisation's transfer destinations, which a voice block narrows its bot to.
    TransferDestination(&'a TransferDestinationName),
    /// Another of the organisation's flows, which a go-to-flow block hands the call to.
    Flow(&'a FlowId),
}

/// The bots a pool names, as references: deleting one is refused while a flow's pool names it, as it is
/// for a block that names the bot directly.
fn pool_references(pool: Option<&BotPool>) -> impl Iterator<Item = Reference<'_>> {
    pool.into_iter()
        .flat_map(|pool| pool.members.iter())
        .map(|member| Reference::VoiceBot(&member.bot))
}

impl Block {
    /// Everything outside the flow this block names, in the order its settings list them.
    pub fn references(&self) -> Vec<Reference<'_>> {
        match self {
            // A Transcribe step names nothing: which recogniser and which language model to use are the
            // organisation's own settings rather than the flow's, so there is no id here to go stale when
            // one is changed. That is deliberate — a published flow version is immutable, and pinning a
            // provider into one would outlive the key it was configured with.
            //
            // **A voice block used to be listed here for that reason, and is not any more.** Once an
            // organisation may have several bots, "the organisation's bot" is not a thing a flow can mean,
            // so the block names which one — the way a dial-out names which trunk, and a trunk holds a
            // sealed password too. What keeps that reference from going stale is the same thing that keeps
            // the others from it: deleting a bot is refused while a flow names it. A block that names none
            // contributes no reference, because there is no id in it to go stale.
            Self::Inbound(_)
            | Self::Outbound
            | Self::Destination
            | Self::SetVariable(_)
            | Self::MatchVariable(_)
            | Self::Transcribe(_)
            | Self::Translate(_)
            | Self::Reject(_)
            | Self::HangUp => Vec::new(),
            // The listener is one of the organisation's bots, named the way a voice block names its bot:
            // deleting a bot a flow listens through is refused, as it is for a voice block.
            Self::Listen(block) => block
                .bot
                .as_ref()
                .map(Reference::VoiceBot)
                .into_iter()
                .collect(),
            // A block's transfer destinations are named too, so removing one a flow narrows its bot to is
            // refused as deleting a bot it names is.
            Self::VoiceBot(block) => block
                .bot
                .as_ref()
                .map(Reference::VoiceBot)
                .into_iter()
                .chain(pool_references(block.pool.as_ref()))
                .chain(
                    block
                        .destinations
                        .iter()
                        .flatten()
                        .map(Reference::TransferDestination),
                )
                .collect(),
            Self::PrepareVoiceBot(block) => block
                .bot
                .as_ref()
                .map(Reference::VoiceBot)
                .into_iter()
                .chain(pool_references(block.pool.as_ref()))
                .collect(),
            Self::VoiceMenu(block) => block
                .bot
                .as_ref()
                .map(Reference::VoiceBot)
                .into_iter()
                .chain(pool_references(block.pool.as_ref()))
                .chain(
                    block
                        .destinations
                        .iter()
                        .flatten()
                        .map(Reference::TransferDestination),
                )
                .collect(),
            Self::TimeSchedule(block) => vec![Reference::Schedule(&block.schedule)],
            Self::Override(block) => vec![Reference::Toggle(&block.toggle)],
            Self::SetOverride(block) => vec![Reference::Toggle(&block.toggle)],
            // A forward's target is read when it is written, against the organisation as it is then, so
            // nothing stored in the flow can go stale: see `SetCallHandling`.
            Self::SetCallHandling(_) => Vec::new(),
            Self::ExtensionStatus(block) => {
                block.extensions.iter().map(Reference::Extension).collect()
            }
            Self::Announcement(block) => vec![Reference::Prompt(&block.prompt)],
            Self::RemoteAnnouncement(block) => {
                vec![Reference::AnnouncementEndpoint(&block.endpoint)]
            }
            Self::GoToFlow(block) => vec![Reference::Flow(&block.flow)],
            // Only the announcement, and only when one is chosen. A Record step names nothing else:
            // where a recording is kept and for how long are the deployment's settings rather than the
            // flow's, for the same reason a Transcribe step names no recogniser.
            Self::RecordCall(block) => block
                .announcement
                .as_ref()
                .map(Reference::Prompt)
                .into_iter()
                .collect(),
            Self::IvrMenu(block) => std::iter::once(Reference::Prompt(&block.prompt))
                .chain(block.invalid_prompt.as_ref().map(Reference::Prompt))
                .collect(),
            // A directed pickup names the extension whose call it takes, so an extension that has been
            // deleted is caught at publish exactly as a ring's would be. Group pickup names nobody —
            // there is no id in it to go stale.
            Self::PickUp(block) => match &block.from {
                PickUpFrom::AnyExtension => Vec::new(),
                PickUpFrom::Extension { extension } => vec![Reference::Extension(extension)],
            },
            Self::RingExtension(block) => vec![Reference::Extension(&block.extension)],
            Self::RingGroup(block) => block.extensions.iter().map(Reference::Extension).collect(),
            Self::Queue(block) => vec![Reference::Queue(&block.queue)],
            Self::DialOut(block) => block.trunks.iter().map(Reference::Trunk).collect(),
            Self::Divert(block) => match &block.target {
                DivertTarget::Extension(target) => vec![Reference::Extension(&target.extension)],
                DivertTarget::Number(target) => {
                    target.trunks.iter().map(Reference::Trunk).collect()
                }
            },
            // A mailbox resolved while the call runs is nobody's to keep: the extension whose
            // mailbox it is is named by the ring block, and that reference already holds it.
            Self::Voicemail(block) => block
                .mailbox
                .named()
                .map(Reference::Mailbox)
                .into_iter()
                .collect(),
        }
    }

    /// Which extension a call leaving this block was ringing; see [`Ringing`].
    pub fn ringing(&self) -> Ringing<'_> {
        match self {
            Self::RingExtension(block) => Ringing::One(&block.extension),
            // A divert to an extension rings exactly that one phone. A divert to a number outside
            // rings no extension of ours at all, so whatever rang before it still stands — which is
            // what makes "forward to my mobile, and take a message in my mailbox if that fails" a
            // flow somebody can draw.
            Self::Divert(block) => match &block.target {
                DivertTarget::Extension(target) => Ringing::One(&target.extension),
                DivertTarget::Number(_) => Ringing::Unchanged,
            },
            // One at a time is the last member to ring: a sequential group only gives up once it has
            // tried them all, so that is the phone that was ringing when it did.
            Self::RingGroup(block) => match (block.extensions.as_slice(), block.strategy) {
                ([one], _) => Ringing::One(one),
                ([.., last], RingStrategy::Sequential) => Ringing::One(last),
                // A group with no members rings nothing at all; the validator refuses it.
                _ => Ringing::Several,
            },
            // A queue rings its own agents, none of whom is the one the call was for.
            Self::Queue(_) => Ringing::Several,
            _ => Ringing::Unchanged,
        }
    }
}

impl Flow {
    /// Everything outside the flow that any of its blocks names, each once.
    pub fn references(&self) -> std::collections::BTreeSet<Reference<'_>> {
        self.nodes
            .iter()
            .flat_map(|node| node.block.references())
            .collect()
    }

    /// The node with this id.
    pub fn node(&self, id: &NodeId) -> Option<&Node> {
        self.nodes.iter().find(|node| &node.id == id)
    }

    /// The entry nodes (a valid flow has exactly one, and so exactly one direction).
    pub fn entries(&self) -> impl Iterator<Item = &Node> {
        self.nodes
            .iter()
            .filter(|node| matches!(node.block.kind(), BlockKind::Inbound | BlockKind::Outbound))
    }

    /// Which way the calls this flow handles are going, from its entry block. `None` for a flow with
    /// no entry, which the validator refuses; a flow with more than one takes the first entry's
    /// direction, and the validator refuses that too.
    pub fn direction(&self) -> Option<FlowDirection> {
        Some(match self.entries().next()?.block.kind() {
            BlockKind::Outbound => FlowDirection::Outbound,
            _ => FlowDirection::Inbound,
        })
    }

    /// Where the cable on `node`'s `port` leads, if it is connected.
    pub fn next(&self, node: &NodeId, port: &PortId) -> Option<&NodeId> {
        self.edges
            .iter()
            .find(|edge| &edge.from == node && &edge.port == port)
            .map(|edge| &edge.to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_use_the_editors_type_tags() {
        let block = Block::RingExtension(RingExtension {
            extension: ExtensionId::from("204"),
            timeout_secs: 20,
        });
        let json = serde_json::to_value(&block).expect("serialize");
        assert_eq!(json["type"], "ring_extension");
        assert_eq!(json["extension"], "204");
        assert_eq!(
            serde_json::to_value(Block::HangUp).expect("serialize")["type"],
            "hang_up"
        );
    }

    #[test]
    fn every_kind_names_itself_like_its_json_tag() {
        let blocks = [
            Block::Inbound(Inbound::default()),
            Block::TimeSchedule(TimeSchedule {
                schedule: ScheduleId::from("s"),
            }),
            Block::Override(Override {
                toggle: ToggleId::from("t"),
            }),
            Block::SetVariable(SetVariable {
                name: "x".to_owned(),
                value: ValueSource::Static {
                    value: String::new(),
                },
            }),
            Block::MatchVariable(MatchVariable {
                name: "x".to_owned(),
                cases: vec![],
            }),
            Block::ExtensionStatus(ExtensionStatus {
                extensions: vec![],
                threshold_percent: 50,
            }),
            Block::Announcement(Announcement {
                prompt: PromptId::from("p"),
            }),
            Block::IvrMenu(IvrMenu {
                prompt: PromptId::from("p"),
                attempts: 1,
                response_timeout_ms: 1,
                digit_timeout_ms: 1,
                invalid_prompt: None,
                options: vec![],
            }),
            Block::RingExtension(RingExtension {
                extension: ExtensionId::from("e"),
                timeout_secs: 1,
            }),
            Block::RingGroup(RingGroup {
                extensions: vec![],
                strategy: RingStrategy::All,
                timeout_secs: 1,
            }),
            Block::Queue(QueueBlock {
                queue: QueueId::from("q"),
                breakout_key: None,
            }),
            Block::Voicemail(Voicemail {
                mailbox: VoicemailTarget::Mailbox(MailboxId::from("m")),
            }),
            Block::HangUp,
        ];
        for block in blocks {
            let json = serde_json::to_value(&block).expect("serialize");
            assert_eq!(json["type"], block.kind().as_str());
        }
    }

    #[test]
    fn dynamic_ports_follow_the_blocks_own_options() {
        let menu = Block::IvrMenu(IvrMenu {
            prompt: PromptId::from("menu"),
            attempts: 3,
            response_timeout_ms: 5000,
            digit_timeout_ms: 3000,
            invalid_prompt: None,
            options: vec![
                IvrOption {
                    port: PortId::from("sales"),
                    digits: "1".to_owned(),
                },
                IvrOption {
                    port: PortId::from("support"),
                    digits: "2".to_owned(),
                },
            ],
        });
        assert_eq!(
            menu.ports(),
            vec![
                PortId::from("sales"),
                PortId::from("support"),
                PortId::from(port::NO_INPUT),
                PortId::from(port::INVALID)
            ]
        );
        assert!(Block::HangUp.ports().is_empty());
    }

    #[test]
    fn a_queue_has_a_breakout_port_only_with_a_breakout_key() {
        let plain = Block::Queue(QueueBlock {
            queue: QueueId::from("sales"),
            breakout_key: None,
        });
        assert_eq!(plain.ports(), vec![PortId::from(port::FAILOVER)]);
        let with_key = Block::Queue(QueueBlock {
            queue: QueueId::from("sales"),
            breakout_key: Some('0'),
        });
        assert_eq!(
            with_key.ports(),
            vec![PortId::from(port::FAILOVER), PortId::from(port::BREAKOUT)]
        );
    }

    #[test]
    fn only_deciding_blocks_are_instant() {
        assert!(BlockKind::TimeSchedule.is_instant());
        assert!(BlockKind::MatchVariable.is_instant());
        assert!(!BlockKind::IvrMenu.is_instant());
        assert!(!BlockKind::Announcement.is_instant());
        assert!(!BlockKind::RemoteAnnouncement.is_instant());
        assert!(!BlockKind::GoToFlow.is_instant());
        assert!(!BlockKind::HangUp.is_instant());
    }

    #[test]
    fn a_remote_announcement_has_next_and_unavailable_and_names_its_endpoint() {
        let block: Block = serde_json::from_str(
            r#"{ "type": "remote_announcement", "endpoint": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b" }"#,
        )
        .expect("block");
        assert_eq!(block.kind().as_str(), "remote_announcement");
        assert_eq!(
            block.ports(),
            vec![PortId::from(port::NEXT), PortId::from(port::UNAVAILABLE)]
        );
        assert!(block.optional_ports().is_empty());
        let endpoint = AnnouncementEndpointId::from("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b");
        assert_eq!(
            block.references(),
            vec![Reference::AnnouncementEndpoint(&endpoint)]
        );
        assert!(
            serde_json::from_str::<Block>(r#"{ "type": "remote_announcement" }"#).is_err(),
            "the endpoint is required"
        );
    }

    #[test]
    fn a_go_to_flow_block_has_only_unavailable_and_names_its_flow() {
        let block: Block = serde_json::from_str(
            r#"{ "type": "go_to_flow", "flow": "4d6e1f0a-3b5c-4a7d-8e9f-0a1b2c3d4e5f" }"#,
        )
        .expect("block");
        assert_eq!(block.kind().as_str(), "go_to_flow");
        assert_eq!(block.ports(), vec![PortId::from(port::UNAVAILABLE)]);
        assert!(block.optional_ports().is_empty());
        let flow = FlowId::from("4d6e1f0a-3b5c-4a7d-8e9f-0a1b2c3d4e5f");
        assert_eq!(block.references(), vec![Reference::Flow(&flow)]);
        assert!(
            serde_json::from_str::<Block>(r#"{ "type": "go_to_flow" }"#).is_err(),
            "the flow is required"
        );
        assert!(BlockKind::ALL.contains(&BlockKind::GoToFlow));
    }

    #[test]
    fn matchers_compare_the_way_they_are_named() {
        let equals = Matcher::Equals {
            value: "nl".to_owned(),
        };
        assert!(equals.matches("nl"));
        assert!(!equals.matches("nl-be"));
        let prefix = Matcher::StartsWith {
            prefix: "+1555".to_owned(),
        };
        assert!(prefix.matches("+15550142"));
        assert!(!prefix.matches("+15560142"));
        let one_of = Matcher::OneOf {
            values: vec!["gold".to_owned(), "silver".to_owned()],
        };
        assert!(one_of.matches("silver"));
        assert!(!one_of.matches("bronze"));
    }

    #[test]
    fn a_flow_round_trips_through_the_editor_json() {
        let json = r#"{
            "name": "Main line",
            "nodes": [
                { "id": "in", "position": { "x": 16, "y": 250 }, "label": "Main number",
                  "block": { "type": "inbound", "numbers": ["+15550100"] } },
                { "id": "bye", "block": { "type": "hang_up" } }
            ],
            "edges": [ { "from": "in", "port": "next", "to": "bye" } ]
        }"#;
        let flow: Flow = serde_json::from_str(json).expect("parse");
        assert_eq!(flow.entries().count(), 1);
        assert_eq!(
            flow.next(&NodeId::from("in"), &PortId::from("next")),
            Some(&NodeId::from("bye"))
        );
        assert_eq!(flow.nodes[1].position, Position::default());
        assert_eq!(flow.nodes[0].label.as_deref(), Some("Main number"));
        assert_eq!(flow.nodes[1].label, None);
        let back: Flow = serde_json::from_value(serde_json::to_value(&flow).expect("serialize"))
            .expect("reparse");
        assert_eq!(back, flow);
    }

    #[test]
    fn a_flow_lists_everything_it_names_once() {
        let flow = Flow {
            name: "Main line".to_owned(),
            nodes: vec![
                Node {
                    id: NodeId::from("hours"),
                    position: Position::default(),
                    label: None,
                    block: Block::TimeSchedule(TimeSchedule {
                        schedule: ScheduleId::from("office"),
                    }),
                },
                Node {
                    id: NodeId::from("menu"),
                    position: Position::default(),
                    label: None,
                    block: Block::IvrMenu(IvrMenu {
                        prompt: PromptId::from("menu"),
                        attempts: 2,
                        response_timeout_ms: 5000,
                        digit_timeout_ms: 3000,
                        invalid_prompt: Some(PromptId::from("sorry")),
                        options: vec![],
                    }),
                },
                Node {
                    id: NodeId::from("team"),
                    position: Position::default(),
                    label: None,
                    block: Block::RingGroup(RingGroup {
                        extensions: vec![ExtensionId::from("201"), ExtensionId::from("202")],
                        strategy: RingStrategy::All,
                        timeout_secs: 20,
                    }),
                },
                Node {
                    id: NodeId::from("reception"),
                    position: Position::default(),
                    label: None,
                    block: Block::RingExtension(RingExtension {
                        extension: ExtensionId::from("201"),
                        timeout_secs: 20,
                    }),
                },
                Node {
                    id: NodeId::from("closed"),
                    position: Position::default(),
                    label: None,
                    block: Block::Announcement(Announcement {
                        prompt: PromptId::from("menu"),
                    }),
                },
                Node {
                    id: NodeId::from("mailbox"),
                    position: Position::default(),
                    label: None,
                    block: Block::Voicemail(Voicemail {
                        mailbox: VoicemailTarget::Mailbox(MailboxId::from("general")),
                    }),
                },
                Node {
                    id: NodeId::from("bye"),
                    position: Position::default(),
                    label: None,
                    block: Block::HangUp,
                },
            ],
            edges: vec![],
        };
        let office = ScheduleId::from("office");
        let menu = PromptId::from("menu");
        let sorry = PromptId::from("sorry");
        let alex = ExtensionId::from("201");
        let sam = ExtensionId::from("202");
        let general = MailboxId::from("general");
        let expected: std::collections::BTreeSet<Reference<'_>> = [
            Reference::Schedule(&office),
            Reference::Prompt(&menu),
            Reference::Prompt(&sorry),
            Reference::Extension(&alex),
            Reference::Extension(&sam),
            Reference::Mailbox(&general),
        ]
        .into_iter()
        .collect();
        assert_eq!(flow.references(), expected);
    }

    #[test]
    fn unknown_fields_are_refused_rather_than_silently_dropped() {
        let typo = r#"{ "type": "ring_extension", "extension": "204", "timeout_sec": 20 }"#;
        assert!(serde_json::from_str::<Block>(typo).is_err());
        let unknown_type = r#"{ "type": "teleport" }"#;
        assert!(serde_json::from_str::<Block>(unknown_type).is_err());
    }

    #[test]
    fn a_voicemail_block_naming_a_mailbox_keeps_reading_and_writing_the_bare_id() {
        let stored = r#"{ "type": "voicemail", "mailbox": "general" }"#;
        let block: Block = serde_json::from_str(stored).expect("parse");
        assert_eq!(
            block,
            Block::Voicemail(Voicemail {
                mailbox: VoicemailTarget::Mailbox(MailboxId::from("general")),
            })
        );
        let json = serde_json::to_value(&block).expect("serialize");
        assert_eq!(json["mailbox"], "general");
    }

    #[test]
    fn a_voicemail_block_can_name_the_ringing_extensions_own_mailbox_instead() {
        let written = r#"{ "type": "voicemail", "mailbox": { "of": "ringing_extension" } }"#;
        let block: Block = serde_json::from_str(written).expect("parse");
        assert_eq!(
            block,
            Block::Voicemail(Voicemail {
                mailbox: VoicemailTarget::RINGING_EXTENSION,
            })
        );
        let json = serde_json::to_value(&block).expect("serialize");
        assert_eq!(
            json["mailbox"],
            serde_json::json!({ "of": "ringing_extension" })
        );
        assert!(
            serde_json::from_str::<Block>(
                r#"{ "type": "voicemail", "mailbox": { "of": "the_caller" } }"#
            )
            .is_err()
        );
    }

    #[test]
    fn a_mailbox_resolved_while_the_call_runs_is_not_a_reference_the_flow_keeps() {
        let named = Block::Voicemail(Voicemail {
            mailbox: VoicemailTarget::Mailbox(MailboxId::from("general")),
        });
        let general = MailboxId::from("general");
        assert_eq!(named.references(), vec![Reference::Mailbox(&general)]);
        let own = Block::Voicemail(Voicemail {
            mailbox: VoicemailTarget::RINGING_EXTENSION,
        });
        assert!(own.references().is_empty());
    }

    #[test]
    fn a_block_that_rings_one_phone_at_a_time_says_which_one_it_is() {
        let one = Block::RingExtension(RingExtension {
            extension: ExtensionId::from("204"),
            timeout_secs: 20,
        });
        assert_eq!(one.ringing(), Ringing::One(&ExtensionId::from("204")));
        let group = |members: &[&str], strategy| {
            Block::RingGroup(RingGroup {
                extensions: members
                    .iter()
                    .map(|&member| ExtensionId::from(member))
                    .collect(),
                strategy,
                timeout_secs: 20,
            })
        };
        let alone = group(&["202"], RingStrategy::All);
        assert_eq!(alone.ringing(), Ringing::One(&ExtensionId::from("202")));
        let in_turn = group(&["201", "202", "203"], RingStrategy::Sequential);
        assert_eq!(in_turn.ringing(), Ringing::One(&ExtensionId::from("203")));
    }

    #[test]
    fn a_block_that_rings_several_phones_or_a_queue_leaves_no_single_extension_ringing() {
        let together = Block::RingGroup(RingGroup {
            extensions: vec![ExtensionId::from("201"), ExtensionId::from("202")],
            strategy: RingStrategy::All,
            timeout_secs: 20,
        });
        assert_eq!(together.ringing(), Ringing::Several);
        let empty = Block::RingGroup(RingGroup {
            extensions: Vec::new(),
            strategy: RingStrategy::Sequential,
            timeout_secs: 20,
        });
        assert_eq!(empty.ringing(), Ringing::Several);
        let queue = Block::Queue(QueueBlock {
            queue: QueueId::from("sales"),
            breakout_key: None,
        });
        assert_eq!(queue.ringing(), Ringing::Several);
    }

    #[test]
    fn a_block_that_does_not_ring_leaves_the_ringing_extension_as_it_found_it() {
        assert_eq!(Block::HangUp.ringing(), Ringing::Unchanged);
        assert_eq!(
            Block::Announcement(Announcement {
                prompt: PromptId::from("closed"),
            })
            .ringing(),
            Ringing::Unchanged
        );
    }
}
