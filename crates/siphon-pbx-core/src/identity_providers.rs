//! An organisation's identity provider: its people sign in through it (OpenID Connect, authorization code
//! flow with PKCE) instead of, or as well as, a password and a passkey. The protocol is [`crate::oidc`];
//! this is what an organisation configures, how a sign-in is remembered between the redirect out and the
//! browser coming back, and what a verified ID token becomes: a user, their groups, a session.
//!
//! **One provider per organisation**, configured by an administrator and nobody else. Its client secret is
//! sealed under the master key (bound to the organisation) and never read back: the API says only whether
//! there is one. Every request to the provider is screened by the operator's policy
//! ([`crate::https::Destinations`], `identity_providers` in the YAML): a provider's address is typed by an
//! administrator, so whether it may be on a private network is the operator's to say.
//!
//! **A sign-in is a ceremony** that lives ten minutes and works once. Its state and nonce are kept as SHA-256
//! hashes, so reading the table completes no sign-in; its PKCE verifier is kept sealed, bound to its row. It
//! records the hostname it started on, and the browser has to come back to that same hostname: the callback
//! is on the organisation's own hostname (a redirect URI is per hostname), the session cookie is set there,
//! and an answer sent anywhere else finds no ceremony. State is server-side because the redirect back is
//! cross-site, so a `SameSite=Strict` cookie would not be sent with it. Starting needs no session, so how
//! many wait at once on an organisation is capped, as passkey ceremonies are.
//!
//! **Who a token is.** A user already linked to the token's issuer and subject signs in. Otherwise a user
//! with the token's e-mail address is linked, but only when the provider says the address is verified: an
//! unverified claim would let anybody who can type an address at the provider take over the account that
//! has it. Otherwise, when the organisation allows it, a member without a password is created. Otherwise the
//! sign-in is refused and says why. An organisation that is disabled signs nobody in this way either.
//!
//! **Groups.** On every sign-in the token's group claim is mapped: a group named in `admin_groups` makes the
//! person an administrator, and each mapping puts them in a permission group. What the provider gave is
//! marked (`from_identity_provider`, `admin_from_identity_provider`), so the next sign-in takes back only
//! that: a membership or a role an administrator set by hand is never touched, and a person an administrator
//! made an administrator stays one whatever the provider says. The organisation's last administrator is
//! never demoted: the demotion is refused, logged, and the sign-in goes on.
//!
//! **Second factor.** An identity-provider sign-in does not ask for this PBX's authenticator-app code: the
//! provider owns the person's authentication, multi-factor included, which is what the organisation chose
//! by using it.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result, is_foreign_key_violation, is_unique_violation};
use crate::hostnames::{Hostname, PublicAddress};
use crate::https::Destinations;
use crate::jose::JwkSet;
use crate::oidc::{
    self, AuthorizationRequest, ClientCredentials, Discovery, Expected, IdClaims, IdTokenRefusal,
    ProviderError,
};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::second_factor_policy::SignedInWith;
use crate::sessions::{self, NewSession, SessionUser};
use crate::users::{self, Role};
use crate::{PermissionGroupId, TenantId, UserId, is_uuid, password, time};

/// Where the provider sends the browser back to, under the organisation's own hostname.
pub const CALLBACK_PATH: &str = "/api/v1/session/oidc/callback";
/// How long the browser has between being sent to the provider and coming back.
pub const CEREMONY_LIFETIME: Duration = Duration::from_secs(10 * 60);
/// How many sign-ins may wait at once on one organisation. Past it a start is refused until one expires.
pub const CEREMONY_LIMIT: usize = 1000;
/// The advisory lock under which counting an organisation's waiting sign-ins and adding one take turns. An
/// arbitrary constant, the same in every release; the organisation is the lock's second key.
const CEREMONY_LOCK: i32 = 0x4f49_4443;
/// How long fetched metadata and keys are kept before they are fetched again.
pub const CACHE_LIFETIME_SECONDS: i64 = 10 * 60;
/// The longest return path kept, in characters.
const MAX_RETURN_PATH: usize = 512;
/// What an organisation may map: how many mapped groups, and how many administrator groups.
const MAX_MAPPINGS: usize = 500;
const MAX_ADMIN_GROUPS: usize = 100;
const MAX_NAME_CHARS: usize = 255;
const MAX_SECRET_CHARS: usize = 1024;
/// Where the client secret is sealed: the table and column, with the organisation as the row.
const SECRET_TABLE: &str = "identity_providers";
const SECRET_COLUMN: &str = "client_secret";
/// Where a ceremony's verifier is sealed: the ceremony's own row, by its state hash.
const VERIFIER_TABLE: &str = "oidc_sign_ins";
const VERIFIER_COLUMN: &str = "code_verifier";

/// Which ways in an organisation allows, each its own switch. At least one is on, and `oidc` can be on only
/// where the organisation has an identity provider (saving one is what has the provider, so the setting
/// lives with it). Read by the sign-in page to know what to offer and by every sign-in route to refuse
/// what is off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignInMethods {
    pub password: bool,
    pub passkey: bool,
    pub oidc: bool,
}

impl SignInMethods {
    /// What an organisation with no identity provider allows: the way it always was.
    pub const WITHOUT_A_PROVIDER: Self = Self {
        password: true,
        passkey: true,
        oidc: false,
    };

    /// All three ways in.
    pub const ALL: Self = Self {
        password: true,
        passkey: true,
        oidc: true,
    };

    /// The provider alone: passwords and passkeys are refused.
    pub const PROVIDER_ONLY: Self = Self {
        password: false,
        passkey: false,
        oidc: true,
    };

    /// Passwords and passkeys: the provider is configured but not offered.
    pub const PASSWORD_AND_PASSKEY: Self = Self {
        password: true,
        passkey: true,
        oidc: false,
    };

    /// Whether any way in is on.
    pub fn leaves_a_way_in(self) -> bool {
        self.password || self.passkey || self.oidc
    }
}

/// An identity-provider group mapped to a permission group.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GroupMapping {
    pub idp_group: String,
    pub permission_group_id: PermissionGroupId,
}

/// The organisation's identity provider as read back: whether it has a client secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IdentityProvider {
    pub issuer: String,
    pub client_id: String,
    pub has_client_secret: bool,
    pub methods: SignInMethods,
    pub auto_create_users: bool,
    pub groups_claim: String,
    /// Groups at the provider whose members are administrators here.
    pub admin_groups: Vec<String>,
    pub group_mappings: Vec<GroupMapping>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

/// A field that may be absent, null or a value: absent is `None`, null is `Some(None)`.
fn present<'de, D>(deserializer: D) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// An identity provider as configured. The whole document is replaced by a save.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    pub issuer: String,
    pub client_id: String,
    /// Write-only. Absent keeps the stored secret, null removes it (a public client, PKCE alone), a value
    /// replaces it.
    #[serde(default, deserialize_with = "present")]
    pub client_secret: Option<Option<String>>,
    pub methods: SignInMethods,
    #[serde(default)]
    pub auto_create_users: bool,
    /// The ID token claim that lists a person's groups. Default `groups`.
    #[serde(default)]
    pub groups_claim: Option<String>,
    #[serde(default)]
    pub admin_groups: Vec<String>,
    #[serde(default)]
    pub group_mappings: Vec<GroupMapping>,
}

impl std::fmt::Debug for Settings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Settings")
            .field("issuer", &self.issuer)
            .field("client_id", &self.client_id)
            .field("client_secret", &self.client_secret.as_ref().map(|_| ".."))
            .field("methods", &self.methods)
            .finish_non_exhaustive()
    }
}

/// What the stored provider holds that a sign-in needs.
struct Stored {
    issuer: String,
    client_id: String,
    client_secret: Option<Vec<u8>>,
    methods: SignInMethods,
    auto_create_users: bool,
    groups_claim: String,
    admin_groups: Vec<String>,
    wants_groups: bool,
}

const STORED_COLUMNS: &str =
    "issuer, client_id, client_secret, allow_password, allow_passkey, allow_oidc,
     auto_create_users, groups_claim,
     admin_groups,
     (cardinality(admin_groups) > 0 OR EXISTS (
         SELECT 1 FROM identity_provider_group_mappings
         WHERE identity_provider_group_mappings.tenant_id = identity_providers.tenant_id))";

