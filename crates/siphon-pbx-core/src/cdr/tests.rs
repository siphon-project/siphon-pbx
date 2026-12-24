//! Golden tests of [`build`]: whole records, compared as JSON against a document written out by hand, one per
//! kind of call. Each starts from the same default document (an inbound call an extension answered) and states
//! what differs.

use serde_json::{Value, json};
use siphon_pbx_flow::executor::BotReport;
use siphon_pbx_flow::queue::{QueueMember, QueueSettings, QueueStrategy};

use super::*;
use crate::FlowId;
use crate::calls::{CallVoiceBot, LegKind};

const CALL_ID: &str = "00000000-0000-4000-8000-000000000001";

fn at(seconds: i64) -> jiff::Timestamp {
    "2026-01-01T10:00:00Z"
        .parse::<jiff::Timestamp>()
        .map(|start| start + jiff::SignedDuration::from_secs(seconds))
        .unwrap()
}

fn leg(
    extension: Option<&str>,
    target: &str,
    outcome: &str,
    code: Option<u16>,
    from: i64,
    to: Option<i64>,
) -> Leg {
    Leg {
        leg_id: format!("leg-{from}"),
        sip_call_id: format!("leg-call-{from}"),
        target: target.to_owned(),
        aor: extension.map(|extension| format!("sip:{extension}@example.com")),
        extension_number: extension.map(str::to_owned),
        outcome: outcome.to_owned(),
        code,
        reason: None,
        started_at: at(from),
        ended_at: to.map(at),
        kind: LegKind::Branch,
        presented_caller: None,
    }
}

fn entered(block: &str, node: &str) -> Value {
    json!({"at": "2026-01-01T10:00:00Z", "node": node, "step": "entered", "block": block})
}

/// An inbound call, answered by extension 101 after three seconds and ended by it a minute later.
fn call() -> Call {
    Call {
        id: CALL_ID.to_owned(),
        sip_call_id: "sip-1".to_owned(),
        dialled_number: "+15550100".to_owned(),
        caller_number: "+15550142".to_owned(),
        caller_name: "Test Caller".to_owned(),
        caller_extension: None,
        missed: None,
        flow_id: Some(FlowId::new("flow-1")),
        flow_name: Some("Main".to_owned()),
        flow_version: 3,
        started_at: at(0),
        ended_at: at(63),
        final_code: Some(200),
        outcome: json!({"outcome": "answered", "by": "101"}),
        trace: json!([entered("inbound", "in"), entered("ring_extension", "re")]),
        legs: vec![leg(
            Some("101"),
            "sip:101@192.0.2.10:5060",
            "answered",
            Some(200),
            1,
            Some(3),
        )],
        origin: "sip",
        api_token: None,
        trunk_id: None,
        trunk_name: None,
        answered_at: Some(at(3)),
        ended_by: Some(EndedBy::BridgedParty),
        hangup_sip_code: None,
        hangup_reason: Some("bye".to_owned()),
        direction: Some(CallDirection::Inbound),
        linked_call_id: None,
        external_ref: None,
        caller_withheld: Some(false),
        voice_bots: None,
        siprec: None,
        siprec_source: None,
        siprec_selected_by: None,
        legal_hold: None,
        web_call: None,
        translated_secs: None,
        translation_end_reason: None,
    }
}

fn organisation() -> Organisation {
    Organisation {
        id: "tenant-1".to_owned(),
        external_ref: Some("ref-1".to_owned()),
        name: "Example Office".to_owned(),
    }
}

fn frozen(call: &Call) -> Value {
    serde_json::to_value(build("cdr-1", call, &[], &organisation(), Some("node-a"))).unwrap()
}

