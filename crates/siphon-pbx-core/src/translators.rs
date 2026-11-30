//! The service that translates a call between its two parties, as it is configured.
//!
//! **What a translator is.** A WebSocket server the media engine dials with both parties of a connected
//! call, which hears each of them and speaks the other's words back in the other's language. This module
//! holds only the configuration: where the translator is, the secret it proves itself with, and the sample
//! rate it takes. **Nothing uses a translator yet.** No flow step starts one and no call path dials one, so
//! configuring a translator today translates nothing; it is the setting those later pieces will read, and it
//! is stored, checked, resolved ([`reach`]) and shown now so they have something real to read.
//!
//! **Endpoint kind only.** An organisation's translator is one somebody else runs, which holds its own
//! provider credentials. There is no hosted kind, and so none of [`crate::transcribers`]'s machinery for a
//! recogniser this deployment runs itself.
//!
//! **One per organisation, with no name.** For the reason [`crate::transcribers`] gives: a flow step will
//! name no translator, so which service does the work is the organisation's setting and a published flow
//! version holds no id to go stale when it is changed.
//!
//! **Two owners, and the organisation's comes first.** The operator may provide one for every organisation
//! ([`DeploymentTranslator`], in a table of its own for the reason migration 0055 gives for the voice bot).
//! [`reach`] answers with the organisation's own where it has one and may have one, else the operator's, else
//! nothing. While the operator turns `organisations_may_add_translators` off, the operator's translator is
//! the only one any organisation uses: an organisation cannot set one ([`Error::OrganisationTranslatorsNotAllowed`])
//! and a row it already has is ignored by [`reach`], not deleted, so turning the setting back on restores it.
//!
//! **The address is held to the transcriber's rule**, and with the same parser ([`Endpoint`]): both parties'
//! voices cross it, so it is TLS or a loopback address written out, and nothing else.
//!
//! **The secret is sealed and write-only.** It goes in sealed under the master key, bound to its table, its
//! column and its row, and never comes back out: the organisation sees `has_secret`. An organisation's may be
//! absent (a translator on loopback still being set up); the operator's never is, because it serves every
//! organisation's calls and a translator that could not prove itself could be impersonated by anyone who saw a
//! session token.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::operators::SessionOperator;
use crate::seal::{self, Context, MasterKey, SealError};
use crate::voice_bots::{BotSecret, Endpoint};
use crate::{TenantId, time};

/// The sample rates the media engine's split stream takes, in hertz.
pub const SAMPLE_RATES: [u32; 4] = [8_000, 16_000, 24_000, 48_000];

/// The rate a translator takes unless it says otherwise.
pub const DEFAULT_SAMPLE_RATE: u32 = 16_000;

/// The longest secret accepted, in characters.
const MAX_SECRET_CHARS: usize = 512;
/// The shortest secret accepted: it is the whole of what proves the translator is the one configured.
const MIN_SECRET_CHARS: usize = 16;

const ORGANISATION_TABLE: &str = "translators";
const DEPLOYMENT_TABLE: &str = "deployment_translator";
const SEALED_COLUMN: &str = "secret";

/// Whose translator a call reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ProvidedBy {
    /// The organisation's own.
    Organisation,
    /// The one the deployment's operator provides.
    Deployment,
}

impl ProvidedBy {
    /// How it is stored on a translation session.
    pub fn as_str(self) -> &'static str {
        match self {
            ProvidedBy::Organisation => "organisation",
            ProvidedBy::Deployment => "deployment",
        }
    }

    /// The reverse of [`Self::as_str`].
    pub fn parse(stored: &str) -> Option<Self> {
        match stored {
            "organisation" => Some(ProvidedBy::Organisation),
            "deployment" => Some(ProvidedBy::Deployment),
            _ => None,
        }
    }
}

/// Where a call's translator is, and how it is spoken to: what resolving the translator answers with.
///
/// The address only, never the secret: nothing on the path that decides which translator a call reaches
/// needs to open one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reach {
    /// Where the media engine dials it.
    pub endpoint: Endpoint,
    /// The sample rate it takes, in hertz: one of [`SAMPLE_RATES`].
    pub sample_rate: u32,
    /// Whose it is.
    pub provided_by: ProvidedBy,
}

