//! Where a transfer to a number outside the organisation goes, decided by the organisation's own
//! outbound flow.
//!
//! **A transfer must not be a second dial plan.** Which trunk a call leaves by, what number it shows
//! and whether the destination is allowed at all are decided in exactly one place — the flow an
//! administrator published for the calls their phones place — and a transfer out is one of those
//! calls. The alternative, which siphon-sip's own terminated transfer does when a controller tells it
//! nothing, is to build the new leg from the referring phone's own INVITE: that presents the phone's
//! extension to the carrier (which a carrier keying on the `From` user does not recognise), leaves
//! the trunk to whatever route a bare URI resolves to, and asks nobody whether the call was permitted.
//!
//! So the number is run through the real flow, by the one executor, exactly as a phone dialling it
//! would be. What comes back is the flow's own routing decision, which the caller turns into the same
//! `OutboundLeg` an `Action::DialOut` is turned into.
//!
//! # Why reading the flow's first commands is enough, and what it refuses
//!
//! [`siphon_pbx_flow::executor::CallExecutor::start`] runs the flow from its entry through every step
//! that needs nothing from the call — a `Match`, a `Schedule`, a `Set override` — and stops at the
//! first one that waits. An outbound flow's whole job is to reach a `Dial out`, so for every shape
//! that routes a call out without talking to the caller first, that decision is in the commands
//! `start` returns and the transfer can be placed inside the REFER's decision deadline with no
//! second round trip.
//!
//! A flow that does anything *else* first — answers the caller, plays it a notice, offers it a menu —
//! has that command come back instead, and the transfer is refused ([`Routed::NotPlaced`]). That is
//! the honest answer rather than a limitation worked around: the party being transferred is already
//! in a conversation, and answering or playing to them is not something a transfer may do to them.
//! A flow that routes the number to a hang-up or a rejection is refused by the same arm, which is the
//! toll gate doing its job — "this organisation does not call that number" is a decision the flow
//! makes, and a transfer may not go round it.
//!
//! # Following a hand-over
//!
//! A flow may hand the call to another flow of the organisation (a go-to-flow block), and an outbound
//! flow split by destination does exactly that before it dials. So the routing follows the hand-over the
//! way a live call does: it asks [`LiveFlows`] for the flow, gives the executor the answer, and reads the
//! commands that come of it. The executor's own limit on hand-overs is what ends a loop between flows,
//! and a flow that cannot be had takes the block's `unavailable` port, which is the flow's own decision
//! like any other.
//!
//! Nothing else here touches the database or the clock beyond the instant it is given, and every arm of it
//! is tested against a flow built in the test.

use std::sync::Arc;

use jiff::Timestamp;
use siphon_pbx_core::TenantId;
use siphon_pbx_flow::directory::Directory;
use siphon_pbx_flow::executor::{CallExecutor, CallInfo, Command, Event, InboundLeg, LoadedFlow};
use siphon_pbx_flow::ids::TrunkId;
use siphon_pbx_flow::model::{CallerId, Flow};

use crate::resolve::LiveFlows;

/// What the organisation's outbound flow decided about a transfer target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Routed {
    /// The flow places the call out: through these trunks, in order, presenting this identity.
    OutThroughTrunks {
        trunks: Vec<TrunkId>,
        /// The number as the flow wrote it for the carrier, which is not always the number asked for:
        /// the block's own number form may have rewritten it.
        number: String,
        caller_id: CallerId,
        /// How long the flow's own `Dial out` block lets the number ring.
        ring_secs: u16,
    },
    /// The flow sends the call to a WhatsApp user, from this business number. Only a call placed for a voice
    /// bot through the API can be sent there; a transfer, a bot's transfer and the other placed calls
    /// refuse it, each on its own path, and say so.
    OutToWhatsApp {
        business_number: String,
        /// The WhatsApp user's number, E.164.
        number: String,
        ring_secs: u16,
    },
    /// The flow does not place this call out, so the transfer is not carried out. `why` names what it
    /// did instead, for the log; it is this side's own wording and carries nothing the asking party
    /// sent.
    NotPlaced { why: &'static str },
}

