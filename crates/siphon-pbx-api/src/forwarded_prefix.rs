//! The path prefix a trusted proxy serves the interface under (`X-Forwarded-Prefix: /pbx`).
//!
//! The proxy strips the prefix before it forwards a request, so every route here stays a root path. Only what
//! is sent back to the browser changes: the page names its base (`ui`), and a `Location` the server writes is
//! put under the prefix ([`apply`]).
//!
//! The header is believed only on a request that the trusted proxy sign-in would let in as the proxy: it
//! connected from one of the proxy's networks and carries the proxy's secret. From anywhere else it is
//! ignored and the interface is served at `/`, as it is without the header. From the proxy, a value that is
//! not a plain path is refused with a 400, since the proxy is the one that can fix it.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use siphon_pbx_core::trusted_proxy::TrustedProxy;

use crate::error::ApiError;
use crate::trusted_proxy::SECRET;

/// The header the proxy names the prefix in.
pub const HEADER: &str = "x-forwarded-prefix";

/// The longest prefix taken, in bytes.
const MAXIMUM_BYTES: usize = 256;

/// The prefix a trusted proxy gave, on the request: `/pbx`, with a leading slash and none at the end. Absent
/// when there was none, or it was not the proxy's, or it was `/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ForwardedPrefix(pub String);

/// The path a link or redirect URI this server writes must start with, so it reaches the server through the
/// proxy: `/pbx` under a trusted proxy's prefix, and `""` otherwise (no header, one that is not the proxy's,
/// or the root).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LinkPrefix(pub String);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for LinkPrefix {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _state: &S,
    ) -> Result<Self, Self::Rejection> {
        Ok(Self(
            parts
                .extensions
                .get::<ForwardedPrefix>()
                .map(|prefix| prefix.0.clone())
                .unwrap_or_default(),
        ))
    }
}

/// Marks a response whose page names a `<base>`, which the policy's `base-uri` must then allow.
#[derive(Clone, Copy, Debug)]
pub(crate) struct NamesBase;

/// The prefix a header value names: `None` for the root, `Some("/pbx")` for `/pbx` or `/pbx/`.
///
/// It must be a path made only of visible ASCII, starting with `/`, with no `//`, no `..`, and none of `?`,
/// `#`, `\` or `%`: a `%2e%2e` is a `..` to a browser. At most 256 bytes.
pub(crate) fn parse(value: &[u8]) -> Result<Option<String>, &'static str> {
    if value.len() > MAXIMUM_BYTES {
        return Err("it is longer than 256 bytes");
    }
    if !value.iter().all(|byte| (0x21..=0x7e).contains(byte)) {
        return Err("it holds a control character, a space or a byte past ASCII");
    }
    if value.first() != Some(&b'/') {
        return Err("it must start with /");
    }
    if value
        .iter()
        .any(|byte| matches!(byte, b'?' | b'#' | b'\\' | b'%'))
    {
        return Err("it is a path: no ?, #, \\ or %");
    }
    if value.windows(2).any(|pair| pair == b"//") {
        return Err("it has an empty segment (//)");
    }
    if value.windows(2).any(|pair| pair == b"..") {
        return Err("it has a .. in it");
    }
    let text = std::str::from_utf8(value).map_err(|_| "it is not ASCII")?;
    let text = text.strip_suffix('/').unwrap_or(text);
    Ok((!text.is_empty()).then(|| text.to_owned()))
}

/// What the header on `headers` says, when it is to be believed: `Ok(None)` when it is absent, ignored, or the
/// root; an error when the proxy sent one that is no path.
fn from_proxy(
    trusted_proxy: Option<&TrustedProxy>,
    peer: Option<SocketAddr>,
    headers: &HeaderMap,
) -> Result<Option<String>, &'static str> {
    let mut lines = headers.get_all(HEADER).iter();
    let (Some(first), Some(proxy), Some(peer)) = (lines.next(), trusted_proxy, peer) else {
        return Ok(None);
    };
    let presented = headers.get(SECRET).map(|value| value.as_bytes());
    if !proxy.admits(peer.ip(), presented) {
        return Ok(None);
    }
    if lines.next().is_some() {
        return Err("it is given more than once");
    }
    parse(first.as_bytes())
}

