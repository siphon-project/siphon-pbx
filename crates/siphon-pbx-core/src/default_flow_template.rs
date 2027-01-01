//! The flow the operator makes the deployment's default-flow template.
//!
//! By default every organisation's default flow is the one `new_organisation_flow` builds in code. An operator
//! who wants something else (a notice, a recording step, a prepared bot, a remote announcement) draws it once,
//! in an organisation, publishes it, and makes **that flow's live version** the template: from then on every
//! default flow (a new organisation's, the one the operator applies to an existing organisation, the one the
//! operator brings organisations up to, the one that replaces an organisation's) is a copy of it.
//!
//! **A snapshot, not a link.** What is stored is the document as it was published when the operator chose it,
//! with the ids of where it came from kept as facts. Editing or republishing the source changes nothing until the
//! operator chooses again, and an organisation made from the template is behind the moment the template changes
//! (its version is `template/<sha256 of the document>`).
//!
//! **Only a flow that means the same in every organisation can be one.** [`check`] is the whole rule, and it
//! is pure: one entry, the organisation's catch-all; every outside thing a block names is something every
//! organisation has by the operator's hand (the operator's announcement endpoint, the
//! operator's recording notice) and nothing that is one organisation's own (an extension, a mailbox, a
//! schedule, a toggle, a queue, a trunk, another flow, a transfer destination, a prompt it uploaded); a voice
//! block names no bot, so it reaches the operator's bot while the organisation has none of its own and the
//! organisation's own once it adds one; and
//! what a bot is told never names the organisation it was drawn in, but says `{organisation}` where the name
//! belongs, which [`instantiate`] fills in.
//!
//! **The notice is the organisation's own copy.** A template that plays the recording notice names the source
//! organisation's copy of it, recognised by its audio's digest being the operator's notice's. An organisation
//! created from it gets a copy of its own (the prompt an organisation created with recording on has), and every
//! prompt the template names is that copy.

use std::collections::BTreeSet;

use serde::Serialize;
use siphon_pbx_flow::directory::StaticDirectory;
use siphon_pbx_flow::ids::{AnnouncementEndpointId, NodeId, PromptId, VoiceBotId};
use siphon_pbx_flow::model::{Block, Flow, Inbound, Reference};
use siphon_pbx_flow::validate::validate;
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;
use crate::{FlowId, TenantId, deployment_announcement_endpoint, deployment_voice_bot, tenants};

/// What a bot is told where the organisation's name belongs.
pub const PLACEHOLDER: &str = "{organisation}";

/// Why a flow cannot be the template, as a machine reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RefusalCode {
    /// The flow has no entry block.
    NoEntry,
    /// The flow has more than one entry block.
    SeveralEntries,
    /// The entry is an outbound one: a template is what an organisation's inbound calls enter.
    OutboundEntry,
    /// The inbound block does not take the organisation's catch-all.
    NotCatchAll,
    /// The inbound block names numbers or blocks of numbers, which are one organisation's.
    NumbersClaimed,
    /// A remote announcement names an endpoint that is not the deployment's.
    ForeignAnnouncementEndpoint,
    /// A block plays a prompt that is not the organisation's copy of the operator's recording notice.
    ForeignPrompt,
    /// A voice block names a bot. A template's bot blocks name none, so each organisation reaches the operator's
    /// bot while it has none of its own and its own once it adds one.
    BotNamed,
    NamesExtension,
    NamesMailbox,
    NamesSchedule,
    NamesToggle,
    NamesQueue,
    NamesTrunk,
    NamesFlow,
    NamesTransferDestination,
    /// What a bot is told, or a block's label, holds the source organisation's own name.
    NamesOrganisation,
    /// The flow is refused by the ordinary validator even against an organisation that has only what the
    /// operator provides.
    DoesNotValidate,
}

/// One reason a flow cannot be the template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Refusal {
    pub code: RefusalCode,
    /// In words, naming the kind of thing and the block.
    pub message: String,
    /// The block it is about, when it is about one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<NodeId>,
}

/// What the deployment provides every organisation, which is all a template may name.
#[derive(Debug, Clone, Copy)]
pub struct Provided<'a> {
    /// The operator's announcement endpoint, while one is set.
    pub announcement_endpoint: Option<&'a AnnouncementEndpointId>,
    /// The prompts of the organisation the flow is from that are its copy of the operator's recording notice.
    pub notice_prompts: &'a BTreeSet<PromptId>,
}

/// The reasons in one line, for a message that has room for one.
pub fn summary(refusals: &[Refusal]) -> String {
    refusals
        .iter()
        .map(|found| found.message.as_str())
        .collect::<Vec<_>>()
        .join("; ")
}

fn refusal(code: RefusalCode, node: &NodeId, message: String) -> Refusal {
    Refusal {
        code,
        message,
        node: Some(node.clone()),
    }
}

/// The bot a voice block names, for the blocks that have one: `Some(None)` is a block that names none.
fn named_bot(block: &Block) -> Option<Option<&VoiceBotId>> {
    match block {
        Block::VoiceBot(block) => Some(block.bot.as_ref()),
        Block::PrepareVoiceBot(block) => Some(block.bot.as_ref()),
        Block::VoiceMenu(block) => Some(block.bot.as_ref()),
        _ => None,
    }
}

/// Every piece of free text of a block that leaves the organisation or is shown beside it: what a bot is told,
/// what each spoken option means, and the label.
fn texts(node: &siphon_pbx_flow::model::Node) -> Vec<(&'static str, &str)> {
    let mut found = Vec::new();
    match &node.block {
        Block::VoiceBot(block) => {
            found.push(("the voice bot's instructions", block.instructions.as_str()))
        }
        Block::VoiceMenu(block) => {
            found.push(("the voice bot's instructions", block.instructions.as_str()));
            for option in &block.options {
                found.push(("a spoken option's description", option.description.as_str()));
            }
        }
        _ => {}
    }
    if let Some(label) = &node.label {
        found.push(("the block's label", label.as_str()));
    }
    found
}

