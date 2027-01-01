//! A small JSON Schema validator for exactly the subset `openapi/api.json` uses, and the readers a test
//! needs to look an operation's response up in that document.
//!
//! There is no JSON Schema crate in the tree and none may be added, so this is written against the document.
//! The contract that keeps it honest: **a keyword the validator does not check is a keyword the document may
//! not use** (`unsupported_keywords` finds them), so a schema cannot pass because the validator skipped part
//! of it. Supported: `type` (a name or a list of names, `null` included), `properties`, `required`,
//! `additionalProperties` (`false` or a schema), `enum`, `items`, `oneOf` (exactly one branch must match),
//! `$ref` (to `#/components/...`), `format` (`date-time`, `uuid`) and `minimum` / `maximum` (inclusive, on a
//! number). `description`, `title`, `example`,
//! `examples` and `deprecated` are annotations and are ignored on purpose.
#![allow(dead_code, clippy::expect_used, clippy::unwrap_used)]

use std::collections::BTreeSet;

use serde_json::Value;

/// Keywords the validator checks.
const CHECKED: [&str; 11] = [
    "type",
    "properties",
    "required",
    "additionalProperties",
    "enum",
    "items",
    "oneOf",
    "$ref",
    "format",
    "minimum",
    "maximum",
];

/// Keywords that say something to a reader and nothing to a validator.
const ANNOTATIONS: [&str; 6] = [
    "description",
    "title",
    "example",
    "examples",
    "deprecated",
    "default",
];

/// The OpenAPI document `openapi/api.json`, as the server serves it.
pub fn document() -> Value {
    serde_json::from_str(siphon_pbx_api::OPENAPI_DOCUMENT).expect("the document is JSON")
}

/// What `reference` (`#/components/schemas/X`) points at in `document`.
pub fn resolve<'a>(document: &'a Value, reference: &str) -> &'a Value {
    let pointer = reference
        .strip_prefix('#')
        .unwrap_or_else(|| panic!("{reference} is not a local reference"));
    document
        .pointer(pointer)
        .unwrap_or_else(|| panic!("{reference} points at nothing"))
}

/// Every `(method, path)` the document describes, with the operation.
pub fn operations(document: &Value) -> Vec<(String, String, &Value)> {
    let mut found = Vec::new();
    for (path, item) in document["paths"].as_object().expect("paths") {
        for (method, operation) in item.as_object().expect("a path item") {
            if matches!(method.as_str(), "get" | "put" | "post" | "patch" | "delete") {
                found.push((method.to_uppercase(), path.clone(), operation));
            }
        }
    }
    found
}

/// The schema an operation's `status` answer has for a JSON body, if it has a body.
pub fn response_schema<'a>(
    document: &'a Value,
    operation: &'a Value,
    status: u16,
) -> Result<Option<&'a Value>, String> {
    let Some(response) = operation["responses"].get(status.to_string()) else {
        return Err(format!("the document has no {status} response here"));
    };
    let response = match response.get("$ref").and_then(Value::as_str) {
        Some(reference) => resolve(document, reference),
        None => response,
    };
    Ok(response.pointer("/content/application~1json/schema"))
}

/// Check `value` against `schema`, resolving references in `document`. The first disagreement, with where.
pub fn validate(document: &Value, schema: &Value, value: &Value) -> Result<(), String> {
    check(document, schema, value, "$")
}

fn type_matches(name: &str, value: &Value) -> bool {
    match name {
        "null" => value.is_null(),
        "boolean" => value.is_boolean(),
        "string" => value.is_string(),
        "integer" => value.is_i64() || value.is_u64(),
        "number" => value.is_number(),
        "array" => value.is_array(),
        "object" => value.is_object(),
        other => panic!("the document uses a type the validator does not know: {other}"),
    }
}

fn digits(text: &str, from: usize, count: usize) -> bool {
    text.get(from..from + count)
        .is_some_and(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn is_date_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() >= 20
        && digits(text, 0, 4)
        && bytes[4] == b'-'
        && digits(text, 5, 2)
        && bytes[7] == b'-'
        && digits(text, 8, 2)
        && bytes[10] == b'T'
        && digits(text, 11, 2)
        && bytes[13] == b':'
        && digits(text, 14, 2)
        && bytes[16] == b':'
        && digits(text, 17, 2)
        && (text.ends_with('Z') || text[19..].contains('+') || text[19..].contains('-'))
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(at, character)| match at {
            8 | 13 | 18 | 23 => character == '-',
            _ => character.is_ascii_hexdigit(),
        })
}

