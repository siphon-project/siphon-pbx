//! A dial out that tries the trunk the call came in on first, and one that presents the number the caller
//! dialled. Each setting is shown beside the same call without it, and beside a call that has no inbound leg.

// As `simulation.rs`: the fixture helpers are not `#[test]` functions themselves.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use siphon_pbx_flow::directory::{OwnedNumbers, StaticDirectory};
use siphon_pbx_flow::executor::Command;
use siphon_pbx_flow::ids::TrunkId;
use siphon_pbx_flow::model::{CallerId, Flow};
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::sim::{Scenario, Simulation, simulate};
use siphon_pbx_flow::validate::{IssueCode, Severity, validate};

/// The number "alpha" is delivered and presents, and the one "beta" is.
const ALPHA_NUMBER: &str = "+15550101";
const BETA_NUMBER: &str = "+15550102";
/// A number the organisation owns on no trunk, and one it does not own at all.
const UNASSIGNED_NUMBER: &str = "+15550103";
const STRANGER_NUMBER: &str = "+15550199";
const DESTINATION: &str = "+15550142";

fn plan() -> NumberPlan {
    serde_json::from_value(json!({
        "country_code": "99", "national_prefix": "0", "international_prefix": "00",
        "emergency_numbers": ["112"],
    }))
    .expect("plan")
}

fn owning(first: i64) -> OwnedNumbers {
    OwnedNumbers::new([(first, first)])
}

/// Two trunks that carry calls out ("alpha" sorts first), one that only takes calls in, and the numbers
/// assigned to the first two.
fn directory() -> StaticDirectory {
    StaticDirectory::new()
        .with_trunk("alpha")
        .with_trunk("beta")
        .with_trunk("inbound_line")
        .with_forwarding_trunk("alpha")
        .with_forwarding_trunk("beta")
        .with_trunk_numbers("alpha", owning(15_550_101))
        .with_trunk_numbers("beta", owning(15_550_102))
        .with_number_plan(plan())
}

fn dial_out(every: bool, trunks: &[&str], inbound_first: bool, caller_id: Value) -> Value {
    let mut block = json!({
        "type": "dial_out", "trunks": trunks, "number": {"form": "e164"},
        "caller_id": caller_id, "ring_secs": 20,
    });
    if every {
        block["every_outbound_trunk"] = json!(true);
    }
    if inbound_first {
        block["inbound_trunk_first"] = json!(true);
    }
    block
}

fn flow(block: Value) -> Arc<Flow> {
    let place = json!({"x": 0.0, "y": 0.0});
    serde_json::from_value(json!({
        "name": "Out",
        "nodes": [
            {"id": "in", "position": place, "block": {"type": "outbound"}},
            {"id": "out", "position": place, "block": block},
        ],
        "edges": [{"from": "in", "port": "next", "to": "out"}],
    }))
    .map(Arc::new)
    .expect("flow")
}

/// A call dialling `DESTINATION`, which came in over `inbound` (a trunk and the number dialled there) or, with
/// none, is a phone's.
fn scenario(inbound: Option<(&str, &str)>) -> Scenario {
    let mut scenario = json!({
        "start": "2026-09-16T15:28:00Z",
        "caller_number": "201",
        "dialled_number": DESTINATION,
        "outside": {"does": "answers", "after_ms": 1000},
    });
    if let Some((trunk, called_number)) = inbound {
        scenario["inbound"] = json!({"trunk": trunk, "called_number": called_number});
    }
    serde_json::from_value(scenario).expect("scenario")
}

fn run(block: Value, inbound: Option<(&str, &str)>) -> Simulation {
    simulate(flow(block), &directory(), &scenario(inbound)).expect("simulation")
}

