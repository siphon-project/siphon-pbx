//! A voice bot that answers a Prepare bot block with a number, and the dial out that places it.

// As `simulation.rs`: the fixture helpers are not `#[test]` functions themselves.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use siphon_pbx_flow::directory::{ForwardTarget, Forwarding, MailboxSettings, StaticDirectory};
use siphon_pbx_flow::executor::{
    CallExecutor, CallInfo, Command, DialPorts, Event, HangupCause, Outcome, Step,
};
use siphon_pbx_flow::ids::{ExtensionId, NodeId, TrunkId};
use siphon_pbx_flow::model::{Block, Flow};
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::sim::{Scenario, Simulation, simulate};
use siphon_pbx_flow::validate::{IssueCode, Severity, validate};

const BOT: &str = "assistant";
const DIALLED: &str = "+15550100";
const COLLEAGUE: &str = "+15550199";

/// A continental plan. Country code 99 is reserved and assigned to no country.
fn plan() -> NumberPlan {
    serde_json::from_value(json!({
        "country_code": "99", "national_prefix": "0", "international_prefix": "00",
        "emergency_numbers": ["112"],
    }))
    .expect("plan")
}

fn directory() -> StaticDirectory {
    StaticDirectory::new()
        .with_trunk("carrier")
        .with_trunk_carrying_extensions("link")
        .with_extension("201", true)
        .with_extension("202", true)
        .with_voice_bot(BOT)
        .with_number_plan(plan())
}

/// Inbound, Prepare bot, and a dial out of the bot's number behind each dial port in `drawn`. The ports of the
/// first dial out in `connected` lead to a hang-up named after them.
fn flow_with(drawn: &[&str], trunks: &[&str], to: Option<Value>, connected: &[&str]) -> Arc<Flow> {
    let place = json!({"x": 0.0, "y": 0.0});
    let node = |id: &str, block: Value| json!({"id": id, "position": place, "block": block});
    let mut nodes = vec![
        node("in", json!({"type": "inbound", "numbers": [DIALLED]})),
        node(
            "prepare",
            json!({"type": "prepare_voice_bot", "bot": BOT, "max_wait_secs": 10}),
        ),
        node("ready", json!({"type": "hang_up"})),
        node("unavailable", json!({"type": "hang_up"})),
    ];
    let mut edges = vec![
        json!({"from": "in", "port": "next", "to": "prepare"}),
        json!({"from": "prepare", "port": "ready", "to": "ready"}),
        json!({"from": "prepare", "port": "unavailable", "to": "unavailable"}),
    ];
    for port in drawn {
        let mut block = json!({
            "type": "dial_out", "trunks": trunks, "number": {"form": "as_dialled"},
            "caller_id": {"from": "trunk"}, "ring_secs": 20,
        });
        if let Some(to) = &to {
            block["to"] = to.clone();
        }
        nodes.push(node(&format!("out-{port}"), block));
        edges.push(json!({"from": "prepare", "port": port, "to": format!("out-{port}")}));
    }
    for port in connected {
        nodes.push(node(port, json!({"type": "hang_up"})));
        edges.push(json!({"from": format!("out-{}", drawn[0]), "port": port, "to": port}));
    }
    serde_json::from_value(json!({"name": "Direct", "nodes": nodes, "edges": edges}))
        .map(Arc::new)
        .expect("flow")
}

fn prepared_number() -> Option<Value> {
    Some(json!({"from": "variable", "name": "prepared.number"}))
}

const EVERY_PORT: [&str; 4] = ["no_answer", "busy", "rejected", "no_route"];

fn flow() -> Arc<Flow> {
    flow_with(
        &["dial"],
        &["carrier", "link"],
        prepared_number(),
        &EVERY_PORT,
    )
}

/// A bot that says it is ready after half a second, giving `dial`, with the rest of the world as `world` says.
fn scenario(dial: Option<&str>, record: bool, world: Value) -> Scenario {
    let mut scenario = json!({
        "start": "2026-09-16T15:28:00Z",
        "caller_number": "+15550142",
        "dialled_number": DIALLED,
        "prepare": {"does": "ready_after", "after_ms": 500, "record": record, "dial": dial},
        "outside": {"does": "answers", "after_ms": 1000},
    });
    for (key, value) in world.as_object().expect("an object") {
        scenario[key] = value.clone();
    }
    serde_json::from_value(scenario).expect("scenario")
}

