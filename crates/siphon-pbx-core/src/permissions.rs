//! Permission groups: what an administrator lets a member manage of the console.
//!
//! A [`Section`] is one part of the console. A group names some of them and has members; a member holds
//! the union of the sections of every group they are in, on top of what a member has anyway (their own
//! extensions, voicemail and calls). An administrator has every section already, so being in a group
//! gives them nothing.
//!
//! Only the sections that cannot be used to become an administrator are [`Section`]s at all: users,
//! invitations, roles, these groups, API tokens, access rules, the audit log and packet captures are an
//! administrator's and have no name here, which is also what the CHECK on `permission_groups.sections`
//! says. A group is the unit of grant so that a later mapping of identity-provider groups onto them needs
//! no new concept.

use std::collections::BTreeSet;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::{PermissionGroupId, TenantId, UserId, clean_name, is_uuid, time};

/// One part of the console a member can be let manage. The names are stored, sent over the API and listed
/// in the CHECK of `permission_groups.sections`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    /// Flows, the simulator and the flow copilot.
    Flows,
    /// Schedules and the toggles and overrides they work with.
    Schedules,
    /// The prompt library.
    Prompts,
    /// Queues.
    Queues,
    /// Extensions, their credentials, provisioning links and registrations.
    Extensions,
    /// Every mailbox and its messages, not only the member's own.
    Mailboxes,
    /// Every call in the call log, its path trace and transcript, not only the member's own.
    Calls,
    /// Every recording (listing, playing, downloading and deleting), not only the member's own. Its own
    /// section so that reading the call log never carries the power to hear what was said.
    Recordings,
    /// Feature codes.
    FeatureCodes,
    /// Trunks.
    Trunks,
    /// The organisation's settings: name, languages, dialling plan, outbound flow, mail server and
    /// version information.
    Settings,
    /// Teams, Arnacon and the transfer destinations.
    Integrations,
    /// Where caller data and audio can be sent: AI providers, the transcriber, recording delivery,
    /// announcement endpoints and voice bots (a bot's address is where a live call's audio goes). Its own
    /// section so that managing a trunk or a flow never carries the power to point recordings or
    /// transcripts at an address of the member's choosing.
    DataSharing,
}

impl Section {
    /// Every section that can be granted.
    pub const ALL: [Self; 13] = [
        Self::Flows,
        Self::Schedules,
        Self::Prompts,
        Self::Queues,
        Self::Extensions,
        Self::Mailboxes,
        Self::Calls,
        Self::Recordings,
        Self::FeatureCodes,
        Self::Trunks,
        Self::Settings,
        Self::Integrations,
        Self::DataSharing,
    ];

    /// The name stored, sent over the API and shown to the console.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Flows => "flows",
            Self::Schedules => "schedules",
            Self::Prompts => "prompts",
            Self::Queues => "queues",
            Self::Extensions => "extensions",
            Self::Mailboxes => "mailboxes",
            Self::Calls => "calls",
            Self::Recordings => "recordings",
            Self::FeatureCodes => "feature_codes",
            Self::Trunks => "trunks",
            Self::Settings => "settings",
            Self::Integrations => "integrations",
            Self::DataSharing => "data_sharing",
        }
    }

    /// A section read from the database.
    fn parse(stored: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|section| section.as_str() == stored)
            .ok_or_else(|| Error::Corrupt {
                what: "permission section",
                reason: format!("{stored:?} is not a section"),
            })
    }
}

/// The sections a user holds, sorted and without repeats.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sections(BTreeSet<Section>);

impl Sections {
    /// No section: what a member in no group holds.
    pub fn none() -> Self {
        Self::default()
    }

    /// Every section: what an administrator holds.
    pub fn every() -> Self {
        Self(Section::ALL.into_iter().collect())
    }

    /// Whether `section` is held.
    pub fn contains(&self, section: Section) -> bool {
        self.0.contains(&section)
    }

    /// The sections, in a stable order.
    pub fn iter(&self) -> impl Iterator<Item = Section> + '_ {
        self.0.iter().copied()
    }
}

impl FromIterator<Section> for Sections {
    fn from_iter<T: IntoIterator<Item = Section>>(sections: T) -> Self {
        Self(sections.into_iter().collect())
    }
}

