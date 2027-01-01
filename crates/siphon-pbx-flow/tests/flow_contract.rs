//! The flow document as a client outside the editor sees it: the JSON Schema a tool writes flows
//! against (the MCP server, an integration) and the block catalogue that says what each block is. Both
//! are held to the model itself:
//!
//! - every block and flow the model accepts, the schema accepts; a shape the model refuses (an unknown
//!   field, a missing one, a wrong type or value) the schema refuses too;
//! - each block's properties in the schema are exactly the fields the model writes;
//! - the catalogue lists every kind of block once, its port rules give the ports the model gives, it
//!   lists every call variable `model::variable` declares, and the web editor's catalogue agrees with
//!   it through `web/src/flow/catalogue.fixture.json`.
//!
//! The schema is stricter than the model where the validator is (ranges, the characters of a number or
//! a key), so a tool learns those limits before it saves.

// Test code unwraps: a failure here is the test failing, which is what should happen.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::{Value, json};
use siphon_pbx_flow::catalogue::{CALL_VARIABLES, CATALOGUE, PortRule};
use siphon_pbx_flow::model::{Block, BlockKind, Flow, variable};
use siphon_pbx_flow::schema::FLOW_SCHEMA;

/// One of every kind of block, as a client would write it.
fn samples() -> Vec<Value> {
    vec![
        json!({ "type": "inbound", "numbers": ["+15550100", "15550101"], "ranges": [], "catch_all": false }),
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
        json!({ "type": "set_variable", "name": "who", "value": { "from": "variable", "name": "caller.number" } }),
        json!({ "type": "match_variable", "name": "language", "cases": [
            { "port": "dutch", "matcher": { "kind": "equals", "value": "nl" } },
            { "port": "belgian", "matcher": { "kind": "starts_with", "prefix": "+32" } },
            { "port": "gold", "matcher": { "kind": "one_of", "values": ["gold", "silver"] } }
        ] }),
        json!({ "type": "extension_status", "extensions": ["201", "202"], "threshold_percent": 50 }),
        json!({ "type": "divert", "target": { "to": "extension", "extension": "204" },
                "reason": "no_answer", "ring_secs": 25 }),
        json!({ "type": "divert", "target": { "to": "number", "number": "+15550188",
                "trunks": ["carrier", "backup"], "send_as": { "form": "e164" },
                "caller_id": { "from": "caller" } },
                "reason": "unconditional", "ring_secs": 30 }),
        json!({ "type": "announcement", "prompt": "closed" }),
        json!({ "type": "remote_announcement", "endpoint": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b" }),
        json!({ "type": "go_to_flow", "flow": "4d6e1f0a-3b5c-4a7d-8e9f-0a1b2c3d4e5f" }),
        json!({ "type": "ivr_menu", "prompt": "menu", "attempts": 3, "response_timeout_ms": 5000,
                "digit_timeout_ms": 3000, "invalid_prompt": "sorry",
                "options": [ { "port": "sales", "digits": "1" }, { "port": "support", "digits": "*2#" } ] }),
        json!({ "type": "voice_bot", "instructions": "Answer questions about opening hours.",
                "max_secs": 300, "destinations": ["support", "sales"] }),
        json!({ "type": "prepare_voice_bot", "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "max_wait_secs": 10 }),
        // The reserved value for the operator's bot is a bot field the schema and the model both accept.
        json!({ "type": "voice_bot", "bot": "operator", "instructions": "Answer questions.", "max_secs": 120 }),
        json!({ "type": "prepare_voice_bot", "bot": "operator", "max_wait_secs": 10 }),
        // No `bot` and no wait: both fall back, the bot to the organisation's only one and the wait to ten.
        json!({ "type": "prepare_voice_bot" }),
        // A pool in place of a bot, on each of the three blocks that can name one.
        json!({ "type": "voice_bot", "instructions": "Answer.", "max_secs": 120,
                "pool": { "rule": "percentage", "members": [
                    { "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b", "weight": 70, "max_concurrent": 5 },
                    { "bot": "4d6e1f0a-3b5c-4a7d-8e9f-0a1b2c3d4e5f" } ] } }),
        json!({ "type": "prepare_voice_bot", "max_wait_secs": 10,
                "pool": { "rule": "load", "members": [
                    { "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b" }, { "bot": "4d6e1f0a-3b5c-4a7d-8e9f-0a1b2c3d4e5f" } ] } }),
        json!({ "type": "voice_menu", "instructions": "Ask.", "max_secs": 60,
                "options": [ { "port": "sales", "description": "" } ],
                "pool": { "rule": "load", "members": [
                    { "bot": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b" }, { "bot": "4d6e1f0a-3b5c-4a7d-8e9f-0a1b2c3d4e5f" } ] } }),
        json!({ "type": "voice_menu", "instructions": "Ask what the caller is calling about.",
                "max_secs": 60, "destinations": [],
                "options": [ { "port": "sales", "description": "buying something new" },
                             { "port": "support", "description": "" } ] }),
        // Both arms of a pickup's target, because they are two policies rather than a field that may be
        // absent: one takes a named extension's call and the other takes whatever is ringing.
        json!({ "type": "pick_up", "from": { "kind": "any_extension" } }),
        json!({ "type": "pick_up", "from": { "kind": "extension", "extension": "201" } }),
        json!({ "type": "ring_extension", "extension": "204", "timeout_secs": 20 }),
        json!({ "type": "ring_group", "extensions": ["201", "202"], "strategy": "sequential", "timeout_secs": 15 }),
        json!({ "type": "queue", "queue": "sales", "breakout_key": null }),
        json!({ "type": "queue", "queue": "sales", "breakout_key": "0" }),
        json!({ "type": "dial_out", "trunks": ["carrier"], "number": { "form": "e164" },
                "caller_id": { "from": "trunk" }, "ring_secs": 45 }),
        json!({ "type": "dial_out", "trunks": ["carrier", "backup"],
                "number": { "form": "digits", "strip_prefix": "0", "prepend": "+99" },
                "caller_id": { "from": "fixed", "number": "+15550100" }, "ring_secs": 30 }),
        // Every outbound trunk instead of a list, as the default outbound flow is written.
        json!({ "type": "dial_out", "trunks": [], "every_outbound_trunk": true,
                "number": { "form": "e164" }, "caller_id": { "from": "trunk" }, "ring_secs": 30 }),
        // The trunk the call came in on first, presenting the number the caller dialled.
        json!({ "type": "dial_out", "trunks": [], "every_outbound_trunk": true, "inbound_trunk_first": true,
                "number": { "form": "e164" }, "caller_id": { "from": "called_number" }, "ring_secs": 30 }),
        // To a WhatsApp user, from a bound business number: no trunk, the number in E.164.
        json!({ "type": "dial_out", "trunks": [], "whatsapp": { "business_number": "+15550100123" },
                "number": { "form": "e164" }, "caller_id": { "from": "trunk" }, "ring_secs": 30 }),
        // To the number a voice bot answered a Prepare bot block with, not the one dialled.
        json!({ "type": "dial_out", "trunks": ["carrier"],
                "to": { "from": "variable", "name": "prepared.number" },
                "number": { "form": "e164" }, "caller_id": { "from": "trunk" }, "ring_secs": 30 }),
        json!({ "type": "transcribe" }),
        json!({ "type": "transcribe", "summarise": true }),
        json!({ "type": "listen" }),
        json!({ "type": "listen", "bot": "assistant", "direction": "caller", "channels": "mono",
                "sample_rate": 8000 }),
        json!({ "type": "translate", "caller_language": "en",
                "callee_language": { "kind": "answering_user", "fallback": "nl" } }),
        json!({ "type": "translate", "caller_language": "en-GB",
                "callee_language": { "kind": "fixed", "language": "zh-Hant" } }),
        json!({ "type": "record_call", "max_secs": 3600 }),
        json!({ "type": "record_call", "announcement": "notice", "max_secs": 600 }),
        json!({ "type": "voicemail", "mailbox": "general" }),
        json!({ "type": "voicemail", "mailbox": { "of": "ringing_extension" } }),
        json!({ "type": "reject", "cause": "not_allowed" }),
        json!({ "type": "reject", "cause": "busy" }),
        json!({ "type": "reject", "cause": "unknown_number" }),
        json!({ "type": "hang_up" }),
    ]
}

fn schema() -> Value {
    serde_json::from_str(FLOW_SCHEMA).expect("the flow schema is JSON")
}

fn block_schema() -> Value {
    json!({ "$ref": "#/$defs/Block" })
}

/// The keywords the schema may use: the ones `check` knows how to apply, plus the few that constrain
/// nothing and so have nothing to apply.
///
/// The point of this list is that a *constraint* in the schema cannot go unchecked — a `minimum` nobody
/// applied would let the schema promise something the model does not hold. An annotation is a different
/// thing: `description`, `title` and `default` describe a field for whoever reads the schema and forbid
/// no value, so there is no check for them to be missing. They are listed here rather than checked.
const KEYWORDS: &[&str] = &[
    "$schema",
    "$id",
    "$ref",
    "$defs",
    "title",
    "description",
    "default",
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "const",
    "minimum",
    "maximum",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "pattern",
    "oneOf",
];

/// The schema a `$ref` to `#/$defs/<name>` names, or the schema itself.
fn resolve<'a>(root: &'a Value, schema: &'a Value) -> &'a Value {
    match schema.get("$ref").and_then(Value::as_str) {
        Some(reference) => {
            let name = reference.strip_prefix("#/$defs/").unwrap_or_else(|| {
                panic!("only local definitions are referenced, not {reference}")
            });
            let definition = &root["$defs"][name];
            assert!(definition.is_object(), "{reference} is not defined");
            definition
        }
        None => schema,
    }
}

fn has_type(value: &Value, kind: &str) -> bool {
    match kind {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        other => panic!("{other} is not a JSON Schema type"),
    }
}

/// Whether `text` matches `pattern`. The schema's patterns are few; each is checked by hand here, and a
/// pattern this does not know fails the test rather than passing unchecked.
fn pattern_holds(pattern: &str, text: &str) -> bool {
    let key = |byte: u8| byte.is_ascii_digit() || byte == b'*' || byte == b'#';
    match pattern {
        "^\\+?[0-9]{1,32}$" => {
            let digits = text.strip_prefix('+').unwrap_or(text);
            (1..=32).contains(&digits.len()) && digits.bytes().all(|byte| byte.is_ascii_digit())
        }
        "^[0-9*#]+$" => !text.is_empty() && text.bytes().all(key),
        "^[0-9*#]$" => text.len() == 1 && text.bytes().all(key),
        "^[A-Za-z0-9_.-]{1,64}$" => {
            (1..=64).contains(&text.len())
                && text.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'.' || byte == b'-'
                })
        }
        // A transfer destination's name, as `transfer_destinations::check_name` holds it.
        "^[a-z0-9][a-z0-9_-]{0,63}$" => {
            (1..=64).contains(&text.len())
                && text
                    .bytes()
                    .next()
                    .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
                && text.bytes().all(|byte| {
                    byte.is_ascii_lowercase()
                        || byte.is_ascii_digit()
                        || byte == b'_'
                        || byte == b'-'
                })
        }
        // A language tag, as `ids::LanguageTag::parse` holds it.
        "^[A-Za-z]{2,3}(-[A-Za-z]{4})?(-([A-Za-z]{2}|[0-9]{3}))?$" => {
            siphon_pbx_flow::ids::LanguageTag::parse(text).is_ok()
        }
        other => panic!("this test has no check for the pattern {other}"),
    }
}

/// Apply `schema` to `value`, for the keywords in [`KEYWORDS`]. The reason when it does not hold.
fn check(root: &Value, schema: &Value, value: &Value, at: &str) -> Result<(), String> {
    let schema = resolve(root, schema);
    let keywords = schema
        .as_object()
        .unwrap_or_else(|| panic!("{at}: a schema is an object"));
    for keyword in keywords.keys() {
        assert!(
            KEYWORDS.contains(&keyword.as_str()),
            "{at}: this test does not apply the keyword {keyword}"
        );
    }
    if let Some(expected) = schema.get("const")
        && value != expected
    {
        return Err(format!("{at}: {value} is not {expected}"));
    }
    if let Some(options) = schema.get("enum").and_then(Value::as_array)
        && !options.contains(value)
    {
        return Err(format!("{at}: {value} is not one of {options:?}"));
    }
    if let Some(kind) = schema.get("type") {
        let kinds: Vec<&str> = match kind {
            Value::String(one) => vec![one.as_str()],
            Value::Array(many) => many.iter().filter_map(Value::as_str).collect(),
            other => panic!("{at}: type is {other}"),
        };
        if !kinds.iter().any(|kind| has_type(value, kind)) {
            return Err(format!("{at}: {value} is not {kinds:?}"));
        }
    }
    if let Some(options) = schema.get("oneOf").and_then(Value::as_array) {
        let holding = options
            .iter()
            .filter(|option| check(root, option, value, at).is_ok())
            .count();
        if holding != 1 {
            return Err(format!(
                "{at}: {value} matches {holding} of the oneOf options"
            ));
        }
    }
    match value {
        Value::Object(object) => {
            let properties = schema.get("properties").and_then(Value::as_object);
            for name in schema
                .get("required")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
            {
                if !object.contains_key(name) {
                    return Err(format!("{at}: {name} is missing"));
                }
            }
            for (name, item) in object {
                match properties.and_then(|properties| properties.get(name)) {
                    Some(property) => check(root, property, item, &format!("{at}.{name}"))?,
                    None if schema.get("additionalProperties") == Some(&Value::Bool(false)) => {
                        return Err(format!("{at}: {name} is not allowed"));
                    }
                    None => {}
                }
            }
        }
        Value::Array(items) => {
            if let Some(minimum) = schema.get("minItems").and_then(Value::as_u64)
                && (items.len() as u64) < minimum
            {
                return Err(format!("{at}: fewer than {minimum} items"));
            }
            if let Some(maximum) = schema.get("maxItems").and_then(Value::as_u64)
                && (items.len() as u64) > maximum
            {
                return Err(format!("{at}: more than {maximum} items"));
            }
            if let Some(item) = schema.get("items") {
                for (index, element) in items.iter().enumerate() {
                    check(root, item, element, &format!("{at}[{index}]"))?;
                }
            }
        }
        Value::String(text) => {
            let length = text.chars().count() as u64;
            if let Some(minimum) = schema.get("minLength").and_then(Value::as_u64)
                && length < minimum
            {
                return Err(format!("{at}: shorter than {minimum}"));
            }
            if let Some(maximum) = schema.get("maxLength").and_then(Value::as_u64)
                && length > maximum
            {
                return Err(format!("{at}: longer than {maximum}"));
            }
            if let Some(pattern) = schema.get("pattern").and_then(Value::as_str)
                && !pattern_holds(pattern, text)
            {
                return Err(format!("{at}: {text:?} does not match {pattern}"));
            }
        }
        Value::Number(number) => {
            let number = number.as_f64().expect("a JSON number");
            if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64)
                && number < minimum
            {
                return Err(format!("{at}: below {minimum}"));
            }
            if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64)
                && number > maximum
            {
                return Err(format!("{at}: above {maximum}"));
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
    Ok(())
}

#[test]
fn every_block_and_flow_the_model_accepts_the_schema_accepts() {
    let root = schema();
    assert_eq!(
        root["$schema"], "https://json-schema.org/draft/2020-12/schema",
        "the schema says which draft it follows"
    );
    for sample in samples() {
        serde_json::from_value::<Block>(sample.clone())
            .unwrap_or_else(|error| panic!("the model refuses {sample}: {error}"));
        check(&root, &block_schema(), &sample, "block")
            .unwrap_or_else(|error| panic!("the schema refuses {sample}: {error}"));
    }
    let flow = json!({
        "name": "Main line",
        "nodes": [
            { "id": "in", "position": { "x": 16.5, "y": 250 }, "label": "Main number",
              "block": { "type": "inbound", "numbers": ["+15550100"] } },
            { "id": "bye", "block": { "type": "hang_up" } }
        ],
        "edges": [ { "from": "in", "port": "next", "to": "bye" } ]
    });
    serde_json::from_value::<Flow>(flow.clone()).expect("the model accepts the flow");
    check(&root, &root, &flow, "flow").expect("the schema accepts the flow");
    // Edges may be left out, as the model allows.
    let lone =
        json!({ "name": "Lone", "nodes": [ { "id": "bye", "block": { "type": "hang_up" } } ] });
    serde_json::from_value::<Flow>(lone.clone()).expect("the model accepts a flow without edges");
    check(&root, &root, &lone, "flow").expect("the schema accepts a flow without edges");
}

#[test]
fn a_shape_the_model_refuses_the_schema_refuses_too() {
    let root = schema();
    for refused in [
        json!({ "type": "ring_extension", "extension": "204", "timeout_sec": 20 }),
        json!({ "type": "ring_extension", "extension": "204" }),
        json!({ "type": "teleport" }),
        json!({ "type": "ring_group", "extensions": ["201"], "strategy": "random", "timeout_secs": 20 }),
        json!({ "type": "ivr_menu", "prompt": "menu", "attempts": "3", "response_timeout_ms": 5000,
                "digit_timeout_ms": 3000, "options": [] }),
        json!({ "type": "set_variable", "name": "x", "value": { "from": "somewhere", "value": "y" } }),
        json!({ "type": "match_variable", "name": "x", "cases": [ { "port": "a", "matcher": { "kind": "equals" } } ] }),
        json!({ "type": "extension_status", "extensions": "201", "threshold_percent": 50 }),
        json!({ "type": "voicemail" }),
        // A translate step names both languages, and the callee's is one of two shapes, never a mix.
        json!({ "type": "translate", "caller_language": "english",
                "callee_language": { "kind": "fixed", "language": "nl" } }),
        json!({ "type": "translate", "caller_language": "en",
                "callee_language": { "kind": "answering_user" } }),
        json!({ "type": "translate", "caller_language": "en",
                "callee_language": { "kind": "fixed", "language": "nl", "fallback": "de" } }),
        json!({ "type": "translate", "caller_language": "en" }),
        // A listener's settings are closed sets and a rate the engine takes.
        json!({ "type": "listen", "direction": "everyone" }),
        json!({ "type": "listen", "channels": "surround" }),
        // A divert names one destination, never a mix of the two, and neither shape may be half written.
        json!({ "type": "divert", "target": { "to": "extension", "extension": "204",
                "number": "+15550188" }, "reason": "no_answer", "ring_secs": 25 }),
        json!({ "type": "divert", "target": { "to": "number", "number": "+15550188" },
                "reason": "no_answer", "ring_secs": 25 }),
        json!({ "type": "divert", "target": { "to": "extension", "extension": "204" },
                "reason": "always", "ring_secs": 25 }),
        json!({ "type": "voicemail", "mailbox": { "of": "the_caller" } }),
        json!({ "type": "voicemail", "mailbox": { "of": "ringing_extension", "mailbox": "general" } }),
        // A block of numbers has both ends and nothing else. Half a block is the shape a client writing
        // one by hand gets wrong, and it must not read as a block from one number to itself.
        json!({ "type": "inbound", "numbers": [], "ranges": [ { "from": "+15550140" } ] }),
        json!({ "type": "inbound", "numbers": [],
                "ranges": [ { "from": "+15550140", "to": "+15550149", "step": 2 } ] }),
    ] {
        assert!(
            serde_json::from_value::<Block>(refused.clone()).is_err(),
            "the model accepts {refused}"
        );
        assert!(
            check(&root, &block_schema(), &refused, "block").is_err(),
            "the schema accepts {refused}"
        );
    }
    for refused in [
        json!({ "name": "Main line", "nodes": [], "extra": true }),
        json!({ "nodes": [] }),
        json!({ "name": "Main line", "nodes": [], "edges": [ { "from": "in", "port": "next" } ] }),
        json!({ "name": "Main line", "nodes": [ { "id": "bye", "block": { "type": "hang_up" }, "colour": "red" } ] }),
    ] {
        assert!(
            serde_json::from_value::<Flow>(refused.clone()).is_err(),
            "the model accepts {refused}"
        );
        assert!(
            check(&root, &root, &refused, "flow").is_err(),
            "the schema accepts {refused}"
        );
    }
}

#[test]
fn the_schema_holds_the_limits_the_validator_holds() {
    let root = schema();
    for refused in [
        json!({ "type": "inbound", "numbers": ["+1555abc"], "ranges": [], "catch_all": false }),
        json!({ "type": "inbound", "numbers": [], "catch_all": false,
                "ranges": [ { "from": "+1555abc0", "to": "+15550149" } ] }),
        json!({ "type": "extension_status", "extensions": ["201"], "threshold_percent": 100 }),
        json!({ "type": "ivr_menu", "prompt": "menu", "attempts": 0, "response_timeout_ms": 5000,
                "digit_timeout_ms": 3000, "invalid_prompt": null, "options": [] }),
        json!({ "type": "ivr_menu", "prompt": "menu", "attempts": 3, "response_timeout_ms": 60001,
                "digit_timeout_ms": 3000, "invalid_prompt": null, "options": [] }),
        json!({ "type": "ivr_menu", "prompt": "menu", "attempts": 3, "response_timeout_ms": 5000,
                "digit_timeout_ms": 3000, "invalid_prompt": null,
                "options": [ { "port": "sales", "digits": "1a" } ] }),
        json!({ "type": "ring_extension", "extension": "204", "timeout_secs": 601 }),
        json!({ "type": "divert", "target": { "to": "extension", "extension": "204" },
                "reason": "no_answer", "ring_secs": 601 }),
        json!({ "type": "divert", "target": { "to": "number", "number": "+1555abc",
                "trunks": ["carrier"], "send_as": { "form": "e164" },
                "caller_id": { "from": "caller" } },
                "reason": "no_answer", "ring_secs": 25 }),
        json!({ "type": "ring_group", "extensions": ["201"], "strategy": "all", "timeout_secs": 0 }),
        json!({ "type": "queue", "queue": "sales", "breakout_key": "x" }),
        // The rates the engine takes are 8000 to 48000.
        json!({ "type": "listen", "sample_rate": 7000 }),
        json!({ "type": "listen", "sample_rate": 96000 }),
        json!({ "type": "set_variable", "name": "has space", "value": { "from": "static", "value": "y" } }),
        json!({ "type": "dial_out", "trunks": [], "every_outbound_trunk": "yes",
                "number": { "form": "e164" }, "caller_id": { "from": "trunk" }, "ring_secs": 30 }),
        // A WhatsApp route names a business number and nothing else.
        json!({ "type": "dial_out", "trunks": [], "whatsapp": {},
                "number": { "form": "e164" }, "caller_id": { "from": "trunk" }, "ring_secs": 30 }),
        json!({ "type": "dial_out", "trunks": [], "whatsapp": { "business_number": "+15550100123", "password": "x" },
                "number": { "form": "e164" }, "caller_id": { "from": "trunk" }, "ring_secs": 30 }),
        // A number comes from a variable, never written into the block.
        json!({ "type": "dial_out", "trunks": ["carrier"], "to": { "from": "static", "value": "+15550142" },
                "number": { "form": "e164" }, "caller_id": { "from": "trunk" }, "ring_secs": 30 }),
    ] {
        assert!(
            check(&root, &block_schema(), &refused, "block").is_err(),
            "the schema accepts {refused}"
        );
    }
}

#[test]
fn each_blocks_properties_in_the_schema_are_the_fields_the_model_writes() {
    let root = schema();
    let options = root["$defs"]["Block"]["oneOf"]
        .as_array()
        .expect("a block is one of its kinds");
    // A field the model writes only when it is set (`DialOut::every_outbound_trunk`) is missing from the
    // samples that leave it unset, so a block's fields are the union over its samples: every field any
    // sample writes is in the schema, and every field in the schema is written by some sample.
    let mut written_by_tag: std::collections::BTreeMap<String, BTreeSet<String>> =
        std::collections::BTreeMap::new();
    for sample in samples() {
        let block: Block = serde_json::from_value(sample).expect("sample");
        let written = serde_json::to_value(&block).expect("serialize");
        let tag = written["type"].as_str().expect("a type tag").to_owned();
        written_by_tag
            .entry(tag)
            .or_default()
            .extend(written.as_object().expect("an object").keys().cloned());
    }
    let mut tags = BTreeSet::new();
    for (tag, in_model) in written_by_tag {
        let definition = options
            .iter()
            .map(|option| resolve(&root, option))
            .find(|definition| definition["properties"]["type"]["const"] == tag.as_str())
            .unwrap_or_else(|| panic!("the schema has no definition for {tag}"));
        let in_schema: BTreeSet<String> = definition["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .cloned()
            .collect();
        assert_eq!(in_schema, in_model, "{tag}");
        tags.insert(tag);
    }
    let every_kind: BTreeSet<String> = BlockKind::ALL
        .iter()
        .map(|kind| kind.as_str().to_owned())
        .collect();
    assert_eq!(tags, every_kind, "the samples cover every kind of block");
    assert_eq!(options.len(), BlockKind::ALL.len());
}

/// The ports a catalogue rule gives a block written as JSON.
fn ports_by_rule(rule: &PortRule, block: &Value) -> Vec<String> {
    let named = |names: &[&str]| {
        names
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>()
    };
    match rule {
        PortRule::Fixed { ports } => named(ports),
        PortRule::PerEntry { field, then } => block[*field]
            .as_array()
            .expect("entries")
            .iter()
            .map(|entry| entry["port"].as_str().expect("an entry's port").to_owned())
            .chain(named(then))
            .collect(),
        PortRule::Optional { ports, port, field } => named(ports)
            .into_iter()
            .chain((!block[*field].is_null()).then(|| (*port).to_owned()))
            .collect(),
    }
}

#[test]
fn the_catalogue_lists_every_block_once_with_the_ports_the_model_gives() {
    let kinds: Vec<BlockKind> = CATALOGUE.iter().map(|info| info.kind).collect();
    assert_eq!(kinds, BlockKind::ALL.to_vec());
    for info in &CATALOGUE {
        assert!(!info.name.is_empty() && !info.description.is_empty());
    }
    for sample in samples() {
        let block: Block = serde_json::from_value(sample.clone()).expect("sample");
        let info = CATALOGUE
            .iter()
            .find(|info| info.kind == block.kind())
            .expect("catalogued");
        let from_model: Vec<String> = block
            .ports()
            .iter()
            .map(|port| port.as_str().to_owned())
            .collect();
        assert_eq!(ports_by_rule(&info.ports, &sample), from_model, "{sample}");
    }
}

/// The names `model::variable` declares, read from its source: Rust cannot list a module's constants,
/// and a built-in variable declared there must fail the test until the catalogue lists it. A
/// declaration this does not know how to read fails the test rather than being skipped.
fn declared_variables() -> Vec<String> {
    let source = include_str!("../src/model.rs");
    let (_, module) = source
        .split_once("pub mod variable {")
        .expect("model.rs declares the variable module");
    let (module, _) = module.split_once("\n}").expect("the variable module ends");
    module
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with("pub const "))
        .filter(|line| !line.starts_with("pub const RESERVED_PREFIXES:"))
        .map(|line| {
            line.split_once(": &str = \"")
                .and_then(|(_, rest)| rest.strip_suffix("\";"))
                .unwrap_or_else(|| panic!("this test cannot read the declaration {line}"))
                .to_owned()
        })
        .collect()
}

#[test]
fn the_catalogue_lists_every_built_in_call_variable_once() {
    let declared = declared_variables();
    for name in [
        variable::CALLER_NUMBER,
        variable::CALLER_NAME,
        variable::DIALLED_NUMBER,
    ] {
        assert!(
            declared.iter().any(|candidate| candidate == name),
            "the declaration of {name} is read"
        );
    }
    let listed: Vec<&str> = CALL_VARIABLES.iter().map(|entry| entry.name).collect();
    for name in &declared {
        assert_eq!(
            listed
                .iter()
                .filter(|candidate| **candidate == name)
                .count(),
            1,
            "the catalogue lists {name} once"
        );
    }
    assert_eq!(
        listed.len(),
        declared.len(),
        "the catalogue lists no others"
    );
    for entry in &CALL_VARIABLES {
        assert!(!entry.description.is_empty(), "{} is described", entry.name);
        assert!(
            variable::RESERVED_PREFIXES
                .iter()
                .any(|prefix| entry.name.starts_with(prefix)),
            "{} is under a prefix a flow cannot set",
            entry.name
        );
    }
}

#[test]
fn the_web_editors_catalogue_fixture_matches_the_catalogue() {
    let catalogue = json!({
        "blocks": serde_json::to_value(CATALOGUE).expect("serialize the blocks"),
        "variables": serde_json::to_value(CALL_VARIABLES).expect("serialize the variables"),
    });
    let expected = format!(
        "{}\n",
        serde_json::to_string_pretty(&catalogue).expect("json")
    );
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../web/src/flow/catalogue.fixture.json");
    if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
        std::fs::write(&path, &expected).expect("write fixture");
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "{} is out of date; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1 cargo test -p siphon-pbx-flow --test flow_contract",
        path.display()
    );
}
