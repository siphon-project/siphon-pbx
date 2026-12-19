//! The flow a new organisation can start with: every call handed to the voice bot the operator provides.
//!
//! An operator who provides a bot for every organisation can also say that an organisation created from then
//! on starts with an inbound flow that hands it every call, so an organisation given a trunk answers on its
//! first number without anybody drawing a flow (`deployment_voice_bot`, the setting
//! `default_flow_for_new_organisations`). Off by default; organisations that already exist are never touched.
//!
//! **"Every call" is the organisation's catch-all**, the least specific of the three ways a flow claims
//! numbers (migration 0034). It takes a number none of the organisation's flows names or holds in a block, so
//! anything the administrator draws later wins over it without this flow being changed. Its limits are the
//! catch-all's own, and they all fail towards refusing a call rather than handing it to the wrong
//! organisation: it is reached only by a call from a source no registration owns, arriving from an address
//! where **exactly one** organisation has a trunk (`trunks::owner_at`) — the trunk's host written as an
//! address, or a source network declared on it. Two organisations buying from one carrier address share it,
//! so neither's catch-all is reached from there; a trunk named by DNS counts only once the background sweep has
//! resolved it, so right after a restart such a call is refused `404` until it has; and a carrier sending from
//! an address its trunk does not name is not recognised until that network is declared on the trunk.
//!
//! **It is an ordinary flow**, made through the same insert and publish as one an administrator draws: the
//! same model, the same validator, a published version that is immutable, and a draft the administrator can
//! edit, publish again or delete like any other. Nothing about it is special once it exists.
//!
//! **The block names no bot**, so it reaches the operator's by `choose_voice_bot`'s rule while the
//! organisation has no bot of its own — and the organisation's own bot from the moment it sets one up, which is
//! what an organisation adding its own bot means. With two bots of its own the block is ambiguous and the
//! validator says so, as it does for any block naming none.
//!
//! **Both ways out of the block end the call.** `completed` hangs up once the bot is done; `unavailable`,
//! which is what a removed operator's bot, a bot that will not answer or a conversation that runs out of time
//! all lead to, hangs up too. An organisation starts with nothing else a call could be sent to — no prompt,
//! no extension, no mailbox — so ending it is the one thing it can do, and it is what stops a call waiting on
//! a bot that is not there. Two hang-ups rather than one, so the call log says which way it left and an
//! administrator can rewire one without the other.

use serde::Serialize;
use siphon_pbx_flow::directory::{Directory, StaticDirectory};
use siphon_pbx_flow::ids::{NodeId, PromptId, VoiceBotId};
use siphon_pbx_flow::model::{
    Announcement, Block, Edge, Flow, Inbound, Node, Position, RecordCall, VoiceBot, port,
};
use siphon_pbx_flow::validate::DEFAULT_VOICE_SECS;
use tokio_postgres::GenericClient;

use crate::audit::Actor;
use crate::db::Database;
use crate::default_flow_template::{self, DefaultFlowTemplate};
use crate::error::{Error, Result};
use crate::flow_extras::FlowExtras;
use crate::flows::{self, PublishOutcome};
use crate::operators::SessionOperator;
use crate::{
    FlowId, TenantId, deployment_announcement_endpoint, deployment_voice_bot, directory, prompts,
    tenants,
};

/// What the flow is called. The administrator can rename it like any flow.
pub const FLOW_NAME: &str = "Every call to the voice bot";

/// What the organisation's copy of the operator's recording notice is called. It is an ordinary prompt: the
/// organisation can rename it, replace its audio or (once no flow plays it) delete it.
pub const NOTICE_PROMPT_NAME: &str = "Recording notice";

/// The entry block, the voice block and the two hang-ups.
const ENTRY: &str = "inbound";
const BOT: &str = "voice-bot";
const FINISHED: &str = "bot-finished";
const NO_BOT: &str = "no-bot";

/// The flow: every other number of the organisation into a voice block naming no bot, each of its ports to
/// a hang-up of its own.
///
/// The conversation may run as long as the validator allows any: a caller cut off mid-sentence by a limit
/// nobody chose is worse than a long call.
pub fn document(organisation_name: &str) -> Flow {
    build(organisation_name, None)
}

/// The same flow with the recording notice and a record step in front of the voice block, for an organisation
/// created while the operator has asked for recorded calls (`deployment_voice_bot`'s
/// `record_new_organisations`): the catch-all, then the organisation's copy of the notice
/// (`notice`, a prompt of its own), then the record step, then the voice block.
///
/// **The notice is its own announcement step and the record step plays nothing**, so the organisation sees
/// and can rewire the two separately, and a notice it rewrites is a prompt it owns.
///
/// **A call that cannot be recorded is still served**: the record step's `failed` port leads on to the bot, so
/// the caller is not turned away because the engine could not record, and the call's path in the log shows
/// that it left the step by `failed`.
pub fn recording_document(organisation_name: &str, notice: &PromptId) -> Flow {
    build(organisation_name, Some(notice))
}

/// The longest one part of a recorded call may run, in seconds: fifteen minutes. The conversation itself is
/// held to [`DEFAULT_VOICE_SECS`] (ten minutes), so a part this long holds the whole of what the bot says with
/// five minutes to spare for the notice's tail and the bot's own wrap-up, and a call nobody hangs up still
/// cannot write until the disk is full. Well under the validator's own ceiling for a part.
pub const RECORDING_MAX_SECS: u32 = 900;

/// The notice's block, the record block.
const NOTICE: &str = "recording-notice";
const RECORD: &str = "record-call";

fn build(organisation_name: &str, notice: Option<&PromptId>) -> Flow {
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
    let entry = node(
        ENTRY,
        40.0,
        160.0,
        Block::Inbound(Inbound {
            numbers: Vec::new(),
            ranges: Vec::new(),
            catch_all: true,
        }),
    );
    let bot = |x: f64| {
        node(
            BOT,
            x,
            160.0,
            Block::VoiceBot(VoiceBot {
                bot: None,
                pool: None,
                instructions: instructions(organisation_name),
                max_secs: DEFAULT_VOICE_SECS,
                destinations: None,
            }),
        )
    };
    let Some(notice) = notice else {
        return Flow {
            name: FLOW_NAME.to_owned(),
            nodes: vec![
                entry,
                bot(360.0),
                node(FINISHED, 680.0, 80.0, Block::HangUp),
                node(NO_BOT, 680.0, 240.0, Block::HangUp),
            ],
            edges: vec![
                edge(ENTRY, port::NEXT, BOT),
                edge(BOT, port::COMPLETED, FINISHED),
                edge(BOT, port::UNAVAILABLE, NO_BOT),
            ],
        };
    };
    Flow {
        name: FLOW_NAME.to_owned(),
        nodes: vec![
            entry,
            node(
                NOTICE,
                320.0,
                160.0,
                Block::Announcement(Announcement {
                    prompt: notice.clone(),
                }),
            ),
            node(
                RECORD,
                600.0,
                160.0,
                Block::RecordCall(RecordCall {
                    announcement: None,
                    max_secs: RECORDING_MAX_SECS,
                }),
            ),
            bot(880.0),
            node(FINISHED, 1200.0, 80.0, Block::HangUp),
            node(NO_BOT, 1200.0, 240.0, Block::HangUp),
        ],
        edges: vec![
            edge(ENTRY, port::NEXT, NOTICE),
            edge(NOTICE, port::NEXT, RECORD),
            edge(RECORD, port::NEXT, BOT),
            edge(RECORD, port::FAILED, BOT),
            edge(BOT, port::COMPLETED, FINISHED),
            edge(BOT, port::UNAVAILABLE, NO_BOT),
        ],
    }
}

