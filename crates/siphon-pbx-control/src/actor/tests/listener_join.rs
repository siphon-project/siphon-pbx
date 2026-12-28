//! A listener bringing a voice bot into a running call: every mode, every outcome, each refusal, and the bot
//! letting go. See [`super::super::listener_join`].
//!
//! A request here is put in the call's mailbox where a phone's `while_connected` events go, behind the ring's
//! answer and ahead of the caller's hang-up, so it meets a call that is bridged. The one test that goes by the
//! listener's real session (the registry and its forwarder) is the last, and meets a call that is not.

use siphon_pbx_core::call_join::{
    JoinAnswer, JoinMode, JoinParty, JoinRefusal, JoinRequest, OtherParty,
};
use siphon_pbx_core::voice_sessions::SessionKind;
use siphon_pbx_flow::executor::Step;
use tokio::sync::oneshot::Receiver;

use super::*;
use crate::control::HoldSource;

/// A request to bring `bot` in, as the call's mailbox receives it from the listener's session, and where its
/// answer arrives.
fn asked(
    bot: &str,
    mode: JoinMode,
    party: Option<JoinParty>,
    other_party: OtherParty,
    reason: &str,
) -> (CallInput, Receiver<JoinAnswer>) {
    let (reply, answer) = siphon_pbx_core::call_join::JoinReply::new();
    (
        CallInput::VoiceReported {
            report: VoiceReport::Join(JoinRequest {
                bot: bot.to_owned(),
                mode,
                party,
                other_party,
                reason: reason.to_owned(),
                reply,
            }),
        },
        answer,
    )
}

fn the_bot_reports(report: VoiceReport) -> CallInput {
    CallInput::JoinBotReported { report }
}

/// A listened-to call whose phone answers, with `events` happening once the two are talking.
fn a_listened_call_that_connects(events: Vec<CallInput>) -> Plan {
    Plan {
        voice_bots: vec![(BOT_ID, BOT)],
        after_tee: vec![tee_on_one_leg()],
        ring: Some(RingResult::Answered),
        while_connected: events,
        transfer_settings: Some(Default::default()),
        ..Plan::default()
    }
}

async fn run(plan: Plan) -> Finished {
    run_call(
        Lookup::Live(greeting_then_listen_then_ring(listen_settings(
            siphon_pbx_flow::model::ListenDirection::Both,
            siphon_pbx_flow::model::ListenChannels::Stereo,
            16_000,
        ))),
        handover(Some(NUMBER)),
        plan,
        FakeHistory::default(),
    )
    .await
}

fn started(answer: Option<JoinAnswer>) -> (JoinMode, Option<JoinParty>) {
    match answer {
        Some(JoinAnswer::Started { mode, party }) => (mode, party),
        other => panic!("the join should have started: {other:?}"),
    }
}

fn refused(answer: Option<JoinAnswer>) -> JoinRefusal {
    match answer {
        Some(JoinAnswer::Refused { reason, .. }) => reason,
        other => panic!("the join should have been refused: {other:?}"),
    }
}

