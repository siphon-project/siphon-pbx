//! Which SIP credentials changed, recorded with the write that changed them, so every node can drop what
//! its own siphon-sip has cached of them.
//!
//! siphon-sip checks a phone's digest against the `sip_credentials` view (migration 0008) and caches what it
//! looked up ([`crate::siphon_sip`] renders how long). A cached hash is re-read when a digest fails against
//! it, so a reset password works at once; but a digest that *matches* the cached hash is never re-read, so
//! without a flush the password of a deleted extension, or the one a phone had before a reset, keeps
//! authenticating until its entry runs out.
//!
//! Each node has a siphon-sip of its own, whose admin API only that node can reach. So a write does not
//! flush anything itself: it records here, in its own transaction, what it changed, and each node's
//! [`crate::system::credential_cache`] reads what changed since it last looked and flushes its own
//! siphon-sip. A write that rolls back records nothing, and one that commits cannot have its record lost.
//!
//! # Every write that changes what the view returns records a change
//!
//! The view joins `extension_credentials` to `tenants` on the organisation's SIP domain, so what it returns
//! changes when, and only when:
//!
//! * a credential is issued or reset ([`crate::sip_credentials::issue`]): one user in the realm;
//! * a credential is revoked ([`crate::sip_credentials::revoke`]): one user;
//! * an extension is deleted, its credential with it ([`crate::extensions::delete`]): one user, recorded as a
//!   change that also drops the bindings ([`Change::RegistrationWithdrawn`]), since a phone still bound under
//!   the number would otherwise be rung for an extension created later with the same number;
//! * a device credential (one of several an extension may have, each with a username of its own) is issued,
//!   revoked or expires ([`crate::sip_credentials::issue_device`], [`crate::sip_credentials::revoke_device`]
//!   and [`crate::sip_credentials::expire_devices`]): one user. A revoke or an expiry is recorded as a change that also
//!   drops the bindings the credential registered ([`Change::DeviceCredential`]), by its digest username;
//! * an extension is deleted, or its registration switched off, with device credentials: each of them, read now
//!   ([`Change::DeviceCredentialsOfExtension`]);
//! * an organisation's SIP domain changes ([`crate::tenants::set_sip_domain`], and creating one with a SIP
//!   domain through [`crate::tenants::provision`]): every user of the realm it had and of the one it has. The
//!   realm it had also drops every binding under it ([`Change::RealmWithdrawn`]), so an organisation that takes
//!   that domain later is not rung at the previous one's phones;
//! * an extension's registration is switched on or off ([`crate::extensions::set_registration_allowed`]):
//!   one user. Switching it off is recorded as a change that also drops the bindings
//!   ([`Change::RegistrationWithdrawn`]);
//! * an organisation is deleted, its credentials with it ([`crate::tenants::delete`]): its whole realm, and
//!   every binding under it ([`Change::RealmWithdrawn`]).
//!
//! An extension's number never changes (there is no such write), and disabling an organisation leaves
//! the view as it was, so neither records anything.
//!
//! # Arnacon app identities ride the same generation
//!
//! An app session is not a credential, but it outlives what allowed it in the same way: siphon-sip keeps it
//! up until its own lifetime runs out, asking siphon-pbx again only before a call. So the writes that take an
//! identity's binding away record it here as well (`app_identity_changes`, migration 0159), under the same
//! generation, and each node asks its own siphon-sip to end its sessions:
//!
//! * a line taken away ([`crate::arnacon::unbind`]) or replaced by another identity
//!   ([`crate::arnacon::bind`]): [`Change::AppIdentity`];
//! * an extension deleted, its line with it ([`crate::extensions::delete`]): [`Change::AppIdentityOfExtension`],
//!   recorded before the delete, since the line goes with it;
//! * an organisation disabled ([`crate::tenants::disable`]) or deleted ([`crate::tenants::delete`]):
//!   [`Change::AppIdentitiesOfOrganisation`]. Enabling it again ends nothing and records nothing.

use std::time::Duration;