fn stored_from_row(row: &Row) -> Result<Stored> {
    Ok(Stored {
        issuer: row.get(0),
        client_id: row.get(1),
        client_secret: row.get(2),
        methods: SignInMethods {
            password: row.get(3),
            passkey: row.get(4),
            oidc: row.get(5),
        },
        auto_create_users: row.get(6),
        groups_claim: row.get(7),
        admin_groups: row.get(8),
        wants_groups: row.get(9),
    })
}

async fn stored(client: &impl GenericClient, tenant: &TenantId) -> Result<Option<Stored>> {
    client
        .query_opt(
            &format!(
                "SELECT {STORED_COLUMNS} FROM identity_providers WHERE tenant_id = $1::text::uuid"
            ),
            &[&tenant.as_str()],
        )
        .await?
        .map(|row| stored_from_row(&row))
        .transpose()
}

/// The key a secret is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so an identity provider cannot be used: its client secret and each sign-in's verifier are sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

fn sealing_error(error: SealError) -> Error {
    match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    }
}

/// What is fetched from a provider, kept for a while per organisation.
struct Cached {
    issuer: String,
    discovery: std::sync::Arc<Discovery>,
    discovery_at: Timestamp,
    keys: Option<(std::sync::Arc<JwkSet>, String, Timestamp)>,
}

/// What reaches providers: the operator's policy for where they may be, and the metadata and keys fetched
/// from each, kept for [`CACHE_LIFETIME_SECONDS`] per organisation so a sign-in does not fetch them every
/// time. A key set is fetched again, once, when a token names a key it does not hold.
pub struct Runtime {
    destinations: Destinations,
    cache: Mutex<HashMap<String, Cached>>,
}

impl Default for Runtime {
    /// Public addresses only, the policy of a deployment that set nothing.
    fn default() -> Self {
        Self::new(Destinations::public())
    }
}

impl std::fmt::Debug for Runtime {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Runtime")
            .field("destinations", &self.destinations)
            .finish_non_exhaustive()
    }
}

