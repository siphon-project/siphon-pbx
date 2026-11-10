//! One outbound HTTP request, over TLS to anything that is not a loopback address.
//!
//! Two callers want the same three properties for different reasons. A speech provider an organisation
//! configured ([`crate::ai::speech`]) is a name to resolve, a certificate to verify and a credential to
//! carry. siphon-sip's admin API, siphon-rtp's metrics and the stack's Prometheus ([`crate::system`]) are
//! addresses in this container's own network namespace, one of them carrying a bearer token — which the
//! loopback rule below admits for the same reason the control token already travels unencrypted over
//! `ws://127.0.0.1`.
//!
//! This is not a second copy of [`crate::message_waiting::Notifier`], which says in its own comment why
//! it is hand-written: that one is a single POST to a fixed loopback address in the same network
//! namespace, resolving no names, speaking no TLS and reading only the status line. Everything here needs
//! more than that — a name to resolve, a certificate to verify, a response body to read and the
//! endpoint's own error text to surface — so it is built on hyper, which axum already compiled into this
//! binary, rather than by growing the notifier into something it is not.
//!
//! What is deliberately absent: a connection pool, redirects, retries and HTTP/2. A request is one
//! request on one connection that is then dropped. Redirects are not followed because a redirect would
//! send a credential to a host nobody configured.
//!
//! Three properties matter more than throughput here, and each is enforced rather than hoped for:
//!
//!   * **Nothing waits for ever.** One deadline covers name resolution, the handshake, the request and
//!     the whole response, so a provider that accepts a connection and then goes quiet cannot hold a
//!     request open.
//!   * **Nothing is unbounded.** The response body is read through a ceiling and a reply over it fails;
//!     a prompt is seconds of audio, and an endpoint is not trusted to agree.
//!   * **A credential never leaves this module except onto the wire.** Secret headers are kept apart
//!     from the rest, `Debug` prints their names and not their values, and no error message is built
//!     from them. A secret is refused over plain HTTP to anything but a loopback address.

use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::Uri;
use hyper::body::Bytes;
use hyper::header::{HeaderName, HeaderValue};
use hyper_util::rt::TokioIo;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

/// The port an https URL without one is reached on.
const DEFAULT_TLS_PORT: u16 = 443;
/// The port an http URL without one is reached on.
const DEFAULT_PORT: u16 = 80;

/// What went wrong reaching an endpoint. No variant carries a credential: the only place one appears is
/// a secret header value, which nothing here formats.
#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    /// The URL is not one this client can send to.
    #[error("{0}")]
    Url(String),
    /// A secret would have gone over an unprotected connection.
    #[error(
        "{0} is plain HTTP to a host that is not loopback, so a credential cannot be sent to it: give an https:// address"
    )]
    Unprotected(String),
    /// The name did not resolve, or nothing accepted the connection.
    #[error("{host} could not be reached: {reason}")]
    Connect { host: String, reason: String },
    /// The certificate was not acceptable, or the TLS handshake failed.
    #[error("the TLS connection to {host} failed: {reason}")]
    Tls { host: String, reason: String },
    /// The exchange itself failed.
    #[error("the request to {host} failed: {reason}")]
    Exchange { host: String, reason: String },
    /// Nothing completed within the deadline.
    #[error("{host} did not answer within {}s", deadline.as_secs())]
    Timeout { host: String, deadline: Duration },
    /// The answer was larger than the ceiling.
    #[error("{host} answered with more than {limit} bytes, which is more than a prompt can be")]
    TooLarge { host: String, limit: usize },
    /// A header could not be built. Its value is never named, since it may be the credential.
    #[error("the {0} header cannot be sent: it holds characters a header cannot carry")]
    Header(String),
}

/// How long a request may take in total, and how much of an answer is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Covers everything: resolution, the handshake, the request and the whole response.
    pub deadline: Duration,
    /// The largest response body read. A reply over it fails rather than being truncated.
    pub max_response_bytes: usize,
}

/// One request to send. Built rather than derived, so a secret header cannot be added by accident.
pub struct Request {
    method: &'static str,
    uri: Uri,
    headers: Vec<(HeaderName, HeaderValue)>,
    secret_headers: Vec<(HeaderName, HeaderValue)>,
    body: Vec<u8>,
    /// Whether the caller has checked that the host is another node's address on the cluster network the
    /// operator declared, which is the one non-loopback place a secret may go over plain HTTP.
    on_the_cluster_network: bool,
    /// Whether the caller has checked that the host is an address written out inside one of the private
    /// networks the operator named for plain-HTTP receivers (`crate::voice_bots::PrivateNetworks`), the other
    /// non-loopback place a secret may go over plain HTTP.
    on_a_private_network: bool,
}