use tokio_postgres::GenericClient;

use crate::TenantId;
use crate::db::Database;
use crate::error::Result;

/// What a write changed, as it records it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change<'a> {
    /// One extension's credential, in the SIP domain its organisation has now. Nothing is recorded for
    /// an organisation with no SIP domain, since the view returns nothing of it.
    Extension {
        tenant: &'a TenantId,
        number: &'a str,
    },
    /// One extension's registration was switched off: its credential leaves the view, and every node also
    /// removes the bindings its siphon-sip holds, so the phone stops receiving calls at once.
    RegistrationWithdrawn {
        tenant: &'a TenantId,
        number: &'a str,
    },
    /// One device credential of an extension, by the username it registers with. `drops_bindings` is set for
    /// one that is gone (revoked or expired), so every node also removes the bindings that username
    /// registered, wherever its address of record is, which leaves the extension's other devices alone.
    DeviceCredential {
        realm: &'a str,
        username: &'a str,
        drops_bindings: bool,
    },
    /// Every device credential one extension has, read now so it is recorded before a delete they go with,
    /// each as [`Change::DeviceCredential`]. Nothing is recorded for an extension with none.
    DeviceCredentialsOfExtension {
        tenant: &'a TenantId,
        number: &'a str,
        drops_bindings: bool,
    },
    /// Every credential in one realm.
    Realm(&'a str),
    /// Every credential in one realm that no organisation holds any more: every node also removes every
    /// binding its siphon-sip holds under it, so whoever takes the domain next is not rung at those phones.
    RealmWithdrawn(&'a str),
    /// One Arnacon app identity is no longer bound, so every node ends the app sessions of it.
    AppIdentity(&'a str),
    /// The app identity one extension is bound to, if it has one: read now, so it is recorded before a
    /// delete the line goes with.
    AppIdentityOfExtension {
        tenant: &'a TenantId,
        number: &'a str,
    },
    /// Every app identity bound to one of the organisation's extensions, read now for the same reason.
    AppIdentitiesOfOrganisation(&'a TenantId),
}

/// One recorded change: a user of a realm, or the whole realm.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Changed {
    pub realm: String,
    /// `None` for the whole realm.
    pub username: Option<String>,
    /// Whether the user's registration was switched off, so the bindings of it are removed as well; for the
    /// whole realm (`username` `None`), whether every binding under the realm is removed.
    pub drops_registration: bool,
    /// Whether the device credential `username` is gone, so the bindings it registered are removed as well.
    pub drops_credential_bindings: bool,
}

/// What changed after a generation a node has already flushed for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    /// The newest generation. Every change at or below it is in [`Pending::changes`], unless
    /// [`Pending::complete`] is false.
    pub generation: i64,
    /// Whether [`Pending::changes`] is every change since the generation asked about. False when the node
    /// has never flushed, or when changes it had not yet seen have since been pruned: it must then drop
    /// its whole cache.
    pub complete: bool,
    /// The changes after the generation asked about, oldest first.
    pub changes: Vec<Changed>,
    /// The app identities withdrawn after the generation asked about, oldest first, each once. Like
    /// [`Pending::changes`], only every one of them when [`Pending::complete`] is true.
    pub app_identities: Vec<String>,
}

/// Record `change` in `transaction`, which the caller commits with the write it describes.
///
/// Bumps the generation, which holds that row's lock until the transaction ends: so it is called as the
/// last thing before the audit record and the commit, after every other lock the write takes, and the
/// order generations commit in is the order they were drawn.
///
/// Answers how many rows it recorded: none for an extension or an organisation that withdrew no identity,
/// which is how a caller knows whether there is anything for this node's siphon-sip to be told.
pub(crate) async fn record(transaction: &impl GenericClient, change: Change<'_>) -> Result<u64> {
    match change {
        Change::Extension { tenant, number } => {
            record_extension(transaction, tenant, number, false).await
        }
        Change::RegistrationWithdrawn { tenant, number } => {
            record_extension(transaction, tenant, number, true).await
        }
        Change::DeviceCredential {
            realm,
            username,
            drops_bindings,
        } => transaction
            .execute(
                "WITH bumped AS (
                         UPDATE credential_generation SET generation = generation + 1
                         RETURNING generation
                     )
                     INSERT INTO credential_changes
                         (generation, realm, username, drops_credential_bindings)
                     SELECT bumped.generation, $1, $2, $3 FROM bumped",
                &[&realm, &username, &drops_bindings],
            )
            .await
            .map_err(Into::into),
        Change::DeviceCredentialsOfExtension {
            tenant,
            number,
            drops_bindings,
        } => transaction
            .execute(
                "WITH devices AS (
                         SELECT realm, username FROM extension_device_credentials
                         WHERE tenant_id = $1::text::uuid AND number = $2
                     ),
                     bumped AS (
                         UPDATE credential_generation SET generation = generation + 1
                         WHERE EXISTS (SELECT 1 FROM devices)
                         RETURNING generation
                     )
                     INSERT INTO credential_changes
                         (generation, realm, username, drops_credential_bindings)
                     SELECT bumped.generation, devices.realm, devices.username, $3
                     FROM bumped CROSS JOIN devices",
                &[&tenant.as_str(), &number, &drops_bindings],
            )
            .await
            .map_err(Into::into),
        Change::Realm(realm) => record_realm(transaction, realm, false).await,
        Change::RealmWithdrawn(realm) => record_realm(transaction, realm, true).await,
        Change::AppIdentity(identity) => transaction
            .execute(
                "WITH bumped AS (
                         UPDATE credential_generation SET generation = generation + 1
                         RETURNING generation
                     )
                     INSERT INTO app_identity_changes (generation, identity)
                     SELECT bumped.generation, $1 FROM bumped",
                &[&identity],
            )
            .await
            .map_err(Into::into),
        // These two bump the generation only when there is an identity to record: an extension or an
        // organisation with no Arnacon line withdraws nothing, and takes no lock for it.
        Change::AppIdentityOfExtension { tenant, number } => transaction
            .execute(
                "WITH withdrawn AS (
                         SELECT identity FROM arnacon_lines
                         WHERE tenant_id = $1::text::uuid AND extension_number = $2
                     ),
                     bumped AS (
                         UPDATE credential_generation SET generation = generation + 1
                         WHERE EXISTS (SELECT 1 FROM withdrawn)
                         RETURNING generation
                     )
                     INSERT INTO app_identity_changes (generation, identity)
                     SELECT bumped.generation, withdrawn.identity FROM bumped CROSS JOIN withdrawn",
                &[&tenant.as_str(), &number],
            )
            .await
            .map_err(Into::into),
        Change::AppIdentitiesOfOrganisation(tenant) => transaction
            .execute(
                "WITH withdrawn AS (
                         SELECT identity FROM arnacon_lines WHERE tenant_id = $1::text::uuid
                     ),
                     bumped AS (
                         UPDATE credential_generation SET generation = generation + 1
                         WHERE EXISTS (SELECT 1 FROM withdrawn)
                         RETURNING generation
                     )
                     INSERT INTO app_identity_changes (generation, identity)
                     SELECT bumped.generation, withdrawn.identity FROM bumped CROSS JOIN withdrawn",
                &[&tenant.as_str()],
            )
            .await
            .map_err(Into::into),
    }
}

