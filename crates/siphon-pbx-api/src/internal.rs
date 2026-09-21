//! The internal registration-ingest routes. siphon-sip's REGISTER script pushes here over the http
//! extension whenever a phone's registration or a trunk's outbound registration changes, because the
//! control plane does not surface registrations to a control app yet (upstream P5).
//!
//! These are not part of the tenant API: siphon-sip serves every organisation, so the organisation a
//! push belongs to is worked out from the address-of-record in the body (the SIP domain for a phone,
//! the trunk's username and host for a trunk), not from the request's host. They authenticate with the
//! shared `registration_token` and refuse any request carrying an `Origin`, exactly as `/mcp` does, so
//! only siphon-sip (which holds the token from the secrets volume) can reach them. They are mounted
//! only when that token is configured.

use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::{password, registrations, tenants, trunks};

use crate::AppState;

/// A push of an extension's current bindings. The registrar hands its whole current contact set on
/// every change, so the bindings are authoritative and `event` is kept only for the log line.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExtensionPush {
    aor: String,
    #[serde(default)]
    event: Option<String>,
    contacts: Vec<registrations::Binding>,
}

/// A push of a trunk's outbound-registration state.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrunkPush {
    aor: String,
    event: String,
    #[serde(default)]
    expires_secs: Option<i64>,
    #[serde(default)]
    failure_count: i32,
    #[serde(default)]
    status_code: Option<i32>,
}

/// Store the bindings a phone now has, replacing what it had. An address-of-record for a SIP domain no
/// organisation claims is accepted and ignored, so the script never has to know which domains are set
/// up.
pub async fn extension(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let Ok(push) = serde_json::from_slice::<ExtensionPush>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some((number, realm)) = registrations::parse_aor(&push.aor) else {
        tracing::debug!(aor = %push.aor, "a registration push carried an unusable address-of-record");
        return StatusCode::NO_CONTENT.into_response();
    };
    let tenant = match tenants::with_sip_domain(&state.database, &realm).await {
        Ok(Some(tenant)) => tenant,
        Ok(None) => {
            tracing::debug!(realm = %realm.as_str(), "a registration push named a SIP domain no organisation has");
            return StatusCode::NO_CONTENT.into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "finding a registration push's organisation failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    // The AoR is stored as the registrar keyed it (its port included), so a ring dials exactly what the
    // registrar will match rather than a reconstruction that would miss a TLS phone's ported AoR.
    if let Err(error) = registrations::record_extension(
        &state.database,
        &tenant,
        &number,
        &push.aor,
        &push.contacts,
    )
    .await
    {
        tracing::warn!(%error, organisation = %tenant, number, "storing an extension registration failed");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    tracing::debug!(
        organisation = %tenant,
        number,
        event = push.event.as_deref().unwrap_or("update"),
        contacts = push.contacts.len(),
        "extension registration"
    );
    StatusCode::NO_CONTENT.into_response()
}

/// Store the state siphon-sip reported for a trunk's outbound registration. A registration that no
/// registering trunk matches, or an event type that leaves no state, is accepted and ignored.
pub async fn trunk(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let Ok(push) = serde_json::from_slice::<TrunkPush>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(state_kind) = registrations::TrunkState::from_event(&push.event) else {
        tracing::debug!(event = %push.event, "a trunk registration push carried an unknown event type");
        return StatusCode::NO_CONTENT.into_response();
    };
    let Some((username, host)) = registrations::parse_aor(&push.aor) else {
        tracing::debug!(aor = %push.aor, "a trunk registration push carried an unusable address-of-record");
        return StatusCode::NO_CONTENT.into_response();
    };
    let (tenant, trunk_id) = match registrations::trunk_for(&state.database, &username, &host).await
    {
        Ok(Some(matched)) => matched,
        Ok(None) => {
            tracing::debug!(aor = %push.aor, "a trunk registration push matched no registering trunk");
            return StatusCode::NO_CONTENT.into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "finding a trunk registration push's trunk failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if let Err(error) = registrations::record_trunk(
        &state.database,
        &tenant,
        &trunk_id,
        state_kind,
        push.expires_secs,
        push.failure_count,
        push.status_code,
    )
    .await
    {
        tracing::warn!(%error, organisation = %tenant, trunk = %trunk_id, "storing a trunk registration failed");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    tracing::debug!(organisation = %tenant, trunk = %trunk_id, event = %push.event, "trunk registration");
    StatusCode::NO_CONTENT.into_response()
}

/// Whether the request carries the shared token and no `Origin`. The routes are mounted only when a
/// token is configured, so `registration_token` is always set here, but a missing one refuses anyway.
fn authorised(state: &AppState, headers: &HeaderMap) -> bool {
    if headers.contains_key(header::ORIGIN) {
        return false;
    }
    let Some(expected) = state.registration_token.as_deref() else {
        return false;
    };
    bearer(headers).is_some_and(|token| password::secret_matches(token, expected))
}

/// The token in the request's one `Authorization: Bearer` header.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let (scheme, token) = value.to_str().ok()?.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(r#"Bearer realm="siphon-pbx""#),
        )],
    )
        .into_response()
}

/// One carrier siphon-sip may place a call out through, in the shape its gateway source reads
/// (`docs/reference/gateway-api.md`). A destination linked to an outbound registration answers the
/// carrier's `401`/`407` with that registration's credential, so a trunk's secret is defined once.
#[derive(Debug, Serialize)]
struct GatewayRow {
    group: String,
    uri: String,
    transport: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    registers: Option<String>,
    enabled: bool,
}

#[derive(Debug, Serialize)]
struct GatewayList {
    version: &'static str,
    gateways: Vec<GatewayRow>,
}

/// The carriers siphon-sip may place a call out through, polled by its gateway source. The complete
/// desired state, not a delta: a trunk removed here is a destination siphon-sip drops.
///
/// Each trunk is its own group, named by its id, because a flow's Dial out block names the trunks it
/// wants in the order it wants them; grouping several under one name would take that choice away.
pub async fn gateways(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let Some(key) = state.master_key.as_deref() else {
        // Without the master key no password opens, and a destination with no credential would
        // answer no challenge. Saying so beats serving carriers that cannot authenticate.
        tracing::error!("no master key is configured, so no carrier can be served to siphon-sip");
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    };
    let trunks = match trunks::outbound(&state.database, key).await {
        Ok(trunks) => trunks,
        Err(error) => {
            tracing::error!(%error, "the carriers could not be read for siphon-sip");
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
    };
    let gateways = trunks
        .into_iter()
        .map(|trunk| GatewayRow {
            group: trunk.id.to_string(),
            uri: format!("sip:{}:{}", trunk.host, trunk.port),
            transport: trunk.transport.as_str().to_owned(),
            // A destination that registers takes its credential from that registration; one that does
            // not carries its own. Both forms answer a challenge.
            username: trunk
                .registers
                .is_none()
                .then_some(trunk.username)
                .flatten(),
            password: trunk
                .registers
                .is_none()
                .then_some(trunk.password)
                .flatten(),
            registers: trunk.registers,
            enabled: true,
        })
        .collect();
    axum::Json(GatewayList {
        version: "1",
        gateways,
    })
    .into_response()
}