/// The document of [`call`], with the top-level fields of `patch` replaced.
fn expected(patch: Value) -> Value {
    let mut document = json!({
        "version": 1,
        "cdr_id": "cdr-1",
        "call_id": CALL_ID,
        "linked_call_id": null,
        "sip_call_id": "sip-1",
        "organisation": {"id": "tenant-1", "external_ref": "ref-1", "name": "Example Office"},
        "direction": "inbound",
        "dialled_number": "+15550100",
        "caller": {"number": "+15550142", "name": "Test Caller", "withheld": false, "extension": null},
        "callee": {"number": "+15550100", "extension": "101"},
        "trunk": null,
        "started_at": "2026-01-01T10:00:00Z",
        "answered_at": "2026-01-01T10:00:03Z",
        "ended_at": "2026-01-01T10:01:03Z",
        "duration_ms": 63000,
        "billable_ms": 60000,
        "disposition": "answered",
        "hangup": {"by": "bridged_party", "sip_code": null, "reason": "bye"},
        "handled_by": {"kind": "extension", "id": "101", "name": null},
        "flow": {"id": "flow-1", "version": 3, "last_step": "re"},
        "legs": [{
            "position": 0, "kind": "ring", "from": "+15550142", "to": "101", "extension": "101",
            "started_at": "2026-01-01T10:00:01Z", "answered_at": "2026-01-01T10:00:03Z",
            "ended_at": "2026-01-01T10:01:03Z", "billable_ms": 60000,
            "disposition": "answered", "sip_code": 200
        }],
        "recordings": [],
        "node": "node-a"
    });
    for (key, value) in patch.as_object().unwrap() {
        document[key] = value.clone();
    }
    document
}

#[test]
fn an_inbound_call_an_extension_answered() {
    assert_eq!(frozen(&call()), expected(json!({})));
}

#[test]
fn recordings_and_the_node_are_carried_in_order() {
    let ids = ["rec-1".to_owned(), "rec-2".to_owned()];
    let record =
        serde_json::to_value(build("cdr-1", &call(), &ids, &organisation(), None)).unwrap();
    assert_eq!(
        record["recordings"],
        json!([{"id": "rec-1"}, {"id": "rec-2"}])
    );
    assert_eq!(record["node"], Value::Null);
}

#[test]
fn a_call_that_left_a_voicemail_message() {
    let mut call = call();
    call.legs.clear();
    call.answered_at = Some(at(1));
    call.ended_at = at(31);
    call.ended_by = Some(EndedBy::Caller);
    call.outcome =
        json!({"outcome": "voicemail_left", "mailbox": "mailbox-1", "duration_ms": 20000});
    call.trace = json!([entered("inbound", "in"), entered("voicemail", "vm")]);
    assert_eq!(
        frozen(&call),
        expected(json!({
            "answered_at": "2026-01-01T10:00:01Z",
            "ended_at": "2026-01-01T10:00:31Z",
            "duration_ms": 31000,
            "billable_ms": 30000,
            "hangup": {"by": "caller", "sip_code": null, "reason": "bye"},
            "callee": {"number": "+15550100", "extension": null},
            "handled_by": {"kind": "voicemail", "id": "mailbox-1", "name": null},
            "flow": {"id": "flow-1", "version": 3, "last_step": "vm"},
            "legs": []
        }))
    );
}

#[test]
fn an_outbound_call_through_a_trunk() {
    let mut call = call();
    call.direction = Some(CallDirection::Outbound);
    call.dialled_number = "+15550199".to_owned();
    call.caller_extension = Some("101".to_owned());
    call.trunk_id = Some("trunk-1".to_owned());
    call.trunk_name = Some("Carrier A".to_owned());
    call.outcome = json!({"outcome": "dialled_out", "number": "+15550199"});
    call.trace = json!([entered("outbound", "out"), entered("dial_out", "dial")]);
    call.legs = vec![leg(
        None,
        "sip:+15550199@198.51.100.7:5060;transport=tls",
        "answered",
        Some(200),
        1,
        Some(3),
    )];
    call.ended_by = Some(EndedBy::Caller);
    let record = frozen(&call);
    assert_eq!(
        record,
        expected(json!({
            "direction": "outbound",
            "dialled_number": "+15550199",
            "caller": {"number": "+15550142", "name": "Test Caller", "withheld": false, "extension": "101"},
            "callee": {"number": "+15550199", "extension": null},
            "trunk": {"id": "trunk-1", "name": "Carrier A"},
            "hangup": {"by": "caller", "sip_code": null, "reason": "bye"},
            "handled_by": {"kind": "external", "id": "trunk-1", "name": "Carrier A"},
            "flow": {"id": "flow-1", "version": 3, "last_step": "dial"},
            "legs": [{
                "position": 0, "kind": "dial", "from": "+15550142", "to": "+15550199", "extension": null,
                "started_at": "2026-01-01T10:00:01Z", "answered_at": "2026-01-01T10:00:03Z",
                "ended_at": "2026-01-01T10:01:03Z", "billable_ms": 60000,
                "disposition": "answered", "sip_code": 200
            }]
        }))
    );
}

