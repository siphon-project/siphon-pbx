//! The announcement endpoint the deployment's operator provides for every organisation.
//!
//! A deployment whose operator runs one announcement service for everybody sets it here, once, instead of in
//! each organisation. A remote announcement block in any organisation may then name it beside the
//! organisation's own endpoints: [`id`] is what the flow directory admits for every organisation, so the
//! validator, the simulator and the live executor all accept it, and [`crate::announcement_endpoints::for_call`]
//! falls back to `reach` for an id that is not one of the organisation's own. It is the counterpart of
//! [`crate::deployment_voice_bot`], and shaped like it.
//!
//! **It is not one of the organisation's endpoints, and nothing an organisation does can change it.** It is in
//! its own table (migration 91 says why), so no query that reads an organisation's endpoints can see it. An
//! organisation sees its id (a block has to name it), its name and whether it may add endpoints of its own,
//! never where it is or what it is signed with.
//!
//! **It always holds a signing secret.** It serves every organisation's calls, and the secret is what tells
//! this deployment's requests from a stranger's. It is made here when the operator supplies none, shown
//! **once**, and sealed under the master key to this table, this column and the row's own id. An operator who
//! manages its secrets elsewhere may supply one (at least [`MIN_SIGNING_SECRET`] visible characters); a
//! supplied secret is never echoed back.
//!
//! **Its context is told about the calling organisation.** Whatever the level, the details sent are those of
//! the organisation whose call is being served, which is built per call by the actor, never stored here.
//!
//! **The address is checked when it is saved** under the operator's `remote_announcements` policy
//! ([`crate::announcement_endpoints::check_destination`]), with the rule every request to it is held to
//! later, so an address the operator's own policy would refuse on every call is refused when it is typed.

use std::fmt;
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::model::Reference;
use tokio_postgres::{GenericClient, Row};

use crate::AnnouncementEndpointId;
use crate::announcement_endpoints::Reached;
use crate::audit::{self, Actor};
use crate::call_context::BotContext;
use crate::clean_name;
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::https::Destinations;
use crate::operators::SessionOperator;
use crate::recording_delivery;
use crate::references::users_of_in_any_organisation;
use crate::remote_audio::{self, SigningSecret};
use crate::seal::{self, Context, MasterKey, SealError};

/// Where the secret is sealed: the table and the column, with the row's id as the row.
const SEALED_TABLE: &str = "deployment_announcement_endpoint";
const SEALED_COLUMN: &str = "signing_secret";

/// The shortest signing secret an operator may supply, in characters. The one a recording receiver's is held to.
pub const MIN_SIGNING_SECRET: usize = crate::recording_delivery_apply::MIN_SIGNING_SECRET;

/// The endpoint as the operator reads it back: that it has a secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeploymentAnnouncementEndpoint {
    /// What a flow names it by.
    pub id: AnnouncementEndpointId,
    pub name: String,
    pub url: String,
    /// The host of `url`: where every organisation's calls ask for their audio, said as a fact.
    pub host: String,
    /// Always true: one is required to store it. Said anyway, so the console reads it the way it reads an
    /// organisation's endpoint.
    pub has_signing_secret: bool,
    /// How much of each call the endpoint is told: see [`crate::call_context`]. It serves every organisation,
    /// so `organisation` and `full` tell it the calling organisation's own details on each call.
    pub context: BotContext,
    /// What that setting sends, [`BotContext::sends`], so the console cannot show the setting without it.
    pub context_sends: &'static str,
    /// Whether organisations may add announcement endpoints of their own. Off, an organisation cannot add one
    /// or move one it has; the ones it already has keep working.
    pub organisations_may_add_endpoints: bool,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// The endpoint as an organisation sees it: what its flow has to name, what it is called and whether the
/// organisation may add endpoints of its own beside it.
///
/// **Nothing else, deliberately.** Where it is would tell one organisation where every organisation's
/// calls go, which is the operator's business; whether it has a secret is always yes and says nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProvidedAnnouncementEndpoint {
    pub id: AnnouncementEndpointId,
    pub name: String,
    /// Off: the organisation cannot add an endpoint of its own.
    pub organisations_may_add_endpoints: bool,
}

