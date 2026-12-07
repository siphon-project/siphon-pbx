//! Passkeys: signing in without a password, for an organisation's users and operators alike.
//!
//! A signed-in account adds a passkey in two steps, each proven by the session it is signed in with and its
//! password, as deleting one is: a stolen session cookie alone adds no passkey that outlives the session.
//! Starting checks the password before anything is written, so a wrong one never gets as far as the browser
//! asking an authenticator for a passkey. It then makes a random challenge, keeps only its SHA-256 as a
//! ceremony of five minutes for the account and the relying party ID, and answers with the options a
//! browser hands `navigator.credentials.create()`. Finishing checks the password again, finds the ceremony
//! by the challenge the browser's client data answers, ends it whatever comes next, verifies the
//! registration ([`crate::webauthn`]) against the relying party ID and the origin of the hostname the answer
//! came to, and keeps the credential under the name its owner gave it, with the audit entry, in one
//! transaction. A wrong password at either step stores nothing, and leaves a ceremony already started for
//! the right one.
//!
//! Signing in is the same two steps without an account. The options name no credentials, so the browser
//! offers the passkeys it holds for the relying party ID, and the credential id it answers with finds the
//! passkey among the organisation's users, or among operators at the operator address. The user handle has
//! to be that account's, the assertion has to verify under the stored key, and a signature counter that does
//! not go up is refused and recorded as a possibly cloned authenticator. A passkey is used with user
//! verification, so it is both factors: a success starts a session at once, whether or not the account also
//! has an authenticator app. Starting a sign-in needs no session, so how many may wait at once on one site
//! is capped ([`SIGN_IN_CEREMONY_LIMIT`]): past the cap a start is refused without writing anything.
//!
//! An organisation's passkeys are all made for one relying party ID, its first hostname (the one added
//! first, as [`crate::hostnames::list`] orders them), and work on every one of its hostnames: the options
//! name that ID wherever the ceremony is, the authenticator data has to be for it, and the client data has
//! to name the origin of the hostname the answer is sent to and no other. A browser on another hostname
//! checks that origin against the first hostname's related origins document ([`related_origins`]). An
//! operator's passkeys are made for the operator address and work only there. A ceremony finishes only on
//! the hostname it was started on: an answer sent to another hostname, even one of the same organisation
//! with that hostname's origin, finds no ceremony. A credential is only looked up among the site's
//! accounts, and the RP ID is read again when a ceremony finishes. A passkey made
//! for another ID, such as one added on another hostname before an organisation's passkeys shared its first,
//! is listed as no longer usable and signs in nowhere; the first hostname is not removed while a passkey is
//! made for it ([`crate::hostnames::remove`]).

use std::time::{Duration, SystemTime};

use ring::digest;
use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Transaction};

use crate::accounts::locked_password_hash;
use crate::audit::{self, Actor};
use crate::branding;
use crate::cose::{Algorithm, PublicKey};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::hostnames::{self, Hostname, Lock, PublicAddress};
use crate::operators::{self, SessionOperator};
use crate::second_factor::PasswordChecked;
use crate::second_factor_policy::{self, SignedInWith};
use crate::sessions::{self, NewSession, SessionUser, check_password};
use crate::webauthn::{self, Expected, Refusal};
use crate::{
    OperatorId, PasskeyId, TenantId, UserId, base64url, cbor, clean_name, is_uuid, password, time,
};

/// How long a ceremony waits for the browser's answer.
pub const CEREMONY_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// How many sign-in ceremonies may wait at once on one site: an organisation's hostnames together, or the
/// operator address. Starting a sign-in needs no session, so without a cap anyone could fill the ceremony
/// tables; past it, a start is refused until a waiting one expires, within [`CEREMONY_LIFETIME`]. Adding a
/// passkey is behind a session and the password, and is not capped.
pub const SIGN_IN_CEREMONY_LIMIT: usize = 1000;
/// The advisory lock under which counting a site's waiting sign-ins and adding one take turns. An arbitrary
/// constant, the same in every release; the site is the lock's second key.
const SIGN_IN_LOCK: i32 = 0x5053_4b59;
/// The random bytes of a challenge.
const CHALLENGE_BYTES: usize = 32;
/// How many transports a passkey may list, and how long a transport's name may be.
const MAX_TRANSPORTS: usize = 8;
const MAX_TRANSPORT_CHARS: usize = 32;
/// A ceremony's purpose, as the ceremony tables store it.
const REGISTRATION: &str = "registration";
const SIGN_IN: &str = "sign_in";
/// The only credential type WebAuthn defines.
const PUBLIC_KEY: &str = "public-key";

/// Where a ceremony's request came to: the hostname, the origin a browser there reports, and whether that
/// hostname is the operator address. The RP ID a ceremony there names is its site's: the operator address,
/// or an organisation's first hostname, which is this hostname only on the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelyingParty {
    host: Hostname,
    origin: String,
    operator_address: bool,
}

impl RelyingParty {
    /// The relying party at `host` of the siphon-pbx reached at `public_address`. The origin is `host` with
    /// the public URL's scheme and port: a browser reports the scheme and port it reached siphon-pbx on,
    /// which are the public URL's as long as every hostname is reached the way the public URL says, a
    /// reverse proxy in front included. An IP address is refused, since a browser takes only a domain as an
    /// RP ID.
    pub fn at(public_address: &PublicAddress, host: &Hostname) -> Result<Self> {
        if host.is_ip_address() {
            return Err(Error::Invalid(format!(
                "passkeys need a hostname, and {host} is an IP address"
            )));
        }
        Ok(Self {
            host: host.clone(),
            origin: public_address.origin(host),
            operator_address: host == public_address.host(),
        })
    }

    /// The hostname the request came to.
    pub fn host(&self) -> &Hostname {
        &self.host
    }

    /// The origin a browser on the hostname reports: the only one an answer sent there is accepted from.
    pub fn origin(&self) -> &str {
        &self.origin
    }

    /// What an answer sent here has to match, for a ceremony whose passkey is made for `rp_id`.
    fn expected<'a>(&'a self, rp_id: &'a Hostname, challenge_hash: &'a [u8]) -> Expected<'a> {
        Expected {
            challenge_hash,
            origin: &self.origin,
            rp_id: rp_id.as_str(),
        }
    }
}

