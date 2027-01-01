//! A voice bot's transfer to a number, on a call that came in over the organisation's second trunk: which
//! trunk it leaves by and which number it presents, as the organisation's outbound flow decides. The flow's own
//! ordering and caller-ID rules are the flow engine's, tested there; this is that the live call hands the
//! outbound flow the leg it arrived on and that every leg it places is built with the decision.

use siphon_pbx_flow::directory::OwnedNumbers;

use super::*;

/// The trunk that sorts first, which holds no number of the organisation's.
const FIRST_TRUNK: &str = "11111111-1111-4111-8111-111111111111";

/// The organisation's outbound flow: one dial out over every outbound trunk, with the two settings as given.
fn outbound_flow(inbound_trunk_first: bool, caller_id: CallerId) -> Flow {
    Flow {
        name: "Calls out".to_owned(),
        nodes: vec![
            node("out", Block::Outbound),
            node(
                "carrier",
                Block::DialOut(DialOut {
                    trunks: Vec::new(),
                    every_outbound_trunk: true,
                    inbound_trunk_first,
                    whatsapp: None,
                    to: None,
                    number: NumberForm::E164,
                    caller_id,
                    ring_secs: 30,
                }),
            ),
            node("bye", Block::HangUp),
        ],
        edges: vec![
            edge("out", port::NEXT, "carrier"),
            edge("carrier", port::NO_ANSWER, "bye"),
            edge("carrier", port::BUSY, "bye"),
            edge("carrier", port::REJECTED, "bye"),
            edge("carrier", port::NO_ROUTE, "bye"),
        ],
    }
}

/// Two trunks that carry calls out, the first by name holding nothing and the second, the one the call comes
/// in on, holding the number the caller dials.
fn two_trunks() -> StaticDirectory {
    StaticDirectory::new()
        .with_trunk(FIRST_TRUNK)
        .with_trunk(TRUNK_ID)
        .with_forwarding_trunk(FIRST_TRUNK)
        .with_forwarding_trunk(TRUNK_ID)
        .with_trunk_numbers(TRUNK_ID, OwnedNumbers::new([(15_550_100, 15_550_100)]))
}

