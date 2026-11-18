//! A stub HTTPS endpoint on loopback, for tests of what asks a remote endpoint for audio.
//!
//! It serves the fixture leaf `rsa-sha256` (SAN `127.0.0.1`, signed by `ca-rsa`), so a client trusts it
//! only through [`FileServer::destinations`], which admits private addresses and that CA. Each path is
//! answered from a [`Route`] the test sets, and every request is recorded with its method, headers and
//! body, so a test can assert what was sent (the call's context, a bearer token) as well as what came
//! back.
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
    /// 200 with `body` as `audio/wav`.
    Audio(Vec<u8>),
    /// A redirect with this status to `location`.
    Redirect { status: u16, location: String },
    /// This status and no body.
    Status(u16),
    /// Read the request and never answer, for a deadline.
    Silent,
    /// 200 with `body` as `application/json`.
    Json(Vec<u8>),
    /// Whatever the function makes of the request, for an endpoint whose answer depends on what it was
    /// asked (an identity provider's token endpoint).
    Respond(Responder),
}

/// What a [`Route::Respond`] sends back: a status, a content type and a body.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub content_type: &'static str,
    pub body: Vec<u8>,
}

/// A function from the request to its [`Reply`], shared between the connections that call it.
#[derive(Clone)]
pub struct Responder(Arc<dyn Fn(&SeenRequest) -> Reply + Send + Sync>);

impl Responder {
    /// A responder that answers every request with `function`'s reply.
    pub fn new(function: impl Fn(&SeenRequest) -> Reply + Send + Sync + 'static) -> Self {
        Self(Arc::new(function))
    }
}

impl std::fmt::Debug for Responder {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Responder(..)")
    }
}

/// One request the server read: its method, path, headers (names lowercased) and body.
#[derive(Debug, Clone)]
pub struct SeenRequest {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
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

/// Read one request whole: the head, then `Content-Length` bytes of body.
async fn read_request<S>(stream: &mut S) -> Option<SeenRequest>
where
    S: tokio::io::AsyncRead + Unpin,
{
    let mut seen = Vec::new();
    let mut buffer = [0u8; 8192];
    let head_end = loop {
        if let Some(index) = seen.windows(4).position(|window| window == b"\r\n\r\n") {
            break index + 4;
        }
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(count) => seen.extend_from_slice(&buffer[..count]),
        }
    };
    let request_head = String::from_utf8_lossy(&seen[..head_end]).into_owned();
    let mut lines = request_head.split("\r\n");
    let mut request_line = lines.next().unwrap_or("").split(' ');
    let method = request_line.next().unwrap_or("").to_owned();
    let path = request_line.next().unwrap_or("/").to_owned();
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect();
    let length: usize = headers
        .iter()
        .find(|(name, _)| name == "content-length")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    while seen.len() < head_end + length {
        match stream.read(&mut buffer).await {
            Ok(0) | Err(_) => return None,
            Ok(count) => seen.extend_from_slice(&buffer[..count]),
        }
    }
    Some(SeenRequest {
        method,
        path,
        headers,
        body: seen[head_end..head_end + length].to_vec(),
    })
}

async fn answer<S>(mut stream: S, state: &Mutex<State>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let Some(request) = read_request(&mut stream).await else {
        return;
    };
    let route = {
        let mut state = state.lock().expect("the file server's state");
        state.requests.push(request.clone());
        // Routed on the path alone, so a test can add a query string to see whether it leaks.
        let path = request.path.split('?').next().unwrap_or("");
        state.routes.get(path).cloned()
    };
    let reply = match route {
        None => head(404, &[], 0),
        Some(Route::Status(status)) => head(status, &[], 0),
        Some(Route::Redirect { status, location }) => {
            head(status, &[("Location", location.as_str())], 0)
        }
        Some(Route::Audio(body)) => {
            let mut bytes = head(200, &[("Content-Type", "audio/wav")], body.len());
            bytes.extend_from_slice(&body);
            bytes
        }
        Some(Route::Json(body)) => {
            let mut bytes = head(200, &[("Content-Type", "application/json")], body.len());
            bytes.extend_from_slice(&body);
            bytes
        }
        Some(Route::Respond(responder)) => {
            let reply = (responder.0)(&request);
            let mut bytes = head(
                reply.status,
                &[("Content-Type", reply.content_type)],
                reply.body.len(),
            );
            bytes.extend_from_slice(&reply.body);
            bytes
        }
        Some(Route::Silent) => {
            // Hold the connection open without a word until the client gives up.
            let mut sink = [0u8; 1];
            let _ = stream.read(&mut sink).await;
            return;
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