/// A request's `Debug` names its secret headers without their values, so a request can be logged whole.
impl fmt::Debug for Request {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Request")
            .field("method", &self.method)
            .field("uri", &format_args!("{}", self.uri))
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|(name, _)| name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field(
                "secret_headers",
                &self
                    .secret_headers
                    .iter()
                    .map(|(name, _)| format!("{name}: (not shown)"))
                    .collect::<Vec<_>>(),
            )
            .field("body_bytes", &self.body.len())
            .field("on_the_cluster_network", &self.on_the_cluster_network)
            .field("on_a_private_network", &self.on_a_private_network)
            .finish()
    }
}

impl Request {
    /// A POST of `body` to `url`, which must be an absolute http or https URL.
    ///
    /// `content_type` is owned by the caller's lifetime rather than `'static`, since a multipart body's
    /// boundary is chosen per request.
    pub fn post(url: &str, content_type: &str, body: Vec<u8>) -> Result<Self, HttpError> {
        let mut request = Self::empty("POST", url)?;
        request.headers.push((
            hyper::header::CONTENT_TYPE,
            HeaderValue::from_str(content_type)
                .map_err(|_| HttpError::Header("content-type".to_owned()))?,
        ));
        request.body = body;
        Ok(request)
    }

    /// A GET of `url`.
    pub fn get(url: &str) -> Result<Self, HttpError> {
        Self::empty("GET", url)
    }

    /// A DELETE of `url`, with no body. Both of siphon-sip's admin actions that remove something are
    /// DELETEs, and neither takes one.
    pub fn delete(url: &str) -> Result<Self, HttpError> {
        Self::empty("DELETE", url)
    }

    /// A POST of `url` with no body and no content type, which is the shape siphon-sip's admin actions
    /// take: the whole request is its path.
    pub fn post_empty(url: &str) -> Result<Self, HttpError> {
        Self::empty("POST", url)
    }

    /// A request with `method` and no body, once `url` has been checked.
    fn empty(method: &'static str, url: &str) -> Result<Self, HttpError> {
        let uri: Uri = url
            .parse()
            .map_err(|error| HttpError::Url(format!("{url} is not a URL: {error}")))?;
        match uri.scheme_str() {
            Some("http" | "https") => {}
            _ => {
                return Err(HttpError::Url(format!(
                    "{url} must be an http:// or https:// URL"
                )));
            }
        }
        if uri.host().is_none_or(str::is_empty) {
            return Err(HttpError::Url(format!("{url} names no host")));
        }
        Ok(Self {
            method,
            uri,
            headers: Vec::new(),
            secret_headers: Vec::new(),
            body: Vec::new(),
            on_the_cluster_network: false,
            on_a_private_network: false,
        })
    }

    /// The method this request will be sent with, for a message that says what was attempted.
    pub fn method(&self) -> &'static str {
        self.method
    }

    /// Add a header whose value is safe to log.
    pub fn header(mut self, name: &'static str, value: &str) -> Result<Self, HttpError> {
        self.headers.push(built(name, value)?);
        Ok(self)
    }

    /// Add a header whose value is a credential: never logged, and refused over an unprotected hop.
    pub fn secret_header(mut self, name: &'static str, value: &str) -> Result<Self, HttpError> {
        self.secret_headers.push(built(name, value)?);
        Ok(self)
    }

    /// Say that the host is another siphon-pbx node, at the address it registered as its cluster address,
    /// which the caller has checked lies inside the cluster network the operator declared
    /// (`SIPHON_PBX_CLUSTER_NETWORK`). That network is the nodes' own, the one their signed SIP hops already
    /// cross unencrypted, so a secret may cross it over plain HTTP as it may to a loopback address. Nothing
    /// else may say it: every other caller is held to TLS or loopback.
    pub fn on_the_cluster_network(mut self) -> Self {
        self.on_the_cluster_network = true;
        self
    }

    /// Say that the host is an address written out inside a private network the operator named for plain
    /// HTTP, which the caller has checked ([`crate::voice_bots::check_plain_transport`]). That is the
    /// operator's own statement that the network is one nobody else listens on, and that a secret crosses it
    /// in clear text is what naming it accepts. Nothing else may say it.
    pub fn on_a_private_network(mut self) -> Self {
        self.on_a_private_network = true;
        self
    }

    /// The host as it will be reached, for a message that names where a request went.
    pub fn host(&self) -> &str {
        self.uri.host().unwrap_or("")
    }

    /// Whether this request may carry a credential: over TLS, to a loopback address, or to another node on
    /// the cluster network.
    fn may_carry_a_secret(&self) -> bool {
        if self.uri.scheme_str() == Some("https")
            || self.on_the_cluster_network
            || self.on_a_private_network
        {
            return true;
        }
        is_loopback(self.host())
    }
}

