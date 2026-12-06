//! Where a recorded call is sent, and how the body is signed.
//!
//! Two layers of settings, as the voice bot has them. The operator names a **deployment receiver**: one URL, one
//! Bearer token and one signing secret that every organisation sends to. With `organisations_may_set_their_own`
//! on (the default) an organisation may name a receiver of its own, which wins over the operator's; while it is
//! off an organisation cannot set one and one it had is treated as off, exactly as
//! `deployment_transfer_policy.organisations_may_allow_any_number` treats `tenants.allow_any_number`. An
//! organisation's own receiver that is `enabled = false` is kept but unused: the organisation falls back to the
//! operator's. There is no way for an organisation to opt out of the operator's receiver, because it is the
//! operator's deployment that is being sent to.
//!
//! **Two credentials, with two different origins.** The *token* is the receiver's own, supplied by the
//! administrator, and sent as `Authorization: Bearer`. The *signing secret* is siphon-pbx's own: generated here
//! (32 random bytes, 64 hex characters), **shown once** when it is created and when it is rotated, and never
//! returned again (the settings only say `has_signing_secret`). It lets the receiver check that a body is
//! ours and unaltered; the token cannot, since the receiver chose it and anybody holding it could forge a body.
//! Both are sealed under the master key to their own row and column.
//!
//! **The signature.** `X-Siphon-Signature` is the lowercase hex of
//! `HMAC-SHA256(key = the secret exactly as shown (its 64 characters as UTF-8), message = timestamp + "." + body)`,
//! with `X-Siphon-Timestamp` the same Unix-seconds string. No prefix, no versioning in the header: a receiver
//! checks one hex string, and `openssl dgst -sha256 -hmac "<secret>"` computes it.
//!
//! **Where the URL may point.** `https://` anywhere; `http://` to a loopback address written out, or to an
//! address written out inside one of the private networks the operator named for voice bots
//! ([`crate::voice_bots::PRIVATE_NETWORKS_VARIABLE`]), by the same check
//! ([`crate::voice_bots::check_plain_transport`]). Over such an `http://` URL the token and the signature cross
//! that network in clear text, which is what naming the network accepts. The check runs when the URL is saved
//! **and again before every send**, so narrowing the operator's networks stops the next send to a receiver
//! that is no longer on one.

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;
use crate::seal::{self, Context, MasterKey, SealError};
use crate::voice_bots::{PlainTransport, PrivateNetworks, check_plain_transport, is_loopback};
use crate::{TenantId, password};

const DEPLOYMENT_TABLE: &str = "deployment_recording_delivery";
const TENANT_TABLE: &str = "tenant_recording_delivery";
const TOKEN_COLUMN: &str = "token";
const SIGNING_COLUMN: &str = "signing_secret";
/// The row a deployment-wide secret is sealed to: the table holds exactly one.
const DEPLOYMENT_ROW: &str = "singleton";
/// The longest receiver token accepted, in characters.
const MAX_TOKEN: usize = 512;
/// How many random bytes a signing secret is made of.
const SIGNING_SECRET_BYTES: usize = 32;
/// The longest URL accepted.
pub const MAX_URL: usize = 2048;

/// The words a refusal of an address is written in, so every receiver the PBX sends to is held to one rule
/// ([`check_address`]) and each says what is at stake for it.
pub struct AddressWords<'a> {
    /// What the address is, as in "is not a receiver address".
    pub noun: &'a str,
    /// An address that would have been accepted, quoted in the refusal.
    pub example: &'a str,
    /// Why credentials do not belong in the address, completing "must not carry a user name or a password;".
    pub credentials: &'a str,
    /// What would cross the network in clear text over plain `http`, as a clause.
    pub exposure: &'a str,
    /// What to do instead of crossing it.
    pub instead: &'a str,
    /// The sentence completing "name that network ..., and give the address as an IP address inside it;".
    pub crossing: &'a str,
}

/// A recording receiver's address, checked: absolute `http` or `https`, naming a host, with no credentials in
/// it and no fragment, and plain `http` only where [`check_plain_transport`] allows it.
pub fn check_url(text: &str, private_networks: &PrivateNetworks) -> Result<String> {
    check_address(
        text,
        private_networks,
        &AddressWords {
            noun: "receiver address",
            example: "https://receiver.example.com/recordings",
            credentials: "the token is a setting of its own",
            exposure: "the receiver's token and every recorded call's audio would cross the network in clear text",
            instead: "serve the receiver over https://, or run it on this machine and reach it over loopback",
            crossing: "the token, the signature and the audio then cross that network in clear text too",
        },
    )
    .map(|(url, _)| url)
}