impl Runtime {
    /// A runtime that screens every request to a provider by `destinations`.
    pub fn new(destinations: Destinations) -> Self {
        Self {
            destinations,
            cache: Mutex::new(HashMap::new()),
        }
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, Cached>> {
        self.cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Forget what is kept for `tenant`, such as when its provider changed.
    pub fn forget(&self, tenant: &TenantId) {
        self.cache().remove(tenant.as_str());
    }

    /// How many organisations have something kept.
    pub fn kept(&self) -> usize {
        self.cache().len()
    }

    /// The metadata of `issuer`, from what is kept while it is fresh, otherwise fetched.
    async fn discovery(
        &self,
        tenant: &TenantId,
        issuer: &str,
        now: Timestamp,
    ) -> std::result::Result<std::sync::Arc<Discovery>, ProviderError> {
        if let Some(kept) = self.cache().get(tenant.as_str())
            && kept.issuer == issuer
            && now.as_second() - kept.discovery_at.as_second() < CACHE_LIFETIME_SECONDS
        {
            return Ok(std::sync::Arc::clone(&kept.discovery));
        }
        let discovery =
            std::sync::Arc::new(oidc::fetch_discovery(issuer, &self.destinations).await?);
        self.cache().insert(
            tenant.as_str().to_owned(),
            Cached {
                issuer: issuer.to_owned(),
                discovery: std::sync::Arc::clone(&discovery),
                discovery_at: now,
                keys: None,
            },
        );
        Ok(discovery)
    }

    /// The provider's keys, from what is kept while it is fresh and `refresh` is not asked for.
    async fn keys(
        &self,
        tenant: &TenantId,
        discovery: &Discovery,
        refresh: bool,
        now: Timestamp,
    ) -> std::result::Result<std::sync::Arc<JwkSet>, ProviderError> {
        if !refresh
            && let Some(kept) = self.cache().get(tenant.as_str())
            && let Some((keys, uri, at)) = &kept.keys
            && *uri == discovery.jwks_uri
            && now.as_second() - at.as_second() < CACHE_LIFETIME_SECONDS
        {
            return Ok(std::sync::Arc::clone(keys));
        }
        let keys = std::sync::Arc::new(
            oidc::fetch_key_set(&discovery.jwks_uri, &self.destinations).await?,
        );
        if let Some(kept) = self.cache().get_mut(tenant.as_str())
            && kept.issuer == discovery.issuer
        {
            kept.keys = Some((
                std::sync::Arc::clone(&keys),
                discovery.jwks_uri.clone(),
                now,
            ));
        }
        Ok(keys)
    }
}

/// The organisation's identity provider, if it has one.
pub async fn get(database: &Database, tenant: &TenantId) -> Result<Option<IdentityProvider>> {
    let connection = database.get().await?;
    read(&*connection, tenant).await
}

async fn read(client: &impl GenericClient, tenant: &TenantId) -> Result<Option<IdentityProvider>> {
    let Some(row) = client
        .query_opt(
            "SELECT issuer, client_id, client_secret IS NOT NULL, allow_password, allow_passkey,
                    allow_oidc, auto_create_users, groups_claim, admin_groups, created_at, updated_at
             FROM identity_providers WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let group_mappings = read_mappings(client, tenant).await?;
    Ok(Some(IdentityProvider {
        issuer: row.get(0),
        client_id: row.get(1),
        has_client_secret: row.get(2),
        methods: SignInMethods {
            password: row.get(3),
            passkey: row.get(4),
            oidc: row.get(5),
        },
        auto_create_users: row.get(6),
        groups_claim: row.get(7),
        admin_groups: row.get(8),
        group_mappings,
        created_at: time::timestamp(row.get::<_, SystemTime>(9))?,
        updated_at: time::timestamp(row.get::<_, SystemTime>(10))?,
    }))
}

/// How people may sign in to the organisation.
pub async fn sign_in_methods(database: &Database, tenant: &TenantId) -> Result<SignInMethods> {
    let connection = database.get().await?;
    sign_in_methods_in(&*connection, tenant).await
}

async fn sign_in_methods_in(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<SignInMethods> {
    Ok(match stored(client, tenant).await? {
        Some(provider) => provider.methods,
        None => SignInMethods::WITHOUT_A_PROVIDER,
    })
}

/// Why a password is not accepted here, for a sign-in or a change that asked for one anyway.
pub fn password_refusal_message() -> &'static str {
    "this organisation does not allow signing in with a password"
}

/// Why a passkey is not accepted here, for a sign-in that asked for one anyway.
pub fn passkey_refusal_message() -> &'static str {
    "this organisation does not allow signing in with a passkey"
}

fn clean_text(what: &str, value: &str, limit: usize) -> Result<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid(format!("the {what} may not be empty")));
    }
    if trimmed.chars().count() > limit {
        return Err(Error::Invalid(format!(
            "the {what} may have at most {limit} characters"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(Error::Invalid(format!(
            "the {what} may not hold control characters"
        )));
    }
    Ok(trimmed.to_owned())
}

/// Settings that passed every check.
struct Checked {
    issuer: String,
    client_id: String,
    secret: SecretChange,
    methods: SignInMethods,
    auto_create_users: bool,
    groups_claim: String,
    admin_groups: Vec<String>,
    mappings: Vec<GroupMapping>,
}

enum SecretChange {
    Keep,
    Clear,
    Replace(String),
}

fn check(settings: &Settings) -> Result<Checked> {
    let issuer = oidc::check_issuer(&settings.issuer).map_err(Error::Invalid)?;
    let client_id = clean_text("client id", &settings.client_id, 512)?;
    let secret = match &settings.client_secret {
        None => SecretChange::Keep,
        Some(None) => SecretChange::Clear,
        Some(Some(secret)) => {
            if secret.trim().is_empty() || secret.chars().count() > MAX_SECRET_CHARS {
                return Err(Error::Invalid(format!(
                    "a client secret may not be empty or over {MAX_SECRET_CHARS} characters: leave it out to keep the stored one, or send null to remove it"
                )));
            }
            SecretChange::Replace(secret.clone())
        }
    };
    let groups_claim = match &settings.groups_claim {
        None => "groups".to_owned(),
        Some(claim) => clean_text("groups claim", claim, 200)?,
    };
    let mut admin_groups = Vec::new();
    for group in &settings.admin_groups {
        admin_groups.push(clean_text("administrator group", group, MAX_NAME_CHARS)?);
    }
    admin_groups.sort_unstable();
    admin_groups.dedup();
    if admin_groups.len() > MAX_ADMIN_GROUPS {
        return Err(Error::Invalid(format!(
            "at most {MAX_ADMIN_GROUPS} administrator groups may be named"
        )));
    }
    let mappings = check_mappings(&settings.group_mappings)?;
    if !settings.methods.leaves_a_way_in() {
        return Err(Error::Invalid(
            "at least one way to sign in must stay on: a password, a passkey or the identity provider"
                .to_owned(),
        ));
    }
    Ok(Checked {
        issuer,
        client_id,
        secret,
        methods: settings.methods,
        auto_create_users: settings.auto_create_users,
        groups_claim,
        admin_groups,
        mappings,
    })
}

/// Group mappings as they are stored: each group name cleaned, each permission group an id, sorted, without
/// duplicates, and no more than [`MAX_MAPPINGS`].
fn check_mappings(given: &[GroupMapping]) -> Result<Vec<GroupMapping>> {
    let mut mappings = Vec::new();
    for mapping in given {
        if !is_uuid(mapping.permission_group_id.as_str()) {
            return Err(Error::Invalid(
                "a mapped permission group does not exist in this organisation".to_owned(),
            ));
        }
        mappings.push(GroupMapping {
            idp_group: clean_text("mapped group", &mapping.idp_group, MAX_NAME_CHARS)?,
            permission_group_id: mapping.permission_group_id.clone(),
        });
    }
    mappings.sort_by(|left, right| {
        (&left.idp_group, left.permission_group_id.as_str())
            .cmp(&(&right.idp_group, right.permission_group_id.as_str()))
    });
    mappings.dedup();
    if mappings.len() > MAX_MAPPINGS {
        return Err(Error::Invalid(format!(
            "at most {MAX_MAPPINGS} group mappings may be saved"
        )));
    }
    Ok(mappings)
}

/// Replace the organisation's group mappings with `mappings`, inside `transaction`. A permission group that is
/// not the organisation's is refused as `Invalid`, by the foreign key that pairs it with the organisation.
async fn write_mappings(
    transaction: &tokio_postgres::Transaction<'_>,
    tenant: &TenantId,
    mappings: &[GroupMapping],
) -> Result<()> {
    transaction
        .execute(
            "DELETE FROM identity_provider_group_mappings WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    for mapping in mappings {
        transaction
            .execute(
                "INSERT INTO identity_provider_group_mappings (tenant_id, idp_group, group_id)
                 VALUES ($1::text::uuid, $2, $3::text::uuid)",
                &[
                    &tenant.as_str(),
                    &mapping.idp_group,
                    &mapping.permission_group_id.as_str(),
                ],
            )
            .await
            .map_err(|error| {
                if is_foreign_key_violation(&error) {
                    Error::Invalid(
                        "a mapped permission group does not exist in this organisation".to_owned(),
                    )
                } else {
                    Error::Database(error)
                }
            })?;
    }
    Ok(())
}

async fn read_mappings(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<Vec<GroupMapping>> {
    Ok(client
        .query(
            "SELECT idp_group, group_id::text FROM identity_provider_group_mappings
             WHERE tenant_id = $1::text::uuid ORDER BY idp_group, group_id",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| GroupMapping {
            idp_group: row.get(0),
            permission_group_id: PermissionGroupId::new(row.get::<_, String>(1)),
        })
        .collect())
}

/// The organisation's group mappings: which group, named by its identity provider or by a trusted proxy,
/// puts a person in which permission group. They are the organisation's, with or without a provider.
pub async fn group_mappings(database: &Database, tenant: &TenantId) -> Result<Vec<GroupMapping>> {
    let connection = database.get().await?;
    read_mappings(&*connection, tenant).await
}

/// Replace the organisation's group mappings as a whole, with the audit entry, and return them as stored.
/// The identity provider's settings, when it has one, are left as they are: the mappings are the same rows its
/// save writes, so whichever saved last is what both read.
pub async fn set_group_mappings(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    mappings: &[GroupMapping],
) -> Result<Vec<GroupMapping>> {
    let checked = check_mappings(mappings)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    write_mappings(&transaction, tenant, &checked).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "group_mappings.changed",
        &format!("{} mappings", checked.len()),
    )
    .await?;
    let saved = read_mappings(&transaction, tenant).await?;
    transaction.commit().await?;
    Ok(saved)
}

/// Save the organisation's identity provider, replacing what it had, with the audit entry.
///
/// The provider's metadata is fetched first, through the operator's policy, and the save is refused when it
/// cannot be: an issuer that does not answer, answers as another issuer, or is not at an address the
/// operator allows would otherwise be saved, and, with `methods` set to the provider only, lock the
/// organisation out of everything.
pub async fn set(
    database: &Database,
    runtime: &Runtime,
    master_key: Option<&MasterKey>,
    by: Actor<'_>,
    tenant: &TenantId,
    settings: &Settings,
    now: Timestamp,
) -> Result<IdentityProvider> {
    let checked = check(settings)?;
    let key = sealing_key(master_key)?;
    runtime.forget(tenant);
    runtime
        .discovery(tenant, &checked.issuer, now)
        .await
        .map_err(|error| {
            Error::Invalid(format!(
                "the identity provider cannot be used, so nothing was saved: {error}"
            ))
        })?;

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let existed = transaction
        .query_opt(
            "SELECT 1 FROM identity_providers WHERE tenant_id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .is_some();
    if let Actor::User(user) = by {
        keeps_a_way_in_for(&transaction, tenant, user.user_id.as_str(), &checked).await?;
    }
    let sealed: Option<Vec<u8>> = match &checked.secret {
        SecretChange::Replace(secret) => Some(
            seal::seal(
                key,
                &Context::new(SECRET_TABLE, SECRET_COLUMN, tenant.as_str()),
                secret.as_bytes(),
            )
            .map_err(sealing_error)?,
        ),
        SecretChange::Keep | SecretChange::Clear => None,
    };
    let (replace, clear) = (
        matches!(checked.secret, SecretChange::Replace(_)),
        matches!(checked.secret, SecretChange::Clear),
    );
    transaction
        .execute(
            "INSERT INTO identity_providers
                 (tenant_id, issuer, client_id, client_secret, allow_password, allow_passkey,
                  allow_oidc, auto_create_users, groups_claim, admin_groups)
             VALUES ($1::text::uuid, $2, $3, $4, $10, $11, $12, $5, $6, $7)
             ON CONFLICT (tenant_id) DO UPDATE SET
                 issuer = excluded.issuer, client_id = excluded.client_id,
                 client_secret = CASE WHEN $8 THEN excluded.client_secret
                                      WHEN $9 THEN NULL
                                      ELSE identity_providers.client_secret END,
                 allow_password = excluded.allow_password, allow_passkey = excluded.allow_passkey,
                 allow_oidc = excluded.allow_oidc, auto_create_users = excluded.auto_create_users,
                 groups_claim = excluded.groups_claim, admin_groups = excluded.admin_groups,
                 updated_at = now()",
            &[
                &tenant.as_str(),
                &checked.issuer,
                &checked.client_id,
                &sealed,
                &checked.auto_create_users,
                &checked.groups_claim,
                &checked.admin_groups,
                &replace,
                &clear,
                &checked.methods.password,
                &checked.methods.passkey,
                &checked.methods.oidc,
            ],
        )
        .await?;
    write_mappings(&transaction, tenant, &checked.mappings).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        if existed {
            "identity_provider.changed"
        } else {
            "identity_provider.added"
        },
        &checked.issuer,
    )
    .await?;
    let saved = read(&transaction, tenant)
        .await?
        .ok_or(Error::NotFound("identity provider"))?;
    transaction.commit().await?;
    runtime.forget(tenant);
    Ok(saved)
}

/// Refuse a change that would leave the administrator making it with no way to sign in: at least one of the
/// ways it leaves on has to be one they have set up (a password, a passkey, an account linked to this
/// provider). Without this, switching the password off for an administrator with no passkey and no linked
/// identity locks them out the moment they sign out, and the people who could undo it are locked out too.
async fn keeps_a_way_in_for(
    client: &impl GenericClient,
    tenant: &TenantId,
    user: &str,
    checked: &Checked,
) -> Result<()> {
    let Some(row) = client
        .query_opt(
            "SELECT password_hash IS NOT NULL,
                    EXISTS (SELECT 1 FROM passkeys WHERE passkeys.user_id = users.id),
                    oidc_subject IS NOT NULL AND oidc_issuer = $3
             FROM users WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &user, &checked.issuer],
        )
        .await?
    else {
        return Ok(());
    };
    let (has_password, has_passkey, linked): (bool, bool, bool) =
        (row.get(0), row.get(1), row.get(2));
    let methods = checked.methods;
    if (methods.password && has_password)
        || (methods.passkey && has_passkey)
        || (methods.oidc && linked)
    {
        return Ok(());
    }
    let word = |have: bool| {
        if have {
            "you have one"
        } else {
            "you have none"
        }
    };
    Err(Error::Conflict(format!(
        "this change would leave you with no way to sign in yourself: keep on a way you have set up (password: {}, passkey: {}, identity provider: {})",
        word(has_password),
        word(has_passkey),
        if linked {
            "your account is linked"
        } else {
            "your account is not linked"
        },
    )))
}

