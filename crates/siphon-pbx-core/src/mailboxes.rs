//! Voicemail boxes: where a voicemail block records messages, with an optional greeting and a
//! length limit.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::{MailboxId, PromptId};
use siphon_pbx_flow::model::Reference;
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::references::ensure_unused;
use crate::{TenantId, clean_name, is_uuid};

/// The limits on how long a message may be.
pub const MESSAGE_SECS: std::ops::RangeInclusive<u32> = 10..=3600;

/// A mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mailbox {
    pub id: MailboxId,
    pub name: String,
    pub greeting: Option<PromptId>,
    /// `None` takes the default length.
    pub max_message_secs: Option<u32>,
}

/// A mailbox as created or changed.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxSettings {
    pub name: String,
    #[serde(default)]
    pub greeting: Option<PromptId>,
    #[serde(default)]
    pub max_message_secs: Option<u32>,
}

fn check_id(id: &MailboxId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("mailbox"))
    }
}

async fn checked(
    client: &impl GenericClient,
    tenant: &TenantId,
    settings: &MailboxSettings,
) -> Result<(String, Option<String>, Option<i32>)> {
    let name = clean_name("mailbox", &settings.name)?;
    let max = match settings.max_message_secs {
        Some(secs) if !MESSAGE_SECS.contains(&secs) => {
            return Err(Error::Invalid(format!(
                "a message may last between {} and {} seconds",
                MESSAGE_SECS.start(),
                MESSAGE_SECS.end()
            )));
        }
        Some(secs) => {
            Some(i32::try_from(secs).map_err(|_| Error::Invalid("out of range".to_owned()))?)
        }
        None => None,
    };
    if let Some(greeting) = &settings.greeting {
        let exists = is_uuid(greeting.as_str())
            && client
                .query_opt(
                    "SELECT 1 FROM prompts WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                    &[&tenant.as_str(), &greeting.as_str()],
                )
                .await?
                .is_some();
        if !exists {
            return Err(Error::Invalid(
                "the greeting is not in the announcement library".to_owned(),
            ));
        }
    }
    Ok((
        name,
        settings
            .greeting
            .as_ref()
            .map(|greeting| greeting.as_str().to_owned()),
        max,
    ))
}

fn from_row(row: &tokio_postgres::Row) -> Mailbox {
    Mailbox {
        id: MailboxId::from(row.get::<_, String>(0)),
        name: row.get(1),
        greeting: row.get::<_, Option<String>>(2).map(PromptId::from),
        max_message_secs: row
            .get::<_, Option<i32>>(3)
            .and_then(|secs| u32::try_from(secs).ok()),
    }
}

const COLUMNS: &str = "id::text, name, greeting_prompt_id::text, max_message_secs";

/// All mailboxes, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<Mailbox>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM mailboxes WHERE tenant_id = $1::text::uuid ORDER BY name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    Ok(rows.iter().map(from_row).collect())
}

/// Create a mailbox.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    settings: &MailboxSettings,
) -> Result<Mailbox> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let (name, greeting, max) = checked(&transaction, tenant, settings).await?;
    let row = transaction
        .query_one(
            &format!(
                "INSERT INTO mailboxes (tenant_id, name, greeting_prompt_id, max_message_secs)
                 VALUES ($1::text::uuid, $2, $3::text::uuid, $4) RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &name, &greeting, &max],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a mailbox named \u{201c}{name}\u{201d} already exists")
        }))?;
    audit::record(&transaction, Some(tenant), by, "mailbox.created", &name).await?;
    transaction.commit().await?;
    Ok(from_row(&row))
}

/// Change a mailbox.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &MailboxId,
    settings: &MailboxSettings,
) -> Result<Mailbox> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let (name, greeting, max) = checked(&transaction, tenant, settings).await?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE mailboxes SET name = $3, greeting_prompt_id = $4::text::uuid, max_message_secs = $5
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &id.as_str(), &name, &greeting, &max],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a mailbox named \u{201c}{name}\u{201d} already exists")
        }))?
        .ok_or(Error::NotFound("mailbox"))?;
    audit::record(&transaction, Some(tenant), by, "mailbox.updated", &name).await?;
    transaction.commit().await?;
    Ok(from_row(&row))
}

/// Delete a mailbox no flow uses.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &MailboxId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(&transaction, tenant, Reference::Mailbox(id), "mailbox").await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM mailboxes WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("mailbox"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "mailbox.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}