/// An address the PBX sends to, checked: [`check_url`]'s rule in the words of whoever is asking. Answers the
/// address as it is stored and its host as written, so a caller that has to decide something about where it
/// points does not parse it a second time.
pub fn check_address(
    text: &str,
    private_networks: &PrivateNetworks,
    words: &AddressWords<'_>,
) -> Result<(String, String)> {
    let trimmed = text.trim();
    let refused = |reason: &str| {
        Error::Invalid(format!(
            "{trimmed:?} is not a {}: {reason}. Give one such as {}",
            words.noun, words.example
        ))
    };
    if trimmed.is_empty() || trimmed.len() > MAX_URL {
        return Err(refused(&format!("it must be 1 to {MAX_URL} characters")));
    }
    if trimmed
        .chars()
        .any(|character| character.is_control() || character.is_whitespace())
    {
        return Err(refused(
            "it must have no spaces or control characters in it",
        ));
    }
    let Some((scheme, rest)) = trimmed.split_once("://") else {
        return Err(refused("it must begin http:// or https://"));
    };
    let secure = match scheme {
        "https" => true,
        "http" => false,
        _ => return Err(refused("it must begin http:// or https://")),
    };
    let authority = rest.split(['/', '?']).next().unwrap_or_default();
    if authority.is_empty() {
        return Err(refused("it names no host"));
    }
    if authority.contains('@') {
        return Err(refused(&format!(
            "it must not carry a user name or a password; {}",
            words.credentials
        )));
    }
    if rest.contains('#') {
        return Err(refused("it must have no fragment"));
    }
    let host = match authority.strip_prefix('[') {
        Some(inside) => inside
            .split_once(']')
            .map(|(address, _)| format!("[{address}]"))
            .ok_or_else(|| refused("an IPv6 address must be in brackets"))?,
        None => authority
            .split_once(':')
            .map_or(authority, |(host, _)| host)
            .to_owned(),
    };
    if host.is_empty() || host == "[]" {
        return Err(refused("it names no host"));
    }
    if trimmed.parse::<hyper::Uri>().is_err() {
        return Err(refused("it is not a valid URL"));
    }
    check_plain_transport(
        &PlainTransport {
            address: trimmed,
            host: &host,
            secure: secure || is_loopback(&host),
            scheme: "http://",
            exposure: words.exposure,
            instead: words.instead,
            crossing: words.crossing,
        },
        private_networks,
    )?;
    Ok((trimmed.to_owned(), host))
}

/// A receiver's Bearer token, checked: visible ASCII only, since it travels in a header.
pub fn check_token(token: &str) -> Result<String> {
    let token = token.trim();
    if token.is_empty() || token.len() > MAX_TOKEN {
        return Err(Error::Invalid(format!(
            "the receiver's token must be 1 to {MAX_TOKEN} characters"
        )));
    }
    if !token.bytes().all(|byte| (0x21..=0x7e).contains(&byte)) {
        return Err(Error::Invalid(
            "the receiver's token must be visible ASCII characters with no spaces: it is sent in an Authorization header"
                .to_owned(),
        ));
    }
    Ok(token.to_owned())
}

/// A fresh signing secret: 32 random bytes as 64 lowercase hex characters.
pub fn generate_signing_secret() -> Result<String> {
    password::random_hex(SIGNING_SECRET_BYTES)
}

/// The signature for a body sent at `timestamp` (Unix seconds): the lowercase hex of
/// `HMAC-SHA256(secret, timestamp + "." + body)`. See the module documentation for the exact format.
pub fn sign(secret: &str, timestamp: &str, body: &[u8]) -> String {
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
    let mut message = Vec::with_capacity(timestamp.len() + 1 + body.len());
    message.extend_from_slice(timestamp.as_bytes());
    message.push(b'.');
    message.extend_from_slice(body);
    password::to_hex(ring::hmac::sign(&key, &message).as_ref())
}

pub(crate) fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so a receiver's token and signing secret cannot be stored: they are sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

