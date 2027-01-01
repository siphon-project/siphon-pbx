//! An organisation's announcement endpoints: the HTTPS addresses a remote announcement asks, per call, for
//! the audio to play.
//!
//! An endpoint is the organisation's own resource, as a voice bot is: it has a name an author picks it out
//! by, an address, a signing secret its requests are signed with, and a `context` that says how much of the call it is told. A
//! flow names one by [`crate::AnnouncementEndpointId`], never by its name, so renaming one leaves every
//! published flow version pointing at the same endpoint.
//!
//! Two rules about the credential, enforced rather than advised, and the ones a voice bot's secret keeps:
//!
//!   * the signing secret is made here and comes back **once**, in the answer to the create or the rotation
//!     that made it, and never again: the JSON says only `has_signing_secret`. It is sealed under the master
//!     key with the table, the column and **the endpoint's own row** bound to it, so a sealed value lifted
//!     into another endpoint's row does not open there either, and a deployment with no master key refuses
//!     to make one rather than keeping it in the clear. An endpoint without one (it predates signing) is not
//!     called until one is rotated for it: a request is never sent unsigned;
//!   * the address is https with no user name or password ([`crate::remote_audio::check_url`]). Whether it
//!     may reach a private network is the operator's setting, not the organisation's: it is decided on every
//!     request by [`crate::https::Destinations`], never here.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::model::Reference;
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::call_context::{BotContext, CONTEXT_VERSION, CallContext, OrganisationContext};
use crate::config::environment;
use crate::db::Database;
use crate::deployment_announcement_endpoint;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::https::Destinations;
use crate::recording_delivery;
use crate::references::ensure_unused;
pub use crate::remote_audio::SigningSecret;
use crate::remote_audio::{self, AnnouncementRequest, RemoteAudioError};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::{AnnouncementEndpointId, TenantId, clean_name, is_uuid};

/// Where the secret is sealed: the table and column, with the endpoint's own row.
const SEALED_TABLE: &str = "announcement_endpoints";
const SEALED_COLUMN: &str = "signing_secret";

/// One of the organisation's endpoints as read back: whether it has a signing secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AnnouncementEndpoint {
    pub id: AnnouncementEndpointId,
    /// What an author picks it out by. Unique within the organisation, and never what a flow stores.
    pub name: String,
    pub url: String,
    /// Whether requests can be signed. An endpoint that predates signing has none and is not called until one
    /// is rotated for it.
    pub has_signing_secret: bool,
    /// How much of each call the endpoint is told: see [`crate::call_context`].
    pub context: BotContext,
    /// What that setting sends, [`BotContext::sends`], so the console cannot show the setting without it.
    pub context_sends: &'static str,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// An endpoint with the signing secret that was just made for it: **shown here and nowhere else**.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WithSigningSecret {
    #[serde(flatten)]
    pub endpoint: AnnouncementEndpoint,
    /// The secret the endpoint's requests are signed with. Present on creation and on rotation only.
    pub signing_secret: String,
}

/// An endpoint as configured. The signing secret is not a setting: it is made here and returned once.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnouncementEndpointSettings {
    pub name: String,
    pub url: String,
    /// How much of each call the endpoint is told. Absent means `full` for a new endpoint, and the stored
    /// setting for a change.
    #[serde(default)]
    pub context: Option<BotContext>,
}

/// Settings that passed every check.
#[derive(Debug)]
struct Checked {
    name: String,
    url: String,
}

/// The columns [`from_row`] reads, in its order.
const COLUMNS: &str =
    "id::text, name, url, signing_secret IS NOT NULL, context, created_at, updated_at";

fn from_row(row: &Row) -> Result<AnnouncementEndpoint> {
    let context = BotContext::from_stored(row.get(4))?;
    Ok(AnnouncementEndpoint {
        id: AnnouncementEndpointId::new(row.get::<_, String>(0)),
        name: row.get(1),
        url: row.get(2),
        has_signing_secret: row.get(3),
        context,
        context_sends: context.sends(),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(5))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(6))?,
    })
}