/// What the organisation's outbound flow does with `number`, for a transfer whose surviving party is
/// `caller_number`.
///
/// `inbound` is the leg the surviving party's call arrived on, when it came in over one of the organisation's
/// trunks: what the flow's dial out reads to try that trunk first or to present the number that was dialled.
///
/// `caller_number` is the party that stays on the call — the one who will be talking to the
/// transferred-to number — because that is who the flow's own `Match` blocks and its "show the
/// caller's number" caller-ID setting are about. It is not the referring phone: the referrer is
/// leaving.
pub async fn route_a_transfer_out<Flows: LiveFlows + ?Sized>(
    flows: &Flows,
    tenant: &TenantId,
    flow: &Arc<Flow>,
    directory: &(dyn Directory + Sync),
    number: &str,
    caller_number: &str,
    inbound: Option<&InboundLeg>,
    now: Timestamp,
) -> Routed {
    let call = CallInfo {
        caller_number: caller_number.to_owned(),
        // Nothing here says the surviving party withheld their number; the flow reads it as delivered.
        caller_withheld: false,
        caller_name: String::new(),
        dialled_number: number.to_owned(),
        inbound: inbound.cloned(),
    };
    let (mut executor, mut commands) = CallExecutor::start(Arc::clone(flow), call, now, directory);
    // The first command that is not bookkeeping. A timer is the executor arming its own clock and says
    // nothing about where the call goes, so it is passed over rather than read as "the flow did
    // something else" — otherwise a flow that happened to arm one before dialling would be refused.
    'decided: loop {
        for command in commands {
            match command {
                Command::StartTimer { .. } | Command::CancelTimer { .. } => continue,
                Command::GoToFlow { flow: target } => {
                    let event = match flows
                        .live_flow(tenant, &siphon_pbx_core::FlowId::from(&target))
                        .await
                    {
                        Ok(Some(live)) => Event::FlowLoaded {
                            flow: target,
                            version: live.version,
                            document: LoadedFlow(live.flow),
                        },
                        Ok(None) => Event::FlowUnavailable {
                            reason: format!("flow {target} does not exist or has no live version"),
                        },
                        Err(error) => {
                            tracing::error!(
                                organisation = %tenant,
                                flow = %target,
                                %error,
                                "the flow an outbound flow hands the call to could not be read to route a call out"
                            );
                            Event::FlowUnavailable {
                                reason: format!("flow {target} could not be read: {error}"),
                            }
                        }
                    };
                    commands = executor.handle(now, event, directory);
                    continue 'decided;
                }
                Command::DialOut {
                    trunks,
                    number,
                    caller_id,
                    timeout_ms,
                } => {
                    return Routed::OutThroughTrunks {
                        trunks,
                        number,
                        caller_id,
                        ring_secs: u16::try_from(timeout_ms / 1000).unwrap_or(u16::MAX),
                    };
                }
                Command::DialWhatsApp {
                    business_number,
                    number,
                    timeout_ms,
                } => {
                    return Routed::OutToWhatsApp {
                        business_number,
                        number,
                        ring_secs: u16::try_from(timeout_ms / 1000).unwrap_or(u16::MAX),
                    };
                }
                other => {
                    return Routed::NotPlaced {
                        why: what_it_did_instead(&other),
                    };
                }
            }
        }
        // No command at all: a flow whose entry leads nowhere, which the validator refuses to publish, so
        // this is a version published before that check or one whose entry block is the whole flow.
        return Routed::NotPlaced {
            why: "the organisation's outbound flow does nothing with it",
        };
    }
}

/// Why a transfer or a call placed outside a flow is not sent to WhatsApp, as it is logged and as a refusal
/// names it.
pub(crate) const WHATSAPP_NOT_HERE: &str = "the organisation's outbound flow sends that number to WhatsApp, \
     which only a phone or browser dialling it, or a call placed for a voice bot through the API, can do";