/// The site an account's passkeys belong to.
#[derive(Clone, Copy)]
enum Site<'a> {
    Organisation(&'a TenantId),
    Operator,
}

fn site_of(account: Actor<'_>) -> Site<'_> {
    match account.organisation() {
        Some(tenant) => Site::Organisation(tenant),
        None => Site::Operator,
    }
}

/// The tables one kind of account keeps its passkeys and ceremonies in, and the column naming the account.
struct Storage {
    passkeys: &'static str,
    ceremonies: &'static str,
    account: &'static str,
}

const USERS: Storage = Storage {
    passkeys: "passkeys",
    ceremonies: "passkey_ceremonies",
    account: "user_id",
};

const OPERATORS: Storage = Storage {
    passkeys: "operator_passkeys",
    ceremonies: "operator_passkey_ceremonies",
    account: "operator_id",
};

fn storage(site: Site<'_>) -> &'static Storage {
    match site {
        Site::Organisation(_) => &USERS,
        Site::Operator => &OPERATORS,
    }
}

/// The name and id of the relying party, as `navigator.credentials.create()` takes them.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct RelyingPartyEntity {
    pub id: String,
    pub name: String,
}

/// The account a passkey is made for: its user handle in base64url, its address and its name.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserEntity {
    pub id: String,
    pub name: String,
    pub display_name: String,
}

/// An algorithm the browser may make the passkey for.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct CredentialParameters {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub alg: i32,
}

/// A passkey the browser is told about: to leave out when adding one, or to offer when signing in.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct CredentialDescriptor {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub id: String,
    pub transports: Vec<String>,
}

/// What the authenticator must be able to do: keep the passkey itself, and verify the user.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticatorSelection {
    pub resident_key: &'static str,
    pub require_resident_key: bool,
    pub user_verification: &'static str,
}

/// The options of a registration, in the JSON form of `PublicKeyCredentialCreationOptions` (WebAuthn
/// section 5.4), for `PublicKeyCredential.parseCreationOptionsFromJSON()`. No `Debug`, so the challenge
/// cannot end up in a log.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CreationOptions {
    pub rp: RelyingPartyEntity,
    pub user: UserEntity,
    pub challenge: String,
    #[serde(rename = "pubKeyCredParams")]
    pub public_key_credential_parameters: Vec<CredentialParameters>,
    /// Milliseconds.
    pub timeout: u64,
    pub exclude_credentials: Vec<CredentialDescriptor>,
    pub authenticator_selection: AuthenticatorSelection,
    pub attestation: &'static str,
}

/// The options of a sign-in, in the JSON form of `PublicKeyCredentialRequestOptions` (WebAuthn section
/// 5.5), for `PublicKeyCredential.parseRequestOptionsFromJSON()`. No `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestOptions {
    pub challenge: String,
    /// Milliseconds.
    pub timeout: u64,
    pub rp_id: String,
    pub allow_credentials: Vec<CredentialDescriptor>,
    pub user_verification: &'static str,
}

/// What a browser answers a registration with, in the JSON form of `RegistrationResponseJSON` (WebAuthn
/// section 5.1). Members it adds beyond these are left. No `Debug`.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrationCredential {
    pub id: String,
    pub raw_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub response: AttestationResponse,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AttestationResponse {
    #[serde(rename = "clientDataJSON")]
    pub client_data_json: String,
    pub attestation_object: String,
    #[serde(default)]
    pub transports: Vec<String>,
}

/// What a browser answers a sign-in with, in the JSON form of `AuthenticationResponseJSON` (WebAuthn
/// section 5.1). No `Debug`, so no signature can end up in a log.
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssertionCredential {
    pub id: String,
    pub raw_id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub response: AssertionResponse,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssertionResponse {
    #[serde(rename = "clientDataJSON")]
    pub client_data_json: String,
    pub authenticator_data: String,
    pub signature: String,
    #[serde(default)]
    pub user_handle: Option<String>,
}

/// A passkey, as its owner sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Passkey {
    pub id: PasskeyId,
    pub name: String,
    /// The hostname it is made for: its RP ID.
    pub hostname: String,
    /// Whether it signs in: it is made for the RP ID its account's passkeys are made for now. One made for
    /// another, such as a hostname an organisation's passkeys were made for before, is kept until it is
    /// deleted, but no browser offers it any more.
    pub usable: bool,
    pub created_at: jiff::Timestamp,
    pub last_used_at: Option<jiff::Timestamp>,
}

/// Why a ceremony was refused. Nothing was added and nobody signed in.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PasskeyRefusal {
    #[error("this passkey request has expired or was already answered; start again")]
    CeremonyNotFound,
    #[error("the browser's answer is not a passkey credential: {0}")]
    Malformed(&'static str),
    #[error("the passkey was refused: {0}")]
    Verification(#[from] Refusal),
    #[error("this passkey is not known here")]
    UnknownCredential,
    #[error("the passkey does not belong to the account it names")]
    WrongUser,
    #[error(
        "this passkey's signature counter did not go up, so its authenticator may have been copied; sign in another way"
    )]
    PossibleClone,
}

/// What finishing a ceremony came to.
pub enum Finished<T> {
    Done(T),
    Refused(PasskeyRefusal),
}

/// What starting a sign-in came to.
pub enum SignInStart {
    /// The options for the browser: a ceremony waits for their answer.
    Started(RequestOptions),
    /// As many sign-ins as the limit allows already wait on the site, and nothing was written. The first of
    /// them expires within [`CEREMONY_LIFETIME`].
    TooMany,
}

/// A passkey to add, as its owner sends it: the name to give it, the account's password, and the browser's
/// answer to the registration options. No `Debug`, so the password cannot end up in a log.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewPasskey {
    pub name: String,
    pub password: String,
    pub credential: RegistrationCredential,
}

/// Whether `secret` is the password of `account`, found through the session `session_token` it is signed
/// in with, checked in as long whether or not that session is the account's ([`check_password`]). The
/// account's row stays locked until `transaction` ends.
async fn password_is_right(
    transaction: &Transaction<'_>,
    account: Actor<'_>,
    session_token: &str,
    secret: &str,
) -> Result<bool> {
    let stored =
        locked_password_hash(transaction, account, &password::token_hash(session_token)).await?;
    Ok(check_password(stored.map(|hash| ((), hash)), secret)
        .await?
        .is_some())
}