#[test]
fn an_internal_call_between_extensions_on_an_auto_generated_flow() {
    let mut call = call();
    call.direction = Some(CallDirection::Internal);
    call.dialled_number = "102".to_owned();
    call.caller_extension = Some("101".to_owned());
    call.flow_id = None;
    call.flow_version = 0;
    call.outcome = json!({"outcome": "answered", "by": "102"});
    call.legs = vec![leg(
        Some("102"),
        "sip:102@192.0.2.11:5060",
        "answered",
        Some(200),
        1,
        Some(3),
    )];
    assert_eq!(
        frozen(&call),
        expected(json!({
            "direction": "internal",
            "dialled_number": "102",
            "caller": {"number": "+15550142", "name": "Test Caller", "withheld": false, "extension": "101"},
            "callee": {"number": "102", "extension": "102"},
            "handled_by": {"kind": "extension", "id": "102", "name": null},
            "flow": null,
            "legs": [{
                "position": 0, "kind": "ring", "from": "+15550142", "to": "102", "extension": "102",
                "started_at": "2026-01-01T10:00:01Z", "answered_at": "2026-01-01T10:00:03Z",
                "ended_at": "2026-01-01T10:01:03Z", "billable_ms": 60000,
                "disposition": "answered", "sip_code": 200
            }]
        }))
    );
}

#[test]
fn a_call_the_caller_cancelled_while_it_rang() {
    let mut call = call();
    call.answered_at = None;
    call.ended_at = at(12);
    call.final_code = None;
    call.ended_by = Some(EndedBy::Caller);
    call.hangup_sip_code = Some(487);
    call.hangup_reason = Some("cancelled".to_owned());
    call.outcome = json!({"outcome": "caller_hung_up", "node": "rg"});
    call.trace = json!([entered("inbound", "in"), entered("ring_group", "rg")]);
    call.legs = vec![leg(
        Some("101"),
        "sip:101@192.0.2.10:5060",
        "cancelled",
        Some(487),
        1,
        Some(12),
    )];
    assert_eq!(
        frozen(&call),
        expected(json!({
            "answered_at": null,
            "ended_at": "2026-01-01T10:00:12Z",
            "duration_ms": 12000,
            "billable_ms": 0,
            "disposition": "cancelled",
            "hangup": {"by": "caller", "sip_code": 487, "reason": "cancelled"},
            "callee": {"number": "+15550100", "extension": null},
            "handled_by": {"kind": "ring_group", "id": "rg", "name": null},
            "flow": {"id": "flow-1", "version": 3, "last_step": "rg"},
            "legs": [{
                "position": 0, "kind": "ring", "from": "+15550142", "to": "101", "extension": "101",
                "started_at": "2026-01-01T10:00:01Z", "answered_at": null,
                "ended_at": "2026-01-01T10:00:12Z", "billable_ms": 0,
                "disposition": "cancelled", "sip_code": 487
            }]
        }))
    );
}

