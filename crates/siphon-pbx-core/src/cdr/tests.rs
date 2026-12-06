//! Golden tests of [`build`]: whole records, compared as JSON against a document written out by hand, one per
//! kind of call. Each starts from the same default document (an inbound call an extension answered) and states
//! what differs.

use serde_json::{Value, json};
use siphon_pbx_flow::executor::BotReport;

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