fn run(flow: Arc<Flow>, directory: &StaticDirectory, scenario: &Scenario) -> Simulation {
    simulate(flow, directory, scenario).expect("simulation")
}

fn dialled(number: &str) -> Simulation {
    run(
        flow(),
        &directory(),
        &scenario(Some(number), false, json!({})),
    )
}

/// The trunks and number of every call placed out.
fn placed(simulation: &Simulation) -> Vec<(Vec<TrunkId>, String)> {
    simulation
        .commands
        .iter()
        .filter_map(|timed| match &timed.command {
            Command::DialOut { trunks, number, .. } => Some((trunks.clone(), number.clone())),
            _ => None,
        })
        .collect()
}

fn rung(simulation: &Simulation) -> Vec<ExtensionId> {
    simulation
        .commands
        .iter()
        .filter_map(|timed| match &timed.command {
            Command::Ring { targets, .. } => Some(targets.clone()),
            _ => None,
        })
        .flatten()
        .collect()
}

fn issued(simulation: &Simulation, wanted: fn(&Command) -> bool) -> usize {
    simulation
        .commands
        .iter()
        .filter(|timed| wanted(&timed.command))
        .count()
}

fn noted(simulation: &Simulation, fragment: &str) -> bool {
    simulation.trace.iter().any(|entry| match &entry.step {
        Step::Note { text } => text.contains(fragment),
        Step::Left { reason, .. } => reason.contains(fragment),
        _ => false,
    })
}

#[test]
fn a_number_from_the_bot_is_dialled_and_the_bot_is_let_go() {
    let simulation = dialled(COLLEAGUE);
    assert_eq!(simulation.path(), vec!["in", "prepare", "out-dial"]);
    assert_eq!(
        placed(&simulation),
        vec![(
            vec![TrunkId::from("carrier"), TrunkId::from("link")],
            COLLEAGUE.to_owned()
        )]
    );
    assert_eq!(
        simulation.outcome,
        Outcome::DialledOut {
            number: COLLEAGUE.to_owned()
        }
    );
    assert_eq!(
        issued(&simulation, |command| matches!(
            command,
            Command::ReleasePreparedVoiceBot
        )),
        1
    );
    // The far end answers the caller, not the flow, and no bot is ever on the call.
    assert_eq!(
        issued(&simulation, |command| matches!(
            command,
            Command::Answer | Command::StartVoiceBot { .. }
        )),
        0
    );
}

#[test]
fn a_bot_that_gives_no_number_takes_ready_with_the_dial_ports_connected() {
    let simulation = run(flow(), &directory(), &scenario(None, false, json!({})));
    assert_eq!(simulation.path(), vec!["in", "prepare", "ready"]);
}

#[test]
fn where_a_number_leads_follows_what_was_asked_and_what_is_connected() {
    for (drawn, record, end) in [
        (&["dial", "dial_record"][..], false, "out-dial"),
        (&["dial", "dial_record"], true, "out-dial_record"),
        (&["dial"], true, "out-dial"),
        (&["dial_record"], true, "out-dial_record"),
        // Never recorded unasked, and never handed to a bot that said it is not taking the call.
        (&["dial_record"], false, "unavailable"),
        (&[], false, "unavailable"),
        (&[], true, "unavailable"),
    ] {
        let flow = flow_with(drawn, &["carrier"], prepared_number(), &[]);
        let simulation = run(
            flow,
            &directory(),
            &scenario(Some(COLLEAGUE), record, json!({})),
        );
        assert_eq!(
            simulation.path().last().map(ToString::to_string).as_deref(),
            Some(end),
            "{drawn:?}, record {record}"
        );
    }
}

#[test]
fn a_recording_that_cannot_be_honoured_is_said_in_the_trace() {
    let simulation = run(
        flow(),
        &directory(),
        &scenario(Some(COLLEAGUE), true, json!({})),
    );
    assert!(noted(&simulation, "dial_record is not connected"));
    assert!(!noted(&dialled(COLLEAGUE), "dial_record is not connected"));
}

#[test]
fn a_dial_out_that_names_no_number_still_places_the_dialled_one() {
    let flow = flow_with(&["dial"], &["carrier"], None, &EVERY_PORT);
    let simulation = run(
        flow,
        &directory(),
        &scenario(Some(COLLEAGUE), false, json!({})),
    );
    assert_eq!(placed(&simulation)[0].1, DIALLED);
}

