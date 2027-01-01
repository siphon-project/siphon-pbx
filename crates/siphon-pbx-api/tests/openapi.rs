//! The OpenAPI document's own checks that need no database: the validator refuses what it should, and the
//! document uses nothing the validator does not check. The checks against real answers are in `api.rs`.

#![allow(clippy::expect_used, clippy::unwrap_used)]

mod openapi_support;

use serde_json::{Value, json};

use openapi_support::{document, operations, resolve, unsupported_keywords, validate};

/// A document with one schema, for the validator's own tests.
fn with_schema(schema: Value) -> (Value, Value) {
    (json!({ "components": { "schemas": {} } }), schema)
}

#[test]
fn the_document_uses_no_keyword_the_validator_does_not_check() {
    assert_eq!(unsupported_keywords(&document()), Vec::<String>::new());
    // The positive control: a keyword the validator skips is found where it hides.
    let mut planted = document();
    planted["components"]["schemas"]["Error"]["properties"]["error"]["properties"]["code"]["minLength"] =
        json!(1);
    let found = unsupported_keywords(&planted);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("minLength"), "{found:?}");
}

#[test]
fn a_number_outside_its_minimum_or_maximum_is_refused_and_one_on_either_bound_passes() {
    let (document, schema) = with_schema(json!({
        "type": ["integer", "null"],
        "minimum": 1,
        "maximum": 100000
    }));
    for refused in [json!(0), json!(-3), json!(100_001)] {
        assert!(
            validate(&document, &schema, &refused).is_err(),
            "{refused} should be refused"
        );
    }
    // The positive control: both bounds are inclusive, and null is not a number the bounds speak to.
    for passed in [json!(1), json!(100_000), json!(42), Value::Null] {
        assert_eq!(validate(&document, &schema, &passed), Ok(()), "{passed}");
    }
}

#[test]
fn every_reference_in_the_document_points_at_something() {
    fn walk(document: &Value, value: &Value, found: &mut usize) {
        match value {
            Value::Object(object) => {
                if let Some(Value::String(reference)) = object.get("$ref") {
                    resolve(document, reference);
                    *found += 1;
                }
                for inner in object.values() {
                    walk(document, inner, found);
                }
            }
            Value::Array(items) => {
                for inner in items {
                    walk(document, inner, found);
                }
            }
            _ => {}
        }
    }
    let document = document();
    let mut found = 0;
    walk(&document, &document, &mut found);
    assert!(found > 200, "{found} references");
}

#[test]
fn every_operation_answers_the_refusals_every_token_route_can_give() {
    let document = document();
    let mut counted = 0;
    for (method, path, operation) in operations(&document) {
        for status in ["401", "403", "503"] {
            assert!(
                operation["responses"].get(status).is_some(),
                "{method} {path} has no {status}"
            );
        }
        assert_eq!(
            operation["security"].as_array().map(Vec::len),
            Some(1),
            "{method} {path}"
        );
        counted += 1;
    }
    // 105 an operator token reaches (three the device credentials of an extension, one the ICE servers of an extension, three of them the caps on translated calls, one the call detail records,
    // five the prompts, two placing a call and reading it back, one amending the default flow, two making and amending the flow placed calls run, one the arnacon endpoint, one the status of the queues, two the agents of a queue), and the twenty organisation operations a program places a call, asks for a web-call
    // token, reads one back, switches a live call's translation on and off, pulls its call detail records,
    // manages its prompts, reads and sets its transfer settings, reads the status of its queues, reads its live calls, reads the history of one call, follows its call events, lists every queue's agents and logs the agents of its queues in and out with.
    assert_eq!(counted, 131);
}

#[test]
fn the_validator_refuses_a_body_that_is_not_what_the_schema_says() {
    let (document, _) = with_schema(json!({}));
    let schema = json!({
        "type": "object",
        "properties": {
            "name": { "type": "string" },
            "kind": { "type": "string", "enum": ["a", "b"] },
            "at": { "type": "string", "format": "date-time" },
            "id": { "type": "string", "format": "uuid" },
            "count": { "type": "integer" },
            "maybe": { "type": ["string", "null"] },
            "tags": { "type": "array", "items": { "type": "string" } },
            "either": { "oneOf": [{ "type": "null" }, { "type": "object", "properties": { "x": { "type": "boolean" } }, "required": ["x"], "additionalProperties": false }] },
            "map": { "type": "object", "additionalProperties": { "type": "integer" } }
        },
        "required": ["name"],
        "additionalProperties": false
    });
    let good = json!({
        "name": "n", "kind": "a", "at": "2026-11-20T09:00:00Z", "id": "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b",
        "count": 3, "maybe": null, "tags": ["x"], "either": { "x": true }, "map": { "k": 1 }
    });
    // The control: the good body passes, so each refusal below is about its one change.
    assert_eq!(validate(&document, &schema, &good), Ok(()));
    let changes: [(&str, Value); 13] = [
        ("name", json!(1)),
        ("kind", json!("c")),
        ("at", json!("yesterday")),
        ("id", json!("not-a-uuid")),
        ("count", json!(1.5)),
        ("maybe", json!(1)),
        ("tags", json!(["x", 2])),
        ("either", json!({ "x": "no" })),
        ("either", json!({})),
        ("map", json!({ "k": "v" })),
        ("surprise", json!(true)),
        ("tags", json!("x")),
        ("count", json!("3")),
    ];
    for (field, value) in changes {
        let mut body = good.clone();
        body[field] = value.clone();
        assert!(
            validate(&document, &schema, &body).is_err(),
            "{field} = {value} was accepted"
        );
    }
    let mut without = good.clone();
    without.as_object_mut().unwrap().remove("name");
    assert!(validate(&document, &schema, &without).is_err());
    assert!(validate(&document, &schema, &json!([])).is_err());
    // A oneOf that two branches fit is refused: exactly one is the rule.
    let both = json!({ "oneOf": [{ "type": "string" }, { "type": "string" }] });
    assert!(validate(&document, &both, &json!("x")).is_err());
}

#[test]
fn the_validator_follows_references_into_the_document() {
    let document = json!({ "components": { "schemas": { "Thing": { "type": "object", "properties": { "n": { "type": "integer" } }, "required": ["n"] } } } });
    let schema = json!({ "type": "array", "items": { "$ref": "#/components/schemas/Thing" } });
    assert_eq!(validate(&document, &schema, &json!([{ "n": 1 }])), Ok(()));
    assert!(validate(&document, &schema, &json!([{ "n": "1" }])).is_err());
    assert!(validate(&document, &schema, &json!([{}])).is_err());
}
