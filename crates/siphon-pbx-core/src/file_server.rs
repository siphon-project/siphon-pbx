//! A stub HTTPS file server on loopback, for tests of what fetches a prompt from a URL.
//!
//! It serves the fixture leaf `rsa-sha256` (SAN `127.0.0.1`, signed by `ca-rsa`), so a client trusts it
//! only through [`FileServer::destinations`], which admits private addresses and that CA. Each path is
//! answered from a [`Route`] the test sets, and every request is recorded with its headers, so a test can
//! assert what was sent (a conditional header, a bearer token) as well as what came back.
//!
//! Compiled only for tests and the `postgres-tests` feature, like [`crate::smtp_sink`].

// Test support, compiled only into test builds: a failure to set up the stub is the test failing.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls::ServerConfig;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::https::Destinations;

/// How a path is answered.
#[derive(Debug, Clone)]
pub enum Route {
    /// 200 with `body`, and the entity tag when there is one. A request whose `If-None-Match` names the
    /// tag gets 304.
    File {
        body: Vec<u8>,
        entity_tag: Option<String>,
    },
    /// A redirect with this status to `location`, written as given (absolute or relative).
    Redirect { status: u16, location: String },
    /// This status and no body.
    Status(u16),
}

/// One request the server read: its path and its headers, names lowercased.
#[derive(Debug, Clone)]
pub struct SeenRequest {
    pub path: String,
    pub headers: Vec<(String, String)>,
}

impl SeenRequest {
    /// The value of header `name` (lowercase), when it was sent.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(seen, _)| seen == name)
            .map(|(_, value)| value.as_str())
    }
}

#[derive(Default)]
struct State {
    routes: HashMap<String, Route>,
    requests: Vec<SeenRequest>,
}

/// The server. It runs until the test's runtime ends.
pub struct FileServer {
    address: SocketAddr,
    state: Arc<Mutex<State>>,
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/database-tls")
        .join(name)
}

impl FileServer {
    /// Start a server with no routes; every path answers 404 until one is set.
    pub async fn start() -> Self {
        let certificates = CertificateDer::pem_file_iter(fixture("rsa-sha256.crt"))
            .expect("the fixture leaf")
            .collect::<Result<Vec<_>, _>>()
            .expect("the fixture leaf");
        let key = PrivateKeyDer::from_pem_file(fixture("rsa-sha256.key")).expect("the fixture key");
        let config = ServerConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("protocol versions")
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .expect("a server config");
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the file server");
        let address = listener.local_addr().expect("the file server's address");
        let state = Arc::new(Mutex::new(State::default()));
        let shared = Arc::clone(&state);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let acceptor = acceptor.clone();
                let state = Arc::clone(&shared);
                tokio::spawn(async move {
                    if let Ok(stream) = acceptor.accept(stream).await {
                        answer(stream, &state).await;
                    }
                });
            }
        });
        Self { address, state }
    }

    /// The https URL of `path` on this server.
    pub fn url(&self, path: &str) -> String {
        format!("https://{}{path}", self.address)
    }

    /// Answer `path` with `route` from now on.
    pub fn set(&self, path: &str, route: Route) {
        self.state
            .lock()
            .expect("the file server's state")
            .routes
            .insert(path.to_owned(), route);
    }

    /// Every request read so far, in order.
    pub fn requests(&self) -> Vec<SeenRequest> {
        self.state
            .lock()
            .expect("the file server's state")
            .requests
            .clone()
    }

    /// The policy that reaches this server: private addresses admitted, `ca-rsa` trusted.
    pub fn destinations() -> Destinations {
        Destinations::configured(true, Some(&fixture("ca-rsa.crt"))).expect("the test policy")
    }
}

async fn answer<S>(mut stream: S, state: &Mutex<State>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut seen = Vec::new();
    let mut buffer = [0u8; 4096];
    while !seen.windows(4).any(|window| window == b"\r\n\r\n") {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return,
            Ok(count) => seen.extend_from_slice(&buffer[..count]),
        }
    }
    let request_head = String::from_utf8_lossy(&seen).into_owned();
    let mut lines = request_head.split("\r\n");
    let path = lines
        .next()
        .and_then(|line| line.split(' ').nth(1))
        .unwrap_or("/")
        .to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let request = SeenRequest { path, headers };
    let route = {
        let mut state = state.lock().expect("the file server's state");
        state.requests.push(request.clone());
        state.routes.get(&request.path).cloned()
    };
    let reply = match route {
        None => head_only(404, &[]),
        Some(Route::Status(status)) => head_only(status, &[]),
        Some(Route::Redirect { status, location }) => {
            head_only(status, &[("Location", location.as_str())])
        }
        Some(Route::File { body, entity_tag }) => {
            match (&entity_tag, request.header("if-none-match")) {
                (Some(tag), Some(sent)) if tag == sent => head_only(304, &[("ETag", tag.as_str())]),
                _ => {
                    let mut extra = vec![("Content-Type", "audio/wav")];
                    if let Some(tag) = &entity_tag {
                        extra.push(("ETag", tag.as_str()));
                    }
                    let mut bytes = head(200, &extra, body.len());
                    bytes.extend_from_slice(&body);
                    bytes
                }
            }
        }
    };
    let _ = stream.write_all(&reply).await;
    let _ = stream.shutdown().await;
}

fn head(status: u16, headers: &[(&str, &str)], length: usize) -> Vec<u8> {
    let mut text = format!("HTTP/1.1 {status} Stub\r\n");
    for (name, value) in headers {
        text.push_str(&format!("{name}: {value}\r\n"));
    }
    text.push_str(&format!(
        "Content-Length: {length}\r\nConnection: close\r\n\r\n"
    ));
    text.into_bytes()
}

fn head_only(status: u16, headers: &[(&str, &str)]) -> Vec<u8> {
    head(status, headers, 0)
}
