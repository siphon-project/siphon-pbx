//! The tools `/mcp` offers: which a token may use, what arguments each takes, and running a call.
//! Every tool reads through the same functions the API routes use.
//!
//! A call that goes wrong in a way the caller can put right (a missing argument, a flow that does not
//! exist) is answered as a tool result with `isError`, so a model reads why and tries again; a tool the
//! token may not use is as unknown as one that does not exist.

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Map, Value, json};
use siphon_pbx_core::api_tokens::{Scope, TokenGrant};
use siphon_pbx_core::extensions::{self, Extension};
use siphon_pbx_core::flows::{self, FlowSummary};
use siphon_pbx_core::mailboxes::{self, Mailbox};
use siphon_pbx_core::prompts::{self, Prompt};
use siphon_pbx_core::queues::{self, QueueRecord};
use siphon_pbx_core::schedules::{self, ScheduleRecord};
use siphon_pbx_core::toggles::{self, Toggle};
use siphon_pbx_core::{Error, FlowId, TenantId};
use siphon_pbx_flow::model::Flow;
use siphon_pbx_flow::schema::FLOW_SCHEMA;

use super::{Failure, INTERNAL_ERROR, INVALID_PARAMS, no_cursor};
use crate::AppState;
use crate::routes::flows::{FlowWithValidation, with_validation};

/// What a tool does, so running one is an exhaustive match rather than a lookup by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    ListFlows,
    GetFlow,
    GetFlowVersion,
    GetFlowSchema,
    ListDirectory,
}

/// What an argument must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Text,
    PositiveInteger,
}

/// An argument a tool requires.
#[derive(Debug)]
struct Argument {
    name: &'static str,
    shape: Shape,
    description: &'static str,
}

/// A tool as `tools/list` describes it.
#[derive(Debug)]
struct Tool {
    kind: Kind,
    name: &'static str,
    title: &'static str,
    description: &'static str,
    /// The scope a token needs to see and call it.
    scope: Scope,
    /// Every argument it takes; all of them are required.
    arguments: &'static [Argument],
}

const FLOW_ID: Argument = Argument {
    name: "flow_id",
    shape: Shape::Text,
    description: "The flow's id, as list_flows gives it.",
};

/// Every tool, in the order `tools/list` gives them.
const TOOLS: [Tool; 5] = [
    Tool {
        kind: Kind::ListFlows,
        name: "list_flows",
        title: "List flows",
        description: "Every call flow of the organisation: its id and name, the revision of its draft, its live and newest published versions, the numbers its live version answers, and whether the draft has changes not yet published.",
        scope: Scope::FlowsRead,
        arguments: &[],
    },
    Tool {
        kind: Kind::GetFlow,
        name: "get_flow",
        title: "Get a flow",
        description: "One flow with its draft document, and what the validator says about the draft against the organisation's extensions, prompts, voicemail boxes, schedules, toggles and queues as they are now.",
        scope: Scope::FlowsRead,
        arguments: &[FLOW_ID],
    },
    Tool {
        kind: Kind::GetFlowVersion,
        name: "get_flow_version",
        title: "Get a published version",
        description: "The document of one published version of a flow. A published version never changes.",
        scope: Scope::FlowsRead,
        arguments: &[
            FLOW_ID,
            Argument {
                name: "version",
                shape: Shape::PositiveInteger,
                description: "The version number, such as get_flow's live_version or latest_version.",
            },
        ],
    },
    Tool {
        kind: Kind::GetFlowSchema,
        name: "get_flow_schema",
        title: "Get the flow document schema",
        description: "The JSON Schema of a flow document, with the limits the validator holds a flow to.",
        scope: Scope::FlowsRead,
        arguments: &[],
    },
    Tool {
        kind: Kind::ListDirectory,
        name: "list_directory",
        title: "List what a flow can name",
        description: "The organisation's extensions, prompts, voicemail boxes, schedules, toggles and queues: what a flow's blocks refer to by number or id.",
        scope: Scope::FlowsRead,
        arguments: &[],
    },
];

/// What a call returns, as its structured content.
#[derive(Serialize)]
#[serde(untagged)]
enum Content {
    Flows {
        flows: Vec<FlowSummary>,
    },
    Flow(FlowWithValidation),
    Version {
        version: i32,
        flow: Flow,
    },
    Schema(Value),
    Directory {
        extensions: Vec<Extension>,
        prompts: Vec<Prompt>,
        mailboxes: Vec<Mailbox>,
        schedules: Vec<ScheduleRecord>,
        toggles: Vec<Toggle>,
        queues: Vec<QueueRecord>,
    },
}

