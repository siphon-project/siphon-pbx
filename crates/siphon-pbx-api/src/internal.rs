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
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::{
    TenantId, extensions, message_waiting, password, registrations, tenants, trunks,
};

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

/// What siphon-sip's SUBSCRIBE handler asks about a phone that wants its mailbox's message summary
/// (RFC 3842). The digest is siphon-sip's to verify and the subscription dialog is siphon-sip's to hold;
/// who may watch what, and what the answer says, are decided here, where the organisations are.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessageWaitingQuery {
    /// The realm the subscriber's digest was verified against: an organisation's SIP domain.
    realm: String,
    /// The verified identity of the subscribing phone — the username its digest was accepted for.
    subscriber: String,
    /// The extension whose message summary is being subscribed to.
    target: String,
}

/// The body a NOTIFY for that subscription carries.
#[derive(Debug, Serialize)]
struct MessageWaitingSummary {
    content_type: &'static str,
    body: String,
}

/// The current message summary for a subscription, and by answering at all, the decision that the
/// subscription is allowed. The statuses are the contract with the script, which turns each into a SIP
/// response: `403` a phone watching something that is not its own, `404` no such organisation,
/// extension or mailbox, `5xx` a summary that could not be read — which leaves a subscription that is
/// already up alone rather than tearing it down over a database hiccup.
///
/// A phone may watch its own extension and nothing else. That is not only a rule about targets: the
/// digest it was verified with was verified against `realm`'s own credential, so an extension of another
/// organisation cannot reach this point holding this organisation's identity.
pub async fn message_waiting(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let Ok(query) = serde_json::from_slice::<MessageWaitingQuery>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(realm) = Hostname::parse(&query.realm) else {
        tracing::debug!(realm = %query.realm, "a message-summary subscription named an unusable realm");
        return StatusCode::NOT_FOUND.into_response();
    };
    let tenant = match tenants::with_sip_domain(&state.database, &realm).await {
        Ok(Some(tenant)) => tenant,
        Ok(None) => {
            tracing::debug!(realm = %realm.as_str(), "a message-summary subscription named a SIP domain no organisation has");
            return StatusCode::NOT_FOUND.into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "finding a message-summary subscription's organisation failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    if query.subscriber != query.target {
        tracing::warn!(
            organisation = %tenant,
            subscriber = query.subscriber,
            target = query.target,
            "a phone asked for another extension's message summary and was refused"
        );
        return StatusCode::FORBIDDEN.into_response();
    }
    match extensions::exists(&state.database, &tenant, &query.subscriber).await {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(
                organisation = %tenant,
                subscriber = query.subscriber,
                "a message-summary subscription came from an identity that is not an extension of the organisation"
            );
            return StatusCode::FORBIDDEN.into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "checking a message-summary subscriber failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    let summary = match message_waiting::summary(
        &state.database,
        &tenant,
        &query.target,
        realm.as_str(),
    )
    .await
    {
        Ok(Some(summary)) => summary,
        Ok(None) => {
            // The extension owns no mailbox, so there is no summary to keep up to date. Saying so
            // beats accepting the subscription and notifying a count that would never change.
            tracing::debug!(
                organisation = %tenant,
                extension = query.target,
                "a message-summary subscription asked for an extension that owns no mailbox"
            );
            return StatusCode::NOT_FOUND.into_response();
        }
        Err(error) => {
            tracing::warn!(%error, organisation = %tenant, extension = query.target, "reading a message summary failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    tracing::debug!(
        organisation = %tenant,
        extension = query.target,
        new_messages = summary.new_messages,
        old_messages = summary.old_messages,
        "message summary"
    );
    axum::Json(MessageWaitingSummary {
        content_type: message_waiting::CONTENT_TYPE,
        body: summary.body(),
    })
    .into_response()
}

/// A subscription siphon-sip has accepted, or one it has ended.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscriptionPush {
    /// The organisation's SIP domain the subscription was accepted in.
    realm: String,
    /// The extension being watched.
    extension: String,
    /// siphon-sip's own identifier for the dialog, which is what a push back to it names.
    dialog: String,
    /// How long siphon-sip granted the subscription for.
    #[serde(default)]
    expires_secs: i32,
}

/// Remember that a phone is watching an extension's message summary, so a mailbox that changes can be
/// told to it. The dialog's identifier is siphon-sip's: it hands a script no way to ask which dialogs it
/// holds, so this is the index from an extension to the dialogs watching it.
pub async fn subscribed(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (tenant, push) = match subscription(&state, &headers, &body).await {
        Ok(pair) => pair,
        Err(StatusCode::UNAUTHORIZED) => return unauthorized(),
        Err(status) => return status.into_response(),
    };
    match message_waiting::subscribed(
        &state.database,
        &tenant,
        &push.extension,
        &push.realm,
        &push.dialog,
        push.expires_secs,
    )
    .await
    {
        Ok(true) => {
            tracing::debug!(organisation = %tenant, extension = push.extension, dialog = push.dialog,
                expires_secs = push.expires_secs, "a phone is watching a mailbox");
            StatusCode::NO_CONTENT.into_response()
        }
        Ok(false) => StatusCode::BAD_REQUEST.into_response(),
        Err(error) => {
            tracing::warn!(%error, organisation = %tenant, "storing a message-summary subscription failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// Forget a subscription siphon-sip has ended: the phone unsubscribed, or the dialog is gone.
pub async fn ended(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let (tenant, push) = match subscription(&state, &headers, &body).await {
        Ok(pair) => pair,
        Err(StatusCode::UNAUTHORIZED) => return unauthorized(),
        Err(status) => return status.into_response(),
    };
    if let Err(error) = message_waiting::ended(&state.database, &push.dialog).await {
        tracing::warn!(%error, organisation = %tenant, dialog = push.dialog,
            "forgetting a message-summary subscription failed");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    tracing::debug!(organisation = %tenant, extension = push.extension, dialog = push.dialog,
        "a phone stopped watching a mailbox");
    StatusCode::NO_CONTENT.into_response()
}

/// The organisation and the body of a subscription push, or the answer it gets instead: `401` without
/// the token, `400` for a body that is not one, `204` for a SIP domain no organisation has (accepted and
/// ignored, as a registration push is), and `500` when the organisation could not be looked up at all.
async fn subscription(
    state: &AppState,
    headers: &HeaderMap,
    body: &Bytes,
) -> std::result::Result<(TenantId, SubscriptionPush), StatusCode> {
    if !authorised(state, headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let Ok(push) = serde_json::from_slice::<SubscriptionPush>(body) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let Ok(realm) = Hostname::parse(&push.realm) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    match tenants::with_sip_domain(&state.database, &realm).await {
        Ok(Some(tenant)) => Ok((tenant, push)),
        Ok(None) => {
            tracing::debug!(realm = %realm.as_str(), "a subscription push named a SIP domain no organisation has");
            Err(StatusCode::NO_CONTENT)
        }
        Err(error) => {
            tracing::warn!(%error, "finding a subscription push's organisation failed");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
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
