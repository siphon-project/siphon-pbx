//! The XCAP server (RFC 4825) for an IMS line's simservs document (TS 24.623), on a listener of its own.
//!
//! **Not the main router.** No host-site resolution, no `X-Forwarded-For`, no UI fallback, no session: the
//! only caller is the IMS front-end, which authenticates the handset (GBA or equivalent), terminates TLS and
//! then talks to this over a protected network. What this trusts is therefore stated, and checked, in order:
//!
//! 1. the connected address is in the trusted networks (403, no body);
//! 2. there is no `Origin` header, which no front-end sends and every browser does (403);
//! 3. exactly one `Authorization: Bearer` carries the shared token, compared in constant time (401);
//! 4. exactly one `X-3GPP-Asserted-Identity` header, a comma-separated list of quoted `sip:` and `tel:`
//!    URIs (TS 24.109), parses (403);
//! 5. the XUI in the path is one of the asserted identities, and the asserted identities that are bound to
//!    an IMS line name exactly one distinct line (403 otherwise). A handset without an ISIM uses a
//!    temporary public identity as its XUI, and the front-end asserts the whole implicit registration set,
//!    so the XUI itself need not be bound; the line is whichever one the set's bound identities name.
//!
//! That line alone gives the tenant and the extension. `X-3GPP-Intended-Identity` is never read.

use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, State};
use axum::http::header::{
    ALLOW, CONTENT_TYPE, ETAG, HeaderMap, HeaderName, HeaderValue, IF_MATCH, IF_NONE_MATCH, ORIGIN,
    WWW_AUTHENTICATE,
};
use axum::http::request::Parts;
use axum::http::{Method, Request, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::error::Error;
use siphon_pbx_core::ims_lines::{self, ServedIdentity, ServedLine};
use siphon_pbx_core::password;
use siphon_pbx_core::simservs::selector::{Selector, SelectorError};
use siphon_pbx_core::simservs::store::{self, Operation, Preconditions, Reply, StoreError};
use siphon_pbx_core::simservs::{
    ATTRIBUTE_CONTENT_TYPE, CONTENT_TYPE as DOCUMENT_CONTENT_TYPE, ELEMENT_CONTENT_TYPE, error,
};
use siphon_pbx_core::trunks::SourceNetwork;

/// The largest body a PUT may carry. A simservs document with every rule this server keeps is a few
/// kilobytes.
pub const MAX_BODY_BYTES: usize = 64 * 1024;

/// The header the front-end asserts the authenticated identities in (TS 24.109).
pub const ASSERTED_IDENTITY: HeaderName = HeaderName::from_static("x-3gpp-asserted-identity");

/// The root of every URI this serves (RFC 4825 section 6, the AUID of TS 24.623 and the `users` tree).
const USERS_ROOT: &str = "/simservs.ngn.etsi.org/users/";

/// The document's name inside a user's directory.
const DOCUMENT_NAME: &str = "simservs.xml";

/// The separator between the document and a node selector.
const NODE_SEPARATOR: &str = "/~~/";

const CHALLENGE: &str = r#"Bearer realm="xcap""#;

/// What the XCAP server needs: the database, the front-end's token and the networks it connects from.
#[derive(Clone)]
pub struct XcapState {
    database: Database,
    token: Arc<str>,
    sources: Arc<[SourceNetwork]>,
}

impl XcapState {
    /// The state of a listener that trusts `sources` and requires `token`.
    pub fn new(database: Database, token: &str, sources: Vec<SourceNetwork>) -> Self {
        Self {
            database,
            token: Arc::from(token),
            sources: sources.into(),
        }
    }
}

/// The XCAP server's routes: everything is one handler, because the paths carry an XUI and a selector that
/// no route pattern can read, and everything that is not a simservs document is a 404.
pub fn router(state: XcapState) -> Router {
    Router::new().fallback(serve).with_state(state)
}

/// Connections that have already completed their TLS handshake, as a listener `axum::serve` can take. The
/// peer address travels with each, so the source check sees the same address it sees on plain HTTP.
struct Accepted<Io> {
    connections: tokio::sync::mpsc::Receiver<(Io, SocketAddr)>,
    local_address: SocketAddr,
}

impl<Io> axum::serve::Listener for Accepted<Io>
where
    Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    type Io = Io;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.connections.recv().await {
            Some(connection) => connection,
            // The acceptor is gone, so no connection will ever come: stay quiet and let the caller's
            // task be aborted, as it is on shutdown, rather than spin.
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(self.local_address)
    }
}

