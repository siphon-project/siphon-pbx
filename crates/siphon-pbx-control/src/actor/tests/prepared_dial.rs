//! A voice bot that answers a Prepare bot block with a number to dial instead of taking the call: what the
//! call dials, and what it lets go of. The ports themselves are the flow engine's, tested there.

use siphon_pbx_flow::distribution::Rule;
use siphon_pbx_flow::model::{BotPool, DialTo, PrepareVoiceBot, variable};

use super::*;

/// Prepare bot, its `dial` port to a Dial out of the number the bot gives, and `ready` to a hang-up.
fn dial_what_the_bot_says(bot: Option<&str>, pool: Option<BotPool>) -> Flow {
    flow(
        vec![
            node(
                "prepare",
                Block::PrepareVoiceBot(PrepareVoiceBot {
                    bot: bot.map(VoiceBotId::from),
                    pool,
                    max_wait_secs: 10,
                }),
            ),
            node(
                "person",
                Block::DialOut(DialOut {
                    trunks: vec![TrunkId::from("carrier")],
                    every_outbound_trunk: false,
                    inbound_trunk_first: false,
                    whatsapp: None,
                    to: Some(DialTo::Variable {
                        name: variable::PREPARED_NUMBER.to_owned(),
                    }),
                    number: NumberForm::E164,
                    caller_id: CallerId::Trunk,
                    ring_secs: 20,
                }),
            ),
            node("bot-has-it", Block::HangUp),
            node("nobody", Block::HangUp),
        ],
        vec![
            edge("inbound", port::NEXT, "prepare"),
            edge("prepare", port::READY, "bot-has-it"),
            edge("prepare", port::UNAVAILABLE, "nobody"),
            edge("prepare", port::DIAL, "person"),
            edge("person", port::NO_ANSWER, "nobody"),
            edge("person", port::BUSY, "nobody"),
            edge("person", port::REJECTED, "nobody"),
            edge("person", port::NO_ROUTE, "nobody"),
        ],
    )
}

/// The bot is ready after 200 ms and gives `dial`; whoever is dialled then does not answer.
fn bot_gives(dial: Option<&'static str>) -> Plan {
    let mut plan = bot_ready_after_200_ms(None);
    plan.prepare.ready_dials = dial;
    plan.ring = Some(RingResult::NoAnswer);
    plan
}

/// The call, with an organisation whose outbound flow places every number out through one trunk.
async fn called(flow: Flow, plan: Plan) -> Finished {
    called_placing_out_through(flow, plan, dial_out_flow(CallerId::Trunk)).await
}

/// The call, with `outbound` as the organisation's outbound flow: what a number the bot gives is put to.
async fn called_placing_out_through(flow: Flow, plan: Plan, outbound: Flow) -> Finished {
    run_call_with(
        FakeResolver::new(Lookup::Live(flow)).placing_calls_out_through(outbound),
        handover(Some(NUMBER)),
        plan,
        FakeHistory::default(),
    )
    .await
}

/// An outbound flow that places national numbers and refuses international and premium ones: the toll gate
/// an organisation keeps for its phones. The plan the call reads numbers by is country code 99.
fn refusing_abroad_and_premium() -> Flow {
    Flow {
        name: "Calls out".to_owned(),
        nodes: vec![
            node("out", Block::Outbound),
            node("where", Block::Destination),
            node(
                "carrier",
                Block::DialOut(DialOut {
                    trunks: vec![TrunkId::from("carrier")],
                    every_outbound_trunk: false,
                    inbound_trunk_first: false,
                    whatsapp: None,
                    to: None,
                    number: NumberForm::E164,
                    caller_id: CallerId::Trunk,
                    ring_secs: 30,
                }),
            ),
            node("refused", Block::HangUp),
            node("bye", Block::HangUp),
        ],
        edges: vec![
            edge("out", port::NEXT, "where"),
            edge("where", port::NATIONAL, "carrier"),
            edge("where", port::INTERNATIONAL, "refused"),
            edge("where", port::PREMIUM, "refused"),
            edge("where", port::EMERGENCY, "refused"),
            edge("where", port::INTERNAL, "refused"),
            edge("where", port::OTHER, "refused"),
            edge("carrier", port::NO_ANSWER, "bye"),
            edge("carrier", port::BUSY, "bye"),
            edge("carrier", port::REJECTED, "bye"),
            edge("carrier", port::NO_ROUTE, "bye"),
        ],
    }
}