fn sha256(bytes: &[u8]) -> Vec<u8> {
    digest::digest(&digest::SHA256, bytes).as_ref().to_vec()
}

/// A new challenge: the bytes for the browser in base64url, and the SHA-256 that is kept.
fn new_challenge() -> Result<(String, Vec<u8>)> {
    let mut challenge = [0u8; CHALLENGE_BYTES];
    password::fill_random(&mut challenge)?;
    Ok((base64url::encode(&challenge), sha256(&challenge)))
}

/// An account's WebAuthn user handle: the 16 bytes of its UUID.
fn user_handle(account: &str) -> Result<Vec<u8>> {
    password::from_hex(&account.replace('-', ""))
        .filter(|bytes| bytes.len() == 16)
        .ok_or_else(|| Error::Corrupt {
            what: "account id",
            reason: format!("{account} is not a UUID"),
        })
}

fn timeout_milliseconds() -> u64 {
    u64::try_from(CEREMONY_LIFETIME.as_millis()).unwrap_or(u64::MAX)
}

/// The RP ID of a ceremony of `site` whose request came to `relying_party`, refused anywhere but the site:
/// an operator's is the operator address, and an organisation's is its first hostname, on whichever of its
/// hostnames the ceremony is. `lock` says whether the organisation's hostnames stay locked until the
/// transaction ends.
async fn relying_party_id(
    client: &impl GenericClient,
    relying_party: &RelyingParty,
    site: Site<'_>,
    lock: Lock,
) -> Result<Hostname> {
    let refused = |message: &str| Err(Error::Invalid(message.to_owned()));
    match site {
        Site::Operator if relying_party.operator_address => Ok(relying_party.host.clone()),
        Site::Operator => refused("an operator's passkeys are used only at the operator address"),
        Site::Organisation(_) if relying_party.operator_address => {
            refused("an organisation's passkeys are used only on its own hostnames")
        }
        Site::Organisation(tenant) => {
            let hostnames = hostnames::in_order(client, tenant, lock).await?;
            match hostnames.first() {
                Some(first) if hostnames.contains(&relying_party.host) => Ok(first.clone()),
                _ => refused("an organisation's passkeys are used only on its own hostnames"),
            }
        }
    }
}

/// The RP ID `site`'s passkeys are made for now: the operator address of the siphon-pbx reached at
/// `public_address`, or the organisation's first hostname, of which it has none while it has no hostname.
async fn current_relying_party_id(
    client: &impl GenericClient,
    public_address: &PublicAddress,
    site: Site<'_>,
) -> Result<Option<Hostname>> {
    Ok(match site {
        Site::Operator => Some(public_address.host().clone()),
        Site::Organisation(tenant) => hostnames::in_order(client, tenant, Lock::Unlocked)
            .await?
            .into_iter()
            .next(),
    })
}

/// Clear every ceremony of `site`'s kind of account that has expired at `now`: none can be answered any more.
async fn clear_expired_ceremonies(
    client: &impl GenericClient,
    site: Site<'_>,
    now: jiff::Timestamp,
) -> Result<()> {
    client
        .execute(
            &format!(
                "DELETE FROM {} WHERE expires_at <= $1",
                storage(site).ceremonies
            ),
            &[&time::system_time(now)],
        )
        .await?;
    Ok(())
}

/// Keep a ceremony of `purpose` on `site` for `account` (none when signing in), started at `now` on
/// `hostname`, the hostname the request came to. The ceremony tables keep that hostname in their `rp_id`
/// column, a name from before an organisation's RP ID and the hostname a ceremony is on could differ: it
/// holds the hostname the ceremony was started on, never the RP ID, as it did when the two were always the
/// same, so a ceremony started by a release from before stays finishable by this one.
async fn keep_ceremony(
    client: &impl GenericClient,
    site: Site<'_>,
    purpose: &str,
    account: Option<&str>,
    challenge_hash: &[u8],
    hostname: &Hostname,
    now: jiff::Timestamp,
) -> Result<()> {
    let expires_at = time::system_time(now) + CEREMONY_LIFETIME;
    match site {
        Site::Organisation(tenant) => {
            client
                .execute(
                    "INSERT INTO passkey_ceremonies (challenge_hash, purpose, tenant_id, user_id, rp_id, expires_at)
                     VALUES ($1, $2, $3::text::uuid, $4::text::uuid, $5, $6)",
                    &[&challenge_hash, &purpose, &tenant.as_str(), &account, &hostname.as_str(), &expires_at],
                )
                .await?
        }
        Site::Operator => {
            client
                .execute(
                    "INSERT INTO operator_passkey_ceremonies (challenge_hash, purpose, operator_id, rp_id, expires_at)
                     VALUES ($1, $2, $3::text::uuid, $4, $5)",
                    &[&challenge_hash, &purpose, &account, &hostname.as_str(), &expires_at],
                )
                .await?
        }
    };
    Ok(())
}

/// End the ceremony `challenge_hash` belongs to, when it is one of `purpose` on `site` for `account` and was
/// started on `hostname`, the hostname the answer came to, which the `rp_id` column holds (see
/// [`keep_ceremony`]): whether it was there and had not expired at `now`. Either way it cannot be used again.
/// A ceremony of another site, account or hostname is left alone: one started on another hostname, even of
/// the same organisation, is not found here.
async fn take_ceremony(
    client: &impl GenericClient,
    site: Site<'_>,
    purpose: &str,
    account: Option<&str>,
    challenge_hash: &[u8],
    hostname: &Hostname,
    now: jiff::Timestamp,
) -> Result<bool> {
    let row = match site {
        Site::Organisation(tenant) => {
            client
                .query_opt(
                    "DELETE FROM passkey_ceremonies
                     WHERE challenge_hash = $1 AND purpose = $2 AND tenant_id = $3::text::uuid
                       AND user_id IS NOT DISTINCT FROM $4::text::uuid AND rp_id = $5
                     RETURNING expires_at",
                    &[
                        &challenge_hash,
                        &purpose,
                        &tenant.as_str(),
                        &account,
                        &hostname.as_str(),
                    ],
                )
                .await?
        }
        Site::Operator => {
            client
                .query_opt(
                    "DELETE FROM operator_passkey_ceremonies
                     WHERE challenge_hash = $1 AND purpose = $2
                       AND operator_id IS NOT DISTINCT FROM $3::text::uuid AND rp_id = $4
                     RETURNING expires_at",
                    &[&challenge_hash, &purpose, &account, &hostname.as_str()],
                )
                .await?
        }
    };
    Ok(row.is_some_and(|row| row.get::<_, SystemTime>(0) > time::system_time(now)))
}

