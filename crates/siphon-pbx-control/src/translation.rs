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
use std::sync::Arc;

use siphon_pbx_core::db::Database;
use siphon_pbx_core::live_calls::LiveCalls;
use siphon_pbx_core::translation_limits::{self, Owner, Reached};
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

/// What asking for a session came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Opening {
    /// The organisation has no translator, and the deployment provides none. The ordinary state.
    NoTranslator,
    /// The operator's cap on translated calls is reached. Nothing was opened and no slot taken.
    LimitReached(Reached),
    /// The session is open and its call holds a translation slot until it is released.
    Opened(Opened),
}

pub type TranslationFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, Error>> + Send + 'a>>;

/// How a call's translation is started and kept told about its parties.
pub trait Translation: Send + Sync + 'static {
    /// Whether the organisation has a translator to reach, its own or the deployment's. Asked before anything
    /// else when a call is switched to translation mid-call, so an organisation with none is told so rather than
    /// being asked for languages first.
    fn available<'a>(&'a self, tenant: &'a TenantId) -> TranslationFuture<'a, bool>;

    /// Open a session naming `sip_call_id` and `caller` to the organisation's translator, taking a slot under
    /// the operator's caps for the process `owner` names. [`Opening::NoTranslator`] where it has none (and the
    /// deployment provides none), which is the ordinary state and not a failure; [`Opening::LimitReached`]
    /// where a cap is.
    fn open<'a>(
        &'a self,
        tenant: &'a TenantId,
        sip_call_id: &'a str,
        caller: &'a Party,
        owner: Owner<'a>,
    ) -> TranslationFuture<'a, Opening>;

    /// Let go of the slot the session `token` holds: its call ended or its translation was switched off.
    fn release<'a>(&'a self, token: &'a str) -> TranslationFuture<'a, ()>;

    /// A translated stretch of a call of `tenant` closed after `seconds`: counted on
    /// `siphon_pbx_translation_seconds_total`.
    fn metered(&self, tenant: &TenantId, seconds: u64);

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
    /// Where translated seconds are counted for the metrics.
    live: Arc<LiveCalls>,
}

impl DatabaseTranslation {
    pub fn new(database: Database, live: Arc<LiveCalls>) -> Self {
        Self { database, live }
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
        owner: Owner<'a>,
    ) -> TranslationFuture<'a, Opening> {
        Box::pin(async move {
            // How it is reached first: an organisation with no translator is answered before a session is
            // minted, so a call that is never going to be translated leaves no row behind.
            let Some(reach) = translators::reach(&self.database, tenant).await? else {
                return Ok(Opening::NoTranslator);
            };
            match translation_sessions::open(
                &self.database,
                tenant,
                sip_call_id,
                reach.provided_by,
                caller,
                owner,
                jiff::Timestamp::now(),
            )
            .await?
            {
                translation_sessions::Opening::LimitReached(reached) => {
                    Ok(Opening::LimitReached(reached))
                }
                translation_sessions::Opening::Opened(token) => Ok(Opening::Opened(Opened {
                    ws_uri: reach.endpoint.for_call(&token),
                    sample_rate: reach.sample_rate,
                    token,
                })),
            }
        })
    }

    fn release<'a>(&'a self, token: &'a str) -> TranslationFuture<'a, ()> {
        Box::pin(async move {
            translation_limits::release(&self.database, token, jiff::Timestamp::now()).await?;
            Ok(())
        })
    }

    fn metered(&self, tenant: &TenantId, seconds: u64) {
        self.live.translated(tenant.as_str(), seconds);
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