/// The endpoint as configured, in the console or by `announcement-endpoint apply`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeploymentAnnouncementEndpointSettings {
    pub name: String,
    pub url: String,
    /// Write-only, and optional. Left out (or blank), the first time one is made and shown once, and a change
    /// keeps the stored one. Supplied, it is used as it is (never echoed back) and a change to a stored one
    /// is audited as a rotation.
    #[serde(default)]
    pub signing_secret: Option<String>,
    /// How much of each call the endpoint is told. Absent keeps the stored setting, and is `full` the first
    /// time.
    #[serde(default)]
    pub context: Option<BotContext>,
    /// Whether organisations may add endpoints of their own. Absent keeps the stored value; the first time,
    /// absent is on.
    #[serde(default)]
    pub organisations_may_add_endpoints: Option<bool>,
}

/// Its `Debug` says nothing of the secret.
impl fmt::Debug for DeploymentAnnouncementEndpointSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("DeploymentAnnouncementEndpointSettings")
            .field("name", &self.name)
            .field("url", &self.url)
            .field(
                "signing_secret",
                &self.signing_secret.as_ref().map(|_| ".."),
            )
            .field("context", &self.context)
            .field(
                "organisations_may_add_endpoints",
                &self.organisations_may_add_endpoints,
            )
            .finish()
    }
}

/// A write's answer: the endpoint as stored, and the signing secret **once** when this write made one.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Written {
    #[serde(flatten)]
    pub endpoint: DeploymentAnnouncementEndpoint,
    /// Shown here and nowhere else, never again: present when this write (or a rotation) made the secret,
    /// absent (`null`) when it kept the stored one or used the one the operator supplied.
    pub signing_secret: Option<String>,
}

impl fmt::Debug for Written {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Written")
            .field("endpoint", &self.endpoint)
            .field(
                "signing_secret",
                &self.signing_secret.as_ref().map(|_| ".."),
            )
            .finish()
    }
}

/// Settings that passed every check. Its `Debug` shows nothing of the secret.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Checked {
    pub(crate) name: String,
    pub(crate) url: String,
    /// The operator's own secret, when it supplied one.
    pub(crate) signing_secret: Option<String>,
    /// `None` keeps the stored setting, which is `full` for an endpoint set for the first time.
    pub(crate) context: Option<BotContext>,
    /// `None` keeps what is stored, which is on for an endpoint set for the first time.
    pub(crate) organisations_may_add_endpoints: Option<bool>,
}

impl fmt::Debug for Checked {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Checked")
            .field("name", &self.name)
            .field("url", &self.url)
            .field(
                "signing_secret",
                &self.signing_secret.as_ref().map(|_| ".."),
            )
            .field("context", &self.context)
            .field(
                "organisations_may_add_endpoints",
                &self.organisations_may_add_endpoints,
            )
            .finish()
    }
}

/// One setting that was refused, by the field it is about.
#[derive(Debug)]
pub(crate) enum Field {
    Name,
    Url,
    SigningSecret,
}

/// A supplied signing secret, trimmed: `None` when it is blank, an error when it is too short or not visible
/// ASCII. The refusal never repeats the secret.
fn checked_signing_secret(given: Option<&str>) -> Result<Option<String>> {
    let Some(secret) = given.map(str::trim).filter(|secret| !secret.is_empty()) else {
        return Ok(None);
    };
    if secret.len() < MIN_SIGNING_SECRET
        || !secret.bytes().all(|byte| (0x21..=0x7e).contains(&byte))
    {
        return Err(Error::Invalid(format!(
            "the signing secret must be at least {MIN_SIGNING_SECRET} visible characters with no spaces; leave it out to have one made, or make one with `openssl rand -hex 32`"
        )));
    }
    Ok(Some(secret.to_owned()))
}