/// An endpoint's id as it arrives from a URL: anything but a UUID names no endpoint of anybody's.
fn check_id(id: &AnnouncementEndpointId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("announcement endpoint"))
    }
}

fn name_taken(name: &str) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let name = name.to_owned();
    conflict_on_duplicate(move || {
        format!("an announcement endpoint named \u{201c}{name}\u{201d} already exists")
    })
}

/// The key the secret is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so an announcement endpoint's signing secret cannot be made: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

/// Seal an endpoint's signing secret to the row it is stored in.
fn seal_secret(key: &MasterKey, id: &AnnouncementEndpointId, secret: &str) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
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

fn checked(settings: &AnnouncementEndpointSettings) -> Result<Checked> {
    let name = clean_name("announcement endpoint", &settings.name)?;
    remote_audio::check_url(&settings.url).map_err(|error| Error::Invalid(error.to_string()))?;
    Ok(Checked {
        name,
        url: settings.url.trim().to_owned(),
    })
}

/// Refuse an address the operator's `destinations` policy would refuse a request to: resolve its host and
/// require that **every** address it resolves to is admitted. Applied when an endpoint is saved, organisation's
/// or operator's, with the rule ([`crate::https::check_destination`]) every request to it is held to later, so
/// an address that could never be reached is refused when it is typed rather than on every call. A name that
/// does not resolve is refused too.
///
/// The address is checked as [`remote_audio::check_url`] reads it, so a malformed one is refused before
/// anything is resolved. The refusal names the host, never the whole address.
pub async fn check_destination(url: &str, destinations: &Destinations) -> Result<()> {
    let uri = remote_audio::check_url(url).map_err(|error| Error::Invalid(error.to_string()))?;
    let Some(host) = uri.host() else {
        return Err(Error::Invalid("the URL names no host".to_owned()));
    };
    let port = uri.port_u16().unwrap_or(443);
    crate::https::check_destination(host, port, destinations)
        .await
        .map_err(|error| Error::Invalid(error.to_string()))
}

/// The organisation's endpoints, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<AnnouncementEndpoint>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM announcement_endpoints
                 WHERE tenant_id = $1::text::uuid ORDER BY name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// One of the organisation's endpoints.
pub async fn get(
    database: &Database,
    tenant: &TenantId,
    id: &AnnouncementEndpointId,
) -> Result<AnnouncementEndpoint> {
    check_id(id)?;
    let connection = database.get().await?;
    fetch(&*connection, tenant, id).await
}

async fn fetch(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &AnnouncementEndpointId,
) -> Result<AnnouncementEndpoint> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM announcement_endpoints
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("announcement endpoint"))?;
    from_row(&row)
}