fn the_record(finished: &Finished) -> &CallRecord {
    let [record] = finished.records.as_slice() else {
        panic!("expected one record, got {:?}", finished.records);
    };
    record
}

#[tokio::test(start_paused = true)]
async fn the_number_a_bot_gives_is_dialled_over_the_trunk_and_the_bot_is_let_go() {
    let finished = called(
        dial_what_the_bot_says(Some(BOT_ID), None),
        bot_gives(Some("+15550142")),
    )
    .await;
    assert_eq!(
        visited(the_record(&finished)),
        vec!["inbound", "prepare", "person", "nobody"]
    );
    let [legs] = finished.dials_out.as_slice() else {
        panic!("expected one call out, got {:?}", finished.dials_out);
    };
    assert_eq!(legs.len(), 1);
    assert_eq!(legs[0].uri, "sip:+15550142@carrier.test:5060");
    // The bot never had the call: no media connection, and told once that it is not coming.
    assert!(finished.bot_addresses.is_empty());
    let [told] = finished.prepares.as_slice() else {
        panic!("expected one prepare, got {:?}", finished.prepares);
    };
    let [cancelled] = finished.cancels.as_slice() else {
        panic!("expected one cancel, got {:?}", finished.cancels);
    };
    assert_eq!(cancelled.session, told.session);
    assert_eq!(finished.live_voice_sessions, 0);

    // The same flow and a bot that names no number: the control that it is the number doing this.
    let finished = called(dial_what_the_bot_says(Some(BOT_ID), None), bot_gives(None)).await;
    assert_eq!(
        visited(the_record(&finished)),
        vec!["inbound", "prepare", "bot-has-it"]
    );
    assert!(finished.dials_out.is_empty());
}

#[tokio::test(start_paused = true)]
async fn one_of_the_organisations_own_extensions_is_rung_and_no_trunk_is_used() {
    let finished = called(
        dial_what_the_bot_says(Some(BOT_ID), None),
        bot_gives(Some("201")),
    )
    .await;
    assert_eq!(
        visited(the_record(&finished)),
        vec!["inbound", "prepare", "person", "nobody"]
    );
    assert_eq!(finished.dials.len(), 1, "{:?}", finished.dials);
    assert!(finished.dials_out.is_empty(), "{:?}", finished.dials_out);
    assert_eq!(finished.live_voice_sessions, 0);
}

#[tokio::test(start_paused = true)]
async fn a_pool_bot_that_gives_a_number_is_freed_and_not_counted_as_having_taken_the_call() {
    let pool = || pool_of(Rule::Percentage, &[(BOT_ID, 100, None)]);
    let finished = called(
        dial_what_the_bot_says(None, Some(pool())),
        bot_gives(Some("+15550142")),
    )
    .await;
    assert_eq!(finished.dials_out.len(), 1);
    assert_eq!(
        finished.pool_log,
        vec![format!("choose:{BOT_ID}"), format!("release:{BOT_ID}")]
    );
    assert_eq!(finished.pool_places_held, 0);

    // The control: the same bot taking the call is counted.
    let finished = called(dial_what_the_bot_says(None, Some(pool())), bot_gives(None)).await;
    assert!(
        finished.pool_log.contains(&format!("take:{BOT_ID}")),
        "{:?}",
        finished.pool_log
    );
}