/// Remove the organisation's identity provider, with the sign-ins waiting on it, and with the audit entry.
/// The group mappings stay: they are the organisation's ([`group_mappings`]), and putting a provider back
/// finds them as they were. People linked to it stay linked, so putting the same provider back lets them in again;
/// meanwhile one with no password has no way in.
pub async fn remove(
    database: &Database,
    runtime: &Runtime,
    by: Actor<'_>,
    tenant: &TenantId,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let issuer: String = transaction
        .query_opt(
            "DELETE FROM identity_providers WHERE tenant_id = $1::text::uuid RETURNING issuer",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("identity provider"))?
        .get(0);
    transaction
        .execute(
            "DELETE FROM oidc_sign_ins WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "identity_provider.removed",
        &issuer,
    )
    .await?;
    transaction.commit().await?;
    runtime.forget(tenant);
    Ok(())
}

/// The way back for an organisation that allows its identity provider only while that provider is down:
/// allow every way in again, which is all the operator's break-glass does. It switches the password and the
/// passkey back on where both are off (the provider only) and changes nothing else: the client secret, the issuer, the mappings and the administrator
/// groups are neither read nor written, and an organisation that already allows passwords is left as it was
/// (so this can never switch the provider on where an administrator had it off). Recorded in the
/// organisation's audit log against `by`. Returns whether anything changed; an organisation without a
/// provider is `NotFound`.
pub async fn allow_every_way_in(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
) -> Result<bool> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            "SELECT allow_password, allow_passkey FROM identity_providers
             WHERE tenant_id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("identity provider"))?;
    let (password, passkey): (bool, bool) = (row.get(0), row.get(1));
    if password || passkey {
        return Ok(false);
    }
    transaction
        .execute(
            "UPDATE identity_providers
             SET allow_password = true, allow_passkey = true, updated_at = now()
             WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "identity_provider.sign_in_methods_reset",
        "provider only -> all",
    )
    .await?;
    transaction.commit().await?;
    Ok(true)
}

/// The redirect URI of the organisation's hostname `host`: where this provider has to be told to send the
/// browser back. `prefix` is the path a trusted proxy serves the console under (`/pbx`), or `""` when it is
/// served from the root: the proxy routes only what is under it, so the callback has to be too.
pub fn redirect_uri(public_address: &PublicAddress, host: &Hostname, prefix: &str) -> String {
    format!("{}{prefix}{CALLBACK_PATH}", public_address.origin(host))
}

/// A return path as the sign-in page may ask for it: a path on this site and nothing else. Anything that
/// could be read as another site (`//host`, a scheme, a backslash, a control character) or that is too long
/// becomes `/`.
pub fn clean_return_path(path: &str) -> String {
    let acceptable = path.starts_with('/')
        && !path.starts_with("//")
        && !path.contains('\\')
        && !path
            .chars()
            .any(|character| character.is_control() || character == '\u{7f}')
        && path.chars().count() <= MAX_RETURN_PATH;
    if acceptable {
        path.to_owned()
    } else {
        "/".to_owned()
    }
}

/// The result of starting a sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// Send the browser here.
    Redirect(String),
    /// The organisation has no provider, or does not allow signing in through it.
    NotAvailable,
    /// As many sign-ins as the limit allows already wait.
    TooMany,
    /// The provider could not be reached or its metadata is not usable.
    Unavailable,
}

/// A fresh state, nonce and verifier, and the state's hash.
struct Secrets {
    state: String,
    state_hash: Vec<u8>,
    nonce: String,
    verifier: String,
}

fn new_secrets() -> Result<Secrets> {
    let random = || oidc::random_value().map_err(|_| Error::Random);
    let state = random()?;
    Ok(Secrets {
        state_hash: oidc::sha256(&state),
        state,
        nonce: random()?,
        verifier: random()?,
    })
}

/// Start a sign-in on `host`, one of the organisation's hostnames, at `now`: the ceremony is kept and the
/// URL to send the browser to is returned. `return_path` is where the browser is sent once signed in; it is
/// cleaned here ([`clean_return_path`]).
pub async fn start(
    database: &Database,
    runtime: &Runtime,
    master_key: Option<&MasterKey>,
    public_address: &PublicAddress,
    tenant: &TenantId,
    host: &Hostname,
    prefix: &str,
    return_path: &str,
    now: Timestamp,
) -> Result<Start> {
    start_ceremony(
        database,
        runtime,
        master_key,
        public_address,
        tenant,
        host,
        prefix,
        return_path,
        None,
        now,
    )
    .await
}

/// Start linking the signed-in `user` to the organisation's identity provider on `host`: the same ceremony
/// as a sign-in, but it records who started it, and finishing it ([`finish`], then [`complete_link`]) attaches
/// the provider's identity to that user and signs nobody in. The ceremony comes back to the You page.
pub async fn start_link(
    database: &Database,
    runtime: &Runtime,
    master_key: Option<&MasterKey>,
    public_address: &PublicAddress,
    host: &Hostname,
    prefix: &str,
    user: &SessionUser,
    now: Timestamp,
) -> Result<Start> {
    start_ceremony(
        database,
        runtime,
        master_key,
        public_address,
        &user.tenant_id,
        host,
        prefix,
        LINK_RETURN_PATH,
        Some(&user.user_id),
        now,
    )
    .await
}

/// Where the browser is sent once a link has been completed or has failed: the page the person started it on.
pub const LINK_RETURN_PATH: &str = "/you";