/// Add an endpoint and make its signing secret, which the answer carries **once**. It needs the master key to
/// seal the secret under.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    settings: &AnnouncementEndpointSettings,
) -> Result<WithSigningSecret> {
    let checked = checked(settings)?;
    let context = settings.context.unwrap_or(BotContext::Full);
    by.may_change_a_disclosure(context != BotContext::None)?;
    let master = sealing_key(key)?;
    let secret = recording_delivery::generate_signing_secret()?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // The id comes first: the secret is sealed to the row it is stored in.
    let id = AnnouncementEndpointId::new(
        transaction
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await?
            .get::<_, String>(0),
    );
    // Held to the end of this transaction, so the operator cannot turn the setting off between this answer and
    // the endpoint being committed.
    deployment_announcement_endpoint::refuse_unless_organisations_may_add_endpoints(&transaction)
        .await?;
    let sealed = seal_secret(master, &id, &secret)?;
    transaction
        .execute(
            "INSERT INTO announcement_endpoints (id, tenant_id, name, url, signing_secret, context)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5::bytea, $6)",
            &[
                &id.as_str(),
                &tenant.as_str(),
                &checked.name,
                &checked.url,
                &sealed,
                &context.as_str(),
            ],
        )
        .await
        .map_err(name_taken(&checked.name))?;
    let endpoint = fetch(&transaction, tenant, &id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "announcement_endpoint.created",
        &endpoint.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(WithSigningSecret {
        endpoint,
        signing_secret: secret,
    })
}

/// Change an endpoint's name, address or context. Its signing secret is not touched: only
/// [`rotate_signing_secret`] changes that.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &AnnouncementEndpointId,
    settings: &AnnouncementEndpointSettings,
) -> Result<AnnouncementEndpoint> {
    check_id(id)?;
    let checked = checked(settings)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored = transaction
        .query_opt(
            "SELECT signing_secret IS NOT NULL, context, url FROM announcement_endpoints
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("announcement endpoint"))?;
    let has_signing_secret: bool = stored.get(0);
    let stored_context = BotContext::from_stored(stored.get(1))?;
    let context = settings.context.unwrap_or(stored_context);
    // What a call discloses is asked first: a change of the context is refused as a disclosure, whatever
    // else the endpoint holds, so the refusal names the rule the change actually breaks.
    by.may_change_a_disclosure(context != stored_context)?;
    // The address decides where the signed request goes next, so an endpoint that holds a secret is the
    // organisation's alone to change, as a voice bot holding a secret is. Decided against the locked row.
    by.may_change_what_holds_a_secret("the announcement endpoint", has_signing_secret)?;
    // Where the endpoint is is what an organisation's own endpoint is for, so moving it is refused while the
    // operator lets organisations use only its own. A rename or a change of context is not: it moves nothing.
    if checked.url != stored.get::<_, String>(2) {
        deployment_announcement_endpoint::refuse_unless_organisations_may_add_endpoints(
            &transaction,
        )
        .await?;
    }
    transaction
        .execute(
            "UPDATE announcement_endpoints SET name = $3, url = $4, context = $5, updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &id.as_str(),
                &checked.name,
                &checked.url,
                &context.as_str(),
            ],
        )
        .await
        .map_err(name_taken(&checked.name))?;
    let endpoint = fetch(&transaction, tenant, id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "announcement_endpoint.updated",
        &endpoint.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(endpoint)
}

/// Make an endpoint's signing secret anew and return it, **once**. The old one stops verifying at the
/// receiver, and an endpoint that had none (it predates signing) is called again from now on.
pub async fn rotate_signing_secret(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    id: &AnnouncementEndpointId,
) -> Result<WithSigningSecret> {
    check_id(id)?;
    let master = sealing_key(key)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let exists = transaction
        .query_opt(
            "SELECT 1 FROM announcement_endpoints
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .is_some();
    if !exists {
        return Err(Error::NotFound("announcement endpoint"));
    }
    let secret = recording_delivery::generate_signing_secret()?;
    let sealed = seal_secret(master, id, &secret)?;
    transaction
        .execute(
            "UPDATE announcement_endpoints SET signing_secret = $3::bytea, updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str(), &sealed],
        )
        .await?;
    let endpoint = fetch(&transaction, tenant, id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "announcement_endpoint.rotate_signing_secret",
        &endpoint.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(WithSigningSecret {
        endpoint,
        signing_secret: secret,
    })
}

/// The ids of the organisation's endpoints, for the flow directory: which endpoints exist, never where any
/// of them is.
pub async fn ids(
    database: &Database,
    tenant: &TenantId,
) -> Result<Vec<siphon_pbx_flow::ids::AnnouncementEndpointId>> {
    let connection = database.get().await?;
    Ok(connection
        .query(
            "SELECT id::text FROM announcement_endpoints WHERE tenant_id = $1::text::uuid ORDER BY name",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| siphon_pbx_flow::ids::AnnouncementEndpointId::new(row.get::<_, String>(0)))
        .collect())
}

/// Remove an endpoint and its signing secret.
///
/// **Refused while a published flow, or a draft, names it** ([`Error::Conflict`] naming the flows): a flow that
/// asked a deleted endpoint for audio would take its `unavailable` port on every call, with nothing having said
/// so. Detaching it from those flows is the author's to do.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &AnnouncementEndpointId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(
        &transaction,
        tenant,
        Reference::AnnouncementEndpoint(&siphon_pbx_flow::ids::AnnouncementEndpointId::from(
            id.as_str(),
        )),
        "announcement endpoint",
    )
    .await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM announcement_endpoints
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("announcement endpoint"))?
        .get(0);
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "announcement_endpoint.deleted",
        &name,
    )
    .await?;
    transaction.commit().await?;
    Ok(())
}

