//! The number a dial out places when it is not the one the caller dialled.

use super::{IssueCode, Validation};
use crate::executor::DialPorts;
use crate::model::{Block, Flow, variable};

/// A dial out may place only the number a voice bot gave, and is of no use without a bot that can give one.
///
/// The second is a warning: a call handed over by a Go to flow block keeps its variables, so the bot may
/// have answered in another flow.
pub(super) fn check(flow: &Flow, validation: &mut Validation) {
    let a_bot_may_give_one = flow.nodes.iter().any(|node| {
        matches!(node.block, Block::PrepareVoiceBot(_))
            && DialPorts::of(flow, &node.id) != DialPorts::default()
    });
    for node in &flow.nodes {
        let Block::DialOut(block) = &node.block else {
            continue;
        };
        let Some(to) = &block.to else {
            continue;
        };
        if to.name() != variable::PREPARED_NUMBER {
            validation.error(
                IssueCode::DialToAnotherVariable,
                Some(&node.id),
                None,
                format!(
                    "a dial out places the number the caller dialled or {}, not {:?}",
                    variable::PREPARED_NUMBER,
                    to.name()
                ),
            );
        } else if !a_bot_may_give_one {
            validation.warning(
                IssueCode::NoPreparedNumber,
                Some(&node.id),
                "no Prepare bot block of this flow has its dial port connected, so unless another flow \
                 hands over a call with a number, a call reaching this block takes no route"
                    .to_owned(),
            );
        }
    }
}
