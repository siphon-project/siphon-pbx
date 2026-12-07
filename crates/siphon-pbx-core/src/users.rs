//! An organisation's people: its users, each an administrator or a member, and the one-time links an
//! administrator makes to add somebody.
//!
//! The first administrator still comes through the operator's invite ([`crate::invites`]). Everybody
//! after that is invited from inside the organisation, by a link shown once to copy, which is also
//! emailed to them when a mail server is set up ([`crate::invite_email`]). An administrator sets the
//! organisation up; a member sees only what is theirs ([`crate::access`]).
//!
//! An organisation always keeps an administrator. Every change that could take its last one away (a
//! role change, a removal) takes a lock of the organisation's own first and counts the others under it, so
//! two administrators demoting each other at the same moment cannot leave nobody in charge.

use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::{ExtensionId, LanguageTag};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::organisation::{Organisation, zone};
use crate::sessions::{SessionUser, hash_password};
use crate::setup::clean_email;
use crate::{TenantId, UserId, clean_name, is_uuid, password, time};

/// How long an invite to join an organisation stays usable.
pub const USER_INVITE_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The first half of the advisory lock that serialises changes to an organisation's administrators; the
/// second half is a hash of the organisation's id, so organisations never wait on each other.
const ADMINISTRATORS_LOCK: i32 = 0x5350_5241;

/// What a user of an organisation may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Sets the organisation up: everything its hostname offers.
    Admin,
    /// Reaches only what is theirs: the voicemail of the extensions they hold, and their own account.
    Member,
}

impl Role {
    /// The role as the database stores it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }

    /// A role read from the database.
    pub(crate) fn parse(stored: &str) -> Result<Self> {
        match stored {
            "admin" => Ok(Self::Admin),
            "member" => Ok(Self::Member),
            other => Err(Error::Corrupt {
                what: "role",
                reason: format!("{other:?} is not a role"),
            }),
        }
    }
}

/// A user of an organisation, as its list of users shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct User {
    pub id: UserId,
    pub name: String,
    pub email: String,
    pub role: Role,
    /// The extensions they hold, by number.
    pub extensions: Vec<ExtensionId>,
    pub created_at: jiff::Timestamp,
    /// Linked to a person at the organisation's identity provider, so they can sign in through it.
    pub identity_provider: bool,
    /// The administrator role was given by the identity provider's groups, so the next sign-in takes it back
    /// if the provider no longer says so. False for a role an administrator set by hand, which no sign-in
    /// touches.
    pub admin_from_identity_provider: bool,
    /// The names of the permission groups the identity provider put them in, which the next sign-in takes
    /// back the same way. A group an administrator put them in by hand is not listed and is never taken back.
    pub identity_provider_groups: Vec<String>,
    /// The language they speak on a call, as a BCP 47 tag, or none while nobody has said. Not the language
    /// the console speaks to them (`locale`): this is what a call is translated from and into.
    pub spoken_language: Option<LanguageTag>,
    /// Their authenticator app is on. Read-only: an administrator sees who has not enrolled, and resetting a
    /// lost factor stays with `siphon-pbx operator reset-second-factor`.
    pub second_factor: bool,
    /// How many passkeys they can sign in with now: those made for the address the organisation's passkeys
    /// are made for. Read-only, like `second_factor`.
    pub passkeys: i64,
}

/// An invite that has not been used yet and has not expired. The link itself is never kept.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OpenInvite {
    pub id: String,
    pub email: String,
    pub role: Role,
    /// The name of the administrator who made it, while they are still a user here.
    pub invited_by: Option<String>,
    pub expires_at: jiff::Timestamp,
}

/// Everybody in an organisation, and everybody invited to it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct People {
    pub users: Vec<User>,
    pub invites: Vec<OpenInvite>,
}

/// An invite just made. The token is for the link and is shown once; no `Debug`, so it cannot end up
/// in a log.
#[derive(Clone, PartialEq, Eq)]
pub struct IssuedUserInvite {
    pub id: String,
    pub token: String,
    pub email: String,
    pub role: Role,
    pub expires_at: jiff::Timestamp,
}

/// What an open invite to join an organisation says, for the page that accepts it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserInviteDetails {
    pub email: String,
    pub role: Role,
    pub organisation: Organisation,
    pub expires_at: jiff::Timestamp,
}

/// What somebody accepting an invite types; the address and the role are the invite's.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Joining {
    pub name: String,
    pub password: String,
}