/// What the bot is told: whose telephone it is answering, and to help.
fn instructions(organisation_name: &str) -> String {
    format!(
        "You answer the telephone for {organisation_name}. Greet the caller, find out what they need and \
         help them as well as you can. When the conversation is over, say goodbye."
    )
}

/// Which revision of the default flow's *document* this build makes. Bumped by whoever changes [`build`]
/// (the blocks, the cables, the limits, the wording), so that [`default_version`] differs and an organisation
/// provisioned from the older document is offered the new one. A test pins the document's shape and fails
/// until it is bumped.
const DOCUMENT_REVISION: u32 = 1;

/// The version of the default flow: which shape of flow it is, and which revision of that shape.
///
/// **Derived from what the default is made of, never counted.** Its inputs are whether the flow records the
/// call (`record_new_organisations`, which is also what brings the notice in) and `DOCUMENT_REVISION`; the
/// bot's other settings are not embedded in the flow (the block names no bot) and the notice's audio is
/// copied once and then the organisation's own. A counter bumped on a save would be lost when the bot is
/// removed and set again, and would say nothing about a change to the document made in code; a derived
/// version cannot drift from what the flow is.
pub fn default_version(recording: bool) -> String {
    let shape = if recording { "recording" } else { "plain" };
    format!("{shape}/{DOCUMENT_REVISION}")
}

/// SHA-256 of the canonical form of a flow document as the database holds it (`jsonb` rendered as text,
/// which fixes the key order and the spacing), in hex. Computed by the database for the draft, for each
/// published version and for the record, so the three are compared like for like and the record is exactly
/// the hash of what was published.
const DOCUMENT_HASH: &str = "encode(sha256(convert_to({}::text, 'UTF8')), 'hex')";

fn document_hash(column: &str) -> String {
    DOCUMENT_HASH.replace("{}", column)
}

/// Record, against flow `id` whose live version was just published from a default flow, which default it was
/// and the hash of exactly the version that is live. In the transaction that published it.
async fn record_provenance(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &FlowId,
    version: &str,
) -> Result<()> {
    let hash = document_hash("flow_versions.document");
    client
        .execute(
            &format!(
                "UPDATE flows SET default_flow_version = $3,
                    default_flow_sha256 = decode(
                        (SELECT {hash} FROM flow_versions
                         WHERE flow_versions.flow_id = flows.id AND flow_versions.version = flows.live_version),
                        'hex')
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str(), &version],
        )
        .await?;
    Ok(())
}

/// What the validator said when it refused the default flow, as the error everything here answers with.
fn refused(
    tenant: &TenantId,
    validation: &siphon_pbx_flow::validate::Validation,
    why: &str,
) -> Error {
    tracing::error!(
        organisation = %tenant,
        issues = ?validation.issues,
        "{why}"
    );
    Error::Invalid(flows::refusal_message(validation))
}

/// The organisation's copy of the operator's notice: the prompt it already has under that name, or a new one
/// made from the operator's audio. The one path that copies it, for a new organisation and for one brought up
/// to the default, so the prompt is never made twice. Returns the directory with the prompt in it.
async fn notice_prompt(
    client: &impl GenericClient,
    by: &SessionOperator,
    tenant: &TenantId,
    notice: &crate::prompts::StoredAudio,
    directory: StaticDirectory,
) -> Result<(PromptId, StaticDirectory)> {
    if let Some(row) = client
        .query_opt(
            "SELECT id::text, duration_ms FROM prompts WHERE tenant_id = $1::text::uuid AND name = $2",
            &[&tenant.as_str(), &NOTICE_PROMPT_NAME],
        )
        .await?
    {
        let duration = u64::try_from(row.get::<_, i64>(1)).map_err(|_| Error::Corrupt {
            what: "prompt",
            reason: "negative duration".to_owned(),
        })?;
        let id = PromptId::from(row.get::<_, String>(0));
        return Ok((id.clone(), directory.with_prompt(id, duration)));
    }
    let prompt = prompts::insert_checked(
        client,
        Actor::Operator(by),
        tenant,
        NOTICE_PROMPT_NAME,
        notice,
    )
    .await?;
    Ok((
        prompt.id.clone(),
        directory.with_prompt(prompt.id, prompt.duration_ms),
    ))
}

/// Make `flow` the organisation's, publish it, and record which default it is (`version`; `None` records
/// nothing): the one place a default flow is given to an organisation that has none, for a new one and for an
/// explicit request alike.
async fn insert_and_publish(
    client: &impl GenericClient,
    by: &SessionOperator,
    tenant: &TenantId,
    flow: &Flow,
    version: Option<&str>,
    directory: &(dyn Directory + Sync),
) -> Result<std::result::Result<FlowId, siphon_pbx_flow::validate::Validation>> {
    let record = flows::insert(client, Actor::Operator(by), tenant, flow).await?;
    let id = record.summary.id;
    match flows::publish_in(
        client,
        Actor::Operator(by),
        tenant,
        &id,
        record.summary.revision,
        directory,
    )
    .await?
    {
        PublishOutcome::Published { .. } => {
            if let Some(version) = version {
                record_provenance(client, tenant, &id, version).await?;
            }
            Ok(Ok(id))
        }
        PublishOutcome::Refused { validation } => Ok(Err(validation)),
    }
}

/// The default flow for `tenant`, made from the template while one is set and by [`document`] or
/// [`recording_document`] otherwise: the flow, the version it is recorded as, and the directory it is validated
/// against (`directory` with the organisation's own copy of the notice added, where the flow plays it).
///
/// **From a template**, the flow is a copy of its snapshot with the organisation's name where the template says
/// `{organisation}` and the organisation's own copy of the operator's recording notice (made now, as
/// `notice_prompt` makes it, when the organisation has none) wherever the template plays one. It is named
/// [`FLOW_NAME`] whatever the source flow was called, because that name is how the default flow is found
/// (`flows::id_by_name`, the `default` target of a number, [`inspect`]). A template that plays the notice while
/// the deployment holds none is refused (`Error::Conflict`), not made without it.
async fn make_flow(
    client: &impl GenericClient,
    by: &SessionOperator,
    tenant: &TenantId,
    organisation_name: &str,
    recorded_with: Option<&crate::prompts::StoredAudio>,
    template: Option<&DefaultFlowTemplate>,
    directory: StaticDirectory,
) -> Result<(Flow, String, StaticDirectory)> {
    if let Some(template) = template {
        let mut directory = directory;
        if let Some(endpoint) = deployment_announcement_endpoint::fetch_id(client).await? {
            directory = directory.with_announcement_endpoint(endpoint);
        }
        let notice = if default_flow_template::uses_notice(&template.document) {
            let stored = deployment_voice_bot::stored_notice(client)
                .await?
                .ok_or_else(|| {
                    tracing::error!(
                        organisation = %tenant,
                        "the default flow template plays the recording notice but the deployment holds none"
                    );
                    Error::Conflict(
                        "the default flow template plays the operator's recording notice and the deployment holds none: upload the notice, or choose another template"
                            .to_owned(),
                    )
                })?;
            let (prompt, with_prompt) =
                notice_prompt(client, by, tenant, &stored, directory).await?;
            directory = with_prompt;
            Some(prompt)
        } else {
            None
        };
        let mut flow = default_flow_template::instantiate(
            &template.document,
            organisation_name,
            notice.as_ref(),
        );
        FLOW_NAME.clone_into(&mut flow.name);
        return Ok((flow, template.version.clone(), directory));
    }
    let mut directory = directory;
    let flow = match recorded_with {
        Some(notice) => {
            let (prompt, with_prompt) =
                notice_prompt(client, by, tenant, notice, directory).await?;
            directory = with_prompt;
            recording_document(organisation_name, &prompt)
        }
        None => document(organisation_name),
    };
    Ok((flow, default_version(recorded_with.is_some()), directory))
}