/// Check each setting, with the rules an organisation's endpoint is held to (a name, an https address with no
/// credential in it) and a supplied secret long and printable enough to be one.
///
/// Every refusal is gathered, each by its field, so `announcement-endpoint apply` can name all of them at once;
/// the console takes the first. One implementation for both, so the two cannot come to accept different
/// endpoints. Whether the address is one the operator's policy admits is [`crate::announcement_endpoints::check_destination`]'s,
/// which needs the network and so is asked separately.
pub(crate) fn check_each(
    settings: &DeploymentAnnouncementEndpointSettings,
) -> std::result::Result<Checked, Vec<(Field, Error)>> {
    let mut refused = Vec::new();
    let name = clean_name("announcement endpoint", &settings.name)
        .and_then(|name| {
            if name.chars().any(char::is_control) {
                Err(Error::Invalid(
                    "the announcement endpoint's name cannot hold control characters".to_owned(),
                ))
            } else {
                Ok(name)
            }
        })
        .map_err(|error| refused.push((Field::Name, error)))
        .ok();
    let url = remote_audio::check_url(&settings.url)
        .map(|_| settings.url.trim().to_owned())
        .map_err(|error| refused.push((Field::Url, Error::Invalid(error.to_string()))))
        .ok();
    let signing_secret = checked_signing_secret(settings.signing_secret.as_deref())
        .map_err(|error| refused.push((Field::SigningSecret, error)))
        .ok();
    match (name, url, signing_secret) {
        (Some(name), Some(url), Some(signing_secret)) if refused.is_empty() => Ok(Checked {
            name,
            url,
            signing_secret,
            context: settings.context,
            organisations_may_add_endpoints: settings.organisations_may_add_endpoints,
        }),
        _ => Err(refused),
    }
}

/// [`check_each`], answering with the first refusal: what the console shows.
pub(crate) fn check(settings: &DeploymentAnnouncementEndpointSettings) -> Result<Checked> {
    check_each(settings).map_err(|refused| {
        refused.into_iter().next().map_or_else(
            || Error::Invalid("the announcement endpoint was refused".to_owned()),
            |(_, error)| error,
        )
    })
}

const COLUMNS: &str =
    "id::text, name, url, context, organisations_may_add_endpoints, created_at, updated_at";

fn from_row(row: &Row) -> Result<DeploymentAnnouncementEndpoint> {
    let context = BotContext::from_stored(row.get(3))?;
    let url: String = row.get(2);
    Ok(DeploymentAnnouncementEndpoint {
        id: AnnouncementEndpointId::new(row.get::<_, String>(0)),
        name: row.get(1),
        // Stored and unparseable: shown as it stands rather than hiding a row nobody could then fix.
        host: remote_audio::check_url(&url)
            .ok()
            .and_then(|uri| uri.host().map(str::to_owned))
            .unwrap_or_else(|| url.clone()),
        url,
        has_signing_secret: true,
        context,
        context_sends: context.sends(),
        organisations_may_add_endpoints: row.get(4),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(5))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(6))?,
    })
}

pub(crate) async fn fetch(
    client: &impl GenericClient,
) -> Result<Option<DeploymentAnnouncementEndpoint>> {
    client
        .query_opt(
            &format!("SELECT {COLUMNS} FROM deployment_announcement_endpoint"),
            &[],
        )
        .await?
        .as_ref()
        .map(from_row)
        .transpose()
}

/// The endpoint, as the operator reads it, or `None` while none is set.
pub async fn get(database: &Database) -> Result<Option<DeploymentAnnouncementEndpoint>> {
    let connection = database.get().await?;
    fetch(&*connection).await
}

/// The endpoint, as an organisation sees it, or `None` while none is set.
pub async fn provided(database: &Database) -> Result<Option<ProvidedAnnouncementEndpoint>> {
    Ok(get(database)
        .await?
        .map(|endpoint| ProvidedAnnouncementEndpoint {
            id: endpoint.id,
            name: endpoint.name,
            organisations_may_add_endpoints: endpoint.organisations_may_add_endpoints,
        }))
}

/// The endpoint's id, for the flow directory every organisation's flows are validated, simulated and run
/// against: which endpoint exists, never where it is. `None` while none is set.
pub async fn id(
    database: &Database,
) -> Result<Option<siphon_pbx_flow::ids::AnnouncementEndpointId>> {
    let connection = database.get().await?;
    fetch_id(&*connection).await
}

