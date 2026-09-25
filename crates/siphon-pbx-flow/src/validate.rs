//! One definition of what a publishable flow is.
//!
//! The editor shows these issues on the canvas, the copilot's drafts are checked with them, and a
//! flow with any [`Severity::Error`] cannot be published or executed. Drafts may be saved with
//! errors; that is what drafts are for.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;

use crate::directory::Directory;
use crate::ids::{NodeId, PortId};
use crate::model::{Block, BlockKind, Flow, IvrMenu, MatchVariable, Node, ValueSource, variable};

/// The longest a ring or menu timeout may be configured to, in seconds.
pub const MAX_RING_SECS: u16 = 600;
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
    check_reachability(flow, &nodes, &mut validation);
    check_instant_cycles(flow, &nodes, &mut validation);
    for node in &flow.nodes {
        check_block(&node.id, &node.block, directory, &mut validation);
    }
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

fn check_reachability(flow: &Flow, nodes: &BTreeMap<&NodeId, &Block>, validation: &mut Validation) {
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
        Block::Inbound(inbound) => {
            if inbound.numbers.is_empty() {
                validation.error(
                    IssueCode::NoNumbers,
                    here,
                    None,
                    "the inbound block needs at least one number".to_owned(),
                );
            }
            for number in &inbound.numbers {
                if !is_dialable(number) {
                    validation.error(
                        IssueCode::InvalidNumber,
                        here,
                        None,
                        format!(
                            "{number:?} is not a number: use digits, optionally starting with +"
                        ),
                    );
                }
            }
        }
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
        Block::Voicemail(block) => {
            if !directory.has_mailbox(&block.mailbox) {
                validation.error(
                    IssueCode::UnknownMailbox,
                    here,
                    None,
                    format!("mailbox {} does not exist", block.mailbox),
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
        // An entry block carries no settings, and a refusal names one of a fixed set of causes, so
        // there is nothing left to check on either.
        Block::Outbound | Block::Reject(_) | Block::HangUp => {}
    }
}

fn is_dialable(number: &str) -> bool {
    let digits = number.strip_prefix('+').unwrap_or(number);
    !digits.is_empty() && digits.len() <= 32 && digits.bytes().all(|byte| byte.is_ascii_digit())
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
                        mailbox: MailboxId::from("general"),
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
                        mailbox: MailboxId::from("nope"),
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
                node("in", Block::Inbound(Inbound { numbers: vec![] })),
                node("bye", Block::HangUp),
            ],
            edges: vec![edge("in", port::NEXT, "bye")],
        };
        assert_eq!(
            codes(&validate(&empty, &directory())),
            vec![IssueCode::NoNumbers]
        );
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