#[tokio::test(start_paused = true)]
async fn a_caller_who_hangs_up_as_the_bot_gives_a_number_leaves_nothing_behind() {
    // Before the bot's answer, at the same moment, and while the person rings.
    for hangs_up_after_ms in [100, 200, 201] {
        let mut plan = bot_gives(Some("+15550142"));
        plan.prepare.caller_hangs_up_after_ms = Some(hangs_up_after_ms);
        plan.ring = None;
        let finished = called(dial_what_the_bot_says(Some(BOT_ID), None), plan).await;
        assert!(
            matches!(the_record(&finished).outcome, Outcome::CallerHungUp { .. }),
            "{hangs_up_after_ms}: {:?}",
            the_record(&finished).outcome
        );
        assert_eq!(finished.cancels.len(), 1, "{hangs_up_after_ms}");
        assert_eq!(finished.live_voice_sessions, 0, "{hangs_up_after_ms}");
        assert_eq!(finished.live_calls_left, 0, "{hangs_up_after_ms}");
    }
}

/// **A number the organisation's outbound flow refuses is not dialled**, as a bot's transfer to it would not be:
/// the bot is told why and the block goes on waiting, here for the bot to take the call itself. Beside it, a
/// number the same outbound flow places is dialled, so the refusal is the flow's rule and not the path.
#[tokio::test(start_paused = true)]
async fn a_number_the_outbound_flow_refuses_is_not_dialled_and_the_block_still_waits() {
    let mut plan = bot_gives(Some("+15550142"));
    plan.prepare.ready_after_a_refused_number = true;
    let finished = called_placing_out_through(
        dial_what_the_bot_says(Some(BOT_ID), None),
        plan,
        refusing_abroad_and_premium(),
    )
    .await;
    assert!(
        matches!(
            finished.dial_answers.as_slice(),
            [DialAnswer::Refused {
                code: "outbound_flow_refuses",
                ..
            }]
        ),
        "{:?}",
        finished.dial_answers
    );
    assert!(finished.dials_out.is_empty(), "{:?}", finished.dials_out);
    assert_eq!(
        visited(the_record(&finished)),
        vec!["inbound", "prepare", "bot-has-it"],
        "the block still waited, and took the bot's next word"
    );

    // The control: a national number, through the same outbound flow, is dialled.
    let finished = called_placing_out_through(
        dial_what_the_bot_says(Some(BOT_ID), None),
        bot_gives(Some("+9912345678")),
        refusing_abroad_and_premium(),
    )
    .await;
    assert_eq!(finished.dial_answers, vec![DialAnswer::Accepted]);
    assert_eq!(
        visited(the_record(&finished)),
        vec!["inbound", "prepare", "person", "nobody"]
    );
    let [legs] = finished.dials_out.as_slice() else {
        panic!("expected one call out, got {:?}", finished.dials_out);
    };
    assert_eq!(legs[0].uri, "sip:+9912345678@carrier.test:5060");
}

/// The emergency services are refused by the call whatever the outbound flow says, as for a call a bot places;
/// the route refuses them before, and this is the check that does not trust it. An organisation with no
/// outbound flow has nothing that places a number, so a number is refused, while one of its own extensions is
/// still rung.
#[tokio::test(start_paused = true)]
async fn the_emergency_services_and_a_number_with_no_outbound_flow_are_refused_and_an_extension_is_not()
 {
    let finished = called_placing_out_through(
        dial_what_the_bot_says(Some(BOT_ID), None),
        bot_gives(Some("112")),
        dial_out_flow_in(CallerId::Trunk, NumberForm::AsDialled),
    )
    .await;
    assert!(
        matches!(
            finished.dial_answers.as_slice(),
            [DialAnswer::Refused {
                code: "emergency_number",
                ..
            }]
        ),
        "{:?}",
        finished.dial_answers
    );
    assert!(finished.dials_out.is_empty(), "{:?}", finished.dials_out);

    let nothing_out = |dial| {
        run_call(
            Lookup::Live(dial_what_the_bot_says(Some(BOT_ID), None)),
            handover(Some(NUMBER)),
            bot_gives(Some(dial)),
            FakeHistory::default(),
        )
    };
    let finished = nothing_out("+9912345678").await;
    assert!(
        matches!(
            finished.dial_answers.as_slice(),
            [DialAnswer::Refused {
                code: "no_outbound_flow",
                ..
            }]
        ),
        "{:?}",
        finished.dial_answers
    );
    assert!(finished.dials_out.is_empty(), "{:?}", finished.dials_out);
    let finished = nothing_out("201").await;
    assert_eq!(finished.dial_answers, vec![DialAnswer::Accepted]);
    assert_eq!(finished.dials.len(), 1, "{:?}", finished.dials);
}