fn check(document: &Value, schema: &Value, value: &Value, at: &str) -> Result<(), String> {
    let schema = schema
        .as_object()
        .unwrap_or_else(|| panic!("a schema at {at} is not an object: {schema}"));
    if let Some(reference) = schema.get("$ref").and_then(Value::as_str) {
        return check(document, resolve(document, reference), value, at);
    }
    if let Some(types) = schema.get("type") {
        let names: Vec<&str> = match types {
            Value::String(name) => vec![name.as_str()],
            Value::Array(names) => names.iter().filter_map(Value::as_str).collect(),
            other => panic!("`type` at {at} is {other}"),
        };
        if !names.iter().any(|name| type_matches(name, value)) {
            return Err(format!("{at}: expected {names:?}, found {value}"));
        }
    }
    if let Some(allowed) = schema.get("enum").and_then(Value::as_array)
        && !allowed.contains(value)
    {
        return Err(format!("{at}: {value} is not one of {allowed:?}"));
    }
    if let (Some(format), Some(text)) =
        (schema.get("format").and_then(Value::as_str), value.as_str())
    {
        let fits = match format {
            "date-time" => is_date_time(text),
            "uuid" => is_uuid(text),
            other => panic!("the document uses a format the validator does not know: {other}"),
        };
        if !fits {
            return Err(format!("{at}: {text:?} is not a {format}"));
        }
    }
    if let Some(number) = value.as_f64() {
        if let Some(minimum) = schema.get("minimum").and_then(Value::as_f64)
            && number < minimum
        {
            return Err(format!("{at}: {value} is below the minimum {minimum}"));
        }
        if let Some(maximum) = schema.get("maximum").and_then(Value::as_f64)
            && number > maximum
        {
            return Err(format!("{at}: {value} is above the maximum {maximum}"));
        }
    }
    if let Some(branches) = schema.get("oneOf").and_then(Value::as_array) {
        let matching = branches
            .iter()
            .filter(|branch| check(document, branch, value, at).is_ok())
            .count();
        if matching != 1 {
            return Err(format!(
                "{at}: {value} fits {matching} of {} alternatives, not exactly one",
                branches.len()
            ));
        }
    }
    if let (Some(object), true) = (
        value.as_object(),
        schema.contains_key("properties")
            || schema.contains_key("required")
            || schema.contains_key("additionalProperties"),
    ) {
        let properties = schema.get("properties").and_then(Value::as_object);
        for name in schema
            .get("required")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !object.contains_key(name) {
                return Err(format!("{at}: the required field {name:?} is missing"));
            }
        }
        for (name, field) in object {
            let path = format!("{at}.{name}");
            match (
                properties.and_then(|known| known.get(name)),
                schema.get("additionalProperties"),
            ) {
                (Some(known), _) => check(document, known, field, &path)?,
                (None, Some(Value::Bool(false))) => {
                    return Err(format!("{path}: a field the schema does not name"));
                }
                (None, Some(extra @ Value::Object(_))) => check(document, extra, field, &path)?,
                (None, _) => {}
            }
        }
    }
    if let (Some(items), Some(elements)) = (schema.get("items"), value.as_array()) {
        for (position, element) in elements.iter().enumerate() {
            check(document, items, element, &format!("{at}[{position}]"))?;
        }
    }
    Ok(())
}

/// Every keyword used in a schema position of `document` that the validator does not check and that is not an
/// annotation: where, and which. Must be empty, or a schema could pass by being skipped.
pub fn unsupported_keywords(document: &Value) -> Vec<String> {
    let mut found = Vec::new();
    let mut seen = BTreeSet::new();
    for (name, schema) in document["components"]["schemas"]
        .as_object()
        .expect("schemas")
    {
        walk(
            schema,
            &format!("components.schemas.{name}"),
            &mut found,
            &mut seen,
        );
    }
    for (method, path, operation) in operations(document) {
        let here = format!("{method} {path}");
        if let Some(schema) = operation.pointer("/requestBody/content/application~1json/schema") {
            walk(schema, &format!("{here} request"), &mut found, &mut seen);
        }
        for (status, response) in operation["responses"].as_object().expect("responses") {
            if let Some(schema) = response.pointer("/content/application~1json/schema") {
                walk(schema, &format!("{here} {status}"), &mut found, &mut seen);
            }
        }
    }
    for (name, response) in document["components"]["responses"]
        .as_object()
        .into_iter()
        .flatten()
    {
        if let Some(schema) = response.pointer("/content/application~1json/schema") {
            walk(
                schema,
                &format!("components.responses.{name}"),
                &mut found,
                &mut seen,
            );
        }
    }
    found
}

fn walk(schema: &Value, at: &str, found: &mut Vec<String>, seen: &mut BTreeSet<String>) {
    let Some(object) = schema.as_object() else {
        found.push(format!("{at}: a schema that is not an object"));
        return;
    };
    for (keyword, inner) in object {
        let known = CHECKED.contains(&keyword.as_str());
        if !known && !ANNOTATIONS.contains(&keyword.as_str()) {
            let note = format!("{at}: `{keyword}`");
            if seen.insert(note.clone()) {
                found.push(note);
            }
        }
        match keyword.as_str() {
            "properties" => {
                for (name, field) in inner.as_object().into_iter().flatten() {
                    walk(field, &format!("{at}.{name}"), found, seen);
                }
            }
            "items" => walk(inner, &format!("{at}[]"), found, seen),
            "additionalProperties" if inner.is_object() => {
                walk(inner, &format!("{at}.*"), found, seen);
            }
            "oneOf" => {
                for (position, branch) in inner.as_array().into_iter().flatten().enumerate() {
                    walk(branch, &format!("{at}|{position}"), found, seen);
                }
            }
            _ => {}
        }
    }
}
