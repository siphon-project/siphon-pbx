//! The live events a call's actor tells: which, in what order, and under which ids.
//!
//! Each scenario is a call the harness already runs, read for the events it told instead of the verbs it sent.
//! The id every event carries is checked against the one the call's record was written under, because a
//! program that joins the stream to the detail record joins on it.

use siphon_pbx_core::call_events::{Agent, CallEventKind, LeftReason, PendingEvent, QueueRef};

use super::*;

fn sales() -> QueueRef {
    QueueRef {
        id: QUEUE.to_owned(),
        name: "Sales".to_owned(),
    }
}

fn on_the_phone(extension: &str) -> Agent {
    Agent::Extension(extension.to_owned())
}

fn answered_by(extension: &str) -> CallEventKind {
    CallEventKind::CallAnswered {
        extension: Some(extension.to_owned()),
    }
}

fn ringing(extension: &str) -> CallEventKind {
    CallEventKind::CallRinging {
        extension: extension.to_owned(),
    }
}

/// What the call told, in the order it told it.
fn told(finished: &Finished) -> Vec<CallEventKind> {
    finished
        .call_events
        .iter()
        .map(|pending| pending.event.kind.clone())
        .collect()
}

/// Every event names the organisation, the call's Call-ID and **the id its record was written under**, and the
/// call has exactly one record. Answers that id.
fn the_events_belong_to_the_recorded_call(finished: &Finished) -> String {
    let [record] = finished.records.as_slice() else {
        panic!("expected one record, got {:?}", finished.records);
    };
    let id = record
        .details
        .id
        .clone()
        .expect("the call was given an id as it began");
    assert!(!finished.call_events.is_empty(), "the call told nothing");
    for PendingEvent { tenant, event } in &finished.call_events {
        assert_eq!(tenant.as_str(), TENANT);
        assert_eq!(event.sip_call_id, record.sip_call_id);
        assert_eq!(
            event.call_id.as_deref(),
            Some(id.as_str()),
            "{:?} carries another id than the record",
            event.kind
        );
        assert_eq!(event.external_ref, None, "a call that rang in has no label");
    }
    id
}

