//! One definition of what a publishable flow is.
//!
//! The editor shows these issues on the canvas, the copilot's drafts are checked with them, and a
//! flow with any [`Severity::Error`] cannot be published or executed. Drafts may be saved with
//! errors; that is what drafts are for.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::directory::{Directory, VoiceBotChoice, choose_voice_bot};
use crate::ids::{ExtensionId, FlowId, NodeId, PortId, TransferDestinationName, VoiceBotId};
use crate::model::{
    Block, BlockKind, CallHandlingChange, CalleeLanguage, DivertTarget, Flow, FlowDirection,
    GoToFlow, Inbound, IvrMenu, MAX_POOL_CONCURRENT, MAX_POOL_MEMBERS, MAX_POOL_WEIGHT,
    MatchVariable, Matcher, Node, NumberRange, NumericNumber, PickUpFrom, Ringing, ValueSource,
    VoicemailTarget, port, variable,
};
use crate::numbers::{self, NumberForm};

/// The longest a ring or menu timeout may be configured to, in seconds.
pub const MAX_RING_SECS: u16 = 600;
/// The longest a conversation with a voice bot may be set to last, in seconds, counted from the answer: four
/// hours. It is the one ceiling for a voice block in a flow and for the `max_secs` of a call placed through
/// the API, so there is one constant and one rule ([`check_voice_secs`]). Finite on purpose: a bot that never
/// ends is a call left up with nobody deciding anything, which on a call the organisation pays for is a bill
/// with no end.
pub const MAX_VOICE_SECS: u16 = 14_400;
/// How long a conversation with a voice bot lasts when nobody set it: ten minutes, what a voice block and a
/// placed call were limited to before the limit could be set.
pub const DEFAULT_VOICE_SECS: u16 = 600;

/// The rule every conversation length is held to: `asked` seconds is 1 to [`MAX_VOICE_SECS`], or this says
/// why it is not. Read as a signed integer so a negative or oversized number is refused with the rule.
pub fn check_voice_secs(asked: i64) -> Result<u16, &'static str> {
    match u16::try_from(asked) {
        Ok(seconds) if (1..=MAX_VOICE_SECS).contains(&seconds) => Ok(seconds),
        _ => Err("a conversation lasts 1 to 14400 seconds (four hours)"),
    }
}
/// The longest a Prepare bot block may keep a caller ringing while the bot gets ready.
pub const MAX_PREPARE_WAIT_SECS: u16 = 60;
/// The most characters a voice block's instructions may carry. Generous — it is a system prompt, and a
/// good one for a spoken menu describes the options and how to handle a caller who is unclear — but
/// bounded, because it is stored in every published version of the flow and sent on every call.
pub const MAX_VOICE_INSTRUCTIONS: usize = 4_000;
/// The most characters one spoken option's description may carry.
pub const MAX_OPTION_DESCRIPTION: usize = 400;
/// The most times a menu may repeat.
pub const MAX_MENU_ATTEMPTS: u8 = 10;
/// The longest a menu may wait for a key, in milliseconds.
pub const MAX_MENU_TIMEOUT_MS: u32 = 60_000;
/// The longest one part of a call's recording may run, in seconds: four hours.
///
/// The same ceiling the deployment puts on a call's own length, so a recording can cover a whole call
/// that is allowed to happen and no longer. It is a bound on a *part* rather than on storage — four
/// hours of eight-kilohertz mono is about 230 MB, which is why the number is a ceiling an author may
/// not exceed rather than a default anybody should pick.
pub const MAX_RECORDING_SECS: u32 = 14_400;

/// Why a caller's place in the line is not read out to them, as the editor and the API say it.
///
/// **A warning and not an error, because the rest of the announcement works.** The announcement's own
/// prompt is played to the waiting caller exactly as the queue asks, on exactly the interval it asks
/// for; the caller's *place in the line* is the one part of it that cannot be spoken, because speaking a
/// number needs number audio and there is none anywhere in this PBX. Prompts are recordings an
/// administrator uploads or has generated from text; nothing composes one from a digit at call time, and
/// the media engine's `play` takes a file, a stored prompt, a blob or a tone — never a number to read
/// out. So a queue that asks for the position gets its prompt and nothing else, and the position is
/// written to the call's own log line instead of to the caller.
///
/// It is said here rather than only in a log because here is where whoever turned the setting on will
/// read it: beside the queue block, at the moment they publish the flow that uses it.
const QUEUE_POSITION_IS_NOT_SPOKEN: &str = "this queue tells waiting callers their place in the line, and that place is not read out: \
     speaking a number needs number audio, which this release has none of. The announcement's own \
     prompt is played on schedule as usual and the caller's place is recorded against the call \
     instead. Turn the place off to stop this being said, or leave it on for the record";

/// How bad an issue is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Worth knowing; does not block publishing.
    Warning,
    /// Blocks publishing and execution.
    Error,
}

/// What is wrong, machine-readable for the editor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueCode {
    NoEntry,
    MultipleEntries,
    EntryHasInput,
    DuplicateNodeId,
    EdgeFromUnknownNode,
    EdgeToUnknownNode,
    UnknownPort,
    PortConnectedTwice,
    UnconnectedPort,
    Unreachable,
    InstantCycle,
    NoNumbers,
    InvalidNumber,
    /// An inbound number, or a block of numbers, that is an emergency number. A number a flow claims is
    /// matched before an organisation's phones reach their outbound flow, for every organisation, so the
    /// claim would take emergency calls.
    EmergencyNumberClaimed,
    InvalidRange,
    OverlappingRanges,
    /// A number, or a block of numbers, an inbound block claims that is not among the numbers the
    /// organisation owns. The numbers are added under Trunks first, so a trunk can be given them and a
    /// caller ID can be chosen from them.
    NumberNotOwned,
    UnknownSchedule,
    UnknownToggle,
    UnknownExtension,
    UnknownPrompt,
    UnknownMailbox,
    UnknownQueue,
    InvalidVariableName,
    ReadOnlyVariable,
    DuplicatePort,
    InvalidDigits,
    AmbiguousDigits,
    NoExtensions,
    OutOfRange,
    MixedDirections,
    NoDiallingPlan,
    NoTrunks,
    UnknownTrunk,
    /// A dial out lists trunks and also asks for every outbound trunk: one or the other.
    TrunksBesideEveryOutboundTrunk,
    /// A dial out to WhatsApp that also lists trunks or asks for every outbound trunk: a call goes one way.
    WhatsAppBesideTrunks,
    /// A dial out to WhatsApp whose business number is no E.164 number.
    InvalidWhatsAppNumber,
    /// A dial out to WhatsApp whose number form or caller ID is one the route would ignore: Meta takes E.164
    /// and the call presents the business number, so a block that says otherwise is wrong, not overridden.
    WhatsAppSetting,
    /// A dial out to WhatsApp from a business number that is not bound to WhatsApp, or holds no SIP password,
    /// so it takes `no_route` until it does. A warning, not an error: the number may be bound next.
    WhatsAppNumberCannotCall,
    /// A dial out asks for every outbound trunk while the organisation has none yet. A warning, not an
    /// error: the trunk may be added next, and until then a call takes `no_route`.
    NoOutboundTrunk,
    NoRingingExtension,
    NoExtensionMailbox,
    NoInstructions,
    NoOptions,
    NoVoiceBot,
    UnknownVoiceBot,
    /// A voice block's pool of bots is not one: it also names a single bot, has fewer than two bots, names one
    /// twice or names the operator's, or gives a bot a weight or a maximum outside the range.
    InvalidBotPool,
    /// A remote announcement names an announcement endpoint the organisation does not have.
    UnknownAnnouncementEndpoint,
    /// A go-to-flow block names a flow the organisation does not have.
    UnknownFlow,
    /// A go-to-flow block names a flow that takes calls the other way: an inbound flow's call cannot be
    /// handed to an outbound one, which expects the number its caller dialled out to.
    WrongFlowDirection,
    /// A go-to-flow block names the flow it is in, which would hand every call back to its own entry.
    GoesToItself,
    /// A go-to-flow block names a flow with no published version, so a call reaching the block takes
    /// `unavailable` until one is published. A warning, not an error: the flow may be published next.
    FlowNotLive,
    AmbiguousVoiceBot,
    /// The block names one of the organisation's bots, and the operator lets organisations use only the bot
    /// it provides, so a call reaching the block goes to the operator's bot instead. A warning, not an error.
    VoiceBotReplacedByOperators,
    BotUnderATranscript,
    /// A Listen step can be reached with another copy of the call's audio already running, or a Transcribe
    /// step with a listener's. The media engine holds one tee per call, so the second would replace the
    /// first without a word.
    TwoCopiesOfOneCall,
    /// A Listen step asks for stereo of one party. The channels are the two parties, so there is nothing for
    /// a second one to carry.
    ListenStereoNeedsBothParties,
    /// A voice block can be reached from a Translate step's `next` port. The media engine refuses to
    /// split a call it answered for a bot, so the translation could never start.
    BotUnderATranslation,
    /// Nothing a Translate step's `next` port leads to connects a second party, so there is nobody to
    /// translate to.
    TranslatesNothing,
    /// A Translate step's callee language is fixed and is the caller's own, so there is nothing to
    /// translate.
    SameTranslationLanguage,
    QueuePositionIsNotSpoken,
    /// A voice block narrows its bot to a transfer destination the organisation does not list.
    UnknownTransferDestination,
    /// A voice block names the same transfer destination twice.
    DuplicateTransferDestination,
    /// A cable leaves a voice block's `transferred` port. A transferred caller is with somebody else and
    /// no longer the flow's, so nothing may follow it: a hang-up drawn there would end the call the bot
    /// had just put through.
    TransferredPortConnected,
    /// A case compares `caller.number` with digits written without a `+` that cannot be an extension
    /// number. `caller.number` holds E.164 wherever the delivered number reads as one, so the case no
    /// longer matches a caller whose carrier left the `+` off. A warning, not an error: a flow published
    /// before `caller.number` was read into E.164 still runs.
    CallerNumberWithoutPlus,
}

/// One problem found in a flow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    pub severity: Severity,
    pub code: IssueCode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<PortId>,
    pub message: String,
}

/// Every issue found in a flow.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Validation {
    pub issues: Vec<Issue>,
}

impl Validation {
    /// Whether the flow may be published and executed: no errors, warnings allowed.
    pub fn is_publishable(&self) -> bool {
        self.issues
            .iter()
            .all(|issue| issue.severity == Severity::Warning)
    }

    /// Issues of one code, for tests and for the editor's grouping.
    pub fn with_code(&self, code: IssueCode) -> impl Iterator<Item = &Issue> {
        self.issues.iter().filter(move |issue| issue.code == code)
    }

    fn error(
        &mut self,
        code: IssueCode,
        node: Option<&NodeId>,
        port: Option<&PortId>,
        message: String,
    ) {
        self.push(Severity::Error, code, node, port, message);
    }

    fn warning(&mut self, code: IssueCode, node: Option<&NodeId>, message: String) {
        self.push(Severity::Warning, code, node, None, message);
    }

    fn push(
        &mut self,
        severity: Severity,
        code: IssueCode,
        node: Option<&NodeId>,
        port: Option<&PortId>,
        message: String,
    ) {
        self.issues.push(Issue {
            severity,
            code,
            node: node.cloned(),
            port: port.cloned(),
            message,
        });
    }
}

/// Check a flow's structure and every reference it makes into the directory.
///
/// A flow checked here does not know which of the organisation's flows it is, so a go-to-flow block naming
/// itself goes unnoticed; [`validate_as`] is the one for a flow that has an id.
pub fn validate(flow: &Flow, directory: &dyn Directory) -> Validation {
    validate_as(flow, None, directory)
}

/// [`validate`] for the flow `own`, which a go-to-flow block may not name.
pub fn validate_as(flow: &Flow, own: Option<&FlowId>, directory: &dyn Directory) -> Validation {
    let mut validation = Validation::default();
    let nodes = check_nodes(flow, &mut validation);
    check_edges(flow, &nodes, &mut validation);
    check_entry(flow, &mut validation);
    let reached = reachable(flow, &nodes);
    check_reachability(flow, &reached, &mut validation);
    check_instant_cycles(flow, &nodes, &mut validation);
    for node in &flow.nodes {
        check_block(&node.id, &node.block, directory, &mut validation);
        if let Block::GoToFlow(block) = &node.block {
            check_go_to_flow(
                &node.id,
                block,
                own,
                flow.direction(),
                directory,
                &mut validation,
            );
        }
    }
    check_own_mailboxes(flow, &nodes, &reached, directory, &mut validation);
    check_no_voice_block_under_a_transcript(flow, &nodes, &reached, &mut validation);
    check_one_copy_of_the_audio(flow, &nodes, &reached, &mut validation);
    check_translate_steps(flow, &nodes, &reached, &mut validation);
    validation
}

fn check_nodes<'flow>(
    flow: &'flow Flow,
    validation: &mut Validation,
) -> BTreeMap<&'flow NodeId, &'flow Block> {
    let mut nodes = BTreeMap::new();
    for node in &flow.nodes {
        if nodes.insert(&node.id, &node.block).is_some() {
            validation.error(
                IssueCode::DuplicateNodeId,
                Some(&node.id),
                None,
                format!("two blocks share the id {}", node.id),
            );
        }
    }
    nodes
}

fn check_edges(flow: &Flow, nodes: &BTreeMap<&NodeId, &Block>, validation: &mut Validation) {
    let mut connected: BTreeSet<(&NodeId, &PortId)> = BTreeSet::new();
    for edge in &flow.edges {
        let Some(block) = nodes.get(&edge.from) else {
            validation.error(
                IssueCode::EdgeFromUnknownNode,
                Some(&edge.from),
                Some(&edge.port),
                format!("a cable starts at {}, which does not exist", edge.from),
            );
            continue;
        };
        if !nodes.contains_key(&edge.to) {
            validation.error(
                IssueCode::EdgeToUnknownNode,
                Some(&edge.from),
                Some(&edge.port),
                format!("a cable leads to {}, which does not exist", edge.to),
            );
        }
        if !block.ports().contains(&edge.port) {
            validation.error(
                IssueCode::UnknownPort,
                Some(&edge.from),
                Some(&edge.port),
                format!(
                    "a {} block has no output called {}",
                    block.kind().as_str(),
                    edge.port
                ),
            );
            continue;
        }
        if edge.port.as_str() == crate::model::port::TRANSFERRED
            && matches!(block, Block::VoiceBot(_) | Block::VoiceMenu(_))
        {
            validation.error(
                IssueCode::TransferredPortConnected,
                Some(&edge.from),
                Some(&edge.port),
                "a caller the bot transferred is with somebody else and no longer the flow's, so \
                 nothing may follow transferred"
                    .to_owned(),
            );
        }
        if !connected.insert((&edge.from, &edge.port)) {
            validation.error(
                IssueCode::PortConnectedTwice,
                Some(&edge.from),
                Some(&edge.port),
                format!("output {} has more than one cable", edge.port),
            );
        }
    }
    for node in &flow.nodes {
        // A port the block answers for itself may be left unconnected; see `Block::optional_ports`.
        let optional = node.block.optional_ports();
        for port in node.block.ports() {
            if !connected.contains(&(&node.id, &port)) && !optional.contains(&port) {
                validation.error(
                    IssueCode::UnconnectedPort,
                    Some(&node.id),
                    Some(&port),
                    format!(
                        "output {port} is not connected; a call taking it would have nowhere to go"
                    ),
                );
            }
        }
    }
}

