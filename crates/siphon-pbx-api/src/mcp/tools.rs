//! The tools `/mcp` offers: which a token may use, what arguments each takes, and running a call.
//! Every tool works through the same functions the API routes use.
//!
//! A call that goes wrong in a way the caller can put right (a missing argument, a flow that does not
//! exist, a scenario the simulator cannot run) is answered as a tool result with `isError`, so a model
//! reads why and tries again; a tool the token may not use is as unknown as one that does not exist.

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{Map, Value, json};
use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::announcement_endpoints;
use siphon_pbx_core::api_tokens::{Scope, TokenGrant};
use siphon_pbx_core::extensions::{self, Extension};
use siphon_pbx_core::flows::{self, FlowSummary};
use siphon_pbx_core::mailboxes::{self, Mailbox};
use siphon_pbx_core::prompts::{self, Prompt};
use siphon_pbx_core::queues::{self, QueueRecord};
use siphon_pbx_core::schedules::{self, ScheduleRecord};
use siphon_pbx_core::toggles::{self, Toggle};
use siphon_pbx_core::voice_bots;
use siphon_pbx_core::{AnnouncementEndpointId, Error, FlowId, TenantId, VoiceBotId};
use siphon_pbx_flow::model::Flow;
use siphon_pbx_flow::schema::FLOW_SCHEMA;
use siphon_pbx_flow::validate::Validation;

use super::{Failure, INTERNAL_ERROR, INVALID_PARAMS, no_cursor};
use crate::AppState;
use crate::routes::flows::{FlowWithValidation, validation, with_validation};
use crate::simulation::{self, MAX_KEYS, SimulateRequest, SimulateResponse, SimulationFailure};

/// What a tool does, so running one is an exhaustive match rather than a lookup by name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    ListFlows,
    GetFlow,
    GetFlowVersion,
    GetFlowSchema,
    ListDirectory,
    ValidateFlow,
    SimulateFlow,
}

/// What an argument must be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Text,
    PositiveInteger,
    /// A flow document, as `get_flow_schema` describes it.
    FlowDocument,
}

/// An argument a tool requires.
#[derive(Debug)]
struct Argument {
    name: &'static str,
    shape: Shape,
    description: &'static str,
}