async fn start_ceremony(
    database: &Database,
    runtime: &Runtime,
    master_key: Option<&MasterKey>,
    public_address: &PublicAddress,
    tenant: &TenantId,
    host: &Hostname,
    prefix: &str,
    return_path: &str,
    link_user: Option<&UserId>,
    now: Timestamp,
) -> Result<Start> {
    let key = sealing_key(master_key)?;
    let provider = {
        let connection = database.get().await?;
        stored(&*connection, tenant).await?
    };
    let Some(provider) = provider.filter(|provider| provider.methods.oidc) else {
        return Ok(Start::NotAvailable);
    };
    let discovery = match runtime.discovery(tenant, &provider.issuer, now).await {
        Ok(discovery) => discovery,
        Err(error) => {
            tracing::warn!(organisation = %tenant, %error, "an identity provider sign-in could not start: its metadata is not available");
            return Ok(Start::Unavailable);
        }
    };
    let secrets = new_secrets()?;
    let sealed_verifier = seal::seal(
        key,
        &Context::new(
            VERIFIER_TABLE,
            VERIFIER_COLUMN,
            &password::to_hex(&secrets.state_hash),
        ),
        secrets.verifier.as_bytes(),
    )
    .map_err(sealing_error)?;
    let expires_at = time::system_time(now) + CEREMONY_LIFETIME;

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute(
            "SELECT pg_advisory_xact_lock($1, hashtext($2))",
            &[&CEREMONY_LOCK, &tenant.as_str()],
        )
        .await?;
    transaction
        .execute(
            "DELETE FROM oidc_sign_ins WHERE expires_at <= $1",
            &[&time::system_time(now)],
        )
        .await?;
    transaction
        .execute(
            "DELETE FROM oidc_link_completions WHERE expires_at <= $1",
            &[&time::system_time(now)],
        )
        .await?;
    let waiting: i64 = transaction
        .query_one(
            "SELECT count(*) FROM oidc_sign_ins WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .get(0);
    if !usize::try_from(waiting).is_ok_and(|waiting| waiting < CEREMONY_LIMIT) {
        transaction.commit().await?;
        tracing::warn!(organisation = %tenant, "an identity provider sign-in was refused: as many sign-ins as the limit allows already wait");
        return Ok(Start::TooMany);
    }
    transaction
        .execute(
            "INSERT INTO oidc_sign_ins
                 (state_hash, tenant_id, hostname, nonce_hash, code_verifier, return_path, expires_at,
                  link_user_id, redirect_prefix)
             VALUES ($1, $2::text::uuid, $3, $4, $5, $6, $7, $8::text::uuid, $9)",
            &[
                &secrets.state_hash,
                &tenant.as_str(),
                &host.as_str(),
                &oidc::sha256(&secrets.nonce),
                &sealed_verifier,
                &clean_return_path(return_path),
                &expires_at,
                &link_user.map(UserId::as_str),
                &prefix,
            ],
        )
        .await?;
    transaction.commit().await?;

    let redirect = redirect_uri(public_address, host, prefix);
    let scope = if provider.wants_groups {
        "openid email profile groups"
    } else {
        "openid email profile"
    };
    Ok(Start::Redirect(oidc::authorization_url(
        &discovery,
        &AuthorizationRequest {
            client_id: &provider.client_id,
            redirect_uri: &redirect,
            scope,
            state: &secrets.state,
            nonce: &secrets.nonce,
            code_challenge: &oidc::code_challenge(&secrets.verifier),
        },
    )))
}

/// What the provider's redirect carried.
#[derive(Clone, PartialEq, Eq)]
pub struct Callback {
    pub state: String,
    pub code: Option<String>,
    /// The `error` parameter, when the provider refused or the person declined.
    pub error: Option<String>,
}

impl std::fmt::Debug for Callback {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Callback")
            .field("error", &self.error)
            .finish_non_exhaustive()
    }
}

/// Why a sign-in through the provider was refused. The code is what the sign-in page is told; the detail is
/// for the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No ceremony: it expired, was used already, or was started on another hostname.
    Expired,
    /// The person declined at the provider, or the provider refused them.
    Denied,
    /// The code could not be exchanged or the ID token did not verify.
    Failed,
    /// The provider could not be reached.
    Unavailable,
    /// The organisation has no provider, does not allow it, or is disabled.
    NotAllowed,
    /// Nobody here is this person, and the organisation does not create accounts.
    NoAccount,
    /// An account has this person's address, but the provider does not vouch for the address.
    UnverifiedEmail,
    /// The token carries no address, and one is needed to link or create an account.
    EmailMissing,
    /// An account has this person's address but is linked to somebody else at the provider.
    LinkedElsewhere,
}

impl Refusal {
    /// The code the sign-in page reads.
    pub fn code(self) -> &'static str {
        match self {
            Self::Expired => "oidc_expired",
            Self::Denied => "oidc_denied",
            Self::Failed => "oidc_failed",
            Self::Unavailable => "oidc_unavailable",
            Self::NotAllowed => "oidc_not_allowed",
            Self::NoAccount => "oidc_no_account",
            Self::UnverifiedEmail => "oidc_unverified_email",
            Self::EmailMissing => "oidc_email_missing",
            Self::LinkedElsewhere => "oidc_linked_elsewhere",
        }
    }
}

/// What finishing a sign-in came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Finished {
    /// A session, and where to send the browser.
    Done {
        session: NewSession,
        return_path: String,
    },
    Refused(Refusal),
    /// The ceremony was a link and the provider vouched for the person: nothing is attached yet. The
    /// signed-in user it was started by completes it with [`complete_link`], from a same-site request,
    /// because this one arrived from the provider without the session cookie.
    LinkReady {
        return_path: String,
    },
    /// The ceremony was a link and it was refused; the person goes back to the page they started it on.
    LinkRefused(Refusal),
}

/// A person the ID token identified, in an organisation: who they are and what happened to get there.
struct Resolved {
    user: SessionUser,
    /// How they were found: by subject, by a verified address (and linked), or created.
    how: &'static str,
}