#[test]
fn a_call_refused_busy() {
    let mut call = call();
    call.answered_at = None;
    call.ended_at = at(2);
    call.final_code = Some(486);
    call.ended_by = Some(EndedBy::Flow);
    call.hangup_reason = None;
    call.outcome = json!({"outcome": "rejected", "node": "no", "cause": "busy"});
    call.trace = json!([
        entered("inbound", "in"),
        entered("ring_extension", "re"),
        entered("reject", "no")
    ]);
    call.legs = vec![leg(
        Some("101"),
        "sip:101@192.0.2.10:5060",
        "rejected",
        Some(486),
        1,
        Some(2),
    )];
    assert_eq!(
        frozen(&call),
        expected(json!({
            "answered_at": null,
            "ended_at": "2026-01-01T10:00:02Z",
            "duration_ms": 2000,
            "billable_ms": 0,
            "disposition": "busy",
            "hangup": {"by": "flow", "sip_code": null, "reason": null},
            "callee": {"number": "+15550100", "extension": null},
            "handled_by": {"kind": "flow", "id": null, "name": null},
            "flow": {"id": "flow-1", "version": 3, "last_step": "no"},
            "legs": [{
                "position": 0, "kind": "ring", "from": "+15550142", "to": "101", "extension": "101",
                "started_at": "2026-01-01T10:00:01Z", "answered_at": null,
                "ended_at": "2026-01-01T10:00:02Z", "billable_ms": 0,
                "disposition": "busy", "sip_code": 486
            }]
        }))
    );
}

#[test]
fn a_callback_a_voice_bot_placed_names_the_call_it_was_placed_for() {
    let mut call = call();
    call.direction = Some(CallDirection::Outbound);
    call.linked_call_id = Some("00000000-0000-4000-8000-000000000009".to_owned());
    call.legs.clear();
    call.ended_at = at(23);
    call.ended_by = Some(EndedBy::Bot);
    call.answered_at = Some(at(2));
    call.outcome = json!({"outcome": "hung_up", "node": "h"});
    call.trace = json!([
        entered("inbound", "in"),
        entered("voice_bot", "vb"),
        entered("hang_up", "h")
    ]);
    call.voice_bots = Some(vec![CallVoiceBot {
        id: "bot-1".to_owned(),
        name: Some("Front desk".to_owned()),
        report: Some(BotReport::Finished),
    }]);
    assert_eq!(
        frozen(&call),
        expected(json!({
            "direction": "outbound",
            "linked_call_id": "00000000-0000-4000-8000-000000000009",
            "answered_at": "2026-01-01T10:00:02Z",
            "ended_at": "2026-01-01T10:00:23Z",
            "duration_ms": 23000,
            "billable_ms": 21000,
            "hangup": {"by": "bot", "sip_code": null, "reason": "bye"},
            "callee": {"number": "+15550100", "extension": null},
            "handled_by": {"kind": "voice_bot", "id": "bot-1", "name": "Front desk"},
            "flow": {"id": "flow-1", "version": 3, "last_step": "h"},
            "legs": []
        }))
    );
}

#[test]
fn a_call_the_caller_labelled_carries_its_external_ref_and_every_other_has_no_such_key() {
    // The control: an unlabelled call's record has no `external_ref` at all, not a null.
    let unlabelled = frozen(&call());
    assert!(unlabelled.get("external_ref").is_none(), "{unlabelled}");
    assert_eq!(
        checked_against_the_schema(&unlabelled),
        Vec::<String>::new()
    );

    let mut labelled = call();
    labelled.external_ref = Some("order-1234".to_owned());
    let record = frozen(&labelled);
    assert_eq!(record["external_ref"], "order-1234");
    // The published schema describes the key, so a record carrying it is still one it accepts.
    assert_eq!(checked_against_the_schema(&record), Vec::<String>::new());
    // Nothing else of the record moved.
    let mut without = record.clone();
    without.as_object_mut().unwrap().remove("external_ref");
    assert_eq!(without, unlabelled);
}

