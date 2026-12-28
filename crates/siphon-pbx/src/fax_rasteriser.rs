//! `siphon-pbx fax-rasteriser serve --socket <path>`: the sidecar that draws uploaded PDFs for faxing.
//!
//! It is meant to run in its own container (`deploy/fax-rasteriser/Dockerfile`) with no network at all:
//! the only way in is the Unix socket, on a volume shared with siphon-pbx. The protocol, the limits and
//! the drawing itself are in `siphon_pbx_core::fax::rasteriser` and `rasteriser_server`.

use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

use siphon_pbx_core::fax::rasteriser_server::{Rasteriser, serve};
use tracing_subscriber::EnvFilter;

use crate::logging;

/// Run the rasteriser on `socket` until it is told to stop.
pub fn run(socket: &Path) -> ExitCode {
    let log_format = match siphon_pbx_core::logging::LogFormat::from_environment() {
        Ok(format) => format,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    let subscriber = logging::subscriber(
        log_format,
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        Arc::new(siphon_pbx_core::system::logs::LogRing::default()),
        std::io::stdout,
    );
    if let Err(error) = tracing::subscriber::set_global_default(subscriber) {
        eprintln!("cannot install the log subscriber: {error}");
        return ExitCode::FAILURE;
    }
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "cannot start the async runtime");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(listen(socket)) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            tracing::error!(socket = %socket.display(), "{message}");
            ExitCode::FAILURE
        }
    }
}

async fn listen(socket: &Path) -> Result<(), String> {
    let (listener, identity, _lock) = prepare(socket)?;
    let listener = tokio::net::UnixListener::from_std(listener)
        .map_err(|error| format!("cannot listen on the socket: {error}"))?;
    let rasteriser = Rasteriser::new(std::env::temp_dir());
    tracing::info!(socket = %socket.display(), "the fax rasteriser is listening");
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| format!("cannot watch for SIGTERM: {error}"))?;
    let outcome = tokio::select! {
        served = serve(listener, rasteriser) => {
            served.map_err(|error| format!("the socket stopped accepting: {error}"))
        }
        _ = terminate.recv() => Ok(()),
        _ = tokio::signal::ctrl_c() => Ok(()),
    };
    release(socket, identity);
    tracing::info!("the fax rasteriser stopped");
    outcome
}

/// The file a socket is, by device and inode, so the one this process made can be told from another.
type Identity = (u64, u64);

fn identity(path: &Path) -> Option<Identity> {
    use std::os::unix::fs::MetadataExt;
    std::fs::symlink_metadata(path)
        .ok()
        .map(|metadata| (metadata.dev(), metadata.ino()))
}

/// Bind `socket`, replacing a socket left by a run that has gone. A socket something still answers on is
/// another rasteriser's, and anything that is not a socket is not ours: both are refused.
///
/// The returned lock, `<socket>.lock`, is held for as long as this process serves. Two rasterisers
/// starting together could otherwise both find the old socket dead, and the second remove the one the
/// first had just bound.
fn prepare(
    socket: &Path,
) -> Result<(std::os::unix::net::UnixListener, Identity, std::fs::File), String> {
    let lock_path = socket.with_extension("lock");
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(|error| format!("cannot open the lock beside the socket: {error}"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => {
            return Err("another fax rasteriser holds the socket's lock".to_owned());
        }
        Err(std::fs::TryLockError::Error(error)) => {
            return Err(format!("cannot take the lock beside the socket: {error}"));
        }
    }
    match std::fs::symlink_metadata(socket) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            match std::os::unix::net::UnixStream::connect(socket) {
                Ok(_) => return Err("another fax rasteriser is listening on the socket".to_owned()),
                Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => {
                    std::fs::remove_file(socket)
                        .map_err(|error| format!("cannot remove the old socket: {error}"))?;
                }
                Err(error) => {
                    return Err(format!("cannot tell whether the socket is in use: {error}"));
                }
            }
        }
        Ok(_) => return Err("something other than a socket is at the socket path".to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot inspect the socket path: {error}")),
    }
    let listener = std::os::unix::net::UnixListener::bind(socket)
        .map_err(|error| format!("cannot listen on the socket: {error}"))?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("cannot listen on the socket: {error}"))?;
    let made = identity(socket).ok_or("the socket vanished as it was made")?;
    Ok((listener, made, lock))
}

/// Remove `socket` on the way out, if it is still the one this process made.
fn release(socket: &Path, made: Identity) {
    if identity(socket) != Some(made) {
        tracing::warn!(socket = %socket.display(), "the socket is no longer this process's; left in place");
        return;
    }
    if let Err(error) = std::fs::remove_file(socket) {
        tracing::warn!(%error, "cannot remove the socket on the way out");
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::unwrap_used)]

    use super::*;

    /// A fresh directory for a test's socket. Under the system temporary directory, since a socket path
    /// is limited to about a hundred bytes; nothing large goes in it.
    fn directory(name: &str) -> std::path::PathBuf {
        let path = std::env::temp_dir().join(format!("fax-socket-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir(&path).unwrap();
        path
    }

    #[test]
    fn a_socket_left_by_a_run_that_has_gone_is_replaced() {
        let directory = directory("stale");
        let socket = directory.join("socket");
        drop(std::os::unix::net::UnixListener::bind(&socket).unwrap());
        assert!(socket.exists(), "the old run's socket is still there");
        let (_listener, made, _lock) = prepare(&socket).unwrap();
        assert_eq!(identity(&socket), Some(made));
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_socket_another_rasteriser_answers_on_is_left_alone() {
        let directory = directory("live");
        let socket = directory.join("socket");
        let live = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        let before = identity(&socket);
        assert!(
            prepare(&socket)
                .unwrap_err()
                .contains("another fax rasteriser")
        );
        assert_eq!(identity(&socket), before, "the live socket is untouched");
        drop(live);
        // Positive control: once nothing answers, the same path is taken.
        assert!(prepare(&socket).is_ok());
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_file_that_is_not_a_socket_is_refused() {
        let directory = directory("file");
        let socket = directory.join("socket");
        std::fs::write(&socket, b"not a socket").unwrap();
        assert!(
            prepare(&socket)
                .unwrap_err()
                .contains("other than a socket")
        );
        assert_eq!(std::fs::read(&socket).unwrap(), b"not a socket");
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn only_the_socket_this_process_made_is_removed_on_the_way_out() {
        let directory = directory("release");
        let socket = directory.join("socket");
        let (first, made, first_lock) = prepare(&socket).unwrap();
        drop((first, first_lock));
        // Another run replaced it meanwhile.
        let (_second, replaced, _lock) = prepare(&socket).unwrap();
        release(&socket, made);
        assert_eq!(
            identity(&socket),
            Some(replaced),
            "the other run's socket stays"
        );
        release(&socket, replaced);
        assert!(
            !socket.exists(),
            "positive control: its own socket is removed"
        );
        std::fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn a_second_rasteriser_starting_beside_a_running_one_is_refused_by_the_lock() {
        let directory = directory("lock");
        let socket = directory.join("socket");
        let (listener, made, lock) = prepare(&socket).unwrap();
        // Even with the first's socket gone quiet, the lock alone refuses the second.
        drop(listener);
        assert!(prepare(&socket).unwrap_err().contains("lock"));
        assert_eq!(
            identity(&socket),
            Some(made),
            "the first's socket is untouched"
        );
        drop(lock);
        // Positive control: once the first has gone, the second starts.
        assert!(prepare(&socket).is_ok());
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