/// The tools a token with `scopes` may see and call, in order.
fn allowed(scopes: &[Scope]) -> impl Iterator<Item = &'static Tool> + '_ {
    TOOLS
        .iter()
        .filter(move |tool| scopes.contains(&tool.scope))
}

/// A tool's input schema: an object of exactly its arguments.
fn input_schema(tool: &Tool) -> Value {
    let mut schema = Map::new();
    schema.insert("type".to_owned(), json!("object"));
    if !tool.arguments.is_empty() {
        let mut properties = Map::new();
        for argument in tool.arguments {
            let property = match argument.shape {
                Shape::Text => json!({ "type": "string", "description": argument.description }),
                Shape::PositiveInteger => json!({
                    "type": "integer",
                    "minimum": 1,
                    "description": argument.description
                }),
            };
            properties.insert(argument.name.to_owned(), property);
        }
        let required: Vec<&str> = tool
            .arguments
            .iter()
            .map(|argument| argument.name)
            .collect();
        schema.insert("properties".to_owned(), Value::Object(properties));
        schema.insert("required".to_owned(), json!(required));
    }
    schema.insert("additionalProperties".to_owned(), json!(false));
    Value::Object(schema)
}

fn definition(tool: &Tool) -> Value {
    json!({
        "name": tool.name,
        "title": tool.title,
        "description": tool.description,
        "inputSchema": input_schema(tool),
    })
}

/// `tools/list`: the tools the token's scopes allow, on one page.
pub(super) fn list(params: Option<&Value>, scopes: &[Scope]) -> Result<Value, Failure> {
    no_cursor(params)?;
    let tools: Vec<Value> = allowed(scopes).map(definition).collect();
    Ok(json!({ "tools": tools }))
}

/// Why `arguments` do not fit the tool's input schema, in words the caller can act on.
fn check_arguments(tool: &Tool, arguments: &Map<String, Value>) -> Result<(), String> {
    if let Some(unknown) = arguments.keys().find(|key| {
        !tool
            .arguments
            .iter()
            .any(|argument| argument.name == key.as_str())
    }) {
        return Err(format!("{} takes no argument named {unknown}", tool.name));
    }
    for argument in tool.arguments {
        let value = arguments
            .get(argument.name)
            .ok_or_else(|| format!("{} needs the argument {}", tool.name, argument.name))?;
        let fits = match argument.shape {
            Shape::Text => value.is_string(),
            Shape::PositiveInteger => value.as_u64().is_some_and(|number| number >= 1),
        };
        if !fits {
            let expected = match argument.shape {
                Shape::Text => "text",
                Shape::PositiveInteger => "a whole number from 1",
            };
            return Err(format!("{} is {expected}", argument.name));
        }
    }
    Ok(())
}

/// A finished call: the structured content, and the same JSON as text for a client that reads only
/// the content blocks.
fn done(content: Value) -> Value {
    json!({
        "content": [ { "type": "text", "text": content.to_string() } ],
        "structuredContent": content,
        "isError": false,
    })
}

/// A call that could not be carried out for a reason the caller can put right.
fn refused(message: &str) -> Value {
    json!({
        "content": [ { "type": "text", "text": message } ],
        "isError": true,
    })
}

fn internal(error: &dyn std::fmt::Display) -> Failure {
    tracing::error!(%error, "an MCP tool call failed");
    Failure::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        INTERNAL_ERROR,
        "Internal error",
    )
}

/// `tools/call`.
pub(super) async fn call(
    state: &AppState,
    tenant: &TenantId,
    grant: &TokenGrant,
    params: Option<&Value>,
) -> Result<Value, Failure> {
    let name = params
        .and_then(|params| params.get("name"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Failure::new(
                StatusCode::OK,
                INVALID_PARAMS,
                "tools/call names the tool to call",
            )
        })?;
    let Some(tool) = allowed(&grant.scopes).find(|tool| tool.name == name) else {
        return Err(Failure::new(
            StatusCode::OK,
            INVALID_PARAMS,
            format!("Unknown tool: {name}"),
        ));
    };
    let arguments = match params.and_then(|params| params.get("arguments")) {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(arguments)) => arguments.clone(),
        Some(_) => return Ok(refused("the arguments are an object")),
    };
    if let Err(message) = check_arguments(tool, &arguments) {
        return Ok(refused(&message));
    }
    match run(state, tenant, tool.kind, &arguments).await {
        Ok(content) => serde_json::to_value(&content)
            .map(done)
            .map_err(|error| internal(&error)),
        Err(Error::NotFound(what)) => Ok(refused(&format!("{what} not found"))),
        Err(Error::Invalid(message) | Error::Conflict(message)) => Ok(refused(&message)),
        Err(error) => Err(internal(&error)),
    }
}