#[test]
fn a_leg_that_presented_a_caller_id_records_it_and_every_other_has_no_such_key() {
    let mut consulted = call();
    let mut consult = leg(
        None,
        "sip:+15550199@198.51.100.9",
        "answered",
        Some(200),
        30,
        Some(32),
    );
    consult.kind = LegKind::Consult;
    consult.presented_caller = Some("+15550100".to_owned());
    let mut withheld = consult.clone();
    withheld.presented_caller = Some("withheld".to_owned());
    consulted.legs.push(consult);
    consulted.legs.push(withheld);
    let record = frozen(&consulted);
    let legs = record["legs"].as_array().unwrap();
    // The two legs added last present; the ring leg every call has does not, and has no such key.
    assert_eq!(legs[1]["presented_caller"], "+15550100");
    assert_eq!(legs[2]["presented_caller"], "withheld");
    assert!(legs[0].get("presented_caller").is_none(), "{}", legs[0]);
    // The published schema describes the key, so a record carrying it is still one it accepts.
    assert_eq!(checked_against_the_schema(&record), Vec::<String>::new());
}

#[test]
fn a_blind_transfer_is_billed_from_its_answer_to_the_end_of_the_call() {
    let mut call = call();
    call.ended_at = at(92);
    let mut transfer = leg(
        None,
        "sip:200@198.51.100.9:5060",
        "answered",
        Some(200),
        30,
        Some(32),
    );
    transfer.kind = LegKind::Transfer;
    call.legs.push(transfer);
    let record = frozen(&call);
    // The call's own ended_at moved to 92 s, and the first leg, answered at 3 s, is up until then.
    assert_eq!(
        record,
        expected(json!({
            "ended_at": "2026-01-01T10:01:32Z",
            "duration_ms": 92000,
            "billable_ms": 89000,
            "legs": [
                {
                    "position": 0, "kind": "ring", "from": "+15550142", "to": "101", "extension": "101",
                    "started_at": "2026-01-01T10:00:01Z", "answered_at": "2026-01-01T10:00:03Z",
                    "ended_at": "2026-01-01T10:01:32Z", "billable_ms": 89000,
                    "disposition": "answered", "sip_code": 200
                },
                {
                    "position": 1, "kind": "transfer", "from": "+15550142", "to": "200", "extension": null,
                    "started_at": "2026-01-01T10:00:30Z", "answered_at": "2026-01-01T10:00:32Z",
                    "ended_at": "2026-01-01T10:01:32Z", "billable_ms": 60000,
                    "disposition": "answered", "sip_code": 200
                }
            ]
        }))
    );
}

#[test]
fn a_failed_transfer_and_a_consult_leg_are_not_billed() {
    let mut call = call();
    let mut failed = leg(
        None,
        "sip:200@198.51.100.9",
        "rejected",
        Some(404),
        30,
        Some(31),
    );
    failed.kind = LegKind::Transfer;
    let mut consult = leg(
        Some("103"),
        "sip:103@192.0.2.13",
        "answered",
        Some(200),
        40,
        Some(42),
    );
    consult.kind = LegKind::Consult;
    call.legs = vec![failed, consult];
    let record = frozen(&call);
    let legs = record["legs"].as_array().unwrap();
    assert_eq!(legs[0]["disposition"], "failed");
    assert_eq!(legs[0]["billable_ms"], 0);
    assert_eq!(legs[0]["answered_at"], Value::Null);
    assert_eq!(legs[0]["ended_at"], "2026-01-01T10:00:31Z");
    assert_eq!(legs[1]["kind"], "consult");
    assert_eq!(legs[1]["disposition"], "answered");
    assert_eq!(legs[1]["billable_ms"], 0);
    assert_eq!(legs[1]["ended_at"], "2026-01-01T10:00:42Z");
}

#[test]
fn a_leg_still_ringing_when_the_call_ended_has_no_end_and_is_cancelled() {
    let mut call = call();
    call.legs = vec![leg(
        Some("101"),
        "sip:101@192.0.2.10",
        "ringing",
        None,
        1,
        None,
    )];
    let record = frozen(&call);
    assert_eq!(record["legs"][0]["ended_at"], Value::Null);
    assert_eq!(record["legs"][0]["disposition"], "cancelled");
}

#[test]
fn the_number_of_a_leg_is_the_user_part_of_what_it_rang() {
    for (uri, number) in [
        ("sip:+15550199@198.51.100.7:5060;transport=tls", "+15550199"),
        ("sips:200@example.com", "200"),
        ("tel:+15550100", "+15550100"),
        ("+15550100", "+15550100"),
    ] {
        assert_eq!(user_part(uri), number, "{uri}");
    }
}