/// The trunks and caller ID of the one call placed out.
fn placed(simulation: &Simulation) -> (Vec<TrunkId>, CallerId) {
    let dial_outs: Vec<_> = simulation
        .commands
        .iter()
        .filter_map(|timed| match &timed.command {
            Command::DialOut {
                trunks, caller_id, ..
            } => Some((trunks.clone(), caller_id.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(dial_outs.len(), 1, "{:?}", simulation.commands);
    dial_outs.into_iter().next().expect("one dial out")
}

fn trunks(names: &[&str]) -> Vec<TrunkId> {
    names.iter().map(|name| TrunkId::from(*name)).collect()
}

fn trunk_caller_id() -> Value {
    json!({"from": "trunk"})
}

fn called_number() -> Value {
    json!({"from": "called_number"})
}

// ── the trunk order ──────────────────────────────────────────────────────────────────────────────

#[test]
fn a_call_that_came_in_on_the_second_trunk_leaves_by_it_first_with_the_setting() {
    let simulation = run(
        dial_out(true, &[], true, trunk_caller_id()),
        Some(("beta", BETA_NUMBER)),
    );
    assert_eq!(placed(&simulation).0, trunks(&["beta", "alpha"]));
}

#[test]
fn the_same_call_without_the_setting_leaves_in_name_order() {
    let simulation = run(
        dial_out(true, &[], false, trunk_caller_id()),
        Some(("beta", BETA_NUMBER)),
    );
    assert_eq!(placed(&simulation).0, trunks(&["alpha", "beta"]));
}

#[test]
fn a_call_that_came_in_on_the_first_trunk_keeps_name_order_with_the_setting() {
    let simulation = run(
        dial_out(true, &[], true, trunk_caller_id()),
        Some(("alpha", ALPHA_NUMBER)),
    );
    assert_eq!(placed(&simulation).0, trunks(&["alpha", "beta"]));
}

#[test]
fn a_call_from_a_phone_keeps_name_order_with_the_setting() {
    let simulation = run(dial_out(true, &[], true, trunk_caller_id()), None);
    assert_eq!(placed(&simulation).0, trunks(&["alpha", "beta"]));
}

#[test]
fn an_inbound_trunk_that_carries_no_calls_out_is_skipped() {
    let simulation = run(
        dial_out(true, &[], true, trunk_caller_id()),
        Some(("inbound_line", BETA_NUMBER)),
    );
    assert_eq!(placed(&simulation).0, trunks(&["alpha", "beta"]));
}

#[test]
fn a_block_that_names_its_trunks_tries_the_inbound_one_first_only_when_it_names_it() {
    let named = |inbound: &str| {
        run(
            dial_out(false, &["alpha", "beta"], true, trunk_caller_id()),
            Some((inbound, BETA_NUMBER)),
        )
    };
    assert_eq!(placed(&named("beta")).0, trunks(&["beta", "alpha"]));
    // The control: a trunk the organisation sends calls out over but this block does not name is not added.
    let directory = directory()
        .with_trunk("gamma")
        .with_forwarding_trunk("gamma");
    let simulation = simulate(
        flow(dial_out(false, &["alpha", "beta"], true, trunk_caller_id())),
        &directory,
        &scenario(Some(("gamma", BETA_NUMBER))),
    )
    .expect("simulation");
    assert_eq!(placed(&simulation).0, trunks(&["alpha", "beta"]));
}

// ── the caller ID ────────────────────────────────────────────────────────────────────────────────

fn decided(number: &str) -> CallerId {
    placed(&run(
        dial_out(true, &[], false, called_number()),
        Some(("beta", number)),
    ))
    .1
}

#[test]
fn the_dialled_number_is_presented_by_the_trunk_that_holds_it() {
    let CallerId::CalledNumber { number, trunk } = decided(BETA_NUMBER) else {
        panic!("the number was not decided");
    };
    assert_eq!(number.as_deref(), Some(BETA_NUMBER));
    assert_eq!(trunk, Some(TrunkId::from("beta")));
}

#[test]
fn the_leg_through_another_trunk_falls_back_to_the_trunks_own_number() {
    let caller_id = decided(BETA_NUMBER);
    assert_eq!(
        caller_id.on_trunk(&TrunkId::from("beta")),
        CallerId::Fixed {
            number: BETA_NUMBER.to_owned()
        }
    );
    assert_eq!(caller_id.on_trunk(&TrunkId::from("alpha")), CallerId::Trunk);
}

#[test]
fn a_number_assigned_to_another_trunk_than_any_the_call_leaves_through_falls_back() {
    // The block names only "beta", and the number dialled is "alpha"'s.
    let simulation = run(
        dial_out(false, &["beta"], false, called_number()),
        Some(("beta", ALPHA_NUMBER)),
    );
    assert_eq!(placed(&simulation).1, CallerId::Trunk);
    // The control: the same block and trunk, with a number "beta" holds, presents it.
    let simulation = run(
        dial_out(false, &["beta"], false, called_number()),
        Some(("beta", BETA_NUMBER)),
    );
    assert_ne!(placed(&simulation).1, CallerId::Trunk);
}

#[test]
fn a_number_no_trunk_holds_falls_back_to_the_trunks_own_number() {
    assert_eq!(decided(UNASSIGNED_NUMBER), CallerId::Trunk);
    assert_eq!(decided(STRANGER_NUMBER), CallerId::Trunk);
    assert_eq!(decided(""), CallerId::Trunk);
}

#[test]
fn a_call_with_no_inbound_leg_presents_the_trunks_own_number() {
    let simulation = run(dial_out(true, &[], false, called_number()), None);
    assert_eq!(placed(&simulation).1, CallerId::Trunk);
}

#[test]
fn both_settings_together_present_the_number_on_the_trunk_the_call_leaves_by_first() {
    let simulation = run(
        dial_out(true, &[], true, called_number()),
        Some(("beta", BETA_NUMBER)),
    );
    let (trunks_offered, caller_id) = placed(&simulation);
    assert_eq!(trunks_offered, trunks(&["beta", "alpha"]));
    assert_eq!(
        caller_id.on_trunk(&trunks_offered[0]),
        CallerId::Fixed {
            number: BETA_NUMBER.to_owned()
        }
    );
    assert_eq!(caller_id.on_trunk(&trunks_offered[1]), CallerId::Trunk);
}

#[test]
fn every_other_caller_id_is_left_as_the_block_wrote_it() {
    for caller_id in [
        json!({"from": "trunk"}),
        json!({"from": "caller"}),
        json!({"from": "withheld"}),
        json!({"from": "fixed", "number": BETA_NUMBER}),
    ] {
        let wrote: CallerId = serde_json::from_value(caller_id.clone()).expect("caller id");
        let simulation = run(
            dial_out(true, &[], true, caller_id),
            Some(("beta", BETA_NUMBER)),
        );
        assert_eq!(placed(&simulation).1, wrote);
    }
}

// ── the model and the validator ──────────────────────────────────────────────────────────────────

#[test]
fn a_block_sets_the_caller_id_bare_and_writes_it_back_bare() {
    let block = dial_out(true, &[], true, called_number());
    let parsed = flow(block.clone());
    let written = serde_json::to_value(&parsed.nodes[1].block).expect("block");
    assert_eq!(written["caller_id"], called_number());
    assert_eq!(written["inbound_trunk_first"], json!(true));
    // A block that leaves the setting out writes nothing for it, so a flow published before it reads back
    // unchanged.
    let plain = flow(dial_out(true, &[], false, trunk_caller_id()));
    let written = serde_json::to_value(&plain.nodes[1].block).expect("block");
    assert!(written.get("inbound_trunk_first").is_none(), "{written}");
}

fn errors(block: Value) -> Vec<IssueCode> {
    validate(&flow(block), &directory())
        .issues
        .iter()
        .filter(|issue| issue.severity == Severity::Error)
        .map(|issue| issue.code)
        .collect()
}

#[test]
fn both_settings_are_accepted_on_a_dial_out() {
    assert_eq!(
        errors(dial_out(true, &[], true, called_number())),
        Vec::<IssueCode>::new()
    );
}

#[test]
fn a_block_that_writes_the_number_or_trunk_the_call_decides_is_refused() {
    for caller_id in [
        json!({"from": "called_number", "number": BETA_NUMBER}),
        json!({"from": "called_number", "trunk": "beta"}),
    ] {
        assert_eq!(
            errors(dial_out(true, &[], false, caller_id)),
            vec![IssueCode::CalledNumberCallerId]
        );
    }
}

#[test]
fn a_divert_cannot_present_the_called_number() {
    let divert = |caller_id: Value| {
        json!({
            "type": "divert", "reason": "unconditional", "ring_secs": 20,
            "target": {
                "to": "number", "number": DESTINATION, "trunks": ["alpha"],
                "send_as": {"form": "e164"}, "caller_id": caller_id,
            },
        })
    };
    // The divert's ports are left open in this fixture, which is beside the point; only the caller ID is.
    let refusals = |block: Value| {
        errors(block)
            .into_iter()
            .filter(|code| *code == IssueCode::CalledNumberCallerId)
            .count()
    };
    assert_eq!(refusals(divert(called_number())), 1);
    // The control: the same divert with another caller ID is not refused for it.
    assert_eq!(refusals(divert(trunk_caller_id())), 0);
}

#[test]
fn a_dial_out_to_whatsapp_has_no_inbound_trunk_to_try_first() {
    let whatsapp = |inbound_first: bool| {
        let mut block = dial_out(false, &[], inbound_first, trunk_caller_id());
        block["whatsapp"] = json!({"business_number": "+15550100"});
        block
    };
    assert_eq!(errors(whatsapp(true)), vec![IssueCode::WhatsAppSetting]);
    assert_eq!(errors(whatsapp(false)), Vec::<IssueCode>::new());
}