/// Whether `flow` can be the template, and if it cannot, every reason why, so the operator fixes them in one go.
/// Empty means accepted. `source_name` is the name of the organisation the flow is from.
pub fn check(flow: &Flow, source_name: &str, provided: &Provided<'_>) -> Vec<Refusal> {
    let mut refusals = Vec::new();
    let entries: Vec<_> = flow.entries().collect();
    match entries.as_slice() {
        [] => refusals.push(Refusal {
            code: RefusalCode::NoEntry,
            message: "the flow has no entry block".to_owned(),
            node: None,
        }),
        [entry] => match &entry.block {
            Block::Inbound(Inbound {
                numbers,
                ranges,
                catch_all,
            }) => {
                if !numbers.is_empty() || !ranges.is_empty() {
                    refusals.push(refusal(
                        RefusalCode::NumbersClaimed,
                        &entry.id,
                        format!(
                            "the entry block \u{201c}{}\u{201d} claims numbers by name, which are one organisation's: a template takes the catch-all and nothing else",
                            entry.id
                        ),
                    ));
                }
                if !catch_all {
                    refusals.push(refusal(
                        RefusalCode::NotCatchAll,
                        &entry.id,
                        format!(
                            "the entry block \u{201c}{}\u{201d} does not take the organisation's catch-all, which is the only way a template is reached",
                            entry.id
                        ),
                    ));
                }
            }
            _ => refusals.push(refusal(
                RefusalCode::OutboundEntry,
                &entry.id,
                format!(
                    "the entry block \u{201c}{}\u{201d} is an outbound one: a template is what an organisation's inbound calls enter",
                    entry.id
                ),
            )),
        },
        _ => refusals.push(Refusal {
            code: RefusalCode::SeveralEntries,
            message: format!("the flow has {} entry blocks, a template has one", entries.len()),
            node: None,
        }),
    }
    for node in &flow.nodes {
        if matches!(named_bot(&node.block), Some(Some(_))) {
            refusals.push(refusal(
                RefusalCode::BotNamed,
                &node.id,
                format!(
                    "the voice block \u{201c}{}\u{201d} names a bot: a template's bot blocks name no bot, so each organisation reaches the operator's bot",
                    node.id
                ),
            ));
        }
        for reference in node.block.references() {
            let (code, kind, ours) = match reference {
                // Said once, above, as the block naming a bot.
                Reference::VoiceBot(_) => continue,
                Reference::AnnouncementEndpoint(endpoint) => (
                    RefusalCode::ForeignAnnouncementEndpoint,
                    "an announcement endpoint",
                    provided.announcement_endpoint == Some(endpoint),
                ),
                Reference::Prompt(prompt) => (
                    RefusalCode::ForeignPrompt,
                    "a prompt",
                    provided.notice_prompts.contains(prompt),
                ),
                Reference::Extension(_) => (RefusalCode::NamesExtension, "an extension", false),
                Reference::Mailbox(_) => (RefusalCode::NamesMailbox, "a mailbox", false),
                Reference::Schedule(_) => (RefusalCode::NamesSchedule, "a schedule", false),
                Reference::Toggle(_) => (RefusalCode::NamesToggle, "a toggle", false),
                Reference::Queue(_) => (RefusalCode::NamesQueue, "a queue", false),
                Reference::Trunk(_) => (RefusalCode::NamesTrunk, "a trunk", false),
                Reference::Flow(_) => (RefusalCode::NamesFlow, "another flow", false),
                Reference::TransferDestination(_) => (
                    RefusalCode::NamesTransferDestination,
                    "a transfer destination",
                    false,
                ),
            };
            if ours {
                continue;
            }
            let why = match code {
                RefusalCode::ForeignAnnouncementEndpoint => {
                    "only the operator's announcement endpoint is the same in every organisation"
                }
                RefusalCode::ForeignPrompt => {
                    "only the organisation's copy of the operator's recording notice is the same in every organisation"
                }
                _ => "it belongs to the one organisation",
            };
            refusals.push(refusal(
                code,
                &node.id,
                format!("the block \u{201c}{}\u{201d} names {kind}: {why}", node.id),
            ));
        }
        if !source_name.trim().is_empty() {
            let wanted = source_name.to_lowercase();
            for (what, text) in texts(node) {
                if text.to_lowercase().contains(&wanted) {
                    refusals.push(refusal(
                        RefusalCode::NamesOrganisation,
                        &node.id,
                        format!(
                            "{what} (block \u{201c}{}\u{201d}) name {source_name}; write {PLACEHOLDER} instead so each organisation's bot names its own",
                            node.id
                        ),
                    ));
                }
            }
        }
    }
    refusals
}

/// The prompts of `flow` that are not the same in every organisation can only be the notice, so a template that
/// names any needs the operator's notice copied into the organisation it is made for.
pub fn uses_notice(flow: &Flow) -> bool {
    flow.references()
        .iter()
        .any(|reference| matches!(reference, Reference::Prompt(_)))
}

fn fill(text: &mut String, organisation_name: &str) {
    if text.contains(PLACEHOLDER) {
        *text = text.replace(PLACEHOLDER, organisation_name);
    }
}