/// A header name and value, with nothing of the value in the error if it will not build.
fn built(name: &'static str, value: &str) -> Result<(HeaderName, HeaderValue), HttpError> {
    let name =
        HeaderName::from_static_checked(name).ok_or_else(|| HttpError::Header(name.to_owned()))?;
    let value = HeaderValue::from_str(value).map_err(|_| HttpError::Header(name.to_string()))?;
    Ok((name, value))
}

/// `HeaderName::from_static` panics on a name that is not lowercase ASCII, and every caller here passes
/// a literal, so this turns that into an error instead of trusting the literal.
trait CheckedHeaderName {
    fn from_static_checked(name: &'static str) -> Option<HeaderName>;
}

impl CheckedHeaderName for HeaderName {
    fn from_static_checked(name: &'static str) -> Option<HeaderName> {
        HeaderName::try_from(name).ok()
    }
}

/// Whether `host` is a loopback address written out. A name is not one: `localhost` resolves to whatever
/// the resolver says, which is not a property this can check.
fn is_loopback(host: &str) -> bool {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .is_ok_and(|address| address.is_loopback())
}

/// What an endpoint answered.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    /// As the answer declared it, lowercased, without parameters.
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

impl Response {
    /// Whether the status is a 2xx.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }
}

/// The TLS settings every provider call shares: the bundled root certificates and the one cryptography
/// implementation this binary holds.
///
/// The roots are compiled in (`webpki-roots`) rather than read from the filesystem, which is what lets a
/// distroless image verify a certificate with no `/etc/ssl` in it. The provider is named rather than
/// taken from rustls's process-wide default: a library must not depend on, or install, process-global
/// state that another part of the program may have set.
fn tls_settings() -> &'static Arc<ClientConfig> {
    static SETTINGS: OnceLock<Arc<ClientConfig>> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        let roots = RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        };
        Arc::new(
            ClientConfig::builder_with_provider(Arc::new(
                tokio_rustls::rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap_or_else(|_| ClientConfig::builder())
            .with_root_certificates(roots)
            .with_no_client_auth(),
        )
    })
}

/// Send `request` and read its answer, within `limits`.
///
/// The deadline covers the whole exchange rather than each step, so no sequence of slow steps adds up to
/// an unbounded wait. A non-2xx answer is returned like any other: the caller reads the provider's own
/// reason out of the body, which is the point.
pub async fn send(request: Request, limits: Limits) -> Result<Response, HttpError> {
    let host = request.host().to_owned();
    if !request.secret_headers.is_empty() && !request.may_carry_a_secret() {
        return Err(HttpError::Unprotected(request.uri.to_string()));
    }
    tokio::time::timeout(
        limits.deadline,
        exchange(request, limits.max_response_bytes),
    )
    .await
    .map_err(|_| HttpError::Timeout {
        host,
        deadline: limits.deadline,
    })?
}

/// Connect, send and read, with no deadline of its own: [`send`] holds the one deadline.
async fn exchange(request: Request, max_response_bytes: usize) -> Result<Response, HttpError> {
    let host = request.host().to_owned();
    let secure = request.uri.scheme_str() == Some("https");
    let port = request.uri.port_u16().unwrap_or(if secure {
        DEFAULT_TLS_PORT
    } else {
        DEFAULT_PORT
    });
    // A bracketed IPv6 literal is bracketed in the URL and bare in a socket address.
    let target = host.trim_start_matches('[').trim_end_matches(']');
    let stream = TcpStream::connect((target, port))
        .await
        .map_err(|error| HttpError::Connect {
            host: host.clone(),
            reason: error.to_string(),
        })?;
    // Provider endpoints answer one small request; Nagle would only delay the request's last segment.
    let _ = stream.set_nodelay(true);
    if secure {
        let name = ServerName::try_from(target.to_owned()).map_err(|_| HttpError::Tls {
            host: host.clone(),
            reason: "the host is not a name a certificate can be checked against".to_owned(),
        })?;
        let stream = TlsConnector::from(Arc::clone(tls_settings()))
            .connect(name, stream)
            .await
            .map_err(|error| HttpError::Tls {
                host: host.clone(),
                reason: error.to_string(),
            })?;
        over(stream, request, max_response_bytes).await
    } else {
        over(stream, request, max_response_bytes).await
    }
}