fn check_entry(flow: &Flow, validation: &mut Validation) {
    let entries: Vec<&Node> = flow.entries().collect();
    let ids: Vec<&NodeId> = entries.iter().map(|node| &node.id).collect();
    match entries.as_slice() {
        [] => validation.error(
            IssueCode::NoEntry,
            None,
            None,
            "the flow has no entry block, so no call can enter it".to_owned(),
        ),
        [_] => {}
        [first, rest @ ..] => {
            for entry in rest {
                // A flow going both ways would have two places a call could start and no single
                // answer to what it is, so the two are named apart.
                let mixed = entry.block.kind() != first.block.kind();
                let (code, message) = if mixed {
                    (
                        IssueCode::MixedDirections,
                        "a flow is either inbound or outbound, not both: an outbound call is a \
                         separate flow, which an inbound one can divert to"
                            .to_owned(),
                    )
                } else {
                    (
                        IssueCode::MultipleEntries,
                        "a flow has exactly one entry block; use a second flow instead".to_owned(),
                    )
                };
                validation.error(code, Some(&entry.id), None, message);
            }
        }
    }
    for edge in &flow.edges {
        if ids.contains(&&edge.to) {
            validation.error(
                IssueCode::EntryHasInput,
                Some(&edge.to),
                None,
                "nothing can lead into an entry block".to_owned(),
            );
        }
    }
}

/// The nodes a call can reach from an entry block.
fn reachable<'flow>(
    flow: &'flow Flow,
    nodes: &BTreeMap<&NodeId, &Block>,
) -> BTreeSet<&'flow NodeId> {
    let mut reached: BTreeSet<&NodeId> = BTreeSet::new();
    let mut pending: Vec<&NodeId> = flow.entries().map(|node| &node.id).collect();
    while let Some(node) = pending.pop() {
        if !reached.insert(node) {
            continue;
        }
        pending.extend(
            flow.edges
                .iter()
                .filter(|edge| &edge.from == node && nodes.contains_key(&edge.to))
                .map(|edge| &edge.to),
        );
    }
    reached
}

fn check_reachability(flow: &Flow, reached: &BTreeSet<&NodeId>, validation: &mut Validation) {
    for node in &flow.nodes {
        if node.block.kind() != BlockKind::Inbound && !reached.contains(&node.id) {
            validation.warning(
                IssueCode::Unreachable,
                Some(&node.id),
                "no call can reach this block".to_owned(),
            );
        }
    }
}

/// Which extension a call arriving at each node was ringing, for every reachable node: the ones it
/// could be (a flow can reach the same block from two different rings), or `None` when a call can get
/// there with no single phone having rung.
///
/// A forward walk to a fixed point, so a block after a ring keeps the answer across an announcement
/// or a menu on the way, and a loop settles instead of spinning: every node starts at "nothing rang
/// yet" and only ever gains possibilities, and `None` spreads from the entry along every path that
/// rings nothing.
fn ringing_extensions<'flow>(
    flow: &'flow Flow,
    nodes: &BTreeMap<&NodeId, &'flow Block>,
    reached: &BTreeSet<&NodeId>,
) -> BTreeMap<&'flow NodeId, Option<BTreeSet<&'flow ExtensionId>>> {
    let entries: BTreeSet<&NodeId> = flow.entries().map(|node| &node.id).collect();
    let mut known: BTreeMap<&NodeId, Option<BTreeSet<&ExtensionId>>> = flow
        .nodes
        .iter()
        .map(|node| {
            let start = if entries.contains(&node.id) {
                // A call that has just arrived has rung nothing.
                None
            } else {
                Some(BTreeSet::new())
            };
            (&node.id, start)
        })
        .collect();
    loop {
        let mut changed = false;
        for node in &flow.nodes {
            if entries.contains(&node.id) || !reached.contains(&node.id) {
                continue;
            }
            let mut arriving: Option<BTreeSet<&ExtensionId>> = Some(BTreeSet::new());
            let mut any = false;
            for edge in &flow.edges {
                if edge.to != node.id || !reached.contains(&edge.from) {
                    continue;
                }
                let Some(source) = nodes.get(&edge.from) else {
                    continue;
                };
                any = true;
                let carried = match source.ringing() {
                    Ringing::One(extension) => Some(BTreeSet::from([extension])),
                    Ringing::Several => None,
                    Ringing::Unchanged => known.get(&edge.from).cloned().flatten(),
                };
                arriving = match (arriving, carried) {
                    (Some(mut sofar), Some(more)) => {
                        sofar.extend(more);
                        Some(sofar)
                    }
                    _ => None,
                };
            }
            // A reachable node with no cable into it is an entry the flow has more than one of,
            // which `check_entry` refuses; nothing rang before it either way.
            if !any {
                arriving = None;
            }
            if known.get(&node.id) != Some(&arriving) {
                known.insert(&node.id, arriving);
                changed = true;
            }
        }
        if !changed {
            return known;
        }
    }
}

/// A voicemail block sent to its owner's mailbox needs an owner: refuse a flow where a call can reach
/// one without a single phone having rung, and say so when an extension that could have been ringing
/// has no mailbox of its own.
fn check_own_mailboxes(
    flow: &Flow,
    nodes: &BTreeMap<&NodeId, &Block>,
    reached: &BTreeSet<&NodeId>,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    let targets: Vec<&Node> = flow
        .nodes
        .iter()
        .filter(|node| {
            reached.contains(&node.id)
                && matches!(
                    &node.block,
                    Block::Voicemail(block) if block.mailbox == VoicemailTarget::RINGING_EXTENSION
                )
        })
        .collect();
    if targets.is_empty() {
        return;
    }
    let known = ringing_extensions(flow, nodes, reached);
    for node in targets {
        // An empty set is no owner either: a reachable node arrives at one only through a block that
        // rings, and nothing rang means nothing to name.
        let arriving = known
            .get(&node.id)
            .cloned()
            .flatten()
            .filter(|extensions| !extensions.is_empty());
        match arriving {
            None => validation.error(
                IssueCode::NoRingingExtension,
                Some(&node.id),
                None,
                "this records into the mailbox of the extension that was ringing, but a call can \
                 reach it with no one phone having rung: name a mailbox, or ring people one at a time"
                    .to_owned(),
            ),
            Some(extensions) => {
                for extension in extensions {
                    if directory.extension_mailbox(extension).is_none() {
                        validation.warning(
                            IssueCode::NoExtensionMailbox,
                            Some(&node.id),
                            format!(
                                "extension {extension} has no mailbox of its own, so a call that \
                                 rang it reaches this block with nowhere to leave a message"
                            ),
                        );
                    }
                }
            }
        }
    }
}