/// What a tool takes.
#[derive(Debug)]
enum Input {
    /// These arguments, every one of them required.
    Arguments(&'static [Argument]),
    /// A call scenario, as the simulate endpoint takes it.
    Scenario,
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
    input: Input,
}

const FLOW_ID: Argument = Argument {
    name: "flow_id",
    shape: Shape::Text,
    description: "The flow's id, as list_flows gives it.",
};

/// Every tool, in the order `tools/list` gives them.
const TOOLS: [Tool; 7] = [
    Tool {
        kind: Kind::ListFlows,
        name: "list_flows",
        title: "List flows",
        description: "Every call flow of the organisation: its id and name, the revision of its draft, its live and newest published versions, the numbers its live version answers, and whether the draft has changes not yet published.",
        scope: Scope::FlowsRead,
        input: Input::Arguments(&[]),
    },
    Tool {
        kind: Kind::GetFlow,
        name: "get_flow",
        title: "Get a flow",
        description: "One flow with its draft document, and what the validator says about the draft against the organisation's extensions, prompts, voicemail boxes, schedules, toggles and queues as they are now.",
        scope: Scope::FlowsRead,
        input: Input::Arguments(&[FLOW_ID]),
    },
    Tool {
        kind: Kind::GetFlowVersion,
        name: "get_flow_version",
        title: "Get a published version",
        description: "The document of one published version of a flow. A published version never changes.",
        scope: Scope::FlowsRead,
        input: Input::Arguments(&[
            FLOW_ID,
            Argument {
                name: "version",
                shape: Shape::PositiveInteger,
                description: "The version number, such as get_flow's live_version or latest_version.",
            },
        ]),
    },
    Tool {
        kind: Kind::GetFlowSchema,
        name: "get_flow_schema",
        title: "Get the flow document schema",
        description: "The JSON Schema of a flow document, with the limits the validator holds a flow to.",
        scope: Scope::FlowsRead,
        input: Input::Arguments(&[]),
    },
    Tool {
        kind: Kind::ListDirectory,
        name: "list_directory",
        title: "List what a flow can name",
        description: "The organisation's extensions, prompts, voicemail boxes, schedules, toggles, queues, voice bots, announcement endpoints, flows and the numbers the organisation owns: what a flow's blocks refer to by number or id.",
        scope: Scope::FlowsRead,
        input: Input::Arguments(&[]),
    },
    Tool {
        kind: Kind::ValidateFlow,
        name: "validate_flow",
        title: "Validate a flow document",
        description: "What the validator says about a flow document against the organisation's extensions, prompts, voicemail boxes, schedules, toggles and queues as they are now: each issue with its code, severity and the block it concerns. Nothing is saved.",
        scope: Scope::FlowsRead,
        input: Input::Arguments(&[Argument {
            name: "flow",
            shape: Shape::FlowDocument,
            description: "The flow document to check, as get_flow_schema describes it.",
        }]),
    },
    Tool {
        kind: Kind::SimulateFlow,
        name: "simulate_flow",
        title: "Simulate a call through a flow",
        description: "Run a flow document against one scripted call, at a local time, with the keys the caller presses and how each phone behaves, and get the path the call takes, what happened at each step and how it ended. Nothing is saved and no phone rings.",
        scope: Scope::FlowsRead,
        input: Input::Scenario,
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
        voice_bots: Vec<NamedVoiceBot>,
        announcement_endpoints: Vec<NamedAnnouncementEndpoint>,
        flows: Vec<NamedFlow>,
        numbers: Vec<siphon_pbx_core::numbers::NumberChoice>,
    },
    Validation(Validation),
    Simulation(SimulateResponse),
}

/// A voice bot as a flow author needs to name one: which bot, and what it is called.
///
/// **Its endpoint is deliberately not here.** This tool answers "what may a flow name", and where a bot is
/// reached is no part of writing a flow — while a token holding only `flows:read` would be reading an
/// address the organisation configured for its own services. A block names the id; the name is what makes
/// the ids tellable apart.
#[derive(Serialize)]
pub struct NamedVoiceBot {
    id: VoiceBotId,
    name: String,
}

/// An announcement endpoint as a flow author needs to name one: which endpoint, and what it is called.
///
/// **Its address is deliberately not here**, for the reason a voice bot's is not: where audio is asked for is
/// no part of writing a flow, and a token holding only `flows:read` would be reading an address the
/// organisation configured for its own services.
#[derive(Serialize)]
pub struct NamedAnnouncementEndpoint {
    id: AnnouncementEndpointId,
    name: String,
}

/// A flow as another flow's author needs to name it: which flow, what it is called and which way its calls go,
/// because a go-to-flow block can only hand a call to a flow that goes the same way.
///
/// **Nothing of what is in it.** Its blocks are `get_flow`'s, which a token holding `flows:read` has anyway;
/// this is only the list of what can be named.
#[derive(Serialize)]
pub struct NamedFlow {
    id: FlowId,
    name: String,
    direction: siphon_pbx_flow::model::FlowDirection,
    /// Whether a published version is live: a go-to-flow block naming one that is not takes `unavailable`.
    live: bool,
}

/// Why a call ended without content.
enum Stop {
    /// For a reason the caller can put right, which the result tells it.
    Refused(String),
    /// For a reason on the server's side.
    Failed(Failure),
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound(what) => Self::Refused(format!("{what} not found")),
            Error::Invalid(message) | Error::Conflict(message) => Self::Refused(message),
            other => Self::Failed(internal(&other)),
        }
    }
}

/// The tools a token with `scopes` may see and call, in order.
fn allowed(scopes: &[Scope]) -> impl Iterator<Item = &'static Tool> + '_ {
    TOOLS
        .iter()
        .filter(move |tool| scopes.contains(&tool.scope))
}

