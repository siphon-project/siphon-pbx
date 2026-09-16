//! The prompt audio a flow plays, loaded for a call's actor.
//!
//! A trait so a call's actor can be tested without a database. The live source reads the prompt's
//! stored WAV from the core crate (`prompts::audio`), which the media engine plays as-is; the store
//! itself is covered by the core crate's Postgres tests.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::prompts;
use siphon_pbx_flow::ids::PromptId;

/// A prompt's audio, once it is loaded: the WAV bytes the engine plays.
pub type AudioFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Arc<[u8]>, siphon_pbx_core::Error>> + Send + 'a>>;

/// Loads the audio a flow's `Play` refers to.
pub trait PromptSource: Send + Sync + 'static {
    /// The prompt's audio, as a WAV the media engine can play.
    fn audio<'a>(&'a self, tenant: &'a TenantId, prompt: &'a PromptId) -> AudioFuture<'a>;
}

/// Reads prompt audio from the database.
#[derive(Clone)]
pub struct DatabasePrompts {
    database: Database,
}

impl DatabasePrompts {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl PromptSource for DatabasePrompts {
    fn audio<'a>(&'a self, tenant: &'a TenantId, prompt: &'a PromptId) -> AudioFuture<'a> {
        Box::pin(async move {
            let audio = prompts::audio(&self.database, tenant, prompt).await?;
            Ok(Arc::from(audio.wav))
        })
    }
}
