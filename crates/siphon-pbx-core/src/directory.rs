//! The directory a flow sees, read from Postgres in one go.
//!
//! Validation and simulation run against a snapshot: everything a flow can name, loaded into the
//! flow crate's [`StaticDirectory`]. Live state (registrations, queue logins) has no source yet, so
//! every extension reads as unavailable and no dynamic member as logged in; the simulator's scenario
//! says who is there, which is what a "what if" question needs anyway.

use siphon_pbx_flow::directory::{ExtensionState, MailboxSettings, StaticDirectory};
use siphon_pbx_flow::ids::{ExtensionId, MailboxId, PromptId, ScheduleId, ToggleId};

use crate::db::Database;
use crate::error::Error;
use crate::error::{Result, parse_stored};
use crate::{TenantId, queues};

/// Everything a flow can name, as of now.
pub async fn load(database: &Database, tenant: &TenantId) -> Result<StaticDirectory> {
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
            "SELECT id::text, greeting_prompt_id::text, max_message_secs FROM mailboxes
             WHERE tenant_id = $1::text::uuid",
            &[&tenant_param],
        )
        .await?
    {
        directory = directory.with_mailbox(
            MailboxId::from(row.get::<_, String>(0)),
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
            "SELECT id::text, definition::text, override_state::text FROM schedules
             WHERE tenant_id = $1::text::uuid",
            &[&tenant_param],
        )
        .await?
    {
        let id = ScheduleId::from(row.get::<_, String>(0));
        directory = directory.with_schedule(id.clone(), parse_stored("schedule", row.get(1))?);
        if let Some(json) = row.get::<_, Option<&str>>(2) {
            directory =
                directory.with_schedule_override(id, parse_stored("schedule override", json)?);
        }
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
    for queue in queues::list(database, tenant).await? {
        directory = directory.with_queue(queue.id, queue.settings);
    }
    Ok(directory)
}