/// The version a default flow made now is recorded as: the template's while one is set, else the built-in's.
fn current_version(recording: bool, template: Option<&DefaultFlowTemplate>) -> String {
    template.map_or_else(
        || default_version(recording),
        |template| template.version.clone(),
    )
}

/// Give the organisation just created in `client`'s transaction its starting flow, when the operator's bot
/// is set and the setting is on; `None`, writing nothing, otherwise.
///
/// In the organisation's own transaction, so the two are committed together or not at all: an organisation
/// is never left without the flow it was meant to start with, nor a flow without its organisation.
///
/// The directory it is validated against is the organisation's as it stands inside that transaction, which
/// is empty — it was created a statement ago — but for the operator's bot. That is the one snapshot the flow
/// can be checked against here, since `directory::load` reads through connections of its own that cannot
/// see an organisation not yet committed.
pub(crate) async fn provision(
    client: &impl GenericClient,
    by: &SessionOperator,
    tenant: &TenantId,
    organisation_name: &str,
) -> Result<Option<FlowId>> {
    let Some(start) = deployment_voice_bot::for_new_organisation(client).await? else {
        return Ok(None);
    };
    let template = default_flow_template::fetch(client).await?;
    // With recording on (or a template that plays the notice), the organisation first gets its own copy of the
    // notice, in the same transaction, so the flow below names a prompt that is there and neither can be left
    // without the other.
    let (flow, version, directory) = make_flow(
        client,
        by,
        tenant,
        organisation_name,
        start.notice.as_ref(),
        template.as_ref(),
        StaticDirectory::new().with_deployment_voice_bot(start.bot.as_str()),
    )
    .await?;
    match insert_and_publish(client, by, tenant, &flow, Some(&version), &directory).await? {
        Ok(id) => Ok(Some(id)),
        // Cannot happen with the document above, and a test holds it to that; answered rather than
        // assumed, and the whole organisation goes with it rather than starting without the flow it was
        // promised.
        Err(validation) => {
            tracing::error!(
                organisation = %tenant,
                issues = ?validation.issues,
                "the flow a new organisation starts with was refused by the validator, so the organisation was not created"
            );
            Err(Error::Invalid(
                "the flow a new organisation starts with did not validate, so the organisation was not created"
                    .to_owned(),
            ))
        }
    }
}

/// Give an organisation that exists the same flow a new one starts with, at the operator's explicit request.
///
/// **It needs only that the deployment has a voice bot.** The switch `default_flow_for_new_organisations`
/// says what an organisation created from now on starts with; this is the operator asking for the flow for
/// one organisation, so the switch neither allows nor forbids it. **It is always today's plain flow**, never
/// the recording one, and records itself as the plain default ([`default_version`]): bringing an organisation
/// to the recording flow is [`update_existing`]'s job, which copies the notice and publishes a new version.
///
/// `bot` names the bot the flow's voice block hands calls to: `None` leaves the block naming none (the
/// organisation's own bot while it has one), `Some` names it (the reserved `operator`).
///
/// Made through the same insert and publish as a new organisation's own (`insert_and_publish`), in one
/// transaction, so the flow is either there and live or not there at all. It is validated against the
/// organisation's own directory (`directory::load`), the one snapshot its bot, its own bots and everything
/// else it has are read from; so an organisation with two bots of its own, which makes the unnamed voice
/// block ambiguous, is refused (`Error::Invalid`) rather than given a flow that picks one by chance.
///
/// Refused, with nothing written:
/// - [`Error::FlowExists`] when the organisation has a flow of this name, carrying its id so a retry of the
///   same request is recognisable. Checked and written under a lock of the organisation's own, so two
///   requests at once leave one flow and answer the other the same way;
/// - [`Error::NoDeploymentVoiceBot`] when there is no bot;
/// - [`Error::NoVoiceBlock`] when `bot` is asked for and the template has no Voice bot block;
/// - [`Error::Conflict`] when another of its flows already holds every other number of the organisation,
///   in the publish's own words.
pub async fn apply_to_existing(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    bot: Option<&VoiceBotId>,
) -> Result<FlowId> {
    apply_to_existing_with(database, by, tenant, bot, &FlowExtras::default()).await
}

/// [`apply_to_existing`] with a pool of bots in place of the voice block's one bot and a listener at the start
/// of the flow, as the operator's request may ask ([`FlowExtras`]). Either makes the flow the operator's own
/// and not the default, so no provenance is recorded for it, as for a flow that names a bot. Refused, naming the
/// field: a `pool` beside a `bot`, and whatever the validator finds wrong with the pool or the listener.
pub async fn apply_to_existing_with(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    bot: Option<&VoiceBotId>,
    extras: &FlowExtras,
) -> Result<FlowId> {
    if bot.is_some() && extras.pool.is_some() {
        return Err(Error::Invalid(
            "pool: a flow names one bot or a pool of bots: send voice_bot or pool, not both"
                .to_owned(),
        ));
    }
    let organisation = tenants::get(database, tenant).await?;
    let directory = directory::load(database, tenant, jiff::Timestamp::now()).await?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // One request at a time per organisation: the name check and the insert below are then one step, so a
    // second request finds the first one's flow instead of failing on the name.
    lock_organisation(&transaction, tenant).await?;
    if let Some(id) = flows::id_by_name(&transaction, tenant, FLOW_NAME).await? {
        return Err(Error::FlowExists {
            id,
            name: FLOW_NAME.to_owned(),
        });
    }
    if directory.deployment_voice_bot().is_none() {
        return Err(Error::NoDeploymentVoiceBot);
    }
    // The template while one is set; otherwise always today's plain flow, never the recording one.
    let template = default_flow_template::fetch(&transaction).await?;
    let (mut flow, version, directory) = make_flow(
        &transaction,
        by,
        tenant,
        &organisation.organisation.name,
        None,
        template.as_ref(),
        directory,
    )
    .await?;
    // A flow that names a bot is not the default any more, so no provenance is recorded for it: the
    // operator's update of default flows ([`update_existing`]) compares a flow with what the default produced
    // and would write the plain default over it, which would put the bot back to the organisation's own.
    let recorded = match bot {
        Some(bot) => {
            flows::set_voice_bot(&mut flow, Some(bot))?;
            None
        }
        None if extras.is_empty() => Some(version.as_str()),
        None => None,
    };
    extras.apply(&mut flow)?;
    extras.check(&flow, &directory)?;
    match insert_and_publish(&transaction, by, tenant, &flow, recorded, &directory).await? {
        Ok(id) => {
            transaction.commit().await?;
            Ok(id)
        }
        Err(validation) => Err(refused(
            tenant,
            &validation,
            "the default flow was refused by the validator against the organisation's directory, so it was not applied",
        )),
    }
}

/// One request at a time per organisation for everything that gives it a default flow or brings one up to date.
async fn lock_organisation(client: &impl GenericClient, tenant: &TenantId) -> Result<()> {
    client
        .execute(
            "SELECT pg_advisory_xact_lock(hashtext($1))",
            &[&format!("default-flow:{tenant}")],
        )
        .await?;
    Ok(())
}

