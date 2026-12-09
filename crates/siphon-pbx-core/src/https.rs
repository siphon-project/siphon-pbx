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
//! What is deliberately absent: a connection pool, redirects and retries. A request is one request on one
//! connection that is then dropped. Redirects are not followed because a redirect would send a credential
//! to a host nobody configured. A request is HTTP/1.1 unless its caller asks for HTTP/2
//! ([`Request::over_http2`]), which goes over TLS only, offered by ALPN and required of the server: Apple's
//! push service speaks nothing else.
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
//!
//! A URL an organisation typed, rather than one the operator configured, is sent **screened** against
//! [`Destinations`]: the name is resolved here, every address it resolves to that is not on the public
//! internet ([`is_public`]) is dropped, and the connection goes to an address that survived. Connecting
//! to the checked address, rather than handing the name to the socket to resolve again, is what keeps a
//! name that answers differently the second time (DNS rebinding) from reaching inside the network.

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::Uri;
use hyper::body::Bytes;
use hyper::header::{HeaderName, HeaderValue};
use hyper_util::rt::{TokioExecutor, TokioIo};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::rustls::{ClientConfig, RootCertStore};

/// The port an https URL without one is reached on.
const DEFAULT_TLS_PORT: u16 = 443;
/// The port an http URL without one is reached on.
const DEFAULT_PORT: u16 = 80;

/// HTTP/2 over TLS, as ALPN names it (RFC 9113 section 3.2).
const ALPN_HTTP2: &[u8] = b"h2";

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
    /// A screened request's host is, or resolves only to, addresses that are not on the public internet.
    #[error(
        "{host} is not on the public internet ({address}), so nothing is fetched from it: a private, loopback or link-local address can reach services inside this network"
    )]
    NotPublic { host: String, address: IpAddr },
    /// The trust anchors the operator named could not be loaded.
    #[error("{0}")]
    TrustAnchors(String),
}

/// Whether `address` is a unicast address on the public internet, which is the only place a screened
/// request goes.
///
/// Refused: unspecified, loopback, RFC 1918 private, RFC 6598 shared (carrier-grade NAT), link-local
/// (`169.254.169.254` is where a cloud machine serves its credentials), RFC 2544 benchmarking, the IETF
/// protocol block, multicast, the reserved `240.0.0.0/4` and broadcast; for IPv6, everything outside
/// global unicast `2000::/3` (loopback, ULA `fc00::/7`, link-local `fe80::/10`, multicast), plus Teredo
/// and the benchmarking block inside it. An IPv6 address that embeds an IPv4 one (mapped, NAT64, 6to4) is
/// judged by the address it embeds, so `::ffff:127.0.0.1` is loopback.
///
/// The documentation ranges (RFC 5737, `2001:db8::/32`) are **not** refused. Nothing routes them, so they
/// reach nothing inside the network, and screening is about what a request could reach.
pub fn is_public(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_public_v4(address),
        IpAddr::V6(address) => is_public_v6(address),
    }
}

fn is_public_v4(address: Ipv4Addr) -> bool {
    let [first, second, third, _] = address.octets();
    let refused = first == 0
        || first == 10
        || first == 127
        || (first == 100 && (64..128).contains(&second))
        || (first == 169 && second == 254)
        || (first == 172 && (16..32).contains(&second))
        || (first == 192 && second == 168)
        || (first == 192 && second == 0 && third == 0)
        || (first == 198 && (second == 18 || second == 19))
        || first >= 224;
    !refused
}

fn is_public_v6(address: Ipv6Addr) -> bool {
    let segments = address.segments();
    let embedded = |high: u16, low: u16| {
        let [a, b] = high.to_be_bytes();
        let [c, d] = low.to_be_bytes();
        Ipv4Addr::new(a, b, c, d)
    };
    // ::ffff:a.b.c.d (mapped) and 64:ff9b::a.b.c.d (NAT64) carry the IPv4 address in the low 32 bits.
    if let Some(mapped) = address.to_ipv4_mapped() {
        return is_public_v4(mapped);
    }
    if segments[..6] == [0x64, 0xff9b, 0, 0, 0, 0] {
        return is_public_v4(embedded(segments[6], segments[7]));
    }
    // 6to4 carries it in bits 16 to 47.
    if segments[0] == 0x2002 {
        return is_public_v4(embedded(segments[1], segments[2]));
    }
    let global_unicast = segments[0] & 0xe000 == 0x2000;
    let teredo = segments[0] == 0x2001 && segments[1] == 0;
    let benchmarking = segments[0] == 0x2001 && segments[1] == 2 && segments[2] == 0;
    global_unicast && !teredo && !benchmarking
}

