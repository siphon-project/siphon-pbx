//! The directory a flow sees, read from Postgres in one go.
//!
//! Validation and simulation run against a snapshot: everything a flow can name, loaded into the
//! flow crate's [`StaticDirectory`]. The simulator's scenario says who is there, overriding every
//! extension's state, which is what a "what if" question needs anyway.
//!
//! **An extension's state is its registration, and that is load-bearing for queues.** Every extension
//! used to read as [`ExtensionState::Unavailable`] here, on the grounds that live state had no source —
//! which stopped being true once the registrar started pushing its bindings. The queue engine reads it
//! to decide who is free: with every member unavailable, `QueueEngine::choose` returns nobody and
//! `staffed` answers false, so a live queue would play hold music to a caller and never ring a single
//! agent. So this is not a nicety — it is the difference between a queue that works and one that only
//! looks as though it does.
//!
//! **One other block reads it, and this changes what that block does on a live call.** An Extension
//! status block takes its `all_available` / `some_available` / `none_available` port from how many of
//! the extensions it names are available (`Block::ExtensionStatus`), which on a live call was every
//! time `none_available` — the same "answers, and the answer means nothing" shape. It now answers from
//! the registrations, so such a flow routes the way its simulation always said it would.
//!
//! **Registered means available, unless the cluster says the extension is on a call.** The three states
//! the flow crate has are available, busy and unavailable. Postgres answers for the third (a binding that
//! has not lapsed); **busy comes from [`crate::cluster_busy::ClusterBusy`]**, the one cluster-wide answer
//! the queues and the voice bot's destination state read as well, so an extension on a call the other node
//! carries reads busy here too ([`load_with_cluster_busy`]). Reading "busy" off the dialog-state store
//! instead would be wrong in a worse direction, because that store holds nothing for an extension nobody
//! is watching and (P51) nothing for a call the extension itself placed. [`load`] is the same snapshot
//! without the cluster's word, for a reader that must not wait on the other nodes.

use std::collections::BTreeMap;
use std::time::Duration;

use siphon_pbx_flow::directory::{ExtensionState, MailboxSettings, StaticDirectory};
use siphon_pbx_flow::ids::{ExtensionId, MailboxId, PromptId, ToggleId, TrunkId};
use siphon_pbx_flow::model::FlowDirection;
use siphon_pbx_flow::queue::QueueStrategy;

use crate::cluster_busy::{ClusterBusy, ClusterBusySlot};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::extensions::CallForwarding;
use crate::{
    TenantId, announcement_endpoints, deployment_announcement_endpoint, deployment_voice_bot,
    organisation, queues, registrations, schedules, teams, transfer_destinations, trunks,
    voice_bots,
};

/// How long a directory load waits for the other nodes to say which extensions are on a call. A call's
/// setup reads the directory, so an unresponsive node must not hold every call up for the length of a
/// fan-out; past this the load goes on with what it knows, as [`ClusterBusy`] does for a node it could not
/// ask.
const BUSY_DEADLINE: Duration = Duration::from_secs(1);

/// The live state of the organisation's registered extensions.
#[derive(Debug, Default)]
pub struct LiveExtensionStates {
    states: BTreeMap<ExtensionId, ExtensionState>,
    /// Nodes that did not answer, so what they carry is not in `states`.
    pub unreachable: Vec<String>,
}

impl LiveExtensionStates {
    /// The states `states` names; every other extension is unavailable.
    pub fn of(states: impl IntoIterator<Item = (ExtensionId, ExtensionState)>) -> Self {
        Self {
            states: states.into_iter().collect(),
            unreachable: Vec::new(),
        }
    }

    /// `extension`'s state: available or busy when it is registered, unavailable when it is not.
    pub fn state_of(&self, extension: &ExtensionId) -> ExtensionState {
        self.states
            .get(extension)
            .copied()
            .unwrap_or(ExtensionState::Unavailable)
    }
}