/// The extensions `user` holds, by number.
pub async fn held_extensions(
    database: &Database,
    tenant: &TenantId,
    user: &UserId,
) -> Result<Vec<ExtensionId>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT number FROM extensions
             WHERE tenant_id = $1::text::uuid AND user_id = $2::text::uuid
             ORDER BY length(number), number",
            &[&tenant.as_str(), &user.as_str()],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| ExtensionId::from(row.get::<_, String>(0)))
        .collect())
}

const USER_COLUMNS: &str = "users.id::text, users.name, users.email, users.role, users.created_at,
     COALESCE(array_agg(extensions.number ORDER BY length(extensions.number), extensions.number)
              FILTER (WHERE extensions.number IS NOT NULL), '{}'),
     users.oidc_subject IS NOT NULL, users.admin_from_identity_provider,
     COALESCE((SELECT array_agg(permission_groups.name ORDER BY permission_groups.name)
               FROM permission_group_members
               JOIN permission_groups ON permission_groups.id = permission_group_members.group_id
               WHERE permission_group_members.user_id = users.id
                 AND permission_group_members.from_identity_provider), '{}'),
     users.spoken_language,
     EXISTS (SELECT 1 FROM second_factors
             WHERE second_factors.user_id = users.id AND second_factors.confirmed_at IS NOT NULL),
     (SELECT count(*) FROM passkeys WHERE passkeys.user_id = users.id
        AND passkeys.rp_id = (SELECT tenant_hostnames.hostname FROM tenant_hostnames
                              WHERE tenant_hostnames.tenant_id = users.tenant_id
                              ORDER BY tenant_hostnames.created_at, tenant_hostnames.hostname LIMIT 1))";

const USER_FROM: &str = "users LEFT JOIN extensions
       ON extensions.tenant_id = users.tenant_id AND extensions.user_id = users.id";

fn user_from_row(row: &tokio_postgres::Row) -> Result<User> {
    Ok(User {
        id: UserId::new(row.get::<_, String>(0)),
        name: row.get(1),
        email: row.get(2),
        role: Role::parse(row.get(3))?,
        created_at: time::timestamp(row.get(4))?,
        extensions: row
            .get::<_, Vec<String>>(5)
            .into_iter()
            .map(ExtensionId::from)
            .collect(),
        identity_provider: row.get(6),
        admin_from_identity_provider: row.get(7),
        identity_provider_groups: row.get(8),
        spoken_language: stored_spoken_language(row.get(9))?,
        second_factor: row.get(10),
        passkeys: row.get(11),
    })
}

/// A spoken language read from the database, which only [`set_spoken_language`] writes and the table checks
/// the shape of, so a value that does not parse is corrupt rather than invalid.
fn stored_spoken_language(stored: Option<String>) -> Result<Option<LanguageTag>> {
    stored
        .map(|tag| {
            LanguageTag::parse(&tag).map_err(|error| Error::Corrupt {
                what: "spoken language",
                reason: error.to_string(),
            })
        })
        .transpose()
}

async fn user_in(client: &impl GenericClient, tenant: &TenantId, id: &UserId) -> Result<User> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {USER_COLUMNS} FROM {USER_FROM}
                 WHERE users.tenant_id = $1::text::uuid AND users.id = $2::text::uuid
                 GROUP BY users.id"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("user"))?;
    user_from_row(&row)
}

