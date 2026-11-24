//! Expiring data past its retention (recorded audio, finished uploads, captured SIP, voicemail; see
//! `siphon_pbx_core::retention_sweep`), and clearing the engine files nothing ever claimed.
//!
//! Two jobs, in one worker, because they are two halves of the same promise. A recording lives in two
//! places on its way in — the media engine writes a WAV onto the shared volume, and siphon-pbx imports
//! it into Postgres when the call ends — and a feature that bounds one and not the other does not bound
//! anything. The database rows are bounded by the retention policy, or by the deployment's configured window
//! where there is none; the files are bounded
//! because a file that is still there long after any call that could have produced it is one whose import
//! never happened, and nothing will ever come back for it.
//!
//! **Why this is not optional.** Recorded audio is roughly 960 KB a minute of call. A hundred recorded
//! three-minute calls a day is about 280 MB a day, so a deployment that records everything fills a small
//! disk in weeks. The sweep is what makes the feature safe to switch on, which is why its window has a
//! ceiling rather than being free text.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use siphon_pbx_api::Metrics;
use siphon_pbx_control::recordings::SIPREC_DIRECTORY_PREFIX;
use siphon_pbx_core::call_recordings;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::retention::Fallbacks;
use siphon_pbx_core::{instances, leader, message_waiting, retention_sweep, storage};

/// How often recordings past their window are deleted.
///
/// The same period the capture housekeeping uses. Retention is measured in days, so there is nothing to
/// be gained by sweeping more often, and a sweep reads and deletes from a table holding audio.
const SWEEP_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// How long an engine file may sit unclaimed on the volume before it is treated as abandoned.
///
/// An import takes seconds: it waits for the engine to finalise the file, reads it, stores it and
/// removes it. A day is three orders of magnitude more than that, so nothing here can race an import
/// that is merely slow. What it does clear is the files left by a siphon-pbx that stopped mid-call, which
/// would otherwise stay on the volume for ever — there is no row pointing at them and no call coming
/// back to claim them.
///
/// Deliberately generous rather than tight. Deleting an engine file that was about to be imported throws
/// away audio of a real conversation, and the cost of waiting a day is a few megabytes.
const ABANDONED_AFTER: Duration = Duration::from_secs(24 * 60 * 60);

/// The extensions of the files the media engine writes onto the volume, one for each `RecordingKind`.
const ENGINE_EXTENSIONS: [&str; 2] = ["opus", "wav"];

/// Sweep recordings past their retention window, as the leader, and engine files nothing came back for,
/// on every node. `registration` is this process.
///
/// Two tasks, because the two halves belong to different scopes. The rows are the deployment's, so one
/// node deletes them, the one holding the leader lease. The files are on the volume this node's own media
/// engine writes, which no other node can see, so every node clears its own.
pub fn sweep(
    database: Database,
    fallbacks: Fallbacks,
    directory: PathBuf,
    registration: instances::Registration,
    notifier: Option<Arc<message_waiting::Notifier>>,
    metrics: Arc<Metrics>,
) -> [tokio::task::JoinHandle<()>; 2] {
    let rows = tokio::spawn(async move {
        loop {
            let turn = match retention_sweep::run(
                &database,
                &registration,
                fallbacks,
                notifier.as_deref(),
                jiff::Timestamp::now(),
            )
            .await
            {
                Ok(Some(steps)) => {
                    metrics.retention_deleted(&steps);
                    for step in steps.iter().filter(|step| step.rows > 0) {
                        tracing::info!(
                            kind = step.kind.as_str(),
                            rows = step.rows,
                            bytes = step.bytes,
                            "deleted data past its retention"
                        );
                    }
                    // After the delete, so the number is what the deployment is holding now. It is the
                    // one figure that says what recording is costing a disk somebody has to size, and it
                    // is the deployment's, so the leader says it.
                    match call_recordings::stored_bytes(&database).await {
                        Ok(bytes) => tracing::info!(
                            stored_bytes = bytes,
                            "recorded audio held after the sweep"
                        ),
                        Err(error) => {
                            tracing::debug!(%error, "could not measure the recorded audio held");
                        }
                    }
                    // After the delete, for the same reason: the snapshot the Storage page and the gauge read is
                    // what the deployment holds once the sweep has run. A failed measurement keeps the last one.
                    if let Err(error) =
                        storage::refresh(&database, &registration, jiff::Timestamp::now()).await
                    {
                        tracing::warn!(%error, "what the deployment stores could not be measured");
                    }
                    leader::Turn::Ran
                }
                Ok(None) => leader::Turn::NotLeader,
                Err(error) => {
                    tracing::warn!(%error, "data past its retention could not be swept");
                    leader::Turn::Failed
                }
            };
            tokio::time::sleep(leader::wait_after(turn, SWEEP_EVERY)).await;
        }
    });
    let files = tokio::spawn(async move {
        loop {
            remove_abandoned_engine_files(&directory).await;
            tokio::time::sleep(SWEEP_EVERY).await;
        }
    });
    [rows, files]
}