/// What to say in the log about a flow that did something other than place the call out.
///
/// One phrase per command family rather than per command, because what the reader needs is "the flow
/// wanted to talk to the caller" or "the flow refused the number", not the name of a block.
fn what_it_did_instead(command: &Command) -> &'static str {
    match command {
        Command::Hangup { .. } => {
            "the organisation's outbound flow does not place a call to that number: it ends the call \
             instead, which is the answer a transfer must not go round"
        }
        Command::Answer
        | Command::Play { .. }
        | Command::PlayTone { .. }
        | Command::StopPlayback => {
            "the organisation's outbound flow answers the caller and plays to it before placing the \
             call, which cannot be done to a party who is already in a conversation"
        }
        Command::Divert { .. } => {
            "the organisation's outbound flow diverts that number rather than placing it out, and a \
             transfer has no second party to divert"
        }
        _ => {
            "the organisation's outbound flow does something other than place a call to that number \
             before it reaches a trunk"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::directory::StaticDirectory;
    use siphon_pbx_flow::ids::{NodeId, PortId, PromptId};
    use siphon_pbx_flow::model::{Announcement, Block, DialOut, Edge, Node, Position, port};
    use siphon_pbx_flow::numbers::{NumberForm, NumberPlan};

    fn at() -> Timestamp {
        "2026-10-08T09:00:00Z".parse().expect("a timestamp")
    }

    /// The organisation's directory. **The number plan is load-bearing**: a `Dial out` block reads the
    /// dialled number against it and places nothing without one, which is the executor's own rule and
    /// the reason a directory with no plan would make every one of these tests report `NotPlaced` for
    /// the wrong reason.
    fn directory() -> StaticDirectory {
        StaticDirectory::new().with_number_plan(NumberPlan {
            country_code: "99".to_owned(),
            national_prefix: "0".to_owned(),
            international_prefix: "00".to_owned(),
            emergency_numbers: vec!["112".to_owned()],
            premium_prefixes: Vec::new(),
            extension_digits: 6,
        })
    }

    fn tenant() -> TenantId {
        TenantId::new("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b")
    }

    /// An organisation whose outbound flow hands the call to no other flow, so nothing is asked of it.
    struct NoOtherFlows;

    impl LiveFlows for NoOtherFlows {
        fn live_flow<'a>(
            &'a self,
            _tenant: &'a TenantId,
            _flow: &'a siphon_pbx_core::FlowId,
        ) -> crate::resolve::LiveFlowFuture<'a> {
            Box::pin(async { Ok(None) })
        }
    }

    /// An organisation with these flows live, as `(id, version, document)`, answering for its own tenant only.
    struct SomeFlows(Vec<(&'static str, i32, Arc<Flow>)>);

    impl LiveFlows for SomeFlows {
        fn live_flow<'a>(
            &'a self,
            tenant: &'a TenantId,
            flow: &'a siphon_pbx_core::FlowId,
        ) -> crate::resolve::LiveFlowFuture<'a> {
            Box::pin(async move {
                Ok(self
                    .0
                    .iter()
                    .filter(|_| *tenant == self::tenant())
                    .find(|(id, _, _)| *id == flow.as_str())
                    .map(|(_, version, document)| crate::resolve::LiveFlowVersion {
                        version: *version,
                        flow: Arc::clone(document),
                    }))
            })
        }
    }

    const MAIN: &str = "5d0c1b2a-3e4f-4a5b-8c6d-7e8f9a0b1c2d";
    const SECOND: &str = "7e8f9a0b-1c2d-4e3f-8a4b-5c6d7e8f9a0b";

    /// An outbound flow that hands every call to `target`.
    fn flow_handing_to(target: &str) -> Arc<Flow> {
        Arc::new(Flow {
            name: "Splits calls".to_owned(),
            nodes: vec![
                node("start", Block::Outbound),
                node(
                    "hand_over",
                    Block::GoToFlow(siphon_pbx_flow::model::GoToFlow {
                        flow: siphon_pbx_flow::ids::FlowId::from(target),
                    }),
                ),
                node("stop", Block::HangUp),
            ],
            edges: vec![
                edge("start", "hand_over"),
                Edge {
                    from: NodeId::from("hand_over"),
                    port: PortId::from(port::UNAVAILABLE),
                    to: NodeId::from("stop"),
                },
            ],
        })
    }

    /// An outbound flow that hands the call to another flow is followed there, as a live call is: the
    /// trunk the other flow dials is the one the transfer leaves by.
    #[tokio::test]
    async fn a_transfer_out_follows_the_outbound_flow_into_the_flow_it_hands_the_call_to() {
        let flows = SomeFlows(vec![(SECOND, 4, flow_that_dials(CallerId::Trunk))]);
        assert_eq!(
            route_a_transfer_out(
                &flows,
                &tenant(),
                &flow_handing_to(SECOND),
                &directory(),
                "+15550199",
                "+15550142",
                None,
                at()
            )
            .await,
            Routed::OutThroughTrunks {
                trunks: vec![TrunkId::from("main")],
                number: "+15550199".to_owned(),
                caller_id: CallerId::Trunk,
                ring_secs: 30,
            }
        );
    }

    /// The same flow with the other flow gone takes `unavailable`, which here hangs up, so the transfer is
    /// refused: the positive control is the test above.
    #[tokio::test]
    async fn a_transfer_out_through_a_flow_that_cannot_be_had_is_refused() {
        let Routed::NotPlaced { why } = route_a_transfer_out(
            &SomeFlows(Vec::new()),
            &tenant(),
            &flow_handing_to(SECOND),
            &directory(),
            "+15550199",
            "+15550142",
            None,
            at(),
        )
        .await
        else {
            panic!("a hand-over that fails must not place a transfer");
        };
        assert!(why.contains("ends the call"), "{why}");
    }

    /// Two outbound flows handing the call back and forth end at the executor's limit, and the transfer is
    /// refused rather than the routing never returning.
    #[tokio::test]
    async fn a_transfer_out_through_flows_that_hand_the_call_back_and_forth_is_refused() {
        let flows = SomeFlows(vec![
            (MAIN, 1, flow_handing_to(SECOND)),
            (SECOND, 2, flow_handing_to(MAIN)),
        ]);
        assert!(matches!(
            route_a_transfer_out(
                &flows,
                &tenant(),
                &flow_handing_to(SECOND),
                &directory(),
                "+15550199",
                "+15550142",
                None,
                at()
            )
            .await,
            Routed::NotPlaced { .. }
        ));
    }

    fn node(id: &str, block: Block) -> Node {
        Node {
            id: NodeId::from(id),
            position: Position::default(),
            label: None,
            block,
        }
    }

    fn edge(from: &str, to: &str) -> Edge {
        Edge {
            from: NodeId::from(from),
            port: PortId::from(port::NEXT),
            to: NodeId::from(to),
        }
    }

    fn dial_out(caller_id: CallerId) -> Block {
        Block::DialOut(DialOut {
            trunks: vec![TrunkId::from("main")],
            every_outbound_trunk: false,
            inbound_trunk_first: false,
            whatsapp: None,
            to: None,
            number: NumberForm::AsDialled,
            caller_id,
            ring_secs: 30,
        })
    }

    /// The ordinary outbound flow: a call a phone places goes out over one trunk.
    fn flow_that_dials(caller_id: CallerId) -> Arc<Flow> {
        Arc::new(Flow {
            name: "Calls going out".to_owned(),
            nodes: vec![
                node("start", Block::Outbound),
                node("carrier", dial_out(caller_id)),
            ],
            edges: vec![edge("start", "carrier")],
        })
    }

    #[tokio::test]
    async fn a_transfer_out_takes_the_trunk_and_the_identity_the_outbound_flow_names() {
        assert_eq!(
            route_a_transfer_out(
                &NoOtherFlows,
                &tenant(),
                &flow_that_dials(CallerId::Trunk),
                &directory(),
                "+15550199",
                "+15550142",
                None,
                at()
            )
            .await,
            Routed::OutThroughTrunks {
                trunks: vec![TrunkId::from("main")],
                number: "+15550199".to_owned(),
                caller_id: CallerId::Trunk,
                ring_secs: 30,
            }
        );
    }

    fn flow_that_dials_whatsapp() -> Arc<Flow> {
        Arc::new(Flow {
            name: "Calls WhatsApp".to_owned(),
            nodes: vec![
                node("start", Block::Outbound),
                node(
                    "meta",
                    Block::DialOut(DialOut {
                        trunks: Vec::new(),
                        every_outbound_trunk: false,
                        inbound_trunk_first: false,
                        whatsapp: Some(siphon_pbx_flow::model::DialOutWhatsApp {
                            business_number: "+15550123".to_owned(),
                        }),
                        to: None,
                        number: NumberForm::E164,
                        caller_id: CallerId::Trunk,
                        ring_secs: 30,
                    }),
                ),
            ],
            edges: vec![edge("start", "meta")],
        })
    }

    #[tokio::test]
    async fn a_transfer_out_through_a_whatsapp_dial_is_routed_as_one_and_the_trunk_dial_is_not() {
        let routed = route_a_transfer_out(
            &NoOtherFlows,
            &tenant(),
            &flow_that_dials_whatsapp(),
            &directory().with_whatsapp_number_placing_calls("+15550123"),
            "+15550199",
            "+15550142",
            None,
            at(),
        )
        .await;
        assert_eq!(
            routed,
            Routed::OutToWhatsApp {
                business_number: "+15550123".to_owned(),
                number: "+15550199".to_owned(),
                ring_secs: 30,
            }
        );
        // The control: the ordinary flow still routes to its trunk, so the arm above is not a catch-all.
        assert!(matches!(
            route_a_transfer_out(
                &NoOtherFlows,
                &tenant(),
                &flow_that_dials(CallerId::Trunk),
                &directory(),
                "+15550199",
                "+15550142",
                None,
                at()
            )
            .await,
            Routed::OutThroughTrunks { .. }
        ));
    }

    /// The default outbound flow a provisioning system gives an organisation names no trunk: a transfer
    /// through it leaves over the organisation's outbound trunks as the call's directory has them, in
    /// their order, and with none it is refused rather than placed nowhere.
    #[tokio::test]
    async fn a_transfer_out_through_the_default_outbound_flow_takes_the_organisations_outbound_trunks()
     {
        let flow = Arc::new(siphon_pbx_core::default_outbound_flow::build(
            &siphon_pbx_core::default_outbound_flow::DefaultOutboundFlow::default(),
        ));
        let with_trunks = directory()
            .with_trunk("first")
            .with_trunk("second")
            .with_forwarding_trunk("first")
            .with_forwarding_trunk("second");
        assert_eq!(
            route_a_transfer_out(
                &NoOtherFlows,
                &tenant(),
                &flow,
                &with_trunks,
                "+15550199",
                "+15550142",
                None,
                at()
            )
            .await,
            Routed::OutThroughTrunks {
                trunks: vec![TrunkId::from("first"), TrunkId::from("second")],
                number: "+15550199".to_owned(),
                caller_id: CallerId::Trunk,
                ring_secs: 30,
            }
        );
        // The same flow while the organisation has no outbound trunk: not placed.
        let Routed::NotPlaced { why } = route_a_transfer_out(
            &NoOtherFlows,
            &tenant(),
            &flow,
            &directory(),
            "+15550199",
            "+15550142",
            None,
            at(),
        )
        .await
        else {
            panic!("a dial out with no outbound trunk must not place a transfer");
        };
        assert!(why.contains("ends the call"), "{why}");
    }

    /// The caller the flow is run for is the party that **stays**, so a flow that shows the caller's
    /// own number shows that party's and not the referrer's. Asserted as the policy the flow chose
    /// rather than as a number, because turning the policy into a number is the adapter's half.
    #[tokio::test]
    async fn the_identity_policy_comes_back_for_the_surviving_party() {
        assert_eq!(
            route_a_transfer_out(
                &NoOtherFlows,
                &tenant(),
                &flow_that_dials(CallerId::Caller),
                &directory(),
                "+15550199",
                "+15550142",
                None,
                at()
            )
            .await,
            Routed::OutThroughTrunks {
                trunks: vec![TrunkId::from("main")],
                number: "+15550199".to_owned(),
                caller_id: CallerId::Caller,
                ring_secs: 30,
            }
        );
    }

    /// A flow that refuses the number refuses the transfer, which is the toll gate working.
    ///
    /// The positive control is the test above: the same function over a flow that *does* dial reaches
    /// `OutThroughTrunks`, so this is about the flow's decision and not about every input being
    /// refused.
    #[tokio::test]
    async fn a_number_the_outbound_flow_hangs_up_on_is_not_transferred_to() {
        let flow = Arc::new(Flow {
            name: "Nothing goes out".to_owned(),
            nodes: vec![node("start", Block::Outbound), node("stop", Block::HangUp)],
            edges: vec![edge("start", "stop")],
        });
        let Routed::NotPlaced { why } = route_a_transfer_out(
            &NoOtherFlows,
            &tenant(),
            &flow,
            &directory(),
            "+15550199",
            "+15550142",
            None,
            at(),
        )
        .await
        else {
            panic!("a flow that hangs up must not place a transfer");
        };
        assert!(why.contains("ends the call"), "{why}");
    }

    /// A flow that answers and plays before dialling refuses the transfer too, and for its own reason:
    /// the party being transferred is already in a conversation.
    #[tokio::test]
    async fn an_outbound_flow_that_talks_to_the_caller_first_does_not_place_a_transfer() {
        let flow = Arc::new(Flow {
            name: "Notice first".to_owned(),
            nodes: vec![
                node("start", Block::Outbound),
                node(
                    "notice",
                    Block::Announcement(Announcement {
                        prompt: PromptId::from("notice"),
                    }),
                ),
                node("carrier", dial_out(CallerId::Trunk)),
            ],
            edges: vec![edge("start", "notice"), edge("notice", "carrier")],
        });
        let Routed::NotPlaced { why } = route_a_transfer_out(
            &NoOtherFlows,
            &tenant(),
            &flow,
            &directory(),
            "+15550199",
            "+15550142",
            None,
            at(),
        )
        .await
        else {
            panic!("a flow that answers first must not place a transfer");
        };
        assert!(why.contains("answers the caller"), "{why}");
    }

    /// A flow with nothing in it is refused rather than panicking or dialling nowhere.
    #[tokio::test]
    async fn an_outbound_flow_with_no_entry_places_nothing() {
        let flow = Arc::new(Flow {
            name: "Empty".to_owned(),
            nodes: Vec::new(),
            edges: Vec::new(),
        });
        assert!(matches!(
            route_a_transfer_out(
                &NoOtherFlows,
                &tenant(),
                &flow,
                &directory(),
                "+15550199",
                "+15550142",
                None,
                at()
            )
            .await,
            Routed::NotPlaced { .. }
        ));
    }

    /// An outbound flow that lets only one caller out, named in E.164. The caller this side was handed is
    /// the number as delivered, without its `+`; the flow still recognises it, because the executor reads
    /// the caller's number against the organisation's plan before the flow sees it.
    #[tokio::test]
    async fn an_outbound_flow_matching_a_caller_in_e164_recognises_one_delivered_without_its_plus()
    {
        use siphon_pbx_flow::model::{MatchCase, MatchVariable, Matcher, variable};
        let flow = Arc::new(Flow {
            name: "Only one caller goes out".to_owned(),
            nodes: vec![
                node("start", Block::Outbound),
                node(
                    "who",
                    Block::MatchVariable(MatchVariable {
                        name: variable::CALLER_NUMBER.to_owned(),
                        cases: vec![MatchCase {
                            port: PortId::from("allowed"),
                            matcher: Matcher::Equals {
                                value: "+995550142".to_owned(),
                            },
                        }],
                    }),
                ),
                node("carrier", dial_out(CallerId::Trunk)),
                node("stop", Block::HangUp),
            ],
            edges: vec![
                edge("start", "who"),
                Edge {
                    from: NodeId::from("who"),
                    port: PortId::from("allowed"),
                    to: NodeId::from("carrier"),
                },
                Edge {
                    from: NodeId::from("who"),
                    port: PortId::from(port::NO_MATCH),
                    to: NodeId::from("stop"),
                },
            ],
        });
        assert!(matches!(
            route_a_transfer_out(
                &NoOtherFlows,
                &tenant(),
                &flow,
                &directory(),
                "+15550199",
                "995550142",
                None,
                at()
            )
            .await,
            Routed::OutThroughTrunks { .. }
        ));
        // The control: another caller, delivered the same way, is not let out.
        assert!(matches!(
            route_a_transfer_out(
                &NoOtherFlows,
                &tenant(),
                &flow,
                &directory(),
                "+15550199",
                "995550143",
                None,
                at()
            )
            .await,
            Routed::NotPlaced { .. }
        ));
    }
}