/// Put `location` under `prefix` when it is a path on this server (`/x`). A relative one, and one that names
/// another origin, are left as they are.
fn prefixed(prefix: &str, location: &str) -> Option<String> {
    (location.starts_with('/') && !location.starts_with("//"))
        .then(|| format!("{prefix}{location}"))
}

/// Believe the header where it is the proxy's, and put the `Location` of a redirect, or of a `201 Created`,
/// under the prefix it names. A request without the header, or with one that is not believed, goes through
/// untouched.
pub(crate) async fn apply(
    State(trusted_proxy): State<Option<Arc<TrustedProxy>>>,
    mut request: Request,
    next: Next,
) -> Response {
    if !request.headers().contains_key(HEADER) {
        return next.run(request).await;
    }
    let peer = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| *peer);
    let prefix = match from_proxy(trusted_proxy.as_deref(), peer, request.headers()) {
        Ok(prefix) => prefix,
        Err(why) => {
            tracing::error!(
                path = request.uri().path(),
                "the trusted proxy's X-Forwarded-Prefix was refused: {why}"
            );
            return ApiError::new(
                StatusCode::BAD_REQUEST,
                "forwarded_prefix_invalid",
                format!("X-Forwarded-Prefix is not a path prefix: {why}"),
            )
            .into_response();
        }
    };
    let Some(prefix) = prefix else {
        return next.run(request).await;
    };
    request
        .extensions_mut()
        .insert(ForwardedPrefix(prefix.clone()));
    let mut response = next.run(request).await;
    let status = response.status();
    if status.is_redirection() || status == StatusCode::CREATED {
        let moved = response
            .headers()
            .get(header::LOCATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|location| prefixed(&prefix, location))
            .and_then(|location| header::HeaderValue::from_str(&location).ok());
        if let Some(location) = moved {
            response.headers_mut().insert(header::LOCATION, location);
        }
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::body::Body;
    use axum::http::HeaderValue;
    use axum::middleware::from_fn_with_state;
    use axum::routing::get;
    use siphon_pbx_core::trunks::SourceNetwork;
    use tower::ServiceExt;

    const SECRET_VALUE: &str = "0123456789abcdef0123456789abcdef";

    /// A server with a trusted proxy at 192.0.2.0/24, which answers `/seen` with the prefix it was given and
    /// `/moved`, `/made` and `/away` with the redirects and the creation a route can send.
    fn server(with_proxy: bool) -> Router {
        let proxy = with_proxy.then(|| {
            Arc::new(TrustedProxy::new(
                vec![SourceNetwork::parse_deployment_network("192.0.2.0/24").expect("network")],
                SECRET_VALUE,
            ))
        });
        let redirect = |status: StatusCode, location: &'static str| {
            move || async move { (status, [(header::LOCATION, location)]).into_response() }
        };
        Router::new()
            .route(
                "/seen",
                get(|request: Request| async move {
                    request
                        .extensions()
                        .get::<ForwardedPrefix>()
                        .map_or_else(|| "none".to_owned(), |prefix| prefix.0.clone())
                }),
            )
            .route(
                "/link",
                get(|LinkPrefix(prefix): LinkPrefix| async move { format!("[{prefix}]") }),
            )
            .route("/moved", get(redirect(StatusCode::FOUND, "/?oidc_error=x")))
            .route(
                "/made",
                get(redirect(StatusCode::CREATED, "/api/v1/things/7")),
            )
            .route("/relative", get(redirect(StatusCode::SEE_OTHER, "flows/3")))
            .route(
                "/away",
                get(redirect(StatusCode::FOUND, "https://example.com/x")),
            )
            .layer(from_fn_with_state(proxy, apply))
    }

    async fn ask(
        router: Router,
        path: &str,
        peer: &str,
        prefix: Option<&str>,
        secret: Option<&str>,
    ) -> (StatusCode, Option<String>, String) {
        let mut builder = Request::builder().uri(path);
        if let Some(prefix) = prefix {
            builder = builder.header(HEADER, prefix);
        }
        if let Some(secret) = secret {
            builder = builder.header(SECRET, secret);
        }
        let mut request = builder.body(Body::empty()).expect("request");
        let peer: std::net::IpAddr = peer.parse().expect("address");
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(peer, 40000)));
        let response = router.oneshot(request).await.expect("response");
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|value: &HeaderValue| value.to_str().expect("ascii").to_owned());
        let body = axum::body::to_bytes(response.into_body(), 1 << 16)
            .await
            .expect("body");
        (
            status,
            location,
            String::from_utf8_lossy(&body).into_owned(),
        )
    }

    #[tokio::test]
    async fn links_are_written_under_the_trusted_proxys_prefix_and_no_one_elses() {
        let router = server(true);
        let write = |peer: &'static str, prefix: Option<&'static str>, secret| {
            let router = router.clone();
            async move { ask(router, "/link", peer, prefix, secret).await.2 }
        };
        // THE POSITIVE CONTROL: the proxy's own prefix is what a link is written under, a trailing slash
        // taken off, and none from the proxy is none.
        assert_eq!(
            write("192.0.2.9", Some("/pbx/"), Some(SECRET_VALUE)).await,
            "[/pbx]"
        );
        assert_eq!(write("192.0.2.9", None, Some(SECRET_VALUE)).await, "[]");
        // The same header from another address, or without the secret, writes nothing under it.
        assert_eq!(
            write("203.0.113.9", Some("/pbx"), Some(SECRET_VALUE)).await,
            "[]"
        );
        assert_eq!(write("192.0.2.9", Some("/pbx"), None).await, "[]");
        // And with no trusted proxy at all.
        assert_eq!(
            ask(
                server(false),
                "/link",
                "192.0.2.9",
                Some("/pbx"),
                Some(SECRET_VALUE)
            )
            .await
            .2,
            "[]"
        );
    }

    #[tokio::test]
    async fn the_prefix_is_believed_from_the_trusted_proxy_only() {
        let router = server(true);
        let from_proxy = ask(
            router.clone(),
            "/seen",
            "192.0.2.9",
            Some("/pbx/"),
            Some(SECRET_VALUE),
        )
        .await;
        assert_eq!(
            (from_proxy.0, from_proxy.2.as_str()),
            (StatusCode::OK, "/pbx")
        );
        // No header: nothing changes.
        let none = ask(
            router.clone(),
            "/seen",
            "192.0.2.9",
            None,
            Some(SECRET_VALUE),
        )
        .await;
        assert_eq!(none.2, "none");
        // The right source with the wrong or no secret, and the right secret from another source: ignored,
        // even where the value is not a path.
        for (peer, secret) in [
            ("192.0.2.9", Some("not-the-secret-not-the-secret-0000")),
            ("192.0.2.9", None),
            ("198.51.100.9", Some(SECRET_VALUE)),
        ] {
            for prefix in ["/pbx", "/pbx/../x", "//x"] {
                let ignored = ask(router.clone(), "/seen", peer, Some(prefix), secret).await;
                assert_eq!(
                    (ignored.0, ignored.2.as_str()),
                    (StatusCode::OK, "none"),
                    "{peer} {prefix}"
                );
            }
        }
        // The root is no prefix.
        let root = ask(router, "/seen", "192.0.2.9", Some("/"), Some(SECRET_VALUE)).await;
        assert_eq!(root.2, "none");
    }

    #[tokio::test]
    async fn with_no_trusted_proxy_the_header_is_never_believed() {
        let router = server(false);
        let ignored = ask(
            router,
            "/seen",
            "192.0.2.9",
            Some("/pbx"),
            Some(SECRET_VALUE),
        )
        .await;
        assert_eq!((ignored.0, ignored.2.as_str()), (StatusCode::OK, "none"));
    }

    #[tokio::test]
    async fn a_prefix_from_the_proxy_that_is_no_path_is_a_400() {
        let router = server(true);
        for prefix in [
            "/pbx/../x",
            "/pbx//x",
            "//x",
            "/pbx?x=1",
            "/pbx#x",
            "/pbx\\x",
            "pbx",
            "/pb x",
            &format!("/{}", "a".repeat(256)),
        ] {
            let refused = ask(
                router.clone(),
                "/seen",
                "192.0.2.9",
                Some(prefix),
                Some(SECRET_VALUE),
            )
            .await;
            assert_eq!(refused.0, StatusCode::BAD_REQUEST, "{prefix}");
            assert!(
                refused.2.contains("forwarded_prefix_invalid"),
                "{}",
                refused.2
            );
        }
        // A tab is the one control character a header value can carry, so it is given as raw bytes.
        let mut request = Request::builder()
            .uri("/seen")
            .header(SECRET, SECRET_VALUE)
            .body(Body::empty())
            .expect("request");
        request
            .headers_mut()
            .insert(HEADER, HeaderValue::from_bytes(b"/pb\tx").expect("opaque"));
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new([192, 0, 2, 9].into(), 40000)));
        let response = router.clone().oneshot(request).await.expect("response");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        // Twice is no one prefix.
        let mut twice = Request::builder()
            .uri("/seen")
            .header(SECRET, SECRET_VALUE)
            .header(HEADER, "/a")
            .header(HEADER, "/b")
            .body(Body::empty())
            .expect("request");
        twice
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new([192, 0, 2, 9].into(), 40000)));
        assert_eq!(
            router.oneshot(twice).await.expect("response").status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[tokio::test]
    async fn a_location_on_this_server_goes_under_the_prefix_and_no_other_does() {
        let router = server(true);
        for (path, expected) in [
            ("/moved", Some("/pbx/?oidc_error=x")),
            ("/made", Some("/pbx/api/v1/things/7")),
            ("/relative", Some("flows/3")),
            ("/away", Some("https://example.com/x")),
        ] {
            let (_, location, _) = ask(
                router.clone(),
                path,
                "192.0.2.9",
                Some("/pbx"),
                Some(SECRET_VALUE),
            )
            .await;
            assert_eq!(location.as_deref(), expected, "{path}");
        }
        // Without the prefix, or from another source, the Location is as the route wrote it.
        let (_, plain, _) = ask(
            router.clone(),
            "/moved",
            "192.0.2.9",
            None,
            Some(SECRET_VALUE),
        )
        .await;
        assert_eq!(plain.as_deref(), Some("/?oidc_error=x"));
        let (_, other, _) = ask(
            router,
            "/moved",
            "198.51.100.9",
            Some("/pbx"),
            Some(SECRET_VALUE),
        )
        .await;
        assert_eq!(other.as_deref(), Some("/?oidc_error=x"));
    }

    #[test]
    fn a_path_is_a_prefix_with_its_trailing_slash_dropped() {
        for (given, expected) in [
            ("/pbx", Some("/pbx")),
            ("/pbx/", Some("/pbx")),
            ("/api/cores/0f3c-12/pbx", Some("/api/cores/0f3c-12/pbx")),
            ("/a_b.c~d-e", Some("/a_b.c~d-e")),
            ("/", None),
        ] {
            assert_eq!(
                parse(given.as_bytes()),
                Ok(expected.map(str::to_owned)),
                "{given}"
            );
        }
    }

    #[test]
    fn what_is_no_plain_path_is_refused() {
        let too_long = format!("/{}", "a".repeat(256));
        let just_fits = format!("/{}", "a".repeat(255));
        assert!(parse(just_fits.as_bytes()).is_ok());
        for refused in [
            "",
            "pbx",
            "pbx/",
            "//pbx",
            "/pbx//core",
            "/pbx/../admin",
            "/..",
            "/pbx/..",
            "/pbx?x=1",
            "/pbx#top",
            "/pbx\\core",
            "/pbx/%2e%2e/",
            "/pb\nx",
            "/pb\0x",
            "/pb\tx",
            "/pb\x7fx",
            "/pb x",
            "/pb\u{e9}x",
            "https://example.com/pbx",
            too_long.as_str(),
        ] {
            assert!(parse(refused.as_bytes()).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn only_a_path_on_this_server_goes_under_the_prefix() {
        assert_eq!(
            prefixed("/pbx", "/flows/3").as_deref(),
            Some("/pbx/flows/3")
        );
        assert_eq!(
            prefixed("/pbx", "/?oidc_error=x").as_deref(),
            Some("/pbx/?oidc_error=x")
        );
        assert_eq!(prefixed("/pbx", "flows/3"), None);
        assert_eq!(prefixed("/pbx", "//example.com/x"), None);
        assert_eq!(prefixed("/pbx", "https://example.com/x"), None);
    }
}