/// Where a screened request may go, and which certificates it trusts on the way.
///
/// [`Destinations::public`] is the policy for any URL an organisation types. The operator may widen it
/// for a deployment whose files sit on an intranet ([`Destinations::configured`]): private addresses
/// allowed, and a CA file trusted beside the bundled roots.
#[derive(Clone)]
pub struct Destinations {
    allow_private_networks: bool,
    tls: Arc<ClientConfig>,
}

impl fmt::Debug for Destinations {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Destinations")
            .field("allow_private_networks", &self.allow_private_networks)
            .finish_non_exhaustive()
    }
}

impl Destinations {
    /// Public addresses only, verified against the bundled roots.
    pub fn public() -> Self {
        Self {
            allow_private_networks: false,
            tls: Arc::clone(tls_settings()),
        }
    }

    /// The operator's policy: whether private addresses may be reached, and a PEM file of CA certificates
    /// trusted in addition to the bundled roots.
    pub fn configured(
        allow_private_networks: bool,
        extra_trust_anchors: Option<&Path>,
    ) -> Result<Self, HttpError> {
        let tls = match extra_trust_anchors {
            None => Arc::clone(tls_settings()),
            Some(path) => {
                let mut roots = crate::db::tls::roots(Some(path))
                    .map_err(|error| HttpError::TrustAnchors(error.to_string()))?;
                roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
                Arc::new(settings_trusting(roots))
            }
        };
        Ok(Self {
            allow_private_networks,
            tls,
        })
    }

    /// Whether this policy lets a request reach `address`.
    pub fn admits(&self, address: IpAddr) -> bool {
        self.allow_private_networks || is_public(address)
    }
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
    /// The policy the host's addresses are checked against, for a URL nobody on the operator's side
    /// configured. `None` connects wherever the name resolves.
    screen: Option<Destinations>,
    /// Whether it goes over HTTP/2 rather than HTTP/1.1.
    http2: bool,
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
            .field("screen", &self.screen)
            .field("http2", &self.http2)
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

    /// A request with `method` and no body, for a method a caller is handed rather than chooses (an Arnacon
    /// push plan names its own).
    pub fn bodiless(method: &'static str, url: &str) -> Result<Self, HttpError> {
        Self::empty(method, url)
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
            screen: None,
            http2: false,
        })
    }

    /// Check the host's addresses against `destinations` before connecting, and connect only to one it
    /// admits. For a URL an organisation typed.
    pub fn screened(mut self, destinations: &Destinations) -> Self {
        self.screen = Some(destinations.clone());
        self
    }

    /// Send it over HTTP/2 instead of HTTP/1.1. Over TLS only: `h2` is the one protocol offered in the
    /// handshake, and a server that does not agree to it is refused rather than spoken to in HTTP/1.1. For an
    /// endpoint that speaks nothing else (Apple's push service).
    pub fn over_http2(mut self) -> Self {
        self.http2 = true;
        self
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

    /// Add a header whose name the caller was handed rather than wrote, treated as a credential: an Arnacon
    /// push plan's headers carry the push service's bearer token among the rest, and nothing tells which.
    pub fn secret_header_named(mut self, name: &str, value: &str) -> Result<Self, HttpError> {
        let header =
            HeaderName::try_from(name).map_err(|_| HttpError::Header(format!("{name:?}")))?;
        let value =
            HeaderValue::from_str(value).map_err(|_| HttpError::Header(header.to_string()))?;
        self.secret_headers.push((header, value));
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
    pub headers: hyper::HeaderMap,
    pub body: Vec<u8>,
}

impl Response {
    /// Whether the status is a 2xx.
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The first value of the header `name` (lowercase), when it is there and is visible ASCII.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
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
        Arc::new(settings_trusting(RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        }))
    })
}