async fn run(
    state: &AppState,
    tenant: &TenantId,
    kind: Kind,
    arguments: &Map<String, Value>,
) -> siphon_pbx_core::Result<Content> {
    let database = &state.database;
    let flow_id = || {
        FlowId::new(
            arguments
                .get("flow_id")
                .and_then(Value::as_str)
                .unwrap_or_default(),
        )
    };
    match kind {
        Kind::ListFlows => Ok(Content::Flows {
            flows: flows::list(database, tenant).await?,
        }),
        Kind::GetFlow => {
            let flow = flows::get(database, tenant, &flow_id()).await?;
            Ok(Content::Flow(
                with_validation(database, tenant, flow).await?,
            ))
        }
        Kind::GetFlowVersion => {
            let version = arguments
                .get("version")
                .and_then(Value::as_u64)
                .and_then(|version| i32::try_from(version).ok())
                .ok_or(Error::NotFound("flow version"))?;
            Ok(Content::Version {
                version,
                flow: flows::version(database, tenant, &flow_id(), version).await?,
            })
        }
        Kind::GetFlowSchema => serde_json::from_str(FLOW_SCHEMA)
            .map(Content::Schema)
            .map_err(|error| Error::Corrupt {
                what: "flow schema",
                reason: error.to_string(),
            }),
        Kind::ListDirectory => Ok(Content::Directory {
            extensions: extensions::list(database, tenant).await?,
            prompts: prompts::list(database, tenant).await?,
            mailboxes: mailboxes::list(database, tenant).await?,
            schedules: schedules::list(database, tenant).await?,
            toggles: toggles::list(database, tenant).await?,
            queues: queues::list(database, tenant).await?,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_tool_follows_the_2026_07_28_tool_name_and_schema_rules() {
        let mut names = std::collections::BTreeSet::new();
        for tool in &TOOLS {
            // "Tool Names": 1 to 128 of A-Z, a-z, 0-9, underscore, hyphen and dot, unique.
            assert!((1..=128).contains(&tool.name.len()), "{}", tool.name);
            assert!(
                tool.name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte)),
                "{}",
                tool.name
            );
            assert!(names.insert(tool.name), "{} is listed twice", tool.name);
        }
        // "Tool": a tool with no parameters takes the recommended schema for an empty object.
        let schema_tool = TOOLS
            .iter()
            .find(|tool| tool.kind == Kind::GetFlowSchema)
            .expect("listed");
        assert_eq!(
            input_schema(schema_tool),
            json!({ "type": "object", "additionalProperties": false })
        );
        let version_tool = TOOLS
            .iter()
            .find(|tool| tool.kind == Kind::GetFlowVersion)
            .expect("listed");
        let schema = input_schema(version_tool);
        assert_eq!(schema["required"], json!(["flow_id", "version"]));
        assert_eq!(schema["properties"]["version"]["minimum"], 1);
    }

    #[test]
    fn a_token_sees_only_the_tools_its_scopes_allow() {
        assert_eq!(allowed(&[]).count(), 0);
        assert_eq!(allowed(&[Scope::FlowsRead]).count(), TOOLS.len());
    }

    #[test]
    fn arguments_are_held_to_the_input_schema() {
        let version_tool = TOOLS
            .iter()
            .find(|tool| tool.kind == Kind::GetFlowVersion)
            .expect("listed");
        let arguments = |value: Value| value.as_object().cloned().expect("an object");
        assert!(
            check_arguments(
                version_tool,
                &arguments(json!({ "flow_id": "f", "version": 2 }))
            )
            .is_ok()
        );
        for wrong in [
            json!({}),
            json!({ "flow_id": "f" }),
            json!({ "flow_id": 7, "version": 2 }),
            json!({ "flow_id": "f", "version": 0 }),
            json!({ "flow_id": "f", "version": -1 }),
            json!({ "flow_id": "f", "version": 1.5 }),
            json!({ "flow_id": "f", "version": 2, "extra": true }),
        ] {
            assert!(
                check_arguments(version_tool, &arguments(wrong.clone())).is_err(),
                "{wrong}"
            );
        }
    }
}