/// The input schema of a tool that takes `arguments`: an object of exactly those.
fn arguments_schema(arguments: &[Argument]) -> Value {
    let mut schema = Map::new();
    schema.insert("type".to_owned(), json!("object"));
    if !arguments.is_empty() {
        let mut properties = Map::new();
        for argument in arguments {
            let property = match argument.shape {
                Shape::Text => json!({ "type": "string", "description": argument.description }),
                Shape::PositiveInteger => json!({
                    "type": "integer",
                    "minimum": 1,
                    "description": argument.description
                }),
                Shape::FlowDocument => {
                    json!({ "type": "object", "description": argument.description })
                }
            };
            properties.insert(argument.name.to_owned(), property);
        }
        let required: Vec<&str> = arguments.iter().map(|argument| argument.name).collect();
        schema.insert("properties".to_owned(), Value::Object(properties));
        schema.insert("required".to_owned(), json!(required));
    }
    schema.insert("additionalProperties".to_owned(), json!(false));
    Value::Object(schema)
}

/// The input schema of `simulate_flow`: the simulate endpoint's request, field for field.
fn scenario_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "flow": {
                "type": "object",
                "description": "The flow document to run, as get_flow_schema describes it."
            },
            "local_time": {
                "type": "string",
                "description": "When the call arrives, on the wall clock of time_zone, such as 2026-09-16T10:00:00."
            },
            "time_zone": {
                "type": "string",
                "description": "An IANA time zone, such as Europe/Amsterdam. The organisation's when left out."
            },
            "caller_number": { "type": "string", "description": "The number the call comes from." },
            "caller_name": { "type": "string", "description": "The name the caller sends, if any." },
            "caller_withheld": {
                "type": "boolean",
                "description": "The caller withheld their identity (Privacy: id, an anonymous From). An extension that rejects anonymous callers refuses such a call with 433."
            },
            "dialled_number": {
                "type": "string",
                "description": "The number dialled. The flow's first inbound number when left out."
            },
            "keys": {
                "type": "array",
                "maxItems": MAX_KEYS,
                "description": "The keys the caller presses, each at a time counted from the start of the call.",
                "items": {
                    "type": "object",
                    "properties": {
                        "at_ms": { "type": "integer", "minimum": 0 },
                        "key": { "type": "string", "minLength": 1, "maxLength": 1 }
                    },
                    "required": ["at_ms", "key"],
                    "additionalProperties": false
                }
            },
            "phones": {
                "type": "object",
                "description": "How each extension behaves when it rings, by extension number. An extension not listed cannot be reached.",
                "additionalProperties": {
                    "type": "object",
                    "properties": {
                        "state": { "enum": ["available", "busy", "unavailable"] },
                        "answer_after_ms": {
                            "type": "integer",
                            "minimum": 0,
                            "description": "When an available phone picks up. It rings until the flow gives up when left out."
                        }
                    },
                    "required": ["state"],
                    "additionalProperties": false
                }
            },
            "caller_hangs_up_at_ms": {
                "type": "integer",
                "minimum": 0,
                "description": "When the caller gives up, counted from the start of the call."
            },
            "caller_leaves_no_message": {
                "type": "boolean",
                "description": "The caller's voicemail recording ends up empty. Together with a hang-up just after the beep this is a caller who left nothing; on a call that runs on it is a recording that should have held a message and does not, which the flow ends as an error."
            },
            "queue_logins": {
                "type": "object",
                "description": "Which extensions are logged in to which queue, by queue id. The organisation's logins when left out.",
                "additionalProperties": { "type": "array", "items": { "type": "string" } }
            }
        },
        "required": ["flow", "local_time", "caller_number"],
        "additionalProperties": false
    })
}