/// [`dial_what_the_bot_says`] with its Dial out over both the carrier and a trunk to a linked phone system,
/// sending the number as dialled: what an organisation that forwards calls to its own short numbers has.
fn dial_what_the_bot_says_over_the_linked_trunk() -> Flow {
    let mut flow = dial_what_the_bot_says(Some(BOT_ID), None);
    for node in &mut flow.nodes {
        if let Block::DialOut(dial) = &mut node.block {
            dial.trunks = vec![TrunkId::from("carrier"), TrunkId::from("linked")];
            dial.number = NumberForm::AsDialled;
        }
    }
    flow
}

/// A short number the plan reads as an extension, which is not one of the organisation's own: it lives on a
/// linked phone system. The block's Dial out sends such a number only over a trunk that carries extensions,
/// so the outbound flow, which would refuse it, is not asked.
#[tokio::test(start_paused = true)]
async fn an_internal_number_on_a_linked_system_is_dialled_over_its_trunk_though_the_outbound_flow_refuses_it()
 {
    let finished = run_call_with(
        FakeResolver::new(Lookup::Live(dial_what_the_bot_says_over_the_linked_trunk()))
            .placing_calls_out_through(refusing_abroad_and_premium())
            .with_trunk_carrying_extensions("linked"),
        handover(Some(NUMBER)),
        bot_gives(Some("250")),
        FakeHistory::default(),
    )
    .await;
    assert_eq!(finished.dial_answers, vec![DialAnswer::Accepted]);
    let [legs] = finished.dials_out.as_slice() else {
        panic!("expected one call out, got {:?}", finished.dials_out);
    };
    assert_eq!(legs.len(), 1, "only the linked trunk carries it: {legs:?}");
    assert_eq!(legs[0].uri, "sip:250@linked.test:5060");
}

/// The same number with no trunk that carries extensions: answered, and the Dial out ends the call through its
/// no-route port rather than leaving it hanging or reaching a carrier.
#[tokio::test(start_paused = true)]
async fn an_internal_number_with_no_trunk_carrying_extensions_ends_cleanly() {
    let finished = run_call_with(
        FakeResolver::new(Lookup::Live(dial_what_the_bot_says_over_the_linked_trunk()))
            .placing_calls_out_through(refusing_abroad_and_premium()),
        handover(Some(NUMBER)),
        bot_gives(Some("250")),
        FakeHistory::default(),
    )
    .await;
    assert_eq!(finished.dial_answers, vec![DialAnswer::Accepted]);
    assert!(finished.dials_out.is_empty(), "{:?}", finished.dials_out);
    assert_eq!(
        visited(the_record(&finished)),
        vec!["inbound", "prepare", "person", "nobody"]
    );
}

/// Without a dialling plan nothing says a short number is internal, so it is put to the outbound flow as
/// before, which refuses it here.
#[tokio::test(start_paused = true)]
async fn without_a_dialling_plan_a_short_number_is_still_put_to_the_outbound_flow() {
    let mut plan = bot_gives(Some("250"));
    plan.prepare.ready_after_a_refused_number = true;
    let finished = run_call_with(
        FakeResolver::new(Lookup::Live(dial_what_the_bot_says_over_the_linked_trunk()))
            .placing_calls_out_through(refusing_abroad_and_premium())
            .with_trunk_carrying_extensions("linked")
            .without_a_number_plan(),
        handover(Some(NUMBER)),
        plan,
        FakeHistory::default(),
    )
    .await;
    assert!(
        matches!(
            finished.dial_answers.as_slice(),
            [DialAnswer::Refused {
                code: "outbound_flow_refuses",
                ..
            }]
        ),
        "{:?}",
        finished.dial_answers
    );
    assert!(finished.dials_out.is_empty(), "{:?}", finished.dials_out);
}