/// Finish a sign-in at `host` with what the provider's redirect carried, at `now`: a session, or why not.
///
/// The redirect URI sent to the token endpoint is the one the ceremony started with, prefix included, since
/// the provider requires the two to be exactly equal.
///
/// The ceremony is found by the state's hash, for this organisation and this hostname, and ended before
/// anything else happens, so whatever goes wrong the same redirect cannot be used twice. An answer to
/// another hostname leaves it alone and finds none.
pub async fn finish(
    database: &Database,
    runtime: &Runtime,
    master_key: Option<&MasterKey>,
    public_address: &PublicAddress,
    tenant: &TenantId,
    host: &Hostname,
    callback: &Callback,
    now: Timestamp,
) -> Result<Finished> {
    let key = sealing_key(master_key)?;
    let state_hash = oidc::sha256(&callback.state);
    let (nonce_hash, sealed_verifier, return_path, linking, expires_at, prefix) = {
        let connection = database.get().await?;
        let Some(row) = connection
            .query_opt(
                "DELETE FROM oidc_sign_ins
                 WHERE state_hash = $1 AND tenant_id = $2::text::uuid AND hostname = $3
                 RETURNING nonce_hash, code_verifier, return_path, expires_at, link_user_id::text,
                           redirect_prefix",
                &[&state_hash, &tenant.as_str(), &host.as_str()],
            )
            .await?
        else {
            return Ok(Finished::Refused(Refusal::Expired));
        };
        (
            row.get::<_, Vec<u8>>(0),
            row.get::<_, Vec<u8>>(1),
            row.get::<_, String>(2),
            row.get::<_, Option<String>>(4).map(UserId::new),
            row.get::<_, SystemTime>(3),
            row.get::<_, String>(5),
        )
    };
    let refused = |refusal: Refusal| {
        Ok(if linking.is_some() {
            Finished::LinkRefused(refusal)
        } else {
            Finished::Refused(refusal)
        })
    };
    if expires_at <= time::system_time(now) {
        return refused(Refusal::Expired);
    }

    if let Some(error) = &callback.error {
        // The provider's own word, shown nowhere but here and cut short, since it is not ours to trust.
        let error: String = error
            .chars()
            .filter(char::is_ascii_graphic)
            .take(60)
            .collect();
        tracing::info!(organisation = %tenant, error, "the identity provider did not sign the person in");
        return refused(Refusal::Denied);
    }
    let Some(code) = callback.code.as_deref().filter(|code| !code.is_empty()) else {
        tracing::warn!(organisation = %tenant, "an identity provider answered with neither a code nor an error");
        return refused(Refusal::Failed);
    };
    let provider = {
        let connection = database.get().await?;
        stored(&*connection, tenant).await?
    };
    let Some(provider) = provider.filter(|provider| provider.methods.oidc) else {
        return refused(Refusal::NotAllowed);
    };
    if crate::tenants::is_disabled(database, tenant).await? {
        return refused(Refusal::NotAllowed);
    }

    let verifier = String::from_utf8(
        seal::open(
            key,
            &Context::new(
                VERIFIER_TABLE,
                VERIFIER_COLUMN,
                &password::to_hex(&state_hash),
            ),
            &sealed_verifier,
        )
        .map_err(sealing_error)?,
    )
    .map_err(|_| Error::Corrupt {
        what: "code verifier",
        reason: "it is not text".to_owned(),
    })?;
    let secret = provider
        .client_secret
        .as_deref()
        .map(|sealed| {
            seal::open(
                key,
                &Context::new(SECRET_TABLE, SECRET_COLUMN, tenant.as_str()),
                sealed,
            )
            .map_err(sealing_error)
            .and_then(|bytes| {
                String::from_utf8(bytes).map_err(|_| Error::Corrupt {
                    what: "client secret",
                    reason: "it is not text".to_owned(),
                })
            })
        })
        .transpose()?;

    let discovery = match runtime.discovery(tenant, &provider.issuer, now).await {
        Ok(discovery) => discovery,
        Err(error) => {
            tracing::warn!(organisation = %tenant, %error, "an identity provider sign-in failed: its metadata is not available");
            return refused(Refusal::Unavailable);
        }
    };
    let id_token = match oidc::exchange_code(
        &discovery,
        &ClientCredentials {
            client_id: &provider.client_id,
            client_secret: secret.as_deref(),
        },
        &redirect_uri(public_address, host, &prefix),
        code,
        &verifier,
        &runtime.destinations,
    )
    .await
    {
        Ok(token) => token,
        Err(error @ ProviderError::Http(_)) => {
            tracing::warn!(organisation = %tenant, %error, "an identity provider sign-in failed: the token endpoint could not be reached");
            return refused(Refusal::Unavailable);
        }
        Err(error) => {
            tracing::warn!(organisation = %tenant, %error, "an identity provider sign-in failed: the code was not accepted");
            return refused(Refusal::Failed);
        }
    };

    let expected = Expected {
        issuer: &discovery.issuer,
        client_id: &provider.client_id,
        nonce_hash: &nonce_hash,
    };
    let claims = match verified_claims(runtime, tenant, &discovery, &id_token, &expected, now).await
    {
        Ok(claims) => claims,
        Err(Refusal::Unavailable) => return refused(Refusal::Unavailable),
        Err(_) => return refused(Refusal::Failed),
    };

    if let Some(user) = &linking {
        // Nothing is attached here: the provider's answer is parked, bound to the user who started the
        // ceremony, for a same-site request of theirs to complete.
        let connection = database.get().await?;
        connection
            .execute(
                "INSERT INTO oidc_link_completions
                     (state_hash, tenant_id, user_id, issuer, subject, return_path, expires_at)
                 VALUES ($1, $2::text::uuid, $3::text::uuid, $4, $5, $6, $7)",
                &[
                    &state_hash,
                    &tenant.as_str(),
                    &user.as_str(),
                    &provider.issuer,
                    &claims.subject,
                    &return_path,
                    &(time::system_time(now) + CEREMONY_LIFETIME),
                ],
            )
            .await?;
        return Ok(Finished::LinkReady { return_path });
    }

    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    users::lock_administrators(&transaction, tenant).await?;
    let resolved = match resolve_user(&transaction, tenant, &provider, &claims).await? {
        Ok(resolved) => resolved,
        Err(refusal) => {
            tracing::info!(organisation = %tenant, reason = ?refusal, "an identity provider sign-in was refused: it matches no account it may use");
            return refused(refusal);
        }
    };
    if resolved.how != "found" {
        audit::record(
            &transaction,
            Some(tenant),
            Actor::User(&resolved.user),
            if resolved.how == "created" {
                "user.created_by_identity_provider"
            } else {
                "user.linked_to_identity_provider"
            },
            &resolved.user.email,
        )
        .await?;
    }
    // Whether or not anything is mapped now: what an earlier mapping gave is taken back all the same.
    apply_groups(&transaction, tenant, &resolved.user, &provider, &claims).await?;
    let session =
        sessions::start_in(&transaction, &resolved.user.user_id, SignedInWith::Sso).await?;
    transaction.commit().await?;
    Ok(Finished::Done {
        session,
        return_path,
    })
}

/// Complete a link `user` started: attach the provider's identity to their account.
///
/// The parked answer is found by the state's hash **and the user it is bound to**, so anybody else who
/// holds the state finds nothing and consumes nothing. It is ended before anything else is checked, so it
/// cannot be tried twice. Refused, with nothing changed, when the account is linked already, when the same
/// identity is linked to another account in the organisation (an administrator removes or unlinks that
/// one first), or when the organisation's provider is no longer the one the answer came from.
pub async fn complete_link(
    database: &Database,
    user: &SessionUser,
    state: &str,
    now: Timestamp,
) -> Result<()> {
    let tenant = &user.tenant_id;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let parked = transaction
        .query_opt(
            "DELETE FROM oidc_link_completions
             WHERE state_hash = $1 AND tenant_id = $2::text::uuid AND user_id = $3::text::uuid
             RETURNING issuer, subject, expires_at",
            &[
                &oidc::sha256(state),
                &tenant.as_str(),
                &user.user_id.as_str(),
            ],
        )
        .await?;
    let refuse = |message: &str| Err(Error::Conflict(message.to_owned()));
    let Some(parked) = parked else {
        return Err(Error::Invalid(
            "this link has expired, was already used, or was started by somebody else; start it again"
                .to_owned(),
        ));
    };
    let (issuer, subject): (String, String) = (parked.get(0), parked.get(1));
    let outcome = 'checks: {
        if parked.get::<_, SystemTime>(2) <= time::system_time(now) {
            break 'checks Err(Error::Invalid(
                "this link has expired; start it again".to_owned(),
            ));
        }
        let provider = stored(&transaction, tenant).await?;
        if !provider.is_some_and(|provider| provider.issuer == issuer && provider.methods.oidc) {
            break 'checks refuse(
                "the organisation's identity provider is not available any more, or is another one",
            );
        }
        let already: bool = transaction
            .query_opt(
                "SELECT oidc_subject IS NOT NULL FROM users
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
                &[&tenant.as_str(), &user.user_id.as_str()],
            )
            .await?
            .ok_or(Error::NotFound("user"))?
            .get(0);
        if already {
            break 'checks refuse(
                "this account is linked to the identity provider already; unlink it first to link another",
            );
        }
        let elsewhere: bool = transaction
            .query_one(
                "SELECT EXISTS (SELECT 1 FROM users
                     WHERE tenant_id = $1::text::uuid AND oidc_issuer = $2 AND oidc_subject = $3)",
                &[&tenant.as_str(), &issuer, &subject],
            )
            .await?
            .get(0);
        let message = "that identity is already linked to another account in this organisation; an administrator has to remove or unlink that one first";
        if elsewhere {
            break 'checks refuse(message);
        }
        match transaction
            .execute(
                "UPDATE users SET oidc_issuer = $3, oidc_subject = $4
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                &[&tenant.as_str(), &user.user_id.as_str(), &issuer, &subject],
            )
            .await
        {
            Ok(_) => {}
            Err(error) if is_unique_violation(&error) => break 'checks refuse(message),
            Err(error) => return Err(error.into()),
        }
        audit::record(
            &transaction,
            Some(tenant),
            Actor::User(user),
            "user.linked_to_identity_provider",
            &user.email,
        )
        .await?;
        Ok(())
    };
    // A refusal still ends the parked answer: it commits the delete and nothing else.
    transaction.commit().await?;
    outcome
}

/// What a person's link to the identity provider looks like to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LinkStatus {
    /// They are linked to a person at the provider.
    pub linked: bool,
    /// The organisation has a provider and allows signing in through it, so a link can be made.
    pub offered: bool,
    /// Unlinking would leave them a way to sign in that the organisation allows.
    pub can_unlink: bool,
}

/// Whether `user` would still have a way in the organisation allows once the identity provider is not one.
async fn keeps_a_way_in(
    client: &impl GenericClient,
    tenant: &TenantId,
    user: &UserId,
) -> Result<(bool, bool)> {
    let row = client
        .query_opt(
            "SELECT oidc_subject IS NOT NULL, password_hash IS NOT NULL,
                    EXISTS (SELECT 1 FROM passkeys WHERE passkeys.user_id = users.id)
             FROM users WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &user.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("user"))?;
    let methods = sign_in_methods_in(client, tenant).await?;
    let linked: bool = row.get(0);
    let remains =
        (row.get::<_, bool>(1) && methods.password) || (row.get::<_, bool>(2) && methods.passkey);
    Ok((linked, remains))
}