/// A provisioned default flow's record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Provenance {
    /// The flow.
    pub flow: FlowId,
    /// Which default produced it ([`default_version`]).
    pub version: String,
    /// The SHA-256, in hex, of the document that was published.
    pub sha256: String,
}

/// The default flows an organisation was given, with what was recorded when each was provisioned.
pub async fn provenance(database: &Database, tenant: &TenantId) -> Result<Vec<Provenance>> {
    let connection = database.get().await?;
    Ok(connection
        .query(
            "SELECT id::text, default_flow_version, encode(default_flow_sha256, 'hex') FROM flows
             WHERE tenant_id = $1::text::uuid AND default_flow_sha256 IS NOT NULL
             ORDER BY created_at, id",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| Provenance {
            flow: FlowId::new(row.get::<_, String>(0)),
            version: row.get(1),
            sha256: row.get(2),
        })
        .collect())
}

/// What the operator's request did, or would do, for one organisation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DefaultFlowStatus {
    /// Brought up to the current default, as a new published version.
    Updated,
    /// A dry run: it would be brought up to the current default.
    WouldUpdate,
    /// Unchanged since it was provisioned, and already the current default.
    UpToDate,
    /// Not updated: somebody changed the flow since it was provisioned, or it is no longer the one that is
    /// published. `reason` says which.
    Edited,
    /// Not updated: it has a default flow with no provenance recorded (provisioned before provenance was
    /// kept), so whether anybody changed it cannot be known and it is never guessed.
    NoProvenance,
    /// Not updated: the current default was refused for this organisation (the validator, or another flow
    /// holding the catch-all). `reason` says what was said; the organisation is as it was.
    Refused,
}

/// One organisation in the report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationDefaultFlow {
    pub organisation: TenantId,
    pub name: String,
    /// The default flow considered, when the organisation has one with provenance.
    pub flow: Option<FlowId>,
    pub status: DefaultFlowStatus,
    /// Why it was not updated, for every status but the ones that are fine.
    pub reason: Option<String>,
    /// The version published, when the flow was updated.
    pub published_version: Option<i32>,
}

/// The whole report.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DefaultFlowUpdate {
    /// Nothing was written.
    pub dry_run: bool,
    /// The default the organisations were compared with ([`default_version`]).
    pub version: String,
    pub organisations: Vec<OrganisationDefaultFlow>,
}

/// What was found of one default flow, before anything is decided.
enum Verdict {
    Current,
    Candidate,
    Edited(&'static str),
    NoProvenance,
}

struct Found {
    flow: FlowId,
    verdict: Verdict,
}

/// Look at every default flow of one organisation, under whatever transaction or connection `client` is.
///
/// A flow is the organisation's unchanged default only while all of these hold: it is published; it is still
/// the flow that holds the organisation's catch-all (so it is the one that answers); the live version's hash
/// is the recorded one (nobody published an edit and nobody made another version live); and its draft is the
/// recorded document too (an edit that was saved and not yet published would be written over by the new
/// version).
async fn inspect(
    client: &impl GenericClient,
    tenant: &TenantId,
    current: &str,
) -> Result<Vec<Found>> {
    let live = document_hash("flow_versions.document");
    let draft = document_hash("flows.draft");
    let rows = client
        .query(
            &format!(
                "SELECT flows.id::text, flows.live_version, flows.default_flow_version,
                        encode(flows.default_flow_sha256, 'hex'), {draft},
                        (SELECT {live} FROM flow_versions
                         WHERE flow_versions.flow_id = flows.id AND flow_versions.version = flows.live_version),
                        (SELECT flow_catch_all.flow_id::text FROM flow_catch_all
                         WHERE flow_catch_all.tenant_id = flows.tenant_id)
                 FROM flows
                 WHERE flows.tenant_id = $1::text::uuid AND (flows.default_flow_sha256 IS NOT NULL OR flows.name = $2)
                 ORDER BY flows.created_at, flows.id"
            ),
            &[&tenant.as_str(), &FLOW_NAME],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| {
            let flow = FlowId::new(row.get::<_, String>(0));
            let recorded: Option<String> = row.get(3);
            let verdict = match recorded {
                None => Verdict::NoProvenance,
                Some(recorded) => {
                    let live_version: Option<i32> = row.get(1);
                    let live_hash: Option<String> = row.get(5);
                    let holder: Option<String> = row.get(6);
                    if live_version.is_none() {
                        Verdict::Edited("the provisioned flow has no published version")
                    } else if holder.as_deref() != Some(flow.as_str()) {
                        Verdict::Edited(
                            "another flow now holds the organisation's catch-all, so the provisioned flow is no longer the one that answers",
                        )
                    } else if live_hash.as_deref() != Some(recorded.as_str()) {
                        Verdict::Edited(
                            "the live version is not the one the default produced: the flow was edited and published, or an earlier version was made live",
                        )
                    } else if row.get::<_, String>(4) != recorded {
                        Verdict::Edited("the flow has unpublished edits in its draft")
                    } else if row.get::<_, Option<String>>(2).as_deref() == Some(current) {
                        Verdict::Current
                    } else {
                        Verdict::Candidate
                    }
                }
            };
            Found { flow, verdict }
        })
        .collect())
}

fn reported(
    tenant: &tenants::Tenant,
    found: &Found,
    status: DefaultFlowStatus,
    reason: Option<&str>,
    published_version: Option<i32>,
) -> OrganisationDefaultFlow {
    OrganisationDefaultFlow {
        organisation: tenant.id.clone(),
        name: tenant.organisation.name.clone(),
        flow: if matches!(found.verdict, Verdict::NoProvenance) {
            None
        } else {
            Some(found.flow.clone())
        },
        status,
        reason: reason.map(str::to_owned),
        published_version,
    }
}