/// What an organisation's administrator submits.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TranslatorSettings {
    /// Where the media engine dials the translator: `wss://`, or `ws://` to a loopback address.
    pub endpoint: String,
    /// Absent, or empty, keeps the secret already stored. There is no way to read one back.
    #[serde(default)]
    pub secret: Option<BotSecret>,
    /// One of [`SAMPLE_RATES`]. Absent keeps the stored rate, and is [`DEFAULT_SAMPLE_RATE`] the first time.
    #[serde(default)]
    pub sample_rate: Option<u32>,
}

/// The organisation's translator as it is read back: whether it has a secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Translator {
    pub endpoint: String,
    /// The host on its own: where both parties' voices go, said as a fact rather than as a setting.
    pub host: String,
    /// Whether the voices may cross this address: over TLS, or to a loopback address written out.
    pub protected: bool,
    /// Whether a secret is stored.
    pub has_secret: bool,
    pub sample_rate: u32,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// What the operator submits for the translator every organisation may use.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentTranslatorSettings {
    pub endpoint: String,
    /// Required the first time; on a change none (or an empty one) keeps the stored secret.
    #[serde(default)]
    pub secret: Option<BotSecret>,
    /// One of [`SAMPLE_RATES`]. Absent keeps the stored rate, and is [`DEFAULT_SAMPLE_RATE`] the first time.
    #[serde(default)]
    pub sample_rate: Option<u32>,
    /// Whether organisations may set a translator of their own. Absent keeps the stored setting, and is on
    /// the first time.
    #[serde(default)]
    pub organisations_may_add_translators: Option<bool>,
}

/// The operator's translator as the operator reads it back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeploymentTranslator {
    pub endpoint: String,
    /// The host on its own: where every organisation's calls' voices go.
    pub host: String,
    pub protected: bool,
    /// Always true: one is required to store it. Said anyway, so the console reads it as it reads an
    /// organisation's.
    pub has_secret: bool,
    pub sample_rate: u32,
    pub organisations_may_add_translators: bool,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// The operator's translator as an organisation sees it.
///
/// **Only whether organisations may add their own**, deliberately: where it is would tell one organisation
/// where every organisation's voices go, which is the operator's business.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvidedTranslator {
    pub organisations_may_add_translators: bool,
}

fn refused(reason: &str) -> Error {
    Error::Invalid(format!("the translator's address {reason}"))
}

/// The key a secret is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so a translator's secret cannot be stored: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

fn seal_secret(
    key: &MasterKey,
    table: &'static str,
    row: &str,
    secret: &BotSecret,
) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(table, SEALED_COLUMN, row),
        secret.expose().as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

/// A secret as submitted; none if empty. No message ever names it.
fn checked_secret(secret: Option<&BotSecret>) -> Result<Option<BotSecret>> {
    let Some(trimmed) = secret
        .map(|secret| secret.expose().trim())
        .filter(|trimmed| !trimmed.is_empty())
    else {
        return Ok(None);
    };
    let characters = trimmed.chars().count();
    if characters < MIN_SECRET_CHARS {
        return Err(Error::Invalid(format!(
            "the translator's secret needs at least {MIN_SECRET_CHARS} characters: it is the whole of what proves it is the translator that was configured"
        )));
    }
    if characters > MAX_SECRET_CHARS {
        return Err(Error::Invalid(format!(
            "the translator's secret is longer than {MAX_SECRET_CHARS} characters"
        )));
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Error::Invalid(
            "the translator's secret cannot hold spaces, line breaks or characters outside printable ASCII; check what was pasted"
                .to_owned(),
        ));
    }
    Ok(Some(BotSecret::new(trimmed)))
}

