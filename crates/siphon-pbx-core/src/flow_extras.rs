//! What the operator API may add to the fixed-shape flows it writes: a pool of bots in place of the one bot a
//! voice block names, and a Listen step at the start of the flow.
//!
//! **Both are the flow's own blocks, not new settings.** The pool is the voice blocks' `pool` field
//! ([`BotPool`]) and the listener is the [`Listen`] block, with the settings the editor gives it. This module only
//! puts them in the flow a route has built, and holds them to the rules the flow validator already has, so
//! there is no second implementation of "which pools are allowed" or "which listeners are allowed".
//!
//! **A request that sets `listen` is the organisation's consent to the call's audio leaving the machine** for
//! its listener, exactly as drawing the step in the editor is: the Listen step is the only switch there is.
//!
//! **Refusals name the request field.** [`FlowExtras::check`] validates the built flow and reports the
//! validator's own errors about the pool or the listener as `pool: ...` or `listen: ...`, which is what the API
//! answers with as a 422. Anything else the validator finds is left for the publish, which reports it as it
//! always did.

use siphon_pbx_flow::directory::Directory;
use siphon_pbx_flow::ids::{NodeId, PortId};
use siphon_pbx_flow::model::{Block, BotPool, Edge, Flow, Listen, Node, Position, port};
use siphon_pbx_flow::validate::{IssueCode, Severity, validate};

use crate::error::{Error, Result};

/// The id of the Listen step this module adds, when no block of the flow has taken it.
pub const LISTEN_NODE: &str = "listen";

/// The pool and the listener a request asks for. [`FlowExtras::default`] is neither: a flow is then exactly what
/// the route built without them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FlowExtras {
    /// Several bots that share the voice blocks' calls, in place of the one bot they name.
    pub pool: Option<BotPool>,
    /// A listener for the call's audio, started before anything else in the flow.
    pub listen: Option<Listen>,
}

impl FlowExtras {
    /// Whether the request asked for neither.
    pub fn is_empty(&self) -> bool {
        self.pool.is_none() && self.listen.is_none()
    }

    /// Put the pool and the listener in `flow`.
    ///
    /// [`Error::NoVoiceBlock`] when a pool is asked for and the flow has no Voice bot block to put it in;
    /// [`Error::Invalid`] naming `listen` when the flow's first block leads nowhere to put the step before.
    pub fn apply(&self, flow: &mut Flow) -> Result<()> {
        if let Some(pool) = &self.pool {
            set_voice_pool(flow, pool)?;
        }
        if let Some(listen) = &self.listen
            && !prepend_listen(flow, listen)
        {
            return Err(Error::Invalid(
                "listen: the flow's first block leads nowhere, so there is no start to put a listener at"
                    .to_owned(),
            ));
        }
        Ok(())
    }

    /// Validate `flow` against `directory` and refuse, naming the field, anything the validator finds wrong with
    /// the pool or the listener this request put in it. [`Error::Invalid`] with every such message.
    pub fn check(&self, flow: &Flow, directory: &dyn Directory) -> Result<()> {
        if self.is_empty() {
            return Ok(());
        }
        let validation = validate(flow, directory);
        let mut messages = Vec::new();
        for issue in validation
            .issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
        {
            let at_pool = self.pool.is_some()
                && matches!(
                    issue.code,
                    IssueCode::InvalidBotPool
                        | IssueCode::UnknownVoiceBot
                        | IssueCode::AmbiguousVoiceBot
                )
                && issue.node.as_ref().is_some_and(|node| {
                    flow.nodes
                        .iter()
                        .find(|candidate| &candidate.id == node)
                        .is_some_and(|candidate| has_pool(&candidate.block))
                });
            let at_listener = self.listen.is_some()
                && issue.node.as_ref().is_some_and(|node| {
                    flow.nodes
                        .iter()
                        .find(|candidate| &candidate.id == node)
                        .is_some_and(|candidate| matches!(candidate.block, Block::Listen(_)))
                });
            if at_pool {
                messages.push(format!("pool: {}", issue.message));
            } else if at_listener {
                messages.push(format!("listen: {}", issue.message));
            }
        }
        if messages.is_empty() {
            return Ok(());
        }
        Err(Error::Invalid(messages.join("; ")))
    }
}

