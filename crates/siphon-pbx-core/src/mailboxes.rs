//! Voicemail boxes: where a voicemail block records messages, with an optional greeting and a
//! length limit.

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::{ExtensionId, MailboxId, PromptId};
use siphon_pbx_flow::model::Reference;
use tokio_postgres::GenericClient;

use crate::access::{Viewer, visible_mailbox};
use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::references::ensure_unused;
use crate::{TenantId, UserId, clean_name, is_uuid};

/// The limits on how long a message may be.
pub const MESSAGE_SECS: std::ops::RangeInclusive<u32> = 10..=3600;

/// Whether a new message in a mailbox is emailed to the people it belongs to (the holder of a mailbox of
/// an extension's own, the members of a shared one), and whether the recording goes with it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailDelivery {
    /// Nothing is emailed.
    #[default]
    Off,
    /// An email says who called, when and for how long, and links to the Voicemail page. No audio.
    Notify,
    /// The same email with the recording attached, which sends recorded speech off the box.
    Attach,
}

impl EmailDelivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Notify => "notify",
            Self::Attach => "attach",
        }
    }

    pub(crate) fn from_stored(text: &str) -> Result<Self> {
        match text {
            "off" => Ok(Self::Off),
            "notify" => Ok(Self::Notify),
            "attach" => Ok(Self::Attach),
            other => Err(Error::Corrupt {
                what: "mailbox",
                reason: format!("{other} is not a way of emailing a message"),
            }),
        }
    }
}

/// A mailbox.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Mailbox {
    pub id: MailboxId,
    pub name: String,
    pub greeting: Option<PromptId>,
    /// `None` takes the default length.
    pub max_message_secs: Option<u32>,
    /// The extension this mailbox belongs to, or `None` for one a team shares. A flow reaches this
    /// one by ringing its extension as well as by naming it.
    pub extension: Option<ExtensionId>,
    /// The users an administrator has given this mailbox to, when a team shares it. Always empty for a
    /// mailbox of an extension's own, which is its holder's.
    pub members: Vec<UserId>,
    /// Whether a new message is emailed to them, and with the recording or without.
    pub email_delivery: EmailDelivery,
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
    /// Off when not given: attaching sends recorded speech off the box, so it is never a default.
    #[serde(default)]
    pub email_delivery: EmailDelivery,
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

fn from_row(row: &tokio_postgres::Row) -> Result<Mailbox> {
    Ok(Mailbox {
        id: MailboxId::from(row.get::<_, String>(0)),
        name: row.get(1),
        greeting: row.get::<_, Option<String>>(2).map(PromptId::from),
        max_message_secs: row
            .get::<_, Option<i32>>(3)
            .and_then(|secs| u32::try_from(secs).ok()),
        extension: row.get::<_, Option<String>>(4).map(ExtensionId::from),
        members: row
            .get::<_, Vec<String>>(5)
            .into_iter()
            .map(UserId::new)
            .collect(),
        email_delivery: EmailDelivery::from_stored(row.get(6))?,
    })
}

const COLUMNS: &str = "mailboxes.id::text, mailboxes.name, mailboxes.greeting_prompt_id::text,
     mailboxes.max_message_secs, mailboxes.extension_number,
     ARRAY(SELECT mailbox_members.user_id::text FROM mailbox_members
           WHERE mailbox_members.mailbox_id = mailboxes.id
           ORDER BY mailbox_members.user_id),
     mailboxes.email_delivery";

/// The name a mailbox of one extension's own carries: the extension's name and its number, so the
/// voicemail list and a flow's mailbox picker read like the directory does. Kept inside the same 80
/// characters any other mailbox name has, so its settings can still be saved unchanged.
pub fn personal_name(extension_name: &str, number: &ExtensionId) -> String {
    let suffix = format!(" ({number})");
    let room = 80usize.saturating_sub(suffix.chars().count());
    let name: String = extension_name.trim().chars().take(room).collect();
    format!("{name}{suffix}")
}

/// Give `number` the mailbox of its own, in a transaction that has just created or is changing the
/// extension. The caller records the audit line, since this is part of what it is doing.
pub(crate) async fn insert_personal(
    client: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
    extension_name: &str,
) -> Result<Mailbox> {
    let name = personal_name(extension_name, number);
    let row = client
        .query_one(
            &format!(
                "INSERT INTO mailboxes (tenant_id, name, extension_number)
                 VALUES ($1::text::uuid, $2, $3) RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &name, &number.as_str()],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("extension {number} already has a mailbox of its own")
        }))?;
    from_row(&row)
}

/// Rename the mailbox `number` owns, if it has one, to follow the extension's new name.
pub(crate) async fn rename_personal(
    client: &impl GenericClient,
    tenant: &TenantId,
    number: &ExtensionId,
    extension_name: &str,
) -> Result<()> {
    client
        .execute(
            "UPDATE mailboxes SET name = $3 WHERE tenant_id = $1::text::uuid AND extension_number = $2",
            &[
                &tenant.as_str(),
                &number.as_str(),
                &personal_name(extension_name, number),
            ],
        )
        .await?;
    Ok(())
}