/// The flow an organisation gets from the template: a copy with `{organisation}` replaced by its name wherever a
/// bot is told something, and every prompt replaced by `notice`, the organisation's own copy of the recording
/// notice (`None` where the template names no prompt).
pub fn instantiate(template: &Flow, organisation_name: &str, notice: Option<&PromptId>) -> Flow {
    let mut flow = template.clone();
    for node in &mut flow.nodes {
        if let Some(label) = &mut node.label {
            fill(label, organisation_name);
        }
        match &mut node.block {
            Block::VoiceBot(block) => fill(&mut block.instructions, organisation_name),
            Block::VoiceMenu(block) => {
                fill(&mut block.instructions, organisation_name);
                for option in &mut block.options {
                    fill(&mut option.description, organisation_name);
                }
            }
            Block::Announcement(block) => {
                if let Some(notice) = notice {
                    block.prompt = notice.clone();
                }
            }
            Block::RecordCall(block) => {
                if let (Some(prompt), Some(notice)) = (&mut block.announcement, notice) {
                    *prompt = notice.clone();
                }
            }
            Block::IvrMenu(block) => {
                if let Some(notice) = notice {
                    block.prompt = notice.clone();
                    if let Some(prompt) = &mut block.invalid_prompt {
                        *prompt = notice.clone();
                    }
                }
            }
            _ => {}
        }
    }
    flow
}

/// The template as stored, with where it came from.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DefaultFlowTemplate {
    pub source_organisation_id: TenantId,
    pub source_flow_id: FlowId,
    /// The version of the source flow that was live when the template was taken.
    pub source_version: i32,
    /// The SHA-256, in hex, of the document as the database holds it.
    pub sha256: String,
    /// What a default flow made from it records as its version: `template/<sha256>`.
    pub version: String,
    pub set_at: jiff::Timestamp,
    /// The operator who chose it, by name as they were then.
    pub set_by: String,
    pub document: Flow,
}

const COLUMNS: &str =
    "document::text, encode(document_sha256, 'hex'), source_organisation_id::text,
                       source_flow_id::text, source_version, set_by_name, set_at";

fn from_row(row: &Row) -> Result<DefaultFlowTemplate> {
    let document: String = row.get(0);
    let sha256: String = row.get(1);
    Ok(DefaultFlowTemplate {
        document: serde_json::from_str(&document).map_err(|error| Error::Corrupt {
            what: "default flow template",
            reason: error.to_string(),
        })?,
        version: version_of(&sha256),
        sha256,
        source_organisation_id: TenantId::new(row.get::<_, String>(2)),
        source_flow_id: FlowId::new(row.get::<_, String>(3)),
        source_version: row.get(4),
        set_by: row.get(5),
        set_at: crate::time::timestamp(row.get::<_, std::time::SystemTime>(6))?,
    })
}

/// The version a default flow made from a template with this digest records.
pub fn version_of(sha256: &str) -> String {
    format!("template/{sha256}")
}