/// A base64url member of a browser's answer, refused when it is not base64url or decodes to more than
/// `limit` bytes.
fn decoded(
    text: &str,
    limit: usize,
    refusal: &'static str,
) -> std::result::Result<Vec<u8>, PasskeyRefusal> {
    // Four characters for every three bytes: anything longer cannot decode to at most `limit`.
    if text.len() > limit.div_ceil(3) * 4 {
        return Err(PasskeyRefusal::Malformed(refusal));
    }
    base64url::decode(text).ok_or(PasskeyRefusal::Malformed(refusal))
}

/// The credential id of an answer: its `type` is `public-key`, and `id` and `rawId` are the same base64url.
fn credential_id(
    id: &str,
    raw_id: &str,
    kind: &str,
) -> std::result::Result<Vec<u8>, PasskeyRefusal> {
    if kind != PUBLIC_KEY {
        return Err(PasskeyRefusal::Malformed(
            "the credential is not a public key",
        ));
    }
    if id != raw_id {
        return Err(PasskeyRefusal::Malformed(
            "the credential's id and rawId differ",
        ));
    }
    let refusal = "the credential id is not base64url of 1 to 1023 bytes";
    let credential_id = decoded(raw_id, webauthn::MAX_CREDENTIAL_ID_BYTES, refusal)?;
    if credential_id.is_empty() {
        return Err(PasskeyRefusal::Malformed(refusal));
    }
    Ok(credential_id)
}

/// The transports a browser says a passkey is reached over, such as `internal` or `hybrid`.
fn clean_transports(transports: &[String]) -> std::result::Result<Vec<String>, PasskeyRefusal> {
    if transports.len() > MAX_TRANSPORTS {
        return Err(PasskeyRefusal::Malformed("too many transports"));
    }
    if transports.iter().any(|transport| {
        transport.is_empty()
            || transport.len() > MAX_TRANSPORT_CHARS
            || !transport
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
    }) {
        return Err(PasskeyRefusal::Malformed(
            "a transport is not a transport's name",
        ));
    }
    Ok(transports.to_vec())
}

/// A stored passkey, usable when it is made for `current`, the RP ID its account's passkeys are made for now.
fn passkey_from(row: &tokio_postgres::Row, current: Option<&Hostname>) -> Result<Passkey> {
    let hostname: String = row.get(2);
    Ok(Passkey {
        id: PasskeyId::new(row.get::<_, String>(0)),
        name: row.get(1),
        usable: current.is_some_and(|rp_id| rp_id.as_str() == hostname),
        hostname,
        created_at: time::timestamp(row.get(3))?,
        last_used_at: row
            .get::<_, Option<SystemTime>>(4)
            .map(time::timestamp)
            .transpose()?,
    })
}

/// Start adding a passkey to `account` at `relying_party`, proven by the session `session_token` it is signed
/// in with and its password `secret`, at `now`: the options for the browser, with the account's passkeys to
/// leave out. The password is checked before anything is written, so a wrong one starts no ceremony and
/// never gets as far as the browser asking an authenticator for a passkey. Refused anywhere but the
/// account's site.
pub async fn start_registration(
    database: &Database,
    relying_party: &RelyingParty,
    account: Actor<'_>,
    session_token: &str,
    secret: &str,
    now: jiff::Timestamp,
) -> Result<PasswordChecked<CreationOptions>> {
    let site = site_of(account);
    let storage = storage(site);
    let user_id = base64url::encode(&user_handle(account.id())?);
    let mut connection = database.get().await?;
    let rp_id = relying_party_id(&*connection, relying_party, site, Lock::Unlocked).await?;
    let transaction = connection.transaction().await?;
    if !password_is_right(&transaction, account, session_token, secret).await? {
        return Ok(PasswordChecked::WrongPassword);
    }
    let (challenge, challenge_hash) = new_challenge()?;
    clear_expired_ceremonies(&transaction, site, now).await?;
    keep_ceremony(
        &transaction,
        site,
        REGISTRATION,
        Some(account.id()),
        &challenge_hash,
        &relying_party.host,
        now,
    )
    .await?;
    let exclude_credentials = transaction
        .query(
            &format!(
                "SELECT credential_id, transports FROM {} WHERE {} = $1::text::uuid ORDER BY created_at",
                storage.passkeys, storage.account
            ),
            &[&account.id()],
        )
        .await?
        .iter()
        .map(|row| CredentialDescriptor {
            kind: PUBLIC_KEY,
            id: base64url::encode(row.get::<_, &[u8]>(0)),
            transports: row.get(1),
        })
        .collect();
    let name = match site {
        Site::Organisation(tenant) => transaction
            .query_one(
                "SELECT name FROM tenants WHERE id = $1::text::uuid",
                &[&tenant.as_str()],
            )
            .await?
            .get::<_, String>(0),
        // The name an operator's authenticator lists the passkey under: the deployment's product name, the
        // brand's. Only the name: the relying party's id stays the operator address, so a passkey made
        // under another brand still signs in.
        Site::Operator => branding::fetch(&transaction).await?.product_name,
    };
    transaction.commit().await?;
    let display_name = match account {
        Actor::User(user) => user.name.clone(),
        Actor::Operator(operator) => operator.name.clone(),
    };
    Ok(PasswordChecked::Done(CreationOptions {
        rp: RelyingPartyEntity {
            id: rp_id.to_string(),
            name,
        },
        user: UserEntity {
            id: user_id,
            name: account.email().to_owned(),
            display_name,
        },
        challenge,
        public_key_credential_parameters: Algorithm::ALL
            .into_iter()
            .map(|algorithm| CredentialParameters {
                kind: PUBLIC_KEY,
                alg: algorithm.identifier(),
            })
            .collect(),
        timeout: timeout_milliseconds(),
        exclude_credentials,
        authenticator_selection: AuthenticatorSelection {
            resident_key: "required",
            require_resident_key: true,
            user_verification: "required",
        },
        attestation: "none",
    }))
}