async fn record_realm(
    transaction: &impl GenericClient,
    realm: &str,
    drops_registration: bool,
) -> Result<u64> {
    transaction
        .execute(
            "WITH bumped AS (
                 UPDATE credential_generation SET generation = generation + 1
                 RETURNING generation
             )
             INSERT INTO credential_changes (generation, realm, username, drops_registration)
             SELECT bumped.generation, $1, NULL, $2 FROM bumped",
            &[&realm, &drops_registration],
        )
        .await
        .map_err(Into::into)
}

async fn record_extension(
    transaction: &impl GenericClient,
    tenant: &TenantId,
    number: &str,
    drops_registration: bool,
) -> Result<u64> {
    let recorded = transaction
        .execute(
            "WITH bumped AS (
                 UPDATE credential_generation SET generation = generation + 1
                 RETURNING generation
             )
             INSERT INTO credential_changes (generation, realm, username, drops_registration)
             SELECT bumped.generation, tenants.sip_domain, $2, $3
             FROM bumped
             JOIN tenants ON tenants.id = $1::text::uuid AND tenants.sip_domain IS NOT NULL",
            &[&tenant.as_str(), &number, &drops_registration],
        )
        .await?;
    Ok(recorded)
}

/// What changed after generation `after`, or with `None` (a node that has flushed nothing yet) only the
/// newest generation, marked incomplete.
///
/// Read in one repeatable-read snapshot, so the generation, how far changes were pruned and the changes
/// themselves agree with one another.
pub async fn since(database: &Database, after: Option<i64>) -> Result<Pending> {
    let mut connection = database.get().await?;
    let transaction = connection
        .build_transaction()
        .isolation_level(tokio_postgres::IsolationLevel::RepeatableRead)
        .read_only(true)
        .start()
        .await?;
    let row = transaction
        .query_one(
            "SELECT generation, pruned_through FROM credential_generation",
            &[],
        )
        .await?;
    let generation: i64 = row.get(0);
    let pruned_through: i64 = row.get(1);
    let Some(after) = after else {
        transaction.commit().await?;
        return Ok(Pending {
            generation,
            complete: false,
            changes: Vec::new(),
            app_identities: Vec::new(),
        });
    };
    let changes = transaction
        .query(
            "SELECT realm, username, drops_registration, drops_credential_bindings
             FROM credential_changes
             WHERE generation > $1 AND generation <= $2
             ORDER BY generation, realm, username NULLS FIRST",
            &[&after, &generation],
        )
        .await?
        .iter()
        .map(|row| Changed {
            realm: row.get(0),
            username: row.get(1),
            drops_registration: row.get(2),
            drops_credential_bindings: row.get(3),
        })
        .collect();
    let mut app_identities: Vec<String> = Vec::new();
    for row in transaction
        .query(
            "SELECT identity FROM app_identity_changes
             WHERE generation > $1 AND generation <= $2
             ORDER BY generation, identity",
            &[&after, &generation],
        )
        .await?
    {
        let identity: String = row.get(0);
        if !app_identities.contains(&identity) {
            app_identities.push(identity);
        }
    }
    transaction.commit().await?;
    Ok(Pending {
        generation,
        complete: after >= pruned_through,
        changes,
        app_identities,
    })
}

