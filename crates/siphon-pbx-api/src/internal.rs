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
    TenantId, extensions, ims_lines, ims_registrations, message_waiting, password, registrations,
    tenants, trunks,
};

use crate::AppState;

/// A push of an extension's current bindings. The registrar hands its whole current contact set on
/// every change, and on the `snapshot` siphon-sip 1.15.1 re-delivers every held AoR under after its
/// event loop fell behind, so the bindings are authoritative and `event` is kept only for the log line.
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
    let Ok(sequence) = sequence(&headers) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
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
    let recorded = match registrations::record_extension(
        &state.database,
        &tenant,
        &number,
        &push.aor,
        &push.contacts,
        sequence,
    )
    .await
    {
        Ok(recorded) => recorded,
        Err(error) => {
            tracing::warn!(%error, organisation = %tenant, number, "storing an extension registration failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    // A stale push is answered like any other: it was received and dealt with, and the script has
    // nothing to retry. Leaving it out is what keeps the newer state.
    tracing::debug!(
        organisation = %tenant,
        number,
        event = push.event.as_deref().unwrap_or("update"),
        contacts = push.contacts.len(),
        sequence,
        stale = recorded == registrations::Recorded::Stale,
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
    let Ok(sequence) = sequence(&headers) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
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
    let recorded = match registrations::record_trunk(
        &state.database,
        &tenant,
        &trunk_id,
        state_kind,
        push.expires_secs,
        push.failure_count,
        push.status_code,
        sequence,
    )
    .await
    {
        Ok(recorded) => recorded,
        Err(error) => {
            tracing::warn!(%error, organisation = %tenant, trunk = %trunk_id, "storing a trunk registration failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    tracing::debug!(
        organisation = %tenant,
        trunk = %trunk_id,
        event = %push.event,
        sequence,
        stale = recorded == registrations::Recorded::Stale,
        "trunk registration"
    );
    StatusCode::NO_CONTENT.into_response()
}

/// The header a registration push carries its place in siphon-sip's order of events in
/// ([`registrations::Sequence`]). A header rather than a body field because both bodies refuse a field
/// they do not know: an older siphon-pbx put back behind a newer script would answer every push `400`,
/// and phones would drop out of its view one by one as their bindings lapsed. A header it does not know
/// it simply ignores.
pub const SEQUENCE_HEADER: &str = "siphon-pbx-sequence";

/// The order a push carries, or `None` for a push from a script that predates it, which is stored as it
/// arrives. A header that is there but is not a whole number is refused rather than read as absent:
/// reading it as absent would store the push unordered, which is the very overwrite this exists to stop.
fn sequence(headers: &HeaderMap) -> Result<Option<registrations::Sequence>, ()> {
    let Some(value) = headers.get(SEQUENCE_HEADER) else {
        return Ok(None);
    };
    value
        .to_str()
        .ok()
        .and_then(|text| text.trim().parse::<registrations::Sequence>().ok())
        .map(Some)
        .ok_or(())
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

/// What siphon-sip's SUBSCRIBE handler asks about a message-summary subscription an S-CSCF handed over
/// on ISC: an IMS subscriber watching its own mailbox. There is no digest to verify — the IMS has
/// authenticated the subscriber — so the trust is the S-CSCF's source address, checked here against the
/// configured ISC sources exactly as a call's is, and the identity is the `P-Served-User` it sent.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ImsMessageWaitingQuery {
    /// The address the SUBSCRIBE came from.
    source: String,
    /// The served user, as `P-Served-User` names it.
    served_user: String,
    /// The resource subscribed to: the request's `To`.
    resource: String,
}

/// What an IMS subscription is accepted as: the organisation and extension it watches, the realm its
/// summary names, and the first NOTIFY's body.
#[derive(Debug, Serialize)]
struct ImsMessageWaiting {
    organisation: String,
    realm: String,
    extension: String,
    content_type: &'static str,
    body: String,
}

/// Whether `source` is an address the S-CSCFs send from (`isc.trusted_sources`): the whole of the trust a
/// request on ISC has, since anybody can write the identities it carries.
fn from_an_s_cscf(state: &AppState, source: &str) -> bool {
    source.parse::<std::net::IpAddr>().is_ok_and(|address| {
        state
            .isc_sources
            .iter()
            .any(|network| network.contains(address))
    })
}

/// What siphon-sip's REGISTER handler hands over of a third-party REGISTER (TS 24.229 5.4.1.7): the S-CSCF
/// telling this PBX that an IMS line's user registered, re-registered or de-registered a device.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ThirdPartyRegisterPush {
    /// The address the REGISTER came from.
    source: String,
    /// Its `To`: the public identity whose registration it is.
    to: String,
    /// Its `P-Associated-URI`, as received: the identities registered with it (the implicit registration
    /// set). A handset without an ISIM registers an identity made from its IMSI, which no IMS line names;
    /// the line's identity is one of these.
    #[serde(default)]
    associated: Option<String>,
    /// Its `Expires`, as received.
    #[serde(default)]
    expires: Option<String>,
    /// Its message/sip body, the user's own REGISTER, as text.
    #[serde(default)]
    body: Option<String>,
    /// Its own `P-Access-Network-Info`, as received.
    #[serde(default)]
    access_network_info: Option<String>,
}

/// Whose line a third-party REGISTER was recorded for.
#[derive(Debug, Serialize)]
struct ThirdPartyRegistered {
    organisation: String,
    extension: String,
}

/// Record what a third-party REGISTER says of an IMS line's devices, and by answering at all, accept it.
///
/// The statuses are the contract with the script, which answers the S-CSCF with each: `403` a source that
/// is not an S-CSCF, `404` a public identity no IMS line is bound to, `400` a REGISTER that is not one
/// this PBX can read (no `Expires`, a body that is no REGISTER), `5xx` one that could not be stored. The
/// S-CSCF takes any failure as the PBX unreachable and goes on (5.4.1.7), so the user registers either way.
pub async fn ims_registration(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let Ok(push) = serde_json::from_slice::<ThirdPartyRegisterPush>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !from_an_s_cscf(&state, &push.source) {
        // A REGISTER naming an IMS user's identity from anywhere else would let anybody mark a line
        // registered or not.
        tracing::warn!(
            source = push.source,
            to = push.to,
            "a third-party REGISTER came from a source that is not an S-CSCF and was refused"
        );
        return StatusCode::FORBIDDEN.into_response();
    }
    // The registered identity first, then the others of its implicit registration set, in order.
    let mut line = None;
    for identity in std::iter::once(push.to.as_str()).chain(
        push.associated
            .as_deref()
            .map(associated_identities)
            .unwrap_or_default(),
    ) {
        match served_line(&state, identity).await {
            Ok(Some(found)) => {
                line = Some(found);
                break;
            }
            Ok(None) => {}
            Err(error) => {
                tracing::warn!(%error, "finding a third-party REGISTER's IMS line failed");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }
    let Some(line) = line else {
        tracing::debug!(
            to = push.to,
            associated = push.associated.as_deref().unwrap_or_default(),
            "a third-party REGISTER named no identity an IMS line has"
        );
        return StatusCode::NOT_FOUND.into_response();
    };
    let change = match ims_registrations::changes(&ims_registrations::ThirdPartyRegister {
        expires: push.expires.as_deref(),
        body: push.body.as_deref(),
        access_network_info: push.access_network_info.as_deref(),
    }) {
        Ok(change) => change,
        Err(error) => {
            tracing::warn!(%error, organisation = %line.tenant, extension = line.extension.as_str(),
                "a third-party REGISTER could not be read");
            return StatusCode::BAD_REQUEST.into_response();
        }
    };
    if matches!(&change, ims_registrations::Change::Devices(devices) if devices.is_empty()) {
        // A registration with no body to name the device by: true, but nothing here can say which of the
        // line's devices it is, so nothing is changed and the S-CSCF is told so plainly in the log.
        tracing::warn!(organisation = %line.tenant, extension = line.extension.as_str(),
            "a third-party REGISTER named no device (no message/sip body); the line's state is unchanged");
    }
    if let Err(error) = ims_registrations::record(
        &state.database,
        &line.tenant,
        line.extension.as_str(),
        &change,
    )
    .await
    {
        tracing::warn!(%error, organisation = %line.tenant, extension = line.extension.as_str(),
            "storing an IMS registration failed");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    tracing::info!(
        organisation = %line.tenant,
        extension = line.extension.as_str(),
        change = ?change_summary(&change),
        "IMS registration"
    );
    axum::Json(ThirdPartyRegistered {
        organisation: line.tenant.as_str().to_owned(),
        extension: line.extension.as_str().to_owned(),
    })
    .into_response()
}

/// The identities of a `P-Associated-URI` value: name-addrs separated by commas, a comma inside the angle
/// brackets of one being part of its URI. At most eight are read; an implicit registration set is small.
fn associated_identities(value: &str) -> Vec<&str> {
    let mut identities = Vec::new();
    let (mut depth, mut start) = (0_u32, 0);
    for (index, character) in value.char_indices() {
        match character {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                identities.push(value[start..index].trim());
                start = index + 1;
            }
            _ => {}
        }
    }
    identities.push(value[start..].trim());
    identities.retain(|identity| !identity.is_empty());
    identities.truncate(8);
    identities
}

/// A log line's worth of a change: each device and its expiry, or that all of them went.
fn change_summary(change: &ims_registrations::Change) -> String {
    match change {
        ims_registrations::Change::AllDeregistered => "every device deregistered".to_owned(),
        ims_registrations::Change::Devices(devices) => devices
            .iter()
            .map(|device| format!("{} for {}s", device.device, device.expires_secs))
            .collect::<Vec<_>>()
            .join(", "),
    }
}

/// The served user's line, when the identity names one.
async fn served_line(
    state: &AppState,
    identity: &str,
) -> siphon_pbx_core::Result<Option<ims_lines::ServedLine>> {
    match ims_lines::ServedIdentity::parse(identity) {
        Some(identity) => ims_lines::served(&state.database, &identity).await,
        None => Ok(None),
    }
}

/// The message summary for an IMS subscriber's own mailbox, and by answering at all, the decision that
/// the subscription is allowed.
///
/// The statuses are the same contract as [`message_waiting`]'s: `403` a source that is not an S-CSCF or a
/// subscriber watching something that is not its own, `404` a served user nobody has bound or an
/// extension that owns no mailbox, `5xx` a summary that could not be read.
pub async fn ims_message_waiting(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let Ok(query) = serde_json::from_slice::<ImsMessageWaitingQuery>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !from_an_s_cscf(&state, &query.source) {
        // The same rule a call's P-Served-User is held to: from anywhere but an S-CSCF it is a header
        // anybody can write, and believing it would let them read any IMS subscriber's mailbox counts.
        tracing::warn!(
            source = query.source,
            served_user = query.served_user,
            "a message-summary subscription named a served user from a source that is not an S-CSCF"
        );
        return StatusCode::FORBIDDEN.into_response();
    }
    let line = match served_line(&state, &query.served_user).await {
        Ok(Some(line)) => line,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            tracing::warn!(%error, "finding an IMS subscriber's line failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    match served_line(&state, &query.resource).await {
        Ok(Some(resource))
            if resource.tenant == line.tenant && resource.extension == line.extension => {}
        Ok(_) => {
            tracing::warn!(organisation = %line.tenant, extension = line.extension.as_str(),
                resource = query.resource, "an IMS subscriber asked for a mailbox that is not its own and was refused");
            return StatusCode::FORBIDDEN.into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "finding a subscribed resource's line failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    }
    // The account the summary names is the subscriber's own, in the domain its identity is in.
    let realm = line
        .impu
        .split_once('@')
        .map(|(_, host)| host.to_owned())
        .unwrap_or_default();
    match message_waiting::summary(
        &state.database,
        &line.tenant,
        line.extension.as_str(),
        &realm,
    )
    .await
    {
        Ok(Some(summary)) => axum::Json(ImsMessageWaiting {
            organisation: line.tenant.as_str().to_owned(),
            realm,
            extension: line.extension.as_str().to_owned(),
            content_type: message_waiting::CONTENT_TYPE,
            body: summary.body(),
        })
        .into_response(),
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => {
            tracing::warn!(%error, organisation = %line.tenant, "reading an IMS subscriber's message summary failed");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// A subscription siphon-sip has accepted, or one it has ended.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SubscriptionPush {
    /// The organisation's SIP domain the subscription was accepted in — or, for an IMS subscriber, the
    /// IMS domain its summary names, beside [`Self::organisation`].
    realm: String,
    /// The organisation an IMS subscription belongs to, as [`ims_message_waiting`] answered it. Absent for
    /// a phone registered here, whose organisation is the one its realm is the SIP domain of; an IMS
    /// domain may be shared, so it cannot say whose subscription it is.
    #[serde(default)]
    organisation: Option<String>,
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
    if let Some(organisation) = &push.organisation {
        let tenant = TenantId::new(organisation.clone());
        return match tenants::get(&state.database, &tenant).await {
            Ok(_) => Ok((tenant, push)),
            Err(siphon_pbx_core::Error::NotFound(_)) => Err(StatusCode::NO_CONTENT),
            Err(error) => {
                tracing::warn!(%error, "finding an IMS subscription push's organisation failed");
                Err(StatusCode::INTERNAL_SERVER_ERROR)
            }
        };
    }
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

/// The realm of the internal routes' challenge: neither the product nor the brand. These routes are on
/// the same listener as everything else and are not resolved to a site, so a request to any name at all
/// reaches them, and their only rightful caller, siphon-sip, does not read the realm.
const INTERNAL_REALM: &str = r#"Bearer realm="internal""#;

fn unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static(INTERNAL_REALM),
        )],
    )
        .into_response()
}

/// One carrier siphon-sip may place a call out through, in the shape its gateway source reads
/// (`docs/reference/gateway-api.md`). A destination linked to an outbound registration answers the
/// carrier's `401`/`407` with that registration's credential, so a trunk's secret is defined once.
///
/// The `priority` and `probe*` fields are written only where they are set, which is the Teams group alone,
/// so a trunk's row is exactly what it was before they existed. siphon-sip takes each `probe*` field for the
/// whole group from the first row that carries it, and lower `priority` is tried first.
#[derive(Debug, Serialize)]
struct GatewayRow {
    group: String,
    uri: String,
    transport: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    priority: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    probe: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    probe_interval_secs: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    probe_from_domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    username: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    password: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    registers: Option<String>,
    /// Whether siphon-sip verifies this destination's TLS certificate, for everything routed to it and for
    /// its OPTIONS probe (siphon-sip 1.15.1). Written only for Microsoft's proxies on an SBC that names the
    /// authority their certificates chain to; a trunk's row leaves it to siphon-sip's default.
    #[serde(skip_serializing_if = "Option::is_none")]
    verify_server: Option<bool>,
    enabled: bool,
}

/// How often siphon-sip probes Microsoft's proxies with OPTIONS, in seconds: once a minute, which keeps the
/// carrier trunk marked healthy on Microsoft's side, rather than siphon-sip's default of 30. The interval
/// Microsoft actually requires is one of the things to confirm on a trial tenant before release.
const TEAMS_PROBE_INTERVAL_SECS: u32 = 60;

/// Microsoft's SIP proxies as one group, in Microsoft's order: `sip`, then `sip2`, then `sip3`, each over
/// TLS and probed with an OPTIONS whose From names the SBC's FQDN, which is the carrier trunk Microsoft
/// knows this SBC by. Empty unless the deployment is a Teams SBC.
///
/// Verified when the deployment names the authority Microsoft's certificates chain to
/// (`TeamsConfig::server_ca`): so a probe of a proxy whose certificate does not name it fails and marks it
/// down. The ring to a Teams user says so on its own targets too, which is what decides a call.
fn teams_gateways(teams: &siphon_pbx_core::config::TeamsConfig) -> Vec<GatewayRow> {
    let Some(fqdn) = teams.sbc_fqdn() else {
        return Vec::new();
    };
    teams
        .proxies()
        .into_iter()
        .zip(1u32..)
        .map(|(proxy, priority)| GatewayRow {
            group: siphon_pbx_core::config::TEAMS_GATEWAY_GROUP.to_owned(),
            uri: format!("sip:{}:{};transport=tls", proxy.host, proxy.port),
            transport: "tls".to_owned(),
            priority: Some(priority),
            probe: Some(true),
            probe_interval_secs: Some(TEAMS_PROBE_INTERVAL_SECS),
            probe_from_domain: Some(fqdn.clone()),
            username: None,
            password: None,
            registers: None,
            verify_server: teams.verifies_microsoft().then_some(true),
            enabled: true,
        })
        .collect()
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
        return unavailable();
    };
    let trunks = match trunks::outbound(&state.database, key).await {
        Ok(trunks) => trunks,
        Err(error) => {
            tracing::error!(%error, "the carriers could not be read for siphon-sip");
            return unavailable();
        }
    };
    let mut gateways: Vec<GatewayRow> = trunks
        .into_iter()
        .map(|trunk| GatewayRow {
            group: trunk.id.to_string(),
            uri: format!("sip:{}:{}", trunk.host, trunk.port),
            transport: trunk.transport.as_str().to_owned(),
            priority: None,
            probe: None,
            probe_interval_secs: None,
            probe_from_domain: None,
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
            verify_server: None,
            enabled: true,
        })
        .collect();
    // After the trunks, so a trunk's group keeps its place whatever this deployment is.
    gateways.extend(teams_gateways(&state.teams));
    axum::Json(GatewayList {
        version: CONTRACT_VERSION,
        gateways,
    })
    .into_response()
}

/// The version of siphon-sip's provisioning contracts these routes answer in.
const CONTRACT_VERSION: &str = "1";

/// One trunk siphon-sip registers to, in the shape its registrant source reads
/// (`docs/reference/registrant-api.md`).
///
/// **This row carries a trunk's password in the clear**, which is what the contract's `http` source
/// exists for: siphon-pbx unseals under the master key in-process and hands the credential over the
/// loopback hop it shares with siphon-sip, so no sealing construction has to enter siphon-sip and no
/// recoverable secret has to sit in a credential view. A registering trunk needs a *recoverable*
/// password — the H(A1) that verifies a subscriber is not enough to *be* one.
///
/// So: no derived `Debug`, and nothing here is ever logged. The hand-written one below redacts the
/// password, so a log line added later cannot print it by accident.
#[derive(Serialize)]
struct RegistrantRow {
    aor: String,
    registrar: String,
    username: String,
    password: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    realm: Option<String>,
    interval: u32,
    transport: String,
    /// Always true. A trunk that should not be registered is not in the list at all, and siphon-sip's
    /// reconcile de-registers an absent row exactly as it de-registers a disabled one.
    enabled: bool,
}

impl std::fmt::Debug for RegistrantRow {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RegistrantRow")
            .field("aor", &self.aor)
            .field("registrar", &self.registrar)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("realm", &self.realm)
            .field("interval", &self.interval)
            .field("transport", &self.transport)
            .field("enabled", &self.enabled)
            .finish()
    }
}

#[derive(Serialize)]
struct RegistrantList {
    version: &'static str,
    registrants: Vec<RegistrantRow>,
}

/// The trunks siphon-sip registers to, polled by its registrant source. The complete desired state,
/// not a delta: a trunk removed here is a registration siphon-sip de-registers with `Expires: 0`, and
/// one whose credential changed is refreshed in place, keeping its Call-ID and CSeq.
///
/// Every organisation's, because siphon-sip serves them all and a registration is not a tenant's to
/// read. Nothing about this answer is scoped to a request's host: it is not a tenant route.
///
/// **An outage must not read as "no trunks".** siphon-sip reconciles an empty `200` to "de-register
/// everything", so a failure here answers `503` and leaves the estate registered, which is why the
/// master key and the read are separate refusals rather than an empty list.
pub async fn registrants(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let Some(key) = state.master_key.as_deref() else {
        // Without the master key no password opens, and a registration with no credential answers no
        // challenge. Saying so beats serving trunks that cannot authenticate.
        tracing::error!(
            "no master key is configured, so no registering trunk can be served to siphon-sip"
        );
        return unavailable();
    };
    let trunks = match trunks::registering(&state.database, key).await {
        Ok(trunks) => trunks,
        Err(error) => {
            // The error names the trunk and why its password would not open, never the password.
            tracing::error!(%error, "the registering trunks could not be read for siphon-sip");
            return unavailable();
        }
    };
    let registrants = trunks
        .into_iter()
        .map(|trunk| RegistrantRow {
            aor: trunks::registration_aor(&trunk.username, &trunk.host),
            registrar: format!("sip:{}:{}", trunk.host, trunk.port),
            username: trunk.username,
            password: trunk.password,
            realm: trunk.realm,
            interval: trunk.interval_secs,
            transport: trunk.transport.as_str().to_owned(),
            enabled: true,
            // No `contact`: siphon-sip fills it with its own advertised address, as it did when these
            // were written into its configuration file. No `gateway` either — at v1.11.1 a registrant
            // row's `gateway` is parsed and then read by nothing, and the link that is really honoured
            // runs the other way, from the gateway destination's `registers` to this row's `aor`.
        })
        .collect();
    written_as_json(&RegistrantList {
        version: CONTRACT_VERSION,
        registrants,
    })
}

/// A body serialised here rather than by `axum::Json`, because this one carries credentials.
///
/// `Json`'s own failure path puts the serializer's error text into the response body; a body we do not
/// control is not one to hand a password to. Every field of a [`RegistrantList`] is a string, a number
/// or a bool, so there is nothing serde can fail on — which is worth writing down once rather than
/// relying on. The category of any failure is logged, never its message, since a message can quote the
/// value it choked on.
///
/// `no-store` because the answer holds a password: nothing between these two processes caches today,
/// and a cache put between them later must not keep it.
fn written_as_json(list: &RegistrantList) -> Response {
    match serde_json::to_vec(list) {
        Ok(body) => (
            [
                (
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("application/json"),
                ),
                (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            ],
            body,
        )
            .into_response(),
        Err(error) => {
            tracing::error!(
                category = ?error.classify(),
                "the registering trunks could not be written as JSON for siphon-sip"
            );
            unavailable()
        }
    }
}

/// What siphon-sip is told when what it polls for cannot be served: never an empty list. It
/// reconciles one by de-registering every trunk it holds and dropping every destination it can dial,
/// so an outage answered `200 []` would tear the estate down over a database hiccup.
fn unavailable() -> Response {
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_implicit_registration_set_splits_at_the_commas_between_identities_only() {
        assert_eq!(
            associated_identities(
                "<sip:001010000000001@ims.example.test>, <sip:+15550101@ims.example.test;x=a,b>,<tel:+15550101>"
            ),
            [
                "<sip:001010000000001@ims.example.test>",
                "<sip:+15550101@ims.example.test;x=a,b>",
                "<tel:+15550101>",
            ]
        );
        assert!(associated_identities(" , ").is_empty());
        assert_eq!(
            associated_identities(&"<sip:a@b.test>,".repeat(20)).len(),
            8
        );
    }

    /// The row served to siphon-sip holds a trunk password in the clear. Derive `Debug` on it instead of
    /// keeping the one above, and this fails — which is the whole reason the hand-written one exists.
    #[test]
    fn a_served_trunks_password_is_not_printed_by_its_debug() {
        let row = RegistrantRow {
            aor: "sip:office-pbx@carrier.example".to_owned(),
            registrar: "sip:carrier.example:5060".to_owned(),
            username: "office-pbx".to_owned(),
            password: "correct horse battery staple".to_owned(),
            realm: Some("carrier.example".to_owned()),
            interval: 3600,
            transport: "udp".to_owned(),
            enabled: true,
        };
        let printed = format!("{row:?}");
        assert!(
            !printed.contains("correct horse battery staple"),
            "the password was printed: {printed}"
        );
        assert!(printed.contains("<redacted>"), "{printed}");
        // The positive control: what is useful in a log line is still there, so this is redaction and
        // not a Debug that prints nothing.
        assert!(
            printed.contains("sip:office-pbx@carrier.example"),
            "{printed}"
        );
        assert!(printed.contains("udp"), "{printed}");
    }

    /// And the body that actually goes to siphon-sip does carry it, so the redaction above is not hiding
    /// it from the one reader that needs it.
    #[test]
    fn the_body_served_to_siphon_sip_does_carry_the_password() {
        let list = RegistrantList {
            version: CONTRACT_VERSION,
            registrants: vec![RegistrantRow {
                aor: "sip:office-pbx@carrier.example".to_owned(),
                registrar: "sip:carrier.example:5060".to_owned(),
                username: "office-pbx".to_owned(),
                password: "correct horse battery staple".to_owned(),
                realm: None,
                interval: 3600,
                transport: "udp".to_owned(),
                enabled: true,
            }],
        };
        let body = serde_json::to_string(&list).expect("a row of strings and numbers serialises");
        assert!(body.contains("correct horse battery staple"), "{body}");
        // A realm nobody set is left out rather than sent as null, which the contract reads as "from the
        // challenge" instead of as a realm named "null".
        assert!(!body.contains("realm"), "{body}");
    }
}

// ---------------------------------------------------------------------------
// The busy lamp field: the `dialog` event package (RFC 4235)
// ---------------------------------------------------------------------------
//
// A phone watches another extension of its own organisation and is told whether it is idle, ringing or
// in a call. The split is message-waiting's: siphon-sip owns the subscribe dialog, the digest and the
// NOTIFY; siphon-pbx owns the organisations, decides who may watch whom, and renders the body.
//
// **This is where the cross-organisation boundary is.** Unlike message-waiting, which serves only a
// phone's own mailbox, a busy lamp exists to watch somebody else — so "the subscriber is the target"
// cannot be the rule. The rule is that the subscriber and the target are **both extensions of the one
// organisation the realm resolves to**, which is the boundary a leak would cross: this deployment hosts
// more than one organisation, and one organisation's call activity is not the other's to see.
//
// Within an organisation any extension may watch any other. Lamp keys are provisioned per phone, so the
// phone already decides what it shows; an explicit watch list would be a second configuration surface
// for the same decision.

/// A request to watch an extension's dialog state.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DialogStateQuery {
    /// The organisation's SIP domain, which is the digest realm the subscriber authenticated in.
    realm: String,
    /// Who is asking, as siphon-sip authenticated them. Never what the request claimed to be.
    subscriber: String,
    /// The extension they want to watch.
    target: String,
}

/// A dialog subscription siphon-sip has accepted, or one it has ended.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DialogSubscriptionPush {
    /// The organisation's SIP domain.
    realm: String,
    /// The extension being watched.
    extension: String,
    /// siphon-sip's own identifier for the subscribe dialog, which is what a push back to it names.
    dialog: String,
    /// How long siphon-sip granted it for, which is the window a restart of this process leaves a lamp
    /// stale for, so it is what the store holds the subscription against.
    #[serde(default)]
    expires_secs: i64,
}

/// A document for one subscription.
#[derive(Debug, Serialize)]
struct DialogStateDocument {
    content_type: &'static str,
    body: String,
}

/// The key this extension is tracked under.
///
/// `dialog_presence::key_for_extension` and not a `format!` here, because the other side of this hop
/// derives the same key from the registrar's own spelling of the address-of-record — which carries the
/// TLS port where this does not. One function for both, or a lamp silently never lights.
fn watched_aor(extension: &str, realm: &str) -> String {
    siphon_pbx_core::dialog_presence::key_for_extension(extension, realm)
}

/// May this subscriber watch this extension?
///
/// Answered before siphon-sip creates a subscribe dialog, so a refusal costs nothing and a phone is told
/// why rather than being given a subscription that reports nothing.
pub async fn dialog_state(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if !authorised(&state, &headers) {
        return unauthorized();
    }
    let Ok(query) = serde_json::from_slice::<DialogStateQuery>(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(realm) = Hostname::parse(&query.realm) else {
        tracing::debug!(realm = %query.realm, "a dialog subscription named an unusable realm");
        return StatusCode::NOT_FOUND.into_response();
    };
    // The organisation comes from the SIP domain the subscriber authenticated in, never from anything
    // the request asserts about itself.
    let tenant = match tenants::with_sip_domain(&state.database, &realm).await {
        Ok(Some(tenant)) => tenant,
        Ok(None) => {
            tracing::debug!(realm = %realm.as_str(), "a dialog subscription named a SIP domain no organisation has");
            return StatusCode::NOT_FOUND.into_response();
        }
        Err(error) => {
            tracing::warn!(%error, "finding a dialog subscription's organisation failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };
    // Both ends, against the same organisation. The subscriber half is what stops a phone of another
    // organisation reaching this at all; the target half is what stops a phone of this one watching
    // outside it. Checked in that order so the log says which rule refused it.
    for (number, who) in [
        (&query.subscriber, "the subscriber"),
        (&query.target, "the extension it asked to watch"),
    ] {
        match extensions::exists(&state.database, &tenant, number).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(
                    organisation = %tenant,
                    subscriber = query.subscriber,
                    target = query.target,
                    "a dialog subscription was refused: {who} is not an extension of this organisation"
                );
                return StatusCode::FORBIDDEN.into_response();
            }
            Err(error) => {
                tracing::warn!(%error, organisation = %tenant, "checking a dialog subscription failed");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        }
    }
    tracing::debug!(
        organisation = %tenant,
        subscriber = query.subscriber,
        target = query.target,
        "a phone may watch this extension's dialog state"
    );
    StatusCode::NO_CONTENT.into_response()
}

/// Record a dialog subscription and hand back its first document, which is the extension's state now.
///
/// The document comes from here rather than from the authorisation step above because the version it
/// carries counts per subscription, and the subscription does not exist until siphon-sip has accepted it.
pub async fn dialog_subscribed(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (tenant, push) = match dialog_subscription(&state, &headers, &body).await {
        Ok(pair) => pair,
        Err(StatusCode::UNAUTHORIZED) => return unauthorized(),
        Err(status) => return status.into_response(),
    };
    if push.expires_secs <= 0 {
        return StatusCode::BAD_REQUEST.into_response();
    }
    let granted = std::time::Duration::from_secs(push.expires_secs.unsigned_abs());
    let aor = watched_aor(&push.extension, &push.realm);
    match state
        .dialog_presence
        .subscribed(&aor, &push.dialog, granted, std::time::Instant::now())
    {
        Ok(notification) => {
            tracing::debug!(
                organisation = %tenant,
                extension = push.extension,
                dialog = push.dialog,
                expires_secs = push.expires_secs,
                "a phone is watching an extension's dialog state"
            );
            axum::Json(DialogStateDocument {
                content_type: siphon_pbx_core::dialog_info::CONTENT_TYPE,
                body: notification.body,
            })
            .into_response()
        }
        // Not an error of the phone's: this node is holding as many as it will. siphon-sip turns it into
        // a 503 with a retry, which is what a phone can act on.
        Err(siphon_pbx_core::dialog_presence::Refusal::Full) => {
            tracing::warn!(
                organisation = %tenant,
                extension = push.extension,
                "a dialog subscription was refused: this node already holds as many as it will"
            );
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

/// Forget a dialog subscription siphon-sip has ended: the phone unsubscribed, or the dialog is gone.
pub async fn dialog_ended(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (tenant, push) = match dialog_subscription(&state, &headers, &body).await {
        Ok(pair) => pair,
        Err(StatusCode::UNAUTHORIZED) => return unauthorized(),
        Err(status) => return status.into_response(),
    };
    let aor = watched_aor(&push.extension, &push.realm);
    state.dialog_presence.ended(&aor, &push.dialog);
    tracing::debug!(
        organisation = %tenant,
        extension = push.extension,
        dialog = push.dialog,
        "a phone stopped watching an extension's dialog state"
    );
    StatusCode::NO_CONTENT.into_response()
}

/// The organisation and the body of a dialog subscription push, or the answer it gets instead. The same
/// shape, and the same reasoning, as [`subscription`].
async fn dialog_subscription(
    state: &AppState,
    headers: &HeaderMap,
    body: &Bytes,
) -> std::result::Result<(TenantId, DialogSubscriptionPush), StatusCode> {
    if !authorised(state, headers) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let Ok(push) = serde_json::from_slice::<DialogSubscriptionPush>(body) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    let Ok(realm) = Hostname::parse(&push.realm) else {
        return Err(StatusCode::BAD_REQUEST);
    };
    match tenants::with_sip_domain(&state.database, &realm).await {
        Ok(Some(tenant)) => Ok((tenant, push)),
        Ok(None) => {
            tracing::debug!(realm = %realm.as_str(), "a dialog subscription push named a SIP domain no organisation has");
            Err(StatusCode::NO_CONTENT)
        }
        Err(error) => {
            tracing::warn!(%error, "finding a dialog subscription push's organisation failed");
            Err(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}