/// A call a carrier delivers over the second trunk to the number it holds, in which the bot asks to transfer to
/// `sales`, a number. Returns the legs of the one call the transfer places out.
async fn transfer_from_the_second_trunk(
    outbound: Flow,
    from_a_carrier: bool,
) -> Vec<crate::control::OutboundLeg> {
    let (after_bot, _answer) = bot_transferring(named("sales"), TransferMode::Cold);
    let mut resolver = FakeResolver::new(Lookup::Live(conversation_flow()))
        .placing_calls_out_through(outbound)
        .with_outbound_directory(two_trunks());
    resolver.trunk_route = Some("sip:{trunk}.test:5060;transport=udp".to_owned());
    if from_a_carrier {
        resolver = resolver.called_in_from_elsewhere();
    }
    let mut call = handover(Some(NUMBER));
    call.call.source_address = Some("192.0.2.10".parse().expect("address"));
    let finished = run_call_with(
        resolver,
        call,
        Plan {
            voice_bots: vec![(BOT_ID, BOT)],
            after_bot,
            transfer_settings: sales_presenting(None),
            ring: Some(RingResult::NoAnswer),
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    let [legs] = finished.dials_out.as_slice() else {
        panic!("one call out: {:?}", finished.dials_out);
    };
    legs.clone()
}

/// The trunks the legs go through, read off the next hop the fixture's route gives each.
fn trunks_of(legs: &[crate::control::OutboundLeg]) -> Vec<&str> {
    legs.iter()
        .map(|leg| {
            [FIRST_TRUNK, TRUNK_ID]
                .into_iter()
                .find(|trunk| leg.next_hop.contains(trunk))
                .unwrap_or("none")
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_bots_transfer_to_a_number_leaves_by_the_trunk_the_call_came_in_on_and_presents_the_number_dialled()
 {
    let legs = transfer_from_the_second_trunk(
        outbound_flow(
            true,
            CallerId::CalledNumber {
                number: None,
                trunk: None,
            },
        ),
        true,
    )
    .await;
    assert_eq!(trunks_of(&legs), vec![TRUNK_ID, FIRST_TRUNK]);
    // The leg through the trunk that holds the number presents it; the fallback through the other does not,
    // since that carrier never assigned it.
    assert_eq!(
        legs[0]
            .p_asserted_identity
            .as_deref()
            .map(|identity| identity.split('@').next()),
        Some(Some("sip:+15550100"))
    );
    assert_eq!(legs[1].p_asserted_identity, None);
}

#[tokio::test(start_paused = true)]
async fn the_same_transfer_without_the_settings_leaves_by_the_first_trunk_in_name_order() {
    let legs = transfer_from_the_second_trunk(outbound_flow(false, CallerId::Trunk), true).await;
    assert_eq!(trunks_of(&legs), vec![FIRST_TRUNK, TRUNK_ID]);
    assert_eq!(legs[0].p_asserted_identity, None);
    assert_eq!(legs[1].p_asserted_identity, None);
}

#[tokio::test(start_paused = true)]
async fn a_call_that_came_in_over_no_trunk_keeps_name_order_with_the_settings() {
    // The control for the two above: the same flow and source address on a call one of the organisation's own
    // phones placed has no inbound leg.
    let legs = transfer_from_the_second_trunk(
        outbound_flow(
            true,
            CallerId::CalledNumber {
                number: None,
                trunk: None,
            },
        ),
        false,
    )
    .await;
    assert_eq!(trunks_of(&legs), vec![FIRST_TRUNK, TRUNK_ID]);
    assert_eq!(legs[0].p_asserted_identity, None);
    assert_eq!(legs[1].p_asserted_identity, None);
}

/// An inbound flow that dials out over every outbound trunk itself, with the two settings on.
fn inbound_flow_dialling_out() -> Flow {
    flow(
        vec![
            node(
                "carrier",
                Block::DialOut(DialOut {
                    trunks: Vec::new(),
                    every_outbound_trunk: true,
                    inbound_trunk_first: true,
                    whatsapp: None,
                    to: None,
                    number: NumberForm::E164,
                    caller_id: CallerId::CalledNumber {
                        number: None,
                        trunk: None,
                    },
                    ring_secs: 30,
                }),
            ),
            node("bye", Block::HangUp),
        ],
        vec![
            edge("inbound", port::NEXT, "carrier"),
            edge("carrier", port::NO_ANSWER, "bye"),
            edge("carrier", port::BUSY, "bye"),
            edge("carrier", port::REJECTED, "bye"),
            edge("carrier", port::NO_ROUTE, "bye"),
        ],
    )
}

#[tokio::test(start_paused = true)]
async fn an_inbound_flows_own_dial_out_leaves_by_the_trunk_the_call_came_in_on_and_presents_its_number()
 {
    let mut resolver = FakeResolver::new(Lookup::Live(inbound_flow_dialling_out()))
        .called_in_from_elsewhere()
        .with_call_directory(two_trunks());
    resolver.trunk_route = Some("sip:{trunk}.test:5060;transport=udp".to_owned());
    let mut call = handover(Some(NUMBER));
    call.call.source_address = Some("192.0.2.10".parse().expect("address"));
    let finished = run_call_with(
        resolver,
        call,
        Plan {
            ring: Some(RingResult::NoAnswer),
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    let [legs] = finished.dials_out.as_slice() else {
        panic!("one call out: {:?}", finished.dials_out);
    };
    assert_eq!(trunks_of(legs), vec![TRUNK_ID, FIRST_TRUNK]);
    assert_eq!(
        legs[0]
            .p_asserted_identity
            .as_deref()
            .and_then(|identity| identity.split('@').next()),
        Some("sip:+15550100")
    );
    assert_eq!(legs[1].p_asserted_identity, None);
}