/// The control beside the own-extension cases: only a number a bot gave rings an extension.
#[test]
fn a_plain_dial_out_of_an_own_extensions_number_is_still_a_dial_out() {
    let flow = flow_with(&["dial"], &["carrier", "link"], None, &EVERY_PORT);
    let mut scenario = scenario(Some(COLLEAGUE), false, json!({}));
    scenario.dialled_number = "201".to_owned();
    let simulation = run(flow, &directory(), &scenario);
    assert!(rung(&simulation).is_empty());
    assert_eq!(
        placed(&simulation),
        vec![(vec![TrunkId::from("link")], "201".to_owned())]
    );
}

/// Read as a person of the organisation dials, like a bot's transfer: a national number has an E.164 form.
#[test]
fn a_national_number_goes_out_in_the_form_the_block_asks_for() {
    let mut flow = (*flow()).clone();
    for node in &mut flow.nodes {
        if let Block::DialOut(block) = &mut node.block {
            block.number = siphon_pbx_flow::numbers::NumberForm::E164;
        }
    }
    let simulation = run(
        Arc::new(flow),
        &directory(),
        &scenario(Some("0201234567"), false, json!({})),
    );
    assert_eq!(placed(&simulation)[0].1, "+99201234567");
}

#[test]
fn an_extension_carried_by_a_trunk_goes_out_over_that_trunk_only() {
    let simulation = dialled("299");
    assert!(rung(&simulation).is_empty());
    assert_eq!(
        placed(&simulation),
        vec![(vec![TrunkId::from("link")], "299".to_owned())]
    );
    let without = flow_with(&["dial"], &["carrier"], prepared_number(), &EVERY_PORT);
    let simulation = run(
        without,
        &directory(),
        &scenario(Some("299"), false, json!({})),
    );
    assert!(placed(&simulation).is_empty());
    assert_eq!(
        simulation.outcome,
        Outcome::HungUp {
            node: NodeId::from("no_route")
        }
    );
}

#[test]
fn one_of_the_organisations_own_extensions_rings_without_a_trunk() {
    let phones = json!({"phones": {"201": {"state": "available", "answer_after_ms": 2000}}});
    let no_trunk = flow_with(&["dial"], &[], prepared_number(), &EVERY_PORT);
    for flow in [flow(), no_trunk] {
        let simulation = run(
            flow,
            &directory(),
            &scenario(Some("201"), false, phones.clone()),
        );
        assert_eq!(rung(&simulation), vec![ExtensionId::from("201")]);
        assert!(placed(&simulation).is_empty());
        assert_eq!(
            simulation.outcome,
            Outcome::Answered {
                by: ExtensionId::from("201")
            }
        );
    }
}

/// What a ring of an own extension comes to: the dial out's port when it is connected, and otherwise the code
/// the caller is told.
#[test]
fn an_own_extension_that_is_not_answered_leaves_by_the_dial_outs_own_ports() {
    for (phones, directory, port, code) in [
        (json!({"201": {"state": "busy"}}), directory(), "busy", 486),
        (
            json!({"201": {"state": "available"}}),
            directory(),
            "no_answer",
            408,
        ),
        (json!({}), directory(), "no_route", 480),
        (
            json!({"201": {"state": "available", "answer_after_ms": 10}}),
            directory().with_do_not_disturb("201"),
            "no_route",
            480,
        ),
    ] {
        let scenario = scenario(Some("201"), false, json!({"phones": phones}));
        let simulation = run(flow(), &directory, &scenario);
        assert_eq!(
            simulation.outcome,
            Outcome::HungUp {
                node: NodeId::from(port)
            },
            "{phones}"
        );
        let nothing_connected = flow_with(&["dial"], &["carrier"], prepared_number(), &[]);
        let simulation = run(nothing_connected, &directory, &scenario);
        assert_eq!(
            simulation.outcome,
            Outcome::Relayed {
                number: "201".to_owned(),
                code
            },
            "{phones}"
        );
        assert_eq!(
            issued(&simulation, |command| matches!(
                command,
                Command::Hangup {
                    cause: HangupCause::Relayed { .. }
                }
            )),
            1
        );
    }
}