pub(crate) fn seal_value(
    key: &MasterKey,
    table: &'static str,
    column: &'static str,
    row: &str,
    value: &str,
) -> Result<Vec<u8>> {
    seal::seal(key, &Context::new(table, column, row), value.as_bytes()).map_err(
        |error| match error {
            SealError::Random => Error::Random,
            other => Error::Corrupt {
                what: "master key",
                reason: other.to_string(),
            },
        },
    )
}

pub(crate) fn open_value(
    key: Option<&MasterKey>,
    table: &'static str,
    column: &'static str,
    row: &str,
    sealed: &[u8],
) -> Result<String> {
    let opened = seal::open(sealing_key(key)?, &Context::new(table, column, row), sealed).map_err(
        |error| Error::Corrupt {
            what: "receiver secret",
            reason: format!("it will not open: {error}"),
        },
    )?;
    String::from_utf8(opened).map_err(|_| Error::Corrupt {
        what: "receiver secret",
        reason: "it is not text".to_owned(),
    })
}

/// The operator's receiver, as the console reads it. Neither secret is in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeploymentView {
    pub url: Option<String>,
    pub has_token: bool,
    pub has_signing_secret: bool,
    pub organisations_may_set_their_own: bool,
}

/// An organisation's own receiver, as the console reads it. Neither secret is in it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OwnView {
    pub url: String,
    pub enabled: bool,
    pub has_token: bool,
    pub has_signing_secret: bool,
}

/// Which receiver an organisation's calls go to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// Nowhere: no call of the organisation is queued for upload.
    None,
    /// The operator's receiver.
    Deployment,
    /// The organisation's own.
    Organisation,
}

/// What an organisation sees: its own receiver, which one is in use, and whether it may set its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OrganisationView {
    pub own: Option<OwnView>,
    /// The operator's say: false while organisations may not set a receiver of their own.
    pub organisations_may_set_their_own: bool,
    /// Which receiver the organisation's recorded calls go to now.
    pub in_use: Source,
    /// The address they go to, when they go anywhere. The operator's address is shown to the organisation
    /// so it can tell which receiver it is sending to; its credentials never are.
    pub url: Option<String>,
}

/// A write's answer: the settings as stored, and the signing secret **once** when this write made one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Written<View> {
    #[serde(flatten)]
    pub settings: View,
    /// Shown here and nowhere else, never again: present on creation and on rotation, absent otherwise.
    pub signing_secret: Option<String>,
}

/// The operator's setting, as written.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentSettings {
    pub url: String,
    /// Left out (or blank) keeps the token it has; required the first time.
    #[serde(default)]
    pub token: Option<String>,
    /// Left out keeps the stored value, which is on for a deployment that never set it.
    #[serde(default)]
    pub organisations_may_set_their_own: Option<bool>,
}

/// An organisation's own receiver, as written.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganisationSettings {
    pub url: String,
    /// Left out (or blank) keeps the token it has; required the first time.
    #[serde(default)]
    pub token: Option<String>,
    /// Left out keeps the stored value, which is on for a receiver set for the first time.
    #[serde(default)]
    pub enabled: Option<bool>,
}

pub(crate) fn given(token: Option<&str>) -> Option<&str> {
    token.map(str::trim).filter(|token| !token.is_empty())
}

/// The operator's receiver.
pub async fn deployment(client: &impl GenericClient) -> Result<DeploymentView> {
    let row = client
        .query_one(
            "SELECT url, token IS NOT NULL, signing_secret IS NOT NULL, organisations_may_set_their_own
             FROM deployment_recording_delivery",
            &[],
        )
        .await?;
    Ok(DeploymentView {
        url: row.get(0),
        has_token: row.get(1),
        has_signing_secret: row.get(2),
        organisations_may_set_their_own: row.get(3),
    })
}

