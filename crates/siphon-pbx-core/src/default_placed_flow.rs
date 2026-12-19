//! The flow an organisation is given for the calls it places, at the operator's request: once the number
//! answers, an optional announcement, then the recording, then a voice bot.
//!
//! **What it is for.** A call placed with `destination.voice_bot` runs no flow, so nothing records it. A call
//! placed with `destination.flow` runs one, so an integrator that places calls for many organisations needs
//! each of them to have a flow that records and hands the call to a bot, without anybody drawing it in the
//! organisation's console. This is that flow, made and kept current through the operator API.
//!
//! **It reuses what the default flow already is.** The shape is the recording variant of the default flow
//! ([`crate::new_organisation_flow`]): an announcement step, a record step that plays nothing itself, then the
//! voice block, with the same recording ceiling ([`RECORDING_MAX_SECS`]) and the record step's `failed` port
//! leading on to the bot, so a call the engine could not record is still served. Its entry is the outbound
//! block, which is what a flow run on a placed call starts with. There is no second announce or record path
//! in the call's own handling: the flow is an ordinary one and the executor does what it says.
//!
//! **An organisation may have several**, one per bot, told apart by name ([`FLOW_NAME`] unless the request
//! names one). A second request for a name that is taken answers [`Error::FlowExists`] with that flow's id,
//! and [`amend`] sets the flow of a name to the settings of a request as a new published version.

use serde::Deserialize;
use siphon_pbx_flow::directory::Directory;
use siphon_pbx_flow::ids::{NodeId, PromptId, VoiceBotId};
use siphon_pbx_flow::model::{
    Announcement, Block, BotPool, Edge, Flow, Listen, Node, Position, RecordCall, VoiceBot, port,
};
use siphon_pbx_flow::validate::{DEFAULT_VOICE_SECS, check_voice_secs};

use crate::audit::Actor;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::flow_extras::{FlowExtras, prepend_listen};
use crate::flows::{self, Amended, PublishOutcome};
use crate::new_organisation_flow::RECORDING_MAX_SECS;
use crate::operators::SessionOperator;
use crate::{FlowId, TenantId, directory, tenants};

/// The name the flow is made with when the request names none.
pub const FLOW_NAME: &str = "Calls we place";

const ENTRY: &str = "outbound";
const ANNOUNCEMENT: &str = "placed-announcement";
const RECORD: &str = "record-call";
const BOT: &str = "voice-bot";
const FINISHED: &str = "bot-finished";
const NO_BOT: &str = "no-bot";

/// What a request for the flow says, as it arrives: `voice_bot` is `operator` or the id of one of the
/// organisation's bots, `announcement` the id of one of its prompts, `max_secs` the conversation's limit (read
/// as a signed integer so a negative or oversized number is refused with the rule rather than a parse error),
/// and `name` which of the organisation's flows of this kind it is. [`PlacedFlowRequest::resolve`] checks it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacedFlowRequest {
    /// `operator` or one of the organisation's bots. Required unless `pool` is given, and then it must be absent:
    /// the voice block names one bot or a pool.
    #[serde(default)]
    pub voice_bot: Option<String>,
    #[serde(default)]
    pub announcement: Option<String>,
    #[serde(default)]
    pub max_secs: Option<i64>,
    #[serde(default)]
    pub name: Option<String>,
    /// Several bots that share the voice block's calls in place of `voice_bot`.
    #[serde(default)]
    pub pool: Option<BotPool>,
    /// A listener for the call's audio, started right after the outbound entry. Setting it is the organisation's
    /// consent to the call's audio leaving the machine for its listener.
    #[serde(default)]
    pub listen: Option<Listen>,
}

/// A request that has been checked against the organisation's own directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultPlacedFlow {
    pub name: String,
    /// The one bot the voice block names; `None` when it names a pool.
    pub voice_bot: Option<VoiceBotId>,
    pub pool: Option<BotPool>,
    pub listen: Option<Listen>,
    pub announcement: Option<PromptId>,
    pub max_secs: u16,
}