/// Remove engine recordings on the volume that no import ever came back for.
///
/// Age is read from the file's own modification time rather than from anything we remember, because the
/// case this exists for is precisely a siphon-pbx that does not remember: one that stopped between the
/// engine finishing a file and the call's record being written.
async fn remove_abandoned_engine_files(directory: &std::path::Path) {
    remove_abandoned(directory, ABANDONED_AFTER).await;
}

/// [`remove_abandoned_engine_files`], with what counts as abandoned given, so a test can say "anything" and
/// "nothing yet" without waiting a day.
async fn remove_abandoned(directory: &std::path::Path, abandoned_after: Duration) {
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        Err(error) => {
            tracing::debug!(%error, directory = %directory.display(), "the recordings volume cannot be read");
            return;
        }
    };
    let mut removed = 0u64;
    let mut bytes = 0u64;
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(error) => {
                tracing::debug!(%error, "the recordings volume could not be listed to the end");
                break;
            }
        };
        let path = entry.path();
        let is_siprec_session = path
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|name| name.starts_with(SIPREC_DIRECTORY_PREFIX));
        if is_siprec_session {
            if let Some((files, size)) =
                remove_abandoned_siprec_session(&path, abandoned_after).await
            {
                removed += files;
                bytes += size;
            }
            continue;
        }
        // Both files the engine is asked to write: a call recording is Ogg Opus and a voicemail message a WAV.
        if !path
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|extension| ENGINE_EXTENSIONS.contains(&extension))
        {
            continue;
        }
        let Ok(metadata) = entry.metadata().await else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let Ok(modified) = metadata.modified() else {
            // Without a modification time there is no way to tell an abandoned file from a live one,
            // and guessing in the deleting direction is the wrong guess.
            continue;
        };
        let Ok(age) = modified.elapsed() else {
            // Modified in the future: a clock that moved, not an abandoned file.
            continue;
        };
        if age < abandoned_after {
            continue;
        }
        match tokio::fs::remove_file(&path).await {
            Ok(()) => {
                removed += 1;
                bytes += metadata.len();
            }
            Err(error) => {
                tracing::warn!(%error, path = %path.display(), "an abandoned engine recording could not be removed");
            }
        }
    }
    if removed > 0 {
        // Error rather than info: every one of these is audio that was captured and never stored, so
        // each is an import that failed silently at some point and nobody noticed.
        tracing::error!(
            removed,
            bytes,
            "removed engine recordings nothing ever imported; each was audio that was captured and lost"
        );
    }
}