/// Finish adding `new_passkey` to `account` at `relying_party`, proven by the session `session_token` it is
/// signed in with and the password the passkey is sent with, at `now`: the passkey, or why it was refused.
/// A wrong password stores nothing and leaves the ceremony for the right one. Past the password, the
/// ceremony is used up whatever comes of the answer, and the passkey and its audit entry are kept in one
/// transaction.
pub async fn finish_registration(
    database: &Database,
    relying_party: &RelyingParty,
    account: Actor<'_>,
    session_token: &str,
    new_passkey: &NewPasskey,
    now: jiff::Timestamp,
) -> Result<PasswordChecked<Finished<Passkey>>> {
    let name = clean_name("passkey", &new_passkey.name)?;
    let credential = &new_passkey.credential;
    let site = site_of(account);
    let storage = storage(site);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // The RP ID is read here under a share lock on the organisation's hostnames, held until the passkey is
    // stored, and the answer is verified against it. The ceremony is kept by the hostname it was started on,
    // so it says nothing about which hostname was first then: what carries a removal of the first hostname
    // mid-ceremony is this read. A removal that commits before it leaves another hostname first, and the
    // authenticator data, made for the one the options named, is refused as another site's; one that comes
    // after waits for this lock and then counts the stored passkey, refusing to remove its hostname.
    let rp_id = relying_party_id(&transaction, relying_party, site, Lock::Share).await?;
    if !password_is_right(&transaction, account, session_token, &new_passkey.password).await? {
        return Ok(PasswordChecked::WrongPassword);
    }
    let refused = |refusal: PasskeyRefusal| -> Result<PasswordChecked<Finished<Passkey>>> {
        Ok(PasswordChecked::Done(Finished::Refused(refusal)))
    };
    let parts = (|| {
        Ok::<_, PasskeyRefusal>((
            credential_id(&credential.id, &credential.raw_id, &credential.kind)?,
            decoded(
                &credential.response.client_data_json,
                webauthn::MAX_CLIENT_DATA_BYTES,
                "clientDataJSON is not base64url of an accepted size",
            )?,
            decoded(
                &credential.response.attestation_object,
                cbor::MAX_BYTES,
                "attestationObject is not base64url of an accepted size",
            )?,
            clean_transports(&credential.response.transports)?,
        ))
    })();
    let (credential_id, client_data_json, attestation_object, transports) = match parts {
        Ok(parts) => parts,
        Err(refusal) => return refused(refusal),
    };
    let challenge_hash = match webauthn::challenge(&client_data_json) {
        Ok(challenge) => sha256(&challenge),
        Err(refusal) => return refused(refusal.into()),
    };
    if !take_ceremony(
        &transaction,
        site,
        REGISTRATION,
        Some(account.id()),
        &challenge_hash,
        &relying_party.host,
        now,
    )
    .await?
    {
        transaction.commit().await?;
        return refused(PasskeyRefusal::CeremonyNotFound);
    }
    let verified = match webauthn::verify_registration(
        &client_data_json,
        &attestation_object,
        &relying_party.expected(&rp_id, &challenge_hash),
    ) {
        Ok(verified) if verified.credential_id == credential_id => verified,
        Ok(_) => {
            transaction.commit().await?;
            return refused(PasskeyRefusal::Malformed(
                "the credential id is not the one its authenticator data names",
            ));
        }
        Err(refusal) => {
            transaction.commit().await?;
            return refused(refusal.into());
        }
    };
    let already = || "this passkey is already registered".to_owned();
    let taken = transaction
        .query_opt(
            &format!(
                "SELECT 1 FROM {} WHERE credential_id = $1",
                storage.passkeys
            ),
            &[&verified.credential_id],
        )
        .await?;
    if taken.is_some() {
        transaction.commit().await?;
        return Err(Error::Conflict(already()));
    }
    let now = time::system_time(now);
    let algorithm = verified.public_key.algorithm().identifier();
    let sign_count = i64::from(verified.sign_count);
    let row = match site {
        Site::Organisation(tenant) => {
            transaction
                .query_one(
                    "INSERT INTO passkeys (user_id, tenant_id, credential_id, public_key, algorithm, sign_count,
                                           name, transports, rp_id, created_at)
                     VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, $6, $7, $8, $9, $10)
                     RETURNING id::text, name, rp_id, created_at, last_used_at",
                    &[
                        &account.id(),
                        &tenant.as_str(),
                        &verified.credential_id,
                        &verified.public_key_cose,
                        &algorithm,
                        &sign_count,
                        &name,
                        &transports,
                        &rp_id.as_str(),
                        &now,
                    ],
                )
                .await
        }
        Site::Operator => {
            transaction
                .query_one(
                    "INSERT INTO operator_passkeys (operator_id, credential_id, public_key, algorithm, sign_count,
                                                    name, transports, rp_id, created_at)
                     VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7, $8, $9)
                     RETURNING id::text, name, rp_id, created_at, last_used_at",
                    &[
                        &account.id(),
                        &verified.credential_id,
                        &verified.public_key_cose,
                        &algorithm,
                        &sign_count,
                        &name,
                        &transports,
                        &rp_id.as_str(),
                        &now,
                    ],
                )
                .await
        }
    }
    .map_err(conflict_on_duplicate(already))?;
    let passkey = passkey_from(&row, Some(&rp_id))?;
    audit::record(
        &transaction,
        account.organisation(),
        account,
        "passkey.added",
        &passkey.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(PasswordChecked::Done(Finished::Done(passkey)))
}

/// `account`'s passkeys, oldest first; passkeys added in the same instant in the order of their ids. Each is
/// usable when it is made for the RP ID its account's passkeys are made for now: the organisation's first
/// hostname, or for an operator the host of `public_address`.
pub async fn list(
    database: &Database,
    public_address: &PublicAddress,
    account: Actor<'_>,
) -> Result<Vec<Passkey>> {
    let site = site_of(account);
    let storage = storage(site);
    let connection = database.get().await?;
    let current = current_relying_party_id(&*connection, public_address, site).await?;
    connection
        .query(
            &format!(
                "SELECT id::text, name, rp_id, created_at, last_used_at FROM {}
                 WHERE {} = $1::text::uuid ORDER BY created_at, id",
                storage.passkeys, storage.account
            ),
            &[&account.id()],
        )
        .await?
        .iter()
        .map(|row| passkey_from(row, current.as_ref()))
        .collect()
}

