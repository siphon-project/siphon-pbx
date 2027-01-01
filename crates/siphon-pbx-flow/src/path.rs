//! What happened to a call so far, as the steps it went through: who was rung, which queue held the caller,
//! which bot took them, and how each of those ended.
//!
//! **One source, the call's trace.** The flow's executor writes every block a call enters and every port it
//! leaves by as a line of its trace. A live call's trace is in its actor, and a finished call's is stored with
//! its record, so the steps are read from that and from nothing else: there is no second log to keep in step.
//! [`steps_of`] reads the typed trace a live call holds and `steps_of_stored` the JSON a record keeps, and both
//! hand the same neutral lines to [`steps_from`], which is the only place a step is built. (The stored reader is
//! in `siphon_pbx_core::call_history`, beside the JSON the record is kept as.)
//!
//! A step is a block that *does something to the caller* (rings a phone, holds them in a queue, gives them to a
//! bot, places them out to a number). Blocks that only route (a schedule, a menu, a variable) are not steps.
//! A step's `outcome` is the port the block was left by, `answered` when a phone or a queue's agent took the
//! call, and `abandoned` or `ended` when the caller was gone before the block was left. It is `None` for the
//! step the call is in now.
//!
//! The kind, the extension and the name of a step are written into the trace line when the block is entered
//! ([`StepTarget`]), because names are read from the directory the call holds and a finished call's record cannot
//! read them again. A trace written before that carries none, and still gives each step its kind and outcome.

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::directory::Directory;
use crate::executor::{QueueExit, Step, TraceEntry};
use crate::model::{Block, DivertTarget, Node};

/// What kind of thing a step put the caller with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    /// One extension, rung alone or diverted to.
    Extension,
    /// Several extensions rung together or in turn.
    RingGroup,
    /// A call queue.
    Queue,
    /// A voice bot, by a voice bot block or a voice menu.
    VoiceBot,
    /// A number outside, placed through a trunk.
    Number,
}

impl StepKind {
    /// The kind of a block that is always one kind, by the name the trace writes for it. A divert is either
    /// (it depends on where it goes), so it is not here and is told by [`StepTarget`] alone.
    pub fn of_block_name(block: &str) -> Option<Self> {
        match block {
            "ring_extension" => Some(Self::Extension),
            "ring_group" => Some(Self::RingGroup),
            "queue" => Some(Self::Queue),
            "voice_bot" | "voice_menu" => Some(Self::VoiceBot),
            "dial_out" => Some(Self::Number),
            _ => None,
        }
    }
}

/// What a block entered is, as its trace line says, for a block that is a step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StepTarget {
    pub kind: StepKind,
    /// The extension the block rings, when it rings exactly one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    /// What to call it: the extension's or the queue's own name, else the block's label in the editor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

impl StepTarget {
    /// What `node` is as a step, or `None` for a block that only routes. Names come from `directory`, as they
    /// are when the block is entered.
    pub fn of(node: &Node, directory: &dyn Directory) -> Option<Self> {
        let label = node.label.clone();
        let (kind, extension, name) = match &node.block {
            Block::RingExtension(block) => (
                StepKind::Extension,
                Some(block.extension.as_str().to_owned()),
                directory
                    .extension_name(&block.extension)
                    .map(str::to_owned),
            ),
            Block::RingGroup(_) => (StepKind::RingGroup, None, None),
            Block::Queue(block) => (
                StepKind::Queue,
                None,
                directory
                    .queue(&block.queue)
                    .map(|queue| queue.name.clone()),
            ),
            Block::VoiceBot(_) | Block::VoiceMenu(_) => (StepKind::VoiceBot, None, None),
            Block::DialOut(_) => (StepKind::Number, None, None),
            Block::Divert(block) => match &block.target {
                DivertTarget::Extension(target) => (
                    StepKind::Extension,
                    Some(target.extension.as_str().to_owned()),
                    directory
                        .extension_name(&target.extension)
                        .map(str::to_owned),
                ),
                DivertTarget::Number(_) => (StepKind::Number, None, None),
            },
            _ => return None,
        };
        Some(Self {
            kind,
            extension,
            name: name.or(label),
        })
    }
}

/// One step of a call's history. This is the shape the history API answers and the one a voice bot's brief
/// carries, so there is one model of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallStep {
    pub kind: StepKind,
    /// The extension, for a step that rang one; for a ring group or a queue, the one that answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    pub name: Option<String>,
    /// The port the block was left by, `answered`, `abandoned` or `ended`; `None` while the call is in it.
    pub outcome: Option<String>,
    pub started_at: Timestamp,
    /// When the step ended; `None` while the call is in it.
    pub ended_at: Option<Timestamp>,
}

