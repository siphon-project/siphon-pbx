//! An organisation's announcement endpoints: the HTTPS addresses a remote announcement asks, per call, for
//! the audio to play.
//!
//! An endpoint is the organisation's own resource, as a voice bot is: it has a name an author picks it out
//! by, an address, a token it is asked with, and a `context` that says how much of the call it is told. A
//! flow names one by [`crate::AnnouncementEndpointId`], never by its name, so renaming one leaves every
//! published flow version pointing at the same endpoint.
//!
//! Two rules about the credential, enforced rather than advised, and the ones a voice bot's secret keeps:
//!
//!   * the token goes in and never comes back out. The JSON says only `has_token`. It is sealed under the
//!     master key with the table, the column and **the endpoint's own row** bound to it, so a sealed value
//!     lifted into another endpoint's row does not open there either, and a deployment with no master key
//!     refuses to store one rather than keeping it in the clear;
//!   * the address is https with no user name or password ([`crate::remote_audio::check_url`]). Whether it
//!     may reach a private network is the operator's setting, not the organisation's: it is decided on every
//!     request by [`crate::https::Destinations`], never here.

use std::fmt;
use std::time::SystemTime;

use serde::{Deserialize, Deserializer, Serialize};
use siphon_pbx_flow::model::Reference;
use tokio_postgres::{GenericClient, Row};

use crate::audit::{self, Actor};
use crate::call_context::{BotContext, CONTEXT_VERSION, CallContext, OrganisationContext};
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::https::Destinations;
use crate::references::ensure_unused;
use crate::remote_audio::{self, AnnouncementRequest, RemoteAudioError};
use crate::seal::{self, Context, MasterKey, SealError};
use crate::{AnnouncementEndpointId, TenantId, clean_name, is_uuid};

/// The longest token accepted, in characters.
const MAX_TOKEN_CHARS: usize = 512;
/// Where the token is sealed: the table and column, with the endpoint's own row.
const SEALED_TABLE: &str = "announcement_endpoints";
const SEALED_COLUMN: &str = "bearer_token";

/// The token an endpoint is asked with. Never shown: its `Debug` says nothing of it and it cannot be
/// serialized.
#[derive(Clone, PartialEq, Eq)]
pub struct BearerToken(String);

impl BearerToken {
    /// The token itself, for the one `Authorization` header it goes in.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for BearerToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BearerToken(..)")
    }
}

/// One of the organisation's endpoints as read back: whether it has a token, never the token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AnnouncementEndpoint {
    pub id: AnnouncementEndpointId,
    /// What an author picks it out by. Unique within the organisation, and never what a flow stores.
    pub name: String,
    pub url: String,
    pub has_token: bool,
    /// How much of each call the endpoint is told: see [`crate::call_context`].
    pub context: BotContext,
    /// What that setting sends, [`BotContext::sends`], so the console cannot show the setting without it.
    pub context_sends: &'static str,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// A field that may be absent, null or a value: absent is `None`, null is `Some(None)`.
fn present<'de, D>(deserializer: D) -> std::result::Result<Option<Option<String>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

/// An endpoint as configured.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AnnouncementEndpointSettings {
    pub name: String,
    pub url: String,
    /// Write-only. Absent keeps the stored token, null removes it, a value replaces it.
    #[serde(default, deserialize_with = "present")]
    pub bearer_token: Option<Option<String>>,
    /// How much of each call the endpoint is told. Absent means `full` for a new endpoint, and the stored
    /// setting for a change.
    #[serde(default)]
    pub context: Option<BotContext>,
}

impl fmt::Debug for AnnouncementEndpointSettings {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AnnouncementEndpointSettings")
            .field("name", &self.name)
            .field("url", &self.url)
            .field("bearer_token", &self.bearer_token.as_ref().map(|_| ".."))
            .field("context", &self.context)
            .finish()
    }
}

/// What a change does to the stored token.
#[derive(Debug)]
enum TokenChange {
    Keep,
    Clear,
    Replace(BearerToken),
}

/// Settings that passed every check.
#[derive(Debug)]
struct Checked {
    name: String,
    url: String,
    token: TokenChange,
}

/// The columns [`from_row`] reads, in its order.
const COLUMNS: &str =
    "id::text, name, url, bearer_token IS NOT NULL, context, created_at, updated_at";

fn from_row(row: &Row) -> Result<AnnouncementEndpoint> {
    let context = BotContext::from_stored(row.get(4))?;
    Ok(AnnouncementEndpoint {
        id: AnnouncementEndpointId::new(row.get::<_, String>(0)),
        name: row.get(1),
        url: row.get(2),
        has_token: row.get(3),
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

/// The key the token is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so an announcement endpoint's token cannot be stored: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

/// Seal an endpoint's token to the row it is stored in.
fn seal_token(
    key: &MasterKey,
    id: &AnnouncementEndpointId,
    token: &BearerToken,
) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
        token.0.as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

/// A token as submitted. None of these messages names it.
fn checked_token(token: &str) -> Result<BearerToken> {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid(
            "a token may not be empty: leave it out to keep the stored one, or send null to remove it"
                .to_owned(),
        ));
    }
    if trimmed.chars().count() > MAX_TOKEN_CHARS {
        return Err(Error::Invalid(format!(
            "a token may have at most {MAX_TOKEN_CHARS} characters"
        )));
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Error::Invalid(
            "a token cannot hold spaces, line breaks or characters outside printable ASCII; check what was pasted"
                .to_owned(),
        ));
    }
    Ok(BearerToken(trimmed.to_owned()))
}