/// The related origins document of WebAuthn Level 3 (section 5.11), which a browser fetches from
/// `https://<RP ID>/.well-known/webauthn`: a JSON object whose `origins` are the web origins that may use
/// passkeys made for that RP ID. It has no other member.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RelatedOrigins {
    /// The origin of every hostname of the organisation, the first first.
    pub origins: Vec<String>,
}

/// The related origins document of the organisation `tenant`, of the siphon-pbx reached at `public_address`,
/// as served on `host`: the origin of each of the organisation's hostnames, with the public URL's scheme and
/// port, when `host` is its first hostname and so the RP ID of all its passkeys. `None` on any other
/// hostname.
pub async fn related_origins(
    database: &Database,
    public_address: &PublicAddress,
    tenant: &TenantId,
    host: &Hostname,
) -> Result<Option<RelatedOrigins>> {
    let connection = database.get().await?;
    let hostnames = hostnames::in_order(&*connection, tenant, Lock::Unlocked).await?;
    if hostnames.first() != Some(host) {
        return Ok(None);
    }
    Ok(Some(RelatedOrigins {
        origins: hostnames
            .iter()
            .map(|hostname| public_address.origin(hostname))
            .collect(),
    }))
}

/// Give one of `account`'s passkeys a new name, with the audit entry; whether it is usable is said as
/// [`list`] says it. Another account's passkey is not found.
pub async fn rename(
    database: &Database,
    public_address: &PublicAddress,
    account: Actor<'_>,
    passkey: &PasskeyId,
    name: &str,
) -> Result<Passkey> {
    let name = clean_name("passkey", name)?;
    if !is_uuid(passkey.as_str()) {
        return Err(Error::NotFound("passkey"));
    }
    let site = site_of(account);
    let storage = storage(site);
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let current = current_relying_party_id(&transaction, public_address, site).await?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE {} SET name = $3 WHERE id = $1::text::uuid AND {} = $2::text::uuid
                 RETURNING id::text, name, rp_id, created_at, last_used_at",
                storage.passkeys, storage.account
            ),
            &[&passkey.as_str(), &account.id(), &name],
        )
        .await?
        .ok_or(Error::NotFound("passkey"))?;
    let renamed = passkey_from(&row, current.as_ref())?;
    audit::record(
        &transaction,
        account.organisation(),
        account,
        "passkey.renamed",
        &renamed.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(renamed)
}

/// Delete one of `account`'s passkeys, proven by the session it is signed in with and its password, with
/// the audit entry. Another account's passkey is not found.
pub async fn delete(
    database: &Database,
    account: Actor<'_>,
    session_token: &str,
    passkey: &PasskeyId,
    secret: &str,
) -> Result<PasswordChecked<()>> {
    let storage = storage(site_of(account));
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    if !password_is_right(&transaction, account, session_token, secret).await? {
        return Ok(PasswordChecked::WrongPassword);
    }
    if !is_uuid(passkey.as_str()) {
        return Err(Error::NotFound("passkey"));
    }
    let name: String = transaction
        .query_opt(
            &format!(
                "DELETE FROM {} WHERE id = $1::text::uuid AND {} = $2::text::uuid RETURNING name",
                storage.passkeys, storage.account
            ),
            &[&passkey.as_str(), &account.id()],
        )
        .await?
        .ok_or(Error::NotFound("passkey"))?
        .get(0);
    // An account that must have a second factor keeps one: asked after the removal, so an authenticator app
    // or another usable passkey counts, and this one does not.
    let left = second_factor_policy::compliance(&transaction, account).await?;
    if left.required && !left.compliant() {
        return Err(Error::SecondFactorRequired(
            "a second factor is required of this account, so its last passkey cannot be deleted while two-step sign-in is off",
        ));
    }
    audit::record(
        &transaction,
        account.organisation(),
        account,
        "passkey.deleted",
        &name,
    )
    .await?;
    transaction.commit().await?;
    Ok(PasswordChecked::Done(()))
}

/// Start a user's sign-in to the organisation `tenant` at `relying_party`, one of its hostnames, at `now`,
/// unless `limit` sign-ins already wait on the organisation. The API passes [`SIGN_IN_CEREMONY_LIMIT`].
pub async fn start_user_sign_in(
    database: &Database,
    tenant: &TenantId,
    relying_party: &RelyingParty,
    limit: usize,
    now: jiff::Timestamp,
) -> Result<SignInStart> {
    start_sign_in(
        database,
        Site::Organisation(tenant),
        relying_party,
        limit,
        now,
    )
    .await
}

/// Start an operator's sign-in at `relying_party`, the operator address, at `now`, unless `limit` operator
/// sign-ins already wait. The API passes [`SIGN_IN_CEREMONY_LIMIT`].
pub async fn start_operator_sign_in(
    database: &Database,
    relying_party: &RelyingParty,
    limit: usize,
    now: jiff::Timestamp,
) -> Result<SignInStart> {
    start_sign_in(database, Site::Operator, relying_party, limit, now).await
}

/// Start a sign-in on `site`. Counting the sign-ins waiting there and adding one take turns under an
/// advisory lock for the site, so however many starts arrive at once, no more than `limit` wait. Expired
/// ceremonies are cleared first, so only live ones count, and that clearing is kept when the start is
/// refused.
async fn start_sign_in(
    database: &Database,
    site: Site<'_>,
    relying_party: &RelyingParty,
    limit: usize,
    now: jiff::Timestamp,
) -> Result<SignInStart> {
    let mut connection = database.get().await?;
    let rp_id = relying_party_id(&*connection, relying_party, site, Lock::Unlocked).await?;
    let transaction = connection.transaction().await?;
    let site_key = match site {
        Site::Organisation(tenant) => tenant.as_str(),
        Site::Operator => "operator address",
    };
    transaction
        .execute(
            "SELECT pg_advisory_xact_lock($1, hashtext($2))",
            &[&SIGN_IN_LOCK, &site_key],
        )
        .await?;
    clear_expired_ceremonies(&transaction, site, now).await?;
    let waiting: i64 = match site {
        Site::Organisation(tenant) => {
            transaction
                .query_one(
                    "SELECT count(*) FROM passkey_ceremonies
                     WHERE tenant_id = $1::text::uuid AND purpose = $2",
                    &[&tenant.as_str(), &SIGN_IN],
                )
                .await?
        }
        Site::Operator => {
            transaction
                .query_one(
                    "SELECT count(*) FROM operator_passkey_ceremonies WHERE purpose = $1",
                    &[&SIGN_IN],
                )
                .await?
        }
    }
    .get(0);
    if !usize::try_from(waiting).is_ok_and(|waiting| waiting < limit) {
        transaction.commit().await?;
        return Ok(SignInStart::TooMany);
    }
    let (challenge, challenge_hash) = new_challenge()?;
    keep_ceremony(
        &transaction,
        site,
        SIGN_IN,
        None,
        &challenge_hash,
        &relying_party.host,
        now,
    )
    .await?;
    transaction.commit().await?;
    Ok(SignInStart::Started(RequestOptions {
        challenge,
        timeout: timeout_milliseconds(),
        rp_id: rp_id.to_string(),
        allow_credentials: Vec::new(),
        user_verification: "required",
    }))
}

