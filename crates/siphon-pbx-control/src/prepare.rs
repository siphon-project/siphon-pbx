//! Telling a voice bot about a call before it is answered, from a call's actor.
//!
//! A trait, as [`crate::transcription::Transcription`] is, so the actor's tests script what the bot does
//! without a network: the live one reads the bot's stored settings and posts to its prepare address
//! ([`siphon_pbx_core::bot_prepare`] has the body, the signature and the rules). The actor never waits on
//! either call: it spawns them and the answer comes back into its own mailbox, so a slow bot costs the
//! caller a longer ring and never a stuck actor.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use siphon_pbx_core::bot_prepare;
use siphon_pbx_core::call_context::CallContext;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::seal::MasterKey;
use siphon_pbx_core::voice_bots::{self, PrivateNetworks};
use siphon_pbx_core::voice_sessions::SessionToken;
use siphon_pbx_core::{TenantId, VoiceBotId};

/// What a bot is told when a Prepare bot block starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrepareRequest {
    pub tenant: TenantId,
    pub bot: VoiceBotId,
    pub session: SessionToken,
    /// The SIP Call-ID.
    pub call_id: String,
    /// The call's context at the bot's own `context` level; `None` for a bot set to none.
    pub context: Option<CallContext>,
    /// How long the block waits, in seconds.
    pub deadline_secs: u16,
}

/// What a bot is told when the call will not be handed over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancelRequest {
    pub tenant: TenantId,
    pub bot: VoiceBotId,
    pub session: SessionToken,
    pub call_id: String,
}

/// What came of telling a bot about a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Prepared {
    /// The bot's prepare address took the post: now it is the bot's turn to say it is ready.
    Sent,
    /// The bot has no prepare step: the deployment's own runtime is given everything when the media
    /// connection opens, so the block need not wait for it.
    NotNeeded,
}

pub type PrepareFuture<'a> = Pin<Box<dyn Future<Output = Result<Prepared, String>> + Send + 'a>>;
pub type CancelFuture<'a> = Pin<Box<dyn Future<Output = Result<(), String>> + Send + 'a>>;

/// How a bot is told about a call before it is answered, and told it is not coming.
pub trait BotPreparation: Send + Sync + 'static {
    /// Tell the bot. The error is a reason for the call's trace and the flow's `unavailable` port.
    fn prepare(&self, request: PrepareRequest) -> PrepareFuture<'_>;
    /// Tell the bot the call is not coming. One try: the caller logs a failure and moves on.
    fn cancel(&self, request: CancelRequest) -> CancelFuture<'_>;
}

/// Reads the bot's settings from the database and posts to its prepare address.
pub struct DatabasePreparation {
    database: Database,
    master_key: Option<Arc<MasterKey>>,
    private_networks: Arc<PrivateNetworks>,
    /// Where bots reach this PBX (`Config::base_url`), which `brief_url` and `ready_url` are written under.
    base_url: String,
}

impl DatabasePreparation {
    pub fn new(
        database: Database,
        master_key: Option<Arc<MasterKey>>,
        private_networks: Arc<PrivateNetworks>,
        base_url: String,
    ) -> Self {
        Self {
            database,
            master_key,
            private_networks,
            base_url,
        }
    }

    async fn settings(
        &self,
        tenant: &TenantId,
        bot: &VoiceBotId,
    ) -> Result<voice_bots::PrepareSettings, String> {
        match voice_bots::prepare_settings(&self.database, self.master_key.as_deref(), tenant, bot)
            .await
        {
            Ok(Some(settings)) => Ok(settings),
            Ok(None) => Err("the voice bot is no longer configured".to_owned()),
            Err(error) => Err(format!(
                "the voice bot's prepare settings could not be read: {error}"
            )),
        }
    }
}

impl BotPreparation for DatabasePreparation {
    fn prepare(&self, request: PrepareRequest) -> PrepareFuture<'_> {
        Box::pin(async move {
            let settings = self.settings(&request.tenant, &request.bot).await?;
            if settings.hosted {
                return Ok(Prepared::NotNeeded);
            }
            let body = bot_prepare::prepare_body(
                &self.base_url,
                request.session.as_str(),
                &request.call_id,
                request.context.as_ref(),
                request.deadline_secs,
            )
            .map_err(|error| format!("the prepare notice could not be built: {error}"))?;
            bot_prepare::deliver(&settings, &self.private_networks, body)
                .await
                .map(|()| Prepared::Sent)
                .map_err(|error| error.to_string())
        })
    }

    fn cancel(&self, request: CancelRequest) -> CancelFuture<'_> {
        Box::pin(async move {
            let settings = self.settings(&request.tenant, &request.bot).await?;
            if settings.hosted {
                return Ok(());
            }
            let body = bot_prepare::cancelled_body(request.session.as_str(), &request.call_id)
                .map_err(|error| format!("the cancel notice could not be built: {error}"))?;
            bot_prepare::deliver(&settings, &self.private_networks, body)
                .await
                .map_err(|error| error.to_string())
        })
    }
}
