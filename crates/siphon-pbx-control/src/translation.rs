//! Starting a call's translation: the address the media engine is to dial, and the session that names the
//! call and its parties to whatever answers there.
//!
//! One trait for the halves a call's actor needs, deliberately, the way [`crate::transcription`] is: looking up
//! the organisation's translator and minting the session that names this call to it are useless apart. It also
//! leaves one thing for a test to script.
//!
//! The secret is **not** here: it is read only on the route the translator reads its brief on, the one place a
//! credential is checked.

use std::future::Future;
use std::pin::Pin;

use siphon_pbx_core::db::Database;
use siphon_pbx_core::translation_sessions::{self, Channel, Holder, Party};
use siphon_pbx_core::translators;
use siphon_pbx_core::{Error, TenantId};

/// What opening a session answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    /// The address the media engine dials, with the session token in it.
    pub ws_uri: String,
    /// The translator's wire rate in hertz.
    pub sample_rate: u32,
    /// The token that names the session, which every later write to it is made with.
    pub token: String,
}

pub type TranslationFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// How a call's translation is started and kept told about its parties.
pub trait Translation: Send + Sync + 'static {
    /// Whether the organisation has a translator to reach, its own or the deployment's. Asked before anything
    /// else when a call is switched to translation mid-call, so an organisation with none is told so rather than
    /// being asked for languages first.
    fn available<'a>(&'a self, tenant: &'a TenantId) -> TranslationFuture<'a, bool>;

    /// Open a session naming `sip_call_id` and `caller` to the organisation's translator, or `None` where it
    /// has none (and the deployment provides none), which is the ordinary state and not a failure.
    fn open<'a>(
        &'a self,
        tenant: &'a TenantId,
        sip_call_id: &'a str,
        caller: &'a Party,
    ) -> TranslationFuture<'a, Option<Opened>>;

    /// Who holds extension `number`, for the callee's name and language.
    fn holder_of<'a>(
        &'a self,
        tenant: &'a TenantId,
        number: &'a str,
    ) -> TranslationFuture<'a, Option<Holder>>;

    /// Record who answered, so the brief names them.
    fn callee_joined<'a>(&'a self, token: &'a str, callee: &'a Party) -> TranslationFuture<'a, ()>;

    /// Record which party is on which channel, or clear it before a split is asked for again.
    fn channels<'a>(
        &'a self,
        token: &'a str,
        channels: Option<&'a [Channel]>,
    ) -> TranslationFuture<'a, ()>;
}

/// Reads the translator and writes the session against the database.
pub struct DatabaseTranslation {
    database: Database,
}

impl DatabaseTranslation {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl Translation for DatabaseTranslation {
    fn available<'a>(&'a self, tenant: &'a TenantId) -> TranslationFuture<'a, bool> {
        Box::pin(async move { Ok(translators::reach(&self.database, tenant).await?.is_some()) })
    }

    fn open<'a>(
        &'a self,
        tenant: &'a TenantId,
        sip_call_id: &'a str,
        caller: &'a Party,
    ) -> TranslationFuture<'a, Option<Opened>> {
        Box::pin(async move {
            // How it is reached first: an organisation with no translator is answered before a session is
            // minted, so a call that is never going to be translated leaves no row behind.
            let Some(reach) = translators::reach(&self.database, tenant).await? else {
                return Ok(None);
            };
            let token = translation_sessions::open(
                &self.database,
                tenant,
                sip_call_id,
                reach.provided_by,
                caller,
                jiff::Timestamp::now(),
            )
            .await?;
            Ok(Some(Opened {
                ws_uri: reach.endpoint.for_call(&token),
                sample_rate: reach.sample_rate,
                token,
            }))
        })
    }

    fn holder_of<'a>(
        &'a self,
        tenant: &'a TenantId,
        number: &'a str,
    ) -> TranslationFuture<'a, Option<Holder>> {
        Box::pin(
            async move { translation_sessions::holder_of(&self.database, tenant, number).await },
        )
    }

    fn callee_joined<'a>(&'a self, token: &'a str, callee: &'a Party) -> TranslationFuture<'a, ()> {
        Box::pin(
            async move { translation_sessions::set_callee(&self.database, token, callee).await },
        )
    }

    fn channels<'a>(
        &'a self,
        token: &'a str,
        channels: Option<&'a [Channel]>,
    ) -> TranslationFuture<'a, ()> {
        Box::pin(async move {
            translation_sessions::set_channels(&self.database, token, channels).await
        })
    }
}