/// The state of `user`'s link, for the page that offers it.
pub async fn link_status(
    database: &Database,
    tenant: &TenantId,
    user: &UserId,
) -> Result<LinkStatus> {
    let connection = database.get().await?;
    let (linked, remains) = keeps_a_way_in(&*connection, tenant, user).await?;
    let methods = sign_in_methods_in(&*connection, tenant).await?;
    Ok(LinkStatus {
        linked,
        offered: methods.oidc && stored(&*connection, tenant).await?.is_some(),
        can_unlink: linked && remains,
    })
}

/// Unlink `user` from the identity provider, by themselves or by an administrator. Refused when that
/// would leave them no way to sign in that the organisation allows (a password with passwords allowed, or a
/// passkey with passkeys allowed), and when they are not linked.
pub async fn unlink(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    user: &UserId,
) -> Result<()> {
    if !is_uuid(user.as_str()) {
        return Err(Error::NotFound("user"));
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    users::lock_administrators(&transaction, tenant).await?;
    if !matches!(by, Actor::User(actor) if &actor.user_id == user) {
        users::still_an_administrator(&transaction, tenant, by).await?;
    }
    let (linked, remains) = keeps_a_way_in(&transaction, tenant, user).await?;
    if !linked {
        return Err(Error::Conflict(
            "this account is not linked to an identity provider".to_owned(),
        ));
    }
    if !remains {
        return Err(Error::Conflict(
            "unlinking would leave this account with no way to sign in that the organisation allows: \
             give it a password or a passkey first, and only where the organisation allows them"
                .to_owned(),
        ));
    }
    let email: String = transaction
        .query_one(
            "UPDATE users SET oidc_issuer = NULL, oidc_subject = NULL
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING email",
            &[&tenant.as_str(), &user.as_str()],
        )
        .await?
        .get(0);
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "user.unlinked_from_identity_provider",
        &email,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// The ID token's claims once it verifies. A key the set does not hold fetches the set again, once, since
/// the provider may have rotated; the second answer is final.
async fn verified_claims(
    runtime: &Runtime,
    tenant: &TenantId,
    discovery: &Discovery,
    id_token: &str,
    expected: &Expected<'_>,
    now: Timestamp,
) -> std::result::Result<IdClaims, Refusal> {
    let unavailable = |error: ProviderError| {
        tracing::warn!(organisation = %tenant, %error, "an identity provider sign-in failed: its keys are not available");
        Refusal::Unavailable
    };
    let keys = runtime
        .keys(tenant, discovery, false, now)
        .await
        .map_err(unavailable)?;
    let mut outcome = oidc::verify_id_token(id_token, &keys, expected, now);
    if outcome == Err(IdTokenRefusal::UnknownKey) {
        let fresh = runtime
            .keys(tenant, discovery, true, now)
            .await
            .map_err(unavailable)?;
        outcome = oidc::verify_id_token(id_token, &fresh, expected, now);
    }
    outcome.map_err(|reason| {
        tracing::warn!(organisation = %tenant, %reason, "an identity provider sign-in was refused: the ID token was not accepted");
        Refusal::Failed
    })
}

/// The user a row of [`USER_COLUMNS`] is.
pub(crate) fn session_user(row: &Row, tenant: &TenantId) -> Result<SessionUser> {
    Ok(SessionUser {
        user_id: UserId::new(row.get::<_, String>(0)),
        tenant_id: tenant.clone(),
        name: row.get(1),
        email: row.get(2),
        role: Role::parse(row.get(3))?,
    })
}

/// The columns [`session_user`] reads, in its order.
pub(crate) const USER_COLUMNS: &str = "id::text, name, email, role";

/// The user an ID token is: found by subject, linked by a verified address, or created. The inner `Err` is
/// a refusal the person is told; the outer one is a failure.
async fn resolve_user(
    transaction: &tokio_postgres::Transaction<'_>,
    tenant: &TenantId,
    provider: &Stored,
    claims: &IdClaims,
) -> Result<std::result::Result<Resolved, Refusal>> {
    if let Some(row) = transaction
        .query_opt(
            &format!(
                "SELECT {USER_COLUMNS} FROM users
                 WHERE tenant_id = $1::text::uuid AND oidc_issuer = $2 AND oidc_subject = $3
                 FOR UPDATE"
            ),
            &[&tenant.as_str(), &provider.issuer, &claims.subject],
        )
        .await?
    {
        return Ok(Ok(Resolved {
            user: session_user(&row, tenant)?,
            how: "found",
        }));
    }
    let Some(email) = claims
        .email
        .as_deref()
        .map(str::trim)
        .filter(|email| !email.is_empty())
    else {
        return Ok(Err(Refusal::EmailMissing));
    };
    let existing = transaction
        .query_opt(
            &format!(
                "SELECT {USER_COLUMNS}, oidc_subject IS NOT NULL FROM users
                 WHERE tenant_id = $1::text::uuid AND lower(email) = lower($2)
                 FOR UPDATE"
            ),
            &[&tenant.as_str(), &email],
        )
        .await?;
    if let Some(row) = existing {
        if !claims.email_verified {
            return Ok(Err(Refusal::UnverifiedEmail));
        }
        // Linked to somebody else at the provider (the subject did not match above): not this person's.
        if row.get::<_, bool>(4) {
            return Ok(Err(Refusal::LinkedElsewhere));
        }
        let user = session_user(&row, tenant)?;
        transaction
            .execute(
                "UPDATE users SET oidc_issuer = $3, oidc_subject = $4
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                &[
                    &tenant.as_str(),
                    &user.user_id.as_str(),
                    &provider.issuer,
                    &claims.subject,
                ],
            )
            .await?;
        return Ok(Ok(Resolved {
            user,
            how: "linked",
        }));
    }
    if !provider.auto_create_users {
        return Ok(Err(Refusal::NoAccount));
    }
    let name: String = claims
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| email.split('@').next().unwrap_or(email))
        .chars()
        .take(80)
        .collect();
    let inserted = transaction
        .query_one(
            &format!(
                "INSERT INTO users (tenant_id, email, name, password_hash, role, oidc_issuer, oidc_subject)
                 VALUES ($1::text::uuid, $2, $3, NULL, 'member', $4, $5)
                 RETURNING {USER_COLUMNS}"
            ),
            &[
                &tenant.as_str(),
                &email,
                &name,
                &provider.issuer,
                &claims.subject,
            ],
        )
        .await;
    match inserted {
        Ok(row) => Ok(Ok(Resolved {
            user: session_user(&row, tenant)?,
            how: "created",
        })),
        // The address is taken between the look above and the insert; the lock makes this rare, and the
        // answer is the one an unverified address would have had.
        Err(error) if is_unique_violation(&error) => Ok(Err(Refusal::UnverifiedEmail)),
        Err(error) => Err(error.into()),
    }
}

/// Apply the token's groups to `user`: the permission groups they map to, and the administrator role. Only
/// what a provider gave before is taken back (see the module's comment), and the last administrator is
/// never demoted.
async fn apply_groups(
    transaction: &tokio_postgres::Transaction<'_>,
    tenant: &TenantId,
    user: &SessionUser,
    provider: &Stored,
    claims: &IdClaims,
) -> Result<()> {
    let groups = claims.groups(&provider.groups_claim);
    apply_mapped_groups(
        transaction,
        tenant,
        user,
        &groups,
        "user.groups_from_identity_provider",
    )
    .await?;

    let administrator = groups
        .iter()
        .any(|group| provider.admin_groups.contains(group));
    let granted: bool = transaction
        .query_one(
            "SELECT admin_from_identity_provider FROM users
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &user.user_id.as_str()],
        )
        .await?
        .get(0);
    let change = match (administrator, user.role, granted) {
        (true, Role::Member, _) => Some((Role::Admin, true)),
        (false, Role::Admin, true) => Some((Role::Member, false)),
        _ => None,
    };
    if let Some((role, flag)) = change {
        if role == Role::Member
            && users::another_administrator_remains(transaction, tenant, &user.user_id)
                .await
                .is_err()
        {
            tracing::warn!(organisation = %tenant, user = %user.user_id, "the identity provider no longer makes this person an administrator, but they are the organisation's last one, so they stay: make somebody else an administrator first");
            return Ok(());
        }
        transaction
            .execute(
                "UPDATE users SET role = $3, admin_from_identity_provider = $4
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                &[
                    &tenant.as_str(),
                    &user.user_id.as_str(),
                    &role.as_str(),
                    &flag,
                ],
            )
            .await?;
        audit::record(
            transaction,
            Some(tenant),
            Actor::User(user),
            "user.role_changed",
            &format!("{} to {} (identity provider)", user.email, role.as_str()),
        )
        .await?;
    }
    Ok(())
}