/// [`id`], on a connection or inside a transaction.
pub(crate) async fn fetch_id(
    client: &impl GenericClient,
) -> Result<Option<siphon_pbx_flow::ids::AnnouncementEndpointId>> {
    Ok(client
        .query_opt("SELECT id::text FROM deployment_announcement_endpoint", &[])
        .await?
        .map(|row| siphon_pbx_flow::ids::AnnouncementEndpointId::new(row.get::<_, String>(0))))
}

/// Refuse, in `client`'s transaction, when the operator lets organisations use only its own endpoint. Held
/// there (`FOR SHARE`), so the operator cannot turn the setting off between this answer and the
/// organisation's endpoint being committed: the operator's write waits for it, and a create that starts after
/// it sees the new value.
pub(crate) async fn refuse_unless_organisations_may_add_endpoints(
    client: &impl GenericClient,
) -> Result<()> {
    let allowed = client
        .query_opt(
            "SELECT organisations_may_add_endpoints FROM deployment_announcement_endpoint FOR SHARE",
            &[],
        )
        .await?
        .is_none_or(|row| row.get::<_, bool>(0));
    if allowed {
        Ok(())
    } else {
        Err(Error::OrganisationEndpointsNotAllowed)
    }
}

/// The key the secret is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so the announcement endpoint's signing secret cannot be stored or read: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

fn seal_secret(key: &MasterKey, id: &str, secret: &str) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id),
        secret.as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

fn open_secret(key: &MasterKey, id: &str, sealed: &[u8]) -> Result<SigningSecret> {
    let opened = seal::open(key, &Context::new(SEALED_TABLE, SEALED_COLUMN, id), sealed).map_err(
        |error| Error::Corrupt {
            what: "announcement endpoint signing secret",
            reason: format!("it will not open: {error}"),
        },
    )?;
    String::from_utf8(opened)
        .map(SigningSecret::new)
        .map_err(|_| Error::Corrupt {
            what: "announcement endpoint signing secret",
            reason: "it is not text".to_owned(),
        })
}

/// Take the endpoint for writing, so the console and `announcement-endpoint apply` cannot write over each
/// other's change with a comparison made before it. Held to the end of the transaction; readers are not held
/// up.
pub(crate) async fn lock(client: &impl GenericClient) -> Result<()> {
    client
        .execute(
            "LOCK TABLE deployment_announcement_endpoint IN SHARE ROW EXCLUSIVE MODE",
            &[],
        )
        .await?;
    Ok(())
}

/// The stored signing secret, opened, or `None` while no endpoint is set. For `announcement-endpoint apply`,
/// which compares the secret it was given with the one stored so an unchanged one is not written again.
pub(crate) async fn stored_secret(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
) -> Result<Option<SigningSecret>> {
    let Some(row) = client
        .query_opt(
            "SELECT id::text, signing_secret FROM deployment_announcement_endpoint",
            &[],
        )
        .await?
    else {
        return Ok(None);
    };
    let id: String = row.get(0);
    let sealed: Vec<u8> = row.get(1);
    open_secret(sealing_key(key)?, &id, &sealed).map(Some)
}