impl PlacedFlowRequest {
    /// Check each field against what the organisation has, each refusal naming its field:
    /// - `voice_bot` is the reserved `operator` (needing a bot the deployment provides, else
    ///   [`Error::NoDeploymentVoiceBot`]) or the id of a bot of the organisation's own;
    /// - `announcement`, when given, is one of the organisation's prompts;
    /// - `max_secs` is 1 to 14400, [`DEFAULT_VOICE_SECS`] when absent;
    /// - `name` is a flow name, [`FLOW_NAME`] when absent.
    pub fn resolve(&self, directory: &dyn Directory) -> Result<DefaultPlacedFlow> {
        let name = match &self.name {
            None => FLOW_NAME.to_owned(),
            Some(name) => crate::clean_name("flow", name).map_err(|error| match error {
                Error::Invalid(message) => Error::Invalid(format!("name: {message}")),
                other => other,
            })?,
        };
        let voice_bot = match (&self.voice_bot, &self.pool) {
            (Some(_), Some(_)) => {
                return Err(Error::Invalid(
                    "pool: the flow's voice block names one bot or a pool of bots: send voice_bot or pool, not both"
                        .to_owned(),
                ));
            }
            (None, None) => {
                return Err(Error::Invalid(
                    "voice_bot: required, \"operator\" or the id of one of the organisation's own bots (or send pool instead)"
                        .to_owned(),
                ));
            }
            (None, Some(_)) => None,
            (Some(voice_bot), None) => {
                let voice_bot = VoiceBotId::from(voice_bot.trim());
                if voice_bot.is_operator() {
                    if directory.deployment_voice_bot().is_none() {
                        return Err(Error::NoDeploymentVoiceBot);
                    }
                } else if !directory.has_voice_bot(&voice_bot) {
                    return Err(Error::Invalid(
                        "voice_bot: the organisation has no such bot; it takes \"operator\" or the id of one of the organisation's own bots"
                            .to_owned(),
                    ));
                }
                Some(voice_bot)
            }
        };
        let announcement = match &self.announcement {
            None => None,
            Some(prompt) => {
                let prompt = PromptId::from(prompt.trim());
                if !directory.has_prompt(&prompt) {
                    return Err(Error::Invalid(
                        "announcement: the organisation has no such prompt; it takes the id of one of the organisation's prompts"
                            .to_owned(),
                    ));
                }
                Some(prompt)
            }
        };
        let max_secs = match self.max_secs {
            None => DEFAULT_VOICE_SECS,
            Some(seconds) => check_voice_secs(seconds)
                .map_err(|reason| Error::Invalid(format!("max_secs: {reason}")))?,
        };
        Ok(DefaultPlacedFlow {
            name,
            voice_bot,
            pool: self.pool.clone(),
            listen: self.listen.clone(),
            announcement,
            max_secs,
        })
    }
}

/// What the bot is told, when the placing system gives it nothing more: it placed this call.
const INSTRUCTIONS: &str = "You placed this call. Greet whoever answers, say what the call is about using what you were told about it, \
     and help them as well as you can. When the conversation is over, say goodbye.";