/// TLS settings that verify a server against `roots`, with the one cryptography provider this binary
/// holds.
fn settings_trusting(roots: RootCertStore) -> ClientConfig {
    ClientConfig::builder_with_provider(Arc::new(
        tokio_rustls::rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap_or_else(|_| ClientConfig::builder())
    .with_root_certificates(roots)
    .with_no_client_auth()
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
    if request.http2 && !secure {
        return Err(HttpError::Exchange {
            host,
            reason: "HTTP/2 is sent over TLS only".to_owned(),
        });
    }
    // A bracketed IPv6 literal is bracketed in the URL and bare in a socket address.
    let target = host.trim_start_matches('[').trim_end_matches(']');
    let stream = match &request.screen {
        None => TcpStream::connect((target, port)).await,
        Some(destinations) => {
            let addresses = admitted_addresses(&host, target, port, destinations).await?;
            TcpStream::connect(addresses.as_slice()).await
        }
    }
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
        let mut settings = request.screen.as_ref().map_or_else(
            || Arc::clone(tls_settings()),
            |screen| Arc::clone(&screen.tls),
        );
        if request.http2 {
            let mut offering = ClientConfig::clone(&settings);
            offering.alpn_protocols = vec![ALPN_HTTP2.to_vec()];
            settings = Arc::new(offering);
        }
        let stream = TlsConnector::from(settings)
            .connect(name, stream)
            .await
            .map_err(|error| HttpError::Tls {
                host: host.clone(),
                reason: error.to_string(),
            })?;
        if request.http2 {
            if stream.get_ref().1.alpn_protocol() != Some(ALPN_HTTP2) {
                return Err(HttpError::Exchange {
                    host,
                    reason: "the server did not agree to HTTP/2".to_owned(),
                });
            }
            return over_http2(stream, request, max_response_bytes).await;
        }
        over(stream, request, max_response_bytes).await
    } else {
        over(stream, request, max_response_bytes).await
    }
}

/// The addresses `target` resolves to that `destinations` admits, in the resolver's order.
///
/// Refused outright when any address it resolves to is not admitted, not only when all are: a name that
/// answers with one public and one private address is a name whose owner can choose, per connection,
/// where it points.
async fn admitted_addresses(
    host: &str,
    target: &str,
    port: u16,
    destinations: &Destinations,
) -> Result<Vec<SocketAddr>, HttpError> {
    let resolved: Vec<SocketAddr> = match target.parse::<IpAddr>() {
        Ok(address) => vec![SocketAddr::new(address, port)],
        Err(_) => tokio::net::lookup_host((target, port))
            .await
            .map_err(|error| HttpError::Connect {
                host: host.to_owned(),
                reason: error.to_string(),
            })?
            .collect(),
    };
    if let Some(refused) = resolved
        .iter()
        .find(|address| !destinations.admits(address.ip()))
    {
        return Err(HttpError::NotPublic {
            host: host.to_owned(),
            address: refused.ip(),
        });
    }
    if resolved.is_empty() {
        return Err(HttpError::Connect {
            host: host.to_owned(),
            reason: "the name resolves to no address".to_owned(),
        });
    }
    Ok(resolved)
}

/// Whether `destinations` admits every address `host` resolves to, so a policy can be applied when an address
/// is saved with exactly the rule a request to it is held to later (`admitted_addresses` is that rule).
///
/// A name that does not resolve is refused, as is one that resolves to anything the policy does not admit.
/// `host` is as a URL writes it, so an IPv6 literal may carry its brackets.
pub async fn check_destination(
    host: &str,
    port: u16,
    destinations: &Destinations,
) -> Result<(), HttpError> {
    let target = host.trim_start_matches('[').trim_end_matches(']');
    admitted_addresses(host, target, port, destinations)
        .await
        .map(|_| ())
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
    let (mut sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
        .await
        .map_err(|error| exchange_failed(&host, &error))?;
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
        let built = hyper::Request::builder()
            .method(request.method)
            .uri(&target)
            .header(hyper::header::HOST, &authority);
        let outgoing = with_headers_and_body(built, request, &host)?;
        let response = sender
            .send_request(outgoing)
            .await
            .map_err(|error| exchange_failed(&host, &error))?;
        received(response, &host, max_response_bytes).await
    }
    .await;
    drop(sender);
    driving.abort();
    outcome
}

/// One HTTP/2 exchange over a TLS stream whose server agreed to `h2`.
///
/// The request carries the whole URL, from which hyper writes the `:scheme`, `:authority` and `:path`
/// pseudo-headers (RFC 9113 section 8.3.1); there is no `Host`.
async fn over_http2<T>(
    stream: T,
    request: Request,
    max_response_bytes: usize,
) -> Result<Response, HttpError>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let host = request.host().to_owned();
    let (mut sender, connection) =
        hyper::client::conn::http2::handshake(TokioExecutor::new(), TokioIo::new(stream))
            .await
            .map_err(|error| exchange_failed(&host, &error))?;
    // As for HTTP/1.1: the connection is driven beside the exchange and dropped with it.
    let driving = tokio::spawn(async move {
        if let Err(error) = connection.await {
            tracing::debug!(%error, "an endpoint HTTP/2 connection ended");
        }
    });
    let outcome = async {
        let built = hyper::Request::builder()
            .method(request.method)
            .version(hyper::Version::HTTP_2)
            .uri(request.uri.clone());
        let outgoing = with_headers_and_body(built, request, &host)?;
        let response = sender
            .send_request(outgoing)
            .await
            .map_err(|error| exchange_failed(&host, &error))?;
        received(response, &host, max_response_bytes).await
    }
    .await;
    drop(sender);
    driving.abort();
    outcome
}

