//! `/mcp`: the Model Context Protocol over Streamable HTTP, for programs that work with an
//! organisation's setup, such as an assistant that builds call flows.
//!
//! The endpoint serves an organisation's hostnames only and takes the organisation's API tokens as
//! bearer tokens. A session cookie is ignored, and a request carrying an `Origin` (which a browser adds
//! to a page's requests) is refused, so no web page can reach it with anyone's credentials.
//!
//! Two generations of the protocol share the endpoint, and neither keeps a session:
//!
//! - revision 2026-07-28, where every request carries its protocol version and the client's
//!   capabilities in `_meta` and mirrors its version, method and name in headers that must match the
//!   body, and the server describes itself through `server/discover`;
//! - revisions 2025-11-25 and 2025-06-18, which begin with `initialize` and then name their version in
//!   the `MCP-Protocol-Version` header. No session is handed out, so every request after `initialize`
//!   stands on its own here as well.
//!
//! The version in a request's `_meta` decides which rules serve it: 2026-07-28 the first, no version or
//! an earlier revision the second. A notification needs no answer and gets 202.

use std::time::{Duration, Instant};

use axum::Json;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::{Map, Value, json};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::api_tokens::{self, TokenGrant};
use siphon_pbx_core::branding::{self, Brand};
use siphon_pbx_flow::catalogue::CATALOGUE;
use siphon_pbx_flow::schema::FLOW_SCHEMA;

use crate::AppState;
use crate::error::ApiError;
use crate::site::TenantSite;

mod tools;

/// The revision whose requests each stand on their own.
const MODERN: &str = "2026-07-28";
/// The newest revision that begins with `initialize`.
const NEWEST_LEGACY: &str = "2025-11-25";
/// The revisions that begin with `initialize`, newest first.
const LEGACY: [&str; 2] = [NEWEST_LEGACY, "2025-06-18"];
/// What a request without the version header is taken to speak (2025-06-18, "Protocol Version
/// Header"); no longer served.
const ASSUMED_WITHOUT_HEADER: &str = "2025-03-26";

const PROTOCOL_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const CLIENT_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

const VERSION_HEADER: &str = "mcp-protocol-version";
const METHOD_HEADER: &str = "mcp-method";
const NAME_HEADER: &str = "mcp-name";

/// How long a client may keep what is served here before asking again. The resources change only
/// with a release.
const RESOURCE_TTL_MS: u64 = 60 * 60 * 1000;

// JSON-RPC 2.0 error codes, and those the 2026-07-28 revision defines.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

const FLOW_SCHEMA_URI: &str = "siphon-pbx://flow-schema";
const CATALOGUE_URI: &str = "siphon-pbx://block-catalogue";

/// Why a request is not served: the HTTP status, the JSON-RPC error, and what the error carries.
#[derive(Debug, PartialEq)]
struct Failure {
    status: StatusCode,
    code: i64,
    message: String,
    data: Option<Value>,
}

impl Failure {
    fn new(status: StatusCode, code: i64, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            data: None,
        }
    }

    fn with_data(mut self, data: Value) -> Self {
        self.data = Some(data);
        self
    }
}

/// Which generation of the protocol a request speaks.
#[derive(Debug, PartialEq)]
enum Era<'a> {
    /// Revision 2026-07-28, with this version in `_meta`.
    Modern(&'a str),
    /// A revision that begins with `initialize`.
    Legacy,
}

/// What answers a request: the application's state, and the product name the server goes by, read from
/// the deployment's brand once per request.
struct Server<'a> {
    state: &'a AppState,
    product_name: &'a str,
}