#[test]
fn an_own_extensions_forward_is_followed_and_its_failure_leaves_by_the_dial_outs_ports() {
    let directory = directory().with_forwarding(
        "201",
        Forwarding {
            always: Some(ForwardTarget::Extension {
                extension: ExtensionId::from("202"),
            }),
            ..Forwarding::default()
        },
    );
    let answered = json!({"phones": {"202": {"state": "available", "answer_after_ms": 100}}});
    let simulation = run(flow(), &directory, &scenario(Some("201"), false, answered));
    assert!(rung(&simulation).is_empty(), "201's own phone stays silent");
    assert!(noted(&simulation, "extension 201 forwards"));
    assert!(
        !matches!(
            simulation.outcome,
            Outcome::HungUp { .. } | Outcome::FlowError { .. }
        ),
        "{:?}",
        simulation.outcome
    );
    let simulation = run(flow(), &directory, &scenario(Some("201"), false, json!({})));
    assert_eq!(
        simulation.outcome,
        Outcome::HungUp {
            node: NodeId::from("no_route")
        }
    );
}

#[test]
fn a_far_end_that_does_not_take_the_call_leaves_by_the_port_that_says_why() {
    for (does, port) in [
        ("busy", "busy"),
        ("no_answer", "no_answer"),
        ("rejects", "rejected"),
        ("no_route", "no_route"),
    ] {
        let world = json!({"outside": {"does": does}});
        let simulation = run(
            flow(),
            &directory(),
            &scenario(Some(COLLEAGUE), false, world),
        );
        assert_eq!(
            simulation.outcome,
            Outcome::HungUp {
                node: NodeId::from(port)
            }
        );
    }
}

/// A dial out reached without a number, here by the bot taking the call, places nothing.
#[test]
fn a_dial_out_with_no_number_from_a_bot_takes_no_route() {
    let mut flow = (*flow()).clone();
    for edge in &mut flow.edges {
        if edge.port.as_str() == "ready" {
            edge.to = NodeId::from("out-dial");
        }
    }
    flow.nodes.retain(|node| node.id != NodeId::from("ready"));
    let simulation = run(
        Arc::new(flow),
        &directory(),
        &scenario(None, false, json!({})),
    );
    assert!(placed(&simulation).is_empty());
    assert!(noted(&simulation, "prepared.number holds no number"));
    assert_eq!(
        simulation.outcome,
        Outcome::HungUp {
            node: NodeId::from("no_route")
        }
    );
}

/// The number belongs to the bot that gave it: a later Prepare bot block whose bot takes the call clears it.
#[test]
fn a_second_prepare_block_forgets_the_first_ones_number() {
    let mut flow = (*flow()).clone();
    let second = flow
        .nodes
        .iter()
        .find(|node| node.id == NodeId::from("prepare"))
        .cloned()
        .map(|mut node| {
            node.id = NodeId::from("again");
            node
        })
        .expect("the block");
    flow.nodes.push(second);
    let edges = json!([
        {"from": "in", "port": "next", "to": "prepare"},
        {"from": "prepare", "port": "ready", "to": "ready"},
        {"from": "prepare", "port": "unavailable", "to": "unavailable"},
        {"from": "prepare", "port": "dial", "to": "again"},
        {"from": "again", "port": "ready", "to": "out-dial"},
        {"from": "again", "port": "unavailable", "to": "unavailable"},
        {"from": "out-dial", "port": "no_route", "to": "no_route"},
    ]);
    flow.edges = serde_json::from_value(edges).expect("edges");
    let call = CallInfo {
        caller_number: "+15550142".to_owned(),
        dialled_number: DIALLED.to_owned(),
        caller_name: String::new(),
        caller_withheld: false,
        inbound: None,
    };
    let now = "2026-09-16T15:28:00Z".parse().expect("time");
    let directory = directory();
    let (mut executor, _) = CallExecutor::start(Arc::new(flow), call, now, &directory);
    let ready = |dial: Option<&str>| Event::VoiceBotReady {
        record: false,
        dial: dial.map(str::to_owned),
    };
    executor.handle(now, ready(Some(COLLEAGUE)), &directory);
    let commands = executor.handle(now, ready(None), &directory);
    assert!(
        !commands
            .iter()
            .any(|command| matches!(command, Command::DialOut { .. })),
        "{commands:?}"
    );
}

#[test]
fn the_backend_is_told_which_dial_ports_are_connected() {
    for (drawn, dial, dial_record) in [
        (&[][..], false, false),
        (&["dial"], true, false),
        (&["dial", "dial_record"], true, true),
    ] {
        let flow = flow_with(drawn, &["carrier"], prepared_number(), &[]);
        let simulation = run(flow, &directory(), &scenario(None, false, json!({})));
        let told = simulation
            .commands
            .iter()
            .find_map(|timed| match timed.command {
                Command::PrepareVoiceBot { dial, .. } => Some(dial),
                _ => None,
            });
        assert_eq!(told, Some(DialPorts { dial, dial_record }));
    }
}