/// The address submitted, held to the rule that both parties' voices may cross TLS or loopback and nothing
/// else.
fn checked_endpoint(endpoint: &str) -> Result<Endpoint> {
    let endpoint = Endpoint::parse(endpoint)?;
    if !endpoint.is_protected() {
        return Err(refused(&format!(
            "is plain ws:// to a host that is not loopback ({}), so both parties' voices would cross the network in clear text: serve the translator over wss://, or run it beside the PBX and reach it over loopback",
            endpoint.host()
        )));
    }
    Ok(endpoint)
}

/// A sample rate submitted, or why it is not one the engine takes.
fn checked_sample_rate(sample_rate: Option<u32>) -> Result<Option<i32>> {
    let Some(rate) = sample_rate else {
        return Ok(None);
    };
    if !SAMPLE_RATES.contains(&rate) {
        let allowed = SAMPLE_RATES.map(|rate| rate.to_string()).join(", ");
        return Err(Error::Invalid(format!(
            "a translator's sample rate is one of {allowed} hertz, not {rate}"
        )));
    }
    i32::try_from(rate)
        .map(Some)
        .map_err(|_| Error::Invalid("the sample rate is out of range".to_owned()))
}

/// A stored sample rate, which the table keeps to [`SAMPLE_RATES`].
fn stored_sample_rate(stored: i32) -> Result<u32> {
    u32::try_from(stored)
        .ok()
        .filter(|rate| SAMPLE_RATES.contains(rate))
        .ok_or_else(|| Error::Corrupt {
            what: "translator",
            reason: format!("{stored} is not a sample rate the engine takes"),
        })
}

/// A stored address, which only this module writes and so which parses.
fn stored_endpoint(stored: &str) -> Result<Endpoint> {
    Endpoint::parse(stored).map_err(|error| Error::Corrupt {
        what: "translator",
        reason: error.to_string(),
    })
}

const COLUMNS: &str = "endpoint, secret IS NOT NULL, sample_rate, created_at, updated_at";

fn from_row(row: &Row) -> Result<Translator> {
    let endpoint = stored_endpoint(row.get(0))?;
    Ok(Translator {
        endpoint: endpoint.as_str().to_owned(),
        host: endpoint.host().to_owned(),
        protected: endpoint.is_protected(),
        has_secret: row.get(1),
        sample_rate: stored_sample_rate(row.get(2))?,
        created_at: time::timestamp(row.get::<_, SystemTime>(3))?,
        updated_at: time::timestamp(row.get::<_, SystemTime>(4))?,
    })
}