/// Finish a user's sign-in to the organisation `tenant` at `relying_party` with the browser's answer, at
/// `now`: a session, or why it was refused. Another organisation's passkey is not found here.
pub async fn finish_user_sign_in(
    database: &Database,
    tenant: &TenantId,
    relying_party: &RelyingParty,
    credential: &AssertionCredential,
    now: jiff::Timestamp,
) -> Result<Finished<NewSession>> {
    finish_sign_in(
        database,
        Site::Organisation(tenant),
        relying_party,
        credential,
        now,
    )
    .await
}

/// Finish an operator's sign-in at `relying_party` with the browser's answer, at `now`.
pub async fn finish_operator_sign_in(
    database: &Database,
    relying_party: &RelyingParty,
    credential: &AssertionCredential,
    now: jiff::Timestamp,
) -> Result<Finished<NewSession>> {
    finish_sign_in(database, Site::Operator, relying_party, credential, now).await
}

/// The account a passkey belongs to.
enum Account {
    User(SessionUser),
    Operator(SessionOperator),
}

impl Account {
    fn actor(&self) -> Actor<'_> {
        match self {
            Self::User(user) => Actor::User(user),
            Self::Operator(operator) => Actor::Operator(operator),
        }
    }
}

/// A stored passkey found by its credential id.
struct Found {
    id: String,
    public_key: Vec<u8>,
    algorithm: i32,
    sign_count: u32,
    name: String,
    rp_id: String,
    account: Account,
}

/// The passkey with `credential_id` among `site`'s accounts, locked until the transaction ends so two
/// sign-ins with it take turns over its signature counter.
async fn find_passkey(
    client: &impl GenericClient,
    site: Site<'_>,
    credential_id: &[u8],
) -> Result<Option<Found>> {
    let row = match site {
        Site::Organisation(tenant) => {
            client
                .query_opt(
                    "SELECT passkeys.id::text, passkeys.public_key, passkeys.algorithm, passkeys.sign_count,
                            passkeys.name, passkeys.rp_id, users.id::text, users.name, users.email,
                            users.role
                     FROM passkeys JOIN users ON users.id = passkeys.user_id
                     WHERE passkeys.credential_id = $1 AND passkeys.tenant_id = $2::text::uuid
                     FOR UPDATE OF passkeys",
                    &[&credential_id, &tenant.as_str()],
                )
                .await?
        }
        Site::Operator => {
            client
                .query_opt(
                    "SELECT operator_passkeys.id::text, operator_passkeys.public_key, operator_passkeys.algorithm,
                            operator_passkeys.sign_count, operator_passkeys.name, operator_passkeys.rp_id,
                            operators.id::text, operators.name, operators.email
                     FROM operator_passkeys JOIN operators ON operators.id = operator_passkeys.operator_id
                     WHERE operator_passkeys.credential_id = $1
                     FOR UPDATE OF operator_passkeys",
                    &[&credential_id],
                )
                .await?
        }
    };
    let Some(row) = row else {
        return Ok(None);
    };
    let stored_count: i64 = row.get(3);
    let sign_count = u32::try_from(stored_count).map_err(|_| Error::Corrupt {
        what: "passkey",
        reason: format!("{stored_count} is not a signature counter"),
    })?;
    let account = match site {
        Site::Organisation(tenant) => Account::User(SessionUser {
            user_id: UserId::new(row.get::<_, String>(6)),
            tenant_id: tenant.clone(),
            name: row.get(7),
            email: row.get(8),
            role: crate::users::Role::parse(row.get(9))?,
        }),
        Site::Operator => Account::Operator(SessionOperator {
            operator_id: OperatorId::new(row.get::<_, String>(6)),
            name: row.get(7),
            email: row.get(8),
            via_token: None,
        }),
    };
    Ok(Some(Found {
        id: row.get(0),
        public_key: row.get(1),
        algorithm: row.get(2),
        sign_count,
        name: row.get(4),
        rp_id: row.get(5),
        account,
    }))
}

/// What a browser's sign-in answer carries, decoded.
struct AssertionParts {
    credential_id: Vec<u8>,
    client_data_json: Vec<u8>,
    authenticator_data: Vec<u8>,
    signature: Vec<u8>,
    user_handle: Option<Vec<u8>>,
}

fn assertion_parts(
    credential: &AssertionCredential,
) -> std::result::Result<AssertionParts, PasskeyRefusal> {
    Ok(AssertionParts {
        credential_id: credential_id(&credential.id, &credential.raw_id, &credential.kind)?,
        client_data_json: decoded(
            &credential.response.client_data_json,
            webauthn::MAX_CLIENT_DATA_BYTES,
            "clientDataJSON is not base64url of an accepted size",
        )?,
        authenticator_data: decoded(
            &credential.response.authenticator_data,
            cbor::MAX_BYTES,
            "authenticatorData is not base64url of an accepted size",
        )?,
        signature: decoded(
            &credential.response.signature,
            webauthn::MAX_SIGNATURE_BYTES,
            "the signature is not base64url of an accepted size",
        )?,
        user_handle: credential
            .response
            .user_handle
            .as_deref()
            .map(|handle| {
                decoded(
                    handle,
                    64,
                    "the user handle is not base64url of at most 64 bytes",
                )
            })
            .transpose()?,
    })
}