#[test]
fn a_call_that_waited_in_queues_names_each_with_its_wait_and_every_other_has_no_such_key() {
    let plain = frozen(&call());
    assert!(plain.get("queues").is_none(), "{plain}");

    let line = |seconds: i64, step: &str, more: Value| {
        let mut line = json!({"at": at(seconds), "node": "q", "step": step});
        line.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        line
    };
    let mut queued = call();
    queued.trace = json!([
        entered("queue", "q"),
        line(
            1,
            "joined_queue",
            json!({"queue": "sales", "name": "Sales"})
        ),
        line(
            31,
            "left_queue",
            json!({"queue": "sales", "result": "failed_over"})
        ),
        line(31, "joined_queue", json!({"queue": "support"})),
        line(
            33,
            "left_queue",
            json!({"queue": "support", "result": "answered"})
        ),
    ]);
    let record = frozen(&queued);
    assert_eq!(
        record["queues"],
        json!([
            {"id": "sales", "name": "Sales", "joined_at": at(1), "left_at": at(31), "wait_ms": 30_000,
             "result": "failed_over"},
            {"id": "support", "name": null, "joined_at": at(31), "left_at": at(33), "wait_ms": 2_000,
             "result": "answered"},
        ])
    );
    assert_eq!(checked_against_the_schema(&record), Vec::<String>::new());

    // A trace that stops while the caller is in line: the wait runs to the end of the call.
    queued.trace = json!([line(
        3,
        "joined_queue",
        json!({"queue": "sales", "name": "Sales"})
    )]);
    let record = frozen(&queued);
    assert_eq!(record["queues"][0]["left_at"], json!(at(63)));
    assert_eq!(record["queues"][0]["wait_ms"], 60_000);
    assert_eq!(record["queues"][0]["result"], "ended");
}

/// A queue of one phone, which a caller waits `max_wait_secs` for.
fn queue_of_one_phone(name: &str, extension: &str, max_wait_secs: u32) -> QueueSettings {
    QueueSettings {
        name: name.to_owned(),
        strategy: QueueStrategy::Linear,
        max_wait_secs,
        join_when_empty: true,
        leave_when_empty: false,
        hold_music: None,
        announcements: None,
        agent_ring_secs: 10,
        agent_retry_secs: 5,
        wrap_up_secs: 0,
        members: vec![QueueMember::extension(extension, 1)],
    }
}