/// The flow: the outbound entry, the announcement when one is chosen, the record step, then the voice block,
/// each of the voice block's ports and the record step's `failed` led somewhere, so no call is left waiting.
pub fn build(choice: &DefaultPlacedFlow) -> Flow {
    let node = |id: &str, x: f64, y: f64, block: Block| Node {
        id: NodeId::from(id),
        position: Position { x, y },
        label: None,
        block,
    };
    let edge = |from: &str, port: &str, to: &str| Edge {
        from: NodeId::from(from),
        port: port.into(),
        to: NodeId::from(to),
    };
    let mut nodes = vec![node(ENTRY, 40.0, 160.0, Block::Outbound)];
    let mut edges = Vec::new();
    let mut previous = ENTRY;
    let mut x = 320.0;
    if let Some(prompt) = &choice.announcement {
        nodes.push(node(
            ANNOUNCEMENT,
            x,
            160.0,
            Block::Announcement(Announcement {
                prompt: prompt.clone(),
            }),
        ));
        edges.push(edge(previous, port::NEXT, ANNOUNCEMENT));
        previous = ANNOUNCEMENT;
        x += 280.0;
    }
    nodes.push(node(
        RECORD,
        x,
        160.0,
        Block::RecordCall(RecordCall {
            announcement: None,
            max_secs: RECORDING_MAX_SECS,
        }),
    ));
    edges.push(edge(previous, port::NEXT, RECORD));
    x += 280.0;
    nodes.push(node(
        BOT,
        x,
        160.0,
        Block::VoiceBot(VoiceBot {
            bot: choice.voice_bot.clone(),
            pool: choice.pool.clone(),
            instructions: INSTRUCTIONS.to_owned(),
            max_secs: choice.max_secs,
            destinations: None,
        }),
    ));
    x += 320.0;
    nodes.push(node(FINISHED, x, 80.0, Block::HangUp));
    nodes.push(node(NO_BOT, x, 240.0, Block::HangUp));
    edges.push(edge(RECORD, port::NEXT, BOT));
    edges.push(edge(RECORD, port::FAILED, BOT));
    edges.push(edge(BOT, port::COMPLETED, FINISHED));
    edges.push(edge(BOT, port::UNAVAILABLE, NO_BOT));
    let mut flow = Flow {
        name: choice.name.clone(),
        nodes,
        edges,
    };
    if let Some(listen) = &choice.listen
        && !prepend_listen(&mut flow, listen)
    {
        // Cannot happen: the entry above is cabled on. Said, not swallowed, if it ever does.
        tracing::error!(
            "the default placed-call flow's entry has no cable, so no listener was added"
        );
    }
    flow
}

/// Refuse, naming the field, what the validator finds wrong with the pool or the listener of `flow`.
fn check_extras(choice: &DefaultPlacedFlow, flow: &Flow, directory: &dyn Directory) -> Result<()> {
    FlowExtras {
        pool: choice.pool.clone(),
        listen: choice.listen.clone(),
    }
    .check(flow, directory)
}

/// One request at a time per organisation, so the name check and the insert are one step.
async fn lock_organisation(
    client: &impl tokio_postgres::GenericClient,
    tenant: &TenantId,
) -> Result<()> {
    client
        .execute(
            "SELECT pg_advisory_xact_lock(hashtext($1))",
            &[&format!("default-placed-flow:{tenant}")],
        )
        .await?;
    Ok(())
}

/// What a flow made or amended here is: its id and the name it goes by.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlacedFlow {
    pub id: FlowId,
    pub name: String,
}

/// Give the organisation the flow, publish it, in one transaction, recorded in its audit log as the operator
/// (`flow.created`, `flow.published`). It is not made the organisation's default for anything: a placed call
/// names it as `destination.flow`.
///
/// Refused, with nothing written:
/// - [`Error::FlowExists`], carrying that flow's id, when the organisation already has a flow of this name
///   (a retry recognises the flow it made), checked under a lock of the organisation's own;
/// - the refusals of [`PlacedFlowRequest::resolve`];
/// - [`Error::Invalid`] when the flow does not validate against the organisation's directory, in the
///   validator's words.
pub async fn apply(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    request: &PlacedFlowRequest,
) -> Result<PlacedFlow> {
    tenants::get(database, tenant).await?;
    let directory = directory::load(database, tenant, jiff::Timestamp::now()).await?;
    let choice = request.resolve(&directory)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_organisation(&transaction, tenant).await?;
    if let Some(id) = flows::id_by_name(&transaction, tenant, &choice.name).await? {
        return Err(Error::FlowExists {
            id,
            name: choice.name,
        });
    }
    let flow = build(&choice);
    check_extras(&choice, &flow, &directory)?;
    let record = flows::insert(&transaction, Actor::Operator(by), tenant, &flow).await?;
    let id = record.summary.id;
    match flows::publish_in(
        &transaction,
        Actor::Operator(by),
        tenant,
        &id,
        record.summary.revision,
        &directory,
    )
    .await?
    {
        PublishOutcome::Published { .. } => {}
        PublishOutcome::Refused { validation } => {
            tracing::error!(
                organisation = %tenant,
                issues = ?validation.issues,
                "the default placed-call flow was refused by the validator, so it was not applied"
            );
            return Err(Error::Invalid(flows::refusal_message(&validation)));
        }
    }
    transaction.commit().await?;
    Ok(PlacedFlow {
        id,
        name: choice.name,
    })
}