fn has_pool(block: &Block) -> bool {
    match block {
        Block::VoiceBot(block) => block.pool.is_some(),
        Block::PrepareVoiceBot(block) => block.pool.is_some(),
        _ => false,
    }
}

/// Name `pool` in every Voice bot block of `flow`, and in every Prepare bot block, which has to prepare the
/// bots the conversation will be with, and no single bot beside it (a block names one bot or a pool). Nothing
/// else in the flow is touched. Says whether anything changed.
///
/// [`Error::NoVoiceBlock`] when the flow has no Voice bot block (a Prepare bot block alone is not one), and the
/// flow is as it was.
pub fn set_voice_pool(flow: &mut Flow, pool: &BotPool) -> Result<bool> {
    if !flow
        .nodes
        .iter()
        .any(|node| matches!(node.block, Block::VoiceBot(_)))
    {
        return Err(Error::NoVoiceBlock);
    }
    let mut changed = false;
    for node in &mut flow.nodes {
        let (named, chosen) = match &mut node.block {
            Block::VoiceBot(block) => (&mut block.bot, &mut block.pool),
            Block::PrepareVoiceBot(block) => (&mut block.bot, &mut block.pool),
            _ => continue,
        };
        if named.is_some() || chosen.as_ref() != Some(pool) {
            *named = None;
            *chosen = Some(pool.clone());
            changed = true;
        }
    }
    Ok(changed)
}

/// Put a Listen step between the flow's entry block and what the entry's `next` port led to: the entry now
/// leads to the step, and the step's `next` and `failed` ports both lead on to where the entry led, so the
/// call carries on whether or not the copy started. Says whether it was done: `false`, with the flow as it
/// was, when the flow has no entry or its entry has no cable on `next`.
pub fn prepend_listen(flow: &mut Flow, listen: &Listen) -> bool {
    let Some(entry) = flow.entries().next() else {
        return false;
    };
    let entry_id = entry.id.clone();
    let entry_position = entry.position;
    let Some(first) = flow
        .edges
        .iter()
        .position(|edge| edge.from == entry_id && edge.port.as_str() == port::NEXT)
    else {
        return false;
    };
    let target = flow.edges[first].to.clone();
    let target_x = flow
        .nodes
        .iter()
        .find(|node| node.id == target)
        .map_or(entry_position.x + 280.0, |node| node.position.x);
    let mut identifier = LISTEN_NODE.to_owned();
    let mut suffix = 2;
    while flow.nodes.iter().any(|node| node.id.as_str() == identifier) {
        identifier = format!("{LISTEN_NODE}-{suffix}");
        suffix += 1;
    }
    let listener = NodeId::from(identifier.as_str());
    flow.nodes.push(Node {
        id: listener.clone(),
        position: Position {
            x: f64::midpoint(entry_position.x, target_x),
            y: entry_position.y - 120.0,
        },
        label: None,
        block: Block::Listen(listen.clone()),
    });
    flow.edges[first].to = listener.clone();
    for from_port in [port::NEXT, port::FAILED] {
        flow.edges.push(Edge {
            from: listener.clone(),
            port: PortId::from(from_port),
            to: target.clone(),
        });
    }
    true
}

#[cfg(test)]
mod tests {
    use siphon_pbx_flow::directory::StaticDirectory;
    use siphon_pbx_flow::distribution::Rule;
    use siphon_pbx_flow::model::{
        Announcement, ListenChannels, ListenDirection, PoolMember, PrepareVoiceBot, Transcribe,
        VoiceBot,
    };

    use super::*;

    const FIRST: &str = "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";
    const SECOND: &str = "1b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";

    fn directory() -> StaticDirectory {
        StaticDirectory::new()
            .with_voice_bot(FIRST)
            .with_voice_bot(SECOND)
            .with_deployment_voice_bot("operator-bot")
    }