/// Send `request` over the unix socket at `socket` instead of a TCP connection to the URL's host, and
/// read its answer, within `limits`.
///
/// For an admin API that listens on a socket in the filesystem, as the TLS proxy's does
/// ([`crate::caddy`]). The URL still supplies the path and the `Host` header; its host is never
/// resolved or connected to. No TLS: the socket is a file on this machine and the exchange never leaves
/// it, which is also why the loopback rule for a secret header does not apply here.
pub async fn send_over_unix(
    socket: &std::path::Path,
    request: Request,
    limits: Limits,
) -> Result<Response, HttpError> {
    let place = socket.display().to_string();
    tokio::time::timeout(limits.deadline, async {
        let stream = tokio::net::UnixStream::connect(socket)
            .await
            .map_err(|error| HttpError::Connect {
                host: place.clone(),
                reason: error.to_string(),
            })?;
        over(stream, request, limits.max_response_bytes)
            .await
            .map_err(|error| match error {
                // `over` names the URL's host, which is not where this went.
                HttpError::Exchange { reason, .. } => HttpError::Exchange {
                    host: place.clone(),
                    reason,
                },
                HttpError::TooLarge { limit, .. } => HttpError::TooLarge {
                    host: place.clone(),
                    limit,
                },
                other => other,
            })
    })
    .await
    .map_err(|_| HttpError::Timeout {
        host: place.clone(),
        deadline: limits.deadline,
    })?
}