/// A permission group, with the users in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PermissionGroup {
    pub id: PermissionGroupId,
    pub name: String,
    pub sections: Vec<Section>,
    pub members: Vec<UserId>,
    pub created_at: jiff::Timestamp,
}

/// A group as created or changed. Who is in it is set apart, with [`set_members`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupSettings {
    pub name: String,
    #[serde(default)]
    pub sections: Vec<Section>,
}

fn check_id(id: &PermissionGroupId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("permission group"))
    }
}

fn sorted(sections: &[Section]) -> Vec<Section> {
    sections
        .iter()
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn names(sections: &[Section]) -> Vec<&'static str> {
    sections.iter().map(|section| section.as_str()).collect()
}

const COLUMNS: &str =
    "permission_groups.id::text, permission_groups.name, permission_groups.sections,
     permission_groups.created_at,
     coalesce((SELECT array_agg(permission_group_members.user_id::text
                                ORDER BY permission_group_members.user_id)
               FROM permission_group_members
               WHERE permission_group_members.group_id = permission_groups.id), '{}')";

fn from_row(row: &tokio_postgres::Row) -> Result<PermissionGroup> {
    let stored: Vec<String> = row.get(2);
    let sections: Sections = stored
        .iter()
        .map(|name| Section::parse(name))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .collect();
    let members: Vec<String> = row.get(4);
    Ok(PermissionGroup {
        id: PermissionGroupId::new(row.get::<_, String>(0)),
        name: row.get(1),
        sections: sections.iter().collect(),
        members: members.into_iter().map(UserId::new).collect(),
        created_at: time::timestamp(row.get::<_, SystemTime>(3))?,
    })
}

/// Every group of the organisation, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<PermissionGroup>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM permission_groups
                 WHERE permission_groups.tenant_id = $1::text::uuid
                 ORDER BY permission_groups.name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// One group.
pub async fn get(
    database: &Database,
    tenant: &TenantId,
    id: &PermissionGroupId,
) -> Result<PermissionGroup> {
    check_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM permission_groups
                 WHERE permission_groups.tenant_id = $1::text::uuid
                   AND permission_groups.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("permission group"))?;
    from_row(&row)
}

/// Create a group with no members.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    settings: &GroupSettings,
) -> Result<PermissionGroup> {
    let name = clean_name("permission group", &settings.name)?;
    let sections = sorted(&settings.sections);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let id: String = transaction
        .query_one(
            "INSERT INTO permission_groups (tenant_id, name, sections)
             VALUES ($1::text::uuid, $2, $3::text[]) RETURNING id::text",
            &[&tenant.as_str(), &name, &names(&sections)],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a permission group named \u{201c}{name}\u{201d} already exists")
        }))?
        .get(0);
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "permission_group.created",
        &describe(&name, &sections),
    )
    .await?;
    let row = read(&transaction, tenant, &id).await?;
    transaction.commit().await?;
    from_row(&row)
}

fn describe(name: &str, sections: &[Section]) -> String {
    format!("{name}: {}", names(sections).join(", "))
}

async fn read(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &str,
) -> Result<tokio_postgres::Row> {
    Ok(client
        .query_one(
            &format!(
                "SELECT {COLUMNS} FROM permission_groups
                 WHERE permission_groups.tenant_id = $1::text::uuid
                   AND permission_groups.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id],
        )
        .await?)
}

/// Rename a group and replace the sections it grants. Takes effect on its members' next request.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &PermissionGroupId,
    settings: &GroupSettings,
) -> Result<PermissionGroup> {
    check_id(id)?;
    let name = clean_name("permission group", &settings.name)?;
    let sections = sorted(&settings.sections);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .query_opt(
            "UPDATE permission_groups SET name = $3, sections = $4::text[]
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING 1",
            &[&tenant.as_str(), &id.as_str(), &name, &names(&sections)],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a permission group named \u{201c}{name}\u{201d} already exists")
        }))?
        .ok_or(Error::NotFound("permission group"))?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "permission_group.updated",
        &describe(&name, &sections),
    )
    .await?;
    let row = read(&transaction, tenant, id.as_str()).await?;
    transaction.commit().await?;
    from_row(&row)
}

