//! Giving the media engine a prompt to play.
//!
//! The engine plays a prompt from a file it opens itself, so a prompt is written once onto the private
//! volume siphon-pbx and the engine share and afterwards named by its path. Nothing carries the audio
//! per call.
//!
//! That is not only cheaper, it is the only thing that works for a prompt of any size. The other
//! source the control plane offers is an inline blob, and a blob cannot carry a real prompt: siphon-sip
//! re-encodes it for the engine's control connection, where the bytes are serialised as a JSON array
//! of decimal numbers (about 3.3 characters per byte) against a hard 1 MiB frame ceiling. That puts the
//! largest playable prompt at roughly 318 KB of WAV — under four seconds at 44.1 kHz — and the ceiling
//! moves with the byte values, so the same prompt re-recorded can cross it. Over it, the verb is
//! refused and the call ends as a flow error. A file has no such limit; the engine's own prompt cache
//! keeps it decoded besides. The blob ceiling is written up as siphon-rtp R4.
//!
//! Files are named by the SHA-256 of the audio, which Postgres stores beside it, so:
//!   * playing a prompt the engine already holds reads one small row and no audio at all;
//!   * replacing a prompt's audio writes a new file rather than mutating one being played;
//!   * nothing has to invalidate anything.
//!
//! What that leaves is files no prompt refers to any more, once audio is replaced or a prompt deleted.
//! [`sweep`] removes exactly those, and the controller runs it before it takes calls.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::prompts;
use siphon_pbx_flow::ids::PromptId;

/// The path the media engine plays a prompt from, once it is there.
pub type PromptFileFuture<'a> =
    Pin<Box<dyn Future<Output = Result<String, siphon_pbx_core::Error>> + Send + 'a>>;

/// Puts the audio a flow's `Play` refers to where the media engine can open it.
pub trait PromptSource: Send + Sync + 'static {
    /// The path the engine should play this prompt from, written there first if it is not already.
    fn file<'a>(&'a self, tenant: &'a TenantId, prompt: &'a PromptId) -> PromptFileFuture<'a>;
    /// The path of the beep that tells a caller a recording has begun. Generated rather than uploaded,
    /// and the same for every organisation, so it is one file under a reserved name.
    fn beep(&self) -> PromptFileFuture<'_>;
}

/// The one file in the store that is not named by a prompt's digest, so the one name [`sweep`] keeps
/// whatever the database says. A digest name is 64 hex characters, so the two cannot be confused.
const BEEP_FILE: &str = "beep.wav";

/// Writes prompt audio from the database onto the volume the media engine reads.
#[derive(Clone)]
pub struct DatabasePrompts {
    database: Database,
    directory: PathBuf,
}

impl DatabasePrompts {
    pub fn new(database: Database, directory: PathBuf) -> Self {
        Self {
            database,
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

/// Where a prompt with this digest lives.
fn prompt_path(directory: &Path, digest: &str) -> PathBuf {
    directory.join(format!("{digest}.wav"))
}

/// Distinguishes one write from every other, so no two ever share a temporary file.
static WRITE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Write `wav` to `path` so that nothing ever opens a partly written prompt: into a temporary file
/// beside it, then renamed, which is atomic within one directory.
///
/// Every write gets a temporary name of its own — the process id and a counter — rather than one per
/// prompt. Two calls entering the same block at the same moment both write the same prompt the first
/// time, and sharing a temporary file would let one rename it into place while the other was still
/// filling it: a prompt truncated mid-write, played to a caller, and correct ever after. Per write,
/// every rename has a complete file behind it and the last one wins with the same bytes. The process id
/// keeps two controllers sharing the volume (a restart overlapping its predecessor) apart as well.
async fn write_once(path: &Path, digest: &str, wav: &[u8]) -> Result<(), siphon_pbx_core::Error> {
    let Some(directory) = path.parent() else {
        return Err(io_error(
            "prompt directory",
            "the prompt path has no parent",
        ));
    };
    tokio::fs::create_dir_all(directory)
        .await
        .map_err(|error| io_error("prompt directory", error))?;
    let attempt = WRITE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let partial = directory.join(format!(
        ".{digest}.{}-{attempt}.partial",
        std::process::id()
    ));
    let written = async {
        tokio::fs::write(&partial, wav).await?;
        tokio::fs::rename(&partial, path).await
    }
    .await;
    if written.is_err() {
        // The rename never happened, so this file is nothing but litter; the sweep would not know it.
        let _ = tokio::fs::remove_file(&partial).await;
    }
    written.map_err(|error| io_error("prompt audio", error))
}

impl PromptSource for DatabasePrompts {
    fn file<'a>(&'a self, tenant: &'a TenantId, prompt: &'a PromptId) -> PromptFileFuture<'a> {
        Box::pin(async move {
            let digest = prompts::digest(&self.database, tenant, prompt).await?;
            let path = prompt_path(&self.directory, &digest);
            // Named by its content, so a file of the right length under that name IS this audio. Any
            // other outcome (absent, a length that cannot be it, unreadable) writes it again.
            let present = matches!(
                tokio::fs::metadata(&path).await,
                Ok(metadata) if metadata.is_file() && metadata.len() > 0
            );
            if !present {
                let audio = prompts::audio(&self.database, tenant, prompt).await?;
                write_once(&path, &audio.digest, &audio.wav).await?;
            }
            Ok(path.to_string_lossy().into_owned())
        })
    }

    fn beep(&self) -> PromptFileFuture<'_> {
        Box::pin(async move {
            let path = self.directory.join(BEEP_FILE);
            let beep = crate::recordings::beep();
            // Written every time it is missing or the wrong length, since unlike a prompt it is not
            // named by its content: a beep this build generates differently must replace the old one.
            let present = matches!(
                tokio::fs::metadata(&path).await,
                Ok(metadata) if metadata.is_file() && metadata.len() == beep.len() as u64
            );
            if !present {
                write_once(&path, "beep", &beep).await?;
            }
            Ok(path.to_string_lossy().into_owned())
        })
    }
}