/// Set the operator's receiver, or change it. The first time it needs a token and makes the signing secret,
/// which is returned once; after that a write without a token keeps the one it has.
pub async fn set_deployment(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    private_networks: &PrivateNetworks,
    settings: &DeploymentSettings,
) -> Result<Written<DeploymentView>> {
    let url = check_url(&settings.url, private_networks)?;
    let token = given(settings.token.as_deref())
        .map(check_token)
        .transpose()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let before = transaction
        .query_one(
            "SELECT url IS NOT NULL, organisations_may_set_their_own
             FROM deployment_recording_delivery FOR UPDATE",
            &[],
        )
        .await?;
    let existed: bool = before.get(0);
    let allowed_before: bool = before.get(1);
    let allowed = settings
        .organisations_may_set_their_own
        .unwrap_or(allowed_before);
    let mut shown = None;
    if existed {
        let sealed = token
            .as_deref()
            .map(|token| {
                seal_value(
                    sealing_key(key)?,
                    DEPLOYMENT_TABLE,
                    TOKEN_COLUMN,
                    DEPLOYMENT_ROW,
                    token,
                )
            })
            .transpose()?;
        transaction
            .execute(
                "UPDATE deployment_recording_delivery
                 SET url = $1, token = COALESCE($2::bytea, token),
                     organisations_may_set_their_own = $3, updated_at = now()",
                &[&url, &sealed, &allowed],
            )
            .await?;
    } else {
        let Some(token) = token else {
            return Err(Error::Invalid(
                "the receiver needs a token the first time it is set: it is sent as the Authorization: Bearer of every upload"
                    .to_owned(),
            ));
        };
        let secret = generate_signing_secret()?;
        let sealing = sealing_key(key)?;
        let sealed_token = seal_value(
            sealing,
            DEPLOYMENT_TABLE,
            TOKEN_COLUMN,
            DEPLOYMENT_ROW,
            &token,
        )?;
        let sealed_secret = seal_value(
            sealing,
            DEPLOYMENT_TABLE,
            SIGNING_COLUMN,
            DEPLOYMENT_ROW,
            &secret,
        )?;
        transaction
            .execute(
                "UPDATE deployment_recording_delivery
                 SET url = $1, token = $2, signing_secret = $3,
                     organisations_may_set_their_own = $4, updated_at = now()",
                &[&url, &sealed_token, &sealed_secret, &allowed],
            )
            .await?;
        shown = Some(secret);
    }
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_recording_delivery.set",
        &url,
    )
    .await?;
    if allowed != allowed_before {
        audit::record(
            &transaction,
            None,
            Actor::Operator(by),
            "deployment_recording_delivery.organisations_may_set_their_own",
            if allowed { "on" } else { "off" },
        )
        .await?;
    }
    let settings = deployment(&transaction).await?;
    transaction.commit().await?;
    Ok(Written {
        settings,
        signing_secret: shown,
    })
}

/// Make the operator's signing secret anew and return it, once. The old one stops verifying at once.
pub async fn rotate_deployment_secret(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
) -> Result<Written<DeploymentView>> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let configured: bool = transaction
        .query_one(
            "SELECT url IS NOT NULL FROM deployment_recording_delivery FOR UPDATE",
            &[],
        )
        .await?
        .get(0);
    if !configured {
        return Err(Error::Conflict(
            "no receiver is set, so there is no signing secret to rotate".to_owned(),
        ));
    }
    let secret = generate_signing_secret()?;
    let sealed = seal_value(
        sealing_key(key)?,
        DEPLOYMENT_TABLE,
        SIGNING_COLUMN,
        DEPLOYMENT_ROW,
        &secret,
    )?;
    transaction
        .execute(
            "UPDATE deployment_recording_delivery SET signing_secret = $1, updated_at = now()",
            &[&sealed],
        )
        .await?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_recording_delivery.rotate_signing_secret",
        "deployment",
    )
    .await?;
    let settings = deployment(&transaction).await?;
    transaction.commit().await?;
    Ok(Written {
        settings,
        signing_secret: Some(secret),
    })
}

/// Clear the operator's receiver, its secrets with it. Queued uploads of organisations that used it stay in the
/// outbox and are refused when they come due, as no receiver is left.
pub async fn clear_deployment(database: &Database, by: &SessionOperator) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute(
            "UPDATE deployment_recording_delivery
             SET url = NULL, token = NULL, signing_secret = NULL, updated_at = now()",
            &[],
        )
        .await?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_recording_delivery.cleared",
        "deployment",
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// What `siphon-pbx recording-delivery apply` wants the deployment's receiver to be: every value, secrets
/// included, supplied by the configuration management tool.
#[derive(Debug, Clone)]
pub struct WantedDeployment {
    pub url: String,
    pub token: String,
    pub signing_secret: String,
    /// Left out keeps the stored value, which is on for a deployment that never set it.
    pub organisations_may_set_their_own: Option<bool>,
}