async fn finish_sign_in(
    database: &Database,
    site: Site<'_>,
    relying_party: &RelyingParty,
    credential: &AssertionCredential,
    now: jiff::Timestamp,
) -> Result<Finished<NewSession>> {
    let parts = match assertion_parts(credential) {
        Ok(parts) => parts,
        Err(refusal) => return Ok(Finished::Refused(refusal)),
    };
    let challenge_hash = match webauthn::challenge(&parts.client_data_json) {
        Ok(challenge) => sha256(&challenge),
        Err(refusal) => return Ok(Finished::Refused(refusal.into())),
    };

    let mut connection = database.get().await?;
    let rp_id = relying_party_id(&*connection, relying_party, site, Lock::Unlocked).await?;
    let transaction = connection.transaction().await?;
    let refused = |refusal| Ok(Finished::Refused(refusal));
    if !take_ceremony(
        &transaction,
        site,
        SIGN_IN,
        None,
        &challenge_hash,
        &relying_party.host,
        now,
    )
    .await?
    {
        transaction.commit().await?;
        return refused(PasskeyRefusal::CeremonyNotFound);
    }
    // A passkey made for another RP ID, such as one added on another hostname before an organisation's
    // passkeys were all made for its first, is not this ceremony's: no browser offers it for this one.
    let found = find_passkey(&transaction, site, &parts.credential_id)
        .await?
        .filter(|found| found.rp_id == rp_id.as_str());
    let Some(found) = found else {
        transaction.commit().await?;
        return refused(PasskeyRefusal::UnknownCredential);
    };
    let actor = found.account.actor();
    // A discoverable credential names its account by the user handle (WebAuthn section 7.2 step 6).
    if parts.user_handle.as_deref() != Some(user_handle(actor.id())?.as_slice()) {
        transaction.commit().await?;
        return refused(PasskeyRefusal::WrongUser);
    }
    let public_key = PublicKey::from_cose(&found.public_key)
        .ok()
        .filter(|key| key.algorithm().identifier() == found.algorithm)
        .ok_or_else(|| Error::Corrupt {
            what: "passkey",
            reason: format!("passkey {} has no public key siphon-pbx accepts", found.id),
        })?;
    let verified = match webauthn::verify_assertion(
        &parts.client_data_json,
        &parts.authenticator_data,
        &parts.signature,
        &public_key,
        &relying_party.expected(&rp_id, &challenge_hash),
    ) {
        Ok(verified) => verified,
        Err(refusal) => {
            transaction.commit().await?;
            return refused(refusal.into());
        }
    };
    if webauthn::counter_suggests_clone(found.sign_count, verified.sign_count) {
        audit::record(
            &transaction,
            actor.organisation(),
            actor,
            "passkey.possible_clone",
            &found.name,
        )
        .await?;
        transaction.commit().await?;
        tracing::warn!(
            passkey = %found.id,
            "a passkey sign-in was refused: its signature counter did not go up, so its authenticator may have been copied"
        );
        return refused(PasskeyRefusal::PossibleClone);
    }
    transaction
        .execute(
            &format!(
                "UPDATE {} SET sign_count = $2, last_used_at = $3 WHERE id = $1::text::uuid",
                storage(site).passkeys
            ),
            &[
                &found.id,
                &i64::from(verified.sign_count),
                &time::system_time(now),
            ],
        )
        .await?;
    audit::record(
        &transaction,
        actor.organisation(),
        actor,
        "passkey.signed_in",
        &found.name,
    )
    .await?;
    let session = match &found.account {
        Account::User(user) => {
            sessions::start_in(&transaction, &user.user_id, SignedInWith::Passkey).await?
        }
        Account::Operator(operator) => {
            operators::start_session_in(&transaction, &operator.operator_id, SignedInWith::Passkey)
                .await?
        }
    };
    transaction.commit().await?;
    Ok(Finished::Done(session))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relying_party_is_the_hostname_with_the_public_urls_scheme_and_port() {
        let public = PublicAddress::parse("https://pbx.example.com").expect("public URL");
        let office = Hostname::parse("office.example.com").expect("hostname");
        let at_office = RelyingParty::at(&public, &office).expect("a relying party");
        assert_eq!(at_office.host(), &office);
        assert_eq!(at_office.origin(), "https://office.example.com");
        assert!(!at_office.operator_address);
        let operator = RelyingParty::at(&public, public.host()).expect("a relying party");
        assert!(operator.operator_address);

        let local = PublicAddress::parse("http://localhost:5173").expect("public URL");
        let at_localhost = RelyingParty::at(&local, local.host()).expect("a relying party");
        assert_eq!(at_localhost.origin(), "http://localhost:5173");

        let by_address = PublicAddress::parse("http://192.0.2.10:8080").expect("public URL");
        assert!(matches!(
            RelyingParty::at(&by_address, by_address.host()),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn a_user_handle_is_the_sixteen_bytes_of_the_account_uuid() {
        assert_eq!(
            user_handle("0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b").expect("a handle"),
            password::from_hex("0b6c3f5e2a4d4e0f9a4b1c2d3e4f5a6b").expect("hex")
        );
        assert!(user_handle("not a uuid").is_err());
    }

    #[test]
    fn transports_are_short_lowercase_names_and_few() {
        let names = |list: &[&str]| {
            list.iter()
                .map(|name| (*name).to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            clean_transports(&names(&["internal", "hybrid", "smart-card"])),
            Ok(names(&["internal", "hybrid", "smart-card"]))
        );
        for wrong in [
            names(&[""]),
            names(&["USB"]),
            names(&["usb "]),
            vec!["a".repeat(33)],
            vec!["usb".to_owned(); 9],
        ] {
            assert!(clean_transports(&wrong).is_err(), "{wrong:?}");
        }
    }

    #[test]
    fn an_answer_names_its_credential_the_same_way_twice() {
        assert_eq!(
            credential_id("AQID", "AQID", "public-key"),
            Ok(vec![1, 2, 3])
        );
        for (id, raw_id, kind) in [
            ("AQID", "AQIE", "public-key"),
            ("AQID", "AQID", "password"),
            ("AQ==", "AQ==", "public-key"),
            ("", "", "public-key"),
        ] {
            assert!(
                credential_id(id, raw_id, kind).is_err(),
                "{id} {raw_id} {kind}"
            );
        }
        let too_long = base64url::encode(&[0; 1024]);
        assert!(credential_id(&too_long, &too_long, "public-key").is_err());
        let longest = base64url::encode(&[0; 1023]);
        assert!(credential_id(&longest, &longest, "public-key").is_ok());
    }
}