/// Write `checked` in `client`'s transaction, which must already hold [`lock`]: the endpoint set for the first
/// time, which makes a signing secret when none was supplied, or changed, which keeps the stored secret when
/// none is supplied. Recorded in the machine's own audit log against the operator.
///
/// The answer carries a secret only when this write **made** one; a supplied secret is never handed back.
pub(crate) async fn store(
    client: &impl GenericClient,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    checked: &Checked,
) -> Result<Written> {
    let stored: Option<(String, bool)> = client
        .query_opt(
            "SELECT id::text, organisations_may_add_endpoints FROM deployment_announcement_endpoint",
            &[],
        )
        .await?
        .map(|row| (row.get(0), row.get(1)));
    // Whether organisations could add endpoints before this write: yes while there was none, as a new row
    // starts.
    let allowed_before = stored.as_ref().is_none_or(|(_, allowed)| *allowed);
    let mut shown = None;
    let rotated = stored.is_some() && checked.signing_secret.is_some();
    match stored {
        Some((id, _)) => {
            let sealed = checked
                .signing_secret
                .as_deref()
                .map(|secret| seal_secret(sealing_key(key)?, &id, secret))
                .transpose()?;
            client
                .execute(
                    "UPDATE deployment_announcement_endpoint SET name = $1, url = $2,
                         signing_secret = COALESCE($3::bytea, signing_secret),
                         context = COALESCE($4, context),
                         organisations_may_add_endpoints =
                             COALESCE($5::boolean, organisations_may_add_endpoints),
                         updated_at = now()",
                    &[
                        &checked.name,
                        &checked.url,
                        &sealed,
                        &checked.context.map(BotContext::as_str),
                        &checked.organisations_may_add_endpoints,
                    ],
                )
                .await?;
        }
        None => {
            let master = sealing_key(key)?;
            let secret = match &checked.signing_secret {
                Some(secret) => secret.clone(),
                None => {
                    let made = recording_delivery::generate_signing_secret()?;
                    shown = Some(made.clone());
                    made
                }
            };
            // The id comes first: the secret is sealed to the row it is stored in.
            let id: String = client
                .query_one("SELECT gen_random_uuid()::text", &[])
                .await?
                .get(0);
            let sealed = seal_secret(master, &id, &secret)?;
            client
                .execute(
                    "INSERT INTO deployment_announcement_endpoint
                         (id, name, url, signing_secret, context, organisations_may_add_endpoints)
                     VALUES ($1::text::uuid, $2, $3, $4, $5, $6)",
                    &[
                        &id,
                        &checked.name,
                        &checked.url,
                        &sealed,
                        &checked.context.unwrap_or(BotContext::Full).as_str(),
                        &checked.organisations_may_add_endpoints.unwrap_or(true),
                    ],
                )
                .await?;
        }
    }
    let endpoint = fetch(client)
        .await?
        .ok_or(Error::NotFound("deployment announcement endpoint"))?;
    audit::record(
        client,
        None,
        Actor::Operator(by),
        "deployment_announcement_endpoint.set",
        &endpoint.name,
    )
    .await?;
    if rotated {
        audit::record(
            client,
            None,
            Actor::Operator(by),
            "deployment_announcement_endpoint.rotate_signing_secret",
            &endpoint.name,
        )
        .await?;
    }
    // Its own entry: it decides whether organisations can add endpoints of their own, which is a different
    // thing from changing the endpoint.
    if endpoint.organisations_may_add_endpoints != allowed_before {
        audit::record(
            client,
            None,
            Actor::Operator(by),
            "deployment_announcement_endpoint.organisations_may_add_endpoints",
            if endpoint.organisations_may_add_endpoints {
                "on"
            } else {
                "off"
            },
        )
        .await?;
    }
    Ok(Written {
        endpoint,
        signing_secret: shown,
    })
}

/// Set the endpoint, or change it. Given no signing secret the first time, one is made and the answer carries
/// it once; a change keeps the stored one. The address is checked against the operator's `destinations` policy
/// first.
pub async fn set(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
    destinations: &Destinations,
    settings: &DeploymentAnnouncementEndpointSettings,
) -> Result<Written> {
    let checked = check(settings)?;
    crate::announcement_endpoints::check_destination(&checked.url, destinations).await?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock(&transaction).await?;
    // A supplied secret that is the one already stored is not a rotation: nothing is rewritten for it and no
    // rotation is recorded. Compared under the lock, against what is stored now.
    let mut checked = checked;
    if let Some(supplied) = &checked.signing_secret
        && stored_secret(&transaction, key)
            .await?
            .is_some_and(|stored| stored.expose() == supplied)
    {
        checked.signing_secret = None;
    }
    let written = store(&transaction, by, key, &checked).await?;
    transaction.commit().await?;
    Ok(written)
}