/// Give an extension the mailbox of its own back, after an administrator took it away. Every
/// extension is created with one, so this is the way back rather than the way in.
pub async fn create_for_extension(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    number: &ExtensionId,
) -> Result<Mailbox> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let extension_name: String = transaction
        .query_opt(
            "SELECT name FROM extensions WHERE tenant_id = $1::text::uuid AND number = $2",
            &[&tenant.as_str(), &number.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("extension"))?
        .get(0);
    let mailbox = insert_personal(&transaction, tenant, number, &extension_name).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "mailbox.created",
        &mailbox.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(mailbox)
}

/// The mailboxes `viewer` may see, by name: every one for an administrator, for a member the mailboxes of
/// the extensions they hold and the shared ones they were given.
pub async fn list(database: &Database, viewer: &Viewer) -> Result<Vec<Mailbox>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM mailboxes WHERE {} ORDER BY name",
                visible_mailbox(1, 2)
            ),
            &[&viewer.tenant().as_str(), &viewer.member()],
        )
        .await?;
    rows.iter().map(from_row).collect()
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
                "INSERT INTO mailboxes (tenant_id, name, greeting_prompt_id, max_message_secs, email_delivery)
                 VALUES ($1::text::uuid, $2, $3::text::uuid, $4, $5) RETURNING {COLUMNS}"
            ),
            &[
                &tenant.as_str(),
                &name,
                &greeting,
                &max,
                &settings.email_delivery.as_str(),
            ],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a mailbox named \u{201c}{name}\u{201d} already exists")
        }))?;
    audit::record(&transaction, Some(tenant), by, "mailbox.created", &name).await?;
    transaction.commit().await?;
    from_row(&row)
}

/// Change a mailbox. A mailbox of an extension's own keeps its name: it follows the extension, so
/// renaming it here would last until the next time the extension is renamed and no longer.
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
    let existing = transaction
        .query_opt(
            "SELECT name, extension_number FROM mailboxes
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("mailbox"))?;
    if let Some(number) = existing.get::<_, Option<String>>(1)
        && name != existing.get::<_, String>(0)
    {
        return Err(Error::Invalid(format!(
            "this mailbox belongs to extension {number} and is named after it; rename the extension"
        )));
    }
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE mailboxes SET name = $3, greeting_prompt_id = $4::text::uuid, max_message_secs = $5,
                     email_delivery = $6
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING {COLUMNS}"
            ),
            &[
                &tenant.as_str(),
                &id.as_str(),
                &name,
                &greeting,
                &max,
                &settings.email_delivery.as_str(),
            ],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a mailbox named \u{201c}{name}\u{201d} already exists")
        }))?
        .ok_or(Error::NotFound("mailbox"))?;
    audit::record(&transaction, Some(tenant), by, "mailbox.updated", &name).await?;
    transaction.commit().await?;
    from_row(&row)
}

/// Say who, besides the organisation's administrators, reads the shared mailbox `id`: exactly `members`,
/// replacing whoever did before. An empty list takes it back from everybody.
///
/// Only a mailbox a team shares takes members. A mailbox of an extension's own is read by whoever holds
/// the extension, and giving it to somebody else as well would be a second answer to whose it is; who
/// holds the extension is the thing to change instead.
pub async fn set_members(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &MailboxId,
    members: &[UserId],
) -> Result<Mailbox> {
    check_id(id)?;
    let mut wanted: Vec<&str> = members.iter().map(UserId::as_str).collect();
    wanted.sort_unstable();
    wanted.dedup();
    if wanted.iter().any(|user| !is_uuid(user)) {
        return Err(Error::Invalid(
            "a member is not a user of this organisation".to_owned(),
        ));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Locked, so a mailbox deleted meanwhile is not found rather than a member row failing its reference.
    let mailbox = transaction
        .query_opt(
            "SELECT name, extension_number FROM mailboxes
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("mailbox"))?;
    let name: String = mailbox.get(0);
    if let Some(number) = mailbox.get::<_, Option<String>>(1) {
        return Err(Error::Invalid(format!(
            "this mailbox belongs to extension {number} and is read by whoever holds it; give the extension to somebody instead"
        )));
    }
    let known: i64 = transaction
        .query_one(
            "SELECT count(*) FROM users
             WHERE tenant_id = $1::text::uuid AND id = ANY ($2::text[]::uuid[])",
            &[&tenant.as_str(), &wanted],
        )
        .await?
        .get(0);
    if usize::try_from(known).ok() != Some(wanted.len()) {
        return Err(Error::Invalid(
            "a member is not a user of this organisation".to_owned(),
        ));
    }
    transaction
        .execute(
            "DELETE FROM mailbox_members WHERE tenant_id = $1::text::uuid AND mailbox_id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?;
    transaction
        .execute(
            "INSERT INTO mailbox_members (tenant_id, mailbox_id, user_id)
             SELECT $1::text::uuid, $2::text::uuid, member
             FROM unnest($3::text[]::uuid[]) AS member",
            &[&tenant.as_str(), &id.as_str(), &wanted],
        )
        .await?;
    let row = transaction
        .query_one(
            &format!(
                "SELECT {COLUMNS} FROM mailboxes
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "mailbox.members_set",
        &format!(
            "{name} to {} {}",
            wanted.len(),
            if wanted.len() == 1 {
                "member"
            } else {
                "members"
            }
        ),
    )
    .await?;
    transaction.commit().await?;
    from_row(&row)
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