fn notes(record: &CallRecord) -> Vec<String> {
    record
        .trace
        .iter()
        .filter_map(|entry| match &entry.step {
            Step::Note { text } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The verbs that moved a bot or a party's audio, in order, named: what the engine was asked.
fn audio_verbs(finished: &Finished) -> Vec<String> {
    finished
        .verbs
        .iter()
        .filter_map(|verb| match verb {
            Verb::TakeOverParty(party, ..) => Some(format!("take_over {}", party.as_str())),
            Verb::JoinBot(Some(party), ..) => Some(format!("whisper {}", party.as_str())),
            Verb::JoinBot(None, ..) => Some("join".to_owned()),
            Verb::EndJoin => Some("end_join".to_owned()),
            Verb::DetachBot => Some("detach_bot".to_owned()),
            Verb::HoldParty(party, _) => Some(format!("hold {}", party.as_str())),
            Verb::ReleaseParty(party) => Some(format!("release {}", party.as_str())),
            Verb::AttachBot(..) => Some("attach_bot".to_owned()),
            Verb::DetachTee(_) => Some("detach_tee".to_owned()),
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_take_over_gives_the_bot_the_named_party_and_holds_the_other_with_the_hold_music() {
    for (party, left_behind) in [
        (JoinParty::Caller, JoinParty::Callee),
        (JoinParty::Callee, JoinParty::Caller),
    ] {
        let (request, answer) = asked(
            BOT_ID,
            JoinMode::TakeOver,
            Some(party),
            OtherParty::Hold,
            "the caller asked for a refund",
        );
        let finished = run(a_listened_call_that_connects(vec![request])).await;
        assert_eq!(
            started(answer.await.ok()),
            (JoinMode::TakeOver, Some(party))
        );
        // The bot is given the party and the other one is held. The listener's copy is not detached, which is
        // the point of the whole path: nothing stands it down.
        assert_eq!(
            audio_verbs(&finished),
            vec![
                format!("take_over {}", party.as_str()),
                format!("hold {}", left_behind.as_str())
            ],
            "{:?}",
            finished.verbs
        );
        let Some(Verb::HoldParty(_, source)) = finished
            .verbs
            .iter()
            .find(|verb| matches!(verb, Verb::HoldParty(..)))
        else {
            panic!("hold music: {:?}", finished.verbs)
        };
        assert!(
            matches!(source, HoldSource::Tone(_)),
            "an organisation with no hold prompt gets its country's ringback: {source:?}"
        );
        // Told why, in the verb the engine got: the start frame carries the mode, the party and the reason.
        let Some(Verb::TakeOverParty(_, _, leg, ws_uri)) = finished
            .verbs
            .iter()
            .find(|verb| matches!(verb, Verb::TakeOverParty(..)))
        else {
            panic!("a take over: {:?}", finished.verbs)
        };
        let joined = leg.joined.as_ref().expect("why the bot was brought in");
        assert_eq!(joined.mode, JoinMode::TakeOver);
        assert_eq!(joined.party, Some(party));
        assert_eq!(joined.reason, "the caller asked for a refund");
        assert!(ws_uri.contains("session="), "{ws_uri}");
        // The call carried on and was recorded: a bot is not the call's ending.
        assert_eq!(finished.summary.ending, Ending::Flow(FlowEnding::Answered));
        assert_eq!(finished.live_voice_sessions, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn a_take_over_that_leaves_the_other_party_in_silence_plays_it_nothing() {
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::TakeOver,
        Some(JoinParty::Caller),
        OtherParty::Silence,
        "",
    );
    let finished = run(a_listened_call_that_connects(vec![request])).await;
    started(answer.await.ok());
    assert_eq!(audio_verbs(&finished), vec!["take_over caller"]);
}

#[tokio::test(start_paused = true)]
async fn an_organisation_with_a_hold_prompt_holds_the_party_a_take_over_left_behind_with_it() {
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::TakeOver,
        Some(JoinParty::Callee),
        OtherParty::Hold,
        "",
    );
    let mut plan = a_listened_call_that_connects(vec![request]);
    plan.transfer_settings = destinations(false);
    let finished = run(plan).await;
    started(answer.await.ok());
    assert!(
        finished.verbs.iter().any(|verb| matches!(
            verb,
            Verb::HoldParty(JoinParty::Caller, HoldSource::File(_))
        )),
        "{:?}",
        finished.verbs
    );
}

#[tokio::test(start_paused = true)]
async fn a_three_way_join_puts_the_bot_on_the_call_without_taking_a_party() {
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::Join,
        None,
        OtherParty::Hold,
        "keyword heard",
    );
    let finished = run(a_listened_call_that_connects(vec![request])).await;
    assert_eq!(started(answer.await.ok()), (JoinMode::Join, None));
    // No hold: nobody is left behind by a join, so `other_party` means nothing here.
    assert_eq!(audio_verbs(&finished), vec!["join"]);
}

#[tokio::test(start_paused = true)]
async fn a_whisper_goes_to_the_named_party_and_to_the_callee_when_none_is_named() {
    for (asked_party, whispered_to) in [
        (None, JoinParty::Callee),
        (Some(JoinParty::Callee), JoinParty::Callee),
        (Some(JoinParty::Caller), JoinParty::Caller),
    ] {
        let (request, answer) = asked(
            BOT_ID,
            JoinMode::Whisper,
            asked_party,
            OtherParty::Hold,
            "coach the agent",
        );
        let finished = run(a_listened_call_that_connects(vec![request])).await;
        assert_eq!(
            started(answer.await.ok()),
            (JoinMode::Whisper, Some(whispered_to))
        );
        assert_eq!(
            audio_verbs(&finished),
            vec![format!("whisper {}", whispered_to.as_str())]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_bot_is_told_why_it_was_brought_in_in_its_brief() {
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::Whisper,
        None,
        OtherParty::Hold,
        "the caller mentioned a contract",
    );
    let finished = run(a_listened_call_that_connects(vec![request])).await;
    started(answer.await.ok());
    let brief = finished
        .briefs
        .iter()
        .find(|brief| brief.kind == SessionKind::Join)
        .expect("the joined bot's own brief");
    let join = brief.join.as_ref().expect("why");
    assert_eq!(join.mode, JoinMode::Whisper);
    assert_eq!(join.party, Some(JoinParty::Callee));
    assert_eq!(join.reason, "the caller mentioned a contract");
    assert!(
        brief
            .instructions
            .contains("the caller mentioned a contract"),
        "{}",
        brief.instructions
    );
    // And it is its own session, not the listener's: the listener's brief is still the listener's.
    assert!(
        finished
            .briefs
            .iter()
            .any(|brief| brief.kind == SessionKind::Listen)
    );
}

#[tokio::test(start_paused = true)]
async fn the_bot_finishing_gives_a_take_over_back_and_stops_the_hold_music() {
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::TakeOver,
        Some(JoinParty::Caller),
        OtherParty::Hold,
        "",
    );
    let finished = run(a_listened_call_that_connects(vec![
        request,
        the_bot_reports(VoiceReport::Finished),
    ]))
    .await;
    started(answer.await.ok());
    assert_eq!(
        audio_verbs(&finished),
        vec![
            "take_over caller",
            "hold callee",
            "detach_bot",
            "release callee"
        ],
        "{:?}",
        finished.verbs
    );
    assert_eq!(finished.summary.ending, Ending::Flow(FlowEnding::Answered));
    assert_eq!(finished.live_voice_sessions, 0);
}

#[tokio::test(start_paused = true)]
async fn a_take_over_the_engine_says_took_the_other_party_is_given_back_at_once() {
    // The positive control first: the engine names the party asked for, and the bot keeps it until the call
    // ends. Without it the check below would pass on a take-over that is always given back.
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::TakeOver,
        Some(JoinParty::Callee),
        OtherParty::Hold,
        "",
    );
    let kept = run(a_listened_call_that_connects(vec![
        request,
        CallInput::VoiceBotAttached {
            stream_id: "ws-test-join".to_owned(),
            sample_rate: 16_000,
            took: Some(crate::actor::TookParty::Named(JoinParty::Callee)),
        },
    ]))
    .await;
    started(answer.await.ok());
    assert_eq!(
        audio_verbs(&kept),
        vec!["take_over callee", "hold caller"],
        "{:?}",
        kept.verbs
    );

    // The engine says the bot has the caller where the callee was asked for: detached and the hold music
    // stopped at once, the path says why, and the call carries on between its two parties.
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::TakeOver,
        Some(JoinParty::Callee),
        OtherParty::Hold,
        "",
    );
    let given_back = run(a_listened_call_that_connects(vec![
        request,
        CallInput::VoiceBotAttached {
            stream_id: "ws-test-join".to_owned(),
            sample_rate: 16_000,
            took: Some(crate::actor::TookParty::Named(JoinParty::Caller)),
        },
    ]))
    .await;
    started(answer.await.ok());
    assert_eq!(
        audio_verbs(&given_back),
        vec![
            "take_over callee",
            "hold caller",
            "detach_bot",
            "release caller"
        ],
        "{:?}",
        given_back.verbs
    );
    let [record] = given_back.records.as_slice() else {
        panic!("one record: {:?}", given_back.records);
    };
    assert!(
        notes(record).iter().any(|note| note.ends_with(
            "let go (take_over): the media engine gave the bot a party it was not asked for"
        )),
        "{:?}",
        notes(record)
    );
    assert_eq!(
        given_back.summary.ending,
        Ending::Flow(FlowEnding::Answered)
    );
    assert_eq!(given_back.live_voice_sessions, 0);
}

#[tokio::test(start_paused = true)]
async fn the_bot_finishing_ends_a_join_and_a_whisper_with_one_stop_and_no_detach() {
    for (mode, party) in [(JoinMode::Join, None), (JoinMode::Whisper, None)] {
        let (request, answer) = asked(BOT_ID, mode, party, OtherParty::Hold, "");
        let finished = run(a_listened_call_that_connects(vec![
            request,
            the_bot_reports(VoiceReport::Finished),
        ]))
        .await;
        started(answer.await.ok());
        let order = audio_verbs(&finished);
        assert_eq!(order.len(), 2, "{order:?}");
        assert_eq!(order[1], "end_join");
        assert!(
            !order.iter().any(|verb| verb == "detach_bot"),
            "a join is not a bridge: {order:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_bot_that_fails_or_goes_away_resumes_the_call_and_never_ends_it() {
    for ending in [
        the_bot_reports(VoiceReport::Failed {
            reason: "the model went away".to_owned(),
        }),
        CallInput::VoiceBotGone {
            reason: "the bot closed its connection".to_owned(),
        },
    ] {
        let (request, answer) = asked(
            BOT_ID,
            JoinMode::TakeOver,
            Some(JoinParty::Callee),
            OtherParty::Hold,
            "",
        );
        let finished = run(a_listened_call_that_connects(vec![request, ending])).await;
        started(answer.await.ok());
        assert_eq!(
            audio_verbs(&finished),
            vec![
                "take_over callee",
                "hold caller",
                "detach_bot",
                "release caller"
            ],
            "{:?}",
            finished.verbs
        );
        // **The call is not the bot's.** It ends as any answered call does, by the caller hanging up, and was
        // never hung up on, rejected or recorded as a failure on the bot's account.
        assert_eq!(finished.summary.ending, Ending::Flow(FlowEnding::Answered));
        assert!(
            !finished
                .verbs
                .iter()
                .any(|verb| matches!(verb, Verb::Hangup | Verb::HangupWithReason(_))),
            "{:?}",
            finished.verbs
        );
        assert_eq!(finished.live_voice_sessions, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn the_engine_refusing_to_give_the_bot_back_is_said_and_the_call_goes_on() {
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::TakeOver,
        Some(JoinParty::Caller),
        OtherParty::Silence,
        "",
    );
    let mut plan =
        a_listened_call_that_connects(vec![request, the_bot_reports(VoiceReport::Finished)]);
    plan.detach_bot = Some(VerbError::Refused {
        code: "InvalidState".to_owned(),
        message: "no bridge".to_owned(),
    });
    let finished = run(plan).await;
    started(answer.await.ok());
    assert_eq!(finished.summary.ending, Ending::Flow(FlowEnding::Answered));
    assert_eq!(finished.live_voice_sessions, 0);
}

#[tokio::test(start_paused = true)]
async fn the_hold_music_failing_does_not_undo_a_take_over() {
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::TakeOver,
        Some(JoinParty::Caller),
        OtherParty::Hold,
        "",
    );
    let mut plan =
        a_listened_call_that_connects(vec![request, the_bot_reports(VoiceReport::Finished)]);
    plan.hold_party = Some(VerbError::Refused {
        code: "InvalidState".to_owned(),
        message: "no".to_owned(),
    });
    let finished = run(plan).await;
    started(answer.await.ok());
    // Nothing was playing, so nothing is stopped.
    assert_eq!(
        audio_verbs(&finished),
        vec!["take_over caller", "hold callee", "detach_bot"]
    );
}

#[tokio::test(start_paused = true)]
async fn the_join_is_in_the_calls_path_with_its_bot_mode_party_and_reason_and_so_is_its_end() {
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::Whisper,
        Some(JoinParty::Caller),
        OtherParty::Hold,
        "keyword heard",
    );
    let finished = run(a_listened_call_that_connects(vec![
        request,
        the_bot_reports(VoiceReport::Finished),
    ]))
    .await;
    started(answer.await.ok());
    let [record] = finished.records.as_slice() else {
        panic!("one record: {:?}", finished.records);
    };
    let notes = notes(record);
    let joined = notes
        .iter()
        .find(|text| text.contains("brought the voice bot"))
        .expect("when it started");
    assert!(joined.contains(BOT_ID), "{joined}");
    assert!(joined.contains("whisper (caller)"), "{joined}");
    assert!(joined.contains("keyword heard"), "{joined}");
    assert!(
        notes
            .iter()
            .any(|text| text.contains("let go") && text.contains("the bot finished")),
        "{notes:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_call_that_ends_with_the_bot_still_on_it_closes_its_session_and_says_so_in_the_path() {
    let (request, answer) = asked(BOT_ID, JoinMode::Join, None, OtherParty::Hold, "");
    let finished = run(a_listened_call_that_connects(vec![request])).await;
    started(answer.await.ok());
    assert_eq!(finished.live_voice_sessions, 0);
    let [record] = finished.records.as_slice() else {
        panic!("one record");
    };
    assert!(
        notes(record)
            .iter()
            .any(|text| text.contains("let go") && text.contains("the call ended")),
        "{:?}",
        notes(record)
    );
    // The call ended, so nothing was sent to give a call back that was not there.
    assert!(!audio_verbs(&finished).contains(&"end_join".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn the_listeners_copy_is_never_stood_down_for_a_join_but_still_is_for_a_voice_block() {
    // The positive control, first: the voice block's path takes the Listen copy off before the bot gets the
    // leg (the engine, until 1.10.0, refused a takeover beside a tee).
    let mut plan = bot_reporting("sales");
    plan.after_tee = vec![tee_on_one_leg(), tee_on_one_leg()];
    let block = run_call(
        Lookup::Live(greeting_then_listen_then_a_bot()),
        handover(Some(NUMBER)),
        plan,
        FakeHistory::default(),
    )
    .await;
    assert!(
        audio_verbs(&block).contains(&"detach_tee".to_owned()),
        "{:?}",
        block.verbs
    );
    // And the join: not once, for any mode.
    for (mode, party) in [
        (JoinMode::TakeOver, Some(JoinParty::Caller)),
        (JoinMode::Join, None),
        (JoinMode::Whisper, Some(JoinParty::Callee)),
    ] {
        let (request, answer) = asked(BOT_ID, mode, party, OtherParty::Silence, "");
        let finished = run(a_listened_call_that_connects(vec![
            request,
            the_bot_reports(VoiceReport::Finished),
        ]))
        .await;
        started(answer.await.ok());
        assert!(
            !audio_verbs(&finished).contains(&"detach_tee".to_owned()),
            "{mode:?}: {:?}",
            finished.verbs
        );
        assert!(
            !finished
                .verbs
                .iter()
                .any(|verb| matches!(verb, Verb::AttachBot(..))),
            "the voice block's own attach is not used for a join"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_second_request_while_a_bot_is_on_the_call_is_refused_and_the_first_stays() {
    let (first, first_answer) = asked(BOT_ID, JoinMode::Join, None, OtherParty::Hold, "");
    let (second, second_answer) = asked(
        BOT_ID,
        JoinMode::TakeOver,
        Some(JoinParty::Caller),
        OtherParty::Hold,
        "",
    );
    let finished = run(a_listened_call_that_connects(vec![first, second])).await;
    started(first_answer.await.ok());
    assert_eq!(
        refused(second_answer.await.ok()),
        JoinRefusal::AlreadyJoined
    );
    assert_eq!(audio_verbs(&finished), vec!["join"]);
}

#[tokio::test(start_paused = true)]
async fn once_the_bot_has_let_go_another_may_be_brought_in() {
    let (first, first_answer) = asked(BOT_ID, JoinMode::Join, None, OtherParty::Hold, "");
    let (second, second_answer) = asked(BOT_ID, JoinMode::Whisper, None, OtherParty::Hold, "");
    let finished = run(a_listened_call_that_connects(vec![
        first,
        the_bot_reports(VoiceReport::Finished),
        second,
    ]))
    .await;
    started(first_answer.await.ok());
    started(second_answer.await.ok());
    assert_eq!(
        audio_verbs(&finished),
        vec!["join", "end_join", "whisper callee"]
    );
}

#[tokio::test(start_paused = true)]
async fn a_bot_the_organisation_cannot_reach_is_refused_and_the_call_is_untouched() {
    for bot in ["0000-not-a-bot", "operator"] {
        let (request, answer) = asked(bot, JoinMode::Join, None, OtherParty::Hold, "");
        let finished = run(a_listened_call_that_connects(vec![request])).await;
        assert_eq!(
            refused(answer.await.ok()),
            JoinRefusal::BotUnavailable,
            "{bot}"
        );
        assert!(audio_verbs(&finished).is_empty(), "{:?}", finished.verbs);
        assert_eq!(finished.live_voice_sessions, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn a_party_that_does_not_go_with_the_mode_is_refused_before_anything_is_sent() {
    for (mode, party) in [
        (JoinMode::TakeOver, None),
        (JoinMode::Join, Some(JoinParty::Caller)),
    ] {
        let (request, answer) = asked(BOT_ID, mode, party, OtherParty::Hold, "");
        let finished = run(a_listened_call_that_connects(vec![request])).await;
        assert_eq!(refused(answer.await.ok()), JoinRefusal::BadRequest);
        assert!(audio_verbs(&finished).is_empty());
        assert_eq!(finished.live_voice_sessions, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn each_refusal_the_engine_gives_reaches_the_listener_as_a_reason_it_can_act_on() {
    for (code, expected) in [
        ("InvalidState", JoinRefusal::InvalidState),
        ("UnsupportedVerb", JoinRefusal::Unsupported),
        ("BadRequest", JoinRefusal::BadRequest),
        ("Unavailable", JoinRefusal::NotServed),
    ] {
        let (request, answer) = asked(BOT_ID, JoinMode::Join, None, OtherParty::Hold, "");
        let mut plan = a_listened_call_that_connects(vec![request]);
        plan.join = Some(VerbError::Refused {
            code: code.to_owned(),
            message: "the engine said no".to_owned(),
        });
        let finished = run(plan).await;
        assert_eq!(refused(answer.await.ok()), expected, "{code}");
        // The call is as it was: no hold started, nothing to give back, the session closed.
        assert_eq!(audio_verbs(&finished), vec!["join"], "{code}");
        assert_eq!(finished.summary.ending, Ending::Flow(FlowEnding::Answered));
        assert_eq!(finished.live_voice_sessions, 0);
    }
}

#[tokio::test(start_paused = true)]
async fn a_take_the_engine_refuses_starts_no_hold_music() {
    let (request, answer) = asked(
        BOT_ID,
        JoinMode::TakeOver,
        Some(JoinParty::Caller),
        OtherParty::Hold,
        "",
    );
    let mut plan = a_listened_call_that_connects(vec![request]);
    plan.join = Some(VerbError::Refused {
        code: "InvalidState".to_owned(),
        message: "seated".to_owned(),
    });
    let finished = run(plan).await;
    assert_eq!(refused(answer.await.ok()), JoinRefusal::InvalidState);
    assert_eq!(audio_verbs(&finished), vec!["take_over caller"]);
}

#[tokio::test(start_paused = true)]
async fn a_call_that_is_gone_when_the_bot_is_brought_in_answers_nothing_and_ends_normally() {
    let (request, answer) = asked(BOT_ID, JoinMode::Join, None, OtherParty::Hold, "");
    let mut plan = a_listened_call_that_connects(vec![request]);
    plan.join = Some(VerbError::Gone);
    let finished = run(plan).await;
    // The reply is dropped unanswered, which is how the route tells the listener the call ended.
    assert!(answer.await.is_err());
    assert_eq!(finished.live_voice_sessions, 0);
}

#[tokio::test(start_paused = true)]
async fn a_call_nobody_has_answered_has_nothing_to_join() {
    // The Listen step is at the top, before anything answers, and the request comes while the phones ring.
    let (request, answer) = asked(BOT_ID, JoinMode::Join, None, OtherParty::Hold, "");
    let flow = flow(
        vec![
            node(
                "listen",
                Block::Listen(listen_settings(
                    siphon_pbx_flow::model::ListenDirection::Both,
                    siphon_pbx_flow::model::ListenChannels::Stereo,
                    16_000,
                )),
            ),
            node(
                "desk",
                Block::RingGroup(siphon_pbx_flow::model::RingGroup {
                    extensions: vec![ExtensionId::from("201")],
                    strategy: siphon_pbx_flow::model::RingStrategy::All,
                    timeout_secs: 20,
                }),
            ),
            node("bye", Block::HangUp),
        ],
        vec![
            edge("inbound", port::NEXT, "listen"),
            edge("listen", port::NEXT, "desk"),
            edge("listen", port::FAILED, "bye"),
            edge("desk", port::NO_ANSWER, "bye"),
        ],
    );
    let finished = run_call(
        Lookup::Live(flow),
        handover(Some(NUMBER)),
        Plan {
            voice_bots: vec![(BOT_ID, BOT)],
            ring: Some(RingResult::NoAnswer),
            while_the_phones_ring: vec![request],
            ..Plan::default()
        },
        FakeHistory::default(),
    )
    .await;
    assert_eq!(refused(answer.await.ok()), JoinRefusal::NotAnswered);
    assert!(audio_verbs(&finished).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_call_that_is_answered_but_not_connected_to_anyone_has_no_answerer() {
    // The greeting is playing: answered, one leg, nobody on the other end.
    let (request, answer) = asked(BOT_ID, JoinMode::Join, None, OtherParty::Hold, "");
    let mut plan = a_listeners_plan();
    plan.after_play = vec![vec![request, CallInput::PlaybackFinished]];
    let finished = run(plan).await;
    assert_eq!(refused(answer.await.ok()), JoinRefusal::NoAnswerer);
    assert!(audio_verbs(&finished).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_call_a_voice_block_has_given_to_a_bot_cannot_have_another_brought_in() {
    let (request, answer) = asked(BOT_ID, JoinMode::Join, None, OtherParty::Hold, "");
    let mut plan = bot_reporting("sales");
    plan.after_tee = vec![tee_on_one_leg(), tee_on_one_leg()];
    // Before the bot reports, so the voice block still holds the leg.
    plan.after_bot.insert(0, request);
    let finished = run_call(
        Lookup::Live(greeting_then_listen_then_a_bot()),
        handover(Some(NUMBER)),
        plan,
        FakeHistory::default(),
    )
    .await;
    assert_eq!(refused(answer.await.ok()), JoinRefusal::BotOnTheCall);
    assert!(
        !audio_verbs(&finished).iter().any(|verb| verb == "join"),
        "{:?}",
        finished.verbs
    );
}

#[tokio::test(start_paused = true)]
async fn the_listeners_own_session_carries_its_request_to_the_call_and_the_answer_comes_back() {
    // **By the real session**: the registry, then the forwarder the Listen step opened, then this call's
    // actor. The call is not connected when the first copy is attached, so it is refused `no_answerer`; what
    // is proved is that the request got to the actor and its answer got back, which `while_connected` above
    // cannot say because it puts the request in the mailbox itself.
    let (reply, answer) = siphon_pbx_core::call_join::JoinReply::new();
    let mut plan = a_listeners_plan();
    plan.listener_asks = vec![JoinRequest {
        bot: BOT_ID.to_owned(),
        mode: JoinMode::Join,
        party: None,
        other_party: OtherParty::Hold,
        reason: String::new(),
        reply,
    }];
    let finished = run(plan).await;
    assert_eq!(refused(answer.await.ok()), JoinRefusal::NoAnswerer);
    assert_eq!(finished.live_voice_sessions, 0);
}

#[tokio::test(start_paused = true)]
async fn only_a_listeners_session_takes_a_join_and_a_listener_takes_nothing_else() {
    let (reply, _answer) = siphon_pbx_core::call_join::JoinReply::new();
    let join = VoiceReport::Join(JoinRequest {
        bot: "x".to_owned(),
        mode: JoinMode::Join,
        party: None,
        other_party: OtherParty::Hold,
        reason: String::new(),
        reply,
    });
    // The positive control: the listener's session takes it.
    assert!(join.is_for(SessionKind::Listen));
    // And nobody else's: not a voice block's bot, not a consult's, not a bot that was brought in.
    for kind in [SessionKind::Call, SessionKind::Consult, SessionKind::Join] {
        assert!(!join.is_for(kind), "{kind:?}");
    }
    // The bot brought in may say it is done or cannot serve, and steer nothing.
    assert!(VoiceReport::Finished.is_for(SessionKind::Join));
    assert!(
        VoiceReport::Failed {
            reason: String::new()
        }
        .is_for(SessionKind::Join)
    );
    assert!(
        !VoiceReport::Chose {
            option: "sales".to_owned()
        }
        .is_for(SessionKind::Join)
    );
    assert!(!VoiceReport::Accept.is_for(SessionKind::Join));
}