fn input_schema(tool: &Tool) -> Value {
    match tool.input {
        Input::Arguments(arguments) => arguments_schema(arguments),
        Input::Scenario => scenario_schema(),
    }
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

/// Why `arguments` do not fit a tool that takes named arguments, in words the caller can act on. A
/// scenario is checked when it is read as one.
fn check_arguments(tool: &Tool, arguments: &Map<String, Value>) -> Result<(), String> {
    let Input::Arguments(expected) = tool.input else {
        return Ok(());
    };
    if let Some(unknown) = arguments.keys().find(|key| {
        !expected
            .iter()
            .any(|argument| argument.name == key.as_str())
    }) {
        return Err(format!("{} takes no argument named {unknown}", tool.name));
    }
    for argument in expected {
        let value = arguments
            .get(argument.name)
            .ok_or_else(|| format!("{} needs the argument {}", tool.name, argument.name))?;
        let (fits, what) = match argument.shape {
            Shape::Text => (value.is_string(), "text"),
            Shape::PositiveInteger => (
                value.as_u64().is_some_and(|number| number >= 1),
                "a whole number from 1",
            ),
            Shape::FlowDocument => (value.is_object(), "a flow document"),
        };
        if !fits {
            return Err(format!("{} is {what}", argument.name));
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
    match run(state, tenant, tool.kind, arguments).await {
        Ok(content) => serde_json::to_value(&content)
            .map(done)
            .map_err(|error| internal(&error)),
        Err(Stop::Refused(message)) => Ok(refused(&message)),
        Err(Stop::Failed(failure)) => Err(failure),
    }
}

fn flow_id(arguments: &Map<String, Value>) -> FlowId {
    FlowId::new(
        arguments
            .get("flow_id")
            .and_then(Value::as_str)
            .unwrap_or_default(),
    )
}

async fn run(
    state: &AppState,
    tenant: &TenantId,
    kind: Kind,
    arguments: Map<String, Value>,
) -> Result<Content, Stop> {
    let database = &state.database;
    match kind {
        Kind::ListFlows => Ok(Content::Flows {
            flows: flows::list(database, tenant).await?,
        }),
        Kind::GetFlow => {
            let flow = flows::get(database, tenant, &flow_id(&arguments)).await?;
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
                flow: flows::version(database, tenant, &flow_id(&arguments), version).await?,
            })
        }
        Kind::GetFlowSchema => serde_json::from_str(FLOW_SCHEMA)
            .map(Content::Schema)
            .map_err(|error| Stop::Failed(internal(&error))),
        Kind::ListDirectory => Ok(Content::Directory {
            extensions: extensions::list(database, tenant).await?,
            prompts: prompts::list(database, tenant).await?,
            // A token is the organisation's, not a person's: it reads every mailbox.
            mailboxes: mailboxes::list(database, &Viewer::Everything(tenant.clone())).await?,
            schedules: schedules::list(database, tenant, jiff::Timestamp::now()).await?,
            toggles: toggles::list(database, tenant).await?,
            queues: queues::list(database, tenant).await?,
            voice_bots: voice_bots::list(database, tenant)
                .await?
                .into_iter()
                .map(|bot| NamedVoiceBot {
                    id: bot.id,
                    name: bot.name,
                })
                .collect(),
            announcement_endpoints: announcement_endpoints::list(database, tenant)
                .await?
                .into_iter()
                .map(|endpoint| NamedAnnouncementEndpoint {
                    id: endpoint.id,
                    name: endpoint.name,
                })
                .collect(),
            flows: flows::list(database, tenant)
                .await?
                .into_iter()
                .map(|flow| NamedFlow {
                    id: flow.id,
                    name: flow.name,
                    direction: flow.direction,
                    live: flow.live_version.is_some(),
                })
                .collect(),
            numbers: {
                let connection = database
                    .get()
                    .await
                    .map_err(|error| Stop::Failed(internal(&error)))?;
                siphon_pbx_core::numbers::choices(&*connection, tenant).await?
            },
        }),
        Kind::ValidateFlow => {
            let document = arguments.get("flow").cloned().unwrap_or(Value::Null);
            let flow: Flow = serde_json::from_value(document)
                .map_err(|error| Stop::Refused(format!("flow is not a flow document: {error}")))?;
            Ok(Content::Validation(
                validation(database, tenant, None, &flow).await?,
            ))
        }
        Kind::SimulateFlow => {
            let request: SimulateRequest = serde_json::from_value(Value::Object(arguments))
                .map_err(|error| {
                    Stop::Refused(format!(
                        "the scenario is not one the simulator takes: {error}"
                    ))
                })?;
            simulation::run(
                database,
                tenant,
                &state.simulations,
                &state.metrics,
                request,
            )
            .await
            .map(Content::Simulation)
            .map_err(|failure| match failure {
                SimulationFailure::Refused(message) => Stop::Refused(message),
                SimulationFailure::Busy => Stop::Refused(
                    "every simulation slot is in use; try again in a moment".to_owned(),
                ),
                SimulationFailure::Server(error) => Stop::from(error),
                SimulationFailure::Internal => Stop::Failed(Failure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    INTERNAL_ERROR,
                    "Internal error",
                )),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(kind: Kind) -> &'static Tool {
        TOOLS.iter().find(|tool| tool.kind == kind).expect("listed")
    }

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().expect("an object")
    }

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
            assert_eq!(input_schema(tool)["type"], "object", "{}", tool.name);
        }
        // "Tool": a tool with no parameters takes the recommended schema for an empty object.
        assert_eq!(
            input_schema(tool(Kind::GetFlowSchema)),
            json!({ "type": "object", "additionalProperties": false })
        );
        let schema = input_schema(tool(Kind::GetFlowVersion));
        assert_eq!(schema["required"], json!(["flow_id", "version"]));
        assert_eq!(schema["properties"]["version"]["minimum"], 1);
    }

    #[test]
    fn a_token_sees_only_the_tools_its_scopes_allow() {
        assert_eq!(allowed(&[]).count(), 0);
        assert_eq!(allowed(&[Scope::FlowsRead]).count(), TOOLS.len());
        // A token that may place calls reads no flow through MCP: placing calls implies nothing else.
        assert_eq!(allowed(&[Scope::CallsOriginate]).count(), 0);
    }

    #[test]
    fn arguments_are_held_to_the_input_schema() {
        let version_tool = tool(Kind::GetFlowVersion);
        assert!(
            check_arguments(
                version_tool,
                &object(json!({ "flow_id": "f", "version": 2 }))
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
                check_arguments(version_tool, &object(wrong.clone())).is_err(),
                "{wrong}"
            );
        }
        let validate_tool = tool(Kind::ValidateFlow);
        assert!(check_arguments(validate_tool, &object(json!({ "flow": {} }))).is_ok());
        assert!(check_arguments(validate_tool, &object(json!({ "flow": 5 }))).is_err());
    }

    #[test]
    fn the_scenario_schema_describes_exactly_what_the_simulate_endpoint_reads() {
        let schema = scenario_schema();
        let full = json!({
            "flow": { "name": "Main line", "nodes": [], "edges": [] },
            "local_time": "2026-09-16T10:00:00",
            "time_zone": "Europe/Amsterdam",
            "caller_number": "+15550142",
            "caller_name": "Test Caller",
            "caller_withheld": true,
            "dialled_number": "+15550100",
            "keys": [ { "at_ms": 800, "key": "1" } ],
            "phones": { "203": { "state": "available", "answer_after_ms": 4000 } },
            "caller_hangs_up_at_ms": 60000,
            "caller_leaves_no_message": false,
            "queue_logins": { "sales": ["203"] }
        });
        // The document uses every property the schema lists, and nothing else.
        let properties: Vec<&String> = schema["properties"]
            .as_object()
            .expect("properties")
            .keys()
            .collect();
        let used: Vec<&String> = full.as_object().expect("an object").keys().collect();
        assert_eq!(
            properties.iter().collect::<std::collections::BTreeSet<_>>(),
            used.iter().collect::<std::collections::BTreeSet<_>>()
        );
        assert!(serde_json::from_value::<SimulateRequest>(full.clone()).is_ok());
        for required in schema["required"].as_array().expect("required") {
            let mut without = full.clone();
            without
                .as_object_mut()
                .expect("an object")
                .remove(required.as_str().expect("a name"));
            assert!(
                serde_json::from_value::<SimulateRequest>(without).is_err(),
                "{required} is required"
            );
        }
        // Every property the schema does not require may be left out.
        let mut minimal = Map::new();
        for required in schema["required"].as_array().expect("required") {
            let name = required.as_str().expect("a name");
            minimal.insert(name.to_owned(), full[name].clone());
        }
        assert!(serde_json::from_value::<SimulateRequest>(Value::Object(minimal)).is_ok());
        let mut extra = full;
        extra["colour"] = json!("red");
        assert!(serde_json::from_value::<SimulateRequest>(extra).is_err());
    }
}