fn checked(settings: &AnnouncementEndpointSettings) -> Result<Checked> {
    let name = clean_name("announcement endpoint", &settings.name)?;
    remote_audio::check_url(&settings.url).map_err(|error| Error::Invalid(error.to_string()))?;
    let token = match &settings.bearer_token {
        None => TokenChange::Keep,
        Some(None) => TokenChange::Clear,
        Some(Some(token)) => TokenChange::Replace(checked_token(token)?),
    };
    Ok(Checked {
        name,
        url: settings.url.trim().to_owned(),
        token,
    })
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

/// Add an endpoint. A token needs the master key to seal it under. Sent without a token, or with null, the
/// endpoint has none.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    settings: &AnnouncementEndpointSettings,
) -> Result<AnnouncementEndpoint> {
    let checked = checked(settings)?;
    let context = settings.context.unwrap_or(BotContext::Full);
    by.may_change_a_disclosure(context != BotContext::None)?;
    let sealing = match &checked.token {
        TokenChange::Replace(token) => Some((sealing_key(key)?, token)),
        TokenChange::Keep | TokenChange::Clear => None,
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // The id comes first: the token is sealed to the row it is stored in.
    let id = AnnouncementEndpointId::new(
        transaction
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await?
            .get::<_, String>(0),
    );
    let sealed = sealing
        .map(|(master, token)| seal_token(master, &id, token))
        .transpose()?;
    transaction
        .execute(
            "INSERT INTO announcement_endpoints (id, tenant_id, name, url, bearer_token, context)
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
    Ok(endpoint)
}

/// Change an endpoint. A token left out is kept, null removes it, a value replaces it.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    id: &AnnouncementEndpointId,
    settings: &AnnouncementEndpointSettings,
) -> Result<AnnouncementEndpoint> {
    check_id(id)?;
    let checked = checked(settings)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored = transaction
        .query_opt(
            "SELECT bearer_token IS NOT NULL, context FROM announcement_endpoints
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("announcement endpoint"))?;
    let has_token: bool = stored.get(0);
    let stored_context = BotContext::from_stored(stored.get(1))?;
    let context = settings.context.unwrap_or(stored_context);
    // The address decides where the token is sent next, so an endpoint that holds one is the
    // organisation's alone to change, as a voice bot holding a secret is. Decided against the locked row.
    by.may_change_what_holds_a_secret("the announcement endpoint", has_token)?;
    by.may_change_a_disclosure(context != stored_context)?;
    let (keep, sealed) = match &checked.token {
        TokenChange::Keep => (true, None),
        TokenChange::Clear => (false, None),
        TokenChange::Replace(token) => (false, Some(seal_token(sealing_key(key)?, id, token)?)),
    };
    transaction
        .execute(
            "UPDATE announcement_endpoints SET name = $3, url = $4,
                 bearer_token = CASE WHEN $5::boolean THEN bearer_token ELSE $6::bytea END,
                 context = $7, updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &id.as_str(),
                &checked.name,
                &checked.url,
                &keep,
                &sealed,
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

/// Remove an endpoint and its token.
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
    /// The token, opened. Absent when the endpoint takes none.
    pub token: Option<BearerToken>,
    /// How much of the call the endpoint is told.
    pub context: BotContext,
}

/// How one of the organisation's endpoints is to be asked, with its token opened under the master key.
///
/// `None` where the organisation has no such endpoint, which is one deleted between a call starting and
/// reaching its block. The master key is touched only here and only for an endpoint that holds a token.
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
            "SELECT url, bearer_token, context FROM announcement_endpoints
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let token = row
        .get::<_, Option<Vec<u8>>>(1)
        .map(|sealed| {
            let opened = seal::open(
                sealing_key(key)?,
                &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
                &sealed,
            )
            .map_err(|error| Error::Corrupt {
                what: "announcement endpoint token",
                reason: format!("it will not open: {error}"),
            })?;
            String::from_utf8(opened)
                .map(BearerToken)
                .map_err(|_| Error::Corrupt {
                    what: "announcement endpoint token",
                    reason: "it is not text".to_owned(),
                })
        })
        .transpose()?;
    Ok(Some(Reached {
        url: row.get(0),
        token,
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
        }),
    }
}

/// What a test of an endpoint found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestOutcome {
    /// Whether the endpoint answered 200 with a WAV the PBX can play.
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
    /// Why it was not ok. Names the host at most: never the token, and never the URL whole, whose query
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
/// alone. The bytes are checked by [`crate::wav::normalise`], which is what proves they play.
pub async fn probe(
    reached: &Reached,
    organisation: OrganisationContext,
    call_id: String,
    destinations: &Destinations,
) -> TestOutcome {
    let request = AnnouncementRequest {
        call_id,
        context: test_context(reached.context, organisation),
    };
    let bytes = match remote_audio::request_audio(
        &reached.url,
        reached.token.as_ref().map(BearerToken::expose),
        &request,
        destinations,
    )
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
    match crate::wav::normalise(&bytes) {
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

    const TOKEN: &str = "tok_do_not_print_me";

    fn settings(url: &str) -> AnnouncementEndpointSettings {
        AnnouncementEndpointSettings {
            name: "Weather".to_owned(),
            url: url.to_owned(),
            bearer_token: None,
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

    fn reached(url: String, token: Option<&str>, context: BotContext) -> Reached {
        Reached {
            url,
            token: token.map(|token| BearerToken(token.to_owned())),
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
    fn the_token_is_absent_null_or_a_value_and_the_difference_survives_parsing() {
        let parse = |json: &str| -> AnnouncementEndpointSettings {
            serde_json::from_str(json).expect("settings")
        };
        let base = r#""name": "Weather", "url": "https://audio.example.com/a""#;
        assert_eq!(parse(&format!("{{{base}}}")).bearer_token, None);
        assert_eq!(
            parse(&format!(r#"{{{base}, "bearer_token": null}}"#)).bearer_token,
            Some(None)
        );
        assert_eq!(
            parse(&format!(r#"{{{base}, "bearer_token": "abc"}}"#)).bearer_token,
            Some(Some("abc".to_owned()))
        );
        assert!(
            serde_json::from_str::<AnnouncementEndpointSettings>(&format!(
                r#"{{{base}, "token": "abc"}}"#
            ))
            .is_err(),
            "an unknown field is refused"
        );
    }

    #[test]
    fn debug_shows_no_token() {
        let mut with_token = settings("https://audio.example.com/a");
        with_token.bearer_token = Some(Some(TOKEN.to_owned()));
        assert!(!format!("{with_token:?}").contains(TOKEN));
        assert!(!format!("{:?}", BearerToken(TOKEN.to_owned())).contains(TOKEN));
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
    fn a_token_is_checked_without_ever_being_named() {
        assert_eq!(
            checked_token("  abc123  ").expect("token").expose(),
            "abc123"
        );
        for refused in ["", "   ", "has a space", "line\nbreak", "caf\u{e9}"] {
            let error = checked_token(refused).expect_err(refused);
            assert!(matches!(error, Error::Invalid(_)), "{error}");
            assert!(!error.to_string().contains(refused.trim()) || refused.trim().is_empty());
        }
        assert!(checked_token(&"a".repeat(MAX_TOKEN_CHARS + 1)).is_err());
        assert!(checked_token(&"a".repeat(MAX_TOKEN_CHARS)).is_ok());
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
    async fn a_test_of_an_endpoint_answering_a_wav_is_ok_and_sends_the_call_id_and_organisation() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(wav()));
        let outcome = probe(
            &reached(server.url("/announce"), Some(TOKEN), BotContext::Full),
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
        assert_eq!(
            seen[0].header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        let body: serde_json::Value = serde_json::from_slice(&seen[0].body).expect("json");
        assert_eq!(body["call_id"], "test-1");
        assert_eq!(
            body["context"]["organisation"]["id"],
            "00000000-0000-4000-8000-000000000001"
        );
        assert!(body["context"].get("called").is_none());
    }

    #[tokio::test]
    async fn a_test_at_none_sends_no_context_and_without_a_token_no_authorization() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(wav()));
        let outcome = probe(
            &reached(server.url("/announce"), None, BotContext::None),
            organisation(),
            "test-2".to_owned(),
            &FileServer::destinations(),
        )
        .await;
        assert!(outcome.ok, "{outcome:?}");
        let seen = server.requests();
        assert_eq!(seen[0].header("authorization"), None);
        let body: serde_json::Value = serde_json::from_slice(&seen[0].body).expect("json");
        assert_eq!(body, serde_json::json!({"call_id": "test-2"}));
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
                Some(TOKEN),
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
                Some(TOKEN),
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
                !shown.contains(TOKEN) && !shown.contains("topsecret"),
                "{shown}"
            );
            assert!(outcome.error.is_some());
        }
    }

    #[tokio::test]
    async fn a_test_under_the_public_policy_cannot_reach_loopback_beside_the_policy_that_can() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(wav()));
        let target = reached(server.url("/announce"), None, BotContext::Full);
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
        let endpoint =
            |id: &str, name: &str, has_token: bool, context: BotContext| AnnouncementEndpoint {
                id: AnnouncementEndpointId::new(id.to_owned()),
                name: name.to_owned(),
                url: "https://announcements.example.com/audio".to_owned(),
                has_token,
                context,
                context_sends: context.sends(),
                created_at: created,
                updated_at: created,
            };
        let served = serde_json::json!({
            "endpoints": [
                endpoint("00000000-0000-4000-8000-0000000000a1", "Weather", true, BotContext::Full),
                endpoint("00000000-0000-4000-8000-0000000000a2", "Opening hours", false, BotContext::None),
            ],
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