/// The contract between the executor and the record: what a real simulated call writes into its trace, as the
/// serialiser writes it, is what [`build`] reads the queues from. Neither side is a hand-made document, so a
/// rename of a trace key or of a result on either side fails here and not silently as `ended`.
#[test]
fn the_trace_of_a_simulated_call_through_two_queues_in_a_row_becomes_the_records_queues() {
    use siphon_pbx_flow::directory::StaticDirectory;
    use siphon_pbx_flow::model::Flow;
    use siphon_pbx_flow::sim::{Scenario, simulate};
    let flow: Flow = serde_json::from_value(json!({
        "name": "Two queues",
        "nodes": [
            {"id": "in", "block": {"type": "inbound", "numbers": ["+15550100"]}},
            {"id": "first", "block": {"type": "queue", "queue": "sales"}},
            {"id": "second", "block": {"type": "queue", "queue": "support"}},
            {"id": "bye", "block": {"type": "hang_up"}}
        ],
        "edges": [
            {"from": "in", "port": "next", "to": "first"},
            {"from": "first", "port": "failover", "to": "second"},
            {"from": "second", "port": "failover", "to": "bye"}
        ]
    }))
    .expect("a flow");
    let directory = StaticDirectory::new()
        .with_extension("201", true)
        .with_extension("202", true)
        .with_queue("sales", queue_of_one_phone("Sales", "201", 30))
        .with_queue("support", queue_of_one_phone("Support", "202", 20));
    // Both phones are busy, so each queue holds the caller for its whole wait and then fails over.
    let scenario: Scenario = serde_json::from_value(json!({
        "start": "2026-01-07T17:28:00Z",
        "caller_number": "+15550142",
        "dialled_number": "+15550100",
        "phones": {
            "201": {"state": "busy", "answer_after_ms": null},
            "202": {"state": "busy", "answer_after_ms": null}
        }
    }))
    .expect("a scenario");
    let simulation = simulate(std::sync::Arc::new(flow), &directory, &scenario).expect("a run");

    let mut queued = call();
    queued.started_at = scenario.start;
    queued.ended_at = simulation.ended_at;
    queued.trace = serde_json::to_value(&simulation.trace).expect("the trace serialises");
    let record = frozen(&queued);
    let queues = record["queues"].as_array().expect("queues are there");
    assert_eq!(queues.len(), 2, "{}", record["queues"]);
    let summary: Vec<(&str, &str, &str, u64)> = queues
        .iter()
        .map(|queue| {
            (
                queue["id"].as_str().unwrap(),
                queue["name"].as_str().unwrap(),
                queue["result"].as_str().unwrap(),
                queue["wait_ms"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("sales", "Sales", "failed_over", 30_000),
            ("support", "Support", "failed_over", 20_000)
        ]
    );
    // The second wait starts where the first ended.
    assert_eq!(queues[0]["left_at"], queues[1]["joined_at"]);
    assert_eq!(checked_against_the_schema(&record), Vec::<String>::new());
}

// ── the published schema ─────────────────────────────────────────────────────────────────────────────

/// The schema the documentation publishes, `docs/schemas/cdr-v1.schema.json`.
const SCHEMA: &str = include_str!("../../../../docs/schemas/cdr-v1.schema.json");

fn schema() -> Value {
    serde_json::from_str(SCHEMA).unwrap()
}

/// Whether `value` is a JSON Schema type named `name`.
fn is_of_type(value: &Value, name: &str) -> bool {
    match name {
        "null" => value.is_null(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value.is_i64() || value.is_u64(),
        "object" => value.is_object(),
        "array" => value.is_array(),
        other => panic!("the test validator does not know the type {other}"),
    }
}

/// The problems of `value` against `schema`, for the keywords the published schema uses: `type`, `const`,
/// `enum`, `required`, `properties`, `items`, `minimum`, `maximum` and a local `$ref`. A record with a key the
/// schema does not list is a problem too, so a field added to the record without the schema fails here.
fn problems(root: &Value, schema: &Value, value: &Value, path: &str, found: &mut Vec<String>) {
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        let target = root.pointer(reference.trim_start_matches('#')).unwrap();
        return problems(root, target, value, path, found);
    }
    if let Some(constant) = schema.get("const")
        && constant != value
    {
        found.push(format!("{path}: not {constant}"));
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        found.push(format!("{path}: {value} is not one of {allowed:?}"));
    }
    match schema.get("type") {
        Some(Value::String(name)) if !is_of_type(value, name) => {
            found.push(format!("{path}: not a {name}"));
        }
        Some(Value::Array(names))
            if !names
                .iter()
                .any(|name| is_of_type(value, name.as_str().unwrap())) =>
        {
            found.push(format!("{path}: not one of {names:?}"));
        }
        _ => {}
    }
    if let Some(number) = value.as_i64() {
        let below = schema.get("minimum").and_then(Value::as_i64);
        let above = schema.get("maximum").and_then(Value::as_i64);
        if below.is_some_and(|minimum| number < minimum)
            || above.is_some_and(|maximum| number > maximum)
        {
            found.push(format!("{path}: {number} is out of range"));
        }
    }
    if let Some(object) = value.as_object() {
        let properties = schema.get("properties").and_then(Value::as_object);
        for required in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            if !object.contains_key(required.as_str().unwrap()) {
                found.push(format!("{path}: {required} is missing"));
            }
        }
        for (key, member) in object {
            match properties.and_then(|properties| properties.get(key)) {
                Some(described) => {
                    problems(root, described, member, &format!("{path}.{key}"), found);
                }
                None if properties.is_some() => {
                    found.push(format!("{path}.{key}: not in the schema"))
                }
                None => {}
            }
        }
    }
    if let (Some(items), Some(array)) = (schema.get("items"), value.as_array()) {
        for (index, element) in array.iter().enumerate() {
            problems(root, items, element, &format!("{path}[{index}]"), found);
        }
    }
}

fn checked_against_the_schema(record: &Value) -> Vec<String> {
    let root = schema();
    let mut found = Vec::new();
    problems(&root, &root, record, "$", &mut found);
    found
}

#[test]
fn the_published_schema_accepts_the_records_the_builder_makes() {
    let mut transferred = call();
    transferred.ended_at = at(92);
    let mut transfer = leg(
        None,
        "sip:200@198.51.100.9",
        "answered",
        Some(200),
        30,
        Some(32),
    );
    transfer.kind = LegKind::Transfer;
    transferred.legs.push(transfer);
    let mut cancelled = call();
    cancelled.outcome = json!({"outcome": "caller_hung_up", "node": "rg"});
    cancelled.answered_at = None;
    let recorded = serde_json::to_value(build(
        "cdr-2",
        &call(),
        &["rec-1".to_owned()],
        &organisation(),
        None,
    ))
    .unwrap();
    for record in [
        frozen(&call()),
        frozen(&transferred),
        frozen(&cancelled),
        recorded,
    ] {
        assert_eq!(checked_against_the_schema(&record), Vec::<String>::new());
    }
}

#[test]
fn the_published_schema_refuses_a_record_that_is_wrong() {
    // The positive control above shows these pass when right; each of these is one thing off.
    let mut unknown_key = frozen(&call());
    unknown_key["surprise"] = json!(1);
    let mut missing_key = frozen(&call());
    missing_key.as_object_mut().unwrap().remove("billable_ms");
    let mut bad_disposition = frozen(&call());
    bad_disposition["disposition"] = json!("ringing");
    let mut wrong_version = frozen(&call());
    wrong_version["version"] = json!(2);
    for record in [unknown_key, missing_key, bad_disposition, wrong_version] {
        assert!(!checked_against_the_schema(&record).is_empty(), "{record}");
    }
}

#[test]
fn the_published_schema_lists_every_value_of_every_enumeration() {
    fn names<T: serde::Serialize>(all: &[T]) -> Vec<Value> {
        all.iter()
            .map(|one| serde_json::to_value(one).unwrap())
            .collect()
    }
    let root = schema();
    let listed = |pointer: &str| -> Vec<Value> {
        root.pointer(pointer).unwrap().as_array().unwrap().clone()
    };
    assert_eq!(
        listed("/$defs/disposition/enum"),
        names(&[
            Disposition::Answered,
            Disposition::NoAnswer,
            Disposition::Busy,
            Disposition::Failed,
            Disposition::Cancelled,
        ])
    );
    let mut directions = names(&[
        CallDirection::Inbound,
        CallDirection::Outbound,
        CallDirection::Internal,
    ]);
    directions.push(Value::Null);
    assert_eq!(listed("/properties/direction/enum"), directions);
    let mut ended_by = names(&[
        EndedBy::Caller,
        EndedBy::BridgedParty,
        EndedBy::Bot,
        EndedBy::Flow,
        EndedBy::Transfer,
    ]);
    ended_by.push(Value::Null);
    assert_eq!(listed("/properties/hangup/properties/by/enum"), ended_by);
    assert_eq!(
        listed("/properties/handled_by/properties/kind/enum"),
        names(&[
            HandlerKind::VoiceBot,
            HandlerKind::Extension,
            HandlerKind::RingGroup,
            HandlerKind::Queue,
            HandlerKind::Voicemail,
            HandlerKind::External,
            HandlerKind::Flow,
        ])
    );
    assert_eq!(
        listed("/properties/legs/items/properties/kind/enum"),
        names(&[
            LegType::Ring,
            LegType::Dial,
            LegType::Transfer,
            LegType::Consult
        ])
    );
}
