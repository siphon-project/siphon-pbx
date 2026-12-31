//! A voice bot that answers a Prepare bot block with a number instead of taking the call, and the dial out
//! that places it.

use jiff::Timestamp;
use serde::Serialize;

use super::{CallExecutor, Command, HangupCause, Outcome, Step};
use crate::directory::Directory;
use crate::ids::{ExtensionId, NodeId, PortId, VoiceBotId};
use crate::model::{Block, DialOut, Flow, FlowDirection, port, variable};

/// What a caller is told when the phone their call was sent to cannot be reached.
const TEMPORARILY_UNAVAILABLE: u16 = 480;

/// Which of a Prepare bot block's two dial ports the flow connected.
///
/// The one rule for where a number leads, asked when the bot answers (so it can be told `422`) and again
/// when the block is left.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct DialPorts {
    pub dial: bool,
    pub dial_record: bool,
}

impl DialPorts {
    /// The dial ports `node` has a cable on.
    pub fn of(flow: &Flow, node: &NodeId) -> Self {
        let connected = |name: &str| flow.next(node, &PortId::from(name)).is_some();
        Self {
            dial: connected(port::DIAL),
            dial_record: connected(port::DIAL_RECORD),
        }
    }

    /// The port a number leaves by, or `None` when the flow has no way out for it. A number that asks for a
    /// recording falls back to `dial`, as `ready_record` does to `ready`; one that does not ask is never
    /// sent to `dial_record`, which would record a call nobody asked to record.
    pub fn exit(self, record: bool) -> Option<&'static str> {
        if record && self.dial_record {
            Some(port::DIAL_RECORD)
        } else {
            self.dial.then_some(port::DIAL)
        }
    }
}

/// The number a dial out places, and how it is read.
pub(super) struct ToDial {
    pub(super) number: String,
    /// Whether a carrier delivered it, rather than a person or a bot of the organisation writing it.
    pub(super) delivered: bool,
    /// The organisation's own extension it is, for a number a bot gave.
    pub(super) own_extension: Option<ExtensionId>,
}

impl CallExecutor {
    /// The bot gave a number: let go of the bot and leave by the port the flow drew for it.
    pub(super) fn dial_instead_of_the_bot(
        &mut self,
        node: &NodeId,
        bot: &VoiceBotId,
        (number, record): (String, bool),
        now: Timestamp,
        directory: &dyn Directory,
        out: &mut Vec<Command>,
    ) {
        out.push(Command::ReleasePreparedVoiceBot);
        let Some(port) = DialPorts::of(&self.flow, node).exit(record) else {
            // The bot was refused this when it asked, so only a broken backend gets here. Never `ready`:
            // the bot has said it is not taking the call.
            let reason = format!("voice bot {bot} gave a number, and no dial port is connected");
            self.exit(node, port::UNAVAILABLE, reason, now, directory, out);
            return;
        };
        let mut text = format!("voice bot {bot} asks for the call to go to {number}");
        if record && port == port::DIAL {
            text.push_str(" and to be recorded, but dial_record is not connected; taking dial");
        }
        self.record(now, Some(node), Step::Note { text });
        self.variables
            .insert(variable::PREPARED_NUMBER.to_owned(), number);
        let reason = if port == port::DIAL_RECORD {
            "the bot gave a number and asks to record"
        } else {
            "the bot gave a number"
        };
        self.exit(node, port, reason.to_owned(), now, directory, out);
    }

    /// What `block` dials. The error says why there is nothing to dial.
    pub(super) fn number_to_dial(
        &self,
        block: &DialOut,
        directory: &dyn Directory,
    ) -> Result<ToDial, String> {
        let Some(to) = &block.to else {
            return Ok(ToDial {
                number: self.variable(variable::DIALLED_NUMBER).to_owned(),
                delivered: self.flow.direction() == Some(FlowDirection::Inbound),
                own_extension: None,
            });
        };
        let number = self.variable(to.name()).to_owned();
        if number.is_empty() {
            return Err(format!(
                "{} holds no number, so the call was never placed",
                to.name()
            ));
        }
        // The desk phone's own match, and a bot's transfer's: the extension number exactly as written.
        // WhatsApp is never an extension's.
        let extension = ExtensionId::from(number.as_str());
        let own_extension =
            (block.whatsapp.is_none() && directory.has_extension(&extension)).then_some(extension);
        Ok(ToDial {
            number,
            delivered: false,
            own_extension,
        })
    }

    /// The port a waiting block really leaves by, or `None` when the call was ended instead.
    ///
    /// Only a dial out differs from what it was asked, and only when a bot's number rang one of the
    /// organisation's own extensions. A ring has an `unavailable` that a dial out does not: a phone that
    /// cannot be reached is a call that was not placed, `no_route`. And a dial out's port left unconnected
    /// relays the failure to the caller, as it does for a carrier's.
    pub(super) fn port_or_relay<'a>(
        &mut self,
        node: &NodeId,
        port: &'a str,
        reason: &str,
        now: Timestamp,
        out: &mut Vec<Command>,
    ) -> Option<&'a str> {
        let is_dial_out = self
            .flow
            .node(node)
            .is_some_and(|node| matches!(node.block, Block::DialOut(_)));
        let (leaves_by, code) = match port {
            port::UNAVAILABLE if is_dial_out => (port::NO_ROUTE, TEMPORARILY_UNAVAILABLE),
            port::BUSY if is_dial_out => (port, super::BUSY_HERE),
            port::NO_ANSWER if is_dial_out => (port, super::REQUEST_TIMEOUT),
            _ => return Some(port),
        };
        if self.flow.next(node, &PortId::from(leaves_by)).is_some() {
            return Some(leaves_by);
        }
        let number = self.variable(variable::PREPARED_NUMBER).to_owned();
        self.relay(node, leaves_by, reason.to_owned(), (number, code), now, out);
        None
    }

    /// Leave by a port with no cable, telling the caller what the far end said.
    pub(super) fn relay(
        &mut self,
        node: &NodeId,
        port: &str,
        reason: String,
        (number, code): (String, u16),
        now: Timestamp,
        out: &mut Vec<Command>,
    ) {
        self.record(
            now,
            Some(node),
            Step::Left {
                port: PortId::from(port),
                reason,
            },
        );
        out.push(Command::Hangup {
            cause: HangupCause::Relayed { code },
        });
        self.finish(Outcome::Relayed { number, code }, now);
    }
}