/// Remove a SIPREC session's directory when it, and everything in it, has been left alone longer than
/// `abandoned_after`: the files of a session whose import never came, or whose import kept a file it could
/// not store. A session still recording writes into its directory, so it is never this old. Answers how many
/// files went and their size, or `None` when it was kept.
async fn remove_abandoned_siprec_session(
    session: &std::path::Path,
    abandoned_after: Duration,
) -> Option<(u64, u64)> {
    let old_enough = |metadata: &std::fs::Metadata| {
        metadata
            .modified()
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= abandoned_after)
    };
    let own = tokio::fs::symlink_metadata(session).await.ok()?;
    // A real directory only: a link named like one is not something this process made.
    if !own.is_dir() || !old_enough(&own) {
        return None;
    }
    let mut entries = tokio::fs::read_dir(session).await.ok()?;
    let (mut files, mut bytes) = (0u64, 0u64);
    while let Ok(Some(entry)) = entries.next_entry().await {
        let metadata = entry.metadata().await.ok()?;
        if !old_enough(&metadata) {
            return None;
        }
        files += 1;
        bytes += metadata.len();
    }
    match tokio::fs::remove_dir_all(session).await {
        Ok(()) => Some((files, bytes)),
        Err(error) => {
            tracing::warn!(%error, path = %session.display(), "an abandoned SIPREC session's recordings could not be removed");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of the test's own under the system temp directory, removed when dropped.
    struct Volume(std::path::PathBuf);
    impl Volume {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "siphon-pbx-retention-test-{}",
                siphon_pbx_core::password::random_hex(8).expect("random")
            ));
            std::fs::create_dir_all(&path).expect("volume");
            Self(path)
        }
    }
    impl Drop for Volume {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn session(volume: &Volume) -> std::path::PathBuf {
        let session = volume.0.join(format!(
            "{SIPREC_DIRECTORY_PREFIX}0123456789abcdef0123456789abcdef"
        ));
        std::fs::create_dir_all(&session).expect("session");
        std::fs::write(session.join("s-0.opus"), b"OggS").expect("file");
        session
    }

    #[tokio::test]
    async fn an_abandoned_siprec_session_is_removed_with_its_files() {
        let volume = Volume::new();
        let session = session(&volume);

        remove_abandoned(&volume.0, Duration::ZERO).await;

        assert!(!session.exists());
    }

    #[tokio::test]
    async fn a_siprec_session_still_inside_the_window_is_kept() {
        let volume = Volume::new();
        let session = session(&volume);

        remove_abandoned(&volume.0, ABANDONED_AFTER).await;

        assert!(session.join("s-0.opus").exists());
    }

    #[tokio::test]
    async fn an_abandoned_engine_file_is_removed_whatever_the_kind_it_was_written_as() {
        let volume = Volume::new();
        for name in ["call.opus", "message.wav"] {
            std::fs::write(volume.0.join(name), b"x").expect("file");
        }
        // The control: a file that is not an engine recording is left alone.
        std::fs::write(volume.0.join("notes.txt"), b"x").expect("file");

        remove_abandoned(&volume.0, Duration::ZERO).await;

        assert!(!volume.0.join("call.opus").exists());
        assert!(!volume.0.join("message.wav").exists());
        assert!(volume.0.join("notes.txt").exists());
    }

    #[tokio::test]
    async fn an_engine_file_still_inside_the_window_is_kept_for_both_kinds() {
        let volume = Volume::new();
        for name in ["call.opus", "message.wav"] {
            std::fs::write(volume.0.join(name), b"x").expect("file");
        }

        remove_abandoned(&volume.0, ABANDONED_AFTER).await;

        assert!(volume.0.join("call.opus").exists());
        assert!(volume.0.join("message.wav").exists());
    }

    #[tokio::test]
    async fn a_directory_that_is_not_a_siprec_session_is_left_alone() {
        let volume = Volume::new();
        let other = volume.0.join("prompts-cache");
        std::fs::create_dir_all(&other).expect("dir");
        std::fs::write(other.join("x.opus"), b"OggS").expect("file");
        // The control: a session beside it does go.
        let session = session(&volume);

        remove_abandoned(&volume.0, Duration::ZERO).await;

        assert!(other.join("x.opus").exists());
        assert!(!session.exists());
    }
}