/// Everybody in the organisation, by name, and the invites nobody has used yet.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<People> {
    let connection = database.get().await?;
    let users = connection
        .query(
            &format!(
                "SELECT {USER_COLUMNS} FROM {USER_FROM}
                 WHERE users.tenant_id = $1::text::uuid
                 GROUP BY users.id ORDER BY lower(users.name), users.email"
            ),
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(user_from_row)
        .collect::<Result<Vec<_>>>()?;
    let invites = connection
        .query(
            "SELECT user_invites.id::text, user_invites.email, user_invites.role, users.name,
                    user_invites.expires_at
             FROM user_invites LEFT JOIN users
               ON users.tenant_id = user_invites.tenant_id AND users.id = user_invites.issued_by
             WHERE user_invites.tenant_id = $1::text::uuid
               AND user_invites.accepted_at IS NULL AND user_invites.expires_at > now()
             ORDER BY user_invites.created_at, user_invites.email",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| {
            Ok(OpenInvite {
                id: row.get(0),
                email: row.get(1),
                role: Role::parse(row.get(2))?,
                invited_by: row.get(3),
                expires_at: time::timestamp(row.get::<_, SystemTime>(4))?,
            })
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(People { users, invites })
}

/// Take the lock that serialises changes to the organisation's administrators, in `transaction`. Held
/// until it commits or rolls back.
pub(crate) async fn lock_administrators(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<()> {
    client
        .execute(
            "SELECT pg_advisory_xact_lock($1, hashtext($2))",
            &[&ADMINISTRATORS_LOCK, &tenant.as_str()],
        )
        .await?;
    Ok(())
}

/// Refuse a change by a user who is no longer an administrator of the organisation, checked under the
/// lock. Their request was let in while they were one; an administrator demoted a moment ago must not
/// finish a change they no longer have the right to make. An operator acting as the organisation is not a
/// user of it and is not asked.
pub(crate) async fn still_an_administrator(
    client: &impl GenericClient,
    tenant: &TenantId,
    by: Actor<'_>,
) -> Result<()> {
    let Actor::User(user) = by else {
        return Ok(());
    };
    let administrator: bool = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM users
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid AND role = 'admin')",
            &[&tenant.as_str(), &user.user_id.as_str()],
        )
        .await?
        .get(0);
    if administrator {
        Ok(())
    } else {
        Err(Error::Conflict(
            "your own account is no longer an administrator of this organisation".to_owned(),
        ))
    }
}

/// Refuse taking `user` out of the organisation's administrators when nobody else is one, checked under
/// the lock.
pub(crate) async fn another_administrator_remains(
    client: &impl GenericClient,
    tenant: &TenantId,
    user: &UserId,
) -> Result<()> {
    let others: i64 = client
        .query_one(
            "SELECT count(*) FROM users
             WHERE tenant_id = $1::text::uuid AND role = 'admin' AND id <> $2::text::uuid",
            &[&tenant.as_str(), &user.as_str()],
        )
        .await?
        .get(0);
    if others > 0 {
        Ok(())
    } else {
        Err(Error::Conflict(
            "an organisation needs an administrator: make somebody else one first".to_owned(),
        ))
    }
}

/// Invite `email` to join the organisation as `role`. Refused for an address that already has an account
/// here. An open invite made before for the same address is void from now on, so making another is also
/// how a link that went astray is withdrawn.
pub async fn invite(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    email: &str,
    role: Role,
) -> Result<IssuedUserInvite> {
    let email = clean_email(email)?;
    let (token, token_hash) = password::new_token()?;
    let expires_at = SystemTime::now() + USER_INVITE_LIFETIME;
    let issued_by = match by {
        Actor::User(user) => Some(user.user_id.as_str()),
        Actor::Operator(_) => None,
    };

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_administrators(&transaction, tenant).await?;
    still_an_administrator(&transaction, tenant, by).await?;
    let taken: bool = transaction
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM users
                 WHERE tenant_id = $1::text::uuid AND lower(email) = lower($2))",
            &[&tenant.as_str(), &email],
        )
        .await?
        .get(0);
    if taken {
        return Err(Error::Conflict(format!(
            "{email} already has an account in this organisation"
        )));
    }
    transaction
        .execute(
            "DELETE FROM user_invites
             WHERE tenant_id = $1::text::uuid AND lower(email) = lower($2) AND accepted_at IS NULL",
            &[&tenant.as_str(), &email],
        )
        .await?;
    let id: String = transaction
        .query_one(
            "INSERT INTO user_invites (tenant_id, email, role, token_hash, issued_by, expires_at)
             VALUES ($1::text::uuid, $2, $3, $4, $5::text::uuid, $6) RETURNING id::text",
            &[
                &tenant.as_str(),
                &email,
                &role.as_str(),
                &token_hash,
                &issued_by,
                &expires_at,
            ],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("{email} was invited a moment ago; try again")
        }))?
        .get(0);
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "user.invited",
        &format!("{email} as {}", role.as_str()),
    )
    .await?;
    transaction.commit().await?;
    Ok(IssuedUserInvite {
        id,
        token,
        email,
        role,
        expires_at: time::timestamp(expires_at)?,
    })
}