/// Serve the XCAP router over `connections` (already-handshaken streams with their peers) until the task
/// is dropped. Connect info is the peer address, as with [`router`] on a TCP listener.
pub async fn serve_accepted<Io>(
    connections: tokio::sync::mpsc::Receiver<(Io, SocketAddr)>,
    local_address: SocketAddr,
    state: XcapState,
) -> std::io::Result<()>
where
    Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    use axum::serve::ListenerExt;
    // `tap_io` with nothing to do is what lets axum's own impl of connect info for a tapped listener
    // supply the peer address: an impl for our listener type cannot be written outside axum.
    let listener = Accepted {
        connections,
        local_address,
    }
    .tap_io(|_connection| {});
    axum::serve(
        listener,
        router(state).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
}

/// What the request's path names.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// The whole document.
    Document,
    /// An element or an attribute of it: the selector, still percent-encoded.
    Node(String),
}

/// The XUI (still percent-encoded) and the target of a path, or `None` for anything else, the
/// `xcap-caps` and `global` trees included.
fn parse_path(path: &str) -> Option<(&str, Target)> {
    let rest = path.strip_prefix(USERS_ROOT)?;
    let (xui, tail) = rest.split_once('/')?;
    if xui.is_empty() {
        return None;
    }
    if tail == DOCUMENT_NAME {
        return Some((xui, Target::Document));
    }
    let selector = tail
        .strip_prefix(DOCUMENT_NAME)?
        .strip_prefix(NODE_SEPARATOR)?;
    (!selector.is_empty()).then(|| (xui, Target::Node(selector.to_owned())))
}

/// `text` with its `%XX` escapes decoded, once. `None` for a malformed escape or a result that is not UTF-8.
fn percent_decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let digits = text.get(index + 1..index + 3)?;
            if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return None;
            }
            decoded.push(u8::from_str_radix(digits, 16).ok()?);
            index += 3;
        } else {
            decoded.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(decoded).ok()
}

/// The identities of an `X-3GPP-Asserted-Identity` value: a comma-separated list of quoted SIP and tel URIs
/// (TS 24.109). `None` when it is empty, when an entry is not quoted, or when an entry is no such URI.
fn parse_asserted(value: &str) -> Option<Vec<ServedIdentity>> {
    let mut identities = Vec::new();
    let mut entry = String::new();
    let mut quoted = false;
    for character in value.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                entry.push(character);
            }
            ',' if !quoted => {
                identities.push(parse_entry(&entry)?);
                entry.clear();
            }
            _ => entry.push(character),
        }
    }
    if quoted {
        return None;
    }
    identities.push(parse_entry(&entry)?);
    Some(identities)
}

fn parse_entry(entry: &str) -> Option<ServedIdentity> {
    let uri = entry.trim().strip_prefix('"')?.strip_suffix('"')?;
    // A URI, bare: the name-addr forms ServedIdentity reads are not what TS 24.109 puts in this header.
    if uri.contains(['<', '>', '"']) {
        return None;
    }
    ServedIdentity::parse(uri)
}

fn status(status: StatusCode) -> Response {
    status.into_response()
}

/// A response that ends a request early, boxed so a `Result` carrying one stays small.
type Refused = Box<Response>;

fn refused(code: StatusCode) -> Refused {
    Box::new(status(code))
}

fn unauthorised() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(WWW_AUTHENTICATE, HeaderValue::from_static(CHALLENGE))],
    )
        .into_response()
}

fn not_allowed(allow: &'static str) -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(ALLOW, HeaderValue::from_static(allow))],
    )
        .into_response()
}

fn quoted(etag: &str) -> Result<HeaderValue, Refused> {
    HeaderValue::from_str(&format!("\"{etag}\"")).map_err(|_| {
        tracing::error!(%etag, "an ETag could not be written as a header value");
        refused(StatusCode::INTERNAL_SERVER_ERROR)
    })
}