#[test]
fn only_the_bots_number_may_be_named_and_a_flow_no_bot_can_give_one_in_is_warned() {
    let issues = |flow: Arc<Flow>| -> Vec<(Severity, IssueCode)> {
        validate(&flow, &directory())
            .issues
            .iter()
            .map(|issue| (issue.severity, issue.code))
            .filter(|(_, code)| {
                matches!(
                    code,
                    IssueCode::DialToAnotherVariable | IssueCode::NoPreparedNumber
                )
            })
            .collect()
    };
    assert_eq!(issues(flow()), vec![]);
    assert!(validate(&flow(), &directory()).is_publishable());
    let caller = Some(json!({"from": "variable", "name": "caller.number"}));
    assert_eq!(
        issues(flow_with(&["dial"], &["carrier"], caller, &[])),
        vec![(Severity::Error, IssueCode::DialToAnotherVariable)]
    );
    let mut unreachable = (*flow()).clone();
    unreachable
        .edges
        .retain(|edge| edge.port.as_str() != "dial");
    assert_eq!(
        issues(Arc::new(unreachable)),
        vec![(Severity::Warning, IssueCode::NoPreparedNumber)]
    );
}

#[test]
fn a_flow_stored_without_a_number_to_dial_is_written_back_as_it_was() {
    let written = |to: Option<Value>| {
        let flow = flow_with(&["dial"], &["carrier"], to, &[]);
        serde_json::to_value(&*flow).expect("json")["nodes"][4]["block"].clone()
    };
    assert!(written(None).get("to").is_none());
    assert_eq!(written(prepared_number())["to"], prepared_number().unwrap());
}

#[test]
fn an_emergency_number_is_known_however_it_is_written() {
    let plan = plan();
    assert!(plan.is_an_emergency_number("112"));
    assert!(plan.is_an_emergency_number("+112"));
    assert!(plan.is_an_emergency_number("+99112"));
    assert!(plan.is_an_emergency_number("0099112"));
    assert!(plan.is_an_emergency_number("0112"));
    assert!(!plan.is_an_emergency_number("99112"), "a long extension");
    assert!(!plan.is_an_emergency_number("+991125550142"));
    assert!(!plan.is_an_emergency_number("201"));
}

/// Publishing reads "the ringing extension's own mailbox" off the ring blocks, so the phone a bot chose must
/// not change whose it is once the call runs.
#[test]
fn the_phone_a_bot_chose_does_not_become_the_ringing_extension_of_a_later_voicemail() {
    let mut document = serde_json::to_value(&*flow_with(
        &["dial"],
        &["carrier"],
        prepared_number(),
        &["busy", "rejected", "no_route"],
    ))
    .expect("json");
    let place = json!({"x": 0.0, "y": 0.0});
    for (id, block) in [
        (
            "desk",
            json!({"type": "ring_extension", "extension": "201", "timeout_secs": 5}),
        ),
        (
            "message",
            json!({"type": "voicemail", "mailbox": {"of": "ringing_extension"}}),
        ),
    ] {
        document["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": id, "position": place, "block": block}));
    }
    let edges = document["edges"].as_array_mut().unwrap();
    edges[0]["to"] = json!("desk");
    for port in ["no_answer", "busy", "unavailable"] {
        edges.push(json!({"from": "desk", "port": port, "to": "prepare"}));
    }
    edges.push(json!({"from": "out-dial", "port": "no_answer", "to": "message"}));
    let flow: Arc<Flow> = Arc::new(serde_json::from_value(document).expect("flow"));
    let directory = directory()
        .with_mailbox("vm-201", MailboxSettings::default())
        .with_extension_mailbox("201", "vm-201")
        .with_mailbox("vm-202", MailboxSettings::default())
        .with_extension_mailbox("202", "vm-202");
    assert!(validate(&flow, &directory).is_publishable());
    let nobody_answers =
        json!({"phones": {"201": {"state": "available"}, "202": {"state": "available"}}});
    let simulation = run(
        flow,
        &directory,
        &scenario(Some("202"), false, nobody_answers),
    );
    assert_eq!(rung(&simulation), ["201", "202"].map(ExtensionId::from));
    assert!(
        noted(&simulation, "extension 201's own mailbox"),
        "{:#?}",
        simulation.trace
    );
}