/// The organisation's own translator, or `None` where it has set none, which is the ordinary state.
///
/// This is the organisation's row whether or not [`reach`] would use it: an organisation the operator has
/// since limited to the operator's translator still reads (and can remove) the one it has.
pub async fn get(database: &Database, tenant: &TenantId) -> Result<Option<Translator>> {
    let connection = database.get().await?;
    connection
        .query_opt(
            &format!("SELECT {COLUMNS} FROM translators WHERE tenant_id = $1::text::uuid"),
            &[&tenant.as_str()],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

/// Refuse, in `client`'s transaction, when the operator lets organisations use only its own translator. Held
/// there (`FOR SHARE`), so the operator cannot turn the setting off between this answer and the
/// organisation's translator being committed.
async fn refuse_unless_organisations_may_add_translators(
    client: &impl GenericClient,
) -> Result<()> {
    let allowed = client
        .query_opt(
            "SELECT organisations_may_add_translators FROM deployment_translator FOR SHARE",
            &[],
        )
        .await?
        .is_none_or(|row| row.get::<_, bool>(0));
    if allowed {
        Ok(())
    } else {
        Err(Error::OrganisationTranslatorsNotAllowed)
    }
}

/// Set the organisation's translator, or change the one it has.
///
/// Sent without a secret, or with an empty one, it keeps the secret already stored, so an administrator may
/// correct an address without retyping a credential they cannot read back. Refused with
/// [`Error::OrganisationTranslatorsNotAllowed`] while the operator lets organisations use only its own.
pub async fn set(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    settings: &TranslatorSettings,
) -> Result<Translator> {
    let endpoint = checked_endpoint(&settings.endpoint)?;
    let secret = checked_secret(settings.secret.as_ref())?;
    let sample_rate = checked_sample_rate(settings.sample_rate)?;
    let sealed = secret
        .as_ref()
        .map(|secret| {
            seal_secret(
                sealing_key(key)?,
                ORGANISATION_TABLE,
                tenant.as_str(),
                secret,
            )
        })
        .transpose()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    refuse_unless_organisations_may_add_translators(&transaction).await?;
    // Locked, so an administrator storing a secret while an operator's change is in flight cannot slip it
    // through between the check below and the write.
    let stored = transaction
        .query_opt(
            "SELECT secret IS NOT NULL FROM translators WHERE tenant_id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?;
    let existed = stored.is_some();
    // An operator acting as the organisation may not change a translator that holds a secret: the address is
    // where that secret is sent next, so moving it while keeping the secret would hand it to a host the
    // operator chose.
    by.may_change_what_holds_a_secret(
        "the translator",
        stored.as_ref().is_some_and(|row| row.get(0)),
    )?;
    transaction
        .execute(
            "INSERT INTO translators (tenant_id, endpoint, secret, sample_rate)
             VALUES ($1::text::uuid, $2, $3::bytea, COALESCE($4::integer, 16000))
             ON CONFLICT (tenant_id) DO UPDATE SET
                 endpoint = excluded.endpoint,
                 secret = COALESCE($3::bytea, translators.secret),
                 sample_rate = COALESCE($4::integer, translators.sample_rate),
                 updated_at = now()",
            &[&tenant.as_str(), &endpoint.as_str(), &sealed, &sample_rate],
        )
        .await?;
    let translator = transaction
        .query_one(
            &format!("SELECT {COLUMNS} FROM translators WHERE tenant_id = $1::text::uuid"),
            &[&tenant.as_str()],
        )
        .await
        .map_err(Error::from)
        .and_then(|row| from_row(&row))?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        if existed {
            "translator.changed"
        } else {
            "translator.configured"
        },
        // The host, never the secret and never the path, which can carry a token somebody put there.
        &translator.host,
    )
    .await?;
    transaction.commit().await?;
    tracing::info!(
        organisation = %tenant,
        host = translator.host,
        protected = translator.protected,
        has_secret = translator.has_secret,
        sample_rate = translator.sample_rate,
        "the organisation's translator was set"
    );
    Ok(translator)
}

/// Remove the organisation's own translator. Never refused on account of the operator's setting: an
/// organisation limited to the operator's translator can still clear the one it had.
pub async fn remove(database: &Database, by: Actor<'_>, tenant: &TenantId) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let removed = transaction
        .execute(
            "DELETE FROM translators WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?;
    if removed == 0 {
        return Err(Error::NotFound("translator"));
    }
    audit::record(&transaction, Some(tenant), by, "translator.removed", "").await?;
    transaction.commit().await?;
    tracing::info!(organisation = %tenant, "the organisation's translator was removed");
    Ok(())
}

/// The translator a call of `tenant`'s reaches: its own where it has one and may have one, else the
/// operator's, else `None`.
///
/// **One query**, because this is on the path of a call and the two halves must come from one moment. The
/// organisation's row is ignored (not deleted) while the operator has turned
/// `organisations_may_add_translators` off, and counts again when it is turned back on. `None` is the
/// ordinary state of an organisation on a deployment with no translator.
pub async fn reach(database: &Database, tenant: &TenantId) -> Result<Option<Reach>> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "SELECT own.endpoint, own.sample_rate,
                    provided.endpoint, provided.sample_rate, provided.organisations_may_add_translators
             FROM (SELECT 1) AS one
             LEFT JOIN translators AS own ON own.tenant_id = $1::text::uuid
             LEFT JOIN deployment_translator AS provided ON true",
            &[&tenant.as_str()],
        )
        .await?;
    let own: Option<(String, i32)> = row
        .get::<_, Option<String>>(0)
        .zip(row.get::<_, Option<i32>>(1));
    let provided: Option<(String, i32, bool)> = row
        .get::<_, Option<String>>(2)
        .zip(row.get::<_, Option<i32>>(3))
        .zip(row.get::<_, Option<bool>>(4))
        .map(|((endpoint, rate), may_add)| (endpoint, rate, may_add));
    // With no operator's translator there is nobody to limit the organisation.
    let may_use_own = provided.as_ref().is_none_or(|(_, _, may_add)| *may_add);
    if let Some((endpoint, rate)) = own.filter(|_| may_use_own) {
        return Ok(Some(Reach {
            endpoint: stored_endpoint(&endpoint)?,
            sample_rate: stored_sample_rate(rate)?,
            provided_by: ProvidedBy::Organisation,
        }));
    }
    provided
        .map(|(endpoint, rate, _)| {
            Ok(Reach {
                endpoint: stored_endpoint(&endpoint)?,
                sample_rate: stored_sample_rate(rate)?,
                provided_by: ProvidedBy::Deployment,
            })
        })
        .transpose()
}

/// The secret a translator of `provided_by`'s kind proves itself with for `tenant`'s calls, opened.
///
/// `None` where there is nothing to check a credential against: the organisation has no translator of its
/// own, or it has one with no secret stored (which authenticates nothing and is refused rather than
/// treated as open), or there is no operator's translator. The routes that call this answer all of those
/// the way they answer a wrong secret, so a service learns nothing about what exists.
pub async fn authentication(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    provided_by: ProvidedBy,
) -> Result<Option<BotSecret>> {
    let connection = database.get().await?;
    let (sealed, table, row_id) = match provided_by {
        ProvidedBy::Organisation => {
            let Some(row) = connection
                .query_opt(
                    "SELECT secret FROM translators WHERE tenant_id = $1::text::uuid",
                    &[&tenant.as_str()],
                )
                .await?
            else {
                return Ok(None);
            };
            (
                row.get::<_, Option<Vec<u8>>>(0),
                ORGANISATION_TABLE,
                tenant.as_str().to_owned(),
            )
        }
        ProvidedBy::Deployment => {
            let Some(row) = connection
                .query_opt("SELECT secret, id::text FROM deployment_translator", &[])
                .await?
            else {
                return Ok(None);
            };
            (
                row.get::<_, Option<Vec<u8>>>(0),
                DEPLOYMENT_TABLE,
                row.get::<_, String>(1),
            )
        }
    };
    let Some(sealed) = sealed else {
        return Ok(None);
    };
    let opened = seal::open(
        sealing_key(key)?,
        &Context::new(table, SEALED_COLUMN, &row_id),
        &sealed,
    )
    .map_err(|error| Error::Corrupt {
        what: "translator secret",
        reason: format!("it will not open: {error}"),
    })?;
    Ok(Some(BotSecret::new(String::from_utf8(opened).map_err(
        |_| Error::Corrupt {
            what: "translator secret",
            reason: "it is not text".to_owned(),
        },
    )?)))
}

// ── the translator the operator provides ─────────────────────────────────────────────────────────────

const DEPLOYMENT_COLUMNS: &str =
    "endpoint, sample_rate, organisations_may_add_translators, created_at, updated_at";

fn deployment_from_row(row: &Row) -> Result<DeploymentTranslator> {
    let endpoint = stored_endpoint(row.get(0))?;
    Ok(DeploymentTranslator {
        endpoint: endpoint.as_str().to_owned(),
        host: endpoint.host().to_owned(),
        protected: endpoint.is_protected(),
        has_secret: true,
        sample_rate: stored_sample_rate(row.get(1))?,
        organisations_may_add_translators: row.get(2),
        created_at: time::timestamp(row.get::<_, SystemTime>(3))?,
        updated_at: time::timestamp(row.get::<_, SystemTime>(4))?,
    })
}

async fn fetch_deployment(client: &impl GenericClient) -> Result<Option<DeploymentTranslator>> {
    client
        .query_opt(
            &format!("SELECT {DEPLOYMENT_COLUMNS} FROM deployment_translator"),
            &[],
        )
        .await?
        .as_ref()
        .map(deployment_from_row)
        .transpose()
}

/// The operator's translator, as the operator reads it, or `None` while none is set.
pub async fn get_deployment(database: &Database) -> Result<Option<DeploymentTranslator>> {
    let connection = database.get().await?;
    fetch_deployment(&*connection).await
}

/// The operator's translator as an organisation sees it, or `None` while none is set.
pub async fn provided(database: &Database) -> Result<Option<ProvidedTranslator>> {
    Ok(get_deployment(database)
        .await?
        .map(|translator| ProvidedTranslator {
            organisations_may_add_translators: translator.organisations_may_add_translators,
        }))
}

/// Set the translator the deployment provides, or change it. The first time it needs a secret; sent without
/// one afterwards, or with an empty one, it keeps the secret it has. Recorded in the machine's own audit log
/// against the operator.
pub async fn set_deployment(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    settings: &DeploymentTranslatorSettings,
) -> Result<DeploymentTranslator> {
    let endpoint = checked_endpoint(&settings.endpoint)?;
    let secret = checked_secret(settings.secret.as_ref())?;
    let sample_rate = checked_sample_rate(settings.sample_rate)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Taken for writing, so two changes cannot write over each other with a comparison made before it.
    transaction
        .execute(
            "LOCK TABLE deployment_translator IN SHARE ROW EXCLUSIVE MODE",
            &[],
        )
        .await?;
    let stored = transaction
        .query_opt(
            "SELECT id::text, organisations_may_add_translators FROM deployment_translator",
            &[],
        )
        .await?
        .map(|row| (row.get::<_, String>(0), row.get::<_, bool>(1)));
    // What the setting was before this write: on while there was no translator, as a new row starts.
    let allowed_before = stored.as_ref().is_none_or(|(_, allowed)| *allowed);
    match stored {
        Some((id, _)) => {
            let sealed = secret
                .as_ref()
                .map(|secret| seal_secret(sealing_key(key)?, DEPLOYMENT_TABLE, &id, secret))
                .transpose()?;
            transaction
                .execute(
                    "UPDATE deployment_translator SET endpoint = $1,
                         secret = COALESCE($2::bytea, secret),
                         sample_rate = COALESCE($3::integer, sample_rate),
                         organisations_may_add_translators =
                             COALESCE($4::boolean, organisations_may_add_translators),
                         updated_at = now()",
                    &[
                        &endpoint.as_str(),
                        &sealed,
                        &sample_rate,
                        &settings.organisations_may_add_translators,
                    ],
                )
                .await?;
        }
        None => {
            let Some(secret) = &secret else {
                return Err(Error::Invalid(
                    "the translator every organisation may reach needs a secret: it is the whole of what proves it is the translator that was configured, on every organisation's calls".to_owned(),
                ));
            };
            // The id comes first: the secret is sealed to the row it is stored in.
            let id: String = transaction
                .query_one("SELECT gen_random_uuid()::text", &[])
                .await?
                .get(0);
            let sealed = seal_secret(sealing_key(key)?, DEPLOYMENT_TABLE, &id, secret)?;
            transaction
                .execute(
                    "INSERT INTO deployment_translator
                         (id, endpoint, secret, sample_rate, organisations_may_add_translators)
                     VALUES ($1::text::uuid, $2, $3, COALESCE($4::integer, 16000),
                             COALESCE($5::boolean, true))",
                    &[
                        &id,
                        &endpoint.as_str(),
                        &sealed,
                        &sample_rate,
                        &settings.organisations_may_add_translators,
                    ],
                )
                .await?;
        }
    }
    let translator = fetch_deployment(&transaction)
        .await?
        .ok_or(Error::NotFound("deployment translator"))?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_translator.set",
        &translator.host,
    )
    .await?;
    // Its own entry: it decides which translator every organisation's calls reach.
    if translator.organisations_may_add_translators != allowed_before {
        audit::record(
            &transaction,
            None,
            Actor::Operator(by),
            "deployment_translator.organisations_may_add_translators",
            if translator.organisations_may_add_translators {
                "on"
            } else {
                "off"
            },
        )
        .await?;
    }
    transaction.commit().await?;
    Ok(translator)
}