/// An exchange that failed, naming its host and the reason hyper gave.
fn exchange_failed(host: &str, error: &impl fmt::Display) -> HttpError {
    HttpError::Exchange {
        host: host.to_owned(),
        reason: error.to_string(),
    }
}

/// `built` with the request's headers, secret ones included, and its body.
fn with_headers_and_body(
    mut built: hyper::http::request::Builder,
    request: Request,
    host: &str,
) -> Result<hyper::Request<Full<Bytes>>, HttpError> {
    for (name, value) in request.headers.iter().chain(request.secret_headers.iter()) {
        built = built.header(name, value);
    }
    built
        .body(Full::new(Bytes::from(request.body)))
        .map_err(|error| exchange_failed(host, &error))
}

/// The answer to an exchange, its body read through the ceiling.
async fn received(
    response: hyper::Response<hyper::body::Incoming>,
    host: &str,
    max_response_bytes: usize,
) -> Result<Response, HttpError> {
    let status = response.status().as_u16();
    let headers = response.headers().clone();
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
            host: host.to_owned(),
            limit: max_response_bytes,
        })?
        .to_bytes()
        .to_vec();
    Ok(Response {
        status,
        content_type,
        headers,
        body,
    })
}

#[cfg(test)]
pub(crate) mod tests {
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

    fn address(text: &str) -> IpAddr {
        text.parse().expect("an address")
    }

    #[test]
    fn only_unicast_addresses_on_the_public_internet_are_public() {
        let refused = [
            "0.0.0.0",
            "0.1.2.3",
            "10.0.0.1",
            "10.255.255.255",
            "100.64.0.1",
            "100.127.255.254",
            "127.0.0.1",
            "127.3.2.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.0.8",
            "192.168.1.1",
            "198.18.0.1",
            "198.19.255.255",
            "224.0.0.251",
            "239.255.255.250",
            "240.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:10.1.2.3",
            "::ffff:169.254.169.254",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:1::1",
            "2002:c0a8:101::1",
            "2001::1",
            "2001:2::1",
        ];
        for text in refused {
            assert!(!is_public(address(text)), "{text} must not be public");
        }
        // The positive controls sit right beside each refused range's edge, so a range written one too
        // wide fails here rather than refusing real addresses.
        let admitted = [
            "192.0.2.7",
            "198.51.100.20",
            "203.0.113.9",
            "100.63.255.255",
            "100.128.0.1",
            "172.15.255.255",
            "172.32.0.1",
            "169.253.0.1",
            "192.0.1.1",
            "198.17.255.255",
            "198.20.0.1",
            "223.255.255.254",
            "2001:db8::1",
            "2001:db8:ffff::7",
            "::ffff:192.0.2.7",
            "64:ff9b::c000:207",
            "2002:c000:207::1",
            "2001:1::1",
            "2001:3::1",
        ];
        for text in admitted {
            assert!(is_public(address(text)), "{text} must be public");
        }
    }