/// What a trace line says, as far as the steps care: the entry of a block (with what it is as a step, when the
/// line says), a port left by, an answer, the end of a queue wait, the end of the call.
#[derive(Debug, Clone, Copy)]
pub enum PathEvent<'a> {
    Entered {
        block: &'a str,
        target: Option<&'a StepTarget>,
    },
    Left {
        port: &'a str,
    },
    Connected {
        extension: &'a str,
    },
    ConnectedToBot,
    LeftQueue {
        result: QueueExit,
    },
    Finished,
}

/// A trace line reduced to what the steps read.
#[derive(Debug, Clone, Copy)]
pub struct PathLine<'a> {
    pub at: Timestamp,
    /// The block the line is about, when it is about one.
    pub node: Option<&'a str>,
    pub event: PathEvent<'a>,
}

/// The steps of a call from its typed trace: what a live call's actor holds.
pub fn steps_of(trace: &[TraceEntry]) -> Vec<CallStep> {
    steps_from(trace.iter().filter_map(|entry| {
        let event = match &entry.step {
            Step::Entered { block, target } => PathEvent::Entered {
                block,
                target: target.as_ref(),
            },
            Step::Left { port, .. } => PathEvent::Left {
                port: port.as_str(),
            },
            Step::Connected { extension } => PathEvent::Connected {
                extension: extension.as_str(),
            },
            Step::ConnectedToBot { .. } => PathEvent::ConnectedToBot,
            Step::LeftQueue { result, .. } => PathEvent::LeftQueue { result: *result },
            Step::Finished { .. } => PathEvent::Finished,
            _ => return None,
        };
        Some(PathLine {
            at: entry.at,
            node: entry.node.as_ref().map(crate::ids::NodeId::as_str),
            event,
        })
    }))
}

/// A step being built, with the block it belongs to.
struct Open<'a> {
    node: Option<&'a str>,
    step: CallStep,
}

/// Build the steps from a trace's lines, in order. **The only place a step is made.**
///
/// A line that is not about the latest step's own block (a note, a line of a block that only routes) changes
/// nothing, so a step ends only by something that happened to *it*. The same node entered again is a new step.
pub fn steps_from<'a>(lines: impl Iterator<Item = PathLine<'a>>) -> Vec<CallStep> {
    let mut steps: Vec<Open<'a>> = Vec::new();
    for line in lines {
        match line.event {
            PathEvent::Entered { block, target } => {
                let target = match target {
                    Some(target) => Some(target.clone()),
                    None => StepKind::of_block_name(block).map(|kind| StepTarget {
                        kind,
                        extension: None,
                        name: None,
                    }),
                };
                if let Some(target) = target {
                    steps.push(Open {
                        node: line.node,
                        step: CallStep {
                            kind: target.kind,
                            extension: target.extension,
                            name: target.name,
                            outcome: None,
                            started_at: line.at,
                            ended_at: None,
                        },
                    });
                }
            }
            PathEvent::Finished => {
                if let Some(open) = steps.last_mut()
                    && open.step.ended_at.is_none()
                {
                    open.step.ended_at = Some(line.at);
                    open.step.outcome.get_or_insert_with(|| "ended".to_owned());
                }
            }
            event => {
                let Some(open) = steps.last_mut() else {
                    continue;
                };
                if open.node != line.node || line.node.is_none() {
                    continue;
                }
                apply(&mut open.step, event, line.at);
            }
        }
    }
    steps.into_iter().map(|open| open.step).collect()
}

/// A line about the step's own block.
fn apply(step: &mut CallStep, event: PathEvent<'_>, at: Timestamp) {
    match event {
        PathEvent::Left { port } => {
            step.outcome = Some(port.to_owned());
            step.ended_at = Some(at);
        }
        PathEvent::Connected { extension } => {
            step.outcome = Some("answered".to_owned());
            step.ended_at.get_or_insert(at);
            if step.extension.is_none() {
                step.extension = Some(extension.to_owned());
            }
        }
        PathEvent::ConnectedToBot => {
            step.outcome = Some("answered".to_owned());
            step.ended_at.get_or_insert(at);
        }
        PathEvent::LeftQueue { result } => {
            step.ended_at = Some(at);
            // A failover or a breakout is named by the port that follows.
            match result {
                QueueExit::Answered => step.outcome = Some("answered".to_owned()),
                QueueExit::Abandoned => step.outcome = Some("abandoned".to_owned()),
                QueueExit::Ended => step.outcome = Some("ended".to_owned()),
                QueueExit::FailedOver | QueueExit::BrokeOut => {}
            }
        }
        PathEvent::Entered { .. } | PathEvent::Finished => {}
    }
}
