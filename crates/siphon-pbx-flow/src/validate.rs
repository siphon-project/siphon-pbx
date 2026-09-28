//! One definition of what a publishable flow is.
//!
//! The editor shows these issues on the canvas, the copilot's drafts are checked with them, and a
//! flow with any [`Severity::Error`] cannot be published or executed. Drafts may be saved with
//! errors; that is what drafts are for.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::directory::Directory;
use crate::ids::{ExtensionId, NodeId, PortId};
use crate::model::{
    Block, BlockKind, DivertTarget, Flow, Inbound, IvrMenu, MatchVariable, Node, NumberRange,
    NumericNumber, Ringing, ValueSource, VoicemailTarget, port, variable,
};

/// The longest a ring or menu timeout may be configured to, in seconds.
pub const MAX_RING_SECS: u16 = 600;
/// The longest a voice block may wait for its bot to report, in seconds. The same ceiling a ring has:
/// both are "how long a caller is left with one thing happening", and a conversation that has run for
/// ten minutes without the bot reporting anything is not going to.
pub const MAX_VOICE_SECS: u16 = 600;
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
    InvalidRange,
    OverlappingRanges,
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
    NoRingingExtension,
    NoExtensionMailbox,
    NoInstructions,
    NoOptions,
    NoVoiceBot,
    NeedsTheAudioBack,
    NoRelayToTee,
    AlreadyAnswered,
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
pub fn validate(flow: &Flow, directory: &dyn Directory) -> Validation {
    let mut validation = Validation::default();
    let nodes = check_nodes(flow, &mut validation);
    check_edges(flow, &nodes, &mut validation);
    check_entry(flow, &mut validation);
    let reached = reachable(flow, &nodes);
    check_reachability(flow, &reached, &mut validation);
    check_instant_cycles(flow, &nodes, &mut validation);
    for node in &flow.nodes {
        check_block(&node.id, &node.block, directory, &mut validation);
    }
    check_own_mailboxes(flow, &nodes, &reached, directory, &mut validation);
    check_after_a_voice_block(flow, &nodes, &reached, &mut validation);
    check_before_a_voice_block(flow, &nodes, &reached, &mut validation);
    check_no_voice_block_under_a_transcript(flow, &nodes, &reached, &mut validation);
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

/// Whether a call whose audio a voice bot holds can be served by this kind of block.
///
/// Handing the caller to a bot makes the bot the caller's media far side, and the media engine will not
/// take that back: a takeover negotiated on the answer is the call's whole media path, so there is no
/// relay to return it to (siphon-rtp 0.9.x, `detach_ws_bridge`: `ws-bridge-negotiated`). While it is in
/// place the engine refuses every verb that needs the audio itself — playing a prompt, collecting
/// keypresses, recording — because a takeover call has no media actor and no forward rule for them to
/// work on (`takeover.rs`, observed in source).
///
/// **Ringing a phone used to be refused a second way, and is not any more.** The call is answered, and a
/// dial was only legal on a caller still waiting — so a ring after a voice block had two faults and either
/// would do. siphon-sip 1.11.1 serves an answered caller by bridging the leg that answers onto its anchor,
/// which leaves exactly one fault here: a bot holds the audio, the engine will not hand it back, and there
/// is no anchor to bridge onto. That is why every block that places a leg is listed below under the audio
/// reason and none of them under the answer.
///
/// So the blocks a call can reach from a voice block are the ones that need none of that: ending the
/// call, refusing it, or handing it to another bot — which the engine does support, by re-pointing the
/// takeover at a different server without renegotiating anything.
///
/// **This list is the whole of the limitation, and it is upstream's to lift.** When the engine can hand
/// an anchored leg back, this function changes and nothing else does.
fn with_a_bot_attached(kind: BlockKind) -> WithABotAttached {
    match kind {
        // Ends the call: a BYE, which is legal whatever holds the media.
        BlockKind::HangUp | BlockKind::Reject => WithABotAttached::Servable,
        // Re-points the takeover at another server; nothing is handed back.
        BlockKind::VoiceBot | BlockKind::VoiceMenu => WithABotAttached::Servable,
        // Decides and moves on without touching the caller at all.
        BlockKind::Inbound
        | BlockKind::Outbound
        | BlockKind::Destination
        | BlockKind::TimeSchedule
        | BlockKind::Override
        | BlockKind::SetVariable
        | BlockKind::MatchVariable
        | BlockKind::ExtensionStatus => WithABotAttached::Servable,
        // Needs the audio back, and cannot have it. The reason travels with the verdict so the
        // refusal can name what the block wanted, and so one match decides both.
        BlockKind::Announcement | BlockKind::IvrMenu => {
            WithABotAttached::NeedsTheAudioBack("play a prompt to the caller")
        }
        BlockKind::Voicemail => WithABotAttached::NeedsTheAudioBack("record the caller"),
        BlockKind::RingExtension | BlockKind::RingGroup | BlockKind::Queue => {
            WithABotAttached::NeedsTheAudioBack("ring a phone")
        }
        BlockKind::DialOut => WithABotAttached::NeedsTheAudioBack("place the call out"),
        // A divert places a leg like a ring does, so it needs the audio back for the same reason and is
        // refused with the same sentence.
        //
        // **It used to be refused elsewhere, and the reason it gave has stopped being true.** A divert
        // wanted a caller that was still *waiting*, a voice block has answered, and the answered-caller
        // check said so — which was the accurate complaint while a dial could not serve an answered
        // caller at all. siphon-sip 1.11.1 serves one by bridging the leg that answers onto the caller's
        // anchor, so that check is gone and being answered is no longer the fault. What remains is this
        // one: a bot holds the audio, the engine will not hand it back, and there is no anchor to bridge
        // onto. Reporting the old reason now would be a true-sounding sentence about the wrong fault, and
        // the author would move the divert earlier to fix something that was never the problem.
        BlockKind::Divert => WithABotAttached::NeedsTheAudioBack("ring the call's new destination"),
        // A transcript is a tee, and a tee and a takeover are mutually exclusive in the engine, in both
        // directions and by name. Observed in siphon-rtp source, not inferred:
        // `engine/tee.rs:99` refuses a tee on a takeover call —
        //   "a WebSocket-takeover call (ws_uri) has no relay path to tee; use one or the other"
        // and `engine/takeover.rs:667` refuses a takeover on a call that already holds one —
        //   "ws-takeover-call-is-held: a recording, SIPREC subscription, WebSocket tee, DTMF ...".
        // Its own doc says why: a takeover makes the socket leg A's far side and leaves A and B unwired,
        // so the call's media never reaches the pipeline the tee taps. Not "the audio is not handed
        // back" — there is no relay for a copy to be taken from at all, which is a different fault and
        // gets its own sentence.
        BlockKind::Transcribe => WithABotAttached::NoRelayToTee,
    }
}

/// What becomes of a block a call reaches with a bot on the line.
enum WithABotAttached {
    /// Works with the bot where it is.
    Servable,
    /// Cannot work, because it needs the caller's audio back: what it wanted, for the refusal.
    NeedsTheAudioBack(&'static str),
    /// Wants a copy of the call's audio, which a takeover leaves nothing to copy from.
    NoRelayToTee,
}

/// Refuse a flow that sends a call from a voice block to a block that cannot be reached with a bot on
/// the line.
///
/// Drawn rather than run: the ports exist, they are wired like any others, and an author who sends a
/// spoken menu's `sales` port at a ring group finds out here, on the canvas, instead of on a live call.
/// Silently doing nothing is the alternative this exists to rule out — and so is letting the call end as
/// a flow error at the block, which is what the executor does as a backstop.
fn check_after_a_voice_block(
    flow: &Flow,
    nodes: &BTreeMap<&NodeId, &Block>,
    reached: &BTreeSet<&NodeId>,
    validation: &mut Validation,
) {
    let is_voice = |id: &NodeId| {
        nodes
            .get(id)
            .is_some_and(|block| is_a_voice_block(block.kind()))
    };
    // Every node a call can arrive at while a bot holds the media: straight off a voice block's port,
    // or through any number of blocks that decide without touching the caller.
    let mut frontier: Vec<&NodeId> = flow
        .edges
        .iter()
        .filter(|edge| reached.contains(&edge.from) && is_voice(&edge.from))
        .map(|edge| &edge.to)
        .collect();
    let mut seen: BTreeSet<&NodeId> = BTreeSet::new();
    while let Some(node) = frontier.pop() {
        if !seen.insert(node) {
            continue;
        }
        let Some(block) = nodes.get(node) else {
            continue;
        };
        let kind = block.kind();
        match with_a_bot_attached(kind) {
            WithABotAttached::Servable => {}
            WithABotAttached::NeedsTheAudioBack(wanted) => {
                validation.error(
                    IssueCode::NeedsTheAudioBack,
                    Some(node),
                    None,
                    format!(
                        "a call reaches this block from a voice block, and the bot is the caller's far \
                         side from then on: the media engine cannot {wanted} once a bot has the audio, \
                         and will not hand it back. Send that port to an announcement the bot speaks \
                         itself, to another voice block, or end the call"
                    ),
                );
                continue;
            }
            WithABotAttached::NoRelayToTee => {
                validation.error(
                    IssueCode::NoRelayToTee,
                    Some(node),
                    None,
                    "a call reaches this block from a voice block, and handing the caller to a bot makes \
                     the bot the call's whole media path: there is no relay left for a copy of the audio \
                     to be taken from, and the media engine refuses a tee on such a call outright. \
                     Transcribe the call on a path where no bot has it, or have the bot report what was \
                     said"
                        .to_owned(),
                );
                continue;
            }
        }
        // A block that decides and moves on leaves the bot exactly where it was, so whatever it leads
        // to is reached with the bot still attached.
        if kind.is_instant() {
            frontier.extend(
                flow.edges
                    .iter()
                    .filter(|edge| &edge.from == node)
                    .map(|edge| &edge.to),
            );
        }
    }
}

/// Refuse a flow that hands a caller to a bot while a transcript of the call is running.
///
/// The other half of the tee/takeover exclusion, and it needs its own walk because the first one only
/// looks forward from a voice block. Here the transcript comes first and the bot second, which is the
/// order anybody would actually draw: transcribe the call, then let the assistant take it.
///
/// **Port-sensitive, and that is the whole point.** A Transcribe step leaves by `next` with a tee running
/// or by `failed` with nothing attached, and only the first conflicts. Refusing everything downstream of
/// the block would forbid the one arrangement that works and is worth having: the voice block on the
/// `failed` port, so a caller still reaches the assistant when transcription could not be started. A
/// blanket rule would have looked right and quietly taken that away.
///
/// The tee runs from the step to the end of the call, and nothing stops it, so the property spreads along
/// every edge rather than only through instant blocks.
fn check_no_voice_block_under_a_transcript(
    flow: &Flow,
    nodes: &BTreeMap<&NodeId, &Block>,
    reached: &BTreeSet<&NodeId>,
    validation: &mut Validation,
) {
    let mut teed: BTreeMap<&NodeId, bool> =
        flow.nodes.iter().map(|node| (&node.id, false)).collect();
    for _ in 0..=flow.nodes.len() {
        let mut changed = false;
        for edge in &flow.edges {
            if !reached.contains(&edge.from) {
                continue;
            }
            let Some(block) = nodes.get(&edge.from) else {
                continue;
            };
            // A transcript starts on the step's own success port; its `failed` port attaches nothing.
            let starts_here =
                block.kind() == BlockKind::Transcribe && edge.port.as_str() == port::NEXT;
            let carried = teed.get(&edge.from).copied().unwrap_or(false);
            if (starts_here || carried) && teed.get(&edge.to) == Some(&false) {
                teed.insert(&edge.to, true);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for node in &flow.nodes {
        if !is_a_voice_block(node.block.kind()) || !reached.contains(&node.id) {
            continue;
        }
        if teed.get(&node.id).copied().unwrap_or(false) {
            validation.error(
                IssueCode::NoRelayToTee,
                Some(&node.id),
                None,
                "a call can reach this block with a transcript of it already running, and the two cannot \
                 share a call: handing the caller to a bot makes the bot the call's whole media path, and \
                 the media engine refuses to take over a call whose audio it is already copying. Put the \
                 voice block on the transcribe step's failed port, or transcribe a different path"
                    .to_owned(),
            );
        }
    }
}

/// Whether a call is a voice block's to answer, or somebody else already answered it.
///
/// Derived from [`BlockKind::answers_the_call`] rather than listed again beside it. A voice block answers
/// too, but it is the one answered state another voice block can follow: the engine re-points a takeover
/// at a different server without renegotiating, so bot-to-bot is legal where prompt-to-bot is not. Keeping
/// this as a derivation means a new block that answers is classified once, in the model, and both rules
/// pick it up.
fn answered_beyond_a_bots_reach(kind: BlockKind) -> bool {
    kind.answers_the_call() && !is_a_voice_block(kind)
}

/// Whether this block hands the caller to a bot.
fn is_a_voice_block(kind: BlockKind) -> bool {
    matches!(kind, BlockKind::VoiceBot | BlockKind::VoiceMenu)
}

/// Refuse a flow where a call can reach a voice block with the caller already answered by something that
/// is not a bot.
///
/// **Handing the caller to a bot is the answer.** The media engine will not take over a leg it has already
/// answered locally — a takeover displaces a two-party relay and an anchored single leg has none
/// (`ws-takeover-not-answered`, siphon-rtp 0.9.x) — so the takeover has to be negotiated on the answer
/// itself, and a voice block therefore has to be the block that answers the call. A prompt, a menu or a
/// queue before it makes it unservable.
///
/// This is the upstream half of [`check_after_a_voice_block`], and the commonest flow anybody will draw:
/// greet the caller, then let the assistant take over. It is refused here rather than at run time because
/// the alternative is every such call ending on the block's unavailable port with the operator reading a
/// message about an engine they have never heard of.
///
/// A forward walk to a fixed point over the reachable graph, the same shape as [`ringing_extensions`]: each
/// node starts at "not answered" and only ever gains the possibility, so a loop settles.
fn check_before_a_voice_block(
    flow: &Flow,
    nodes: &BTreeMap<&NodeId, &Block>,
    reached: &BTreeSet<&NodeId>,
    validation: &mut Validation,
) {
    let entries: BTreeSet<&NodeId> = flow.entries().map(|node| &node.id).collect();
    // Per node: may a call arrive here already answered by a block that is not a voice block?
    let mut answered: BTreeMap<&NodeId, bool> =
        flow.nodes.iter().map(|node| (&node.id, false)).collect();
    loop {
        let mut changed = false;
        for node in &flow.nodes {
            if entries.contains(&node.id) || !reached.contains(&node.id) {
                continue;
            }
            let arriving = flow.edges.iter().any(|edge| {
                edge.to == node.id
                    && reached.contains(&edge.from)
                    && nodes.get(&edge.from).is_some_and(|block| {
                        answered_beyond_a_bots_reach(block.kind())
                            || answered.get(&edge.from).copied().unwrap_or(false)
                    })
            });
            if answered.get(&node.id) != Some(&arriving) {
                answered.insert(&node.id, arriving);
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    for node in &flow.nodes {
        if !is_a_voice_block(node.block.kind()) || !reached.contains(&node.id) {
            continue;
        }
        if answered.get(&node.id).copied().unwrap_or(false) {
            validation.error(
                IssueCode::AlreadyAnswered,
                Some(&node.id),
                None,
                "a call can reach this block with the caller already answered, and handing the caller to \
                 a bot is itself the answer: the media engine cannot give a leg it has already answered to \
                 a bot afterwards. Put the voice block before anything that answers — a prompt, a menu or \
                 a queue — or let the bot say the greeting itself"
                    .to_owned(),
            );
        }
    }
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

fn check_block(
    node: &NodeId,
    block: &Block,
    directory: &dyn Directory,
    validation: &mut Validation,
) {
    let here = Some(node);
    match block {
        Block::Inbound(inbound) => check_inbound(node, inbound, validation),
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
        Block::IvrMenu(menu) => check_menu(node, menu, directory, validation),
        Block::VoiceBot(block) => {
            check_voice_endpoint(node, directory, validation);
            check_instructions(node, &block.instructions, validation);
            check_voice_timeout(node, block.max_secs, validation);
        }
        Block::VoiceMenu(block) => {
            check_voice_endpoint(node, directory, validation);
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
        Block::DialOut(block) => {
            if block.trunks.is_empty() {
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
            if directory.queue(&block.queue).is_none() {
                validation.error(
                    IssueCode::UnknownQueue,
                    here,
                    None,
                    format!("queue {} does not exist", block.queue),
                );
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
fn check_inbound(node: &NodeId, inbound: &Inbound, validation: &mut Validation) {
    let here = Some(node);
    if inbound.numbers.is_empty() && inbound.ranges.is_empty() && !inbound.catch_all {
        validation.error(
            IssueCode::NoNumbers,
            here,
            None,
            "the inbound block needs a number, a block of numbers, or every other number"
                .to_owned(),
        );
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

fn is_dialable(number: &str) -> bool {
    let digits = number.strip_prefix('+').unwrap_or(number);
    !digits.is_empty() && digits.len() <= 32 && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// A voice block needs somewhere to send the audio, and only the organisation's settings say whether
/// there is one. A warning rather than an error: the flow itself is right, and the endpoint can be
/// configured after it is drawn — but nothing about the canvas would otherwise say why every such call
/// takes the unavailable port.
fn check_voice_endpoint(node: &NodeId, directory: &dyn Directory, validation: &mut Validation) {
    if !directory.voice_bot_configured() {
        validation.warning(
            IssueCode::NoVoiceBot,
            Some(node),
            "this organisation has no voice-bot endpoint configured, so a call reaching this block \
             takes its unavailable port; set one in Settings"
                .to_owned(),
        );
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
    if !(1..=MAX_VOICE_SECS).contains(&max_secs) {
        validation.error(
            IssueCode::OutOfRange,
            Some(node),
            None,
            format!("a voice block waits between 1 and {MAX_VOICE_SECS} seconds"),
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
}
