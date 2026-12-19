//! The editor draws a block's ports itself, while it is being edited, so the web UI carries its own
//! copy of the port rules (web/src/flow/model.ts). This test pins both sides to one fixture:
//! it checks that `web/src/flow/ports.fixture.json` is exactly what the Rust model says, and the
//! web UI's tests check its copy against the same file. Change a port rule and this fails until the
//! fixture is regenerated with SIPHON_PBX_WRITE_FIXTURES=1, which then fails the web tests until
//! model.ts agrees.

// Test code unwraps: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::path::PathBuf;

use serde_json::{Value, json};
use siphon_pbx_flow::model::Block;

fn samples() -> Vec<Value> {
    vec![
        json!({ "type": "inbound", "numbers": ["+15550100"], "ranges": [], "catch_all": false }),
        // A flow that claims only a block of numbers and every other number: the editor draws the same
        // one port for it, and the web's copy of the model has to take the payload either way.
        json!({ "type": "inbound", "numbers": [],
                "ranges": [ { "from": "+15550140", "to": "+15550149" } ], "catch_all": true }),
        json!({ "type": "outbound" }),
        json!({ "type": "destination" }),
        json!({ "type": "time_schedule", "schedule": "office" }),
        json!({ "type": "override", "toggle": "night" }),
        json!({ "type": "set_override", "toggle": "night", "state": "on" }),
        // A flip, so the one state whose outcome depends on what the toggle already is has a sample of
        // its own rather than riding on `on`.
        json!({ "type": "set_override", "toggle": "night", "state": "flip" }),
        json!({ "type": "set_call_handling", "change": { "kind": "do_not_disturb", "state": "flip" } }),
        json!({ "type": "set_call_handling",
                "change": { "kind": "forward", "when": "no_answer", "target": "201" } }),
        json!({ "type": "set_call_handling", "change": { "kind": "cancel_forward", "when": "all" } }),
        json!({ "type": "set_variable", "name": "language", "value": { "from": "static", "value": "nl" } }),
        json!({ "type": "match_variable", "name": "language", "cases": [
            { "port": "dutch", "matcher": { "kind": "equals", "value": "nl" } },
            { "port": "belgian", "matcher": { "kind": "starts_with", "prefix": "+32" } }
        ] }),
        json!({ "type": "match_variable", "name": "caller.number", "cases": [] }),
        json!({ "type": "extension_status", "extensions": ["201", "202"], "threshold_percent": 50 }),
        json!({ "type": "divert", "target": { "to": "extension", "extension": "204" },
                "reason": "no_answer", "ring_secs": 25 }),
        json!({ "type": "divert", "target": { "to": "number", "number": "+15550188",
                "trunks": ["carrier"], "send_as": { "form": "e164" },
                "caller_id": { "from": "caller" } },
                "reason": "unconditional", "ring_secs": 30 }),
        json!({ "type": "announcement", "prompt": "closed" }),
        json!({ "type": "remote_announcement", "endpoint": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b" }),
        json!({ "type": "go_to_flow", "flow": "4d6e1f0a-3b5c-4a7d-8e9f-0a1b2c3d4e5f" }),
        json!({ "type": "ivr_menu", "prompt": "menu", "attempts": 3, "response_timeout_ms": 5000,
                "digit_timeout_ms": 3000, "invalid_prompt": null,
                "options": [ { "port": "sales", "digits": "1" }, { "port": "support", "digits": "2" } ] }),
        json!({ "type": "voice_bot", "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
                "instructions": "Answer questions about opening hours.", "max_secs": 300 }),
        // A voice block with no `bot` key at all: a version published before a flow could say which bot,
        // which the editor's copy of the model has to keep taking.
        json!({ "type": "voice_bot", "instructions": "Answer questions about opening hours.",
                "max_secs": 300 }),
        // Narrowed to some of the organisation's transfer destinations, which changes no port.
        json!({ "type": "voice_bot", "instructions": "Answer questions about opening hours.",
                "max_secs": 300, "destinations": ["support"] }),
        json!({ "type": "prepare_voice_bot", "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "max_wait_secs": 10 }),
        // No `bot` and no wait: both fall back, the bot to the organisation's only one and the wait to ten.
        json!({ "type": "prepare_voice_bot" }),
        json!({ "type": "voice_menu", "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
                "instructions": "Ask what the caller is calling about.",
                "max_secs": 120,
                "options": [ { "port": "sales", "description": "buying something new" },
                             { "port": "support", "description": "" } ] }),
        // A menu with no option left, so the editor and the model agree that what is left is the two
        // ports the block owns — the shape an author passes through while deleting the last one.
        json!({ "type": "voice_menu", "instructions": "Ask.", "max_secs": 60, "options": [] }),
        // Both arms of a pickup's target. The editor draws the same two ports for either, so the point
        // of having both is the payload: the web's copy of the model has to take a target that names an
        // extension and one that names nobody.
        json!({ "type": "pick_up", "from": { "kind": "any_extension" } }),
        json!({ "type": "pick_up", "from": { "kind": "extension", "extension": "201" } }),
        json!({ "type": "ring_extension", "extension": "204", "timeout_secs": 20 }),
        json!({ "type": "ring_group", "extensions": ["201", "202"], "strategy": "sequential", "timeout_secs": 15 }),
        json!({ "type": "queue", "queue": "sales", "breakout_key": null }),
        json!({ "type": "queue", "queue": "sales", "breakout_key": "0" }),
        json!({ "type": "dial_out", "trunks": ["carrier"], "number": { "form": "e164" },
                "caller_id": { "from": "trunk" }, "ring_secs": 45 }),
        json!({ "type": "transcribe", "summarise": false }),
        json!({ "type": "listen", "bot": "assistant", "direction": "both", "channels": "stereo",
                "sample_rate": 16000 }),
        json!({ "type": "listen", "bot": null, "direction": "callee", "channels": "mono",
                "sample_rate": 48000 }),
        // Both shapes of the callee's language: the editor draws the same two ports for either, so the
        // point of having both is the payload the web's copy of the model has to take.
        json!({ "type": "translate", "caller_language": "en",
                "callee_language": { "kind": "answering_user", "fallback": "nl" } }),
        json!({ "type": "translate", "caller_language": "en-GB",
                "callee_language": { "kind": "fixed", "language": "zh-Hant" } }),
        json!({ "type": "record_call", "announcement": null, "max_secs": 3600 }),
        json!({ "type": "voicemail", "mailbox": "general" }),
        json!({ "type": "voicemail", "mailbox": { "of": "ringing_extension" } }),
        json!({ "type": "reject", "cause": "not_allowed" }),
        json!({ "type": "hang_up" }),
    ]
}

fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/src/flow/ports.fixture.json")
}

#[test]
fn the_web_editors_port_fixture_matches_the_model() {
    let entries: Vec<Value> = samples()
        .into_iter()
        .map(|sample| {
            let block: Block = serde_json::from_value(sample).expect("sample block");
            let ports: Vec<String> = block
                .ports()
                .iter()
                .map(|port| port.as_str().to_owned())
                .collect();
            json!({ "block": serde_json::to_value(&block).expect("serialize"), "ports": ports })
        })
        .collect();
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&Value::Array(entries)).expect("json")
    );
    let path = fixture_path();
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "{} is out of date; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1 cargo test -p siphon-pbx-flow --test editor_contract",
        path.display()
    );
}