/// A response with the document's ETag and, when there is a body, its type.
fn answer(code: StatusCode, etag: &str, content: Option<(&'static str, String)>) -> Response {
    let etag = match quoted(etag) {
        Ok(etag) => etag,
        Err(response) => return *response,
    };
    match content {
        Some((content_type, body)) => (
            code,
            [
                (ETAG, etag),
                (CONTENT_TYPE, HeaderValue::from_static(content_type)),
            ],
            body,
        )
            .into_response(),
        None => (code, [(ETAG, etag)]).into_response(),
    }
}

/// Steps 1 to 4: who is calling, and the identities asserted for the handset.
fn authenticate(state: &XcapState, parts: &Parts) -> Result<Vec<ServedIdentity>, Refused> {
    let source = parts
        .extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(address)| address.ip().to_canonical());
    let Some(source) =
        source.filter(|source| state.sources.iter().any(|net| net.contains(*source)))
    else {
        tracing::warn!(source = ?source, "an XCAP request from outside the trusted sources was refused");
        return Err(refused(StatusCode::FORBIDDEN));
    };
    if parts.headers.contains_key(ORIGIN) {
        tracing::warn!(%source, "an XCAP request carrying an Origin header was refused");
        return Err(refused(StatusCode::FORBIDDEN));
    }
    let Some(token) = crate::internal::bearer(&parts.headers) else {
        return Err(Box::new(unauthorised()));
    };
    if !password::secret_matches(token, &state.token) {
        tracing::warn!(%source, "an XCAP request with the wrong token was refused");
        return Err(Box::new(unauthorised()));
    }
    let mut values = parts.headers.get_all(&ASSERTED_IDENTITY).iter();
    let asserted = match (values.next(), values.next()) {
        (Some(value), None) => value.to_str().ok().and_then(parse_asserted),
        _ => None,
    };
    asserted.ok_or_else(|| {
        tracing::warn!(%source, "an XCAP request without exactly one parsable asserted identity was refused");
        refused(StatusCode::FORBIDDEN)
    })
}

/// Step 5: the one line the asserted identities name, given that the XUI is one of them.
async fn served_line(
    state: &XcapState,
    xui: &str,
    asserted: &[ServedIdentity],
) -> Result<ServedLine, Refused> {
    let Some(xui) = percent_decode(xui).and_then(|text| ServedIdentity::parse(&text)) else {
        tracing::warn!("an XCAP request named an XUI that is no SIP or tel URI");
        return Err(refused(StatusCode::FORBIDDEN));
    };
    if !asserted.contains(&xui) {
        tracing::warn!("an XCAP request named an XUI that was not asserted");
        return Err(refused(StatusCode::FORBIDDEN));
    }
    let mut line: Option<ServedLine> = None;
    for identity in asserted {
        let found = match ims_lines::served(&state.database, identity).await {
            Ok(found) => found,
            Err(error) => {
                tracing::error!(%error, "reading the IMS line an asserted identity is bound to failed");
                return Err(refused(StatusCode::INTERNAL_SERVER_ERROR));
            }
        };
        let Some(found) = found else { continue };
        match &line {
            Some(first)
                if (&first.tenant, &first.extension) != (&found.tenant, &found.extension) =>
            {
                tracing::warn!("an XCAP request asserted identities bound to two different lines");
                return Err(refused(StatusCode::FORBIDDEN));
            }
            Some(_) => {}
            None => line = Some(found),
        }
    }
    line.ok_or_else(|| {
        tracing::warn!("an XCAP request asserted no identity bound to a line");
        refused(StatusCode::FORBIDDEN)
    })
}

/// The values of every header called `name`, as one list, or `None` when one is not text.
fn conditional(headers: &HeaderMap, name: HeaderName) -> Result<Option<String>, Refused> {
    let mut joined: Option<String> = None;
    for value in headers.get_all(name) {
        let text = value
            .to_str()
            .map_err(|_| refused(StatusCode::BAD_REQUEST))?;
        match &mut joined {
            Some(all) => {
                all.push_str(", ");
                all.push_str(text);
            }
            None => joined = Some(text.to_owned()),
        }
    }
    Ok(joined)
}

/// Whether the request's `Content-Type` is `expected`, ignoring parameters and case.
fn has_content_type(headers: &HeaderMap, expected: &str) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case(expected))
}

async fn serve(State(state): State<XcapState>, request: Request<Body>) -> Response {
    let (parts, body) = request.into_parts();
    let asserted = match authenticate(&state, &parts) {
        Ok(asserted) => asserted,
        Err(response) => return *response,
    };
    let Some((xui, target)) = parse_path(parts.uri.path()) else {
        return status(StatusCode::NOT_FOUND);
    };
    // Whole-document DELETE is refused before the line is looked up, as every other method that is not
    // served at this path is: the document always exists and cannot be removed.
    let allow = match target {
        Target::Document => "GET, PUT",
        Target::Node(_) => "GET, PUT, DELETE",
    };
    let method = parts.method.clone();
    let served_method = matches!(
        (&target, &method),
        (_, &Method::GET | &Method::PUT) | (Target::Node(_), &Method::DELETE)
    );
    if !served_method {
        return not_allowed(allow);
    }
    let line = match served_line(&state, xui, &asserted).await {
        Ok(line) => line,
        Err(response) => return *response,
    };
    carry_out(&state, &line, &parts, body, target).await
}