    #[test]
    fn the_public_policy_refuses_a_private_address_and_the_operators_may_admit_it() {
        assert!(!Destinations::public().admits(address("10.0.0.1")));
        assert!(Destinations::public().admits(address("192.0.2.7")));
        let widened = Destinations::configured(true, None).expect("a policy");
        assert!(widened.admits(address("10.0.0.1")));
    }

    #[test]
    fn a_trust_anchor_file_that_cannot_be_read_is_an_error_rather_than_an_empty_store() {
        let error = Destinations::configured(false, Some(Path::new("/nonexistent/ca.crt")))
            .expect_err("an unreadable file");
        assert!(matches!(error, HttpError::TrustAnchors(_)), "{error}");
    }

    #[tokio::test]
    async fn a_screened_request_to_a_loopback_address_is_refused_before_it_connects() {
        let (address, request) = serving(answer("200 OK", "audio/wav", b"RIFF")).await;
        let error = send(
            Request::get(&format!("http://{address}/a.wav"))
                .expect("a request")
                .screened(&Destinations::public()),
            limits(),
        )
        .await
        .expect_err("a loopback address");
        assert!(
            matches!(error, HttpError::NotPublic { address, .. } if address.is_loopback()),
            "{error}"
        );
        // The stub never saw a request: it was refused before any connection.
        drop(request);
        // Positive control: the same request under a policy that admits private addresses gets through.
        let (address, request) = serving(answer("200 OK", "audio/wav", b"RIFF")).await;
        let response = send(
            Request::get(&format!("http://{address}/a.wav"))
                .expect("a request")
                .screened(&Destinations::configured(true, None).expect("a policy")),
            limits(),
        )
        .await
        .expect("an answer");
        assert_eq!(response.status, 200);
        assert!(
            request
                .await
                .expect("the stub's request")
                .starts_with("GET /a.wav")
        );
    }

    #[tokio::test]
    async fn a_screened_name_is_resolved_here_and_refused_when_it_points_inside() {
        let (address, _request) = serving(answer("200 OK", "audio/wav", b"RIFF")).await;
        let port = address.rsplit(':').next().expect("a port");
        let error = send(
            Request::get(&format!("http://localhost:{port}/a.wav"))
                .expect("a request")
                .screened(&Destinations::public()),
            limits(),
        )
        .await
        .expect_err("localhost resolves to loopback");
        assert!(matches!(error, HttpError::NotPublic { .. }), "{error}");
    }

    #[tokio::test]
    async fn a_saved_address_is_held_to_the_policy_a_request_to_it_is_beside_one_that_admits_it() {
        let public = Destinations::public();
        let private = Destinations::configured(true, None).expect("a policy");
        let refused = check_destination("127.0.0.1", 443, &public)
            .await
            .expect_err("loopback under the public policy");
        assert!(matches!(refused, HttpError::NotPublic { .. }), "{refused}");
        let bracketed = check_destination("[::1]", 443, &public)
            .await
            .expect_err("an IPv6 loopback literal");
        assert!(
            matches!(bracketed, HttpError::NotPublic { .. }),
            "{bracketed}"
        );
        // Positive controls: the same hosts under the policy that admits private addresses, and a public
        // address under the public one.
        assert!(check_destination("127.0.0.1", 443, &private).await.is_ok());
        assert!(check_destination("[::1]", 443, &private).await.is_ok());
        assert!(check_destination("203.0.113.9", 443, &public).await.is_ok());
        // A name that resolves to nothing is refused rather than saved.
        let unresolved = check_destination("nothing.invalid", 443, &private)
            .await
            .expect_err("an unresolvable name");
        assert!(
            matches!(unresolved, HttpError::Connect { .. }),
            "{unresolved}"
        );
    }

    #[tokio::test]
    async fn the_answers_headers_come_back_with_it() {
        let reply = b"HTTP/1.1 200 OK\r\nContent-Type: audio/wav\r\nETag: \"v7\"\r\nLast-Modified: Tue, 17 Nov 2026 08:00:00 GMT\r\nContent-Length: 4\r\nConnection: close\r\n\r\nRIFF".to_vec();
        let (address, _request) = serving(reply).await;
        let response = send(
            Request::get(&format!("http://{address}/a.wav")).expect("a request"),
            limits(),
        )
        .await
        .expect("an answer");
        assert_eq!(response.header("etag"), Some("\"v7\""));
        assert_eq!(
            response.header("last-modified"),
            Some("Tue, 17 Nov 2026 08:00:00 GMT")
        );
        assert_eq!(response.header("location"), None);
    }

