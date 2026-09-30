//! The directory a flow sees, read from Postgres in one go.
//!
//! Validation and simulation run against a snapshot: everything a flow can name, loaded into the
//! flow crate's [`StaticDirectory`]. Live state (registrations, queue logins) has no source yet, so
//! every extension reads as unavailable and no dynamic member as logged in; the simulator's scenario
//! says who is there, which is what a "what if" question needs anyway.

use siphon_pbx_flow::directory::{ExtensionState, MailboxSettings, StaticDirectory};
use siphon_pbx_flow::ids::{ExtensionId, MailboxId, PromptId, ToggleId, TrunkId};

use crate::db::Database;
use crate::error::{Error, Result};
use crate::{TenantId, organisation, queues, schedules, trunks, voice_bots};

/// Everything a flow can name, as it stands at `now`.
pub async fn load(
    database: &Database,
    tenant: &TenantId,
    now: jiff::Timestamp,
) -> Result<StaticDirectory> {
    let connection = database.get().await?;
    let tenant_param = tenant.as_str();
    let mut directory = StaticDirectory::new();

    for row in connection
        .query(
            "SELECT number FROM extensions WHERE tenant_id = $1::text::uuid",
            &[&tenant_param],
        )
        .await?
    {
        directory = directory.with_extension_state(
            ExtensionId::from(row.get::<_, String>(0)),
            ExtensionState::Unavailable,
        );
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
        directory = directory.with_trunk(TrunkId::from(trunk.id.to_string()));
    }
    if let Some(plan) = organisation::dialling_plan(database, tenant).await? {
        directory = directory.with_number_plan(plan);
    }
    // Which bots exist, never where any of them is: a flow names a bot, and what the validator and the
    // executor have to settle is which bot a voice block resolves to. The endpoint is read on the call's
    // own path, by the adapter, once that is settled.
    for bot in voice_bots::ids(database, tenant).await? {
        directory = directory.with_voice_bot(bot.as_str());
    }
    Ok(directory)
}
