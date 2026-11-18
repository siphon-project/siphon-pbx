//! Asking an announcement endpoint for the audio of a remote announcement block, and giving the media engine
//! a file to play it from.
//!
//! The trait is the seam the actor's tests use, so a test never opens a socket: [`AnnouncementSource::reach`]
//! reads the endpoint for the call's own organisation, [`AnnouncementSource::audio`] makes the one request,
//! and the actor in between builds the context the endpoint's own setting allows, so the call's facts never
//! leave the actor.
//!
//! What comes back is played from a file in `remote/` under the prompt store, because the engine plays a file
//! it opens itself. Unlike a prompt, that audio is not kept: it is per call, so the file is named at random,
//! removed when the call is done with it ([`AnnouncementSource::discard`]), and any that a crashed controller
//! left behind are swept ([`crate::prompts::sweep`]).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

use siphon_pbx_core::announcement_endpoints::{self, Reached};
use siphon_pbx_core::https::Destinations;
use siphon_pbx_core::remote_audio::{self, AnnouncementRequest, RemoteAudioError};
use siphon_pbx_core::seal::MasterKey;
use siphon_pbx_core::{AnnouncementEndpointId, TenantId, db::Database};

use crate::prompts::{PromptFileFuture, REMOTE_DIRECTORY};

/// The endpoint's settings for a call, or `None` where the organisation has no such endpoint.
pub type ReachFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<Reached>, siphon_pbx_core::Error>> + Send + 'a>>;

/// What the endpoint answered with, as it came: not yet checked to be audio.
pub type AudioFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<u8>, RemoteAudioError>> + Send + 'a>>;

/// Nothing to wait for.
pub type DiscardFuture<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

/// Where a remote announcement's audio comes from and where it is put to be played.
pub trait AnnouncementSource: Send + Sync + 'static {
    /// How to ask this endpoint of `tenant`, its signing secret opened. `None` where the organisation has no such
    /// endpoint, which is one deleted between a call starting and reaching its block.
    fn reach<'a>(
        &'a self,
        tenant: &'a TenantId,
        endpoint: &'a siphon_pbx_flow::ids::AnnouncementEndpointId,
    ) -> ReachFuture<'a>;
    /// Ask once, within the deadline and under the operator's rules about where an endpoint may be.
    fn audio<'a>(
        &'a self,
        reached: &'a Reached,
        request: &'a AnnouncementRequest,
    ) -> AudioFuture<'a>;
    /// Write checked audio where the media engine reads it, and say where.
    fn store<'a>(&'a self, wav: &'a [u8]) -> PromptFileFuture<'a>;
    /// Remove a file [`AnnouncementSource::store`] wrote. A file that is already gone is not a problem.
    fn discard<'a>(&'a self, path: &'a str) -> DiscardFuture<'a>;
}

/// Reads endpoints from the database and asks them under the operator's [`Destinations`].
#[derive(Clone)]
pub struct DatabaseAnnouncements {
    database: Database,
    key: Option<Arc<MasterKey>>,
    destinations: Arc<Destinations>,
    directory: PathBuf,
}

impl DatabaseAnnouncements {
    /// `destinations` is the one the process built from its configuration, the same value the API tests an
    /// endpoint under; `directory` is the prompt store the media engine reads.
    pub fn new(
        database: Database,
        key: Option<Arc<MasterKey>>,
        destinations: Arc<Destinations>,
        directory: PathBuf,
    ) -> Self {
        Self {
            database,
            key,
            destinations,
            directory,
        }
    }
}

fn io_error(what: &'static str, error: impl std::fmt::Display) -> siphon_pbx_core::Error {
    siphon_pbx_core::Error::Corrupt {
        what,
        reason: error.to_string(),
    }
}

impl AnnouncementSource for DatabaseAnnouncements {
    fn reach<'a>(
        &'a self,
        tenant: &'a TenantId,
        endpoint: &'a siphon_pbx_flow::ids::AnnouncementEndpointId,
    ) -> ReachFuture<'a> {
        Box::pin(async move {
            announcement_endpoints::for_call(
                &self.database,
                self.key.as_deref(),
                tenant,
                &AnnouncementEndpointId::new(endpoint.as_str()),
            )
            .await
        })
    }

    fn audio<'a>(
        &'a self,
        reached: &'a Reached,
        request: &'a AnnouncementRequest,
    ) -> AudioFuture<'a> {
        Box::pin(async move {
            // The actor takes the unavailable port before asking an endpoint with no secret; this is the
            // same rule held where the request is made, so no caller can send an unsigned one.
            let Some(signing_secret) = &reached.signing_secret else {
                return Err(RemoteAudioError::Unsigned {
                    host: reached.host(),
                });
            };
            remote_audio::request_audio(&reached.url, signing_secret, request, &self.destinations)
                .await
        })
    }

    fn store<'a>(&'a self, wav: &'a [u8]) -> PromptFileFuture<'a> {
        Box::pin(async move {
            let directory = self.directory.join(REMOTE_DIRECTORY);
            tokio::fs::create_dir_all(&directory)
                .await
                .map_err(|error| io_error("remote announcement directory", error))?;
            let name = siphon_pbx_core::password::random_hex(16)?;
            let path = directory.join(format!("{name}.wav"));
            tokio::fs::write(&path, wav)
                .await
                .map_err(|error| io_error("remote announcement audio", error))?;
            Ok(path.to_string_lossy().into_owned())
        })
    }

    fn discard<'a>(&'a self, path: &'a str) -> DiscardFuture<'a> {
        Box::pin(async move {
            match tokio::fs::remove_file(path).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                // Not the call's problem, and not silent: the sweep at the next start takes what is left.
                Err(error) => tracing::warn!(
                    %error,
                    "a remote announcement's audio file could not be removed"
                ),
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stored_audio_is_a_file_of_its_own_and_discarding_it_removes_only_that_file() {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-announcements-{}-{}",
            std::process::id(),
            siphon_pbx_core::password::random_hex(4).expect("random")
        ));
        let _ = std::fs::remove_dir_all(&directory);
        let source = DatabaseAnnouncements::new(
            Database::new(
                &serde_json::from_value::<siphon_pbx_core::config::DatabaseConfig>(
                    serde_json::json!({}),
                )
                .expect("a default database configuration"),
            )
            .expect("a pool that has not connected"),
            None,
            Arc::new(Destinations::public()),
            directory.clone(),
        );
        let first = source.store(b"first").await.expect("store");
        let second = source.store(b"second").await.expect("store");
        assert_ne!(first, second, "two calls never share a file");
        assert!(first.starts_with(&*directory.join(REMOTE_DIRECTORY).to_string_lossy()));
        assert_eq!(std::fs::read(&first).expect("read"), b"first");
        source.discard(&first).await;
        assert!(!std::path::Path::new(&first).exists());
        assert_eq!(std::fs::read(&second).expect("read"), b"second");
        source.discard(&first).await;
        let _ = std::fs::remove_dir_all(&directory);
    }
}