/// Put `user` in the permission groups the organisation's mappings give `groups`, and take them out of the ones
/// a mapping gave before and no longer does. Only memberships marked as coming from a mapping are ever taken
/// back: one an administrator set by hand is left as it is. Shared by the identity-provider sign-in and the
/// trusted proxy, so both map groups the one way; recorded as `action` when anything changed.
pub(crate) async fn apply_mapped_groups(
    transaction: &tokio_postgres::Transaction<'_>,
    tenant: &TenantId,
    user: &SessionUser,
    groups: &[String],
    action: &str,
) -> Result<()> {
    let wanted: Vec<String> = transaction
        .query(
            "SELECT DISTINCT group_id::text FROM identity_provider_group_mappings
             WHERE tenant_id = $1::text::uuid AND idp_group = ANY ($2)",
            &[&tenant.as_str(), &groups],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    let removed = transaction
        .execute(
            "DELETE FROM permission_group_members
             WHERE tenant_id = $1::text::uuid AND user_id = $2::text::uuid
               AND from_identity_provider AND NOT (group_id::text = ANY ($3))",
            &[&tenant.as_str(), &user.user_id.as_str(), &wanted],
        )
        .await?;
    // A membership an administrator set by hand is left exactly as it is: the conflict keeps its flag.
    let added = transaction
        .execute(
            "INSERT INTO permission_group_members (tenant_id, group_id, user_id, from_identity_provider)
             SELECT $1::text::uuid, wanted, $2::text::uuid, true FROM unnest($3::text[]::uuid[]) AS wanted
             ON CONFLICT (group_id, user_id) DO NOTHING",
            &[&tenant.as_str(), &user.user_id.as_str(), &wanted],
        )
        .await?;
    if added + removed > 0 {
        audit::record(
            transaction,
            Some(tenant),
            Actor::User(user),
            action,
            &format!("{}: {added} added, {removed} removed", user.email),
        )
        .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_combination_of_the_switches_is_judged_by_whether_it_leaves_a_way_in() {
        for bits in 0..8u8 {
            let methods = SignInMethods {
                password: bits & 1 != 0,
                passkey: bits & 2 != 0,
                oidc: bits & 4 != 0,
            };
            assert_eq!(methods.leaves_a_way_in(), bits != 0, "{methods:?}");
        }
        for named in [
            SignInMethods::ALL,
            SignInMethods::PROVIDER_ONLY,
            SignInMethods::PASSWORD_AND_PASSKEY,
            SignInMethods::WITHOUT_A_PROVIDER,
        ] {
            assert!(named.leaves_a_way_in(), "{named:?}");
        }
    }

    #[test]
    fn settings_with_every_switch_off_are_refused_and_any_one_on_is_accepted() {
        let with = |methods| Settings {
            issuer: "https://idp.example.com".to_owned(),
            client_id: "pbx".to_owned(),
            client_secret: None,
            methods,
            auto_create_users: false,
            groups_claim: None,
            admin_groups: Vec::new(),
            group_mappings: Vec::new(),
        };
        let none = SignInMethods {
            password: false,
            passkey: false,
            oidc: false,
        };
        assert!(matches!(check(&with(none)), Err(Error::Invalid(_))));
        // The positive controls: a passkey with the provider and no password is a combination now.
        assert!(
            check(&with(SignInMethods {
                password: false,
                passkey: true,
                oidc: true
            }))
            .is_ok()
        );
        assert!(check(&with(SignInMethods::PROVIDER_ONLY)).is_ok());
    }

    #[test]
    fn a_return_path_is_a_path_on_this_site_and_nothing_else() {
        for fine in ["/", "/app", "/app/extensions?tab=1", "/a/b#c"] {
            assert_eq!(clean_return_path(fine), fine);
        }
        for foreign in [
            "",
            "app",
            "//evil.example.com",
            "//evil.example.com/path",
            "https://evil.example.com",
            "/\\evil.example.com",
            "/a\r\nSet-Cookie: x=1",
            "/a\tb",
        ] {
            assert_eq!(clean_return_path(foreign), "/", "{foreign:?}");
        }
        assert_eq!(clean_return_path(&format!("/{}", "a".repeat(600))), "/");
    }

    #[test]
    fn the_redirect_uri_is_the_hostnames_origin_and_the_callback_path() {
        let address = PublicAddress::parse("https://pbx.example.com:8443").expect("address");
        let host = Hostname::parse("office.example.com").expect("host");
        assert_eq!(
            redirect_uri(&address, &host, ""),
            "https://office.example.com:8443/api/v1/session/oidc/callback"
        );
    }

    #[test]
    fn the_redirect_uri_is_written_under_the_prefix_the_console_is_served_under() {
        let address = PublicAddress::parse("https://pbx.example.com").expect("address");
        let host = Hostname::parse("office.example.com").expect("host");
        assert_eq!(
            redirect_uri(&address, &host, "/pbx"),
            "https://office.example.com/pbx/api/v1/session/oidc/callback"
        );
        assert_eq!(
            redirect_uri(&address, &host, ""),
            "https://office.example.com/api/v1/session/oidc/callback",
            "the control: no prefix, no change"
        );
    }

    #[test]
    fn settings_say_what_is_wrong_and_never_show_the_secret() {
        let good = Settings {
            issuer: "https://idp.example.com".to_owned(),
            client_id: "pbx".to_owned(),
            client_secret: Some(Some("s3cret".to_owned())),
            methods: SignInMethods::ALL,
            auto_create_users: false,
            groups_claim: None,
            admin_groups: vec!["b".to_owned(), "a".to_owned(), "a".to_owned()],
            group_mappings: Vec::new(),
        };
        let checked = check(&good).expect("good settings");
        assert_eq!(checked.groups_claim, "groups");
        assert_eq!(checked.admin_groups, vec!["a", "b"]);
        assert!(!format!("{good:?}").contains("s3cret"));
        for broken in [
            Settings {
                issuer: "http://idp.example.com".to_owned(),
                ..good.clone()
            },
            Settings {
                client_id: "  ".to_owned(),
                ..good.clone()
            },
            Settings {
                client_secret: Some(Some(String::new())),
                ..good.clone()
            },
            Settings {
                groups_claim: Some("a\nb".to_owned()),
                ..good.clone()
            },
            Settings {
                admin_groups: vec![String::new()],
                ..good.clone()
            },
            Settings {
                group_mappings: vec![GroupMapping {
                    idp_group: "g".to_owned(),
                    permission_group_id: PermissionGroupId::new("not-a-uuid".to_owned()),
                }],
                ..good.clone()
            },
        ] {
            assert!(check(&broken).is_err(), "{broken:?}");
        }
        assert!(matches!(
            check(&Settings {
                client_secret: Some(None),
                ..good.clone()
            })
            .expect("clears")
            .secret,
            SecretChange::Clear
        ));
        assert!(matches!(
            check(&Settings {
                client_secret: None,
                ..good
            })
            .expect("keeps")
            .secret,
            SecretChange::Keep
        ));
    }

    #[test]
    fn an_absent_secret_is_told_from_a_null_one_in_json() {
        let parse = |json: &str| serde_json::from_str::<Settings>(json).expect("settings");
        let base = r#""issuer":"https://i.example.com","client_id":"c","methods":{"password":true,"passkey":true,"oidc":true}"#;
        assert_eq!(parse(&format!("{{{base}}}")).client_secret, None);
        assert_eq!(
            parse(&format!("{{{base},\"client_secret\":null}}")).client_secret,
            Some(None)
        );
        assert_eq!(
            parse(&format!("{{{base},\"client_secret\":\"x\"}}")).client_secret,
            Some(Some("x".to_owned()))
        );
        assert!(serde_json::from_str::<Settings>(&format!("{{{base},\"surprise\":1}}")).is_err());
    }
}