/// What a call needs to ask one endpoint for its audio.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    pub url: String,
    /// The signing secret, opened. Absent for an endpoint that predates signing, which is then not called:
    /// a request is never sent unsigned.
    pub signing_secret: Option<SigningSecret>,
    /// How much of the call the endpoint is told.
    pub context: BotContext,
}

impl Reached {
    /// The endpoint's host, for an error or a log: never the whole address, whose query string may be a
    /// signed URL's secret.
    pub fn host(&self) -> String {
        remote_audio::check_url(&self.url)
            .ok()
            .and_then(|uri| uri.host().map(str::to_owned))
            .unwrap_or_default()
    }
}

/// How one of the organisation's endpoints is to be asked, with its signing secret opened under the master key.
///
/// **The endpoint the deployment's operator provides is reached here too**, when the organisation has no
/// endpoint of that id (the operator's endpoint module's `reach`), with the context level the operator set.
/// What the endpoint is told is still built for the call's own organisation by the caller.
///
/// `None` where neither the organisation nor the operator has such an endpoint, which is one deleted between a
/// call starting and reaching its block. The master key is touched only here and only for an endpoint that holds a secret.
pub async fn for_call(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    id: &AnnouncementEndpointId,
) -> Result<Option<Reached>> {
    if !is_uuid(id.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT url, signing_secret, context FROM announcement_endpoints
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
    else {
        // Not one of the organisation's: it may be the one the operator provides for everybody. Its id is a
        // random uuid like every endpoint's, so it can never be mistaken for an organisation's, and another
        // organisation's endpoint is not reached here at all.
        return deployment_announcement_endpoint::reach(&*connection, key, id).await;
    };
    let signing_secret = row
        .get::<_, Option<Vec<u8>>>(1)
        .map(|sealed| {
            let opened = seal::open(
                sealing_key(key)?,
                &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
                &sealed,
            )
            .map_err(|error| Error::Corrupt {
                what: "announcement endpoint signing secret",
                reason: format!("it will not open: {error}"),
            })?;
            String::from_utf8(opened)
                .map(SigningSecret::new)
                .map_err(|_| Error::Corrupt {
                    what: "announcement endpoint signing secret",
                    reason: "it is not text".to_owned(),
                })
        })
        .transpose()?;
    Ok(Some(Reached {
        url: row.get(0),
        signing_secret,
        context: BotContext::from_stored(row.get(2))?,
    }))
}

/// The context an endpoint set to `level` is told by a test: the organisation alone, because a test is
/// no call. `None` at [`BotContext::None`], which is the rule a real request follows too.
fn test_context(level: BotContext, organisation: OrganisationContext) -> Option<CallContext> {
    match level {
        BotContext::None => None,
        BotContext::Organisation | BotContext::Full => Some(CallContext {
            version: CONTEXT_VERSION,
            organisation,
            called: None,
            caller: None,
            direction: None,
            trunk: None,
            destinations: Vec::new(),
            any_number: false,
            before: Vec::new(),
        }),
    }
}

/// What a test of an endpoint found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestOutcome {
    /// Whether the endpoint answered 200 with a WAV or an Ogg Opus file the PBX can play.
    pub ok: bool,
    /// The status the endpoint answered, when it answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    /// How long the audio it answered with plays.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sample_rate: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channels: Option<u16>,
    /// Why it was not ok. Names the host at most: never the signing secret, and never the URL whole, whose query
    /// string may be a signed URL's secret.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl TestOutcome {
    fn failed(status_code: Option<u16>, error: String) -> Self {
        Self {
            ok: false,
            status_code,
            duration_ms: None,
            sample_rate: None,
            channels: None,
            error: Some(error),
        }
    }
}