/// Bring the organisations that exist up to the current default flow, at the operator's explicit request, and
/// only those whose default flow is still exactly what was provisioned. **Nothing else calls this**: no
/// deploy, upgrade, start-up or `voice-bot apply` does, and a test holds the last to it.
///
/// An organisation is updated only when its default flow passes `inspect` and was provisioned from another
/// default than the current one ([`default_version`], from whether the deployment now records calls). The
/// update is the same publish an administrator's is: the draft is replaced with the current document, then
/// published as a **new version**, so the organisation can make the previous one live again the normal way.
/// With recording on, the organisation's copy of the notice is made first if it has none, by the same
/// `notice_prompt` a new organisation's is made by. The record is then moved to the new version and hash,
/// and the update is audited (`flow.default_updated`) for that organisation. One transaction per
/// organisation, under the lock [`apply_to_existing`] takes: one that is refused (the validator, another flow
/// holding the catch-all) is reported `refused` with nothing written for it and the run goes on.
///
/// An organisation with a default flow and no provenance (provisioned before it was kept) is reported and
/// left alone: whether it was edited cannot be known, so nothing is inferred. One with no default flow at all
/// is not in the report: giving it one is [`apply_to_existing`].
///
/// `dry_run` says what would happen and writes nothing.
///
/// [`Error::NoDeploymentVoiceBot`] when there is no bot, since there is no default to bring anyone to.
pub async fn update_existing(
    database: &Database,
    by: &SessionOperator,
    dry_run: bool,
) -> Result<DefaultFlowUpdate> {
    let version = {
        let connection = database.get().await?;
        let start = deployment_voice_bot::current_default(&*connection)
            .await?
            .ok_or(Error::NoDeploymentVoiceBot)?;
        let template = default_flow_template::fetch(&*connection).await?;
        current_version(start.notice.is_some(), template.as_ref())
    };
    let mut report = Vec::new();
    for tenant in tenants::list(database).await? {
        let directory = directory::load(database, &tenant.id, jiff::Timestamp::now()).await?;
        let mut connection = database.get().await?;
        let mut transaction = connection.transaction().await?;
        lock_organisation(&transaction, &tenant.id).await?;
        // Read inside the transaction, so the bot and the setting cannot change between the comparison and
        // the write, and the version compared with is the one that is published.
        let start = deployment_voice_bot::current_default(&transaction)
            .await?
            .ok_or(Error::NoDeploymentVoiceBot)?;
        let template = default_flow_template::fetch(&transaction).await?;
        let current = current_version(start.notice.is_some(), template.as_ref());
        let mut staged = Vec::new();
        for found in inspect(&transaction, &tenant.id, &current).await? {
            let entry = match found.verdict {
                Verdict::NoProvenance => reported(
                    &tenant,
                    &found,
                    DefaultFlowStatus::NoProvenance,
                    Some(
                        "no provenance was recorded when this flow was provisioned, so it cannot be known whether it was edited",
                    ),
                    None,
                ),
                Verdict::Edited(reason) => reported(
                    &tenant,
                    &found,
                    DefaultFlowStatus::Edited,
                    Some(reason),
                    None,
                ),
                Verdict::Current => {
                    reported(&tenant, &found, DefaultFlowStatus::UpToDate, None, None)
                }
                Verdict::Candidate if dry_run => {
                    reported(&tenant, &found, DefaultFlowStatus::WouldUpdate, None, None)
                }
                Verdict::Candidate => {
                    // A savepoint of its own, so a refusal leaves nothing of this flow behind (not the
                    // notice copied for it, not the draft replaced) while the others of the organisation
                    // are kept.
                    let savepoint = transaction.transaction().await?;
                    match bring_up_to_date(
                        &savepoint,
                        by,
                        &tenant,
                        &found.flow,
                        &start,
                        template.as_ref(),
                        &directory,
                    )
                    .await
                    {
                        Ok(published) => {
                            savepoint.commit().await?;
                            reported(
                                &tenant,
                                &found,
                                DefaultFlowStatus::Updated,
                                None,
                                Some(published),
                            )
                        }
                        Err(error @ (Error::Invalid(_) | Error::Conflict(_))) => {
                            tracing::error!(
                                organisation = %tenant.id,
                                flow = %found.flow,
                                %error,
                                "the current default flow was refused for this organisation, so its flow was not updated"
                            );
                            savepoint.rollback().await?;
                            reported(
                                &tenant,
                                &found,
                                DefaultFlowStatus::Refused,
                                Some(&error.to_string()),
                                None,
                            )
                        }
                        Err(error) => return Err(error),
                    }
                }
            };
            staged.push(entry);
        }
        if !dry_run
            && staged
                .iter()
                .any(|entry| entry.status == DefaultFlowStatus::Updated)
        {
            transaction.commit().await?;
        }
        report.append(&mut staged);
    }
    Ok(DefaultFlowUpdate {
        dry_run,
        version,
        organisations: report,
    })
}

/// Replace the draft of `flow` with the current default and publish it as a new version, in `transaction`,
/// returning the version. Writes nothing the caller does not commit.
async fn bring_up_to_date(
    transaction: &tokio_postgres::Transaction<'_>,
    by: &SessionOperator,
    tenant: &tenants::Tenant,
    flow: &FlowId,
    start: &deployment_voice_bot::NewOrganisationStart,
    template: Option<&DefaultFlowTemplate>,
    directory: &StaticDirectory,
) -> Result<i32> {
    let (document, version, directory) = make_flow(
        transaction,
        by,
        &tenant.id,
        &tenant.organisation.name,
        start.notice.as_ref(),
        template,
        directory.clone(),
    )
    .await?;
    let version = version.as_str();
    let revision = flows::replace_draft_in(transaction, &tenant.id, flow, &document).await?;
    match flows::publish_in(
        transaction,
        Actor::Operator(by),
        &tenant.id,
        flow,
        revision,
        &directory,
    )
    .await?
    {
        PublishOutcome::Published {
            version: published, ..
        } => {
            record_provenance(transaction, &tenant.id, flow, version).await?;
            crate::audit::record(
                transaction,
                Some(&tenant.id),
                Actor::Operator(by),
                "flow.default_updated",
                &format!("{FLOW_NAME} version {published}, default {version}"),
            )
            .await?;
            Ok(published)
        }
        PublishOutcome::Refused { validation } => Err(refused(
            &tenant.id,
            &validation,
            "the current default flow was refused by the validator against the organisation's directory",
        )),
    }
}

/// What replacing an organisation's default flow with the template did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Replaced {
    pub flow: FlowId,
    /// The organisation had no flow holding its catch-all, so the flow was made (as [`apply_to_existing`]
    /// makes it) rather than given a new version.
    pub created: bool,
    /// The version that was live before, when the flow already existed. It is still there: the organisation
    /// can make it live again the normal way.
    pub previous_version: Option<i32>,
    /// The version now live.
    pub published_version: i32,
    /// The default it is recorded as: `template/<sha256>`.
    pub version: String,
}

/// Replace the flow that answers an organisation's catch-all with the default-flow template, at the operator's
/// explicit request: **the one thing that brings an organisation with no provenance** (provisioned before it was
/// kept, which [`update_existing`] never touches because it cannot know whether anybody edited it) **to the
/// template**, so it asks for a confirmation of its own at the API.
///
/// The target is the flow whose live version holds the organisation's catch-all (`flow_catch_all`), whatever it
/// is called and wherever it came from. It is given the template as a **new published version** through the one
/// publish (`flows::publish_in`), so the organisation can make the previous version live again; its draft is
/// replaced with the template as well, so unpublished edits in that draft are not kept (the previous live
/// version is). It keeps its name and the numbers and blocks of numbers its live version claimed, since those
/// are the organisation's own and replacing what a flow does is not releasing what it claims. Provenance is
/// recorded against the new version and the replacement is audited with the version it replaced.
///
/// An organisation with no such flow gets one, made as [`apply_to_existing`] makes it. Refused with nothing
/// written: `Error::Conflict` while no template is set; `Error::NoDeploymentVoiceBot` while there is no bot;
/// `Error::Invalid` when the template is refused by the validator against this organisation's own directory.
pub async fn replace_with_template(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
) -> Result<Replaced> {
    replace_with_template_with(database, by, tenant, &FlowExtras::default()).await
}