/// Which keys differed, and whether anything was written: what [`apply_deployment`] answers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentApplied {
    /// `url`, `token`, `signing_secret`, `organisations_may_set_their_own`, in that order, each only when it
    /// moves the stored value.
    pub changed: Vec<&'static str>,
    pub written: bool,
}

/// Make the deployment's receiver what `wanted` says, for configuration management: unlike
/// [`set_deployment`] the signing secret is supplied (a deployment configured from code keeps its secrets in
/// its own secret store), and the stored secrets are opened to compare, so applying the same files twice
/// writes nothing and records nothing. With `write` false it only reports what would change.
pub async fn apply_deployment(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    wanted: &WantedDeployment,
    write: bool,
) -> Result<DeploymentApplied> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_one(
            "SELECT url, token, signing_secret, organisations_may_set_their_own
             FROM deployment_recording_delivery FOR UPDATE",
            &[],
        )
        .await?;
    let stored_url: Option<String> = row.get(0);
    let stored_allowed: bool = row.get(3);
    let opened = |column: usize, name: &'static str| -> Result<Option<String>> {
        row.get::<_, Option<Vec<u8>>>(column)
            .map(|sealed| open_value(key, DEPLOYMENT_TABLE, name, DEPLOYMENT_ROW, &sealed))
            .transpose()
    };
    let (stored_token, stored_secret) = if stored_url.is_some() {
        (opened(1, TOKEN_COLUMN)?, opened(2, SIGNING_COLUMN)?)
    } else {
        (None, None)
    };
    let allowed = wanted
        .organisations_may_set_their_own
        .unwrap_or(stored_allowed);
    let changed: Vec<&'static str> = [
        ("url", stored_url.as_deref() != Some(wanted.url.as_str())),
        (
            "token",
            stored_token.as_deref() != Some(wanted.token.as_str()),
        ),
        (
            "signing_secret",
            stored_secret.as_deref() != Some(wanted.signing_secret.as_str()),
        ),
        ("organisations_may_set_their_own", allowed != stored_allowed),
    ]
    .into_iter()
    .filter(|(_, differs)| *differs)
    .map(|(name, _)| name)
    .collect();
    if changed.is_empty() || !write {
        return Ok(DeploymentApplied {
            changed,
            written: false,
        });
    }
    let sealing = sealing_key(key)?;
    let sealed_token = seal_value(
        sealing,
        DEPLOYMENT_TABLE,
        TOKEN_COLUMN,
        DEPLOYMENT_ROW,
        &wanted.token,
    )?;
    let sealed_secret = seal_value(
        sealing,
        DEPLOYMENT_TABLE,
        SIGNING_COLUMN,
        DEPLOYMENT_ROW,
        &wanted.signing_secret,
    )?;
    transaction
        .execute(
            "UPDATE deployment_recording_delivery
             SET url = $1, token = $2, signing_secret = $3, organisations_may_set_their_own = $4,
                 updated_at = now()",
            &[&wanted.url, &sealed_token, &sealed_secret, &allowed],
        )
        .await?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_recording_delivery.set",
        &wanted.url,
    )
    .await?;
    if changed.contains(&"signing_secret") && stored_secret.is_some() {
        audit::record(
            &transaction,
            None,
            Actor::Operator(by),
            "deployment_recording_delivery.rotate_signing_secret",
            "deployment",
        )
        .await?;
    }
    if allowed != stored_allowed {
        audit::record(
            &transaction,
            None,
            Actor::Operator(by),
            "deployment_recording_delivery.organisations_may_set_their_own",
            if allowed { "on" } else { "off" },
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(DeploymentApplied {
        changed,
        written: true,
    })
}

/// An organisation's view: its own receiver, which receiver is in use and whether it may set one.
pub async fn organisation(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<OrganisationView> {
    let deployment = deployment(client).await?;
    let own = client
        .query_opt(
            "SELECT url, enabled, token IS NOT NULL, signing_secret IS NOT NULL
             FROM tenant_recording_delivery WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .map(|row| OwnView {
            url: row.get(0),
            enabled: row.get(1),
            has_token: row.get(2),
            has_signing_secret: row.get(3),
        });
    let own_in_use = own
        .as_ref()
        .is_some_and(|own| own.enabled && deployment.organisations_may_set_their_own);
    let (in_use, url) = if own_in_use {
        (
            Source::Organisation,
            own.as_ref().map(|own| own.url.clone()),
        )
    } else if deployment.url.is_some() {
        (Source::Deployment, deployment.url.clone())
    } else {
        (Source::None, None)
    };
    Ok(OrganisationView {
        own,
        organisations_may_set_their_own: deployment.organisations_may_set_their_own,
        in_use,
        url,
    })
}

/// Set the organisation's own receiver, or change it. Refused while the operator does not let organisations set
/// one. The first time it needs a token and makes the signing secret, which is returned once.
pub async fn set_organisation(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    private_networks: &PrivateNetworks,
    settings: &OrganisationSettings,
) -> Result<Written<OrganisationView>> {
    let url = check_url(&settings.url, private_networks)?;
    let token = given(settings.token.as_deref())
        .map(check_token)
        .transpose()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let allowed: bool = transaction
        .query_one(
            "SELECT organisations_may_set_their_own FROM deployment_recording_delivery FOR SHARE",
            &[],
        )
        .await?
        .get(0);
    if !allowed {
        return Err(Error::Conflict(
            "the operator does not let organisations set a receiver of their own for recorded calls, so this organisation cannot; the operator's receiver, if there is one, is used"
                .to_owned(),
        ));
    }
    let existing = transaction
        .query_opt(
            "SELECT enabled FROM tenant_recording_delivery
             WHERE tenant_id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?;
    let mut shown = None;
    let enabled = settings
        .enabled
        .unwrap_or_else(|| existing.as_ref().is_none_or(|row| row.get(0)));
    if existing.is_some() {
        let sealed = token
            .as_deref()
            .map(|token| {
                seal_value(
                    sealing_key(key)?,
                    TENANT_TABLE,
                    TOKEN_COLUMN,
                    tenant.as_str(),
                    token,
                )
            })
            .transpose()?;
        transaction
            .execute(
                "UPDATE tenant_recording_delivery
                 SET url = $2, token = COALESCE($3::bytea, token), enabled = $4, updated_at = now()
                 WHERE tenant_id = $1::text::uuid",
                &[&tenant.as_str(), &url, &sealed, &enabled],
            )
            .await?;
    } else {
        let Some(token) = token else {
            return Err(Error::Invalid(
                "the receiver needs a token the first time it is set: it is sent as the Authorization: Bearer of every upload"
                    .to_owned(),
            ));
        };
        let secret = generate_signing_secret()?;
        let sealing = sealing_key(key)?;
        let sealed_token =
            seal_value(sealing, TENANT_TABLE, TOKEN_COLUMN, tenant.as_str(), &token)?;
        let sealed_secret = seal_value(
            sealing,
            TENANT_TABLE,
            SIGNING_COLUMN,
            tenant.as_str(),
            &secret,
        )?;
        transaction
            .execute(
                "INSERT INTO tenant_recording_delivery
                     (tenant_id, url, token, signing_secret, enabled)
                 VALUES ($1::text::uuid, $2, $3, $4, $5)",
                &[
                    &tenant.as_str(),
                    &url,
                    &sealed_token,
                    &sealed_secret,
                    &enabled,
                ],
            )
            .await?;
        shown = Some(secret);
    }
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "recording_delivery.set",
        &url,
    )
    .await?;
    let settings = organisation(&transaction, tenant).await?;
    transaction.commit().await?;
    Ok(Written {
        settings,
        signing_secret: shown,
    })
}

/// Make the organisation's signing secret anew and return it, once.
pub async fn rotate_organisation_secret(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
) -> Result<Written<OrganisationView>> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let exists = transaction
        .query_opt(
            "SELECT 1 FROM tenant_recording_delivery WHERE tenant_id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?
        .is_some();
    if !exists {
        return Err(Error::NotFound("recording receiver"));
    }
    let secret = generate_signing_secret()?;
    let sealed = seal_value(
        sealing_key(key)?,
        TENANT_TABLE,
        SIGNING_COLUMN,
        tenant.as_str(),
        &secret,
    )?;
    transaction
        .execute(
            "UPDATE tenant_recording_delivery SET signing_secret = $2, updated_at = now()
             WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str(), &sealed],
        )
        .await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "recording_delivery.rotate_signing_secret",
        "organisation",
    )
    .await?;
    let settings = organisation(&transaction, tenant).await?;
    transaction.commit().await?;
    Ok(Written {
        settings,
        signing_secret: Some(secret),
    })
}

/// Remove the organisation's own receiver, its secrets with it. The operator's, if any, is used from then on.
pub async fn remove_organisation(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let removed = transaction
        .execute(
            "DELETE FROM tenant_recording_delivery WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    if removed == 0 {
        return Err(Error::NotFound("recording receiver"));
    }
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "recording_delivery.removed",
        "organisation",
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// A receiver as a send uses it: opened, and checked again for where it may be reached.
#[derive(Clone)]
pub struct Receiver {
    pub url: String,
    pub source: Source,
    token: String,
    signing_secret: String,
}

impl Receiver {
    /// A receiver whose credentials were opened by the caller: how the CDR receivers, which keep their own
    /// tables, answer with the same type.
    pub(crate) fn opened(
        url: String,
        source: Source,
        token: String,
        signing_secret: String,
    ) -> Self {
        Self {
            url,
            source,
            token,
            signing_secret,
        }
    }

    /// The Bearer token, for the one header it goes in.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The signing secret, for [`sign`].
    pub fn signing_secret(&self) -> &str {
        &self.signing_secret
    }
}

impl std::fmt::Debug for Receiver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Receiver")
            .field("url", &self.url)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// Where the organisation's recorded calls are sent now, with the credentials opened: its own receiver when it
/// has one enabled and the operator lets it, otherwise the operator's, otherwise nowhere (`None`).
pub async fn resolve(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
    tenant: &TenantId,
) -> Result<Option<Receiver>> {
    let own = client
        .query_opt(
            "SELECT own.url, own.token, own.signing_secret
             FROM tenant_recording_delivery own
             JOIN deployment_recording_delivery policy ON policy.singleton
             WHERE own.tenant_id = $1::text::uuid AND own.enabled
               AND policy.organisations_may_set_their_own",
            &[&tenant.as_str()],
        )
        .await?;
    if let Some(row) = own {
        let (token, signing): (Vec<u8>, Vec<u8>) = (row.get(1), row.get(2));
        return Ok(Some(Receiver {
            url: row.get(0),
            source: Source::Organisation,
            token: open_value(key, TENANT_TABLE, TOKEN_COLUMN, tenant.as_str(), &token)?,
            signing_secret: open_value(
                key,
                TENANT_TABLE,
                SIGNING_COLUMN,
                tenant.as_str(),
                &signing,
            )?,
        }));
    }
    let deployment = client
        .query_one(
            "SELECT url, token, signing_secret FROM deployment_recording_delivery",
            &[],
        )
        .await?;
    let Some(url) = deployment.get::<_, Option<String>>(0) else {
        return Ok(None);
    };
    let (token, signing): (Vec<u8>, Vec<u8>) = (deployment.get(1), deployment.get(2));
    Ok(Some(Receiver {
        url,
        source: Source::Deployment,
        token: open_value(key, DEPLOYMENT_TABLE, TOKEN_COLUMN, DEPLOYMENT_ROW, &token)?,
        signing_secret: open_value(
            key,
            DEPLOYMENT_TABLE,
            SIGNING_COLUMN,
            DEPLOYMENT_ROW,
            &signing,
        )?,
    }))
}

/// The SQL condition, over a statement that binds the organisation's id as `$2`, text, that is true when the
/// organisation's recorded calls go somewhere: used where a call's record is written, so that a call is queued
/// for upload only when there is a receiver to send it to.
pub(crate) const HAS_A_RECEIVER: &str = "(
        EXISTS (SELECT 1 FROM tenant_recording_delivery own
                JOIN deployment_recording_delivery policy ON policy.singleton
                WHERE own.tenant_id = $2::text::uuid AND own.enabled
                  AND policy.organisations_may_set_their_own)
        OR EXISTS (SELECT 1 FROM deployment_recording_delivery WHERE url IS NOT NULL)
    )";

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "a3f1c5e7b9d2486a0c1e3f5a7b9d2c4e6f8a0b1c3d5e7f9a1b2c4d6e8f0a2b4c";

    /// The expected value comes from OpenSSL, which shares none of this code:
    ///
    /// ```text
    /// $ printf '%s' '1731240000.{"call_id":"x"}' | openssl dgst -sha256 -hmac '<SECRET>'
    /// SHA2-256(stdin)= 0b38b01cd6f8bf1f14d7fcb33960e2b3e34c504f71f5239da37c485d1ae4df6e
    /// ```
    #[test]
    fn the_signature_is_the_hex_hmac_sha256_of_the_timestamp_a_dot_and_the_body() {
        assert_eq!(
            sign(SECRET, "1731240000", br#"{"call_id":"x"}"#),
            "0b38b01cd6f8bf1f14d7fcb33960e2b3e34c504f71f5239da37c485d1ae4df6e"
        );
        // Positive control against a vacuous pass: each input moves the signature.
        assert_ne!(
            sign(SECRET, "1731240001", br#"{"call_id":"x"}"#),
            sign(SECRET, "1731240000", br#"{"call_id":"x"}"#)
        );
        assert_ne!(
            sign(SECRET, "1731240000", br#"{"call_id":"y"}"#),
            sign(SECRET, "1731240000", br#"{"call_id":"x"}"#)
        );
        assert_ne!(
            sign("another", "1731240000", br#"{"call_id":"x"}"#),
            sign(SECRET, "1731240000", br#"{"call_id":"x"}"#)
        );
    }

    #[test]
    fn a_generated_signing_secret_is_64_hex_characters_and_never_repeats() {
        let first = generate_signing_secret().expect("secret");
        let second = generate_signing_secret().expect("secret");
        assert_eq!(first.len(), 64);
        assert!(first.bytes().all(|byte| byte.is_ascii_hexdigit()));
        assert_ne!(first, second);
    }

    fn networks(entries: &[&str]) -> PrivateNetworks {
        PrivateNetworks::parse(entries).expect("networks")
    }

    #[test]
    fn https_is_accepted_anywhere_and_loopback_http_too() {
        let none = PrivateNetworks::none();
        for url in [
            "https://receiver.example.com/recordings",
            "https://203.0.113.7:8443/in?x=1",
            "http://127.0.0.1:8080/in",
            "http://[::1]:8080/in",
        ] {
            assert_eq!(check_url(url, &none).as_deref().ok(), Some(url), "{url}");
        }
    }

    #[test]
    fn plain_http_to_a_private_network_needs_the_operator_to_name_it_and_an_address_inside_it() {
        let named = networks(&["10.1.0.0/16"]);
        // Allowed: written out, inside the named network.
        assert!(check_url("http://10.1.2.3:9000/in", &named).is_ok());
        // The refusals, each beside the allowed one above.
        for (url, networks, why) in [
            (
                "http://10.1.2.3:9000/in",
                PrivateNetworks::none(),
                "no network named",
            ),
            (
                "http://10.2.2.3:9000/in",
                named.clone(),
                "outside the named network",
            ),
            (
                "http://receiver.test:9000/in",
                named.clone(),
                "a name, which may resolve elsewhere later",
            ),
            ("http://203.0.113.7/in", named.clone(), "a public address"),
        ] {
            let message = check_url(url, &networks).expect_err(why).to_string();
            assert!(message.contains("plain http://"), "{why}: {message}");
        }
    }

    #[test]
    fn an_address_that_is_not_a_receiver_is_refused_with_a_reason() {
        let none = PrivateNetworks::none();
        for url in [
            "",
            "ftp://receiver.example.com/in",
            "receiver.example.com/in",
            "https:///in",
            "https://user:secret@receiver.example.com/in",
            "https://receiver.example.com/in#fragment",
            "https://receiver.example.com/a b",
            "https://[::1/in",
        ] {
            assert!(check_url(url, &none).is_err(), "{url:?} was accepted");
        }
    }

    #[test]
    fn a_token_is_visible_ascii_because_it_travels_in_a_header() {
        assert_eq!(
            check_token("  abc.DEF-123_xyz ").as_deref().ok(),
            Some("abc.DEF-123_xyz")
        );
        for token in ["", "has space", "line\nbreak", "naïve"] {
            assert!(check_token(token).is_err(), "{token:?}");
        }
        assert!(check_token(&"x".repeat(MAX_TOKEN + 1)).is_err());
    }
}