/// Ask `reached` for audio once, the way a call would, and say whether what came back is playable.
///
/// The request is a real one, [`remote_audio::request_audio`] under the operator's `destinations`, with a
/// call id that says it is a test and a context at the endpoint's own level built from the organisation
/// alone. The bytes are checked by [`crate::announcement_audio::normalise`], the conversion a call makes, which is
/// what proves they play.
pub async fn probe(
    reached: &Reached,
    organisation: OrganisationContext,
    call_id: String,
    destinations: &Destinations,
) -> TestOutcome {
    let request = AnnouncementRequest {
        call_id,
        // A test request is for no placed call, so it names no label.
        external_ref: None,
        context: test_context(reached.context, organisation),
    };
    let Some(signing_secret) = &reached.signing_secret else {
        return TestOutcome::failed(
            None,
            RemoteAudioError::Unsigned {
                host: reached.host(),
            }
            .to_string(),
        );
    };
    let bytes =
        match remote_audio::request_audio(&reached.url, signing_secret, &request, destinations)
            .await
        {
            Ok(bytes) => bytes,
            Err(error) => {
                let status = match &error {
                    RemoteAudioError::Status { status, .. } => Some(*status),
                    _ => None,
                };
                return TestOutcome::failed(status, error.to_string());
            }
        };
    match crate::announcement_audio::normalise(&bytes) {
        Ok((_, info)) => TestOutcome {
            ok: true,
            status_code: Some(200),
            duration_ms: Some(info.duration_ms),
            sample_rate: Some(info.sample_rate),
            channels: Some(info.channels),
            error: None,
        },
        Err(error) => TestOutcome::failed(Some(200), error.to_string()),
    }
}