/// Which of `tenant`'s extensions are registered, and which of those `busy` says are on a call or held.
///
/// **The one place an extension's live state is decided**, read by the directory a flow runs against and by
/// the voice bot's destination state, so the two cannot disagree. Fails open: a cluster that does not answer
/// within a second leaves the registered extensions available, and says so.
pub async fn live_extension_states(
    database: &Database,
    tenant: &TenantId,
    busy: &dyn ClusterBusy,
) -> Result<LiveExtensionStates> {
    let registered: Vec<String> = registrations::list_extensions(database, tenant)
        .await?
        .into_iter()
        .map(|registration| registration.number.as_str().to_owned())
        .collect();
    // An extension bound to a Teams user has no phone registered, so the registrations never name it, yet it
    // can be on a call: it is asked about too, and only ever read as busy (it is not "registered and free").
    let teams_bound: Vec<String> = teams::list(database, tenant)
        .await?
        .into_iter()
        .map(|line| line.extension.as_str().to_owned())
        .filter(|extension| !registered.contains(extension))
        .collect();
    let asked: Vec<String> = registered
        .iter()
        .chain(teams_bound.iter())
        .cloned()
        .collect();
    let report = if asked.is_empty() {
        crate::cluster_busy::ClusterBusyReport::default()
    } else {
        match tokio::time::timeout(BUSY_DEADLINE, busy.busy(tenant, &asked)).await {
            Ok(report) => report,
            Err(_) => {
                tracing::warn!(
                    organisation = %tenant,
                    "the cluster did not say which extensions are on a call in time; reading them by \
                     their registrations alone"
                );
                crate::cluster_busy::ClusterBusyReport {
                    busy: BTreeMap::new(),
                    unreachable: vec!["the cluster".to_owned()],
                }
            }
        }
    };
    let mut states: BTreeMap<ExtensionId, ExtensionState> = registered
        .into_iter()
        .map(|number| {
            let state = if report.busy.contains_key(&number) {
                ExtensionState::Busy
            } else {
                ExtensionState::Available
            };
            (ExtensionId::from(number), state)
        })
        .collect();
    for number in teams_bound {
        if report.busy.contains_key(&number) {
            states.insert(ExtensionId::from(number), ExtensionState::Busy);
        }
    }
    Ok(LiveExtensionStates {
        states,
        unreachable: report.unreachable,
    })
}

/// Everything a flow can name, as it stands at `now`, with no extension read as busy: for a reader that
/// does not need the cluster's word. [`load_with_cluster_busy`] is the one that asks it.
pub async fn load(
    database: &Database,
    tenant: &TenantId,
    now: jiff::Timestamp,
) -> Result<StaticDirectory> {
    load_with_cluster_busy(database, tenant, now, &ClusterBusySlot::default()).await
}

/// [`load`], with an extension that `busy` says is on a call anywhere in the cluster read as busy.
pub async fn load_with_cluster_busy(
    database: &Database,
    tenant: &TenantId,
    now: jiff::Timestamp,
    busy: &dyn ClusterBusy,
) -> Result<StaticDirectory> {
    // Before the one connection is taken, because it needs one of its own.
    let live = live_extension_states(database, tenant, busy).await?;
    load_with_live_states(database, tenant, now, &live).await
}