/// [`replace_with_template`] with a pool of bots and a listener put in the template's flow, as the operator's
/// request may ask ([`FlowExtras`]). Such a flow is the operator's own and no longer the template, so no
/// provenance is recorded against it: bringing organisations up to the default would otherwise write the plain
/// template over the pool and the listener.
pub async fn replace_with_template_with(
    database: &Database,
    by: &SessionOperator,
    tenant: &TenantId,
    extras: &FlowExtras,
) -> Result<Replaced> {
    let organisation = tenants::get(database, tenant).await?;
    let directory = directory::load(database, tenant, jiff::Timestamp::now()).await?;
    if directory.deployment_voice_bot().is_none() {
        return Err(Error::NoDeploymentVoiceBot);
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_organisation(&transaction, tenant).await?;
    let template = default_flow_template::fetch(&transaction)
        .await?
        .ok_or_else(|| {
            Error::Conflict(
                "this deployment has no default flow template: make an organisation's flow the template first"
                    .to_owned(),
            )
        })?;
    let (mut flow, version, directory) = make_flow(
        &transaction,
        by,
        tenant,
        &organisation.organisation.name,
        None,
        Some(&template),
        directory,
    )
    .await?;
    extras.apply(&mut flow)?;
    extras.check(&flow, &directory)?;
    let recorded = extras.is_empty().then_some(version.as_str());
    let target = transaction
        .query_opt(
            "SELECT flows.id::text, flows.name, flows.live_version, flow_versions.document::text
             FROM flow_catch_all
             JOIN flows ON flows.id = flow_catch_all.flow_id
             JOIN flow_versions ON flow_versions.flow_id = flows.id
                               AND flow_versions.version = flows.live_version
             WHERE flow_catch_all.tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    let Some(target) = target else {
        return match insert_and_publish(&transaction, by, tenant, &flow, Some(&version), &directory)
            .await?
        {
            Ok(id) => {
                let published: i32 = transaction
                    .query_one(
                        "SELECT live_version FROM flows WHERE id = $1::text::uuid",
                        &[&id.as_str()],
                    )
                    .await?
                    .get(0);
                transaction.commit().await?;
                Ok(Replaced {
                    flow: id,
                    created: true,
                    previous_version: None,
                    published_version: published,
                    version,
                })
            }
            Err(validation) => Err(refused(
                tenant,
                &validation,
                "the default flow template was refused by the validator against the organisation's directory, so it was not applied",
            )),
        };
    };
    let id = FlowId::new(target.get::<_, String>(0));
    let name: String = target.get(1);
    let previous: i32 = target.get(2);
    let live: Flow =
        serde_json::from_str(&target.get::<_, String>(3)).map_err(|error| Error::Corrupt {
            what: "flow version",
            reason: error.to_string(),
        })?;
    flow.name = name.clone();
    // What the flow claims by number stays claimed.
    let claimed = live.entries().find_map(|node| match &node.block {
        Block::Inbound(inbound) => Some((inbound.numbers.clone(), inbound.ranges.clone())),
        _ => None,
    });
    if let Some((numbers, ranges)) = claimed {
        for node in &mut flow.nodes {
            if let Block::Inbound(inbound) = &mut node.block {
                inbound.numbers.clone_from(&numbers);
                inbound.ranges.clone_from(&ranges);
            }
        }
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
        PublishOutcome::Published {
            version: published, ..
        } => {
            if recorded.is_some() {
                record_provenance(&transaction, tenant, &id, &version).await?;
            }
            crate::audit::record(
                &transaction,
                Some(tenant),
                Actor::Operator(by),
                "flow.default_replaced",
                &format!(
                    "{name} version {published} replaced live version {previous}, default {version}"
                ),
            )
            .await?;
            transaction.commit().await?;
            Ok(Replaced {
                flow: id,
                created: false,
                previous_version: Some(previous),
                published_version: published,
                version,
            })
        }
        PublishOutcome::Refused { validation } => Err(refused(
            tenant,
            &validation,
            "the default flow template was refused by the validator against the organisation's directory, so it did not replace the flow",
        )),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use siphon_pbx_flow::directory::{Directory, StaticDirectory};
    use siphon_pbx_flow::executor::{Command, Outcome, Step};
    use siphon_pbx_flow::ids::{PromptId, VoiceBotId};
    use siphon_pbx_flow::sim::{AttachmentAnswer, BotAnswer, Scenario, Simulation, simulate};
    use siphon_pbx_flow::validate::{IssueCode, validate};

    use super::*;

    const OPERATOR_BOT: &str = "operator-bot";

    fn provided() -> StaticDirectory {
        StaticDirectory::new().with_deployment_voice_bot(OPERATOR_BOT)
    }

    fn scenario(bot: Option<BotAnswer>) -> Scenario {
        let mut scenario: Scenario = serde_json::from_value(serde_json::json!({
            "start": "2026-10-21T15:28:00Z",
            "caller_number": "+15550142",
            "dialled_number": "+15550177",
        }))
        .expect("scenario");
        scenario.bot = bot;
        scenario
    }

    fn run(directory: &dyn Directory, bot: Option<BotAnswer>) -> Simulation {
        simulate(
            Arc::new(document("Example Office")),
            directory,
            &scenario(bot),
        )
        .expect("simulation")
    }

    fn hung_up_at(simulation: &Simulation) -> String {
        match &simulation.outcome {
            Outcome::HungUp { node } => node.to_string(),
            other => panic!("expected a hang-up, got {other:?}"),
        }
    }

    fn bot_started(simulation: &Simulation) -> Option<VoiceBotId> {
        simulation
            .commands
            .iter()
            .find_map(|timed| match &timed.command {
                Command::StartVoiceBot { bot, .. } => Some(bot.clone()),
                _ => None,
            })
    }

    /// The document's shape, written out. A change to [`build`] fails this until the expectation is updated,
    /// and updating it is the moment to bump [`DOCUMENT_REVISION`], which is what makes organisations that
    /// were given the older document eligible for the new one.
    #[test]
    fn the_documents_shape_is_pinned_to_the_revision_that_versions_it() {
        let shape = |flow: &Flow| -> String {
            let mut text = format!("{:?}", flow.name);
            for node in &flow.nodes {
                text.push_str(&format!(
                    "\n{} @{},{} {}",
                    node.id,
                    node.position.x,
                    node.position.y,
                    serde_json::to_string(&node.block).expect("block")
                ));
            }
            for edge in &flow.edges {
                text.push_str(&format!("\n{}.{} -> {}", edge.from, edge.port, edge.to));
            }
            text
        };
        let notice = PromptId::from("notice");
        assert_eq!(
            DOCUMENT_REVISION, 1,
            "the revision this shape was pinned at"
        );
        assert_eq!(
            shape(&document("Example Office")),
            [
                "\"Every call to the voice bot\"",
                "inbound @40,160 {\"type\":\"inbound\",\"numbers\":[],\"ranges\":[],\"catch_all\":true}",
            ]
            .join("\n")
            + &format!(
                "\nvoice-bot @360,160 {}\nbot-finished @680,80 {{\"type\":\"hang_up\"}}\nno-bot @680,240 {{\"type\":\"hang_up\"}}\ninbound.next -> voice-bot\nvoice-bot.completed -> bot-finished\nvoice-bot.unavailable -> no-bot",
                serde_json::to_string(&Block::VoiceBot(VoiceBot {
                    bot: None,
                    pool: None,
                    instructions: instructions("Example Office"),
                    max_secs: DEFAULT_VOICE_SECS,
                    destinations: None,
                }))
                .expect("block")
            )
        );
        let recording = shape(&recording_document("Example Office", &notice));
        assert!(
            recording.contains("recording-notice @320,160")
                && recording.contains("record-call @600,160")
                && recording.contains(&format!("\"max_secs\":{RECORDING_MAX_SECS}"))
                && recording.contains("record-call.failed -> voice-bot")
                && recording.contains("inbound.next -> recording-notice"),
            "{recording}"
        );
        assert_eq!(default_version(false), "plain/1");
        assert_eq!(default_version(true), "recording/1");
    }

    #[test]
    fn the_flow_validates_against_a_new_organisation_with_the_operators_bot_without_a_word() {
        let flow = document("Example Office");
        let validation = validate(&flow, &provided());
        assert!(validation.issues.is_empty(), "{:#?}", validation.issues);
        assert!(validation.is_publishable());
        // It claims the catch-all and nothing else, so anything the administrator draws later wins over it.
        let claims = flows::inbound_claims(&flow).expect("claims");
        assert!(claims.catch_all);
        assert!(claims.numbers.is_empty() && claims.ranges.is_empty());
        // The control: against no bot anywhere it is still publishable, with the warning any unnamed block
        // gets, so the silence above is the operator's bot being there.
        let nowhere = validate(&flow, &StaticDirectory::new());
        assert_eq!(nowhere.with_code(IssueCode::NoVoiceBot).count(), 1);
        assert!(nowhere.is_publishable());
    }

    #[test]
    fn a_bot_that_finishes_the_conversation_leaves_by_completed_and_the_call_is_hung_up() {
        let finished = run(&provided(), Some(BotAnswer::Finishes { after_ms: 5_000 }));
        assert_eq!(bot_started(&finished), Some(VoiceBotId::from(OPERATOR_BOT)));
        assert_eq!(hung_up_at(&finished), FINISHED);
    }

    #[test]
    fn a_bot_that_cannot_serve_the_call_leaves_by_unavailable_and_the_call_is_hung_up() {
        for answer in [
            BotAnswer::Unavailable {
                reason: "the bot's socket would not open".to_owned(),
            },
            // Taken and never reported on: the block's own deadline ends it, not a call left waiting.
            BotAnswer::Silent,
        ] {
            let simulation = run(&provided(), Some(answer.clone()));
            assert_eq!(
                bot_started(&simulation),
                Some(VoiceBotId::from(OPERATOR_BOT)),
                "{answer:?}"
            );
            assert_eq!(hung_up_at(&simulation), NO_BOT, "{answer:?}");
        }
    }

    #[test]
    fn once_the_operators_bot_is_removed_the_call_is_hung_up_at_once_rather_than_left_waiting() {
        // What an organisation created with this flow gets after the operator removes the bot: no bot is
        // started, and the call ends straight away by the unavailable port.
        let scenario = scenario(Some(BotAnswer::Finishes { after_ms: 5_000 }));
        let removed = simulate(
            Arc::new(document("Example Office")),
            &StaticDirectory::new(),
            &scenario,
        )
        .expect("simulation");
        assert_eq!(bot_started(&removed), None);
        assert_eq!(hung_up_at(&removed), NO_BOT);
        assert_eq!(removed.ended_at, scenario.start);
        // The control: the same scenario with the bot there reaches it and finishes.
        assert_eq!(
            hung_up_at(&run(&provided(), scenario.bot.clone())),
            FINISHED
        );
    }

    const NOTICE: &str = "00000000-0000-4000-8000-0000000000aa";

    fn recording_provided() -> StaticDirectory {
        provided().with_prompt(NOTICE, 4_000)
    }

    fn run_recording(directory: &dyn Directory, scenario: Scenario) -> Simulation {
        simulate(
            Arc::new(recording_document(
                "Example Office",
                &PromptId::from(NOTICE),
            )),
            directory,
            &scenario,
        )
        .expect("simulation")
    }

    fn left_by(simulation: &Simulation, node: &str, port: &str) -> bool {
        simulation.trace.iter().any(|entry| {
            entry.node.as_ref().is_some_and(|id| id.as_str() == node)
                && matches!(&entry.step, Step::Left { port: left, .. } if left.as_str() == port)
        })
    }

    fn commands_of(simulation: &Simulation) -> Vec<String> {
        simulation
            .commands
            .iter()
            .filter_map(|timed| match &timed.command {
                Command::Play { prompt } => Some(format!("play {prompt}")),
                Command::StartCallRecording { max_secs } => Some(format!("record {max_secs}")),
                Command::StartVoiceBot { .. } => Some("bot".to_owned()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn without_a_notice_the_document_is_exactly_the_one_every_organisation_has_always_started_with()
    {
        // The positive control for everything below: the plain document has no announcement and no record
        // step, and `recording_document` is not it.
        let plain = document("Example Office");
        let kinds = |flow: &Flow| -> Vec<&'static str> {
            flow.nodes
                .iter()
                .map(|node| match node.block {
                    Block::Inbound(_) => "inbound",
                    Block::Announcement(_) => "announcement",
                    Block::RecordCall(_) => "record_call",
                    Block::VoiceBot(_) => "voice_bot",
                    Block::HangUp => "hang_up",
                    _ => "other",
                })
                .collect()
        };
        assert_eq!(
            kinds(&plain),
            ["inbound", "voice_bot", "hang_up", "hang_up"]
        );
        assert_eq!(plain.edges.len(), 3);
        let recording = recording_document("Example Office", &PromptId::from(NOTICE));
        assert_eq!(
            kinds(&recording),
            [
                "inbound",
                "announcement",
                "record_call",
                "voice_bot",
                "hang_up",
                "hang_up"
            ]
        );
        assert_ne!(plain, recording);
    }

    #[test]
    fn the_plain_document_is_byte_for_byte_what_it_was_before_recording_existed() {
        // Written out by hand from the document as it stood before `recording_document`, so a change to the
        // shared builder that moved a node, an id or an edge of the plain flow is caught by something that
        // does not share the builder.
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
        let before = Flow {
            name: "Every call to the voice bot".to_owned(),
            nodes: vec![
                node(
                    "inbound",
                    40.0,
                    160.0,
                    Block::Inbound(Inbound {
                        numbers: Vec::new(),
                        ranges: Vec::new(),
                        catch_all: true,
                    }),
                ),
                node(
                    "voice-bot",
                    360.0,
                    160.0,
                    Block::VoiceBot(VoiceBot {
                        bot: None,
                        pool: None,
                        instructions: "You answer the telephone for Example Office. Greet the caller, find out what they need and help them as well as you can. When the conversation is over, say goodbye.".to_owned(),
                        max_secs: 600,
                        destinations: None,
                    }),
                ),
                node("bot-finished", 680.0, 80.0, Block::HangUp),
                node("no-bot", 680.0, 240.0, Block::HangUp),
            ],
            edges: vec![
                edge("inbound", "next", "voice-bot"),
                edge("voice-bot", "completed", "bot-finished"),
                edge("voice-bot", "unavailable", "no-bot"),
            ],
        };
        assert_eq!(
            serde_json::to_string(&document("Example Office")).expect("json"),
            serde_json::to_string(&before).expect("json")
        );
    }

    #[test]
    fn the_recording_flow_is_inbound_then_the_notice_then_the_record_step_then_the_bot() {
        let flow = recording_document("Example Office", &PromptId::from(NOTICE));
        let edges: Vec<(String, String, String)> = flow
            .edges
            .iter()
            .map(|edge| {
                (
                    edge.from.to_string(),
                    edge.port.to_string(),
                    edge.to.to_string(),
                )
            })
            .collect();
        let expected =
            |from: &str, port: &str, to: &str| (from.to_owned(), port.to_owned(), to.to_owned());
        assert_eq!(
            edges,
            [
                expected("inbound", "next", "recording-notice"),
                expected("recording-notice", "next", "record-call"),
                expected("record-call", "next", "voice-bot"),
                // A call the media engine cannot record is still served, unrecorded.
                expected("record-call", "failed", "voice-bot"),
                expected("voice-bot", "completed", "bot-finished"),
                expected("voice-bot", "unavailable", "no-bot"),
            ]
        );
        let record = flow
            .nodes
            .iter()
            .find_map(|node| match &node.block {
                Block::RecordCall(record) => Some(record.clone()),
                _ => None,
            })
            .expect("a record step");
        // The notice is its own announcement step, so the record step plays nothing of its own.
        assert_eq!(record.announcement, None);
        assert_eq!(record.max_secs, RECORDING_MAX_SECS);
        assert!(RECORDING_MAX_SECS > u32::from(DEFAULT_VOICE_SECS));
        let notice = flow
            .nodes
            .iter()
            .find_map(|node| match &node.block {
                Block::Announcement(announcement) => Some(announcement.prompt.clone()),
                _ => None,
            })
            .expect("an announcement");
        assert_eq!(notice, PromptId::from(NOTICE));
    }

    #[test]
    fn the_recording_flow_validates_with_the_notice_in_the_organisations_prompts() {
        let flow = recording_document("Example Office", &PromptId::from(NOTICE));
        let validation = validate(&flow, &recording_provided());
        assert!(validation.issues.is_empty(), "{:#?}", validation.issues);
        assert!(validation.is_publishable());
        let claims = flows::inbound_claims(&flow).expect("claims");
        assert!(claims.catch_all && claims.numbers.is_empty() && claims.ranges.is_empty());
    }

    #[test]
    fn the_flow_validates_with_the_notice_step_removed() {
        let mut flow = recording_document("Example Office", &PromptId::from(NOTICE));
        flow.nodes
            .retain(|node| !matches!(node.block, Block::Announcement(_)));
        flow.edges.retain(|edge| {
            edge.from.as_str() != "recording-notice" && edge.to.as_str() != "recording-notice"
        });
        flow.edges.push(Edge {
            from: NodeId::from(ENTRY),
            port: port::NEXT.into(),
            to: NodeId::from("record-call"),
        });
        // Without the notice nothing names the prompt, so it validates against an organisation without it.
        let validation = validate(&flow, &provided());
        assert!(validation.issues.is_empty(), "{:#?}", validation.issues);
        assert!(validation.is_publishable());
        // The control: the same flow with the notice step in it needs the prompt.
        let with_notice = recording_document("Example Office", &PromptId::from(NOTICE));
        assert_eq!(
            validate(&with_notice, &provided())
                .with_code(IssueCode::UnknownPrompt)
                .count(),
            1
        );
    }

    #[test]
    fn the_flow_validates_with_the_record_step_removed() {
        let mut flow = recording_document("Example Office", &PromptId::from(NOTICE));
        flow.nodes
            .retain(|node| !matches!(node.block, Block::RecordCall(_)));
        flow.edges.retain(|edge| {
            edge.from.as_str() != "record-call" && edge.to.as_str() != "record-call"
        });
        flow.edges.push(Edge {
            from: NodeId::from("recording-notice"),
            port: port::NEXT.into(),
            to: NodeId::from(BOT),
        });
        let validation = validate(&flow, &recording_provided());
        assert!(validation.issues.is_empty(), "{:#?}", validation.issues);
        assert!(validation.is_publishable());
    }

    #[test]
    fn a_call_hears_the_notice_then_is_recorded_then_reaches_the_bot_and_is_hung_up_when_it_finishes()
     {
        let simulation = run_recording(
            &recording_provided(),
            scenario(Some(BotAnswer::Finishes { after_ms: 5_000 })),
        );
        assert_eq!(
            commands_of(&simulation),
            [
                format!("play {NOTICE}"),
                format!("record {RECORDING_MAX_SECS}"),
                "bot".to_owned()
            ]
        );
        assert_eq!(hung_up_at(&simulation), FINISHED);
    }

    #[test]
    fn a_bot_that_cannot_serve_a_recorded_call_leaves_by_unavailable_and_the_call_is_hung_up() {
        let simulation = run_recording(
            &recording_provided(),
            scenario(Some(BotAnswer::Unavailable {
                reason: "the bot's socket would not open".to_owned(),
            })),
        );
        assert_eq!(
            commands_of(&simulation).last().map(String::as_str),
            Some("bot")
        );
        assert_eq!(hung_up_at(&simulation), NO_BOT);
    }

    #[test]
    fn a_call_the_engine_will_not_record_is_still_served_by_the_bot_unrecorded() {
        for answer in [
            AttachmentAnswer::Refused {
                reason: "the engine would not record".to_owned(),
            },
            // The engine said nothing: the step's own deadline ends the wait.
            AttachmentAnswer::Never,
        ] {
            let mut refused = scenario(Some(BotAnswer::Finishes { after_ms: 5_000 }));
            refused.recording = Some(answer.clone());
            let simulation = run_recording(&recording_provided(), refused);
            let commands = commands_of(&simulation);
            assert_eq!(
                commands.last().map(String::as_str),
                Some("bot"),
                "{answer:?}"
            );
            assert_eq!(hung_up_at(&simulation), FINISHED, "{answer:?}");
            // The failure is in the call path, which is what the call log shows.
            assert!(
                left_by(&simulation, "record-call", "failed"),
                "{answer:?}: {:#?}",
                simulation.trace
            );
        }
        // The control: an engine that records goes by `next`, so the two ports are told apart.
        let simulation = run_recording(
            &recording_provided(),
            scenario(Some(BotAnswer::Finishes { after_ms: 5_000 })),
        );
        assert!(left_by(&simulation, "record-call", "next"));
        assert!(!left_by(&simulation, "record-call", "failed"));
    }

    #[test]
    fn once_the_operators_bot_is_removed_a_recorded_call_is_hung_up_by_the_unavailable_port() {
        let scenario = scenario(Some(BotAnswer::Finishes { after_ms: 5_000 }));
        let removed = run_recording(&StaticDirectory::new().with_prompt(NOTICE, 4_000), scenario);
        assert_eq!(hung_up_at(&removed), NO_BOT);
    }

    #[test]
    fn an_organisation_that_sets_up_a_bot_of_its_own_reaches_that_one_instead() {
        let own = provided().with_voice_bot("assistant");
        let simulation = run(&own, Some(BotAnswer::Finishes { after_ms: 1_000 }));
        assert_eq!(
            bot_started(&simulation),
            Some(VoiceBotId::from("assistant"))
        );
        assert_eq!(hung_up_at(&simulation), FINISHED);
    }

    #[test]
    fn a_default_flow_amended_to_the_operators_bot_keeps_reaching_it_after_the_organisation_adds_its_own()
     {
        let mut amended = document("Example Office");
        let operator = VoiceBotId::from("operator");
        assert!(flows::set_voice_bot(&mut amended, Some(&operator)).expect("a voice block"));
        let own = provided().with_voice_bot("assistant");
        let reached = simulate(
            Arc::new(amended.clone()),
            &own,
            &scenario(Some(BotAnswer::Finishes { after_ms: 1_000 })),
        )
        .expect("simulation");
        assert_eq!(
            bot_started(&reached),
            Some(VoiceBotId::from(OPERATOR_BOT)),
            "the operator's bot, not the organisation's"
        );
        assert_eq!(hung_up_at(&reached), FINISHED);
        // The control, on the same directory: the plain default (naming none) goes to the organisation's bot,
        // so the call above reached the operator's because the flow names it.
        let plain = run(&own, Some(BotAnswer::Finishes { after_ms: 1_000 }));
        assert_eq!(bot_started(&plain), Some(VoiceBotId::from("assistant")));
        // Clearing the name takes the flow back to the organisation's own bot.
        assert!(flows::set_voice_bot(&mut amended, None).expect("a voice block"));
        assert_eq!(amended, document("Example Office"));
    }

    #[test]
    fn the_bot_is_told_whose_telephone_it_is_answering() {
        let simulation = run(&provided(), Some(BotAnswer::Finishes { after_ms: 1_000 }));
        let told = simulation
            .commands
            .iter()
            .find_map(|timed| match &timed.command {
                Command::StartVoiceBot { instructions, .. } => Some(instructions.clone()),
                _ => None,
            })
            .expect("a bot was started");
        assert!(told.contains("Example Office"), "{told}");
    }
}