/// Remove every prompt file in `directory` that no prompt's audio hashes to, and every temporary file
/// a killed write left behind. Returns how many files went.
///
/// Run before taking calls rather than when a prompt changes: the store is a cache of the database, so
/// what belongs in it is a question with one answer at any moment, and nothing has to be invalidated.
///
/// It cannot take a file out from under a call, including a call on another controller sharing the
/// volume during a rolling upgrade, and that falls out of naming files by content rather than from any
/// locking: a path is only ever handed to the engine after its digest has been read from `prompts`, so a
/// file in flight is by construction one a prompt still hashes to, which is exactly what this keeps. The
/// only file it can remove is one no play can be about to name.
pub async fn sweep(database: &Database, directory: &Path) -> Result<usize, siphon_pbx_core::Error> {
    let mut wanted: std::collections::HashSet<String> = prompts::digests(database)
        .await?
        .into_iter()
        .map(|digest| format!("{digest}.wav"))
        .collect();
    wanted.insert(BEEP_FILE.to_owned());
    let mut entries = match tokio::fs::read_dir(directory).await {
        Ok(entries) => entries,
        // Nothing has been played yet, so there is nothing to sweep.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(error) => return Err(io_error("prompt directory", error)),
    };
    let mut removed = 0;
    while let Some(entry) = entries
        .next_entry()
        .await
        .map_err(|error| io_error("prompt directory", error))?
    {
        let name = entry.file_name().to_string_lossy().into_owned();
        if wanted.remove(&name) {
            continue;
        }
        match tokio::fs::remove_file(entry.path()).await {
            Ok(()) => removed += 1,
            // Something else got there first, or it is a directory: either way it is not ours to
            // account for, and a prompt that cannot be removed must not stop the controller starting.
            Err(error) => tracing::warn!(
                file = %name,
                %error,
                "a file in the prompt store could not be removed"
            ),
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A directory of its own per test, removed with its contents afterwards.
    struct TemporaryDirectory(PathBuf);

    impl TemporaryDirectory {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir()
                .join(format!("siphon-pbx-prompts-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create the test directory");
            Self(path)
        }
    }

    impl Drop for TemporaryDirectory {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn a_prompt_file_is_named_by_its_digest_and_nothing_else() {
        assert_eq!(
            prompt_path(Path::new("/prompts"), DIGEST),
            PathBuf::from(format!("/prompts/{DIGEST}.wav"))
        );
    }

    #[tokio::test]
    async fn a_prompt_appears_whole_or_not_at_all() {
        let directory = TemporaryDirectory::new("whole");
        let path = prompt_path(&directory.0, DIGEST);
        write_once(&path, DIGEST, b"RIFF....WAVE")
            .await
            .expect("write the prompt");
        assert_eq!(std::fs::read(&path).expect("read it back"), b"RIFF....WAVE");
        // Nothing partial is left beside it, so the sweep has nothing to account for.
        let leftovers: Vec<_> = std::fs::read_dir(&directory.0)
            .expect("list the directory")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".partial"))
            .collect();
        assert!(leftovers.is_empty(), "left {leftovers:?} behind");
    }

    #[tokio::test]
    async fn writing_a_prompt_again_replaces_it_rather_than_appending() {
        let directory = TemporaryDirectory::new("again");
        let path = prompt_path(&directory.0, DIGEST);
        write_once(&path, DIGEST, b"first").await.expect("first");
        write_once(&path, DIGEST, b"second longer")
            .await
            .expect("second");
        assert_eq!(
            std::fs::read(&path).expect("read it back"),
            b"second longer"
        );
    }

    #[tokio::test]
    async fn a_missing_directory_is_created_on_the_way() {
        let directory = TemporaryDirectory::new("missing");
        let nested = directory.0.join("store");
        let path = prompt_path(&nested, DIGEST);
        write_once(&path, DIGEST, b"audio").await.expect("write it");
        assert!(path.is_file());
    }

    /// Two calls entering the same block at the same moment both write the same prompt the first time.
    /// Each write must be its own temporary file, or one can rename a file the other is still filling
    /// and a caller hears a truncated prompt — once, and never again, which is the worst kind.
    // On real threads, so the writes overlap inside the filesystem calls and not only at await points.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn concurrent_writes_of_one_prompt_never_leave_a_short_file() {
        let directory = TemporaryDirectory::new("concurrent");
        let path = prompt_path(&directory.0, DIGEST);
        // Large enough that a write takes more than one syscall's worth of time to land.
        let audio: Vec<u8> = (0..512 * 1024).map(|byte| byte as u8).collect();
        let mut writes = tokio::task::JoinSet::new();
        for _ in 0..8 {
            let path = path.clone();
            let audio = audio.clone();
            writes.spawn(async move { write_once(&path, DIGEST, &audio).await });
        }
        while let Some(joined) = writes.join_next().await {
            joined.expect("the write task runs").expect("it succeeds");
        }
        assert_eq!(std::fs::read(&path).expect("read it back"), audio);
        // Every temporary file was either renamed or removed, so the sweep has nothing to account for.
        let leftovers: Vec<_> = std::fs::read_dir(&directory.0)
            .expect("list the directory")
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".partial"))
            .collect();
        assert!(leftovers.is_empty(), "left {leftovers:?} behind");
    }
}