/// Test one of the organisation's endpoints: [`probe`] it as the organisation.
pub async fn try_out(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    id: &AnnouncementEndpointId,
    destinations: &Destinations,
) -> Result<TestOutcome> {
    check_id(id)?;
    let reached = for_call(database, key, tenant, id)
        .await?
        .ok_or(Error::NotFound("announcement endpoint"))?;
    let connection = database.get().await?;
    let (organisation, _plan) = crate::call_context::organisation(&*connection, tenant).await?;
    drop(connection);
    let random = crate::password::random_hex(8)?;
    Ok(probe(
        &reached,
        organisation,
        format!("test-{random}"),
        destinations,
    )
    .await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_server::{FileServer, Route};

    const SECRET: &str = "sig_do_not_print_me";

    fn settings(url: &str) -> AnnouncementEndpointSettings {
        AnnouncementEndpointSettings {
            name: "Weather".to_owned(),
            url: url.to_owned(),
            context: None,
        }
    }

    fn organisation() -> OrganisationContext {
        OrganisationContext {
            id: TenantId::new("00000000-0000-4000-8000-000000000001"),
            external_ref: None,
            name: "Example".to_owned(),
            time_zone: "Europe/Amsterdam".to_owned(),
            locale: None,
        }
    }

    fn reached(url: String, secret: Option<&str>, context: BotContext) -> Reached {
        Reached {
            url,
            signing_secret: secret.map(|secret| SigningSecret::new(secret.to_owned())),
            context,
        }
    }

    fn wav() -> Vec<u8> {
        std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/fixtures/sine-s16-3ch.wav"),
        )
        .expect("the fixture")
    }

    #[test]
    fn a_bearer_token_is_no_longer_a_setting_and_an_old_client_sending_one_is_refused() {
        let base = r#""name": "Weather", "url": "https://audio.example.com/a""#;
        let accepted: AnnouncementEndpointSettings =
            serde_json::from_str(&format!("{{{base}}}")).expect("settings without a token");
        assert_eq!(accepted.context, None);
        for field in ["bearer_token", "token", "signing_secret"] {
            let error = serde_json::from_str::<AnnouncementEndpointSettings>(&format!(
                r#"{{{base}, "{field}": "abc"}}"#
            ))
            .expect_err(field);
            assert!(
                error.to_string().contains("unknown field"),
                "{field}: {error}"
            );
        }
    }

    #[test]
    fn debug_shows_no_signing_secret() {
        let target = reached(
            "https://audio.example.com/a".to_owned(),
            Some(SECRET),
            BotContext::Full,
        );
        assert!(!format!("{target:?}").contains(SECRET));
        assert!(!format!("{:?}", SigningSecret::new(SECRET.to_owned())).contains(SECRET));
    }

    #[test]
    fn a_made_secret_is_sealed_to_its_row_and_opens_only_there() {
        let key = MasterKey::new([7u8; 32]);
        let id = AnnouncementEndpointId::new("00000000-0000-4000-8000-0000000000a1".to_owned());
        let other = AnnouncementEndpointId::new("00000000-0000-4000-8000-0000000000a2".to_owned());
        let secret = recording_delivery::generate_signing_secret().expect("a secret");
        assert_eq!(secret.len(), 64);
        let sealed = seal_secret(&key, &id, &secret).expect("sealed");
        assert!(
            !sealed
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
        );
        let opened = seal::open(
            &key,
            &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
            &sealed,
        )
        .expect("opens in its own row");
        assert_eq!(opened, secret.as_bytes());
        assert!(
            seal::open(
                &key,
                &Context::new(SEALED_TABLE, SEALED_COLUMN, other.as_str()),
                &sealed
            )
            .is_err(),
            "a sealed secret lifted into another row does not open"
        );
    }

    #[test]
    fn creating_needs_a_master_key_to_seal_the_secret_under() {
        let error = sealing_key(None).expect_err("no key");
        assert!(matches!(error, Error::Conflict(_)), "{error}");
    }

    #[test]
    fn an_https_url_is_accepted_beside_http_and_userinfo_which_are_refused() {
        let accepted = checked(&settings("https://audio.example.com/announce")).expect("https");
        assert_eq!(accepted.url, "https://audio.example.com/announce");
        for refused in [
            "http://audio.example.com/announce",
            "https://user:secret@audio.example.com/announce",
            "not a url",
        ] {
            let error = checked(&settings(refused)).expect_err(refused);
            assert!(matches!(error, Error::Invalid(_)), "{refused}: {error}");
            assert!(!error.to_string().contains("secret"), "{error}");
        }
    }

    #[test]
    fn a_name_is_required() {
        let mut nameless = settings("https://audio.example.com/a");
        nameless.name = "  ".to_owned();
        assert!(matches!(checked(&nameless), Err(Error::Invalid(_))));
    }

    #[test]
    fn the_test_context_is_the_organisation_alone_and_absent_at_none() {
        assert_eq!(test_context(BotContext::None, organisation()), None);
        for level in [BotContext::Organisation, BotContext::Full] {
            let context = test_context(level, organisation()).expect("a context");
            assert_eq!(context.organisation.id, organisation().id);
            assert!(context.called.is_none() && context.caller.is_none());
        }
    }

    #[tokio::test]
    async fn an_address_is_held_to_the_operators_policy_when_it_is_saved_beside_one_it_admits() {
        let server = FileServer::start().await;
        let url = server.url("/announce");
        let refused = check_destination(&url, &Destinations::public())
            .await
            .expect_err("loopback under the public policy");
        let Error::Invalid(message) = &refused else {
            panic!("expected a refusal, got {refused:?}");
        };
        assert!(message.contains("127.0.0.1"), "{message}");
        // Positive control: the same address under a policy that admits loopback is saved.
        check_destination(&url, &FileServer::destinations())
            .await
            .expect("admitted");
        // A name that does not resolve is refused beside one that is a literal address, and a malformed
        // address is refused before anything is resolved.
        assert!(matches!(
            check_destination("https://nothing.invalid/a", &FileServer::destinations()).await,
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            check_destination("http://127.0.0.1/a", &FileServer::destinations()).await,
            Err(Error::Invalid(_))
        ));
    }

    #[tokio::test]
    async fn a_test_of_an_endpoint_answering_a_wav_is_ok_and_sends_the_call_id_and_organisation() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(wav()));
        let outcome = probe(
            &reached(server.url("/announce"), Some(SECRET), BotContext::Full),
            organisation(),
            "test-1".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(outcome.ok, "{outcome:?}");
        assert_eq!(outcome.status_code, Some(200));
        assert_eq!(outcome.channels, Some(3));
        assert!(outcome.sample_rate.is_some() && outcome.duration_ms.is_some());
        let seen = server.requests();
        assert_eq!(seen[0].header("authorization"), None);
        assert!(seen[0].header("x-siphon-timestamp").is_some());
        assert!(seen[0].header("x-siphon-signature").is_some());
        let body: serde_json::Value = serde_json::from_slice(&seen[0].body).expect("json");
        assert_eq!(body["call_id"], "test-1");
        assert_eq!(
            body["context"]["organisation"]["id"],
            "00000000-0000-4000-8000-000000000001"
        );
        assert!(body["context"].get("called").is_none());
    }

    #[tokio::test]
    async fn a_test_of_an_endpoint_answering_ogg_opus_is_ok_and_one_answering_ogg_vorbis_is_not() {
        let server = FileServer::start().await;
        server.set(
            "/opus",
            Route::Audio(include_bytes!("../tests/fixtures/ogg_opus/stereo_48k.opus").to_vec()),
        );
        server.set(
            "/vorbis",
            Route::Audio(include_bytes!("../tests/fixtures/ogg_opus/mono_48k.vorbis.ogg").to_vec()),
        );
        let opus = probe(
            &reached(server.url("/opus"), Some(SECRET), BotContext::Full),
            organisation(),
            "test-opus".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(opus.ok, "{opus:?}");
        assert_eq!(
            (opus.sample_rate, opus.channels, opus.duration_ms),
            (Some(48_000), Some(1), Some(1500))
        );
        let vorbis = probe(
            &reached(server.url("/vorbis"), Some(SECRET), BotContext::Full),
            organisation(),
            "test-vorbis".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(!vorbis.ok);
        assert_eq!(vorbis.status_code, Some(200));
        assert!(
            vorbis
                .error
                .as_deref()
                .is_some_and(|error| error.contains("Opus")),
            "{vorbis:?}"
        );
        // Both asked for either container.
        let seen = server.requests();
        assert_eq!(seen[0].header("accept"), Some("audio/wav, audio/ogg"));
    }

    #[tokio::test]
    async fn a_test_at_none_sends_no_context() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(wav()));
        let outcome = probe(
            &reached(server.url("/announce"), Some(SECRET), BotContext::None),
            organisation(),
            "test-2".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(outcome.ok, "{outcome:?}");
        let seen = server.requests();
        let body: serde_json::Value = serde_json::from_slice(&seen[0].body).expect("json");
        assert_eq!(body, serde_json::json!({"call_id": "test-2"}));
    }

    #[tokio::test]
    async fn a_test_of_an_endpoint_with_no_signing_secret_sends_nothing_beside_one_that_has_one() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(wav()));
        let unsigned = probe(
            &reached(
                server.url("/announce?sig=topsecret"),
                None,
                BotContext::Full,
            ),
            organisation(),
            "test-7".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(!unsigned.ok, "{unsigned:?}");
        assert_eq!(unsigned.status_code, None);
        let error = unsigned.error.as_deref().expect("an error");
        assert!(error.contains("signing secret"), "{error}");
        assert!(
            error.contains("127.0.0.1") && !error.contains("topsecret"),
            "{error}"
        );
        assert!(
            server.requests().is_empty(),
            "an unsigned request is never sent"
        );
        // Positive control: the same endpoint with a secret is asked and plays.
        let signed = probe(
            &reached(server.url("/announce"), Some(SECRET), BotContext::Full),
            organisation(),
            "test-8".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(signed.ok, "{signed:?}");
        assert_eq!(server.requests().len(), 1);
    }

    #[tokio::test]
    async fn a_test_of_an_endpoint_that_fails_or_answers_something_else_is_not_ok_and_leaks_nothing()
     {
        let server = FileServer::start().await;
        server.set("/broken", Route::Status(500));
        server.set("/text", Route::Audio(b"this is not a wav file".to_vec()));
        let broken = probe(
            &reached(
                server.url("/broken?sig=topsecret"),
                Some(SECRET),
                BotContext::Full,
            ),
            organisation(),
            "test-3".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(!broken.ok);
        assert_eq!(broken.status_code, Some(500));
        let not_audio = probe(
            &reached(
                server.url("/text?sig=topsecret"),
                Some(SECRET),
                BotContext::Full,
            ),
            organisation(),
            "test-4".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(!not_audio.ok);
        assert_eq!(not_audio.status_code, Some(200));
        for outcome in [&broken, &not_audio] {
            let shown = serde_json::to_string(outcome).expect("json");
            assert!(
                !shown.contains(SECRET) && !shown.contains("topsecret"),
                "{shown}"
            );
            assert!(outcome.error.is_some());
        }
    }

    #[tokio::test]
    async fn a_test_under_the_public_policy_cannot_reach_loopback_beside_the_policy_that_can() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(wav()));
        let target = reached(server.url("/announce"), Some(SECRET), BotContext::Full);
        let refused = probe(
            &target,
            organisation(),
            "test-5".to_owned(),
            &Destinations::public(),
        )
        .await;
        assert!(!refused.ok);
        assert!(server.requests().is_empty());
        let admitted = probe(
            &target,
            organisation(),
            "test-6".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(admitted.ok, "{admitted:?}");
    }

    /// The JSON the routes emit for an endpoint and for a test, pinned to
    /// `web/src/api/announcement-endpoints.fixture.json`: the console's tests read that same file, so its
    /// types are held to what these serialisers write rather than to a hand-written copy. Regenerate with
    /// SIPHON_PBX_WRITE_FIXTURES=1.
    #[test]
    fn the_json_the_console_reads_is_pinned_to_a_fixture_the_server_wrote() {
        let created: jiff::Timestamp = "2026-01-02T03:04:05Z".parse().expect("timestamp");
        let endpoint = |id: &str, name: &str, has_signing_secret: bool, context: BotContext| {
            AnnouncementEndpoint {
                id: AnnouncementEndpointId::new(id.to_owned()),
                name: name.to_owned(),
                url: "https://announcements.example.com/audio".to_owned(),
                has_signing_secret,
                context,
                context_sends: context.sends(),
                created_at: created,
                updated_at: created,
            }
        };
        let served = serde_json::json!({
            "endpoints": [
                endpoint("00000000-0000-4000-8000-0000000000a1", "Weather", true, BotContext::Full),
                endpoint("00000000-0000-4000-8000-0000000000a2", "Opening hours", false, BotContext::None),
            ],
            "created": WithSigningSecret {
                endpoint: endpoint(
                    "00000000-0000-4000-8000-0000000000a3",
                    "Queue position",
                    true,
                    BotContext::Organisation,
                ),
                signing_secret: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"
                    .to_owned(),
            },
            "plays": TestOutcome {
                ok: true,
                status_code: Some(200),
                duration_ms: Some(1500),
                sample_rate: Some(8000),
                channels: Some(1),
                error: None,
            },
            "fails": TestOutcome::failed(
                Some(500),
                "the endpoint answered 500".to_owned(),
            ),
            "unreachable": TestOutcome::failed(
                None,
                "could not reach announcements.example.com".to_owned(),
            ),
        });
        let expected = format!("{}\n", serde_json::to_string_pretty(&served).expect("json"));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../web/src/api/announcement-endpoints.fixture.json");
        if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
            std::fs::write(&path, &expected).expect("write fixture");
        }
        let actual = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            actual == expected,
            "web/src/api/announcement-endpoints.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
        );
    }
}
