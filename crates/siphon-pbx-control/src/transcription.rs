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
use std::sync::Arc;

use siphon_pbx_core::db::Database;
use siphon_pbx_core::voice_bots::{Reach, VoiceRuntime};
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
    /// The deployment's own runtime, where a transcriber of the hosted kind is reached. `None` where the
    /// voice overlay is not deployed, and then such a transcriber cannot be reached at all — which is a
    /// refusal naming what is missing rather than a transcription that looks started.
    ///
    /// The same runtime a hosted voice bot is reached at, held here the same way
    /// `resolve::DatabaseResolver` holds it, because it is one process serving both jobs.
    runtime: Option<Arc<VoiceRuntime>>,
}

impl DatabaseTranscription {
    pub fn new(database: Database, runtime: Option<Arc<VoiceRuntime>>) -> Self {
        Self { database, runtime }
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
            // How it is reached first. An organisation with no transcriber is answered before a session is
            // minted, so a call that is never going to be transcribed leaves no row behind.
            let Some(reach) = transcribers::reach(&self.database, tenant).await? else {
                return Ok(None);
            };
            // Refused before the session as well, for the same reason: a hosted transcriber on a
            // deployment that runs none is configuration that cannot be served, and minting a token for it
            // would leave a row naming a call nothing will ever post for. Creating one is refused up
            // front, so this is the dump-restored case rather than the ordinary one.
            if matches!(reach, Reach::HostedRuntime) && self.runtime.is_none() {
                return Err(Error::Conflict(
                    "this organisation's transcriber is one this PBX runs, and this deployment runs none: the voice runtime is not configured".to_owned(),
                ));
            }
            let token = transcribers::open_session(
                &self.database,
                tenant,
                sip_call_id,
                summarise,
                jiff::Timestamp::now(),
            )
            .await?;
            Ok(Some(match (reach, &self.runtime) {
                (Reach::At(endpoint), _) => endpoint.for_call(&token),
                // The runtime's own address, and the route that says this session is a transcription
                // rather than a conversation: one runtime serves both and reads which off the address.
                (Reach::HostedRuntime, Some(runtime)) => runtime.for_transcription(&token),
                // Unreachable: the same condition was refused above, before the session was opened. Said
                // as an error rather than an `unwrap`, because a refactor that moved the check would
                // otherwise turn into a panic on a live call.
                (Reach::HostedRuntime, None) => {
                    return Err(Error::Conflict(
                        "this organisation's transcriber is one this PBX runs, and this deployment runs none"
                            .to_owned(),
                    ));
                }
            }))
        })
    }
}
