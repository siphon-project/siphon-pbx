//! Starting a call's transcription: the address the media engine is to dial, and the session that names
//! the call to whatever answers there.
//!
//! One trait method for both halves, deliberately. Looking up the organisation's transcriber and minting
//! the session that names this call to it are useless apart — an address with no session names no call,
//! and a session with no address is never dialled — so a caller that could do one without the other would
//! be a caller that can get it half right. It also leaves one thing for a test to script.
//!
//! The secret is **not** here and must not be: it is read only on the route a transcript arrives on, which
//! is the one place a credential is being checked. Nothing on the path that starts a transcription needs
//! it, so nothing on that path opens it.

use std::future::Future;
use std::pin::Pin;

use siphon_pbx_core::db::Database;
use siphon_pbx_core::{Error, TenantId, transcribers};

/// The address the media engine is to dial for this call, or `None` where the organisation has configured
/// no transcriber — which is the ordinary state and not a failure.
pub type StartFuture<'a> = Pin<Box<dyn Future<Output = Result<Option<String>, Error>> + Send + 'a>>;

/// How a call's transcription is started.
pub trait Transcription: Send + Sync + 'static {
    /// Open a session naming `sip_call_id` and answer the address to dial for it.
    ///
    /// `summarise` is the flow step's own setting and travels no further than the session: it is what the
    /// transcriber reads off its brief. It is a parameter here rather than a field of the transcriber
    /// because it is per call and per flow — a summary goes to a second provider, so transcribing is not
    /// agreeing to one.
    fn start<'a>(
        &'a self,
        tenant: &'a TenantId,
        sip_call_id: &'a str,
        summarise: bool,
    ) -> StartFuture<'a>;
}

/// Reads the transcriber and writes the session against the database.
pub struct DatabaseTranscription {
    database: Database,
}

impl DatabaseTranscription {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl Transcription for DatabaseTranscription {
    fn start<'a>(
        &'a self,
        tenant: &'a TenantId,
        sip_call_id: &'a str,
        summarise: bool,
    ) -> StartFuture<'a> {
        Box::pin(async move {
            // The address first. An organisation with none is answered before a session is minted, so a
            // call that is never going to be transcribed leaves no row behind.
            let Some(endpoint) = transcribers::endpoint(&self.database, tenant).await? else {
                return Ok(None);
            };
            let token = transcribers::open_session(
                &self.database,
                tenant,
                sip_call_id,
                summarise,
                jiff::Timestamp::now(),
            )
            .await?;
            Ok(Some(endpoint.for_call(&token)))
        })
    }
}
