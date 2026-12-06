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
//! **Registered means available, and an agent already on a call is not told apart here.** The three
//! states the flow crate has are available, busy and unavailable, and what Postgres can answer for is
//! the third: a binding that has not lapsed. An agent who is on another call is therefore offered the
//! caller, their phone answers `486 Busy Here`, and the queue reads that as an offer that failed and
//! rests them for the retry pause before trying the next agent. That is a wasted ring rather than a
//! wrong one, and it self-corrects; reading "busy" off the dialog-state store instead would be wrong
//! in a worse direction, because that store holds nothing for an extension nobody is watching and
//! (P51) nothing for a call the extension itself placed.

use std::collections::HashSet;

use siphon_pbx_flow::directory::{ExtensionState, MailboxSettings, StaticDirectory};
use siphon_pbx_flow::ids::{ExtensionId, MailboxId, PromptId, ToggleId, TrunkId};
use siphon_pbx_flow::model::FlowDirection;

use crate::db::Database;
use crate::error::{Error, Result};
use crate::extensions::CallForwarding;
use crate::{
    TenantId, announcement_endpoints, deployment_announcement_endpoint, deployment_voice_bot,
    organisation, queues, registrations, schedules, teams, transfer_destinations, trunks,
    voice_bots,
};

/// Everything a flow can name, as it stands at `now`.
pub async fn load(
    database: &Database,
    tenant: &TenantId,
    now: jiff::Timestamp,
) -> Result<StaticDirectory> {
    // Before the one connection is taken, because it needs one of its own.
    let registered: HashSet<ExtensionId> = registrations::list_extensions(database, tenant)
        .await?
        .into_iter()
        .map(|registration| registration.number)
        .collect();
    let connection = database.get().await?;
    let tenant_param = tenant.as_str();
    let mut directory = StaticDirectory::new();

    for row in connection
        .query(
            "SELECT number, outbound_caller_id, do_not_disturb, forward_always, forward_busy,
                    forward_no_answer, forward_no_answer_seconds, withhold_caller_id,
                    reject_anonymous
             FROM extensions WHERE tenant_id = $1::text::uuid",
            &[&tenant_param],
        )
        .await?
    {
        let extension = ExtensionId::from(row.get::<_, String>(0));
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
        let state = if registered.contains(&extension) {
            ExtensionState::Available
        } else {
            ExtensionState::Unavailable
        };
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
    drop(connection);
    // Through the schedules' own read, so an override that has lapsed is cleared here as well.
    for record in schedules::list(database, tenant, now).await? {
        directory = directory.with_schedule(record.id.clone(), record.schedule);
        if let Some(override_state) = record.override_state {
            directory = directory.with_schedule_override(record.id, override_state);
        }
    }
    for queue in queues::list(database, tenant).await? {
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
    if let Some(plan) = organisation::dialling_plan(database, tenant).await? {
        directory = directory.with_number_plan(plan);
    }
    // The numbers the organisation owns, which a flow may claim and nothing else.
    let owned = {
        let connection = database.get().await?;
        crate::numbers::owned(&*connection, tenant).await?
    };
    directory = directory.with_owned_numbers(owned);
    // Which bots exist, never where any of them is: a flow names a bot, and what the validator and the
    // executor have to settle is which bot a voice block resolves to. The endpoint is read on the call's
    // own path, by the adapter, once that is settled.
    for bot in voice_bots::ids(database, tenant).await? {
        directory = directory.with_voice_bot(bot.as_str());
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