/// Delete a group. Its members lose what only it granted, on their next request.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &PermissionGroupId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM permission_groups WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("permission group"))?
        .get(0);
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "permission_group.deleted",
        &name,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// Replace who is in a group. Every one of them must be a user of this organisation.
pub async fn set_members(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &PermissionGroupId,
    members: &[UserId],
) -> Result<PermissionGroup> {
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
    // Locked, so a group deleted meanwhile is not found rather than a member row failing its reference.
    let name: String = transaction
        .query_opt(
            "SELECT name FROM permission_groups
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("permission group"))?
        .get(0);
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
            "DELETE FROM permission_group_members
             WHERE tenant_id = $1::text::uuid AND group_id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?;
    transaction
        .execute(
            "INSERT INTO permission_group_members (tenant_id, group_id, user_id)
             SELECT $1::text::uuid, $2::text::uuid, member
             FROM unnest($3::text[]::uuid[]) AS member",
            &[&tenant.as_str(), &id.as_str(), &wanted],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "permission_group.members_changed",
        &format!("{name}: {} members", wanted.len()),
    )
    .await?;
    let row = read(&transaction, tenant, id.as_str()).await?;
    transaction.commit().await?;
    from_row(&row)
}

/// The sections a user holds through their groups, read afresh so a change takes effect on the next
/// request. This is the union over every group they are in; it says nothing of their role, which is the
/// caller's to apply (an administrator holds [`Sections::every`] whatever this returns).
pub async fn sections_of(
    database: &Database,
    tenant: &TenantId,
    user: &UserId,
) -> Result<Sections> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT DISTINCT section
             FROM permission_group_members
             JOIN permission_groups
               ON permission_groups.tenant_id = permission_group_members.tenant_id
              AND permission_groups.id = permission_group_members.group_id,
             unnest(permission_groups.sections) AS section
             WHERE permission_group_members.tenant_id = $1::text::uuid
               AND permission_group_members.user_id = $2::text::uuid",
            &[&tenant.as_str(), &user.as_str()],
        )
        .await?;
    let sections = rows
        .iter()
        .map(|row| Section::parse(row.get(0)))
        .collect::<Result<Vec<_>>>()?;
    Ok(sections.into_iter().collect())
}

/// The groups a user is in, by name: what the console shows beside a person.
pub async fn groups_of(
    database: &Database,
    tenant: &TenantId,
    user: &UserId,
) -> Result<Vec<String>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT permission_groups.name
             FROM permission_group_members
             JOIN permission_groups
               ON permission_groups.tenant_id = permission_group_members.tenant_id
              AND permission_groups.id = permission_group_members.group_id
             WHERE permission_group_members.tenant_id = $1::text::uuid
               AND permission_group_members.user_id = $2::text::uuid
             ORDER BY permission_groups.name",
            &[&tenant.as_str(), &user.as_str()],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_section_round_trips_through_its_stored_name_and_the_names_are_distinct() {
        let mut seen = BTreeSet::new();
        for section in Section::ALL {
            assert_eq!(
                Section::parse(section.as_str()).expect("a section"),
                section
            );
            assert!(seen.insert(section.as_str()), "{section:?} repeats a name");
            let json = serde_json::to_string(&section).expect("json");
            assert_eq!(json, format!("\"{}\"", section.as_str()));
        }
        assert_eq!(seen.len(), 13);
    }

    #[test]
    fn a_name_that_would_escalate_is_not_a_section() {
        for name in [
            "users", "tokens", "audit", "access", "admin", "captures", "Flows",
        ] {
            assert!(Section::parse(name).is_err(), "{name}");
            assert!(
                serde_json::from_str::<Section>(&format!("\"{name}\"")).is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_set_of_sections_has_each_once_and_an_administrators_has_them_all() {
        let held: Sections = [Section::Flows, Section::Flows, Section::Trunks]
            .into_iter()
            .collect();
        assert_eq!(held.iter().count(), 2);
        assert!(held.contains(Section::Trunks));
        assert!(!held.contains(Section::Settings));
        assert!(!Sections::none().contains(Section::Flows));
        assert!(
            Section::ALL
                .into_iter()
                .all(|s| Sections::every().contains(s))
        );
    }
}