async fn carry_out(
    state: &XcapState,
    line: &ServedLine,
    parts: &Parts,
    body: Body,
    target: Target,
) -> Response {
    let selector = match &target {
        Target::Document => None,
        Target::Node(encoded) => match parse_selector(&parts.uri, encoded) {
            Ok(selector) => Some((selector, selector_text(encoded))),
            Err(response) => return *response,
        },
    };
    let if_match = match conditional(&parts.headers, IF_MATCH) {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let if_none_match = match conditional(&parts.headers, IF_NONE_MATCH) {
        Ok(value) => value,
        Err(response) => return *response,
    };
    let preconditions = Preconditions {
        if_match: if_match.as_deref(),
        if_none_match: if_none_match.as_deref(),
    };

    let writing = parts.method == Method::PUT;
    let bytes = if writing {
        let expected = match &selector {
            None => DOCUMENT_CONTENT_TYPE,
            Some((selector, _)) if selector.attribute().is_some() => ATTRIBUTE_CONTENT_TYPE,
            Some(_) => ELEMENT_CONTENT_TYPE,
        };
        if !has_content_type(&parts.headers, expected) {
            return status(StatusCode::UNSUPPORTED_MEDIA_TYPE);
        }
        match to_bytes(body, MAX_BODY_BYTES).await {
            Ok(bytes) => bytes,
            Err(_) => return status(StatusCode::PAYLOAD_TOO_LARGE),
        }
    } else {
        axum::body::Bytes::new()
    };

    let operation = match (&parts.method, &selector) {
        (&Method::GET, None) => Operation::GetDocument,
        (&Method::GET, Some((selector, _))) => Operation::GetNode(selector),
        (&Method::PUT, None) => Operation::PutDocument(&bytes),
        (&Method::PUT, Some((selector, _))) if selector.attribute().is_some() => {
            Operation::PutAttribute(selector, &bytes)
        }
        (&Method::PUT, Some((selector, _))) => Operation::PutElement(selector, &bytes),
        (_, Some((selector, _))) => Operation::DeleteNode(selector),
        // Refused as a 405 before this is reached.
        (_, None) => return not_allowed("GET, PUT"),
    };
    let change = match (&parts.method, &selector) {
        (method, Some((_, text))) => format!("{method} {text}"),
        (method, None) => format!("{method} document"),
    };

    match store::handle(&state.database, line, operation, preconditions).await {
        Ok(reply) => respond(line, &change, reply),
        Err(error) => refuse(line, &change, error),
    }
}

/// The selector as a client wrote it, for the log.
fn selector_text(encoded: &str) -> String {
    percent_decode(encoded).unwrap_or_else(|| encoded.to_owned())
}

/// The selector of a request, decoded once, with the namespace bindings of its query.
fn parse_selector(uri: &Uri, encoded: &str) -> Result<Selector, Refused> {
    let expression = percent_decode(encoded).ok_or_else(|| refused(StatusCode::BAD_REQUEST))?;
    let query = match uri.query() {
        Some(query) => Some(percent_decode(query).ok_or_else(|| refused(StatusCode::BAD_REQUEST))?),
        None => None,
    };
    Selector::parse(&expression, query.as_deref()).map_err(|error| match error {
        // A valid selector for something this server does not serve is a node it does not have.
        SelectorError::Unsupported(_) => refused(StatusCode::NOT_FOUND),
        _ => refused(StatusCode::BAD_REQUEST),
    })
}

fn respond(line: &ServedLine, change: &str, reply: Reply) -> Response {
    match reply {
        Reply::NotModified { etag } => answer(StatusCode::NOT_MODIFIED, &etag, None),
        Reply::Document { etag, body } => {
            answer(StatusCode::OK, &etag, Some((DOCUMENT_CONTENT_TYPE, body)))
        }
        Reply::Node {
            etag,
            content_type,
            body,
        } => answer(StatusCode::OK, &etag, Some((content_type, body))),
        Reply::Written { etag, created, .. } => {
            tracing::info!(
                tenant = %line.tenant,
                extension = %line.extension,
                %change,
                %etag,
                created,
                "a simservs document was changed over XCAP"
            );
            let code = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            answer(code, &etag, None)
        }
        Reply::Deleted { etag, .. } => {
            tracing::info!(
                tenant = %line.tenant,
                extension = %line.extension,
                %change,
                %etag,
                "a simservs document was changed over XCAP"
            );
            answer(StatusCode::OK, &etag, None)
        }
    }
}

fn refuse(line: &ServedLine, change: &str, error: StoreError) -> Response {
    match error {
        StoreError::Xcap(refusal) => (
            StatusCode::CONFLICT,
            [(CONTENT_TYPE, HeaderValue::from_static(error::CONTENT_TYPE))],
            refusal.document(),
        )
            .into_response(),
        StoreError::PreconditionFailed { etag } => {
            answer(StatusCode::PRECONDITION_FAILED, &etag, None)
        }
        StoreError::NotFound(_) => status(StatusCode::NOT_FOUND),
        StoreError::Core(Error::NotFound(what)) => {
            tracing::warn!(
                tenant = %line.tenant,
                extension = %line.extension,
                %change,
                what,
                "the IMS line an XCAP request named is gone"
            );
            status(StatusCode::NOT_FOUND)
        }
        StoreError::Core(error) => {
            tracing::error!(
                tenant = %line.tenant,
                extension = %line.extension,
                %change,
                %error,
                "an XCAP request failed"
            );
            status(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_users_simservs_document_and_its_nodes_are_paths() {
        let xui = "sip%3A%2B15550101%40ims.example.test";
        assert_eq!(
            parse_path(&format!("{USERS_ROOT}{xui}/simservs.xml")),
            Some((xui, Target::Document))
        );
        assert_eq!(
            parse_path(&format!(
                "{USERS_ROOT}{xui}/simservs.xml/~~/simservs/communication-diversion/@active"
            )),
            Some((
                xui,
                Target::Node("simservs/communication-diversion/@active".to_owned())
            ))
        );
        for other in [
            "/",
            "/xcap-caps/global/index",
            "/simservs.ngn.etsi.org/global/simservs.xml",
            "/simservs.ngn.etsi.org/users/",
            "/simservs.ngn.etsi.org/users//simservs.xml",
            "/simservs.ngn.etsi.org/users/a/other.xml",
            "/simservs.ngn.etsi.org/users/a/simservs.xml/",
            "/simservs.ngn.etsi.org/users/a/simservs.xml/~~/",
            "/simservs.ngn.etsi.org/users/a/simservs.xmlx",
            "/simservs.ngn.etsi.org/users/a/simservs.xml/extra",
            "/simservs.ngn.etsi.org/users/a",
        ] {
            assert_eq!(parse_path(other), None, "{other}");
        }
    }

    #[test]
    fn percent_decoding_happens_once_and_refuses_what_is_not_an_escape() {
        assert_eq!(percent_decode("a%2Bb%40c").as_deref(), Some("a+b@c"));
        // Once: an encoded percent stays an encoded escape for whoever reads it next.
        assert_eq!(percent_decode("%2541").as_deref(), Some("%41"));
        assert_eq!(percent_decode("plain").as_deref(), Some("plain"));
        assert_eq!(percent_decode("%4"), None);
        assert_eq!(percent_decode("%zz"), None);
        assert_eq!(percent_decode("%ff"), None, "not UTF-8");
    }

    #[test]
    fn an_asserted_identity_header_is_a_list_of_quoted_sip_and_tel_uris() {
        let one = parse_asserted(r#""sip:+15550101@ims.example.test""#).expect("one");
        assert_eq!(one.len(), 1);
        let two =
            parse_asserted(r#""sip:+15550101@ims.example.test", "tel:+15550101""#).expect("two");
        assert_eq!(two.len(), 2);
        assert_eq!(two[1].msisdn.as_deref(), Some("+15550101"));
        for bad in [
            "",
            "sip:+15550101@ims.example.test",
            r#""sip:+15550101@ims.example.test","#,
            r#""sip:+15550101@ims.example.test" "tel:+15550101""#,
            r#""http://example.com/""#,
            r#""<sip:+15550101@ims.example.test>""#,
            r#""sip:+15550101@ims.example.test"#,
            r#""tel:not-a-number""#,
        ] {
            assert!(parse_asserted(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_content_type_is_matched_without_its_parameters_or_case() {
        let mut headers = HeaderMap::new();
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("Application/XCAP-El+xml; charset=utf-8"),
        );
        assert!(has_content_type(&headers, ELEMENT_CONTENT_TYPE));
        assert!(!has_content_type(&headers, ATTRIBUTE_CONTENT_TYPE));
        assert!(!has_content_type(&HeaderMap::new(), ELEMENT_CONTENT_TYPE));
    }
}