/// Refuse a flow that hands a caller to a bot while a transcript's tee is already copying the call's audio.
///
/// **A recording is no longer part of this rule.** siphon-rtp 0.15.4 records a call a bot has taken over
/// (the caller decoded on the left, the bot as rendered on the right) and carries one recording across the
/// takeover, a re-point and the hand-back, so `Record` before a bot is served and the whole conversation
/// lands in one part. Only a transcript is still refused.
///
/// **A transcript's tee still refuses a takeover**, and a takeover still refuses a tee. It used to be that
/// a takeover had no relay to hand back and a tee had no relay to copy from, so the two were exclusive
/// whichever came first. The engine now hands a single-leg takeover back, so a bot *followed* by a
/// transcript is fine: the flow asks for the audio back on the way into the step
/// (`BlockKind::needs_the_engines_audio`) and the tee taps the engine's own pipeline. What is still
/// refused is the other order, a tee already running when the bot arrives, and it is refused as a *state*
/// rather than as a pipeline choice. The engine's own words, in `engine/takeover/anchor.rs`:
///
/// > `ws-takeover-anchor-busy`: a recording, WebSocket tee, SIPREC subscription, DTMF block, echo or
/// > lawful-interception delivery runs on the engine's pipeline for this call, and handing the leg to a
/// > bot would stop it; stop it first
///
/// A live tee refuses a takeover (`engine/takeover.rs`, `ws-takeover-call-is-held`) and a live takeover
/// refuses a tee (`engine/tee.rs`: "a WebSocket-takeover call (ws_uri) has no relay path to tee; use one
/// or the other"). A recording is the exception the engine now makes for itself (see above); a transcript
/// is not.
///
/// **Port-sensitive, and that is the whole point.** A Transcribe step leaves by `next` with its tee
/// running or by `failed` with nothing attached, and only the first conflicts. Refusing everything
/// downstream of the block would forbid the one arrangement that works and is worth having: the voice
/// block on the `failed` port, so a caller still reaches the assistant when the transcript could not be
/// started.
///
/// A tee runs from its step to the end of the call and nothing stops it, so the property spreads along
/// every edge rather than only through instant blocks.
fn check_no_voice_block_under_a_transcript(
    flow: &Flow,
    nodes: &BTreeMap<&NodeId, &Block>,
    reached: &BTreeSet<&NodeId>,
    validation: &mut Validation,
) {
    let mut teed: BTreeSet<&NodeId> = BTreeSet::new();
    for _ in 0..=flow.nodes.len() {
        let mut changed = false;
        for edge in &flow.edges {
            if !reached.contains(&edge.from) {
                continue;
            }
            let Some(block) = nodes.get(&edge.from) else {
                continue;
            };
            // A tee starts on its step's own success port; its `failed` port attaches nothing.
            let success = edge.port.as_str() == port::NEXT;
            let carried = teed.contains(&edge.from)
                || (success && matches!(block.kind(), BlockKind::Transcribe));
            if carried && teed.insert(&edge.to) {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for node in &flow.nodes {
        if !is_a_voice_block(node.block.kind())
            || !reached.contains(&node.id)
            || !teed.contains(&node.id)
        {
            continue;
        }
        validation.error(
            IssueCode::BotUnderATranscript,
            Some(&node.id),
            None,
            "a call can reach this block with a transcript of it already running, and a bot and a \
             transcript cannot be on one call at the same time: the media engine refuses to hand a \
             leg to a bot while it is reading that leg's audio, because doing so would stop it \
             without saying so. Put the voice block on the step's failed port, attach it on a \
             different path, or attach it after the bot has finished"
                .to_owned(),
        );
    }
}

/// Whether a block starts a copy of the call's audio, and so takes the call's one tee.
///
/// **The one place the media engine's limit is written down, so lifting it is a change here.** siphon-sip
/// 1.25.0 and siphon-rtp 1.7.0 hold a single tee per call: a second `stream_start` of mode `tee` replaces the
/// first. Several tees addressed by a `stream_id` are merged upstream and not yet in a release this PBX
/// pins. When one is, delete [`check_one_copy_of_the_audio`], the runtime refusal in the adapter's
/// `start_listening`, and the `TwoCopiesOfOneCall` code, and give each copy its own `stream_id`.
fn takes_the_calls_tee(kind: BlockKind) -> bool {
    matches!(kind, BlockKind::Transcribe | BlockKind::Listen)
}

/// A Listen step may not be on one path with another copy of the audio, in either order.
///
/// Port-sensitive like [`check_no_voice_block_under_a_transcript`]: a step starts its copy on `next` and
/// attaches nothing on `failed`, so the arrangement worth having stays legal, a Transcribe on the Listen
/// step's `failed` port. Two Transcribe steps on one path are not this rule's business and stay as they
/// were: the adapter replaces the first with the second.
fn check_one_copy_of_the_audio(
    flow: &Flow,
    nodes: &BTreeMap<&NodeId, &Block>,
    reached: &BTreeSet<&NodeId>,
    validation: &mut Validation,
) {
    // The nodes a call can arrive at with a copy already running.
    let mut copied: BTreeSet<&NodeId> = BTreeSet::new();
    for _ in 0..=flow.nodes.len() {
        let mut changed = false;
        for edge in &flow.edges {
            if !reached.contains(&edge.from) {
                continue;
            }
            let Some(block) = nodes.get(&edge.from) else {
                continue;
            };
            let success = edge.port.as_str() == port::NEXT;
            let carried =
                copied.contains(&edge.from) || (success && takes_the_calls_tee(block.kind()));
            if carried && copied.insert(&edge.to) {
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for node in &flow.nodes {
        if !reached.contains(&node.id) || !copied.contains(&node.id) {
            continue;
        }
        let kind = node.block.kind();
        if !takes_the_calls_tee(kind) {
            continue;
        }
        // Two transcripts on a path stay as they were: only a listener makes this a conflict.
        let involves_a_listener = kind == BlockKind::Listen
            || flow.nodes.iter().any(|other| {
                other.block.kind() == BlockKind::Listen
                    && reached.contains(&other.id)
                    && flow_reaches_on_success(flow, &other.id, &node.id)
            });
        if !involves_a_listener {
            continue;
        }
        validation.error(
            IssueCode::TwoCopiesOfOneCall,
            Some(&node.id),
            None,
            "a call can reach this step with a copy of its audio already streaming out, and the media \
             engine holds one copy per call, so a listener and a transcript cannot share one: the second \
             would replace the first. Put this step on the other one's failed port, or on a different \
             path"
                .to_owned(),
        );
    }
}

/// Whether a call leaving `from` by its `next` port can come to `to`, by any path.
fn flow_reaches_on_success(flow: &Flow, from: &NodeId, to: &NodeId) -> bool {
    let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
    let mut pending: Vec<&NodeId> = flow
        .edges
        .iter()
        .filter(|edge| &edge.from == from && edge.port.as_str() == port::NEXT)
        .map(|edge| &edge.to)
        .collect();
    while let Some(node) = pending.pop() {
        if node == to {
            return true;
        }
        if !seen.insert(node) {
            continue;
        }
        pending.extend(
            flow.edges
                .iter()
                .filter(|edge| &edge.from == node)
                .map(|edge| &edge.to),
        );
    }
    false
}

/// What a Translate step needs of the flow below it.
///
/// Both walks start on the step's `next` port: its `failed` port means there is no translator and
/// nothing is split, so neither a bot nor a missing second party matters there.
///
/// **A voice block below a translation is refused** for the reason it is below a transcript: the media
/// engine refuses to split a call it answered for a bot. **A step that can reach no ring, queue, dial or
/// divert translates nothing**, because translation takes effect when a second party connects.
fn check_translate_steps(
    flow: &Flow,
    nodes: &BTreeMap<&NodeId, &Block>,
    reached: &BTreeSet<&NodeId>,
    validation: &mut Validation,
) {
    for node in &flow.nodes {
        let Block::Translate(block) = &node.block else {
            continue;
        };
        // Whatever is reachable from the step's `next` port, the step itself excluded unless a cycle
        // leads back to it.
        let mut below: BTreeSet<&NodeId> = BTreeSet::new();
        let mut pending: Vec<&NodeId> = flow
            .edges
            .iter()
            .filter(|edge| edge.from == node.id && edge.port.as_str() == port::NEXT)
            .map(|edge| &edge.to)
            .collect();
        while let Some(next) = pending.pop() {
            if !nodes.contains_key(next) || !below.insert(next) {
                continue;
            }
            pending.extend(
                flow.edges
                    .iter()
                    .filter(|edge| &edge.from == next)
                    .map(|edge| &edge.to),
            );
        }
        if reached.contains(&node.id) {
            for below_node in &flow.nodes {
                if below.contains(&below_node.id) && is_a_voice_block(below_node.block.kind()) {
                    validation.error(
                        IssueCode::BotUnderATranslation,
                        Some(&below_node.id),
                        None,
                        "a call can reach this block after a Translate step, and a bot and a \
                         translation cannot be on one call: the media engine refuses to split a call \
                         it answered for a bot. Put the voice block on the step's failed port or \
                         before the step"
                            .to_owned(),
                    );
                }
            }
        }
        let connects = flow.nodes.iter().any(|below_node| {
            below.contains(&below_node.id)
                && matches!(
                    below_node.block.kind(),
                    BlockKind::RingExtension
                        | BlockKind::RingGroup
                        | BlockKind::Queue
                        | BlockKind::DialOut
                        | BlockKind::Divert
                )
        });
        if !connects {
            validation.error(
                IssueCode::TranslatesNothing,
                Some(&node.id),
                Some(&PortId::from(port::NEXT)),
                "nothing after this step rings, queues or dials a second party, so there is nobody \
                 to translate to: connect its next port to a ring, a ring group, a queue, a dial out \
                 or a divert"
                    .to_owned(),
            );
        }
        if let CalleeLanguage::Fixed { language } = &block.callee_language
            && *language == block.caller_language
        {
            validation.error(
                IssueCode::SameTranslationLanguage,
                Some(&node.id),
                None,
                "the callee language is the caller's own, so there is nothing to translate"
                    .to_owned(),
            );
        }
    }
}

/// Whether this block hands the caller to a bot.
fn is_a_voice_block(kind: BlockKind) -> bool {
    matches!(kind, BlockKind::VoiceBot | BlockKind::VoiceMenu)
}

/// A cycle made only of instant blocks would loop without ever waiting for the caller. Find one with
/// a depth-first search over the instant-only subgraph.
fn check_instant_cycles(
    flow: &Flow,
    nodes: &BTreeMap<&NodeId, &Block>,
    validation: &mut Validation,
) {
    #[derive(Clone, Copy, PartialEq)]
    enum Mark {
        Visiting,
        Done,
    }
    let instant = |id: &NodeId| nodes.get(id).is_some_and(|block| block.kind().is_instant());
    let mut marks: BTreeMap<&NodeId, Mark> = BTreeMap::new();
    let mut reported: BTreeSet<&NodeId> = BTreeSet::new();
    for start in flow
        .nodes
        .iter()
        .map(|node| &node.id)
        .filter(|id| instant(id))
    {
        if marks.contains_key(start) {
            continue;
        }
        // Iterative DFS: (node, index of the next outgoing edge to try).
        let mut stack: Vec<(&NodeId, usize)> = vec![(start, 0)];
        marks.insert(start, Mark::Visiting);
        while let Some((node, next_edge)) = stack.last_mut() {
            let outgoing: Vec<&NodeId> = flow
                .edges
                .iter()
                .filter(|edge| &edge.from == *node && instant(&edge.to))
                .map(|edge| &edge.to)
                .collect();
            if let Some(&target) = outgoing.get(*next_edge) {
                *next_edge += 1;
                match marks.get(target) {
                    Some(Mark::Visiting) => {
                        if reported.insert(target) {
                            validation.error(
                                IssueCode::InstantCycle,
                                Some(target),
                                None,
                                "this block is part of a loop that never waits for the caller"
                                    .to_owned(),
                            );
                        }
                    }
                    Some(Mark::Done) => {}
                    None => {
                        marks.insert(target, Mark::Visiting);
                        stack.push((target, 0));
                    }
                }
            } else {
                let finished = *node;
                marks.insert(finished, Mark::Done);
                stack.pop();
            }
        }
    }
}

/// A go-to-flow block names a flow of the organisation, other than this one, that takes calls the same way.
fn check_go_to_flow(
    node: &NodeId,
    block: &GoToFlow,
    own: Option<&FlowId>,
    direction: Option<FlowDirection>,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    let here = Some(node);
    if own == Some(&block.flow) {
        validation.error(
            IssueCode::GoesToItself,
            here,
            None,
            "this block hands the call to the flow it is in, which would start it over".to_owned(),
        );
        return;
    }
    let Some(listing) = directory.flow(&block.flow) else {
        validation.error(
            IssueCode::UnknownFlow,
            here,
            None,
            format!("flow {} does not exist", block.flow),
        );
        return;
    };
    if direction.is_some_and(|direction| direction != listing.direction) {
        validation.error(
            IssueCode::WrongFlowDirection,
            here,
            None,
            format!(
                "flow {} takes {} calls and this flow takes the other kind: a call can only be handed to a flow that goes the same way",
                block.flow, listing.direction
            ),
        );
    }
    if !listing.live {
        validation.warning(
            IssueCode::FlowNotLive,
            here,
            format!(
                "flow {} has no published version yet, so a call reaching this block takes unavailable until it has",
                block.flow
            ),
        );
    }
}

#[allow(clippy::too_many_lines)] // one match arm per block kind, each a short rule
fn check_block(
    node: &NodeId,
    block: &Block,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    let here = Some(node);
    match block {
        Block::Inbound(inbound) => check_inbound(node, inbound, directory, validation),
        Block::TimeSchedule(block) => {
            if directory.schedule(&block.schedule).is_none() {
                validation.error(
                    IssueCode::UnknownSchedule,
                    here,
                    None,
                    format!("schedule {} does not exist", block.schedule),
                );
            }
        }
        Block::Override(block) => {
            if !directory.has_toggle(&block.toggle) {
                validation.error(
                    IssueCode::UnknownToggle,
                    here,
                    None,
                    format!("toggle {} does not exist", block.toggle),
                );
            }
        }
        Block::SetOverride(block) => {
            if !directory.has_toggle(&block.toggle) {
                validation.error(
                    IssueCode::UnknownToggle,
                    here,
                    None,
                    format!("toggle {} does not exist", block.toggle),
                );
            }
        }
        // A forward's target is judged when it is written, against the organisation's extensions and
        // dialling plan (an emergency number is refused there). All that can be said of the flow itself is
        // that what is written is a number at all, so a typo is found at publish and not on a phone.
        Block::SetCallHandling(block) => {
            if let CallHandlingChange::Forward { target, .. } = &block.change
                && !is_dialable(target.trim())
            {
                validation.error(
                    IssueCode::InvalidNumber,
                    here,
                    None,
                    format!("{target:?} is not somewhere to forward to: give an extension number or a number"),
                );
            }
        }
        Block::SetVariable(block) => {
            check_variable_name(node, &block.name, validation);
            if variable::RESERVED_PREFIXES
                .iter()
                .any(|prefix| block.name.starts_with(prefix))
            {
                validation.error(
                    IssueCode::ReadOnlyVariable,
                    here,
                    None,
                    format!("{} is built in and cannot be changed", block.name),
                );
            }
            if let ValueSource::Variable { name } = &block.value {
                check_variable_name(node, name, validation);
            }
        }
        Block::MatchVariable(block) => check_match(node, block, validation),
        Block::ExtensionStatus(block) => {
            if block.extensions.is_empty() {
                validation.error(
                    IssueCode::NoExtensions,
                    here,
                    None,
                    "choose at least one extension".to_owned(),
                );
            }
            if !(1..=99).contains(&block.threshold_percent) {
                validation.error(
                    IssueCode::OutOfRange,
                    here,
                    None,
                    "the threshold must be between 1 and 99 percent".to_owned(),
                );
            }
            for extension in &block.extensions {
                check_extension(node, extension, directory, validation);
            }
        }
        Block::Announcement(block) => check_prompt(node, &block.prompt, directory, validation),
        Block::RemoteAnnouncement(block) => {
            if !directory.has_announcement_endpoint(&block.endpoint) {
                validation.error(
                    IssueCode::UnknownAnnouncementEndpoint,
                    here,
                    None,
                    format!("announcement endpoint {} does not exist", block.endpoint),
                );
            }
        }
        Block::IvrMenu(menu) => check_menu(node, menu, directory, validation),
        Block::VoiceBot(block) => {
            check_bot_choice(
                node,
                block.bot.as_ref(),
                block.pool.as_ref(),
                directory,
                validation,
            );
            check_transfer_destinations(node, block.destinations.as_deref(), directory, validation);
            check_instructions(node, &block.instructions, validation);
            check_voice_timeout(node, block.max_secs, validation);
        }
        Block::PrepareVoiceBot(block) => {
            check_bot_choice(
                node,
                block.bot.as_ref(),
                block.pool.as_ref(),
                directory,
                validation,
            );
            if !(1..=MAX_PREPARE_WAIT_SECS).contains(&block.max_wait_secs) {
                validation.error(
                    IssueCode::OutOfRange,
                    Some(node),
                    None,
                    format!(
                        "a prepare bot block waits between 1 and {MAX_PREPARE_WAIT_SECS} seconds"
                    ),
                );
            }
        }
        Block::VoiceMenu(block) => {
            check_bot_choice(
                node,
                block.bot.as_ref(),
                block.pool.as_ref(),
                directory,
                validation,
            );
            check_transfer_destinations(node, block.destinations.as_deref(), directory, validation);
            check_instructions(node, &block.instructions, validation);
            check_voice_timeout(node, block.max_secs, validation);
            if block.options.is_empty() {
                validation.error(
                    IssueCode::NoOptions,
                    here,
                    None,
                    "a spoken menu needs at least one option: the options are what a caller may be \
                     routed to, so a menu with none can only ever take no match"
                        .to_owned(),
                );
            }
            // The two ports every spoken menu has of its own. An option allowed to take one of these
            // names would put the flow's own outcome under the bot's control: a model that answered
            // "unavailable" would route the call down the path drawn for a bot that had failed.
            let reserved = [
                crate::model::port::NO_MATCH,
                crate::model::port::UNAVAILABLE,
                crate::model::port::TRANSFERRED,
                crate::model::port::QUEUE_FAILOVER,
            ];
            let mut ports = BTreeSet::new();
            for option in &block.options {
                if reserved.contains(&option.port.as_str()) || !ports.insert(&option.port) {
                    validation.error(
                        IssueCode::DuplicatePort,
                        here,
                        Some(&option.port),
                        format!("two outputs are both called {}", option.port),
                    );
                }
                if option.port.as_str().trim().is_empty() {
                    validation.error(
                        IssueCode::DuplicatePort,
                        here,
                        Some(&option.port),
                        "an option needs a name: it is what the bot reports to choose it"
                            .to_owned(),
                    );
                }
                if option.description.chars().count() > MAX_OPTION_DESCRIPTION {
                    validation.error(
                        IssueCode::OutOfRange,
                        here,
                        Some(&option.port),
                        format!(
                            "an option's description may have at most {MAX_OPTION_DESCRIPTION} characters"
                        ),
                    );
                }
            }
        }
        Block::RingExtension(block) => {
            check_extension(node, &block.extension, directory, validation);
            check_ring_timeout(node, block.timeout_secs, validation);
        }
        // A directed pickup names an extension and is checked like any other reference to one. Group
        // pickup names nobody, so there is nothing here to be wrong: which calls it may take is settled
        // at the moment it runs, by the organisation the picking phone's own registration belongs to.
        Block::PickUp(block) => match &block.from {
            PickUpFrom::AnyExtension => {}
            PickUpFrom::Extension { extension } => {
                check_extension(node, extension, directory, validation);
            }
        },
        Block::DialOut(block) if block.whatsapp.is_some() => {
            check_dial_out_to_whatsapp(node, block, directory, validation);
        }
        Block::DialOut(block) => {
            if block.every_outbound_trunk {
                if !block.trunks.is_empty() {
                    validation.error(
                        IssueCode::TrunksBesideEveryOutboundTrunk,
                        here,
                        None,
                        "a dial out either lists its trunks or uses every outbound trunk, not both"
                            .to_owned(),
                    );
                } else if directory.forwarding_trunks().is_empty() {
                    validation.warning(
                        IssueCode::NoOutboundTrunk,
                        here,
                        "the organisation has no trunk that carries calls out yet, so a call reaching \
                         this block takes no route until one is added"
                            .to_owned(),
                    );
                }
            } else if block.trunks.is_empty() {
                validation.error(
                    IssueCode::NoTrunks,
                    here,
                    None,
                    "a dial out needs at least one trunk to place the call through".to_owned(),
                );
            }
            for trunk in &block.trunks {
                if !directory.has_trunk(trunk) {
                    validation.error(
                        IssueCode::UnknownTrunk,
                        here,
                        None,
                        format!("trunk {trunk} does not exist"),
                    );
                }
            }
            // What the caller dials is not known until the call, so this can only warn: a number dialled
            // with its + still goes out in E.164, anything else is refused when it is dialled.
            if directory.number_plan().is_none()
                && matches!(
                    block.number,
                    NumberForm::E164 | NumberForm::NationalDialling
                )
            {
                validation.warning(
                    IssueCode::NoDiallingPlan,
                    here,
                    "the organisation has no dialling plan, so only a number dialled with its + can be \
                     sent the way this block asks; set the country and its prefixes in Settings, or \
                     send numbers as dialled"
                        .to_owned(),
                );
            }
            check_ring_timeout(node, block.ring_secs, validation);
        }
        Block::Divert(block) => {
            match &block.target {
                DivertTarget::Extension(target) => {
                    check_extension(node, &target.extension, directory, validation);
                }
                DivertTarget::Number(target) => {
                    if !is_dialable(&target.number) {
                        validation.error(
                            IssueCode::InvalidNumber,
                            here,
                            None,
                            format!(
                                "{:?} is not a number to divert to: use digits, with an optional \
                                 leading +",
                                target.number
                            ),
                        );
                    } else {
                        // The number is written on the block, so whether it can be sent the way the
                        // trunk asks is known now rather than when a caller is waiting on it.
                        match numbers::outgoing(
                            directory.number_plan(),
                            &target.number,
                            &target.send_as,
                        ) {
                            Ok(_) => {}
                            // A warning, like the destination block's: the plan is set on another page,
                            // and setting it makes this divert work without touching the flow.
                            Err(numbers::Unwritable::NoDiallingPlan) => validation.warning(
                                IssueCode::NoDiallingPlan,
                                here,
                                format!(
                                    "the organisation has no dialling plan, so {:?} cannot be sent \
                                     the way this block asks and every call reaching it would fail; \
                                     set the country and its prefixes in Settings, write the number \
                                     with its +, or send it as dialled",
                                    target.number
                                ),
                            ),
                            Err(numbers::Unwritable::NoSuchForm) => validation.error(
                                IssueCode::InvalidNumber,
                                here,
                                None,
                                format!(
                                    "{:?} has no form like the one this block sends it in, so every \
                                     call reaching it would fail; send it as dialled or write it in \
                                     full",
                                    target.number
                                ),
                            ),
                        }
                    }
                    if target.trunks.is_empty() {
                        validation.error(
                            IssueCode::NoTrunks,
                            here,
                            None,
                            "a divert to a number outside needs at least one trunk to send it through"
                                .to_owned(),
                        );
                    }
                    for trunk in &target.trunks {
                        if !directory.has_trunk(trunk) {
                            validation.error(
                                IssueCode::UnknownTrunk,
                                here,
                                None,
                                format!("trunk {trunk} does not exist"),
                            );
                        }
                    }
                }
            }
            check_ring_timeout(node, block.ring_secs, validation);
        }
        Block::RingGroup(block) => {
            if block.extensions.is_empty() {
                validation.error(
                    IssueCode::NoExtensions,
                    here,
                    None,
                    "a ring group needs at least one extension".to_owned(),
                );
            }
            for extension in &block.extensions {
                check_extension(node, extension, directory, validation);
            }
            check_ring_timeout(node, block.timeout_secs, validation);
        }
        Block::Queue(block) => {
            match directory.queue(&block.queue) {
                None => validation.error(
                    IssueCode::UnknownQueue,
                    here,
                    None,
                    format!("queue {} does not exist", block.queue),
                ),
                // Read off the queue rather than off the block, because it is the queue's own setting:
                // the same queue reached from three flows is announced the same way in all three, and
                // whoever publishes any of them is the person who can turn it off.
                Some(queue) => {
                    if queue
                        .announcements
                        .as_ref()
                        .is_some_and(|announcements| announcements.position)
                    {
                        validation.warning(
                            IssueCode::QueuePositionIsNotSpoken,
                            here,
                            QUEUE_POSITION_IS_NOT_SPOKEN.to_owned(),
                        );
                    }
                }
            }
            if let Some(key) = block.breakout_key
                && !(key.is_ascii_digit() || key == '*' || key == '#')
            {
                validation.error(
                    IssueCode::InvalidDigits,
                    here,
                    None,
                    format!("{key:?} is not a key: use 0-9, * or #"),
                );
            }
        }
        // The mailbox a call resolves for itself is checked against the graph instead, by
        // `check_own_mailboxes`: there is no mailbox named here to look up.
        Block::Voicemail(block) => {
            if let Some(mailbox) = block.mailbox.named()
                && !directory.has_mailbox(mailbox)
            {
                validation.error(
                    IssueCode::UnknownMailbox,
                    here,
                    None,
                    format!("mailbox {mailbox} does not exist"),
                );
            }
        }
        Block::Destination => {
            if directory.number_plan().is_none() {
                validation.warning(
                    IssueCode::NoDiallingPlan,
                    here,
                    "the organisation has no dialling plan, so every call leaves by the other port; \
                     set the country and its prefixes in Settings"
                        .to_owned(),
                );
            }
        }
        // Whether the organisation has a recogniser set up is deliberately NOT checked here. A flow is
        // validated when it is drawn and published, and providers are configured on a page of their own:
        // refusing to publish a flow because nothing is set up yet would make the order of two unrelated
        // jobs matter, and a flow published while one was configured would not become invalid when it was
        // removed. The step reports it at the moment it runs instead, and takes its `failed` port, which
        // is why that port cannot be left unwired.
        Block::Transcribe(_) => {}
        // Which bot is checked as a voice block's is. Whether it is reachable is not checked, for the reason
        // the Transcribe arm gives: the step reports it when it runs and takes `failed`. A bot may come
        // before or after the step (the copy pauses under one), so there is no rule about voice blocks.
        Block::Listen(block) => {
            check_bot_choice(node, block.bot.as_ref(), None, directory, validation);
            if !(crate::model::MIN_LISTEN_SAMPLE_RATE..=crate::model::MAX_LISTEN_SAMPLE_RATE)
                .contains(&block.sample_rate)
                || !block
                    .sample_rate
                    .is_multiple_of(crate::model::LISTEN_SAMPLE_RATE_STEP)
            {
                validation.error(
                    IssueCode::OutOfRange,
                    here,
                    None,
                    format!(
                        "a listener's sample rate is a multiple of {} Hz from {} to {} Hz",
                        crate::model::LISTEN_SAMPLE_RATE_STEP,
                        crate::model::MIN_LISTEN_SAMPLE_RATE,
                        crate::model::MAX_LISTEN_SAMPLE_RATE
                    ),
                );
            }
            if block.channels == crate::model::ListenChannels::Stereo
                && block.direction != crate::model::ListenDirection::Both
            {
                validation.error(
                    IssueCode::ListenStereoNeedsBothParties,
                    here,
                    None,
                    "stereo puts one party on each channel, so it needs both parties: listen to both, \
                     or choose mono"
                        .to_owned(),
                );
            }
        }
        // Checked with the graph around it, in `check_translate_steps`: what matters is what follows.
        Block::Translate(_) => {}
        // Whether the deployment has anywhere to write a recording is deliberately NOT checked here,
        // for the reason the Transcribe arm above gives at length: it is not the flow's business, and a
        // flow published while it was configured would not become invalid when it was not. The step
        // reports it at the moment it runs and takes its `failed` port.
        Block::RecordCall(block) => {
            if let Some(prompt) = &block.announcement {
                check_prompt(node, prompt, directory, validation);
            }
            if block.max_secs == 0 || block.max_secs > MAX_RECORDING_SECS {
                validation.error(
                    IssueCode::OutOfRange,
                    here,
                    None,
                    format!("record for between 1 and {MAX_RECORDING_SECS} seconds at a time"),
                );
            }
        }
        // Checked by `check_go_to_flow`, which needs to know which flow this is.
        Block::GoToFlow(_) => {}
        // An entry block carries no settings, and a refusal names one of a fixed set of causes, so
        // there is nothing left to check on either.
        Block::Outbound | Block::Reject(_) | Block::HangUp => {}
    }
}

/// What the entry block claims: at least one claim of some kind, every number dialable, and every block
/// of numbers a real block that no other block of the same flow also holds.
///
/// Two blocks of one flow overlapping is refused here rather than left to the database, because the
/// author is looking at both of them: the database refuses an overlap with *another* flow's block, which
/// is the collision only it can see.
///
/// **No claim may be an emergency number of the organisation's own plan, nor 112 or 911.** The protection
/// for a caller is in the resolver, which sends a caller's own emergency number to its organisation's
/// outbound flow before any claim is looked at; this refusal is what keeps an organisation from publishing
/// a claim its own people could never reach, and keeps the two universal numbers out of the claims table
/// altogether, since a claim is matched for every organisation's callers. Other countries' short numbers
/// (100, 101, 110 and the like) stay claimable: they are ordinary numbers for an organisation whose plan
/// does not list them. Compared on digits, so `+112` is refused as `112` is. A block holds only numbers of
/// 7 to 15 digits, which neither universal number is, but an organisation's own plan may name a longer one.
/// The emergency numbers no flow may claim whatever the organisation's plan says: 112 is the European and
/// GSM number, answered on mobile networks nearly everywhere, and 911 the North American one.
pub const UNIVERSAL_EMERGENCY_NUMBERS: [&str; 2] = ["112", "911"];

fn check_inbound(
    node: &NodeId,
    inbound: &Inbound,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    let here = Some(node);
    let own = directory
        .number_plan()
        .map(|plan| plan.emergency_numbers.as_slice())
        .unwrap_or_default();
    let emergency: Vec<&str> = UNIVERSAL_EMERGENCY_NUMBERS
        .into_iter()
        .chain(own.iter().map(String::as_str))
        .collect();
    for number in &inbound.numbers {
        let digits = number.strip_prefix('+').unwrap_or(number);
        if emergency.contains(&digits) {
            validation.error(
                IssueCode::EmergencyNumberClaimed,
                here,
                None,
                format!(
                    "{number} is an emergency number, which a flow cannot claim: the organisation's own \
                     callers' emergency calls go out through its outbound flow, and 112 and 911 are \
                     emergency numbers for everyone"
                ),
            );
        }
    }
    for range in &inbound.ranges {
        let Ok((first, last)) = range.bounds() else {
            continue;
        };
        if let Some(number) = emergency.iter().find(|number| {
            NumericNumber::parse(number).is_some_and(|value| {
                value.digit_count == first.digit_count
                    && first.value <= value.value
                    && value.value <= last.value
            })
        }) {
            validation.error(
                IssueCode::EmergencyNumberClaimed,
                here,
                None,
                format!(
                    "the block {}-{} holds the emergency number {number}, which a flow cannot claim",
                    range.from, range.to
                ),
            );
        }
    }
    // A warning rather than an error, since a go-to-flow block in another flow can hand calls to this one
    // without it claiming any number. Whether one does is not something this flow can see.
    if inbound.numbers.is_empty() && inbound.ranges.is_empty() && !inbound.catch_all {
        validation.warning(
            IssueCode::NoNumbers,
            here,
            "the inbound block claims no number, so this flow is reached only from other flows' go-to-flow blocks; add a number, a block of numbers, or every other number to take calls directly"
                .to_owned(),
        );
    }
    if let Some(owned) = directory.owned_numbers() {
        for number in &inbound.numbers {
            if owned.owns(number) == Some(false) {
                validation.error(
                    IssueCode::NumberNotOwned,
                    here,
                    None,
                    format!(
                        "{number} is not one of the organisation's numbers: add it under Trunks first, \
                         then claim it here"
                    ),
                );
            }
        }
        for range in &inbound.ranges {
            if let Ok((first, last)) = range.bounds()
                && !owned.covers(first.value, last.value)
            {
                validation.error(
                    IssueCode::NumberNotOwned,
                    here,
                    None,
                    format!(
                        "the block {}-{} is not all among the organisation's numbers: add it under \
                         Trunks first, then claim it here",
                        range.from, range.to
                    ),
                );
            }
        }
    }
    for number in &inbound.numbers {
        if !is_dialable(number) {
            validation.error(
                IssueCode::InvalidNumber,
                here,
                None,
                format!("{number:?} is not a number: use digits, optionally starting with +"),
            );
        }
    }
    let mut spans: Vec<(NumericNumber, NumericNumber, &NumberRange)> = Vec::new();
    for range in &inbound.ranges {
        match range.bounds() {
            Ok((first, last)) => {
                // Values, not digits: an end may not start with `0`, so a value says which number it
                // is and two numbers of different lengths cannot share one.
                if let Some((_, _, other)) = spans
                    .iter()
                    .find(|(start, end, _)| start.value <= last.value && first.value <= end.value)
                {
                    validation.error(
                        IssueCode::OverlappingRanges,
                        here,
                        None,
                        format!(
                            "the block {}-{} overlaps the block {}-{}; a number leads to one flow",
                            range.from, range.to, other.from, other.to
                        ),
                    );
                }
                spans.push((first, last, range));
            }
            Err(fault) => validation.error(
                IssueCode::InvalidRange,
                here,
                None,
                format!(
                    "{}-{} is not a block of numbers: {fault}",
                    range.from, range.to
                ),
            ),
        }
    }
}

/// Whether `number` is something a call can be placed to: an optional `+` and one to 32 digits.
pub fn is_dialable(number: &str) -> bool {
    let digits = number.strip_prefix('+').unwrap_or(number);
    !digits.is_empty() && digits.len() <= 32 && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// A voice block names one bot, or a pool of them, or none; this checks whichever it is.
///
/// A block that names one bot or none is checked exactly as it always was ([`check_voice_bot`]). A pool is
/// checked member by member, each as a block naming that bot would be, and as a whole: two or more bots,
/// each once, weights and maximums in range. **A pool and a single bot together is an error**, because a
/// block that says both has no answer to "which one wins".
fn check_bot_choice(
    node: &NodeId,
    named: Option<&VoiceBotId>,
    pool: Option<&crate::model::BotPool>,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    let Some(pool) = pool else {
        check_voice_bot(node, named, directory, validation);
        return;
    };
    let invalid = |validation: &mut Validation, message: String| {
        validation.error(IssueCode::InvalidBotPool, Some(node), None, message);
    };
    if named.is_some() {
        invalid(
            validation,
            "this block names a single bot and a pool of bots: keep one of them".to_owned(),
        );
    }
    if pool.members.len() < 2 {
        invalid(
            validation,
            "a pool needs at least two bots; to use one bot, name it instead".to_owned(),
        );
    }
    if pool.members.len() > MAX_POOL_MEMBERS {
        invalid(
            validation,
            format!("a pool may have at most {MAX_POOL_MEMBERS} bots"),
        );
    }
    // The operator lets organisations use only its own bot, so a call reaching this block goes there and the
    // pool is not consulted: said once, as a block naming one of the organisation's bots is told.
    if !directory.organisations_may_add_bots() {
        validation.warning(
            IssueCode::VoiceBotReplacedByOperators,
            Some(node),
            "the operator lets organisations use only the voice bot it provides, so a call reaching \
             this block goes to that bot, not to the pool"
                .to_owned(),
        );
        return;
    }
    let mut seen = BTreeSet::new();
    for member in &pool.members {
        if member.bot.is_operator() {
            invalid(
                validation,
                "the operator's bot cannot be part of a pool: it has no id of its own to count calls \
                 against"
                    .to_owned(),
            );
        } else if !directory.has_voice_bot(&member.bot) {
            validation.error(
                IssueCode::UnknownVoiceBot,
                Some(node),
                None,
                format!(
                    "voice bot {} does not exist, so the pool cannot use it; choose one of this \
                     organisation's bots",
                    member.bot
                ),
            );
        }
        if !seen.insert(&member.bot) {
            invalid(
                validation,
                format!("voice bot {} is in the pool twice", member.bot),
            );
        }
        if !(1..=MAX_POOL_WEIGHT).contains(&member.weight) {
            invalid(
                validation,
                format!(
                    "voice bot {} has a weight outside 1 to {MAX_POOL_WEIGHT}",
                    member.bot
                ),
            );
        }
        if member
            .max_concurrent
            .is_some_and(|most| !(1..=MAX_POOL_CONCURRENT).contains(&most))
        {
            invalid(
                validation,
                format!(
                    "voice bot {} may hold between 1 and {MAX_POOL_CONCURRENT} calls at once",
                    member.bot
                ),
            );
        }
    }
}

/// A voice block needs a bot to hand the caller to, and which bot that is comes from the block and the
/// organisation's bots together: [`choose_voice_bot`] decides it, and the executor asks the same
/// function, so every issue raised here is a call that would take the block's `unavailable` port.
///
/// The three refusals are not equally the author's fault, so they are not equally severe:
///
///   * **no bot at all** is a warning. The flow is right and the bot can be set up after it is drawn;
///     what the canvas owes the author is a note saying why such a call would take `unavailable`.
///   * **a bot that is gone** is an error. Something was named and is not there, which no amount of
///     configuring later makes right — the block has to name a bot that exists.
///   * **naming the operator's bot (`"operator"`) when the operator provides none** is an error, for the
///     same reason as a bot that is gone: something specific was asked for and is not there.
///   * **naming none while there are several** is an error, and it is the one this rule exists for. A
///     version drawn before a flow could say which bot keeps working while there is one to mean; once
///     there are two, guessing would send calls to whichever bot was made first. Publishing forces the
///     choice instead.
fn check_voice_bot(
    node: &NodeId,
    named: Option<&VoiceBotId>,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    match choose_voice_bot(named, directory) {
        // The operator lets organisations use only its own bot, and this block names one of the
        // organisation's. **Allowed, with a warning, rather than refused.** The call resolves to the
        // operator's bot whatever the block names (`choose_voice_bot` decides that at call time), so refusing
        // would protect nothing: it would only stop an organisation publishing an unrelated change to a flow
        // drawn before the setting was turned off, and would make the setting break flows instead of steering
        // their calls. The warning says where the call really goes, so nobody is misled by the name on the
        // block.
        VoiceBotChoice::ProvidedByOperator(_)
            if named.is_some_and(|bot| !bot.is_operator()) && !directory.organisations_may_add_bots() =>
        {
            validation.warning(
                IssueCode::VoiceBotReplacedByOperators,
                Some(node),
                "the operator lets organisations use only the voice bot it provides, so a call reaching \
                 this block goes to that bot, not to the one the block names"
                    .to_owned(),
            )
        }
        // The operator's bot is a bot like any other to a call, so a block that reaches it is publishable and
        // owes the author no note: it works.
        VoiceBotChoice::This(_) | VoiceBotChoice::ProvidedByOperator(_) => {}
        VoiceBotChoice::OperatorBotRequiredButNoneProvided => validation.warning(
            IssueCode::NoVoiceBot,
            Some(node),
            "the operator lets organisations use only the voice bot it provides, and it provides none at \
             the moment, so a call reaching this block takes its unavailable port"
                .to_owned(),
        ),
        VoiceBotChoice::NothingConfigured => validation.warning(
            IssueCode::NoVoiceBot,
            Some(node),
            "this organisation has no voice bot, and the operator provides none, so a call reaching \
             this block takes its unavailable port; add one on the Voice bots page"
                .to_owned(),
        ),
        VoiceBotChoice::OperatorBotNamedButNoneProvided => validation.error(
            IssueCode::UnknownVoiceBot,
            Some(node),
            None,
            "this block names the operator's voice bot, and the operator provides none, so a call \
             reaching it takes its unavailable port; choose one of this organisation's bots or leave \
             the bot unset"
                .to_owned(),
        ),
        VoiceBotChoice::Gone(bot) => validation.error(
            IssueCode::UnknownVoiceBot,
            Some(node),
            None,
            format!(
                "voice bot {bot} does not exist, so a call reaching this block takes its unavailable \
                 port; choose one of this organisation's bots"
            ),
        ),
        VoiceBotChoice::Ambiguous(bots) => validation.error(
            IssueCode::AmbiguousVoiceBot,
            Some(node),
            None,
            format!(
                "this block does not say which voice bot to use and this organisation has {bots}, so \
                 there is nothing to resolve it to: choose one"
            ),
        ),
    }
}

/// A voice block that narrows its bot to some of the organisation's transfer destinations names only ones the
/// organisation lists, each once. Errors, because a name that is not there narrows the bot to nothing the flow
/// meant: the bot would simply not be told it, and a flow drawn to send callers to `support` would offer none.
fn check_transfer_destinations(
    node: &NodeId,
    names: Option<&[TransferDestinationName]>,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    let Some(names) = names else {
        return;
    };
    let mut seen = std::collections::BTreeSet::new();
    for name in names {
        if !seen.insert(name) {
            validation.error(
                IssueCode::DuplicateTransferDestination,
                Some(node),
                None,
                format!("transfer destination {name} is named twice"),
            );
        } else if !directory.has_transfer_destination(name) {
            validation.error(
                IssueCode::UnknownTransferDestination,
                Some(node),
                None,
                format!(
                    "this organisation has no transfer destination {name}; add it in Settings, or leave it \
                     out of this block"
                ),
            );
        }
    }
}

fn check_instructions(node: &NodeId, instructions: &str, validation: &mut Validation) {
    if instructions.trim().is_empty() {
        validation.error(
            IssueCode::NoInstructions,
            Some(node),
            None,
            "say what the bot is for: these instructions are the whole of what it knows about this \
             call"
                .to_owned(),
        );
    }
    if instructions.chars().count() > MAX_VOICE_INSTRUCTIONS {
        validation.error(
            IssueCode::OutOfRange,
            Some(node),
            None,
            format!("instructions may have at most {MAX_VOICE_INSTRUCTIONS} characters"),
        );
    }
}

fn check_voice_timeout(node: &NodeId, max_secs: u16, validation: &mut Validation) {
    if let Err(rule) = check_voice_secs(i64::from(max_secs)) {
        validation.error(
            IssueCode::OutOfRange,
            Some(node),
            None,
            format!("a voice block's maximum conversation is out of range: {rule}"),
        );
    }
}

fn check_variable_name(node: &NodeId, name: &str, validation: &mut Validation) {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.' || byte == b'-'
        });
    if !valid {
        validation.error(
            IssueCode::InvalidVariableName,
            Some(node),
            None,
            format!("{name:?} is not a variable name: use letters, digits, _, . and -"),
        );
    }
}

fn check_match(node: &NodeId, block: &MatchVariable, validation: &mut Validation) {
    check_variable_name(node, &block.name, validation);
    let mut seen = BTreeSet::new();
    for case in &block.cases {
        if block.name == variable::CALLER_NUMBER
            && let Some(value) = written_without_its_plus(&case.matcher)
        {
            validation.warning(
                IssueCode::CallerNumberWithoutPlus,
                Some(node),
                format!(
                    "caller.number holds the caller's number in E.164 (+ and the country code) wherever it \
                     reads as one, so {value} matches no such caller; write it with its + and country code, \
                     match caller.national for the national form, or caller.delivered for the number exactly \
                     as the carrier sent it"
                ),
            );
        }
        if case.port.as_str() == crate::model::port::NO_MATCH || !seen.insert(&case.port) {
            validation.error(
                IssueCode::DuplicatePort,
                Some(node),
                Some(&case.port),
                format!("two outputs are both called {}", case.port),
            );
        }
    }
}

/// The first value `matcher` compares `caller.number` with that is digits written without a `+` and cannot
/// be an extension: one beginning with `0` (a national or international prefix, which `caller.number` no
/// longer carries once a plan reads it), or one longer than the longest extension. A prefix is held to
/// three digits rather than seven, since a country code and the start of a number are that short; a
/// shorter one is as likely to be the start of an extension range.
fn written_without_its_plus(matcher: &Matcher) -> Option<&str> {
    let looks_international = |value: &str, shortest: usize| {
        !value.is_empty()
            && value.bytes().all(|byte| byte.is_ascii_digit())
            && (value.starts_with('0') || value.len() >= shortest)
    };
    // An extension is at most six digits, so seven is the shortest whole number that cannot be one.
    const LONGER_THAN_AN_EXTENSION: usize = 7;
    const A_COUNTRY_AND_MORE: usize = 3;
    match matcher {
        Matcher::Equals { value } => {
            looks_international(value, LONGER_THAN_AN_EXTENSION).then_some(value.as_str())
        }
        Matcher::OneOf { values } => values
            .iter()
            .find(|value| looks_international(value, LONGER_THAN_AN_EXTENSION))
            .map(String::as_str),
        Matcher::StartsWith { prefix } => {
            looks_international(prefix, A_COUNTRY_AND_MORE).then_some(prefix.as_str())
        }
    }
}

fn check_menu(
    node: &NodeId,
    menu: &IvrMenu,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    let here = Some(node);
    check_prompt(node, &menu.prompt, directory, validation);
    if let Some(prompt) = &menu.invalid_prompt {
        check_prompt(node, prompt, directory, validation);
    }
    if !(1..=MAX_MENU_ATTEMPTS).contains(&menu.attempts) {
        validation.error(
            IssueCode::OutOfRange,
            here,
            None,
            format!("a menu is heard between 1 and {MAX_MENU_ATTEMPTS} times"),
        );
    }
    for (label, value) in [
        ("the response timeout", menu.response_timeout_ms),
        ("the digit timeout", menu.digit_timeout_ms),
    ] {
        if value == 0 || value > MAX_MENU_TIMEOUT_MS {
            validation.error(
                IssueCode::OutOfRange,
                here,
                None,
                format!(
                    "{label} must be between 1 ms and {} s",
                    MAX_MENU_TIMEOUT_MS / 1000
                ),
            );
        }
    }
    let mut ports = BTreeSet::new();
    let reserved = [crate::model::port::NO_INPUT, crate::model::port::INVALID];
    for option in &menu.options {
        if reserved.contains(&option.port.as_str()) || !ports.insert(&option.port) {
            validation.error(
                IssueCode::DuplicatePort,
                here,
                Some(&option.port),
                format!("two outputs are both called {}", option.port),
            );
        }
        let valid = !option.digits.is_empty()
            && option.digits.len() <= 8
            && option
                .digits
                .chars()
                .all(|key| key.is_ascii_digit() || key == '*' || key == '#');
        if !valid {
            validation.error(
                IssueCode::InvalidDigits,
                here,
                Some(&option.port),
                format!(
                    "{:?} is not a key sequence: use 0-9, * and #",
                    option.digits
                ),
            );
        }
    }
    for (index, option) in menu.options.iter().enumerate() {
        for other in menu.options.iter().skip(index + 1) {
            if option.digits.starts_with(&other.digits) || other.digits.starts_with(&option.digits)
            {
                validation.error(
                    IssueCode::AmbiguousDigits,
                    here,
                    Some(&other.port),
                    format!(
                        "keys {} and {} overlap, so the menu could not tell them apart",
                        option.digits, other.digits
                    ),
                );
            }
        }
    }
}

fn check_prompt(
    node: &NodeId,
    prompt: &crate::ids::PromptId,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    if !directory.has_prompt(prompt) {
        validation.error(
            IssueCode::UnknownPrompt,
            Some(node),
            None,
            format!("prompt {prompt} does not exist"),
        );
    }
}

fn check_extension(
    node: &NodeId,
    extension: &crate::ids::ExtensionId,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    if !directory.has_extension(extension) {
        validation.error(
            IssueCode::UnknownExtension,
            Some(node),
            None,
            format!("extension {extension} does not exist"),
        );
    }
}

/// A dial out that goes to a WhatsApp user: no trunk beside it, a business number that is a number, the one
/// number form and caller ID the route honours, and (as a warning) a business number that can place a call.
fn check_dial_out_to_whatsapp(
    node: &NodeId,
    block: &crate::model::DialOut,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    let here = Some(node);
    let Some(route) = &block.whatsapp else {
        return;
    };
    if block.every_outbound_trunk || !block.trunks.is_empty() {
        validation.error(
            IssueCode::WhatsAppBesideTrunks,
            here,
            None,
            "a dial out either goes to a WhatsApp user or through trunks, not both".to_owned(),
        );
    }
    let is_e164 = route.business_number.starts_with('+')
        && NumericNumber::parse(&route.business_number).is_some();
    if !is_e164 {
        validation.error(
            IssueCode::InvalidWhatsAppNumber,
            here,
            None,
            format!(
                "{:?} is not a business number: give + and the full international number",
                route.business_number
            ),
        );
    } else if !directory.whatsapp_number_places_calls(&route.business_number) {
        validation.warning(
            IssueCode::WhatsAppNumberCannotCall,
            here,
            format!(
                "{} is not bound to WhatsApp with its SIP password stored, so a call reaching this block \
                 takes no route until it is: bind it and paste its password under WhatsApp",
                route.business_number
            ),
        );
    }
    if block.number != NumberForm::E164 {
        validation.error(
            IssueCode::WhatsAppSetting,
            here,
            None,
            "WhatsApp takes numbers in E.164 only: set the number form to E.164".to_owned(),
        );
    }
    if block.caller_id != crate::model::CallerId::Trunk {
        validation.error(
            IssueCode::WhatsAppSetting,
            here,
            None,
            "a call to WhatsApp presents its business number and nothing else: set the caller ID to the \
             trunk's own number, which here is the business number"
                .to_owned(),
        );
    }
    check_ring_timeout(node, block.ring_secs, validation);
}

fn check_ring_timeout(node: &NodeId, timeout_secs: u16, validation: &mut Validation) {
    if timeout_secs == 0 || timeout_secs > MAX_RING_SECS {
        validation.error(
            IssueCode::OutOfRange,
            Some(node),
            None,
            format!("ring for between 1 and {MAX_RING_SECS} seconds"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::directory::{MailboxSettings, StaticDirectory};
    use crate::ids::{ExtensionId, MailboxId, PromptId, ScheduleId, ToggleId};
    use crate::model::{
        Announcement, Edge, ExtensionStatus, Inbound, IvrOption, MatchCase, Matcher, Node,
        Override, Position, RingExtension, RingGroup, RingStrategy, SetVariable, TimeSchedule,
        Voicemail, port,
    };
    use crate::numbers::NumberPlan;
    use crate::schedule::{Schedule, ZoneName};

    fn directory() -> StaticDirectory {
        StaticDirectory::new()
            .with_extension("204", true)
            .with_prompt("menu", 6000)
            .with_prompt("closed", 3000)
            .with_mailbox("general", MailboxSettings::default())
            .with_toggle("night", false)
            .with_schedule(
                "office",
                Schedule {
                    name: "Office".to_owned(),
                    time_zone: ZoneName::new("UTC").expect("zone"),
                    weekly: vec![],
                    holidays: vec![],
                },
            )
    }

    fn node(id: &str, block: Block) -> Node {
        Node {
            id: NodeId::from(id),
            position: Position::default(),
            label: None,
            block,
        }
    }

    fn edge(from: &str, port: &str, to: &str) -> Edge {
        Edge {
            from: NodeId::from(from),
            port: PortId::from(port),
            to: NodeId::from(to),
        }
    }

    fn inbound() -> Block {
        Block::Inbound(Inbound {
            numbers: vec!["+15550100".to_owned()],
            ..Inbound::default()
        })
    }

    fn menu(options: &[(&str, &str)]) -> Block {
        Block::IvrMenu(IvrMenu {
            prompt: PromptId::from("menu"),
            attempts: 3,
            response_timeout_ms: 5000,
            digit_timeout_ms: 3000,
            invalid_prompt: None,
            options: options
                .iter()
                .map(|(port, digits)| IvrOption {
                    port: PortId::from(*port),
                    digits: (*digits).to_owned(),
                })
                .collect(),
        })
    }

    /// inbound → schedule → (inside) extension 204 → voicemail; outside/holiday → closed → voicemail.
    fn good_flow() -> Flow {
        Flow {
            name: "Main line".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "hours",
                    Block::TimeSchedule(TimeSchedule {
                        schedule: ScheduleId::from("office"),
                    }),
                ),
                node(
                    "reception",
                    Block::RingExtension(RingExtension {
                        extension: ExtensionId::from("204"),
                        timeout_secs: 20,
                    }),
                ),
                node(
                    "closed",
                    Block::Announcement(Announcement {
                        prompt: PromptId::from("closed"),
                    }),
                ),
                node(
                    "vm",
                    Block::Voicemail(Voicemail {
                        mailbox: VoicemailTarget::Mailbox(MailboxId::from("general")),
                    }),
                ),
            ],
            edges: vec![
                edge("in", port::NEXT, "hours"),
                edge("hours", port::INSIDE, "reception"),
                edge("hours", port::OUTSIDE, "closed"),
                edge("hours", port::HOLIDAY, "closed"),
                edge("reception", port::NO_ANSWER, "vm"),
                edge("reception", port::BUSY, "vm"),
                edge("reception", port::UNAVAILABLE, "vm"),
                edge("closed", port::NEXT, "vm"),
            ],
        }
    }

    fn codes(validation: &Validation) -> Vec<IssueCode> {
        validation.issues.iter().map(|issue| issue.code).collect()
    }

    /// The settings of the queue a [`queue_line`] flow waits in, staffed by the one extension
    /// [`directory`] has. Split from [`directory_with_a_queue`] so a test can change one field of them
    /// and leave the rest alone.
    fn queue_settings() -> crate::queue::QueueSettings {
        crate::queue::QueueSettings {
            name: "Sales".to_owned(),
            strategy: crate::queue::QueueStrategy::Linear,
            max_wait_secs: 120,
            join_when_empty: true,
            leave_when_empty: false,
            hold_music: None,
            announcements: None,
            agent_ring_secs: 20,
            agent_retry_secs: 5,
            wrap_up_secs: 10,
            members: vec![crate::queue::QueueMember {
                extension: ExtensionId::from("204"),
                priority: 1,
                dynamic: false,
            }],
        }
    }

    /// The queue a [`queue_line`] flow waits in, staffed by the one extension [`directory`] has.
    fn directory_with_a_queue() -> StaticDirectory {
        directory().with_queue("sales", queue_settings())
    }

    /// inbound → `waiting` → voicemail, with every one of `waiting`'s ports wired to that mailbox.
    /// `waiting` is whichever block is passed, so a queue and the ring group that stands in for it are
    /// compared on one graph rather than on two that could differ in some other way.
    fn queue_line(waiting: Block) -> Flow {
        let ports = waiting.ports();
        let mut edges = vec![edge("in", port::NEXT, "waiting")];
        edges.extend(
            ports
                .iter()
                .map(|port| edge("waiting", port.as_str(), "vm")),
        );
        Flow {
            name: "Sales line".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node("waiting", waiting),
                node(
                    "vm",
                    Block::Voicemail(Voicemail {
                        mailbox: VoicemailTarget::Mailbox(MailboxId::from("general")),
                    }),
                ),
            ],
            edges,
        }
    }

    /// A flow holding a queue publishes, exactly as the same line rung instead of queued does.
    ///
    /// **The ring group beside it is the positive control and is the whole value of this test.** It is
    /// the same graph, built by the same helper, with every one of its output ports wired to the same
    /// mailbox, so neither half can pass for a reason about the fixture. Both halves are asserted as
    /// *no errors at all* rather than as "no queue error", which is what would still have passed against
    /// the refusal this replaced only if nothing else had been wrong with the graph.
    #[test]
    fn a_flow_with_a_queue_publishes_just_as_a_ring_group_does() {
        let queued = queue_line(Block::Queue(crate::model::QueueBlock {
            queue: crate::ids::QueueId::from("sales"),
            breakout_key: Some('0'),
        }));
        let validation = validate(&queued, &directory_with_a_queue());
        assert_eq!(
            validation.issues,
            vec![],
            "a queue runs on a live call now, so nothing is said about it at all"
        );
        assert!(validation.is_publishable());

        // The control: the same line, rung rather than queued, is publishable too — so "publishable"
        // here is not a validator that has stopped checking anything.
        let rung = queue_line(Block::RingGroup(RingGroup {
            extensions: vec![ExtensionId::from("204")],
            strategy: RingStrategy::All,
            timeout_secs: 20,
        }));
        assert_eq!(validate(&rung, &directory_with_a_queue()).issues, vec![]);
    }

    /// **A ring-all queue whose tier holds Teams users and phones publishes**: one offer rings both, each leg
    /// with its own media profile (siphon-sip 1.15.1). It used to be refused. The control shows the same
    /// block still checked: naming a queue that does not exist is refused, so the silence above is not a
    /// validator that has stopped looking at queues.
    #[test]
    fn a_ring_all_queue_mixing_teams_users_and_phones_in_one_tier_publishes() {
        use crate::queue::{QueueMember, QueueStrategy};
        let member = |extension: &str, priority: u8| QueueMember {
            extension: ExtensionId::from(extension),
            priority,
            dynamic: extension == "206",
        };
        let validate_queue = |queue: &str, strategy: QueueStrategy, members: Vec<QueueMember>| {
            let directory = directory()
                .with_extension("205", false)
                .with_extension("206", false)
                .with_teams_line("205")
                .with_teams_line("206")
                .with_queue(
                    "sales",
                    crate::queue::QueueSettings {
                        strategy,
                        members,
                        ..queue_settings()
                    },
                );
            validate(
                &queue_line(Block::Queue(crate::model::QueueBlock {
                    queue: crate::ids::QueueId::from(queue),
                    breakout_key: None,
                })),
                &directory,
            )
        };
        for (strategy, members) in [
            (
                QueueStrategy::RingAll,
                vec![member("204", 1), member("206", 1)],
            ),
            (
                QueueStrategy::RingAll,
                vec![member("205", 1), member("206", 1)],
            ),
            (
                QueueStrategy::Linear,
                vec![member("204", 1), member("205", 1)],
            ),
        ] {
            let validation = validate_queue("sales", strategy, members.clone());
            assert_eq!(validation.issues, vec![], "{strategy:?} {members:?}");
        }
        let unknown = validate_queue(
            "nobody",
            QueueStrategy::RingAll,
            vec![member("204", 1), member("206", 1)],
        );
        assert_eq!(
            unknown.with_code(IssueCode::UnknownQueue).count(),
            1,
            "{:?}",
            unknown.issues
        );
    }

    /// A queue that reads callers their place in the line says so, because that place is not spoken.
    ///
    /// Warning and not error, and the same queue with the place turned off says nothing — which is the
    /// positive control: without it this would pass identically against a check that warned about every
    /// queue there is, or about every announcement.
    #[test]
    fn a_queue_that_announces_a_callers_place_says_that_the_place_is_not_read_out() {
        let with_position = |position: bool| {
            directory().with_queue(
                "sales",
                crate::queue::QueueSettings {
                    announcements: Some(crate::queue::QueueAnnouncements {
                        every_secs: 30,
                        position,
                        prompt: Some(PromptId::from("welcome")),
                    }),
                    ..queue_settings()
                },
            )
        };
        let flow = queue_line(Block::Queue(crate::model::QueueBlock {
            queue: crate::ids::QueueId::from("sales"),
            breakout_key: None,
        }));

        let validation = validate(&flow, &with_position(true));
        let issue = validation
            .with_code(IssueCode::QueuePositionIsNotSpoken)
            .next()
            .expect("the warning about the unspoken place");
        assert_eq!(issue.severity, Severity::Warning);
        assert_eq!(issue.node, Some(NodeId::from("waiting")));
        assert!(
            validation.is_publishable(),
            "a warning never blocks publishing: {:#?}",
            validation.issues
        );
        // It has to say what the caller does hear and what becomes of the place, or it is a warning an
        // operator can do nothing with.
        assert!(issue.message.contains("prompt"), "{}", issue.message);
        assert!(issue.message.contains("recorded"), "{}", issue.message);

        assert_eq!(
            validate(&flow, &with_position(false)).issues,
            vec![],
            "the same queue announcing without the place says nothing"
        );
    }

    #[test]
    fn a_complete_flow_is_publishable_with_no_issues() {
        let validation = validate(&good_flow(), &directory());
        assert_eq!(validation.issues, vec![]);
        assert!(validation.is_publishable());
    }

    #[test]
    fn an_unconnected_port_blocks_publishing() {
        let mut flow = good_flow();
        flow.edges
            .retain(|edge| edge.port.as_str() != port::HOLIDAY);
        let validation = validate(&flow, &directory());
        let issue = validation
            .with_code(IssueCode::UnconnectedPort)
            .next()
            .expect("an unconnected-port issue");
        assert_eq!(issue.node, Some(NodeId::from("hours")));
        assert_eq!(issue.port, Some(PortId::from(port::HOLIDAY)));
        assert!(!validation.is_publishable());
    }

    #[test]
    fn a_flow_needs_exactly_one_entry_and_nothing_leads_into_it() {
        let mut flow = good_flow();
        flow.nodes.retain(|node| node.id.as_str() != "in");
        flow.edges.retain(|edge| edge.from.as_str() != "in");
        assert!(codes(&validate(&flow, &directory())).contains(&IssueCode::NoEntry));

        let mut flow = good_flow();
        flow.nodes.push(node("in2", inbound()));
        flow.edges.push(edge("in2", port::NEXT, "hours"));
        flow.edges.push(edge("closed", port::NEXT, "in"));
        flow.edges
            .retain(|edge| !(edge.from.as_str() == "closed" && edge.to.as_str() == "vm"));
        let found = codes(&validate(&flow, &directory()));
        assert!(found.contains(&IssueCode::MultipleEntries));
        assert!(found.contains(&IssueCode::EntryHasInput));
    }

    #[test]
    fn broken_cables_are_reported() {
        let mut flow = good_flow();
        flow.edges.push(edge("ghost", port::NEXT, "vm"));
        flow.edges.push(edge("closed", "sideways", "vm"));
        flow.edges.push(edge("hours", port::INSIDE, "vm"));
        let mut to_nowhere = good_flow();
        to_nowhere.edges[0].to = NodeId::from("nowhere");
        let found = codes(&validate(&flow, &directory()));
        assert!(found.contains(&IssueCode::EdgeFromUnknownNode));
        assert!(found.contains(&IssueCode::UnknownPort));
        assert!(found.contains(&IssueCode::PortConnectedTwice));
        assert!(
            codes(&validate(&to_nowhere, &directory())).contains(&IssueCode::EdgeToUnknownNode)
        );
    }

    #[test]
    fn duplicate_node_ids_are_errors() {
        let mut flow = good_flow();
        flow.nodes.push(node("vm", Block::HangUp));
        assert!(codes(&validate(&flow, &directory())).contains(&IssueCode::DuplicateNodeId));
    }

    #[test]
    fn an_unreachable_block_is_only_a_warning() {
        let mut flow = good_flow();
        flow.nodes.push(node("orphan", Block::HangUp));
        let validation = validate(&flow, &directory());
        assert_eq!(codes(&validation), vec![IssueCode::Unreachable]);
        assert!(validation.is_publishable());
    }

    #[test]
    fn a_loop_of_instant_blocks_is_refused() {
        let flow = Flow {
            name: "Spin".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "a",
                    Block::Override(Override {
                        toggle: ToggleId::from("night"),
                    }),
                ),
                node(
                    "b",
                    Block::Override(Override {
                        toggle: ToggleId::from("night"),
                    }),
                ),
            ],
            edges: vec![
                edge("in", port::NEXT, "a"),
                edge("a", port::NORMAL, "b"),
                edge("a", port::OVERRIDE, "b"),
                edge("b", port::NORMAL, "a"),
                edge("b", port::OVERRIDE, "a"),
            ],
        };
        assert!(codes(&validate(&flow, &directory())).contains(&IssueCode::InstantCycle));
    }

    #[test]
    fn a_menu_looping_back_to_itself_is_fine_because_it_waits() {
        let flow = Flow {
            name: "Menu".to_owned(),
            nodes: vec![node("in", inbound()), node("menu", menu(&[("again", "9")]))],
            edges: vec![
                edge("in", port::NEXT, "menu"),
                edge("menu", "again", "menu"),
                edge("menu", port::NO_INPUT, "menu"),
                edge("menu", port::INVALID, "menu"),
            ],
        };
        assert_eq!(validate(&flow, &directory()).issues, vec![]);
    }

    #[test]
    fn references_must_exist_in_the_directory() {
        let flow = Flow {
            name: "Refs".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "s",
                    Block::TimeSchedule(TimeSchedule {
                        schedule: ScheduleId::from("nope"),
                    }),
                ),
                node(
                    "o",
                    Block::Override(Override {
                        toggle: ToggleId::from("nope"),
                    }),
                ),
                node(
                    "r",
                    Block::RingExtension(RingExtension {
                        extension: ExtensionId::from("999"),
                        timeout_secs: 20,
                    }),
                ),
                node(
                    "a",
                    Block::Announcement(Announcement {
                        prompt: PromptId::from("nope"),
                    }),
                ),
                node(
                    "v",
                    Block::Voicemail(Voicemail {
                        mailbox: VoicemailTarget::Mailbox(MailboxId::from("nope")),
                    }),
                ),
            ],
            edges: vec![],
        };
        let found = codes(&validate(&flow, &directory()));
        for expected in [
            IssueCode::UnknownSchedule,
            IssueCode::UnknownToggle,
            IssueCode::UnknownExtension,
            IssueCode::UnknownPrompt,
            IssueCode::UnknownMailbox,
        ] {
            assert!(
                found.contains(&expected),
                "missing {expected:?} in {found:?}"
            );
        }
    }

    #[test]
    fn inbound_numbers_must_be_dialable() {
        let flow = Flow {
            name: "Numbers".to_owned(),
            nodes: vec![
                node(
                    "in",
                    Block::Inbound(Inbound {
                        numbers: vec!["+15550100".to_owned(), "call-me".to_owned(), "+".to_owned()],
                        ..Inbound::default()
                    }),
                ),
                node("bye", Block::HangUp),
            ],
            edges: vec![edge("in", port::NEXT, "bye")],
        };
        let validation = validate(&flow, &directory());
        assert_eq!(validation.with_code(IssueCode::InvalidNumber).count(), 2);

        let empty = Flow {
            name: "No numbers".to_owned(),
            nodes: vec![
                node("in", Block::Inbound(Inbound::default())),
                node("bye", Block::HangUp),
            ],
            edges: vec![edge("in", port::NEXT, "bye")],
        };
        assert_eq!(
            codes(&validate(&empty, &directory())),
            vec![IssueCode::NoNumbers]
        );
    }

    /// The entry block with only `inbound`'s claim replaced, so each test below differs from a
    /// publishable flow in exactly the claim it is about.
    fn claiming(inbound: Inbound) -> Flow {
        Flow {
            name: "Claims".to_owned(),
            nodes: vec![
                node("in", Block::Inbound(inbound)),
                node("bye", Block::HangUp),
            ],
            edges: vec![edge("in", port::NEXT, "bye")],
        }
    }

    fn block_of(from: &str, to: &str) -> NumberRange {
        NumberRange {
            from: from.to_owned(),
            to: to.to_owned(),
        }
    }

    #[test]
    fn a_block_of_numbers_or_every_other_number_is_a_claim_of_its_own() {
        // Each of the three ways of claiming publishes on its own: the positive control for the
        // NoNumbers test above, which would otherwise pass with the new claims ignored entirely.
        for inbound in [
            Inbound {
                numbers: vec!["+15550100".to_owned()],
                ..Inbound::default()
            },
            Inbound {
                ranges: vec![block_of("+15550140", "+15550149")],
                ..Inbound::default()
            },
            Inbound {
                catch_all: true,
                ..Inbound::default()
            },
        ] {
            let flow = claiming(inbound);
            assert_eq!(
                codes(&validate(&flow, &directory())),
                vec![],
                "{:?}",
                flow.nodes[0].block
            );
        }
    }

    #[test]
    fn a_block_of_numbers_needs_two_numbers_of_one_length_that_count_upwards() {
        for (range, reason) in [
            (block_of("+1555014", "+15550149"), "the first is too short"),
            (block_of("+15550140", "+1555014"), "the last is too short"),
            (
                block_of("+15550140", "+155501490"),
                "the ends are different lengths",
            ),
            (block_of("+15550149", "+15550140"), "it counts downwards"),
            (
                block_of("+1555abc0", "+15550149"),
                "the first is not digits",
            ),
            (
                block_of("+05550140", "+05550149"),
                "a leading zero makes the value ambiguous",
            ),
            (block_of("201", "299"), "an extension is not in a block"),
        ] {
            let flow = claiming(Inbound {
                ranges: vec![range],
                ..Inbound::default()
            });
            assert_eq!(
                codes(&validate(&flow, &directory())),
                vec![IssueCode::InvalidRange],
                "{reason}"
            );
        }
    }

    #[test]
    fn a_flow_may_claim_only_numbers_the_organisation_owns() {
        use crate::directory::OwnedNumbers;
        // 15550100 and the block 15550140-15550149 are the organisation's, and 15550150 is the next block
        // that touches it, so a flow block across both is still all owned.
        let owned = OwnedNumbers::new([
            (15550100, 15550100),
            (15550140, 15550149),
            (15550150, 15550159),
        ]);
        let owning = directory().with_owned_numbers(owned);
        // The positive control: what is owned validates clean, so the refusals below are the list at work
        // and not a claim that nothing could pass.
        let inside = claiming(Inbound {
            numbers: vec!["+15550100".to_owned(), "15550100".to_owned()],
            ranges: vec![block_of("+15550145", "+15550155")],
            ..Inbound::default()
        });
        assert_eq!(codes(&validate(&inside, &owning)), Vec::<IssueCode>::new());
        for (claim, reason) in [
            (
                Inbound {
                    numbers: vec!["+15550101".to_owned()],
                    ..Inbound::default()
                },
                "a number beside an owned one",
            ),
            (
                Inbound {
                    ranges: vec![block_of("+15550135", "+15550145")],
                    ..Inbound::default()
                },
                "a block starting outside the owned one",
            ),
            (
                Inbound {
                    ranges: vec![block_of("+15550150", "+15550160")],
                    ..Inbound::default()
                },
                "a block running past the owned one",
            ),
        ] {
            assert_eq!(
                codes(&validate(&claiming(claim), &owning)),
                vec![IssueCode::NumberNotOwned],
                "{reason}"
            );
        }
        // An organisation that owns nothing may claim nothing, which is also what the message points at.
        let nothing = directory().with_owned_numbers(OwnedNumbers::default());
        let validation = validate(&inside, &nothing);
        assert!(validation.issues.iter().any(|issue| {
            issue.code == IssueCode::NumberNotOwned && issue.message.contains("Trunks")
        }));
        // A number the list cannot hold (an extension-length or leading-zero one) and a directory never
        // given a list are not held to it.
        let unholdable = claiming(Inbound {
            numbers: vec!["100".to_owned(), "0201234567".to_owned()],
            ..Inbound::default()
        });
        assert_eq!(
            codes(&validate(&unholdable, &owning)),
            Vec::<IssueCode>::new()
        );
        assert_eq!(
            codes(&validate(&inside, &directory())),
            Vec::<IssueCode>::new()
        );
    }

    /// A Dutch organisation's plan: 112 is its emergency number, and 911 is not.
    fn dutch_plan() -> crate::numbers::NumberPlan {
        crate::numbers::NumberPlan {
            country_code: "31".to_owned(),
            national_prefix: "0".to_owned(),
            international_prefix: "00".to_owned(),
            emergency_numbers: vec!["112".to_owned()],
            premium_prefixes: Vec::new(),
            extension_digits: 6,
        }
    }

    #[test]
    fn a_flow_may_not_claim_112_911_or_an_emergency_number_of_its_own_plan() {
        // 112 and 911 are refused whatever the plan says: 911 for a Dutch organisation, and both for one
        // with no plan at all.
        let own_plan = |plan: crate::numbers::NumberPlan| directory().with_number_plan(plan);
        for number in ["112", "911"] {
            let flow = claiming(Inbound {
                numbers: vec![number.to_owned()],
                ..Inbound::default()
            });
            assert_eq!(
                codes(&validate(&flow, &directory())),
                vec![IssueCode::EmergencyNumberClaimed],
                "{number} with no plan"
            );
        }
        for (number, plan) in [
            ("112", dutch_plan()),
            ("911", dutch_plan()),
            // The digits decide, not the spelling: a `+` in front changes nothing.
            ("+911", dutch_plan()),
            // A number only the organisation's own plan names as an emergency number.
            (
                "1414",
                crate::numbers::NumberPlan {
                    emergency_numbers: vec!["112".to_owned(), "1414".to_owned()],
                    ..dutch_plan()
                },
            ),
        ] {
            let flow = claiming(Inbound {
                numbers: vec![number.to_owned()],
                ..Inbound::default()
            });
            let validation = validate(&flow, &own_plan(plan));
            assert_eq!(
                codes(&validation),
                vec![IssueCode::EmergencyNumberClaimed],
                "{number}"
            );
            assert!(!validation.is_publishable(), "{number}");
        }

        // The control: the same flow claiming an ordinary number publishes, and so do 1414 and another
        // country's short emergency numbers (101, 110, 000) for an organisation whose plan does not name them.
        for number in ["+15550100", "1414", "4711", "101", "110", "000"] {
            let flow = claiming(Inbound {
                numbers: vec![number.to_owned()],
                ..Inbound::default()
            });
            let validation = validate(&flow, &own_plan(dutch_plan()));
            assert!(
                validation.is_publishable(),
                "{number}: {:?}",
                validation.issues
            );
            assert!(
                codes(&validation).is_empty(),
                "{number}: {:?}",
                validation.issues
            );
        }
    }

    #[test]
    fn a_block_of_numbers_may_not_hold_an_emergency_number_of_its_own_plan() {
        // No country's emergency number is long enough to be inside a block (7 to 15 digits), but an
        // organisation's own plan may name a longer one.
        let plan = crate::numbers::NumberPlan {
            emergency_numbers: vec!["112".to_owned(), "15550145".to_owned()],
            ..dutch_plan()
        };
        let flow = claiming(Inbound {
            ranges: vec![block_of("+15550140", "+15550149")],
            ..Inbound::default()
        });
        assert_eq!(
            codes(&validate(
                &flow,
                &directory().with_number_plan(plan.clone())
            )),
            vec![IssueCode::EmergencyNumberClaimed]
        );
        // The control: the block beside it, which holds no emergency number, publishes.
        let beside = claiming(Inbound {
            ranges: vec![block_of("+15550150", "+15550159")],
            ..Inbound::default()
        });
        assert!(codes(&validate(&beside, &directory().with_number_plan(plan))).is_empty());
    }

    #[test]
    fn neither_universal_emergency_number_can_be_inside_a_block() {
        for number in UNIVERSAL_EMERGENCY_NUMBERS {
            assert!(
                crate::model::NumericNumber::parse(number).is_none(),
                "{number} reads as a number a block could hold"
            );
        }
    }

    #[test]
    fn two_blocks_of_one_flow_may_not_claim_the_same_number() {
        let flow = claiming(Inbound {
            ranges: vec![
                block_of("+15550140", "+15550149"),
                block_of("+15550145", "+15550159"),
            ],
            ..Inbound::default()
        });
        assert_eq!(
            codes(&validate(&flow, &directory())),
            vec![IssueCode::OverlappingRanges]
        );

        // Adjacent blocks touch without overlapping, and blocks of different lengths never meet: both
        // publish, so the check above is refusing an overlap rather than any second block.
        for ranges in [
            vec![
                block_of("+15550140", "+15550149"),
                block_of("+15550150", "+15550159"),
            ],
            vec![
                block_of("+15550140", "+15550149"),
                block_of("+155501400", "+155501499"),
            ],
        ] {
            let flow = claiming(Inbound {
                ranges,
                ..Inbound::default()
            });
            assert_eq!(codes(&validate(&flow, &directory())), vec![]);
        }
    }

    #[test]
    fn menu_keys_must_be_valid_unique_and_unambiguous() {
        let flow = Flow {
            name: "Menu".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "menu",
                    menu(&[
                        ("a", "1"),
                        ("b", "12"),
                        ("c", "x"),
                        ("a", "3"),
                        ("no_input", "4"),
                    ]),
                ),
            ],
            edges: vec![],
        };
        let found = codes(&validate(&flow, &directory()));
        assert!(
            found.contains(&IssueCode::AmbiguousDigits),
            "1 is a prefix of 12"
        );
        assert!(found.contains(&IssueCode::InvalidDigits), "x is not a key");
        assert_eq!(
            found
                .iter()
                .filter(|code| **code == IssueCode::DuplicatePort)
                .count(),
            2,
            "a repeated and a reserved port name"
        );
    }

    #[test]
    fn menu_numbers_must_be_in_range() {
        let mut block = menu(&[("a", "1")]);
        if let Block::IvrMenu(menu) = &mut block {
            menu.attempts = 0;
            menu.response_timeout_ms = 0;
            menu.digit_timeout_ms = MAX_MENU_TIMEOUT_MS + 1;
        }
        let flow = Flow {
            name: "Menu".to_owned(),
            nodes: vec![node("in", inbound()), node("menu", block)],
            edges: vec![],
        };
        let validation = validate(&flow, &directory());
        assert_eq!(validation.with_code(IssueCode::OutOfRange).count(), 3);
    }

    #[test]
    fn built_in_variables_are_read_only_and_names_are_checked() {
        let flow = Flow {
            name: "Vars".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "set",
                    Block::SetVariable(SetVariable {
                        name: variable::CALLER_NUMBER.to_owned(),
                        value: ValueSource::Static {
                            value: "x".to_owned(),
                        },
                    }),
                ),
                node(
                    "bad",
                    Block::SetVariable(SetVariable {
                        name: "has space".to_owned(),
                        value: ValueSource::Variable {
                            name: String::new(),
                        },
                    }),
                ),
            ],
            edges: vec![],
        };
        let found = codes(&validate(&flow, &directory()));
        assert!(found.contains(&IssueCode::ReadOnlyVariable));
        assert_eq!(
            found
                .iter()
                .filter(|code| **code == IssueCode::InvalidVariableName)
                .count(),
            2
        );
    }

    #[test]
    fn match_cases_need_distinct_ports() {
        let flow = Flow {
            name: "Match".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "m",
                    Block::MatchVariable(MatchVariable {
                        name: "language".to_owned(),
                        cases: vec![
                            MatchCase {
                                port: PortId::from("nl"),
                                matcher: Matcher::Equals {
                                    value: "nl".to_owned(),
                                },
                            },
                            MatchCase {
                                port: PortId::from("nl"),
                                matcher: Matcher::Equals {
                                    value: "be".to_owned(),
                                },
                            },
                        ],
                    }),
                ),
            ],
            edges: vec![],
        };
        assert!(codes(&validate(&flow, &directory())).contains(&IssueCode::DuplicatePort));
    }

    #[test]
    fn groups_and_status_blocks_need_members_and_sane_numbers() {
        let flow = Flow {
            name: "Groups".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "g",
                    Block::RingGroup(RingGroup {
                        extensions: vec![],
                        strategy: RingStrategy::All,
                        timeout_secs: MAX_RING_SECS + 1,
                    }),
                ),
                node(
                    "s",
                    Block::ExtensionStatus(ExtensionStatus {
                        extensions: vec![],
                        threshold_percent: 100,
                    }),
                ),
            ],
            edges: vec![],
        };
        let validation = validate(&flow, &directory());
        assert_eq!(validation.with_code(IssueCode::NoExtensions).count(), 2);
        assert_eq!(validation.with_code(IssueCode::OutOfRange).count(), 2);
    }

    /// inbound -> a ring group of `extensions` -> hang up on every failure.
    fn ring_group_of(extensions: &[&str]) -> Flow {
        Flow {
            name: "Group".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "group",
                    Block::RingGroup(RingGroup {
                        extensions: extensions.iter().copied().map(ExtensionId::from).collect(),
                        strategy: RingStrategy::All,
                        timeout_secs: 20,
                    }),
                ),
                node("bye", Block::HangUp),
            ],
            edges: vec![
                edge("in", port::NEXT, "group"),
                edge("group", port::NO_ANSWER, "bye"),
                edge("group", port::BUSY, "bye"),
                edge("group", port::UNAVAILABLE, "bye"),
            ],
        }
    }

    /// 201 and 202 ring phones; 205 and 206 ring Teams users.
    fn directory_with_teams_users() -> StaticDirectory {
        directory()
            .with_extension("201", true)
            .with_extension("202", true)
            .with_extension("205", false)
            .with_extension("206", false)
            .with_teams_line("205")
            .with_teams_line("206")
    }

    /// **A ring of Teams users and phones together publishes**, as each kind alone does: one dial rings both,
    /// each leg with its own media profile (siphon-sip 1.15.1). It used to be refused. The control is the same
    /// group naming an extension that does not exist, which is refused on the same node, so the silence is
    /// not a validator that has stopped looking at ring groups.
    #[test]
    fn a_ring_of_teams_users_and_phones_together_publishes_as_each_kind_alone_does() {
        let directory = directory_with_teams_users();
        for extensions in [
            &["201", "205", "202"][..],
            &["205", "206"][..],
            &["201", "202"][..],
            &["205"][..],
        ] {
            let validation = validate(&ring_group_of(extensions), &directory);
            assert_eq!(validation.issues, vec![], "{extensions:?}");
            assert!(validation.is_publishable(), "{extensions:?}");
        }
        let unknown = validate(&ring_group_of(&["201", "205", "299"]), &directory);
        assert!(!unknown.is_publishable(), "{:?}", unknown.issues);
        assert!(
            unknown
                .issues
                .iter()
                .any(
                    |issue| issue.node.as_ref().map(NodeId::as_str) == Some("group")
                        && issue.severity == Severity::Error
                ),
            "{:?}",
            unknown.issues
        );
    }

    fn directory_with_own_mailboxes() -> StaticDirectory {
        directory()
            .with_extension("201", true)
            .with_extension("202", true)
            .with_mailbox("vm-204", MailboxSettings::default())
            .with_mailbox("vm-201", MailboxSettings::default())
            .with_extension_mailbox("204", "vm-204")
            .with_extension_mailbox("201", "vm-201")
    }

    fn own_mailbox() -> Block {
        Block::Voicemail(Voicemail {
            mailbox: VoicemailTarget::RINGING_EXTENSION,
        })
    }

    /// inbound -> ring `extension` -> (every failure port) the ringing extension's own mailbox.
    fn ring_then_own_mailbox(extension: &str) -> Flow {
        Flow {
            name: "Desk".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "desk",
                    Block::RingExtension(RingExtension {
                        extension: ExtensionId::from(extension),
                        timeout_secs: 20,
                    }),
                ),
                node("vm", own_mailbox()),
            ],
            edges: vec![
                edge("in", port::NEXT, "desk"),
                edge("desk", port::NO_ANSWER, "vm"),
                edge("desk", port::BUSY, "vm"),
                edge("desk", port::UNAVAILABLE, "vm"),
            ],
        }
    }

    #[test]
    fn the_ringing_extensions_own_mailbox_is_publishable_after_a_ring() {
        let validation = validate(
            &ring_then_own_mailbox("204"),
            &directory_with_own_mailboxes(),
        );
        assert_eq!(validation.issues, vec![]);
        assert!(validation.is_publishable());
    }

    #[test]
    fn the_ringing_extensions_own_mailbox_survives_a_prompt_on_the_way() {
        let mut flow = ring_then_own_mailbox("204");
        flow.nodes.push(node(
            "sorry",
            Block::Announcement(Announcement {
                prompt: PromptId::from("closed"),
            }),
        ));
        for edge in &mut flow.edges {
            if edge.to.as_str() == "vm" {
                edge.to = NodeId::from("sorry");
            }
        }
        flow.edges.push(edge("sorry", port::NEXT, "vm"));
        assert_eq!(
            validate(&flow, &directory_with_own_mailboxes()).issues,
            vec![]
        );
    }

    #[test]
    fn the_ringing_extensions_own_mailbox_is_refused_where_nothing_rang() {
        let flow = Flow {
            name: "Straight to the message".to_owned(),
            nodes: vec![node("in", inbound()), node("vm", own_mailbox())],
            edges: vec![edge("in", port::NEXT, "vm")],
        };
        let validation = validate(&flow, &directory_with_own_mailboxes());
        let issue = validation
            .with_code(IssueCode::NoRingingExtension)
            .next()
            .expect("a no-ringing-extension issue");
        assert_eq!(issue.node, Some(NodeId::from("vm")));
        assert!(!validation.is_publishable());
    }

    #[test]
    fn the_ringing_extensions_own_mailbox_is_refused_when_one_path_there_rings_nothing() {
        let mut flow = good_flow();
        for node in &mut flow.nodes {
            if node.id.as_str() == "vm" {
                node.block = own_mailbox();
            }
        }
        // The ring reaches it, but so does the closed announcement, and that path rang nobody.
        let validation = validate(&flow, &directory_with_own_mailboxes());
        assert!(codes(&validation).contains(&IssueCode::NoRingingExtension));
        flow.edges
            .retain(|edge| !(edge.from.as_str() == "closed" && edge.to.as_str() == "vm"));
        flow.nodes.push(node("bye", Block::HangUp));
        flow.edges.push(edge("closed", port::NEXT, "bye"));
        assert_eq!(
            validate(&flow, &directory_with_own_mailboxes()).issues,
            vec![]
        );
    }

    #[test]
    fn the_ringing_extensions_own_mailbox_is_refused_after_a_group_rung_all_at_once() {
        let mut flow = ring_then_own_mailbox("204");
        for node in &mut flow.nodes {
            if node.id.as_str() == "desk" {
                node.block = Block::RingGroup(RingGroup {
                    extensions: vec![ExtensionId::from("201"), ExtensionId::from("204")],
                    strategy: RingStrategy::All,
                    timeout_secs: 20,
                });
            }
        }
        assert!(
            codes(&validate(&flow, &directory_with_own_mailboxes()))
                .contains(&IssueCode::NoRingingExtension)
        );
    }

    #[test]
    fn a_group_rung_one_at_a_time_leaves_its_last_member_ringing() {
        let mut flow = ring_then_own_mailbox("204");
        for node in &mut flow.nodes {
            if node.id.as_str() == "desk" {
                node.block = Block::RingGroup(RingGroup {
                    extensions: vec![ExtensionId::from("201"), ExtensionId::from("204")],
                    strategy: RingStrategy::Sequential,
                    timeout_secs: 20,
                });
            }
        }
        assert_eq!(
            validate(&flow, &directory_with_own_mailboxes()).issues,
            vec![]
        );
    }

    #[test]
    fn the_ringing_extensions_own_mailbox_is_refused_after_a_queue() {
        let flow = Flow {
            name: "Queue".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "desk",
                    Block::RingExtension(RingExtension {
                        extension: ExtensionId::from("204"),
                        timeout_secs: 20,
                    }),
                ),
                node(
                    "line",
                    Block::Queue(crate::model::QueueBlock {
                        queue: crate::ids::QueueId::from("sales"),
                        breakout_key: None,
                    }),
                ),
                node("vm", own_mailbox()),
            ],
            edges: vec![
                edge("in", port::NEXT, "desk"),
                edge("desk", port::NO_ANSWER, "line"),
                edge("desk", port::BUSY, "line"),
                edge("desk", port::UNAVAILABLE, "line"),
                edge("line", port::FAILOVER, "vm"),
            ],
        };
        let directory = directory_with_own_mailboxes().with_queue(
            "sales",
            crate::queue::QueueSettings {
                name: "Sales".to_owned(),
                strategy: crate::queue::QueueStrategy::Linear,
                max_wait_secs: 60,
                join_when_empty: true,
                leave_when_empty: false,
                hold_music: None,
                announcements: None,
                agent_ring_secs: 10,
                agent_retry_secs: 5,
                wrap_up_secs: 10,
                members: vec![],
            },
        );
        assert!(codes(&validate(&flow, &directory)).contains(&IssueCode::NoRingingExtension));
    }

    #[test]
    fn an_extension_whose_mailbox_was_taken_away_is_a_warning_not_a_refusal() {
        let validation = validate(
            &ring_then_own_mailbox("202"),
            &directory_with_own_mailboxes(),
        );
        let issue = validation
            .with_code(IssueCode::NoExtensionMailbox)
            .next()
            .expect("a no-extension-mailbox issue");
        assert_eq!(issue.node, Some(NodeId::from("vm")));
        assert_eq!(issue.severity, Severity::Warning);
        assert!(validation.is_publishable());
    }

    #[test]
    fn a_loop_back_to_a_block_after_a_ring_settles_instead_of_spinning() {
        // in -> desk -> (no answer) menu -> (option) menu again, (no input) the ringing extension's.
        let flow = Flow {
            name: "Loop".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "desk",
                    Block::RingExtension(RingExtension {
                        extension: ExtensionId::from("204"),
                        timeout_secs: 20,
                    }),
                ),
                node("menu", menu(&[("again", "1")])),
                node("vm", own_mailbox()),
            ],
            edges: vec![
                edge("in", port::NEXT, "desk"),
                edge("desk", port::NO_ANSWER, "menu"),
                edge("desk", port::BUSY, "menu"),
                edge("desk", port::UNAVAILABLE, "menu"),
                edge("menu", "again", "menu"),
                edge("menu", port::NO_INPUT, "vm"),
                edge("menu", port::INVALID, "vm"),
            ],
        };
        assert_eq!(
            validate(&flow, &directory_with_own_mailboxes()).issues,
            vec![]
        );
    }

    #[test]
    fn issues_serialize_for_the_editor() {
        let mut flow = good_flow();
        flow.edges
            .retain(|edge| edge.port.as_str() != port::HOLIDAY);
        let json = serde_json::to_value(validate(&flow, &directory())).expect("serialize");
        let issue = &json["issues"][0];
        assert_eq!(issue["severity"], "error");
        assert_eq!(issue["code"], "unconnected_port");
        assert_eq!(issue["node"], "hours");
        assert_eq!(issue["port"], "holiday");
    }

    /// A plan for a country that is no country: 99 is reserved.
    fn plan() -> NumberPlan {
        NumberPlan {
            country_code: "99".to_owned(),
            national_prefix: "0".to_owned(),
            international_prefix: "00".to_owned(),
            emergency_numbers: vec!["112".to_owned()],
            premium_prefixes: vec![],
            extension_digits: 6,
        }
    }

    /// An inbound flow that diverts straight to `number`, sent as `form`.
    fn divert_flow(number: &str, form: NumberForm) -> Flow {
        Flow {
            name: "Forwarded".to_owned(),
            nodes: vec![
                node("in", inbound()),
                node(
                    "fwd",
                    Block::Divert(crate::model::Divert {
                        target: DivertTarget::Number(crate::model::DivertToNumber {
                            number: number.to_owned(),
                            trunks: vec![crate::ids::TrunkId::from("carrier")],
                            send_as: form,
                            caller_id: crate::model::CallerId::Caller,
                        }),
                        reason: crate::model::DivertReason::Unconditional,
                        ring_secs: 25,
                    }),
                ),
                node(
                    "vm",
                    Block::Voicemail(Voicemail {
                        mailbox: VoicemailTarget::Mailbox(MailboxId::from("general")),
                    }),
                ),
            ],
            edges: vec![
                edge("in", port::NEXT, "fwd"),
                edge("fwd", port::NO_ANSWER, "vm"),
                edge("fwd", port::BUSY, "vm"),
                edge("fwd", port::UNAVAILABLE, "vm"),
            ],
        }
    }

    fn with_carrier() -> StaticDirectory {
        directory().with_trunk("carrier")
    }

    #[test]
    fn a_divert_that_needs_a_dialling_plan_the_organisation_lacks_is_warned_about() {
        let flow = divert_flow("15550188", NumberForm::E164);
        let validation = validate(&flow, &with_carrier());
        assert!(codes(&validation).contains(&IssueCode::NoDiallingPlan));
        assert!(validation.is_publishable(), "a warning, not a refusal");
        // The positive control: with a plan, the same block has nothing to say.
        let validation = validate(&flow, &with_carrier().with_number_plan(plan()));
        assert!(
            !codes(&validation).contains(&IssueCode::NoDiallingPlan),
            "{:?}",
            validation.issues
        );
    }

    #[test]
    fn a_divert_that_needs_no_plan_is_not_warned_about_without_one() {
        for (number, form) in [
            ("15550188", NumberForm::AsDialled),
            ("+15550188", NumberForm::E164),
        ] {
            let validation = validate(&divert_flow(number, form.clone()), &with_carrier());
            assert!(
                validation.issues.is_empty(),
                "{number:?} as {form:?}: {:?}",
                validation.issues
            );
        }
    }

    #[test]
    fn a_divert_to_a_number_with_no_such_form_is_refused() {
        // An extension number has no E.164 form under any plan.
        let directory = with_carrier().with_number_plan(plan());
        let validation = validate(&divert_flow("201", NumberForm::E164), &directory);
        assert!(codes(&validation).contains(&IssueCode::InvalidNumber));
        assert!(!validation.is_publishable());
        // The positive control: the same number sent as dialled publishes.
        let validation = validate(&divert_flow("201", NumberForm::AsDialled), &directory);
        assert!(validation.issues.is_empty(), "{:?}", validation.issues);
    }

    #[test]
    fn a_dial_out_that_needs_a_dialling_plan_the_organisation_lacks_is_warned_about() {
        let flow = |form: NumberForm| Flow {
            name: "Out".to_owned(),
            nodes: vec![
                node("in", Block::Outbound),
                node(
                    "out",
                    Block::DialOut(crate::model::DialOut {
                        trunks: vec![crate::ids::TrunkId::from("carrier")],
                        every_outbound_trunk: false,
                        whatsapp: None,
                        number: form,
                        caller_id: crate::model::CallerId::Trunk,
                        ring_secs: 30,
                    }),
                ),
            ],
            edges: vec![edge("in", port::NEXT, "out")],
        };
        let without = validate(&flow(NumberForm::E164), &with_carrier());
        assert!(codes(&without).contains(&IssueCode::NoDiallingPlan));
        let as_dialled = validate(&flow(NumberForm::AsDialled), &with_carrier());
        assert!(!codes(&as_dialled).contains(&IssueCode::NoDiallingPlan));
        let with_plan = validate(
            &flow(NumberForm::E164),
            &with_carrier().with_number_plan(plan()),
        );
        assert!(!codes(&with_plan).contains(&IssueCode::NoDiallingPlan));
    }
}