/// Make the signing secret anew and return it, **once**. The old one stops verifying at the receiver at once.
pub async fn rotate_signing_secret(
    database: &Database,
    by: &SessionOperator,
    key: Option<&MasterKey>,
) -> Result<Written> {
    let master = sealing_key(key)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock(&transaction).await?;
    let id: String = transaction
        .query_opt("SELECT id::text FROM deployment_announcement_endpoint", &[])
        .await?
        .ok_or(Error::NotFound("deployment announcement endpoint"))?
        .get(0);
    let secret = recording_delivery::generate_signing_secret()?;
    let sealed = seal_secret(master, &id, &secret)?;
    transaction
        .execute(
            "UPDATE deployment_announcement_endpoint SET signing_secret = $1::bytea, updated_at = now()",
            &[&sealed],
        )
        .await?;
    let endpoint = fetch(&transaction)
        .await?
        .ok_or(Error::NotFound("deployment announcement endpoint"))?;
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_announcement_endpoint.rotate_signing_secret",
        &endpoint.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(Written {
        endpoint,
        signing_secret: Some(secret),
    })
}

/// Remove the endpoint and its signing secret.
///
/// **Refused while any organisation's flow, draft or live version, names it** ([`Error::Conflict`] naming the
/// flows and their organisations): a block that asked a removed endpoint for audio would take its
/// `unavailable` port on every call, with nothing having said so. Detaching it is the authors' to do.
///
/// **Refused while organisations may not add endpoints of their own.** That setting is a column of this row,
/// so removing the endpoint would quietly turn it back on, which is exactly what the setting exists to stop
/// happening without anybody deciding it. Turning it on is that decision, and it is one step away.
pub async fn delete(database: &Database, by: &SessionOperator) -> Result<()> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock(&transaction).await?;
    let stored = transaction
        .query_opt(
            "SELECT id::text, organisations_may_add_endpoints FROM deployment_announcement_endpoint",
            &[],
        )
        .await?
        .ok_or(Error::NotFound("deployment announcement endpoint"))?;
    let id: String = stored.get(0);
    if !stored.get::<_, bool>(1) {
        return Err(Error::Conflict(
            "organisations may not add their own announcement endpoint, so this endpoint is the only one \
             any organisation uses: turn \u{201c}organisations may add their own announcement endpoint\u{201d} \
             on before removing it"
                .to_owned(),
        ));
    }
    crate::default_flow_template::refuse_while_named(&transaction, &id).await?;
    let users = users_of_in_any_organisation(
        &transaction,
        Reference::AnnouncementEndpoint(&siphon_pbx_flow::ids::AnnouncementEndpointId::from(
            id.as_str(),
        )),
    )
    .await?;
    if !users.is_empty() {
        return Err(Error::Conflict(format!(
            "the announcement endpoint the deployment provides is still used by {}",
            users.join(", ")
        )));
    }
    let name: String = transaction
        .query_one(
            "DELETE FROM deployment_announcement_endpoint RETURNING name",
            &[],
        )
        .await?
        .get(0);
    audit::record(
        &transaction,
        None,
        Actor::Operator(by),
        "deployment_announcement_endpoint.removed",
        &name,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// How the endpoint with this id is to be asked, with its signing secret opened, or `None` when the
/// deployment's endpoint is not this one. Asked by [`crate::announcement_endpoints::for_call`] once the
/// organisation turned out to have no endpoint of that id, so a block naming the operator's endpoint is
/// reached the way one naming the organisation's is.
pub(crate) async fn reach(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
    id: &AnnouncementEndpointId,
) -> Result<Option<Reached>> {
    let Some(row) = client
        .query_opt(
            "SELECT url, signing_secret, context FROM deployment_announcement_endpoint
             WHERE id = $1::text::uuid",
            &[&id.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let sealed: Vec<u8> = row.get(1);
    Ok(Some(Reached {
        url: row.get(0),
        signing_secret: Some(open_secret(sealing_key(key)?, id.as_str(), &sealed)?),
        context: BotContext::from_stored(row.get(2))?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    fn settings(url: &str, secret: Option<&str>) -> DeploymentAnnouncementEndpointSettings {
        DeploymentAnnouncementEndpointSettings {
            name: "Announcements".to_owned(),
            url: url.to_owned(),
            signing_secret: secret.map(str::to_owned),
            context: None,
            organisations_may_add_endpoints: None,
        }
    }

    fn invalid(result: Result<Checked>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_operators_endpoint_is_held_to_the_rules_an_organisations_endpoint_is() {
        for refused in [
            "http://audio.example.com/a",
            "https://user:secret@audio.example.com/a",
            "not a url",
        ] {
            let message = invalid(check(&settings(refused, None)));
            assert!(!message.contains("secret@"), "{message}");
        }
        let unnamed = invalid(check(&DeploymentAnnouncementEndpointSettings {
            name: "  ".to_owned(),
            ..settings("https://audio.example.com/a", None)
        }));
        assert!(unnamed.contains("needs a name"), "{unnamed}");
        let controlled = invalid(check(&DeploymentAnnouncementEndpointSettings {
            name: "a\u{7}b".to_owned(),
            ..settings("https://audio.example.com/a", None)
        }));
        assert!(controlled.contains("control characters"), "{controlled}");
        // The control: an https address with no secret, and one with a secret, both pass.
        let checked = check(&settings("https://audio.example.com/a", None)).expect("accepted");
        assert_eq!(checked.url, "https://audio.example.com/a");
        assert_eq!(checked.signing_secret, None);
        assert!(check(&settings("https://audio.example.com/a", Some(SECRET))).is_ok());
    }

    #[test]
    fn a_supplied_secret_under_the_minimum_is_refused_beside_one_at_it_and_is_never_repeated() {
        let short = "a".repeat(MIN_SIGNING_SECRET - 1);
        let message = invalid(check(&settings(
            "https://audio.example.com/a",
            Some(&short),
        )));
        assert!(message.contains("at least 32"), "{message}");
        assert!(!message.contains(&short), "the secret leaks into {message}");
        let spaced = format!("{SECRET} {SECRET}");
        assert!(
            check(&settings("https://audio.example.com/a", Some(&spaced))).is_err(),
            "a secret with a space in it is refused"
        );
        let exactly = "a".repeat(MIN_SIGNING_SECRET);
        let accepted = check(&settings("https://audio.example.com/a", Some(&exactly)))
            .expect("32 characters are enough");
        assert_eq!(accepted.signing_secret.as_deref(), Some(exactly.as_str()));
        // Trimmed, and blank is none.
        let padded = format!("  {SECRET}\n");
        assert_eq!(
            check(&settings("https://audio.example.com/a", Some(&padded)))
                .expect("accepted")
                .signing_secret
                .as_deref(),
            Some(SECRET)
        );
        assert_eq!(
            check(&settings("https://audio.example.com/a", Some("  ")))
                .expect("accepted")
                .signing_secret,
            None
        );
    }

    #[test]
    fn every_refusal_is_gathered_by_its_field() {
        let refused = check_each(&DeploymentAnnouncementEndpointSettings {
            name: " ".to_owned(),
            ..settings("http://audio.example.com/a", Some("short"))
        })
        .expect_err("three refusals");
        let fields: Vec<String> = refused
            .iter()
            .map(|(field, _)| format!("{field:?}"))
            .collect();
        assert_eq!(fields, ["Name", "Url", "SigningSecret"]);
    }

    #[test]
    fn debug_shows_nothing_of_a_secret() {
        let supplied = settings("https://audio.example.com/a", Some(SECRET));
        assert!(!format!("{supplied:?}").contains(SECRET));
        let checked = check(&supplied).expect("accepted");
        assert!(!format!("{checked:?}").contains(SECRET));
    }

    #[test]
    fn a_settings_body_takes_no_field_an_organisations_endpoint_does_not_have() {
        let base = r#""name":"Announcements","url":"https://audio.example.com/a""#;
        let read = |extra: &str| {
            serde_json::from_str::<DeploymentAnnouncementEndpointSettings>(&format!(
                "{{{base}{extra}}}"
            ))
        };
        assert!(read(r#","bearer_token":"x""#).is_err());
        assert!(read(r#","kind":"hosted""#).is_err());
        // The controls: the body without them, and the fields it does take.
        assert!(read("").is_ok());
        let full = read(
            r#","signing_secret":"0123456789abcdef0123456789abcdef","context":"organisation","organisations_may_add_endpoints":false"#,
        )
        .expect("read");
        assert_eq!(full.context, Some(BotContext::Organisation));
        assert_eq!(full.organisations_may_add_endpoints, Some(false));
    }

    #[test]
    fn left_out_context_and_switch_keep_what_is_stored() {
        let checked = check(&settings("https://audio.example.com/a", None)).expect("accepted");
        assert_eq!(checked.context, None);
        assert_eq!(checked.organisations_may_add_endpoints, None);
    }

    #[test]
    fn what_an_organisation_sees_is_the_id_the_name_and_whether_it_may_add_endpoints() {
        let json = serde_json::to_value(ProvidedAnnouncementEndpoint {
            id: AnnouncementEndpointId::new("00000000-0000-4000-8000-0000000000d1".to_owned()),
            name: "Announcements".to_owned(),
            organisations_may_add_endpoints: false,
        })
        .expect("serialize");
        let fields: Vec<&String> = json.as_object().expect("an object").keys().collect();
        assert_eq!(
            fields,
            vec!["id", "name", "organisations_may_add_endpoints"]
        );
    }

    #[test]
    fn the_operators_secret_is_sealed_to_its_own_row_and_opens_only_there() {
        let key = MasterKey::new([7u8; 32]);
        let id = "00000000-0000-4000-8000-0000000000d1";
        let other = "00000000-0000-4000-8000-0000000000d2";
        let sealed = seal_secret(&key, id, SECRET).expect("sealed");
        assert!(
            !sealed
                .windows(SECRET.len())
                .any(|window| window == SECRET.as_bytes())
        );
        let opened = open_secret(&key, id, &sealed).expect("opens in its own row");
        assert_eq!(opened.expose(), SECRET);
        assert!(
            open_secret(&key, other, &sealed).is_err(),
            "a sealed secret lifted into another row does not open"
        );
        // And not as an organisation's endpoint's, which is another table.
        let organisations = seal::seal(
            &key,
            &Context::new("announcement_endpoints", SEALED_COLUMN, id),
            SECRET.as_bytes(),
        )
        .expect("sealed");
        assert!(open_secret(&key, id, &organisations).is_err());
    }

    #[test]
    fn storing_needs_a_master_key_to_seal_the_secret_under() {
        assert!(matches!(sealing_key(None), Err(Error::Conflict(_))));
        assert!(sealing_key(Some(&MasterKey::new([1u8; 32]))).is_ok());
    }

    /// The JSON the routes emit for the operator's view and for what an organisation sees, pinned to
    /// `web/src/api/deployment-announcement-endpoint.fixture.json`: the console's tests read that same file,
    /// so its types are held to what these serialisers write. Regenerate with SIPHON_PBX_WRITE_FIXTURES=1.
    #[test]
    fn the_json_the_console_reads_is_pinned_to_a_fixture_the_server_wrote() {
        let created: jiff::Timestamp = "2026-01-02T03:04:05Z".parse().expect("timestamp");
        let id = "00000000-0000-4000-8000-0000000000d1";
        let view = |context: BotContext, organisations_may_add_endpoints: bool| {
            DeploymentAnnouncementEndpoint {
                id: AnnouncementEndpointId::new(id.to_owned()),
                name: "Announcements".to_owned(),
                url: "https://announcements.example.com/audio".to_owned(),
                host: "announcements.example.com".to_owned(),
                has_signing_secret: true,
                context,
                context_sends: context.sends(),
                organisations_may_add_endpoints,
                created_at: created,
                updated_at: created,
            }
        };
        let served = serde_json::json!({
            "view": view(BotContext::Organisation, true),
            "locked": view(BotContext::Full, false),
            "made": Written {
                endpoint: view(BotContext::Organisation, true),
                signing_secret: Some(
                    "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef".to_owned()
                ),
            },
            "kept": Written {
                endpoint: view(BotContext::Organisation, true),
                signing_secret: None,
            },
            "provided": ProvidedAnnouncementEndpoint {
                id: AnnouncementEndpointId::new(id.to_owned()),
                name: "Announcements".to_owned(),
                organisations_may_add_endpoints: false,
            },
        });
        let expected = format!("{}\n", serde_json::to_string_pretty(&served).expect("json"));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../web/src/api/deployment-announcement-endpoint.fixture.json");
        if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
            std::fs::write(&path, &expected).expect("write fixture");
        }
        let actual = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            actual == expected,
            "web/src/api/deployment-announcement-endpoint.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
        );
    }
}