/// Remove the operator's translator and its secret.
///
/// **Refused while organisations may not add translators of their own.** That setting is a column of this row,
/// so removing it would quietly turn it back on and move every organisation to translators of its own, which
/// is what the setting exists to stop happening without anybody deciding it. Turning it on is that decision,
/// and it is one step away.
pub async fn delete_deployment(database: &Database, by: &SessionOperator) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute(
            "LOCK TABLE deployment_translator IN SHARE ROW EXCLUSIVE MODE",
            &[],
        )
        .await?;
    let locked = transaction
        .query_opt(
            "SELECT 1 FROM deployment_translator WHERE NOT organisations_may_add_translators",
            &[],
        )
        .await?
        .is_some();
    if locked {
        return Err(Error::Conflict(
            "organisations may not add their own translator, so this translator is the only one any organisation uses: turn \u{201c}organisations may add their own translator\u{201d} on before removing it"
                .to_owned(),
        ));
    }
    let host: String = transaction
        .query_opt("DELETE FROM deployment_translator RETURNING endpoint", &[])
        .await?
        .ok_or(Error::NotFound("deployment translator"))
        .and_then(|row| stored_endpoint(row.get(0)))?
        .host()
        .to_owned();
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_translator.removed",
        &host,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_sample_rate_the_engine_takes_is_accepted_and_the_default_is_one_of_them() {
        assert!(SAMPLE_RATES.contains(&DEFAULT_SAMPLE_RATE));
        for rate in SAMPLE_RATES {
            assert_eq!(
                checked_sample_rate(Some(rate)).expect("accepted"),
                Some(i32::try_from(rate).expect("fits"))
            );
        }
        assert_eq!(checked_sample_rate(None).expect("absent"), None);
    }

    #[test]
    fn a_sample_rate_the_engine_does_not_take_is_refused_naming_the_allowed_ones() {
        for rate in [0, 1, 11_025, 12_000, 44_100, 96_000] {
            match checked_sample_rate(Some(rate)) {
                Err(Error::Invalid(message)) => {
                    assert!(message.contains("8000, 16000, 24000, 48000"), "{message}");
                }
                other => panic!("{rate} should be refused, got {other:?}"),
            }
        }
    }

    #[test]
    fn an_address_is_protected_when_it_is_tls_or_loopback_and_refused_otherwise() {
        for accepted in [
            "wss://translate.example.com/calls",
            "ws://127.0.0.1:9100/calls",
            "ws://[::1]:9100/calls",
        ] {
            assert!(checked_endpoint(accepted).is_ok(), "{accepted}");
        }
        for rejected in [
            "ws://translate.example.com/calls",
            "ws://localhost:9100/calls",
            "https://translate.example.com/calls",
            "translate.example.com",
            "wss://user:pass@translate.example.com/calls",
            "wss://translate.example.com/calls?key=1",
        ] {
            assert!(checked_endpoint(rejected).is_err(), "{rejected}");
        }
    }

    #[test]
    fn a_secret_is_kept_when_empty_and_checked_when_given() {
        assert_eq!(checked_secret(None).expect("absent"), None);
        assert_eq!(
            checked_secret(Some(&BotSecret::new("   "))).expect("blank"),
            None
        );
        let good = checked_secret(Some(&BotSecret::new("  a-secret-long-enough  ")))
            .expect("accepted")
            .expect("given");
        assert!(good.matches("a-secret-long-enough"));
        for bad in [
            "short",
            "has a space inside it, long enough",
            "line\nbreak-in-a-long-secret",
        ] {
            assert!(
                checked_secret(Some(&BotSecret::new(bad))).is_err(),
                "{bad:?}"
            );
        }
        assert!(checked_secret(Some(&BotSecret::new("x".repeat(MAX_SECRET_CHARS + 1)))).is_err());
        assert!(checked_secret(Some(&BotSecret::new("x".repeat(MAX_SECRET_CHARS)))).is_ok());
    }
}