/// Delete changes older than `older_than`, credentials and app identities alike, and say how far that went.
/// Returns how many were deleted.
///
/// Any node may run it, and two at once only delete the same rows.
pub async fn prune(database: &Database, older_than: Duration) -> Result<u64> {
    let seconds = i64::try_from(older_than.as_secs()).unwrap_or(i64::MAX);
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "WITH gone AS (
                 DELETE FROM credential_changes
                 WHERE changed_at < now() - make_interval(secs => $1::bigint::double precision)
                 RETURNING generation
             ),
             gone_identities AS (
                 DELETE FROM app_identity_changes
                 WHERE changed_at < now() - make_interval(secs => $1::bigint::double precision)
                 RETURNING generation
             ),
             every_gone AS (
                 SELECT generation FROM gone UNION ALL SELECT generation FROM gone_identities
             ),
             reach AS (SELECT count(*) AS deleted, max(generation) AS through FROM every_gone),
             noted AS (
                 UPDATE credential_generation
                 SET pruned_through = GREATEST(pruned_through, (SELECT through FROM reach))
                 WHERE (SELECT through FROM reach) IS NOT NULL
             )
             SELECT deleted FROM reach",
            &[&seconds],
        )
        .await?;
    Ok(u64::try_from(row.get::<_, i64>(0)).unwrap_or(0))
}