/// Serve one MCP message.
pub async fn handle(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if headers.contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let grant = match bearer(&headers) {
        None => return challenge(&state, false).await,
        Some(token) => match api_tokens::authenticate(&state.database, &tenant, token).await {
            Ok(Some(grant)) => grant,
            Ok(None) => return challenge(&state, true).await,
            Err(error) => return ApiError::from(error).into_response(),
        },
    };
    if let Err(wait) = state.token_limits.admit(&grant.id, Instant::now()) {
        state.metrics.mcp_rate_limited();
        tracing::info!(organisation = %tenant, token = %grant.id, "an API token went past its request limit");
        return too_many_requests(wait);
    }
    let Ok(message) = serde_json::from_slice::<Value>(&body) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            None,
            &Failure::new(StatusCode::BAD_REQUEST, PARSE_ERROR, "Parse error"),
        );
    };
    let Some(object) = message.as_object() else {
        return error_response(
            StatusCode::BAD_REQUEST,
            None,
            &Failure::new(
                StatusCode::BAD_REQUEST,
                INVALID_REQUEST,
                "send one JSON-RPC request or notification per POST",
            ),
        );
    };
    let id = object.get("id");
    let readable_id = id.filter(|id| id.is_string() || id.is_i64() || id.is_u64());
    let method = object.get("method").and_then(Value::as_str);
    let (Some(method), true) = (method, object.get("jsonrpc") == Some(&json!("2.0"))) else {
        return error_response(
            StatusCode::BAD_REQUEST,
            readable_id,
            &Failure::new(StatusCode::BAD_REQUEST, INVALID_REQUEST, "Invalid Request"),
        );
    };
    if id.is_none() {
        tracing::debug!(organisation = %tenant, token = %grant.id, method, "MCP notification");
        return StatusCode::ACCEPTED.into_response();
    }
    let Some(id) = readable_id else {
        return error_response(
            StatusCode::BAD_REQUEST,
            None,
            &Failure::new(
                StatusCode::BAD_REQUEST,
                INVALID_REQUEST,
                "a request id is a string or an integer",
            ),
        );
    };
    tracing::debug!(organisation = %tenant, token = %grant.id, method, "MCP request");
    let params = object.get("params");
    // Every answer names the server, and the server is called what the deployment's brand calls it. A
    // brand that cannot be read is the database failing, which every tool would meet too.
    let brand = match branding::get(&state.database).await {
        Ok(brand) => brand,
        Err(error) => return ApiError::from(error).into_response(),
    };
    let server = Server {
        state: &state,
        product_name: &brand.product_name,
    };
    let outcome = match era(params) {
        Ok(Era::Modern(version)) => {
            modern(&server, &tenant, &grant, &headers, method, params, version).await
        }
        Ok(Era::Legacy) => legacy(&server, &tenant, &grant, &headers, method, params).await,
        Err(failure) => Err(failure),
    };
    match outcome {
        Ok(result) => Json(json!({ "jsonrpc": "2.0", "id": id, "result": result })).into_response(),
        Err(failure) => error_response(failure.status, Some(id), &failure),
    }
}

/// A JSON-RPC error response, sent with `status`; the id is left out when the request's could not be
/// read.
fn error_response(status: StatusCode, id: Option<&Value>, failure: &Failure) -> Response {
    let mut error = Map::new();
    error.insert("code".to_owned(), json!(failure.code));
    error.insert("message".to_owned(), json!(failure.message));
    if let Some(data) = &failure.data {
        error.insert("data".to_owned(), data.clone());
    }
    let mut body = Map::new();
    body.insert("jsonrpc".to_owned(), json!("2.0"));
    if let Some(id) = id {
        body.insert("id".to_owned(), id.clone());
    }
    body.insert("error".to_owned(), Value::Object(error));
    (status, Json(Value::Object(body))).into_response()
}

/// 429 (RFC 6585 section 4) with `Retry-After` in whole seconds (RFC 9110 section 10.2.3), rounded up
/// so a client that waits that long is let in.
fn too_many_requests(wait: Duration) -> Response {
    let seconds = wait
        .as_secs()
        .saturating_add(u64::from(wait.subsec_nanos() > 0))
        .max(1);
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, HeaderValue::from(seconds))],
    )
        .into_response()
}