/// Withdraw an invite nobody has used yet: its link stops working.
pub async fn withdraw_invite(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &str,
) -> Result<()> {
    if !is_uuid(id) {
        return Err(Error::NotFound("invitation"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let email: String = transaction
        .query_opt(
            "DELETE FROM user_invites
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid AND accepted_at IS NULL
             RETURNING email",
            &[&tenant.as_str(), &id],
        )
        .await?
        .ok_or(Error::NotFound("invitation"))?
        .get(0);
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "user.invite_withdrawn",
        &email,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// What an open invite says. The same `NotFound` whether the token is wrong, used, expired, withdrawn or
/// another organisation's, so the answer tells nothing about which.
pub async fn peek_invite(
    database: &Database,
    tenant: &TenantId,
    token: &str,
) -> Result<UserInviteDetails> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT user_invites.email, user_invites.role, tenants.name, tenants.time_zone,
                    user_invites.expires_at
             FROM user_invites JOIN tenants ON tenants.id = user_invites.tenant_id
             WHERE user_invites.token_hash = $1 AND user_invites.tenant_id = $2::text::uuid
               AND user_invites.accepted_at IS NULL AND user_invites.expires_at > now()",
            &[&password::token_hash(token), &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("invitation"))?;
    Ok(UserInviteDetails {
        email: row.get(0),
        role: Role::parse(row.get(1))?,
        organisation: Organisation {
            name: row.get(2),
            time_zone: zone(row.get(3))?,
        },
        expires_at: time::timestamp(row.get::<_, SystemTime>(4))?,
    })
}

/// Accept an invite: create the account, with the invite's address and role, and use the invite up, in
/// one transaction. What the new user typed is checked before the invite is touched, so a mistake does
/// not use it up.
pub async fn accept_invite(
    database: &Database,
    tenant: &TenantId,
    token: &str,
    joining: &Joining,
) -> Result<UserId> {
    let name = clean_name("user", &joining.name)?;
    password::check_strength(&joining.password).map_err(Error::Invalid)?;
    let password_hash = hash_password(&joining.password).await?;
    let token_hash = password::token_hash(token);

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            "SELECT email, role FROM user_invites
             WHERE token_hash = $1 AND tenant_id = $2::text::uuid
               AND accepted_at IS NULL AND expires_at > now()
             FOR UPDATE",
            &[&token_hash, &tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("invitation"))?;
    let email: String = row.get(0);
    let role = Role::parse(row.get(1))?;
    let id: String = transaction
        .query_one(
            "INSERT INTO users (tenant_id, email, name, password_hash, role)
             VALUES ($1::text::uuid, $2, $3, $4, $5) RETURNING id::text",
            &[
                &tenant.as_str(),
                &email,
                &name,
                &password_hash,
                &role.as_str(),
            ],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("{email} already has an account in this organisation")
        }))?
        .get(0);
    transaction
        .execute(
            "UPDATE user_invites SET accepted_at = now() WHERE token_hash = $1",
            &[&token_hash],
        )
        .await?;
    // The user the invite has just created is the one who joined.
    let joined = SessionUser {
        user_id: UserId::new(id),
        tenant_id: tenant.clone(),
        name,
        email,
        role,
    };
    audit::record(
        &transaction,
        Some(tenant),
        Actor::User(&joined),
        "user.joined",
        &format!("{} as {}", joined.email, role.as_str()),
    )
    .await?;
    transaction.commit().await?;
    Ok(joined.user_id)
}

/// Make `user` an administrator or a member. Taking the organisation's last administrator away is
/// refused.
pub async fn set_role(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    user: &UserId,
    role: Role,
) -> Result<User> {
    if !is_uuid(user.as_str()) {
        return Err(Error::NotFound("user"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_administrators(&transaction, tenant).await?;
    still_an_administrator(&transaction, tenant, by).await?;
    let current = user_in(&transaction, tenant, user).await?;
    if current.role == role {
        // Confirming a role by hand still takes it out of an identity provider's hands.
        transaction
            .execute(
                "UPDATE users SET admin_from_identity_provider = false
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
                   AND admin_from_identity_provider",
                &[&tenant.as_str(), &user.as_str()],
            )
            .await?;
        transaction.commit().await?;
        return Ok(current);
    }
    if current.role == Role::Admin {
        another_administrator_remains(&transaction, tenant, user).await?;
    }
    transaction
        .execute(
            // A role set by hand is the administrator's decision, so it is no longer one an identity
            // provider's groups gave and the provider's next sign-in does not take it back.
            "UPDATE users SET role = $3, admin_from_identity_provider = false
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &user.as_str(), &role.as_str()],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "user.role_changed",
        &format!("{} to {}", current.email, role.as_str()),
    )
    .await?;
    let changed = user_in(&transaction, tenant, user).await?;
    transaction.commit().await?;
    Ok(changed)
}

/// Change `user`'s display name, by themselves or by an administrator. Trimmed, not empty and at most 80
/// characters like every name here, and recorded in the audit log.
pub async fn rename(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    user: &UserId,
    name: &str,
) -> Result<User> {
    if !is_uuid(user.as_str()) {
        return Err(Error::NotFound("user"));
    }
    let name = clean_name("user", name)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Somebody renaming another person is an administrator, still, under the lock.
    if !matches!(by, Actor::User(actor) if &actor.user_id == user) {
        lock_administrators(&transaction, tenant).await?;
        still_an_administrator(&transaction, tenant, by).await?;
    }
    let current = user_in(&transaction, tenant, user).await?;
    transaction
        .execute(
            "UPDATE users SET name = $3 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &user.as_str(), &name],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "user.renamed",
        &format!("{}: {} to {}", current.email, current.name, name),
    )
    .await?;
    let renamed = user_in(&transaction, tenant, user).await?;
    transaction.commit().await?;
    Ok(renamed)
}

/// The language `user` speaks on a call, or `None` while they have not said.
pub async fn spoken_language(
    database: &Database,
    user: &crate::sessions::SessionUser,
) -> Result<Option<LanguageTag>> {
    if !is_uuid(user.user_id.as_str()) {
        return Err(Error::NotFound("user"));
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT spoken_language FROM users
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&user.tenant_id.as_str(), &user.user_id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("user"))?;
    stored_spoken_language(row.get(0))
}

/// Set the language `user` speaks on a call, or clear it with `None`, by themselves or by an administrator.
///
/// Not [`crate::locale`]'s language, which is what the console speaks to them: this is what a call between
/// them and somebody who speaks another language is translated from and into. Recorded in the audit log, as a
/// rename is, because an administrator may set it for somebody else.
pub async fn set_spoken_language(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    user: &UserId,
    language: Option<&LanguageTag>,
) -> Result<User> {
    if !is_uuid(user.as_str()) {
        return Err(Error::NotFound("user"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Somebody setting another person's is an administrator, still, under the lock.
    if !matches!(by, Actor::User(actor) if &actor.user_id == user) {
        lock_administrators(&transaction, tenant).await?;
        still_an_administrator(&transaction, tenant, by).await?;
    }
    let current = user_in(&transaction, tenant, user).await?;
    transaction
        .execute(
            "UPDATE users SET spoken_language = $3
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &user.as_str(),
                &language.map(LanguageTag::as_str),
            ],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "user.spoken_language_changed",
        &format!(
            "{}: {}",
            current.email,
            language.map_or("none", LanguageTag::as_str)
        ),
    )
    .await?;
    let changed = user_in(&transaction, tenant, user).await?;
    transaction.commit().await?;
    Ok(changed)
}

/// Remove `user` from the organisation. Their sessions, second factor and passkeys go with the account,
/// and the extensions they held stay, held by nobody. Removing yourself is refused (another administrator
/// can), and so is removing the organisation's last administrator.
pub async fn remove(
    database: &Database,
    by: &SessionUser,
    tenant: &TenantId,
    user: &UserId,
) -> Result<()> {
    if !is_uuid(user.as_str()) {
        return Err(Error::NotFound("user"));
    }
    if &by.user_id == user {
        return Err(Error::Conflict(
            "you cannot remove your own account; another administrator can".to_owned(),
        ));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock_administrators(&transaction, tenant).await?;
    still_an_administrator(&transaction, tenant, Actor::User(by)).await?;
    let current = user_in(&transaction, tenant, user).await?;
    if current.role == Role::Admin {
        another_administrator_remains(&transaction, tenant, user).await?;
    }
    transaction
        .execute(
            "DELETE FROM users WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &user.as_str()],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        Actor::User(by),
        "user.removed",
        &current.email,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_role_reads_back_as_it_is_stored_and_nothing_else_is_one() {
        for role in [Role::Admin, Role::Member] {
            assert_eq!(Role::parse(role.as_str()).expect("a role"), role);
            assert_eq!(
                serde_json::to_value(role).expect("json"),
                serde_json::Value::String(role.as_str().to_owned())
            );
        }
        assert!(Role::parse("owner").is_err());
        assert!(Role::parse("Admin").is_err());
        assert!(serde_json::from_str::<Role>("\"owner\"").is_err());
    }
}
