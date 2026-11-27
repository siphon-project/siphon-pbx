//! TLS, and optionally mutual TLS, for the XCAP listener.
//!
//! [`server_config`] turns the three files of [`crate::config::XcapConfig`] into a rustls server
//! configuration, refusing each way they can be wrong by naming the variable at fault. [`accept`] then runs
//! the accept loop: handshakes happen on tasks of their own, so a client that opens a connection and says
//! nothing holds up nobody, and only connections that completed the handshake (and so, with a client CA,
//! presented a certificate chaining to it) are handed on.
//!
//! The source network and bearer token checks are not here and are not weakened by TLS being on: they sit
//! in the XCAP router, which sees the same peer address either way.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::RootCertStore;
pub use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::crypto::ring::default_provider;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio_rustls::rustls::server::WebPkiClientVerifier;
use tokio_rustls::server::TlsStream;

use crate::config::{ConfigError, environment};

/// How long a client has to finish the handshake.
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(10);
/// How many handshakes may be in flight at once. Past it, accepting waits, so a flood of half-open
/// connections costs the flood's sender and not this process.
const HANDSHAKES_IN_FLIGHT: usize = 128;
/// How many completed connections wait for the server to pick them up.
const BACKLOG: usize = 64;

fn invalid(variable: &str, reason: impl std::fmt::Display) -> ConfigError {
    ConfigError::Invalid(format!("{variable}: {reason}"))
}

fn certificates(variable: &str, path: &Path) -> Result<Vec<CertificateDer<'static>>, ConfigError> {
    let certificates = CertificateDer::pem_file_iter(path)
        .and_then(|certificates| certificates.collect::<Result<Vec<_>, _>>())
        .map_err(|error| invalid(variable, format!("cannot read {}: {error}", path.display())))?;
    if certificates.is_empty() {
        return Err(invalid(
            variable,
            format!("{} holds no certificate", path.display()),
        ));
    }
    Ok(certificates)
}

/// The server's TLS settings: `certificate_file` and `key_file` identify it, and a `client_ca_file`, when
/// given, makes a client certificate chaining to one of its authorities mandatory. HTTP/1.1 only, as the
/// listener speaks no other.
pub fn server_config(
    certificate_file: &Path,
    key_file: &Path,
    client_ca_file: Option<&Path>,
) -> Result<ServerConfig, ConfigError> {
    let chain = certificates(environment::XCAP_TLS_CERT_FILE, certificate_file)?;
    let key = PrivateKeyDer::from_pem_file(key_file).map_err(|error| {
        invalid(
            environment::XCAP_TLS_KEY_FILE,
            format!(
                "cannot read a private key from {}: {error}",
                key_file.display()
            ),
        )
    })?;
    let provider = Arc::new(default_provider());
    let builder = ServerConfig::builder_with_provider(Arc::clone(&provider))
        .with_safe_default_protocol_versions()
        .map_err(|error| invalid(environment::XCAP_TLS_CERT_FILE, error))?;
    let builder = match client_ca_file {
        None => builder.with_no_client_auth(),
        Some(path) => {
            let mut roots = RootCertStore::empty();
            for authority in certificates(environment::XCAP_TLS_CLIENT_CA_FILE, path)? {
                roots.add(authority).map_err(|error| {
                    invalid(
                        environment::XCAP_TLS_CLIENT_CA_FILE,
                        format!(
                            "{} holds a certificate that cannot be a trust anchor: {error}",
                            path.display()
                        ),
                    )
                })?;
            }
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .map_err(|error| invalid(environment::XCAP_TLS_CLIENT_CA_FILE, error))?;
            builder.with_client_cert_verifier(verifier)
        }
    };
    let mut config = builder.with_single_cert(chain, key).map_err(|error| {
        invalid(
            environment::XCAP_TLS_KEY_FILE,
            format!(
                "the key in {} does not go with the certificate in {}: {error}",
                key_file.display(),
                certificate_file.display()
            ),
        )
    })?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(config)
}

/// Accept TCP connections on `listener` and finish the TLS handshake of each on its own task. The receiver
/// yields the connections that completed it, with their peer addresses; one that did not (no client
/// certificate, the wrong authority, a plain-text client, a stall past the deadline) is logged and dropped.
/// The loop ends when the receiver is dropped.
pub fn accept(
    listener: TcpListener,
    config: Arc<ServerConfig>,
) -> mpsc::Receiver<(TlsStream<TcpStream>, SocketAddr)> {
    let (sender, receiver) = mpsc::channel(BACKLOG);
    let acceptor = TlsAcceptor::from(config);
    let permits = Arc::new(Semaphore::new(HANDSHAKES_IN_FLIGHT));
    tokio::spawn(async move {
        loop {
            let permit = match Arc::clone(&permits).acquire_owned().await {
                Ok(permit) => permit,
                Err(_) => return,
            };
            let accepted = tokio::select! {
                accepted = listener.accept() => accepted,
                () = sender.closed() => return,
            };
            let (stream, peer) = match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    tracing::error!(%error, "the XCAP listener could not accept a connection");
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let acceptor = acceptor.clone();
            let sender = sender.clone();
            tokio::spawn(async move {
                let handshake =
                    tokio::time::timeout(HANDSHAKE_DEADLINE, acceptor.accept(stream)).await;
                drop(permit);
                match handshake {
                    Ok(Ok(stream)) => {
                        // A closed channel means the server is gone: nothing to report.
                        let _ = sender.send((stream, peer)).await;
                    }
                    Ok(Err(error)) => {
                        tracing::warn!(%peer, %error, "an XCAP TLS handshake was refused");
                    }
                    Err(_) => {
                        tracing::warn!(%peer, "an XCAP TLS handshake did not finish in time");
                    }
                }
            });
        }
    });
    receiver
}