/// Set the organisation's flow of the request's name to the request's settings, as a new published version of
/// it, so the version it replaces stays as it was and a call that entered it keeps it.
///
/// **The flow is made again from the request**, so it ends with exactly the shape [`apply`] makes: an edit an
/// administrator made and published (another block, another cable) does not survive. An edit nobody published
/// is not discarded for them: [`Error::DraftPending`] while the draft differs from the live version, as
/// `amend_inbound` refuses, decided after the unchanged check. The request names every setting, as the one that made it did.
///
/// [`Amended::Unchanged`] and nothing written when the live version already is what the request makes, so a
/// retry is safe. [`Error::NotFound`] when the organisation has no flow of that name. Otherwise refused as
/// [`apply`] is.
pub async fn amend(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    request: &PlacedFlowRequest,
) -> Result<(PlacedFlow, Amended)> {
    tenants::get(database, tenant).await?;
    let directory = directory::load(database, tenant, jiff::Timestamp::now()).await?;
    let choice = request.resolve(&directory)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_organisation(&transaction, tenant).await?;
    let id = flows::id_by_name(&transaction, tenant, &choice.name)
        .await?
        .ok_or(Error::NotFound("default placed-call flow"))?;
    let flow = build(&choice);
    check_extras(&choice, &flow, &directory)?;
    let row = transaction
        .query_one(
            "SELECT live_version, draft::text FROM flows WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?;
    let live: Option<i32> = row.get(0);
    let draft: Flow =
        serde_json::from_str(&row.get::<_, String>(1)).map_err(|error| Error::Corrupt {
            what: "flow",
            reason: error.to_string(),
        })?;
    if let Some(version) = live {
        let stored: String = transaction
            .query_one(
                "SELECT document::text FROM flow_versions
                 WHERE flow_id = $1::text::uuid AND version = $2",
                &[&id.as_str(), &version],
            )
            .await?
            .get(0);
        let current: Flow = serde_json::from_str(&stored).map_err(|error| Error::Corrupt {
            what: "flow version",
            reason: error.to_string(),
        })?;
        if current == flow {
            return Ok((
                PlacedFlow {
                    id,
                    name: choice.name,
                },
                Amended::Unchanged { version },
            ));
        }
        flows::refuse_pending_draft(&choice.name, &draft, &current)?;
    }
    let revision = flows::replace_draft_in(&transaction, tenant, &id, &flow).await?;
    match flows::publish_in(
        &transaction,
        Actor::Operator(by),
        tenant,
        &id,
        revision,
        &directory,
    )
    .await?
    {
        PublishOutcome::Published { version, .. } => {
            crate::audit::record(
                &transaction,
                Some(tenant),
                Actor::Operator(by),
                "flow.placed_call_flow_set",
                &format!("{} version {version}", choice.name),
            )
            .await?;
            transaction.commit().await?;
            Ok((
                PlacedFlow {
                    id,
                    name: choice.name,
                },
                Amended::Published { version },
            ))
        }
        PublishOutcome::Refused { validation } => {
            tracing::error!(
                organisation = %tenant,
                issues = ?validation.issues,
                "the default placed-call flow was refused by the validator, so it was not amended"
            );
            Err(Error::Invalid(flows::refusal_message(&validation)))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use crate::flow_extras::FlowExtras;
    use siphon_pbx_flow::directory::StaticDirectory;
    use siphon_pbx_flow::executor::{Command, Outcome};
    use siphon_pbx_flow::sim::{AttachmentAnswer, BotAnswer, Scenario, Simulation, simulate};
    use siphon_pbx_flow::validate::{Severity, validate};

    use super::*;

    const OWN_BOT: &str = "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";
    const PROMPT: &str = "5b0c3f7e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";

    fn organisation() -> StaticDirectory {
        StaticDirectory::new()
            .with_voice_bot(OWN_BOT)
            .with_deployment_voice_bot("operator-bot")
            .with_prompt(PROMPT, 3_000)
    }

    fn request(voice_bot: &str) -> PlacedFlowRequest {
        PlacedFlowRequest {
            voice_bot: Some(voice_bot.to_owned()),
            announcement: None,
            max_secs: None,
            name: None,
            pool: None,
            listen: None,
        }
    }

    fn choice(announcement: bool) -> DefaultPlacedFlow {
        DefaultPlacedFlow {
            name: FLOW_NAME.to_owned(),
            voice_bot: Some(VoiceBotId::from("operator")),
            pool: None,
            listen: None,
            announcement: announcement.then(|| PromptId::from(PROMPT)),
            max_secs: 900,
        }
    }

    /// The flow run as a call this PBX placed, which the number has answered, labelled by the placing system.
    /// (The label is the call's, not the document's: the executor carries it into the bot's brief, which
    /// `siphon-pbx-control`'s placed-call tests read.)
    fn placed(flow: &Flow, recording: Option<AttachmentAnswer>, bot: BotAnswer) -> Simulation {
        let mut scenario: Scenario = serde_json::from_value(serde_json::json!({
            "start": "2026-12-17T10:00:00Z",
            "caller_number": "+15550142",
            "dialled_number": "+15550177",
            "answered_on_arrival": true,
        }))
        .expect("scenario");
        scenario.recording = recording;
        scenario.bot = Some(bot);
        simulate(Arc::new(flow.clone()), &organisation(), &scenario).expect("simulation")
    }

    fn hung_up_at(simulation: &Simulation) -> String {
        match &simulation.outcome {
            Outcome::HungUp { node } => node.to_string(),
            other => panic!("expected a hang-up, got {other:?}"),
        }
    }

    fn commands(simulation: &Simulation) -> Vec<&'static str> {
        simulation
            .commands
            .iter()
            .filter_map(|timed| match &timed.command {
                Command::Play { .. } => Some("play"),
                Command::StartCallRecording { .. } => Some("record"),
                Command::StartVoiceBot { .. } => Some("bot"),
                _ => None,
            })
            .collect()
    }

    /// The port the call left the record step by.
    fn record_left_by(simulation: &Simulation) -> Option<String> {
        simulation
            .trace
            .iter()
            .find_map(|entry| match (&entry.node, &entry.step) {
                (Some(node), siphon_pbx_flow::executor::Step::Left { port, .. })
                    if node.as_str() == RECORD =>
                {
                    Some(port.to_string())
                }
                _ => None,
            })
    }

    #[test]
    fn the_flow_validates_with_and_without_an_announcement() {
        for announcement in [false, true] {
            let flow = build(&choice(announcement));
            let validation = validate(&flow, &organisation());
            assert!(validation.is_publishable(), "{:#?}", validation.issues);
            assert!(
                validation
                    .issues
                    .iter()
                    .all(|issue| issue.severity != Severity::Error),
                "{:#?}",
                validation.issues
            );
            assert_eq!(
                flow.direction(),
                Some(siphon_pbx_flow::model::FlowDirection::Outbound)
            );
        }
    }

    #[test]
    fn a_placed_call_hears_the_announcement_then_is_recorded_then_reaches_the_bot() {
        let flow = build(&choice(true));
        let simulation = placed(&flow, None, BotAnswer::Finishes { after_ms: 5_000 });
        assert_eq!(commands(&simulation), ["play", "record", "bot"]);
        assert_eq!(hung_up_at(&simulation), FINISHED);
        // The control: with no announcement chosen nothing is played, and the rest is the same.
        let flow = build(&choice(false));
        let simulation = placed(&flow, None, BotAnswer::Finishes { after_ms: 5_000 });
        assert_eq!(commands(&simulation), ["record", "bot"]);
        assert_eq!(hung_up_at(&simulation), FINISHED);
    }

    #[test]
    fn a_call_that_cannot_be_recorded_leaves_the_record_step_by_failed_and_is_still_served() {
        let flow = build(&choice(true));
        // The control: a recording the engine takes leaves by next.
        let recorded = placed(&flow, None, BotAnswer::Finishes { after_ms: 5_000 });
        assert_eq!(record_left_by(&recorded).as_deref(), Some(port::NEXT));
        for answer in [
            AttachmentAnswer::Refused {
                reason: "the media engine would not record".to_owned(),
            },
            // Never answered is the step's own deadline.
            AttachmentAnswer::Never,
        ] {
            let simulation = placed(
                &flow,
                Some(answer.clone()),
                BotAnswer::Finishes { after_ms: 5_000 },
            );
            assert_eq!(
                record_left_by(&simulation).as_deref(),
                Some(port::FAILED),
                "{answer:?}"
            );
            assert_eq!(commands(&simulation), ["play", "record", "bot"]);
            assert_eq!(hung_up_at(&simulation), FINISHED, "{answer:?}");
        }
    }

    #[test]
    fn a_bot_that_cannot_serve_the_call_leaves_by_unavailable_and_the_call_is_hung_up() {
        let flow = build(&choice(true));
        for answer in [
            BotAnswer::Unavailable {
                reason: "the bot's socket would not open".to_owned(),
            },
            BotAnswer::Silent,
        ] {
            let simulation = placed(&flow, None, answer.clone());
            assert_eq!(hung_up_at(&simulation), NO_BOT, "{answer:?}");
        }
    }

    #[test]
    fn every_port_of_every_block_is_led_somewhere_but_the_voice_blocks_transferred() {
        for announcement in [false, true] {
            let flow = build(&choice(announcement));
            for node in &flow.nodes {
                for port_name in node.block.ports() {
                    let optional = node.block.optional_ports().contains(&port_name);
                    let wired = flow
                        .edges
                        .iter()
                        .any(|edge| edge.from == node.id && edge.port == port_name);
                    assert!(
                        wired || optional,
                        "{}.{port_name} is neither wired nor optional",
                        node.id
                    );
                }
            }
        }
    }

    #[test]
    fn the_settings_land_in_the_flow() {
        let flow = build(&choice(true));
        let bot = flow
            .nodes
            .iter()
            .find_map(|node| match &node.block {
                Block::VoiceBot(bot) => Some(bot),
                _ => None,
            })
            .expect("a voice block");
        assert_eq!(bot.bot, Some(VoiceBotId::from("operator")));
        assert_eq!(bot.max_secs, 900);
        let recording = flow
            .nodes
            .iter()
            .find_map(|node| match &node.block {
                Block::RecordCall(record) => Some(record),
                _ => None,
            })
            .expect("a record step");
        assert_eq!(recording.max_secs, RECORDING_MAX_SECS);
        assert_eq!(recording.announcement, None);
    }

    #[test]
    fn a_request_is_checked_field_by_field_and_each_refusal_names_its_field() {
        let directory = organisation();
        // The controls: the operator's bot and the organisation's own are both taken, with the defaults.
        let resolved = request("operator").resolve(&directory).expect("operator");
        assert_eq!(resolved.name, FLOW_NAME);
        assert_eq!(resolved.max_secs, DEFAULT_VOICE_SECS);
        assert_eq!(resolved.announcement, None);
        request(OWN_BOT).resolve(&directory).expect("own bot");
        let mut full = request(OWN_BOT);
        full.announcement = Some(PROMPT.to_owned());
        full.max_secs = Some(14_400);
        full.name = Some("Calls to our own bot".to_owned());
        let resolved = full.resolve(&directory).expect("full");
        assert_eq!(resolved.name, "Calls to our own bot");
        assert_eq!(resolved.announcement, Some(PromptId::from(PROMPT)));
        assert_eq!(resolved.max_secs, 14_400);

        let invalid = |request: PlacedFlowRequest, field: &str| match request.resolve(&directory) {
            Err(Error::Invalid(message)) => {
                assert!(message.starts_with(field), "{message}");
            }
            other => panic!("expected {field} refused, got {other:?}"),
        };
        invalid(request("some-other-bot"), "voice_bot");
        let mut unknown_prompt = request("operator");
        unknown_prompt.announcement = Some("not-a-prompt".to_owned());
        invalid(unknown_prompt, "announcement");
        for seconds in [0, -1, 14_401, i64::MAX] {
            let mut limit = request("operator");
            limit.max_secs = Some(seconds);
            invalid(limit, "max_secs");
        }
        let mut blank = request("operator");
        blank.name = Some("  ".to_owned());
        invalid(blank, "name");
        let mut long = request("operator");
        long.name = Some("x".repeat(81));
        invalid(long, "name");
        // The operator's bot is refused as a deployment matter when there is none.
        assert!(matches!(
            request("operator").resolve(&StaticDirectory::new()),
            Err(Error::NoDeploymentVoiceBot)
        ));
    }

    #[test]
    fn a_request_reads_its_defaults_and_refuses_what_it_does_not_know() {
        let read: PlacedFlowRequest =
            serde_json::from_str(r#"{"voice_bot":"operator"}"#).expect("minimal body");
        assert_eq!(read, request("operator"));
        // A body with neither a bot nor a pool reads, and is refused by `resolve` naming `voice_bot`.
        let empty: PlacedFlowRequest = serde_json::from_str("{}").expect("an empty body reads");
        assert!(
            matches!(empty.resolve(&organisation()), Err(Error::Invalid(message)) if message.starts_with("voice_bot"))
        );
        assert!(
            serde_json::from_str::<PlacedFlowRequest>(r#"{"voice_bot":"operator","record":true}"#)
                .is_err()
        );
    }

    const OTHER_BOT: &str = "1b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";

    fn pool() -> BotPool {
        serde_json::from_value(serde_json::json!({
            "rule": "percentage",
            "members": [
                { "bot": OWN_BOT, "weight": 3, "max_concurrent": 5 },
                { "bot": OTHER_BOT, "weight": 1 }
            ]
        }))
        .expect("a pool")
    }

    fn two_bots() -> StaticDirectory {
        organisation().with_voice_bot(OTHER_BOT)
    }

    #[test]
    fn a_pool_takes_the_place_of_the_bot_and_a_bot_beside_it_or_neither_is_refused() {
        let pooled = PlacedFlowRequest {
            voice_bot: None,
            pool: Some(pool()),
            ..request("operator")
        };
        let choice = pooled.resolve(&two_bots()).expect("a pool alone");
        let flow = build(&choice);
        let Block::VoiceBot(block) = &flow.nodes[flow.nodes.len() - 3].block else {
            panic!("a voice block");
        };
        assert_eq!(block.bot, None);
        assert_eq!(block.pool, Some(pool()));
        assert!(validate(&flow, &two_bots()).is_publishable());
        FlowExtras {
            pool: choice.pool.clone(),
            listen: None,
        }
        .check(&flow, &two_bots())
        .expect("accepted");
        // Both, and neither, are refused naming their field.
        let both = PlacedFlowRequest {
            pool: Some(pool()),
            ..request("operator")
        };
        assert!(
            matches!(both.resolve(&two_bots()), Err(Error::Invalid(message)) if message.starts_with("pool"))
        );
    }

    #[test]
    fn a_listener_is_the_first_block_after_the_entry_and_the_call_carries_on_through_both_its_ports()
     {
        let listening = PlacedFlowRequest {
            listen: Some(
                serde_json::from_value(serde_json::json!({ "bot": OWN_BOT })).expect("a listener"),
            ),
            ..request("operator")
        };
        let choice = listening.resolve(&organisation()).expect("resolved");
        let flow = build(&choice);
        assert!(validate(&flow, &organisation()).is_publishable());
        let entry = NodeId::from(ENTRY);
        let listener = flow
            .next(&entry, &port::NEXT.into())
            .expect("the entry leads on")
            .clone();
        assert!(matches!(
            flow.nodes
                .iter()
                .find(|node| node.id == listener)
                .map(|node| &node.block),
            Some(Block::Listen(_))
        ));
        let after_next = flow.next(&listener, &port::NEXT.into());
        assert_eq!(after_next.map(NodeId::as_str), Some(RECORD));
        assert_eq!(flow.next(&listener, &port::FAILED.into()), after_next);
        // Without the field the flow is what it always was.
        let plain = request("operator").resolve(&organisation()).expect("plain");
        assert_eq!(build(&plain).nodes.len(), flow.nodes.len() - 1);
    }
}