/// The template, on a connection or inside a transaction, or `None` while there is none.
pub(crate) async fn fetch(client: &impl GenericClient) -> Result<Option<DefaultFlowTemplate>> {
    client
        .query_opt(
            &format!("SELECT {COLUMNS} FROM deployment_default_flow_template"),
            &[],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

/// The template, or `None` while there is none.
pub async fn get(database: &Database) -> Result<Option<DefaultFlowTemplate>> {
    let connection = database.get().await?;
    fetch(&*connection).await
}

/// What a template is validated against when it is chosen: an organisation that has nothing but what the
/// operator provides, so what passes is exactly what every organisation can run.
fn provided_directory(
    bot: &VoiceBotId,
    endpoint: Option<&AnnouncementEndpointId>,
    notice_prompts: &BTreeSet<PromptId>,
    notice_duration_ms: u64,
) -> StaticDirectory {
    let mut directory = StaticDirectory::new().with_deployment_voice_bot(bot.clone());
    if let Some(endpoint) = endpoint {
        directory = directory.with_announcement_endpoint(endpoint.clone());
    }
    for prompt in notice_prompts {
        directory = directory.with_prompt(prompt.clone(), notice_duration_ms);
    }
    directory
}

/// Make the live version of `flow` of `organisation` the template.
///
/// **What is taken is the live version, as published**, never the draft. Refused: `Error::NotFound` for an
/// organisation or flow that is not there; `Error::NoDeploymentVoiceBot` while the deployment has no bot (a
/// template names it); `Error::Invalid` for a flow with no published version; `Error::TemplateRefused` with every
/// reason when [`check`] (or the validator, against an organisation with only what the operator provides) says
/// no. Nothing is written for a refusal. Audited.
pub async fn set(
    database: &Database,
    by: &SessionOperator,
    organisation: &TenantId,
    flow: &FlowId,
) -> Result<DefaultFlowTemplate> {
    let tenant = tenants::get(database, organisation).await?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Held, so the bot cannot change between the check and the write.
    let start = deployment_voice_bot::current_default(&transaction)
        .await?
        .ok_or(Error::NoDeploymentVoiceBot)?;
    if !crate::is_uuid(flow.as_str()) {
        return Err(Error::NotFound("flow"));
    }
    let live = transaction
        .query_opt(
            "SELECT flows.name, flows.live_version, flow_versions.document::text
             FROM flows
             LEFT JOIN flow_versions ON flow_versions.flow_id = flows.id
                                    AND flow_versions.version = flows.live_version
             WHERE flows.tenant_id = $1::text::uuid AND flows.id = $2::text::uuid",
            &[&organisation.as_str(), &flow.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("flow"))?;
    let name: String = live.get(0);
    let (Some(version), Some(stored)) = (
        live.get::<_, Option<i32>>(1),
        live.get::<_, Option<String>>(2),
    ) else {
        return Err(Error::Invalid(format!(
            "the flow \u{201c}{name}\u{201d} has no published version, and a template is a flow's live version: publish it first"
        )));
    };
    let document: Flow = serde_json::from_str(&stored).map_err(|error| Error::Corrupt {
        what: "flow version",
        reason: error.to_string(),
    })?;
    let notice = deployment_voice_bot::stored_notice(&transaction).await?;
    let notice_prompts: BTreeSet<PromptId> = match &notice {
        Some(_) => transaction
            .query(
                "SELECT prompts.id::text FROM prompts
                 WHERE prompts.tenant_id = $1::text::uuid
                   AND prompts.audio_sha256 = (SELECT notice_audio_sha256 FROM deployment_voice_bot)",
                &[&organisation.as_str()],
            )
            .await?
            .iter()
            .map(|row| PromptId::from(row.get::<_, String>(0)))
            .collect(),
        None => BTreeSet::new(),
    };
    let bot = VoiceBotId::from(start.bot.as_str());
    let endpoint = deployment_announcement_endpoint::fetch_id(&transaction).await?;
    let mut refusals = check(
        &document,
        &tenant.organisation.name,
        &Provided {
            announcement_endpoint: endpoint.as_ref(),
            notice_prompts: &notice_prompts,
        },
    );
    if refusals.is_empty() {
        let directory = provided_directory(
            &bot,
            endpoint.as_ref(),
            &notice_prompts,
            notice
                .as_ref()
                .and_then(|audio| u64::try_from(audio.duration_ms).ok())
                .unwrap_or(0),
        );
        let validation = validate(&document, &directory);
        if !validation.is_publishable() {
            refusals.push(Refusal {
                code: RefusalCode::DoesNotValidate,
                message: format!(
                    "against an organisation that has only what the operator provides, the flow is refused: {}",
                    crate::flows::refusal_message(&validation)
                ),
                node: None,
            });
        }
    }
    if !refusals.is_empty() {
        tracing::error!(
            organisation = %organisation,
            %flow,
            reasons = refusals.len(),
            "a flow was refused as the default flow template"
        );
        return Err(Error::TemplateRefused(refusals));
    }
    let text = serde_json::to_string(&document).map_err(|error| Error::Corrupt {
        what: "default flow template",
        reason: error.to_string(),
    })?;
    transaction
        .execute("DELETE FROM deployment_default_flow_template", &[])
        .await?;
    transaction
        .execute(
            "INSERT INTO deployment_default_flow_template
                 (document, document_sha256, source_organisation_id, source_flow_id, source_version,
                  set_by_operator_id, set_by_name)
             SELECT snapshot.document, sha256(convert_to(snapshot.document::text, 'UTF8')),
                    $2::text::uuid, $3::text::uuid, $4, $5::text::uuid, $6
             FROM (SELECT $1::text::jsonb AS document) AS snapshot",
            &[
                &text,
                &organisation.as_str(),
                &flow.as_str(),
                &version,
                &by.operator_id.as_str(),
                &by.name,
            ],
        )
        .await?;
    let stored = fetch(&transaction)
        .await?
        .ok_or(Error::NotFound("default flow template"))?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "default_flow_template.set",
        &format!("{} version {version}, {}", name, stored.version),
    )
    .await?;
    transaction.commit().await?;
    Ok(stored)
}

/// Clear the template: the default flow is the built-in one again. `Error::NotFound` when there is none. Audited.
pub async fn clear(database: &Database, by: &SessionOperator) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let removed = transaction
        .query_opt(
            "DELETE FROM deployment_default_flow_template RETURNING encode(document_sha256, 'hex')",
            &[],
        )
        .await?
        .ok_or(Error::NotFound("default flow template"))?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "default_flow_template.cleared",
        &version_of(&removed.get::<_, String>(0)),
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Refuse, inside the transaction removing the operator's announcement endpoint, while the template names it:
/// the template would be left naming something that is gone, and every default flow made from it refused. The
/// way out is said (clear the template, or choose another). The bot is never named by a template.
pub(crate) async fn refuse_while_named(client: &impl GenericClient, endpoint: &str) -> Result<()> {
    let Some(template) = fetch(client).await? else {
        return Ok(());
    };
    let named = template
        .document
        .references()
        .into_iter()
        .any(|reference| match reference {
            Reference::AnnouncementEndpoint(id) => id.as_str() == endpoint,
            _ => false,
        });
    if named {
        Err(Error::Conflict(
            "the default flow template names it: clear the template, or choose another flow, before removing it"
                .to_owned(),
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use siphon_pbx_flow::ids::{PortId, TransferDestinationName, TrunkId};
    use siphon_pbx_flow::model::{
        Announcement, CallerId, DialOut, DialTo, Edge, GoToFlow, Node, Position, PrepareVoiceBot,
        RecordCall, RemoteAnnouncement, SpokenOption, VoiceBot, VoiceMenu, port, variable,
    };
    use siphon_pbx_flow::numbers::NumberForm;
    use siphon_pbx_flow::validate::IssueCode;

    use super::*;

    const BOT: &str = "operator-bot";
    const ENDPOINT: &str = "operator-endpoint";
    const NOTICE: &str = "notice-copy";
    const SOURCE: &str = "Source Office";

    fn node(id: &str, block: Block) -> Node {
        Node {
            id: NodeId::from(id),
            position: Position { x: 0.0, y: 0.0 },
            label: None,
            block,
        }
    }

    fn edge(from: &str, port: &str, to: &str) -> Edge {
        Edge {
            from: NodeId::from(from),
            port: PortId::from(port),
            to: NodeId::from(to),
        }
    }

    fn inbound(numbers: &[&str], catch_all: bool) -> Block {
        Block::Inbound(Inbound {
            numbers: numbers.iter().map(|number| (*number).to_owned()).collect(),
            ranges: Vec::new(),
            catch_all,
        })
    }

    fn voice_bot(bot: Option<&str>, instructions: &str) -> Block {
        Block::VoiceBot(VoiceBot {
            bot: bot.map(VoiceBotId::from),
            pool: None,
            instructions: instructions.to_owned(),
            max_secs: 600,
            destinations: None,
        })
    }

    /// The shape the operator is expected to draw: prepare the bot while it rings, ask the operator's
    /// endpoint for an announcement, record the call, then the bot, with every way out a hang-up (a transferred
    /// caller is no longer the flow's, so that port leads nowhere).
    fn recorded_bot_flow() -> Flow {
        Flow {
            name: "Recorded bot".to_owned(),
            nodes: vec![
                node("in", inbound(&[], true)),
                node(
                    "prepare",
                    Block::PrepareVoiceBot(PrepareVoiceBot {
                        bot: None,
                        pool: None,
                        max_wait_secs: 10,
                    }),
                ),
                node(
                    "announce",
                    Block::RemoteAnnouncement(RemoteAnnouncement {
                        endpoint: AnnouncementEndpointId::from(ENDPOINT),
                    }),
                ),
                node(
                    "record",
                    Block::RecordCall(RecordCall {
                        announcement: None,
                        max_secs: 900,
                    }),
                ),
                node(
                    "bot",
                    voice_bot(None, "You answer the telephone for {organisation}."),
                ),
                node("done", Block::HangUp),
                node("down", Block::HangUp),
            ],
            edges: vec![
                edge("in", port::NEXT, "prepare"),
                edge("prepare", "ready", "announce"),
                edge("prepare", port::UNAVAILABLE, "announce"),
                edge("announce", port::NEXT, "record"),
                edge("announce", port::UNAVAILABLE, "record"),
                edge("record", port::NEXT, "bot"),
                edge("record", port::FAILED, "bot"),
                edge("bot", port::COMPLETED, "done"),
                edge("bot", port::UNAVAILABLE, "down"),
            ],
        }
    }

    fn notice_prompts() -> BTreeSet<PromptId> {
        BTreeSet::from([PromptId::from(NOTICE)])
    }

    fn refusals_of(flow: &Flow) -> Vec<Refusal> {
        let endpoint = AnnouncementEndpointId::from(ENDPOINT);
        let prompts = notice_prompts();
        check(
            flow,
            SOURCE,
            &Provided {
                announcement_endpoint: Some(&endpoint),
                notice_prompts: &prompts,
            },
        )
    }

    fn codes(flow: &Flow) -> Vec<RefusalCode> {
        refusals_of(flow).iter().map(|found| found.code).collect()
    }

    /// The positive control every refusal below leans on: the unmodified flow is accepted, and it is a flow
    /// the ordinary validator publishes against an organisation that has only what the operator provides.
    #[test]
    fn the_expected_recorded_bot_flow_is_accepted_and_validates_with_transferred_unconnected() {
        let flow = recorded_bot_flow();
        assert_eq!(refusals_of(&flow), Vec::new());
        let directory = provided_directory(
            &VoiceBotId::from(BOT),
            Some(&AnnouncementEndpointId::from(ENDPOINT)),
            &notice_prompts(),
            4_000,
        );
        let validation = validate(&flow, &directory);
        assert!(validation.issues.is_empty(), "{:#?}", validation.issues);
        assert!(validation.is_publishable());
        // Control for that control: without what the operator provides it is not publishable, so the
        // directory above is what makes it so.
        let nothing = validate(&flow, &StaticDirectory::new());
        assert!(!nothing.is_publishable());
    }

    /// A bot may send the caller to a person in every organisation the template is given to: the Dial out is
    /// over whichever outbound trunks each has, and names no number of its own.
    #[test]
    fn a_template_whose_bot_may_give_a_number_to_dial_is_accepted_over_every_outbound_trunk() {
        let mut flow = recorded_bot_flow();
        flow.nodes.push(node(
            "person",
            Block::DialOut(DialOut {
                trunks: Vec::new(),
                every_outbound_trunk: true,
                inbound_trunk_first: false,
                whatsapp: None,
                to: Some(DialTo::Variable {
                    name: variable::PREPARED_NUMBER.to_owned(),
                }),
                number: NumberForm::E164,
                caller_id: CallerId::Trunk,
                ring_secs: 30,
            }),
        ));
        flow.edges.push(edge("prepare", port::DIAL, "person"));
        for port in [port::NO_ANSWER, port::BUSY, port::REJECTED, port::NO_ROUTE] {
            flow.edges.push(edge("person", port, "down"));
        }
        assert_eq!(refusals_of(&flow), Vec::new());
        let directory = provided_directory(
            &VoiceBotId::from(BOT),
            Some(&AnnouncementEndpointId::from(ENDPOINT)),
            &notice_prompts(),
            4_000,
        );
        let validation = validate(&flow, &directory);
        assert!(validation.is_publishable(), "{:#?}", validation.issues);
        assert!(
            !validation
                .issues
                .iter()
                .any(|issue| issue.code == IssueCode::NoPreparedNumber),
            "{:#?}",
            validation.issues
        );
        // The control: named trunks are one organisation's own.
        if let Some(Block::DialOut(dial)) = flow.nodes.last_mut().map(|node| &mut node.block) {
            dial.every_outbound_trunk = false;
            dial.trunks = vec![TrunkId::from("carrier")];
        }
        assert!(!refusals_of(&flow).is_empty());
    }

    #[test]
    fn a_flow_with_no_entry_or_several_is_refused() {
        let mut none = recorded_bot_flow();
        none.nodes.retain(|node| node.id.as_str() != "in");
        none.edges.retain(|edge| edge.from.as_str() != "in");
        assert_eq!(codes(&none), [RefusalCode::NoEntry]);
        let mut two = recorded_bot_flow();
        two.nodes.push(node("again", inbound(&[], true)));
        assert_eq!(codes(&two), [RefusalCode::SeveralEntries]);
    }

    #[test]
    fn an_outbound_entry_is_refused_and_an_inbound_one_is_not() {
        let mut flow = recorded_bot_flow();
        flow.nodes[0].block = Block::Outbound;
        let found = refusals_of(&flow);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, RefusalCode::OutboundEntry);
        assert_eq!(found[0].node, Some(NodeId::from("in")));
        assert_eq!(refusals_of(&recorded_bot_flow()), Vec::new());
    }

    #[test]
    fn an_inbound_that_is_not_the_catch_all_or_names_numbers_is_refused() {
        let mut named = recorded_bot_flow();
        named.nodes[0].block = inbound(&["+15550100"], true);
        assert_eq!(codes(&named), [RefusalCode::NumbersClaimed]);
        let mut blocks = recorded_bot_flow();
        blocks.nodes[0].block = Block::Inbound(Inbound {
            numbers: Vec::new(),
            ranges: vec![siphon_pbx_flow::model::NumberRange {
                from: "15550140".to_owned(),
                to: "15550149".to_owned(),
            }],
            catch_all: true,
        });
        assert_eq!(codes(&blocks), [RefusalCode::NumbersClaimed]);
        let mut not_all = recorded_bot_flow();
        not_all.nodes[0].block = inbound(&[], false);
        assert_eq!(codes(&not_all), [RefusalCode::NotCatchAll]);
        let mut both = recorded_bot_flow();
        both.nodes[0].block = inbound(&["+15550100"], false);
        assert_eq!(
            codes(&both),
            [RefusalCode::NumbersClaimed, RefusalCode::NotCatchAll]
        );
        // The control: only the catch-all is accepted.
        assert_eq!(refusals_of(&recorded_bot_flow()), Vec::new());
    }

    #[test]
    fn an_endpoint_that_is_not_the_deployments_is_refused_by_the_kind_and_the_block() {
        let mut flow = recorded_bot_flow();
        flow.nodes[2].block = Block::RemoteAnnouncement(RemoteAnnouncement {
            endpoint: AnnouncementEndpointId::from("their-own-endpoint"),
        });
        let found = refusals_of(&flow);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, RefusalCode::ForeignAnnouncementEndpoint);
        assert_eq!(found[0].node, Some(NodeId::from("announce")));
        assert!(found[0].message.contains("announcement endpoint"));
        // The control: the deployment's own is accepted.
        assert_eq!(refusals_of(&recorded_bot_flow()), Vec::new());
    }

    #[test]
    fn an_announcement_endpoint_is_refused_when_the_deployment_has_none() {
        let prompts = notice_prompts();
        let found = check(
            &recorded_bot_flow(),
            SOURCE,
            &Provided {
                announcement_endpoint: None,
                notice_prompts: &prompts,
            },
        );
        assert_eq!(
            found.iter().map(|found| found.code).collect::<Vec<_>>(),
            [RefusalCode::ForeignAnnouncementEndpoint]
        );
    }

    #[test]
    fn a_prompt_is_accepted_only_as_the_organisations_copy_of_the_operators_notice() {
        let mut flow = recorded_bot_flow();
        flow.nodes.insert(
            4,
            node(
                "notice",
                Block::Announcement(Announcement {
                    prompt: PromptId::from(NOTICE),
                }),
            ),
        );
        // The control: the notice's copy is accepted, in an announcement and in the record step.
        assert_eq!(refusals_of(&flow), Vec::new());
        assert!(uses_notice(&flow));
        assert!(!uses_notice(&recorded_bot_flow()));
        flow.nodes[3].block = Block::RecordCall(RecordCall {
            announcement: Some(PromptId::from(NOTICE)),
            max_secs: 900,
        });
        assert_eq!(refusals_of(&flow), Vec::new());
        // Another prompt of the same organisation is not.
        flow.nodes[4].block = Block::Announcement(Announcement {
            prompt: PromptId::from("their-own-greeting"),
        });
        assert_eq!(codes(&flow), [RefusalCode::ForeignPrompt]);
        flow.nodes[3].block = Block::RecordCall(RecordCall {
            announcement: Some(PromptId::from("their-own-greeting")),
            max_secs: 900,
        });
        assert_eq!(
            codes(&flow),
            [RefusalCode::ForeignPrompt, RefusalCode::ForeignPrompt]
        );
    }

    #[test]
    fn everything_that_is_one_organisations_own_is_refused_by_kind_and_node() {
        use siphon_pbx_flow::ids::{ExtensionId, MailboxId, QueueId, ScheduleId, ToggleId};
        use siphon_pbx_flow::model::{
            ExtensionStatus, Override, QueueBlock, RingExtension, TimeSchedule, Voicemail,
            VoicemailTarget,
        };
        let cases: Vec<(&str, Block, RefusalCode, &str)> = vec![
            (
                "ring",
                Block::RingExtension(RingExtension {
                    extension: ExtensionId::from("204"),
                    timeout_secs: 20,
                }),
                RefusalCode::NamesExtension,
                "an extension",
            ),
            (
                "status",
                Block::ExtensionStatus(ExtensionStatus {
                    extensions: vec![ExtensionId::from("204")],
                    threshold_percent: 50,
                }),
                RefusalCode::NamesExtension,
                "an extension",
            ),
            (
                "mail",
                Block::Voicemail(Voicemail {
                    mailbox: VoicemailTarget::Mailbox(MailboxId::from("box")),
                }),
                RefusalCode::NamesMailbox,
                "a mailbox",
            ),
            (
                "hours",
                Block::TimeSchedule(TimeSchedule {
                    schedule: ScheduleId::from("hours"),
                }),
                RefusalCode::NamesSchedule,
                "a schedule",
            ),
            (
                "night",
                Block::Override(Override {
                    toggle: ToggleId::from("night"),
                }),
                RefusalCode::NamesToggle,
                "a toggle",
            ),
            (
                "wait",
                Block::Queue(QueueBlock {
                    queue: QueueId::from("sales"),
                    breakout_key: None,
                }),
                RefusalCode::NamesQueue,
                "a queue",
            ),
            (
                "out",
                Block::DialOut(DialOut {
                    trunks: vec![TrunkId::from("carrier")],
                    every_outbound_trunk: false,
                    inbound_trunk_first: false,
                    whatsapp: None,
                    to: None,
                    number: siphon_pbx_flow::numbers::NumberForm::E164,
                    caller_id: siphon_pbx_flow::model::CallerId::Trunk,
                    ring_secs: 30,
                }),
                RefusalCode::NamesTrunk,
                "a trunk",
            ),
            (
                "hand",
                Block::GoToFlow(GoToFlow {
                    flow: siphon_pbx_flow::ids::FlowId::from("other"),
                }),
                RefusalCode::NamesFlow,
                "another flow",
            ),
            (
                "narrow",
                Block::VoiceBot(VoiceBot {
                    bot: None,
                    pool: None,
                    instructions: "Hello".to_owned(),
                    max_secs: 600,
                    destinations: Some(vec![TransferDestinationName::from("Sales")]),
                }),
                RefusalCode::NamesTransferDestination,
                "a transfer destination",
            ),
        ];
        for (id, block, code, kind) in cases {
            let mut flow = recorded_bot_flow();
            flow.nodes.push(node(id, block));
            let found = refusals_of(&flow);
            let mine: Vec<_> = found
                .iter()
                .filter(|found| found.node.as_ref().map(NodeId::as_str) == Some(id))
                .collect();
            assert!(
                mine.iter().any(|found| found.code == code
                    && found.message.contains(kind)
                    && found.message.contains(id)),
                "{id}: {found:?}"
            );
        }
        // The control: none of those blocks is in the accepted flow.
        assert_eq!(refusals_of(&recorded_bot_flow()), Vec::new());
    }

    #[test]
    fn a_voice_block_that_names_a_bot_is_refused_in_each_of_the_three_blocks_that_have_one() {
        let mut flow = recorded_bot_flow();
        flow.nodes[1].block = Block::PrepareVoiceBot(PrepareVoiceBot {
            bot: Some(VoiceBotId::from("some-bot")),
            pool: None,
            max_wait_secs: 10,
        });
        flow.nodes[4].block = voice_bot(Some("some-bot"), "Hello");
        flow.nodes.push(node(
            "menu",
            Block::VoiceMenu(VoiceMenu {
                bot: Some(VoiceBotId::from("some-bot")),
                pool: None,
                instructions: "Ask".to_owned(),
                options: vec![SpokenOption {
                    port: PortId::from("sales"),
                    description: String::new(),
                }],
                max_secs: 60,
                destinations: None,
            }),
        ));
        let found = refusals_of(&flow);
        assert_eq!(
            found
                .iter()
                .map(|found| (found.code, found.node.as_ref().map(NodeId::as_str)))
                .collect::<Vec<_>>(),
            [
                (RefusalCode::BotNamed, Some("prepare")),
                (RefusalCode::BotNamed, Some("bot")),
                (RefusalCode::BotNamed, Some("menu")),
            ]
        );
        // The control: the same blocks naming no bot are accepted (the menu is unconnected, which the
        // checker does not judge).
        if let Block::VoiceMenu(menu) = &mut flow.nodes[7].block {
            menu.bot = None;
        }
        flow.nodes[1].block = Block::PrepareVoiceBot(PrepareVoiceBot {
            bot: None,
            pool: None,
            max_wait_secs: 10,
        });
        flow.nodes[4].block = voice_bot(None, "Hello");
        assert_eq!(refusals_of(&flow), Vec::new());
    }

    #[test]
    fn what_a_bot_is_told_may_not_hold_the_source_organisations_name_in_any_case() {
        let mut flow = recorded_bot_flow();
        flow.nodes[4].block = voice_bot(None, "You answer the telephone for SOURCE OFFICE.");
        let found = refusals_of(&flow);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].code, RefusalCode::NamesOrganisation);
        assert_eq!(found[0].node, Some(NodeId::from("bot")));
        // A spoken menu's instructions and an option's description are told to the bot too, and so is a label.
        let mut menu = recorded_bot_flow();
        menu.nodes.push(node(
            "menu",
            Block::VoiceMenu(VoiceMenu {
                bot: None,
                pool: None,
                instructions: format!("Ask what {SOURCE} customers need"),
                options: vec![SpokenOption {
                    port: PortId::from("sales"),
                    description: "someone who wants to buy from source office".to_owned(),
                }],
                max_secs: 60,
                destinations: None,
            }),
        ));
        assert_eq!(
            codes(&menu),
            [
                RefusalCode::NamesOrganisation,
                RefusalCode::NamesOrganisation
            ]
        );
        let mut labelled = recorded_bot_flow();
        labelled.nodes[4].label = Some("Source Office reception".to_owned());
        assert_eq!(codes(&labelled), [RefusalCode::NamesOrganisation]);
        // The controls: the placeholder is accepted, and the name of no other organisation is a problem.
        assert_eq!(refusals_of(&recorded_bot_flow()), Vec::new());
        let mut other = recorded_bot_flow();
        other.nodes[4].block = voice_bot(None, "You answer the telephone for Another Office.");
        assert_eq!(refusals_of(&other), Vec::new());
    }

    #[test]
    fn every_reason_is_reported_at_once_with_a_machine_code_and_the_block() {
        let mut flow = recorded_bot_flow();
        flow.nodes[0].block = inbound(&["+15550100"], false);
        flow.nodes[4].block = voice_bot(Some("some-bot"), "Hello");
        let found = refusals_of(&flow);
        assert_eq!(found.len(), 3, "{found:?}");
        let json = serde_json::to_value(&found).expect("json");
        assert_eq!(json[0]["code"], "numbers_claimed");
        assert_eq!(json[0]["node"], "in");
        assert_eq!(json[2]["code"], "bot_named");
    }

    #[test]
    fn instantiating_fills_in_the_organisations_name_and_swaps_the_notice_for_its_own() {
        let mut template = recorded_bot_flow();
        template.nodes.insert(
            4,
            node(
                "notice",
                Block::Announcement(Announcement {
                    prompt: PromptId::from(NOTICE),
                }),
            ),
        );
        template.nodes[3].block = Block::RecordCall(RecordCall {
            announcement: Some(PromptId::from(NOTICE)),
            max_secs: 900,
        });
        template.nodes[5].label = Some("Reception for {organisation}".to_owned());
        let own = PromptId::from("its-own-copy");
        let made = instantiate(&template, "Example Office", Some(&own));
        let Block::VoiceBot(bot) = &made.nodes[5].block else {
            panic!("a voice block");
        };
        assert_eq!(
            bot.instructions,
            "You answer the telephone for Example Office."
        );
        assert_eq!(
            made.nodes[5].label.as_deref(),
            Some("Reception for Example Office")
        );
        assert_eq!(
            made.nodes[4].block,
            Block::Announcement(Announcement {
                prompt: own.clone()
            })
        );
        assert_eq!(
            made.nodes[3].block,
            Block::RecordCall(RecordCall {
                announcement: Some(own.clone()),
                max_secs: 900
            })
        );
        // Nothing else moves, and the template itself is untouched.
        assert_eq!(made.edges, template.edges);
        assert_eq!(made.nodes[0], template.nodes[0]);
        assert!(!format!("{template:?}").contains("Example Office"));
        assert!(!format!("{made:?}").contains(PLACEHOLDER));
        // The control: with no prompt in the template nothing is swapped, whatever is passed.
        let plain = instantiate(&recorded_bot_flow(), "Example Office", Some(&own));
        assert!(!uses_notice(&plain));
    }

    #[test]
    fn a_template_that_instantiates_validates_against_an_organisation_with_its_own_copy_of_the_notice()
     {
        let mut template = recorded_bot_flow();
        template.nodes.insert(
            4,
            node(
                "notice",
                Block::Announcement(Announcement {
                    prompt: PromptId::from(NOTICE),
                }),
            ),
        );
        template.edges.retain(|edge| edge.from.as_str() != "record");
        template.edges.push(edge("record", port::NEXT, "notice"));
        template.edges.push(edge("record", port::FAILED, "notice"));
        template.edges.push(edge("notice", port::NEXT, "bot"));
        let own = "its-own-copy";
        let made = instantiate(&template, "Example Office", Some(&PromptId::from(own)));
        let directory = provided_directory(
            &VoiceBotId::from(BOT),
            Some(&AnnouncementEndpointId::from(ENDPOINT)),
            &BTreeSet::from([PromptId::from(own)]),
            4_000,
        );
        let validation = validate(&made, &directory);
        assert!(validation.issues.is_empty(), "{:#?}", validation.issues);
        // The control: the source's prompt id is unknown to the organisation, so a copy that was not swapped
        // would be refused.
        assert!(!validate(&template, &directory).is_publishable());
    }

    /// The flow the operator's own console draws, as a file: the checker accepts it, with the endpoint it names
    /// being the deployment's, and the validator publishes it (a recording of an hour is inside the limit).
    #[test]
    fn the_fixture_template_is_accepted_and_validates() {
        let text = include_str!("../tests/fixtures/default_flow_template.json")
            .replace("DEPLOYMENT_ENDPOINT", ENDPOINT);
        let flow: Flow = serde_json::from_str(&text).expect("the fixture is a flow");
        assert_eq!(refusals_of(&flow), Vec::new());
        let directory = provided_directory(
            &VoiceBotId::from(BOT),
            Some(&AnnouncementEndpointId::from(ENDPOINT)),
            &BTreeSet::new(),
            0,
        );
        let validation = validate(&flow, &directory);
        assert!(validation.issues.is_empty(), "{:#?}", validation.issues);
        // The control: with the placeholder left in, the endpoint is not the deployment's and it is refused.
        let unsubstituted: Flow =
            serde_json::from_str(include_str!("../tests/fixtures/default_flow_template.json"))
                .expect("flow");
        assert_eq!(
            codes(&unsubstituted),
            [RefusalCode::ForeignAnnouncementEndpoint]
        );
    }

    #[test]
    fn the_refusal_for_the_source_name_says_what_to_write_instead() {
        let mut flow = recorded_bot_flow();
        flow.nodes[4].block = voice_bot(None, "You answer the telephone for Source Office.");
        let found = refusals_of(&flow);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].message.contains("the voice bot's instructions")
                && found[0].message.contains("name Source Office; write {organisation} instead so each organisation's bot names its own"),
            "{}",
            found[0].message
        );
    }

    #[test]
    fn the_version_of_a_template_is_its_digest() {
        assert_eq!(version_of("abc"), "template/abc");
    }
}