/// The 401 of [`unauthorized`], its realm the deployment's product name.
///
/// A brand that cannot be read is logged and the challenge names the stock product instead: the challenge
/// is what tells a client to present its token, and a 500 in its place would hide that from it. Only an
/// organisation's hostname reaches this, so the stock name tells nobody anything the site does not.
async fn challenge(state: &AppState, presented: bool) -> Response {
    let brand = match branding::get(&state.database).await {
        Ok(brand) => brand,
        Err(error) => {
            tracing::error!(%error, "the brand could not be read; the MCP challenge names the stock product");
            Brand::stock()
        }
    };
    unauthorized(presented, &brand.product_name)
}

/// `text` as an HTTP quoted-string (RFC 9110 section 5.6.4): in double quotes, with a quote or a
/// backslash in it escaped.
fn quoted_string(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for character in text.chars() {
        if matches!(character, '"' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

/// 401 with the challenge of RFC 6750 section 3, naming the error only when a token was presented. The
/// realm is `product_name`; one a header cannot carry (a brand's name holds no control character, so
/// this is a guard rather than a path) names the stock product.
fn unauthorized(presented: bool, product_name: &str) -> Response {
    let realm = |name: &str| {
        let realm = quoted_string(name);
        if presented {
            format!(r#"Bearer realm={realm}, error="invalid_token""#)
        } else {
            format!("Bearer realm={realm}")
        }
    };
    let value = HeaderValue::from_str(&realm(product_name))
        .or_else(|_| HeaderValue::from_str(&realm(branding::DEFAULT_PRODUCT_NAME)))
        .unwrap_or_else(|_| HeaderValue::from_static("Bearer"));
    (
        StatusCode::UNAUTHORIZED,
        [(header::WWW_AUTHENTICATE, value)],
    )
        .into_response()
}

/// The token in the request's one `Authorization: Bearer` header.
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let (scheme, token) = value.to_str().ok()?.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn meta(params: Option<&Value>) -> Option<&Map<String, Value>> {
    params?.get("_meta")?.as_object()
}

/// Every version served, newest first.
fn supported_versions() -> Vec<&'static str> {
    std::iter::once(MODERN).chain(LEGACY).collect()
}

fn unsupported(requested: &str) -> Failure {
    Failure::new(
        StatusCode::BAD_REQUEST,
        UNSUPPORTED_PROTOCOL_VERSION,
        "Unsupported protocol version",
    )
    .with_data(json!({ "supported": supported_versions(), "requested": requested }))
}

/// Which generation a request speaks, from the version in its `_meta`.
fn era(params: Option<&Value>) -> Result<Era<'_>, Failure> {
    let Some(version) = meta(params).and_then(|meta| meta.get(PROTOCOL_VERSION)) else {
        return Ok(Era::Legacy);
    };
    let Some(version) = version.as_str() else {
        return Err(Failure::new(
            StatusCode::BAD_REQUEST,
            INVALID_PARAMS,
            "the protocol version in _meta is a string",
        ));
    };
    if version == MODERN {
        Ok(Era::Modern(version))
    } else if LEGACY.contains(&version) {
        Ok(Era::Legacy)
    } else {
        Err(unsupported(version))
    }
}

/// The server as it names itself: the deployment's product name, and the release.
fn server_info(server: &Server<'_>) -> Value {
    json!({ "name": server.product_name, "version": server.state.release })
}

fn capabilities() -> Value {
    json!({ "resources": {}, "tools": {} })
}

/// The text an `Mcp-Name` header carries: as sent, or decoded from the `=?base64?…?=` form used for a
/// value that is not plain ASCII.
fn name_header(value: &str) -> Option<String> {
    match value
        .strip_prefix("=?base64?")
        .and_then(|rest| rest.strip_suffix("?="))
    {
        Some(encoded) => String::from_utf8(base64_decode(encoded)?).ok(),
        None => Some(value.to_owned()),
    }
}

/// Decode base64 with padding, in the standard alphabet (RFC 4648 section 4).
fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let groups = bytes.len() / 4;
    let mut decoded = Vec::with_capacity(groups * 3);
    for (index, group) in bytes.chunks(4).enumerate() {
        let padding = group.iter().rev().take_while(|byte| **byte == b'=').count();
        if padding > 2 || (padding > 0 && index + 1 != groups) {
            return None;
        }
        let mut bits: u32 = 0;
        for (position, byte) in group.iter().enumerate() {
            let sextet = if position + padding >= 4 {
                0
            } else {
                sextet(*byte)?
            };
            bits = (bits << 6) | u32::from(sextet);
        }
        decoded.extend_from_slice(bits.to_be_bytes().get(1..4 - padding)?);
    }
    Some(decoded)
}

fn sextet(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Refuse the request unless header `name` is present and says `expected`, as the body does.
fn mirrored(headers: &HeaderMap, name: &str, expected: &str) -> Result<(), Failure> {
    match header_value(headers, name) {
        Some(value) if value == expected => Ok(()),
        Some(value) => Err(Failure::new(
            StatusCode::BAD_REQUEST,
            HEADER_MISMATCH,
            format!(
                "Header mismatch: {name} header value '{value}' does not match body value '{expected}'"
            ),
        )),
        None => Err(Failure::new(
            StatusCode::BAD_REQUEST,
            HEADER_MISMATCH,
            format!("Header mismatch: the {name} header is missing"),
        )),
    }
}

/// A 2026-07-28 request: its headers mirror its body, its `_meta` names the client's capabilities, and
/// the result names the server in its own `_meta`.
async fn modern(
    server: &Server<'_>,
    tenant: &TenantId,
    grant: &TokenGrant,
    headers: &HeaderMap,
    method: &str,
    params: Option<&Value>,
    version: &str,
) -> Result<Value, Failure> {
    mirrored(headers, VERSION_HEADER, version)?;
    mirrored(headers, METHOD_HEADER, method)?;
    let named_by = match method {
        "tools/call" | "prompts/get" => Some("name"),
        "resources/read" => Some("uri"),
        _ => None,
    };
    if let Some(field) = named_by {
        let body_value = params
            .and_then(|params| params.get(field))
            .and_then(Value::as_str)
            .unwrap_or_default();
        let header = header_value(headers, NAME_HEADER).and_then(name_header);
        if header.as_deref() != Some(body_value) {
            return Err(Failure::new(
                StatusCode::BAD_REQUEST,
                HEADER_MISMATCH,
                format!(
                    "Header mismatch: the {NAME_HEADER} header does not match the body's {field}"
                ),
            ));
        }
    }
    if !meta(params)
        .and_then(|meta| meta.get(CLIENT_CAPABILITIES))
        .is_some_and(Value::is_object)
    {
        return Err(Failure::new(
            StatusCode::BAD_REQUEST,
            INVALID_PARAMS,
            "the request's _meta names the client's capabilities",
        ));
    }
    let mut result = match method {
        "server/discover" => json!({
            "supportedVersions": supported_versions(),
            "capabilities": capabilities(),
        }),
        "resources/list" => resource_list(params)?,
        "resources/templates/list" => resource_templates(params)?,
        "resources/read" => read(params)?,
        "tools/list" => tools::list(params, &grant.scopes)?,
        "tools/call" => tools::call(server.state, tenant, grant, params).await?,
        _ => {
            return Err(Failure::new(
                StatusCode::NOT_FOUND,
                METHOD_NOT_FOUND,
                "Method not found",
            ));
        }
    };
    if let Some(object) = result.as_object_mut() {
        let mut named = Map::new();
        named.insert(SERVER_INFO.to_owned(), server_info(server));
        object.insert("resultType".to_owned(), json!("complete"));
        object.insert("_meta".to_owned(), Value::Object(named));
        if let Some(scope) = cache_scope(method) {
            object.insert("ttlMs".to_owned(), json!(RESOURCE_TTL_MS));
            object.insert("cacheScope".to_owned(), json!(scope));
        }
    }
    Ok(result)
}

/// A request of the revisions that begin with `initialize`. `initialize` is answered and nothing is
/// kept: every later request names its version in the header.
/// The cache hint a 2026-07-28 result carries ("Caching"), or `None` for one that is not cached. What
/// is served changes only with a release; the tool list also depends on the token's scopes, so only
/// that token's client may keep it.
fn cache_scope(method: &str) -> Option<&'static str> {
    match method {
        "tools/call" => None,
        "tools/list" => Some("private"),
        _ => Some("public"),
    }
}

async fn legacy(
    server: &Server<'_>,
    tenant: &TenantId,
    grant: &TokenGrant,
    headers: &HeaderMap,
    method: &str,
    params: Option<&Value>,
) -> Result<Value, Failure> {
    if method == "initialize" {
        let asked = params
            .and_then(|params| params.get("protocolVersion"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                Failure::new(
                    StatusCode::OK,
                    INVALID_PARAMS,
                    "initialize names the protocol version the client speaks",
                )
            })?;
        let answered = LEGACY
            .into_iter()
            .find(|version| *version == asked)
            .unwrap_or(NEWEST_LEGACY);
        return Ok(json!({
            "protocolVersion": answered,
            "capabilities": capabilities(),
            "serverInfo": server_info(server),
        }));
    }
    let version = header_value(headers, VERSION_HEADER).unwrap_or(ASSUMED_WITHOUT_HEADER);
    if version == MODERN {
        return Err(Failure::new(
            StatusCode::BAD_REQUEST,
            INVALID_PARAMS,
            "a 2026-07-28 request carries its protocol version and capabilities in _meta",
        ));
    }
    if !LEGACY.contains(&version) {
        return Err(unsupported(version));
    }
    match method {
        "ping" => Ok(json!({})),
        "resources/list" => resource_list(params),
        "resources/templates/list" => resource_templates(params),
        "resources/read" => read(params),
        "tools/list" => tools::list(params, &grant.scopes),
        "tools/call" => tools::call(server.state, tenant, grant, params).await,
        _ => Err(Failure::new(
            StatusCode::OK,
            METHOD_NOT_FOUND,
            "Method not found",
        )),
    }
}

/// Every list here fits on one page, so no cursor was ever handed out and any cursor is invalid.
fn no_cursor(params: Option<&Value>) -> Result<(), Failure> {
    match params.and_then(|params| params.get("cursor")) {
        None | Some(Value::Null) => Ok(()),
        Some(_) => Err(Failure::new(
            StatusCode::OK,
            INVALID_PARAMS,
            "invalid cursor",
        )),
    }
}

fn resource_list(params: Option<&Value>) -> Result<Value, Failure> {
    no_cursor(params)?;
    Ok(json!({
        "resources": [
            {
                "uri": CATALOGUE_URI,
                "name": "block-catalogue",
                "title": "Block catalogue",
                "description": "Every block a flow can use: what it does, its output ports and its settings.",
                "mimeType": "application/json"
            },
            {
                "uri": FLOW_SCHEMA_URI,
                "name": "flow-schema",
                "title": "Flow document schema",
                "description": "The JSON Schema of a flow document, with the limits the validator holds it to.",
                "mimeType": "application/schema+json"
            }
        ]
    }))
}

fn resource_templates(params: Option<&Value>) -> Result<Value, Failure> {
    no_cursor(params)?;
    Ok(json!({ "resourceTemplates": [] }))
}

fn read(params: Option<&Value>) -> Result<Value, Failure> {
    let uri = params
        .and_then(|params| params.get("uri"))
        .and_then(Value::as_str)
        .ok_or_else(|| {
            Failure::new(
                StatusCode::OK,
                INVALID_PARAMS,
                "resources/read names the uri to read",
            )
        })?;
    let (mime_type, text) = match uri {
        FLOW_SCHEMA_URI => ("application/schema+json", FLOW_SCHEMA.to_owned()),
        CATALOGUE_URI => (
            "application/json",
            serde_json::to_string(&CATALOGUE).map_err(|error| {
                tracing::error!(%error, "the block catalogue could not be written as JSON");
                Failure::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    INTERNAL_ERROR,
                    "Internal error",
                )
            })?,
        ),
        _ => {
            return Err(
                Failure::new(StatusCode::OK, INVALID_PARAMS, "Resource not found")
                    .with_data(json!({ "uri": uri })),
            );
        }
    };
    Ok(json!({ "contents": [ { "uri": uri, "mimeType": mime_type, "text": text } ] }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_decodes_the_rfc_4648_section_10_vectors() {
        for (encoded, decoded) in [
            ("", ""),
            ("Zg==", "f"),
            ("Zm8=", "fo"),
            ("Zm9v", "foo"),
            ("Zm9vYg==", "foob"),
            ("Zm9vYmE=", "fooba"),
            ("Zm9vYmFy", "foobar"),
        ] {
            assert_eq!(
                base64_decode(encoded).as_deref(),
                Some(decoded.as_bytes()),
                "{encoded}"
            );
        }
        for malformed in ["Zm9", "Z===", "Zm=v", "Zg==Zm9v", "Zm9v!A==", "Zm 9v"] {
            assert_eq!(base64_decode(malformed), None, "{malformed}");
        }
    }

    #[test]
    fn a_name_header_is_decoded_as_the_2026_07_28_value_encoding_table_shows() {
        // Streamable HTTP, "Value Encoding": each example value and its header form.
        for (header, value) in [
            ("us-west1", "us-west1"),
            ("=?base64?SGVsbG8sIOS4lueVjA==?=", "Hello, 世界"),
            ("=?base64?IHBhZGRlZCA=?=", " padded "),
            ("=?base64?bGluZTEKbGluZTI=?=", "line1\nline2"),
            ("=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?=", "=?base64?literal?="),
        ] {
            assert_eq!(name_header(header).as_deref(), Some(value), "{header}");
        }
        assert_eq!(name_header("=?base64?not base64?="), None);
    }

    fn authorization(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(
                header::AUTHORIZATION,
                HeaderValue::from_str(value).expect("header"),
            );
        }
        headers
    }

    #[test]
    fn the_token_is_taken_from_one_bearer_authorization_header() {
        assert_eq!(
            bearer(&authorization(&["Bearer spbx_00ff"])),
            Some("spbx_00ff")
        );
        assert_eq!(
            bearer(&authorization(&["bearer spbx_00ff"])),
            Some("spbx_00ff"),
            "the scheme is case-insensitive"
        );
        assert_eq!(bearer(&authorization(&[])), None);
        assert_eq!(bearer(&authorization(&["spbx_00ff"])), None);
        assert_eq!(bearer(&authorization(&["Basic dXNlcjpwYXNz"])), None);
        assert_eq!(bearer(&authorization(&["Bearer "])), None);
        assert_eq!(
            bearer(&authorization(&["Bearer spbx_00ff", "Bearer spbx_11ee"])),
            None
        );
    }

    #[test]
    fn a_request_speaks_the_generation_its_meta_names() {
        let with_version = |version: Value| json!({ "_meta": { PROTOCOL_VERSION: version } });
        assert_eq!(era(None), Ok(Era::Legacy));
        assert_eq!(era(Some(&json!({}))), Ok(Era::Legacy));
        assert_eq!(
            era(Some(&with_version(json!("2026-07-28")))),
            Ok(Era::Modern("2026-07-28"))
        );
        assert_eq!(
            era(Some(&with_version(json!("2025-11-25")))),
            Ok(Era::Legacy)
        );
        let unknown = era(Some(&with_version(json!("1900-01-01")))).expect_err("unsupported");
        assert_eq!(unknown.code, UNSUPPORTED_PROTOCOL_VERSION);
        assert_eq!(
            unknown.data,
            Some(json!({
                "supported": ["2026-07-28", "2025-11-25", "2025-06-18"],
                "requested": "1900-01-01"
            }))
        );
        assert_eq!(
            era(Some(&with_version(json!(20260728))))
                .expect_err("not a string")
                .code,
            INVALID_PARAMS
        );
    }
}