    fn node(id: &str, block: Block) -> Node {
        Node {
            id: NodeId::from(id),
            position: Position { x: 0.0, y: 0.0 },
            label: None,
            block,
        }
    }

    fn edge(from: &str, from_port: &str, to: &str) -> Edge {
        Edge {
            from: NodeId::from(from),
            port: PortId::from(from_port),
            to: NodeId::from(to),
        }
    }

    /// Outbound entry, then a voice block, as the placed-call flow is.
    fn one_bot_flow() -> Flow {
        Flow {
            name: "Test".to_owned(),
            nodes: vec![
                node("outbound", Block::Outbound),
                node(
                    "bot",
                    Block::VoiceBot(VoiceBot {
                        bot: Some(VoiceBotId::from(FIRST)),
                        pool: None,
                        instructions: "Help.".to_owned(),
                        max_secs: 600,
                        destinations: None,
                    }),
                ),
                node("done", Block::HangUp),
                node("gone", Block::HangUp),
            ],
            edges: vec![
                edge("outbound", port::NEXT, "bot"),
                edge("bot", port::COMPLETED, "done"),
                edge("bot", port::UNAVAILABLE, "gone"),
            ],
        }
    }

    use siphon_pbx_flow::ids::VoiceBotId;

    fn pool(weights: [u32; 2]) -> BotPool {
        BotPool {
            rule: Rule::Percentage,
            members: vec![
                PoolMember {
                    bot: VoiceBotId::from(FIRST),
                    weight: weights[0],
                    max_concurrent: Some(4),
                },
                PoolMember {
                    bot: VoiceBotId::from(SECOND),
                    weight: weights[1],
                    max_concurrent: None,
                },
            ],
        }
    }

    fn listener() -> Listen {
        Listen {
            bot: Some(VoiceBotId::from(FIRST)),
            direction: ListenDirection::Both,
            channels: ListenChannels::Stereo,
            sample_rate: 16_000,
        }
    }