/// [`load`], with each extension's state taken from `live`: for a reader that has already asked the cluster
/// ([`live_extension_states`]) and needs to know which nodes did not answer, which the directory does not carry.
pub async fn load_with_live_states(
    database: &Database,
    tenant: &TenantId,
    now: jiff::Timestamp,
    live: &LiveExtensionStates,
) -> Result<StaticDirectory> {
    let connection = database.get().await?;
    let tenant_param = tenant.as_str();
    let mut directory = StaticDirectory::new();

    for row in connection
        .query(
            "SELECT number, outbound_caller_id, do_not_disturb, forward_always, forward_busy,
                    forward_no_answer, forward_no_answer_seconds, withhold_caller_id,
                    reject_anonymous, name
             FROM extensions WHERE tenant_id = $1::text::uuid",
            &[&tenant_param],
        )
        .await?
    {
        let extension = ExtensionId::from(row.get::<_, String>(0));
        // What a call's history calls the phone it rang.
        directory = directory.with_extension_name(extension.clone(), row.get::<_, String>(9));
        // The number is shown to a carrier as the organisation's own, so it is read only while it still is:
        // a flow republished without it, or a number since handed to another organisation, is no longer one
        // this extension may present, and the call then shows the trunk's own number instead.
        if let Some(caller_id) = row.get::<_, Option<String>>(1) {
            if crate::numbers::owns(&*connection, tenant, &caller_id).await? {
                directory =
                    directory.with_extension_outbound_caller_id(extension.clone(), caller_id);
            } else {
                tracing::warn!(
                    organisation = %tenant,
                    %extension,
                    "an extension's outbound caller id is no longer one of the organisation's numbers; \
                     its calls show the trunk's number instead"
                );
            }
        }
        // Do-not-disturb and the forwards are carried beside the registration, not folded into it: a ring of
        // the one extension needs to tell "switched off" from "not registered" (the second may still be
        // reached another way), while every other reader just sees the extension as unavailable.
        if row.get::<_, bool>(2) {
            directory = directory.with_do_not_disturb(extension.clone());
        }
        // Carried beside the others so a call placed from the extension reads it with the directory it already
        // has, as the call's own setup applies it (`siphon_pbx_control::actor`).
        if row.get::<_, bool>(7) {
            directory = directory.with_withhold_caller_id(extension.clone());
        }
        // Read by the flow when a call is placed to the extension itself, so an anonymous caller is refused
        // there and not rung through.
        if row.get::<_, bool>(8) {
            directory = directory.with_reject_anonymous(extension.clone());
        }
        let seconds: i32 = row.get(6);
        let forwarding = CallForwarding {
            always: row.get(3),
            busy: row.get(4),
            no_answer: row.get(5),
            no_answer_seconds: u16::try_from(seconds).map_err(|_| Error::Corrupt {
                what: "extension forward",
                reason: format!("{seconds} is not a number of seconds"),
            })?,
        }
        .for_flow()?;
        if forwarding.is_set() {
            directory = directory.with_forwarding(extension.clone(), forwarding);
        }
        let state = live.state_of(&extension);
        directory = directory.with_extension_state(extension, state);
    }
    for row in connection
        .query(
            "SELECT id::text, duration_ms FROM prompts WHERE tenant_id = $1::text::uuid",
            &[&tenant_param],
        )
        .await?
    {
        let duration = u64::try_from(row.get::<_, i64>(1)).map_err(|_| Error::Corrupt {
            what: "prompt",
            reason: "negative duration".to_owned(),
        })?;
        directory = directory.with_prompt(PromptId::from(row.get::<_, String>(0)), duration);
    }
    for row in connection
        .query(
            "SELECT id::text, greeting_prompt_id::text, max_message_secs, extension_number
             FROM mailboxes WHERE tenant_id = $1::text::uuid",
            &[&tenant_param],
        )
        .await?
    {
        let mailbox = MailboxId::from(row.get::<_, String>(0));
        // A mailbox of one extension's own is a mailbox like any other, and the extension it belongs
        // to as well: that is what a flow aimed at the ringing extension's mailbox resolves through.
        if let Some(extension) = row.get::<_, Option<String>>(3) {
            directory =
                directory.with_extension_mailbox(ExtensionId::from(extension), mailbox.clone());
        }
        directory = directory.with_mailbox(
            mailbox,
            MailboxSettings {
                greeting: row.get::<_, Option<String>>(1).map(PromptId::from),
                max_secs: row
                    .get::<_, Option<i32>>(2)
                    .and_then(|secs| u32::try_from(secs).ok()),
            },
        );
    }
    for row in connection
        .query(
            "SELECT id::text, is_on FROM toggles WHERE tenant_id = $1::text::uuid",
            &[&tenant_param],
        )
        .await?
    {
        directory = directory.with_toggle(ToggleId::from(row.get::<_, String>(0)), row.get(1));
    }
    // The organisation's flows, with the way each goes and whether a version is live: what a go-to-flow
    // block is validated against, and nothing of what is in them. The way a flow goes is the one expression the
    // flow list uses: the live version's entry block, else the draft's.
    for row in connection
        .query(
            concat!(
                "SELECT flows.id::text, flows.live_version IS NOT NULL, ",
                crate::flows::flow_direction_sql!(),
                " FROM flows WHERE flows.tenant_id = $1::text::uuid"
            ),
            &[&tenant_param],
        )
        .await?
    {
        let direction = match row.get::<_, String>(2).as_str() {
            "outbound" => FlowDirection::Outbound,
            _ => FlowDirection::Inbound,
        };
        directory = directory.with_flow(row.get::<_, String>(0), direction, row.get(1));
    }
    // Who is logged in to which queue: what makes a member who logs in one the queue may offer a caller to.
    for (queue, extension) in crate::queue_agents::logins(&*connection, tenant).await? {
        directory = directory.with_queue_login(queue, extension);
    }
    for (queue, extension) in crate::queue_agents::pauses(&*connection, tenant).await? {
        directory = directory.with_queue_pause(queue, extension);
    }
    drop(connection);
    // Through the schedules' own read, so an override that has lapsed is cleared here as well.
    for record in schedules::list(database, tenant, now).await? {
        directory = directory.with_schedule(record.id.clone(), record.schedule);
        if let Some(override_state) = record.override_state {
            directory = directory.with_schedule_override(record.id, override_state);
        }
    }
    let queue_records = queues::list(database, tenant).await?;
    // What a queue that offers by percentage has answered today, so its choice judges each agent's share by
    // the same counts on every node. Read only when some queue offers that way, and carried only for those
    // queues: the snapshot is taken on every call's setup, and no other strategy reads it.
    let weighted: std::collections::BTreeSet<_> = queue_records
        .iter()
        .filter(|queue| queue.settings.strategy == QueueStrategy::Weighted)
        .map(|queue| queue.id.clone())
        .collect();
    if !weighted.is_empty() {
        for (queue, agent, answered) in
            crate::queue_counts::answered_today(database, tenant, now).await?
        {
            if weighted.contains(&queue) {
                directory = directory.with_queue_answered_today(queue, agent, answered);
            }
        }
    }
    for queue in queue_records {
        directory = directory.with_queue(queue.id, queue.settings);
    }
    for trunk in trunks::list(database, tenant).await? {
        let id = TrunkId::from(trunk.id.to_string());
        directory = if trunk.carries_extensions {
            directory.with_trunk_carrying_extensions(id.clone())
        } else {
            directory.with_trunk(id.clone())
        };
        // A call forwarded to a number outside, or dialled out over every outbound trunk, goes out through
        // the trunks that carry calls out, in name order: the first that takes it wins.
        if trunk.direction != trunks::Direction::Inbound {
            directory = directory.with_forwarding_trunk(id);
        }
    }
    // The business numbers that can place a call to WhatsApp: a dial out naming any other takes `no_route`.
    for number in crate::whatsapp::placing_calls(database, tenant).await? {
        directory = directory.with_whatsapp_number_placing_calls(number);
    }
    if let Some(plan) = organisation::dialling_plan(database, tenant).await? {
        directory = directory.with_number_plan(plan);
    }
    // The numbers the organisation owns, which a flow may claim and nothing else.
    let owned = {
        let connection = database.get().await?;
        crate::numbers::owned(&*connection, tenant).await?
    };
    directory = directory.with_owned_numbers(owned);
    // Which of them each trunk is delivered and presents, which a called-number caller ID reads.
    let by_trunk = {
        let connection = database.get().await?;
        crate::numbers::by_trunk(&*connection, tenant).await?
    };
    for (trunk, numbers) in by_trunk {
        directory = directory.with_trunk_numbers(TrunkId::from(trunk.to_string()), numbers);
    }
    // Which bots exist, never where any of them is: a flow names a bot, and what the validator and the
    // executor have to settle is which bot a voice block resolves to. The endpoint is read on the call's
    // own path, by the adapter, once that is settled.
    for bot in voice_bots::ids(database, tenant).await? {
        directory = directory.with_voice_bot(bot.as_str());
    }
    // How many calls each of them holds right now, so a queue judges a bot agent's maximum by the same count
    // a voice block's pool does.
    for (bot, calls) in crate::bot_pools::active_calls(database, tenant).await? {
        directory = directory.with_bot_active_calls(bot, calls);
    }
    // Which announcement endpoints exist, never where any of them is: a remote announcement names one, and
    // what the validator and the simulator settle is whether it is the organisation's. Where it is, and the
    // token it is asked with, are read on the call's own path.
    for endpoint in announcement_endpoints::ids(database, tenant).await? {
        directory = directory.with_announcement_endpoint(endpoint);
    }
    // The one the operator provides for every organisation, admitted for each of them: a remote announcement
    // may name it beside its own, and the validator and the simulator need only know that it exists. Where it
    // is and what it is signed with are read on the call's own path, as an organisation's are.
    if let Some(endpoint) = deployment_announcement_endpoint::id(database).await? {
        directory = directory.with_announcement_endpoint(endpoint);
    }
    // The operator's bot, beside the organisation's rather than among them: the flow crate decides when a
    // block reaches it, and one snapshot carrying both is what keeps the validator, the simulator and a live
    // call giving the same answer.
    // And whether organisations may use bots of their own at all, read with it: off, every voice block
    // resolves to the operator's bot whatever it names.
    let provided = deployment_voice_bot::for_directory(database).await?;
    if let Some(bot) = provided.id {
        directory = directory.with_deployment_voice_bot(bot.as_str());
    }
    directory = directory.with_organisations_may_add_bots(provided.organisations_may_add_bots);
    // Which extensions ring a Microsoft Teams user. Read whether or not this deployment is a Teams SBC: a
    // binding says where the extension rings, and a deployment that stopped being an SBC leaves those
    // extensions unreachable rather than quietly ringing a phone nobody set up for them.
    for line in teams::list(database, tenant).await? {
        directory = directory.with_teams_line(line.extension);
    }
    // Which extensions ring an Arnacon app beside their phones, and as which identity. Read whether or not
    // this deployment runs an app listener, for the reason Teams lines are: the live call is what knows
    // whether the app can be reached.
    for line in crate::arnacon::list(database, tenant).await? {
        directory = directory.with_app_line(line.extension, line.identity);
    }
    // Which extensions have an IMS line: a forward from one to a number outside leaves through the core,
    // so it needs no trunk of the organisation's own.
    for line in crate::ims_lines::list(database, tenant).await? {
        directory = directory.with_ims_line(line.extension);
    }
    // The names of the organisation's transfer destinations, never where they lead: a voice block narrows its
    // bot to some of them, and the validator checks it names only what the organisation lists.
    let connection = database.get().await?;
    for name in transfer_destinations::names(&*connection, tenant).await? {
        directory = directory.with_transfer_destination(name);
    }
    Ok(directory)
}