/// One HTTP/1.1 exchange over an already-connected stream, whether or not TLS is under it.
async fn over<T>(
    stream: T,
    request: Request,
    max_response_bytes: usize,
) -> Result<Response, HttpError>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let host = request.host().to_owned();
    let failed = |reason: String| HttpError::Exchange {
        host: host.clone(),
        reason,
    };
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| failed(error.to_string()))?;
    // The connection drives the exchange and ends when the response has been read and the sender
    // dropped. Nothing outlives this function: the deadline in `send` bounds it, and a connection that
    // fails makes the send below fail too.
    let driving = tokio::spawn(async move {
        if let Err(error) = connection.await {
            tracing::debug!(%error, "an endpoint connection ended");
        }
    });
    let outcome = async {
        // The request target is the path alone (RFC 9112 section 3.2.1 origin-form) and the authority
        // goes in `Host`. Handing hyper the whole URL instead makes it send absolute-form, which is for
        // a proxy: the request then carries no `Host` at all, and a provider is entitled to refuse it.
        let target = request
            .uri
            .path_and_query()
            .map_or_else(|| "/".to_owned(), ToString::to_string);
        let authority = request
            .uri
            .authority()
            .map_or_else(|| host.clone(), |authority| authority.to_string());
        let mut built = hyper::Request::builder()
            .method(request.method)
            .uri(&target)
            .header(hyper::header::HOST, &authority);
        for (name, value) in request.headers.iter().chain(request.secret_headers.iter()) {
            built = built.header(name, value);
        }
        let outgoing = built
            .body(Full::new(Bytes::from(request.body)))
            .map_err(|error| failed(error.to_string()))?;
        let response = sender
            .send_request(outgoing)
            .await
            .map_err(|error| failed(error.to_string()))?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(hyper::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| {
                value
                    .split(';')
                    .next()
                    .unwrap_or(value)
                    .trim()
                    .to_ascii_lowercase()
            });
        // Read through a ceiling: a body over it fails rather than arriving cut short, so nothing
        // downstream ever sees a partial WAV as a whole one.
        let body = Limited::new(response.into_body(), max_response_bytes)
            .collect()
            .await
            .map_err(|_| HttpError::TooLarge {
                host: host.clone(),
                limit: max_response_bytes,
            })?
            .to_bytes()
            .to_vec();
        Ok(Response {
            status,
            content_type,
            body,
        })
    }
    .await;
    drop(sender);
    driving.abort();
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "sk_secret_do_not_print_me";

    fn limits() -> Limits {
        Limits {
            deadline: Duration::from_secs(2),
            max_response_bytes: 64 * 1024,
        }
    }

    /// A stub endpoint: one plain HTTP/1.1 request, answered with `answer`, and the request handed back.
    async fn serving(answer: Vec<u8>) -> (String, tokio::sync::oneshot::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the stub");
        let address = listener
            .local_addr()
            .expect("the stub's address")
            .to_string();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut seen = Vec::new();
            let mut buffer = [0u8; 4096];
            // Read until the body has arrived: the head, then Content-Length more bytes.
            loop {
                let count = match stream.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(count) => count,
                };
                seen.extend_from_slice(&buffer[..count]);
                let text = String::from_utf8_lossy(&seen).into_owned();
                if let Some(head_end) = text.find("\r\n\r\n") {
                    let length: usize = text
                        .to_ascii_lowercase()
                        .split("content-length:")
                        .nth(1)
                        .and_then(|rest| rest.split("\r\n").next())
                        .and_then(|value| value.trim().parse().ok())
                        .unwrap_or(0);
                    if seen.len() >= head_end + 4 + length {
                        break;
                    }
                }
            }
            let _ = stream.write_all(&answer).await;
            let _ = stream.flush().await;
            let _ = sender.send(String::from_utf8_lossy(&seen).into_owned());
        });
        (address, receiver)
    }

    /// An HTTP/1.1 answer with `body` and the given status line and content type.
    fn answer(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
        let mut bytes = format!(
            "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        bytes.extend_from_slice(body);
        bytes
    }

    #[tokio::test]
    async fn a_request_reaches_the_endpoint_with_its_headers_and_body_and_the_answer_comes_back() {
        let (address, request) = serving(answer("200 OK", "audio/wav", b"RIFF....WAVE")).await;
        let sent = Request::post(
            &format!("http://{address}/tts"),
            "application/json",
            b"{\"text\":\"hello\"}".to_vec(),
        )
        .expect("a request")
        .header("x-version", "2026-08-14")
        .expect("a header")
        .secret_header("authorization", &format!("Bearer {KEY}"))
        .expect("a secret header");
        let response = send(sent, limits()).await.expect("an answer");
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("audio/wav"));
        assert_eq!(response.body, b"RIFF....WAVE");
        let seen = request.await.expect("the request the stub read");
        // Origin-form with a Host header, not absolute-form: a provider may refuse a request with no
        // Host, and absolute-form carries none.
        assert!(seen.starts_with("POST /tts HTTP/1.1\r\n"), "{seen}");
        assert!(seen.contains(&format!("host: {address}")), "{seen}");
        assert!(seen.contains("x-version: 2026-08-14"), "{seen}");
        assert!(
            seen.contains(&format!("authorization: Bearer {KEY}")),
            "{seen}"
        );
        assert!(seen.ends_with("{\"text\":\"hello\"}"), "{seen}");
    }

    #[tokio::test]
    async fn a_get_and_a_delete_reach_the_endpoint_with_their_method_and_no_body() {
        for (build, expected) in [
            (
                Request::get as fn(&str) -> Result<Request, HttpError>,
                "GET /admin/bans HTTP/1.1\r\n",
            ),
            (Request::delete, "DELETE /admin/bans HTTP/1.1\r\n"),
            (Request::post_empty, "POST /admin/bans HTTP/1.1\r\n"),
        ] {
            let (address, request) = serving(answer("200 OK", "application/json", b"[]")).await;
            let sent = build(&format!("http://{address}/admin/bans"))
                .expect("a request")
                .secret_header("authorization", &format!("Bearer {KEY}"))
                .expect("a secret header");
            let response = send(sent, limits()).await.expect("an answer");
            assert_eq!(response.status, 200);
            assert_eq!(response.body, b"[]");
            let seen = request.await.expect("the request the stub read");
            assert!(seen.starts_with(expected), "{seen}");
            // The token reaches a loopback endpoint over plain HTTP, which is the whole reason the
            // admin API needs no TLS inside one network namespace.
            assert!(
                seen.contains(&format!("authorization: Bearer {KEY}")),
                "{seen}"
            );
            // Nothing is sent after the head: none of these carries a body.
            assert!(seen.ends_with("\r\n\r\n"), "{seen:?}");
        }
    }

    #[tokio::test]
    async fn a_refusal_comes_back_with_its_status_and_body_rather_than_as_an_error() {
        // The provider's own reason is what the editor shows, so a 4xx is an answer, not a failure.
        let (address, _) = serving(answer(
            "401 Unauthorized",
            "application/json",
            br#"{"message":"invalid api key"}"#,
        ))
        .await;
        let response = send(
            Request::post(
                &format!("http://{address}/tts"),
                "application/json",
                b"{}".to_vec(),
            )
            .expect("a request"),
            limits(),
        )
        .await
        .expect("an answer");
        assert!(!response.is_success());
        assert_eq!(response.status, 401);
        assert_eq!(response.body, br#"{"message":"invalid api key"}"#);
    }

    #[tokio::test]
    async fn an_answer_over_the_ceiling_fails_rather_than_arriving_cut_short() {
        let body = vec![0x41; 8 * 1024];
        let (address, _) = serving(answer("200 OK", "audio/wav", &body)).await;
        let error = send(
            Request::post(
                &format!("http://{address}/tts"),
                "application/json",
                b"{}".to_vec(),
            )
            .expect("a request"),
            Limits {
                max_response_bytes: 1024,
                ..limits()
            },
        )
        .await
        .expect_err("an answer over the ceiling");
        assert!(
            matches!(error, HttpError::TooLarge { limit: 1024, .. }),
            "{error}"
        );
        // Under the ceiling the same answer arrives whole, so the ceiling is what refused it.
        let (address, _) = serving(answer("200 OK", "audio/wav", &body)).await;
        let response = send(
            Request::post(
                &format!("http://{address}/tts"),
                "application/json",
                b"{}".to_vec(),
            )
            .expect("a request"),
            limits(),
        )
        .await
        .expect("an answer under the ceiling");
        assert_eq!(response.body.len(), body.len());
    }

    #[tokio::test]
    async fn an_endpoint_that_accepts_and_says_nothing_fails_on_the_deadline() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address").to_string();
        // Accepted and then held open, saying nothing: the deadline is the only thing that ends it.
        tokio::spawn(async move {
            let accepted = listener.accept().await;
            std::future::pending::<()>().await;
            drop(accepted);
        });
        let error = send(
            Request::post(
                &format!("http://{address}/tts"),
                "application/json",
                b"{}".to_vec(),
            )
            .expect("a request"),
            Limits {
                deadline: Duration::from_millis(200),
                ..limits()
            },
        )
        .await
        .expect_err("the deadline");
        assert!(matches!(error, HttpError::Timeout { .. }), "{error}");
    }

    #[tokio::test]
    async fn nothing_listening_names_the_host_and_is_not_a_timeout() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address").to_string();
        drop(listener);
        let error = send(
            Request::post(
                &format!("http://{address}/tts"),
                "application/json",
                b"{}".to_vec(),
            )
            .expect("a request"),
            limits(),
        )
        .await
        .expect_err("nothing listening");
        assert!(matches!(error, HttpError::Connect { .. }), "{error}");
    }

    #[tokio::test]
    async fn a_credential_is_refused_over_plain_http_to_anything_but_loopback() {
        let over_plain = Request::post(
            "http://speech.example.com/tts",
            "application/json",
            Vec::new(),
        )
        .expect("a request")
        .secret_header("authorization", &format!("Bearer {KEY}"))
        .expect("a secret header");
        let error = send(over_plain, limits())
            .await
            .expect_err("a credential over plain http");
        assert!(matches!(error, HttpError::Unprotected(_)), "{error}");
        // The refusal names the endpoint and not the credential.
        assert!(!error.to_string().contains(KEY), "{error}");
        // The same URL without a credential is not refused here: it fails to connect instead, which is
        // what shows the refusal above was about the credential.
        let without = Request::post("http://127.0.0.1:1/tts", "application/json", Vec::new())
            .expect("a request");
        assert!(matches!(
            send(without, limits()).await,
            Err(HttpError::Connect { .. })
        ));
    }

    #[test]
    fn loopback_is_an_address_written_out_and_never_a_name() {
        assert!(is_loopback("127.0.0.1"));
        assert!(is_loopback("127.3.2.1"));
        assert!(is_loopback("[::1]"));
        assert!(!is_loopback("localhost"));
        assert!(!is_loopback("192.0.2.7"));
        assert!(!is_loopback("speech.example.com"));
        assert!(!is_loopback(""));
    }

    #[test]
    fn a_secret_header_is_carried_over_tls_or_to_loopback_and_nowhere_else() {
        let carries = |url: &str| {
            Request::post(url, "application/json", Vec::new())
                .expect("a request")
                .may_carry_a_secret()
        };
        assert!(carries("https://speech.example.com/tts"));
        assert!(carries("http://127.0.0.1:8000/v1/audio/speech"));
        assert!(carries("http://[::1]:8000/v1/audio/speech"));
        assert!(!carries("http://speech.example.com/tts"));
        // A name that usually resolves to loopback is still a name, so it is not trusted as one.
        assert!(!carries("http://localhost:8000/v1/audio/speech"));
    }

    #[test]
    fn a_secret_crosses_plain_http_to_a_private_address_only_when_the_caller_says_it_is_a_node() {
        let to_a_node = || {
            Request::get("http://198.51.100.7:8080/voice/sessions/00ff.node-b")
                .expect("a request")
                .secret_header("authorization", &format!("Bearer {KEY}"))
                .expect("a secret header")
        };
        assert!(!to_a_node().may_carry_a_secret());
        assert!(to_a_node().on_the_cluster_network().may_carry_a_secret());
    }

    #[test]
    fn a_secret_crosses_plain_http_to_a_private_address_only_when_the_caller_says_it_is_on_a_named_network()
     {
        let to_a_receiver = || {
            Request::post(
                "http://10.1.2.3:9000/in",
                "multipart/form-data; boundary=siphon-0",
                Vec::new(),
            )
            .expect("a request")
            .secret_header("authorization", &format!("Bearer {KEY}"))
            .expect("a secret header")
        };
        assert!(!to_a_receiver().may_carry_a_secret());
        assert!(to_a_receiver().on_a_private_network().may_carry_a_secret());
    }

    #[test]
    fn a_content_type_that_cannot_be_a_header_value_is_refused_rather_than_sent() {
        assert!(
            Request::post(
                "https://receiver.example.com/in",
                "text/plain\r\nX: y",
                Vec::new()
            )
            .is_err()
        );
    }

    #[test]
    fn a_requests_debug_names_its_secret_headers_without_their_values() {
        let request = Request::post(
            "https://speech.example.com/tts",
            "application/json",
            b"hi".to_vec(),
        )
        .expect("a request")
        .header("cartesia-version", "2026-08-14")
        .expect("a header")
        .secret_header("authorization", &format!("Bearer {KEY}"))
        .expect("a secret header");
        let debug = format!("{request:?}");
        assert!(debug.contains("authorization: (not shown)"), "{debug}");
        assert!(debug.contains("cartesia-version"), "{debug}");
        assert!(!debug.contains(KEY), "the credential leaks into {debug}");
        assert!(
            !debug.contains("Bearer"),
            "the credential leaks into {debug}"
        );
    }

    #[test]
    fn only_an_absolute_http_url_with_a_host_is_accepted() {
        for refused in [
            "",
            "/tts",
            "speech.example.com/tts",
            "ftp://speech.example.com/tts",
            "file:///etc/passwd",
            "ws://speech.example.com/tts",
        ] {
            assert!(
                Request::post(refused, "application/json", Vec::new()).is_err(),
                "{refused:?} was accepted"
            );
        }
        assert!(
            Request::post(
                "https://speech.example.com/tts",
                "application/json",
                Vec::new()
            )
            .is_ok()
        );
        assert!(Request::post("http://127.0.0.1:9/x", "application/json", Vec::new()).is_ok());
    }

    #[test]
    fn a_header_value_a_header_cannot_carry_is_refused_without_naming_it() {
        let error = Request::post(
            "https://speech.example.com/tts",
            "application/json",
            Vec::new(),
        )
        .expect("a request")
        .secret_header("authorization", "Bearer has\na line break")
        .expect_err("a value a header cannot carry");
        assert!(matches!(error, HttpError::Header(_)), "{error}");
        assert!(!error.to_string().contains("line break"), "{error}");
    }

    #[test]
    fn the_tls_settings_are_built_once_and_carry_the_bundled_roots() {
        // Building them at all proves the cryptography provider is compiled in: without it this panics.
        let first = tls_settings();
        let second = tls_settings();
        assert!(Arc::ptr_eq(first, second));
        assert!(!webpki_roots::TLS_SERVER_ROOTS.is_empty());
    }
}