    fn invalid(result: Result<()>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn a_pool_replaces_the_single_bot_in_the_voice_block_and_nothing_else_changes() {
        let mut flow = one_bot_flow();
        let before = flow.clone();
        let extras = FlowExtras {
            pool: Some(pool([3, 1])),
            listen: None,
        };
        extras.apply(&mut flow).expect("applied");
        let Block::VoiceBot(block) = &flow.nodes[1].block else {
            panic!("a voice block");
        };
        assert_eq!(block.bot, None);
        assert_eq!(block.pool, Some(pool([3, 1])));
        assert_eq!(flow.edges, before.edges);
        assert_eq!(flow.nodes.len(), before.nodes.len());
        extras.check(&flow, &directory()).expect("a valid pool");
    }

    #[test]
    fn a_pool_goes_in_a_prepare_block_too() {
        let mut flow = one_bot_flow();
        flow.nodes.push(node(
            "prepare",
            Block::PrepareVoiceBot(PrepareVoiceBot {
                bot: Some(VoiceBotId::from(FIRST)),
                pool: None,
                max_wait_secs: 10,
            }),
        ));
        set_voice_pool(&mut flow, &pool([1, 1])).expect("set");
        let Block::PrepareVoiceBot(block) = &flow.nodes[4].block else {
            panic!("a prepare block");
        };
        assert_eq!(block.bot, None);
        assert_eq!(block.pool, Some(pool([1, 1])));
    }

    #[test]
    fn a_pool_in_a_flow_with_no_voice_block_is_refused_and_leaves_the_flow() {
        let mut flow = one_bot_flow();
        flow.nodes.remove(1);
        let before = flow.clone();
        assert!(matches!(
            FlowExtras {
                pool: Some(pool([1, 1])),
                listen: None
            }
            .apply(&mut flow),
            Err(Error::NoVoiceBlock)
        ));
        assert_eq!(flow, before);
    }

    #[test]
    fn a_weight_of_zero_is_refused_naming_pool_and_one_of_one_is_the_control() {
        let extras = |weights| FlowExtras {
            pool: Some(pool(weights)),
            listen: None,
        };
        let mut flow = one_bot_flow();
        extras([1, 1]).apply(&mut flow).expect("applied");
        extras([1, 1]).check(&flow, &directory()).expect("accepted");
        let mut flow = one_bot_flow();
        extras([0, 1]).apply(&mut flow).expect("applied");
        let message = invalid(extras([0, 1]).check(&flow, &directory()));
        assert!(message.starts_with("pool: "), "{message}");
        assert!(message.contains("weight"), "{message}");
    }

    #[test]
    fn a_pool_naming_an_unknown_bot_the_operators_bot_or_too_many_is_refused_naming_pool() {
        let extras = |pool| FlowExtras {
            pool: Some(pool),
            listen: None,
        };
        let refused = |pool: BotPool| {
            let mut flow = one_bot_flow();
            let asked = extras(pool);
            asked.apply(&mut flow).expect("applied");
            invalid(asked.check(&flow, &directory()))
        };
        let mut unknown = pool([1, 1]);
        unknown.members[1].bot = VoiceBotId::from("3b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b");
        let message = refused(unknown);
        assert!(
            message.starts_with("pool: ") && message.contains("does not exist"),
            "{message}"
        );
        let mut reserved = pool([1, 1]);
        reserved.members[1].bot = VoiceBotId::from("operator");
        let message = refused(reserved);
        assert!(
            message.starts_with("pool: ") && message.contains("operator"),
            "{message}"
        );
        let mut crowded = pool([1, 1]);
        crowded.members = (0..=siphon_pbx_flow::model::MAX_POOL_MEMBERS)
            .map(|index| PoolMember {
                bot: VoiceBotId::from(format!("{index}b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b")),
                weight: 1,
                max_concurrent: None,
            })
            .collect();
        let message = refused(crowded);
        assert!(message.starts_with("pool: "), "{message}");
        let mut single = pool([1, 1]);
        single.members.truncate(1);
        let message = refused(single);
        assert!(message.contains("at least two"), "{message}");
    }

    #[test]
    fn a_listener_goes_first_and_both_its_ports_lead_on_to_where_the_entry_led() {
        let mut flow = one_bot_flow();
        let extras = FlowExtras {
            pool: None,
            listen: Some(listener()),
        };
        extras.apply(&mut flow).expect("applied");
        assert_eq!(
            flow.nodes.last().map(|node| &node.block),
            Some(&Block::Listen(listener()))
        );
        let entry = NodeId::from("outbound");
        assert_eq!(
            flow.next(&entry, &PortId::from(port::NEXT))
                .map(NodeId::as_str),
            Some(LISTEN_NODE)
        );
        let listen = NodeId::from(LISTEN_NODE);
        for from_port in [port::NEXT, port::FAILED] {
            assert_eq!(
                flow.next(&listen, &PortId::from(from_port))
                    .map(NodeId::as_str),
                Some("bot"),
                "{from_port}"
            );
        }
        extras.check(&flow, &directory()).expect("a valid listener");
        assert!(
            validate(&flow, &directory()).is_publishable(),
            "{:?}",
            validate(&flow, &directory()).issues
        );
    }

    #[test]
    fn a_listener_takes_a_free_node_id_when_the_flow_already_has_a_listen_node() {
        let mut flow = one_bot_flow();
        flow.nodes.push(node(
            LISTEN_NODE,
            Block::Announcement(Announcement {
                prompt: siphon_pbx_flow::ids::PromptId::from("x"),
            }),
        ));
        assert!(prepend_listen(&mut flow, &listener()));
        assert!(
            flow.nodes.iter().any(
                |node| node.id.as_str() == "listen-2" && matches!(node.block, Block::Listen(_))
            )
        );
    }

    #[test]
    fn a_flow_whose_entry_leads_nowhere_takes_no_listener_and_is_refused_naming_listen() {
        let mut flow = one_bot_flow();
        flow.edges.remove(0);
        let before = flow.clone();
        let message = invalid(
            FlowExtras {
                pool: None,
                listen: Some(listener()),
            }
            .apply(&mut flow),
        );
        assert!(message.starts_with("listen: "), "{message}");
        assert_eq!(flow, before);
    }

    #[test]
    fn stereo_of_one_party_is_refused_naming_listen_and_both_parties_is_the_control() {
        let asked = |direction, channels| FlowExtras {
            pool: None,
            listen: Some(Listen {
                direction,
                channels,
                ..listener()
            }),
        };
        let build = |extras: &FlowExtras| {
            let mut flow = one_bot_flow();
            extras.apply(&mut flow).expect("applied");
            flow
        };
        let fine = asked(ListenDirection::Both, ListenChannels::Stereo);
        fine.check(&build(&fine), &directory()).expect("accepted");
        let mono = asked(ListenDirection::Caller, ListenChannels::Mono);
        mono.check(&build(&mono), &directory()).expect("mono");
        let refused = asked(ListenDirection::Caller, ListenChannels::Stereo);
        let message = invalid(refused.check(&build(&refused), &directory()));
        assert!(
            message.starts_with("listen: ") && message.contains("stereo"),
            "{message}"
        );
    }

    #[test]
    fn a_listener_naming_an_unknown_bot_or_a_bad_sample_rate_is_refused_naming_listen() {
        let refused = |listen: Listen| {
            let extras = FlowExtras {
                pool: None,
                listen: Some(listen),
            };
            let mut flow = one_bot_flow();
            extras.apply(&mut flow).expect("applied");
            invalid(extras.check(&flow, &directory()))
        };
        let message = refused(Listen {
            bot: Some(VoiceBotId::from("3b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b")),
            ..listener()
        });
        assert!(message.starts_with("listen: "), "{message}");
        let message = refused(Listen {
            sample_rate: 44_100,
            ..listener()
        });
        assert!(message.starts_with("listen: "), "{message}");
    }

    #[test]
    fn a_listener_beside_a_transcript_is_accepted_and_a_bad_listener_beside_it_is_still_refused_naming_listen()
     {
        let mut with_transcript = one_bot_flow();
        with_transcript.nodes.push(node(
            "transcribe",
            Block::Transcribe(Transcribe { summarise: false }),
        ));
        with_transcript.edges[0] = edge("outbound", port::NEXT, "transcribe");
        with_transcript
            .edges
            .push(edge("transcribe", port::NEXT, "done"));
        with_transcript
            .edges
            .push(edge("transcribe", port::FAILED, "done"));
        // The control: the transcript on its own validates.
        assert!(
            validate(&with_transcript, &directory()).is_publishable(),
            "{:?}",
            validate(&with_transcript, &directory()).issues
        );
        let extras = FlowExtras {
            pool: None,
            listen: Some(listener()),
        };
        let mut accepted = with_transcript.clone();
        extras.apply(&mut accepted).expect("applied");
        extras
            .check(&accepted, &directory())
            .expect("a listener and a transcript are separate copies and share a path");
        // The positive control: the same flow with a listener that is wrong in its own right is refused
        // and named, so the acceptance above is the check letting the pair through and not the check
        // having nothing to say.
        let bad = FlowExtras {
            pool: None,
            listen: Some(Listen {
                direction: ListenDirection::Caller,
                ..listener()
            }),
        };
        bad.apply(&mut with_transcript).expect("applied");
        let message = invalid(bad.check(&with_transcript, &directory()));
        assert!(message.starts_with("listen: "), "{message}");
    }

    #[test]
    fn no_extras_change_nothing_and_check_nothing() {
        let mut flow = one_bot_flow();
        let before = flow.clone();
        let none = FlowExtras::default();
        assert!(none.is_empty());
        none.apply(&mut flow).expect("applied");
        none.check(&flow, &StaticDirectory::new()).expect("checked");
        assert_eq!(flow, before);
    }
}