#[tokio::test(start_paused = true)]
async fn a_ring_a_phone_answers_tells_started_ringing_answered_and_ended() {
    let finished = run_call(
        Lookup::Live(ring_flow()),
        handover(Some(NUMBER)),
        Plan {
            ring: Some(RingResult::Answered),
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    assert_eq!(
        told(&finished),
        vec![
            CallEventKind::CallStarted,
            ringing("201"),
            answered_by("201"),
            CallEventKind::CallEnded,
        ]
    );
    the_events_belong_to_the_recorded_call(&finished);
}

#[tokio::test(start_paused = true)]
async fn a_ring_nobody_answers_tells_started_ringing_and_ended_and_no_answer() {
    let finished = run_call(
        Lookup::Live(ring_flow()),
        handover(Some(NUMBER)),
        Plan {
            ring: Some(RingResult::NoAnswer),
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    // The control beside the answered ring above: the same flow, and the answer is the one thing missing.
    assert_eq!(
        told(&finished),
        vec![
            CallEventKind::CallStarted,
            ringing("201"),
            CallEventKind::CallEnded,
        ]
    );
    the_events_belong_to_the_recorded_call(&finished);
}

#[tokio::test(start_paused = true)]
async fn a_queue_a_phone_answers_tells_the_offer_the_ring_the_answer_and_the_call_answered_in_that_order()
 {
    let finished = run_call(
        Lookup::Live(queue_flow()),
        handover(Some(NUMBER)),
        Plan {
            ring: Some(RingResult::Answered),
            // One agent is staffing the line, so the offer names exactly one phone.
            queue_members_away: vec![QUEUE_AGENTS[1]],
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    assert_eq!(
        told(&finished),
        vec![
            CallEventKind::CallStarted,
            CallEventKind::QueueEntered { queue: sales() },
            CallEventKind::QueueOffered {
                queue: sales(),
                agent: on_the_phone("201"),
            },
            ringing("201"),
            CallEventKind::QueueAnswered {
                queue: sales(),
                agent: on_the_phone("201"),
            },
            answered_by("201"),
            CallEventKind::CallEnded,
        ]
    );
    the_events_belong_to_the_recorded_call(&finished);
}

#[tokio::test(start_paused = true)]
async fn a_queue_whose_voice_bot_agent_takes_the_caller_tells_the_bot_and_an_answer_with_no_extension()
 {
    let finished = run_call(
        Lookup::Live(queue_flow()),
        handover(Some(NUMBER)),
        bot_agent_plan(Some(2)),
        FakeHistory::default(),
    )
    .await;
    let bot = Agent::VoiceBot(BOT_ID.to_owned());
    assert_eq!(
        told(&finished),
        vec![
            CallEventKind::CallStarted,
            CallEventKind::QueueEntered { queue: sales() },
            CallEventKind::QueueOffered {
                queue: sales(),
                agent: bot.clone(),
            },
            CallEventKind::QueueAnswered {
                queue: sales(),
                agent: bot,
            },
            CallEventKind::CallAnswered { extension: None },
            CallEventKind::CallEnded,
        ]
    );
    the_events_belong_to_the_recorded_call(&finished);
}

#[tokio::test(start_paused = true)]
async fn a_caller_who_hangs_up_while_the_phones_ring_leaves_the_queue_abandoned() {
    let finished = run_call(
        Lookup::Live(queue_flow()),
        handover(Some(NUMBER)),
        Plan {
            ring: None,
            branches: vec![branch_created("queue-offer", "sip:201@office.test")],
            queue_members_away: vec![QUEUE_AGENTS[1]],
            while_the_phones_ring: vec![a_bye(Some(HangupParty::Caller))],
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    assert_eq!(
        told(&finished),
        vec![
            CallEventKind::CallStarted,
            CallEventKind::QueueEntered { queue: sales() },
            CallEventKind::QueueOffered {
                queue: sales(),
                agent: on_the_phone("201"),
            },
            ringing("201"),
            CallEventKind::QueueLeft {
                queue: sales(),
                reason: LeftReason::Abandoned,
            },
            CallEventKind::CallEnded,
        ]
    );
    the_events_belong_to_the_recorded_call(&finished);
}

#[tokio::test(start_paused = true)]
async fn a_wait_that_runs_out_leaves_the_queue_with_timeout() {
    let finished = run_call(
        Lookup::Live(queue_flow()),
        handover(Some(NUMBER)),
        Plan {
            ring: None,
            branches: vec![branch_created("queue-offer", "sip:201@office.test")],
            queue_members_away: vec![QUEUE_AGENTS[1]],
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    let kinds = told(&finished);
    let left: Vec<_> = kinds
        .iter()
        .filter(|kind| matches!(kind, CallEventKind::QueueLeft { .. }))
        .collect();
    assert_eq!(
        left,
        vec![&CallEventKind::QueueLeft {
            queue: sales(),
            reason: LeftReason::Timeout,
        }],
        "told once, however many places notice it: {kinds:?}"
    );
    // Entered before it left, the offer in between, and the call ended last.
    assert_eq!(kinds.first(), Some(&CallEventKind::CallStarted));
    assert_eq!(
        kinds.get(1),
        Some(&CallEventKind::QueueEntered { queue: sales() })
    );
    assert_eq!(kinds.last(), Some(&CallEventKind::CallEnded));
    assert!(
        kinds
            .iter()
            .position(|kind| matches!(kind, CallEventKind::QueueOffered { .. }))
            < kinds
                .iter()
                .position(|kind| matches!(kind, CallEventKind::QueueLeft { .. }))
    );
    the_events_belong_to_the_recorded_call(&finished);
}

#[tokio::test(start_paused = true)]
async fn a_queue_nobody_staffs_turns_the_caller_away_by_failover() {
    let plan = |closed| Plan {
        ring: None,
        queue_members_away: QUEUE_AGENTS.to_vec(),
        queue_closed_when_empty: closed,
        ..Plan::default()
    };
    let finished = run_call(
        Lookup::Live(queue_flow()),
        handover(Some(NUMBER)),
        plan(true),
        FakeHistory::default(),
    )
    .await;
    assert_eq!(
        told(&finished),
        vec![
            CallEventKind::CallStarted,
            CallEventKind::QueueEntered { queue: sales() },
            CallEventKind::QueueLeft {
                queue: sales(),
                reason: LeftReason::Failover,
            },
            CallEventKind::CallEnded,
        ]
    );
    the_events_belong_to_the_recorded_call(&finished);
    // The control: the same line, open to an empty room, keeps the caller until the wait runs out, which is a
    // timeout and not a failover, so the reason is told from why the caller left and not from the route.
    let finished = run_call(
        Lookup::Live(queue_flow()),
        handover(Some(NUMBER)),
        plan(false),
        FakeHistory::default(),
    )
    .await;
    assert!(told(&finished).contains(&CallEventKind::QueueLeft {
        queue: sales(),
        reason: LeftReason::Timeout,
    }));
}

#[tokio::test(start_paused = true)]
async fn the_breakout_key_leaves_the_queue_with_breakout() {
    let finished = run_call(
        Lookup::Live(queue_flow()),
        handover(Some(NUMBER)),
        Plan {
            ring: None,
            branches: vec![branch_created("queue-offer", "sip:201@office.test")],
            queue_members_away: vec![QUEUE_AGENTS[1]],
            while_the_phones_ring: vec![CallInput::Digit { key: '0' }],
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    assert_eq!(
        told(&finished),
        vec![
            CallEventKind::CallStarted,
            CallEventKind::QueueEntered { queue: sales() },
            CallEventKind::QueueOffered {
                queue: sales(),
                agent: on_the_phone("201"),
            },
            ringing("201"),
            CallEventKind::QueueLeft {
                queue: sales(),
                reason: LeftReason::Breakout,
            },
            CallEventKind::CallEnded,
        ]
    );
    the_events_belong_to_the_recorded_call(&finished);
}

#[tokio::test(start_paused = true)]
async fn a_ringing_call_another_phone_picks_up_tells_the_phone_that_took_it() {
    let (answer, mut answered) = PickUpAnswered::new();
    let finished = run_call(
        Lookup::Live(ring_flow()),
        handover(Some("+15550100")),
        Plan {
            ring: None,
            while_the_phones_ring: vec![
                CallInput::PickUpByAnotherPhone {
                    by: ExtensionId::from("202"),
                    channel: "ch-picker".to_owned(),
                    answer,
                },
                CallInput::MediaSessionReplaced { anchored: true },
                a_bye(None),
            ],
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    assert_eq!(answered.try_recv(), Ok(Ok(())), "the pickup went through");
    assert_eq!(
        told(&finished),
        vec![
            CallEventKind::CallStarted,
            ringing("201"),
            answered_by("202"),
            CallEventKind::CallEnded,
        ]
    );
    the_events_belong_to_the_recorded_call(&finished);
}

#[tokio::test(start_paused = true)]
async fn a_warm_transfer_the_destination_accepts_tells_the_destination_answered() {
    use crate::consult::ConsultInput;
    let (read, _completed) = transfer_read();
    let (finished, _answer) = warm_call(
        vec![
            consult(ConsultInput::Answered),
            consult(ConsultInput::Accepted),
            CallInput::MediaSessionReplaced { anchored: true },
            read,
            a_bye(None),
        ],
        Plan::default(),
    )
    .await;
    let answers: Vec<_> = told(&finished)
        .into_iter()
        .filter(|kind| matches!(kind, CallEventKind::CallAnswered { .. }))
        .collect();
    assert_eq!(answers, vec![answered_by("204")], "the manager's extension");
    the_events_belong_to_the_recorded_call(&finished);
}