    pub(crate) fn fixture(name: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/database-tls")
            .join(name)
    }

    /// A TLS stub on loopback serving the fixture leaf `rsa-sha256` (signed by `ca-rsa`, SAN
    /// `127.0.0.1`) and answering one request with `answer`.
    async fn serving_tls(answer: Vec<u8>) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio_rustls::rustls::ServerConfig;
        use tokio_rustls::rustls::pki_types::pem::PemObject;
        use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let certificates = CertificateDer::pem_file_iter(fixture("rsa-sha256.crt"))
            .expect("the leaf")
            .collect::<Result<Vec<_>, _>>()
            .expect("the leaf");
        let key = PrivateKeyDer::from_pem_file(fixture("rsa-sha256.key")).expect("the key");
        let config = ServerConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .expect("a server config");
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the stub");
        let address = listener.local_addr().expect("an address").to_string();
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(mut stream) = acceptor.accept(stream).await else {
                return;
            };
            let mut buffer = [0u8; 4096];
            let _ = stream.read(&mut buffer).await;
            let _ = stream.write_all(&answer).await;
            let _ = stream.shutdown().await;
        });
        address
    }

    #[tokio::test]
    async fn the_operators_trust_anchors_verify_a_server_the_bundled_roots_do_not() {
        let trusting =
            Destinations::configured(true, Some(&fixture("ca-rsa.crt"))).expect("a policy");
        let address = serving_tls(answer("200 OK", "audio/wav", b"RIFF")).await;
        let response = send(
            Request::get(&format!("https://{address}/a.wav"))
                .expect("a request")
                .screened(&trusting),
            limits(),
        )
        .await
        .expect("an answer over TLS");
        assert_eq!(response.body, b"RIFF");
        // Without the CA file the same server is refused at the handshake.
        let address = serving_tls(answer("200 OK", "audio/wav", b"RIFF")).await;
        let error = send(
            Request::get(&format!("https://{address}/a.wav"))
                .expect("a request")
                .screened(&Destinations::configured(true, None).expect("a policy")),
            limits(),
        )
        .await
        .expect_err("an untrusted certificate");
        assert!(matches!(error, HttpError::Tls { .. }), "{error}");
        // And a CA that did not sign it does not help.
        let address = serving_tls(answer("200 OK", "audio/wav", b"RIFF")).await;
        let other =
            Destinations::configured(true, Some(&fixture("other-ca.crt"))).expect("a policy");
        let error = send(
            Request::get(&format!("https://{address}/a.wav"))
                .expect("a request")
                .screened(&other),
            limits(),
        )
        .await
        .expect_err("a CA that did not sign the leaf");
        assert!(matches!(error, HttpError::Tls { .. }), "{error}");
    }

    /// What an HTTP/2 server on loopback saw of the one request it was sent.
    #[derive(Debug)]
    pub(crate) struct SeenOverHttp2 {
        pub(crate) version: hyper::Version,
        pub(crate) method: String,
        pub(crate) uri: String,
        pub(crate) headers: hyper::HeaderMap,
        pub(crate) body: Vec<u8>,
    }

    /// A TLS server on loopback (the fixture leaf, as `serving_tls`) that offers only `h2` and runs hyper's
    /// own HTTP/2 server, answering the one request with 200, an `apns-id` header and `{"ok":true}`.
    pub(crate) async fn serving_http2() -> (String, tokio::sync::oneshot::Receiver<SeenOverHttp2>) {
        use tokio_rustls::rustls::ServerConfig;
        use tokio_rustls::rustls::pki_types::pem::PemObject;
        use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let certificates = CertificateDer::pem_file_iter(fixture("rsa-sha256.crt"))
            .expect("the leaf")
            .collect::<Result<Vec<_>, _>>()
            .expect("the leaf");
        let key = PrivateKeyDer::from_pem_file(fixture("rsa-sha256.key")).expect("the key");
        let mut config = ServerConfig::builder_with_provider(Arc::new(
            tokio_rustls::rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .expect("versions")
        .with_no_client_auth()
        .with_single_cert(certificates, key)
        .expect("a server config");
        config.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the server");
        let address = listener.local_addr().expect("an address").to_string();
        let (seen_sender, seen) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let Ok(stream) = acceptor.accept(stream).await else {
                return;
            };
            let seen_sender = std::sync::Mutex::new(Some(seen_sender));
            let service = hyper::service::service_fn(
                move |incoming: hyper::Request<hyper::body::Incoming>| {
                    let sender = seen_sender.lock().expect("the lock").take();
                    async move {
                        let version = incoming.version();
                        let method = incoming.method().to_string();
                        let uri = incoming.uri().to_string();
                        let headers = incoming.headers().clone();
                        let body = incoming
                            .into_body()
                            .collect()
                            .await
                            .expect("the body")
                            .to_bytes()
                            .to_vec();
                        if let Some(sender) = sender {
                            let _ = sender.send(SeenOverHttp2 {
                                version,
                                method,
                                uri,
                                headers,
                                body,
                            });
                        }
                        hyper::Response::builder()
                            .status(200)
                            .header("apns-id", "0f1e2d3c-0000-4000-8000-000000000001")
                            .header("content-type", "application/json")
                            .body(Full::new(Bytes::from_static(b"{\"ok\":true}")))
                    }
                },
            );
            let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(stream), service)
                .await;
        });
        (address, seen)
    }

    #[tokio::test]
    async fn a_request_over_http2_reaches_an_http2_server_with_its_headers_and_body() {
        let trusting =
            Destinations::configured(true, Some(&fixture("ca-rsa.crt"))).expect("a policy");
        let (address, seen) = serving_http2().await;
        let response = send(
            Request::post(
                &format!("https://{address}/3/device/abc?x=1"),
                "application/json",
                b"{\"aps\":{}}".to_vec(),
            )
            .expect("a request")
            .header("apns-push-type", "voip")
            .expect("a header")
            .secret_header("authorization", "bearer t0ken")
            .expect("a header")
            .over_http2()
            .screened(&trusting),
            limits(),
        )
        .await
        .expect("an answer over HTTP/2");
        assert_eq!(response.status, 200);
        assert_eq!(response.body, b"{\"ok\":true}");
        assert_eq!(response.content_type.as_deref(), Some("application/json"));
        assert_eq!(
            response.header("apns-id"),
            Some("0f1e2d3c-0000-4000-8000-000000000001")
        );
        let seen = seen.await.expect("the server saw the request");
        assert_eq!(seen.version, hyper::Version::HTTP_2);
        assert_eq!(seen.method, "POST");
        // The :scheme, :authority and :path the server rebuilt its URI from.
        assert_eq!(seen.uri, format!("https://{address}/3/device/abc?x=1"));
        assert_eq!(seen.headers.get("apns-push-type").expect("sent"), "voip");
        assert_eq!(
            seen.headers.get("authorization").expect("sent"),
            "bearer t0ken"
        );
        assert_eq!(
            seen.headers.get("content-type").expect("sent"),
            "application/json"
        );
        assert_eq!(seen.body, b"{\"aps\":{}}");
    }

    #[tokio::test]
    async fn http2_is_refused_over_plain_http_and_to_a_server_that_does_not_agree_to_it() {
        let error = send(
            Request::get("http://127.0.0.1:9/a")
                .expect("a request")
                .over_http2(),
            limits(),
        )
        .await
        .expect_err("plain HTTP/2");
        assert!(error.to_string().contains("over TLS only"), "{error}");
        // A TLS server that offers no ALPN protocol at all is not spoken to in HTTP/1.1 instead.
        let trusting =
            Destinations::configured(true, Some(&fixture("ca-rsa.crt"))).expect("a policy");
        let address = serving_tls(answer("200 OK", "text/plain", b"one")).await;
        let error = send(
            Request::get(&format!("https://{address}/a"))
                .expect("a request")
                .over_http2()
                .screened(&trusting),
            limits(),
        )
        .await
        .expect_err("no h2 in the handshake");
        assert!(
            error.to_string().contains("did not agree to HTTP/2"),
            "{error}"
        );
        // The positive control: the same server answers the same request in HTTP/1.1.
        let address = serving_tls(answer("200 OK", "text/plain", b"one")).await;
        let response = send(
            Request::get(&format!("https://{address}/a"))
                .expect("a request")
                .screened(&trusting),
            limits(),
        )
        .await
        .expect("an answer in HTTP/1.1");
        assert_eq!(response.body, b"one");
    }
}
