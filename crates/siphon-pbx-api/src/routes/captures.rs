use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::capture::attribution::ExchangeKind;
use siphon_pbx_core::capture::rtcp::Quality;
use siphon_pbx_core::capture::{
    self, Attributed, CaptureScope, ExchangeSummary, MAX_EXCHANGE_PACKETS, Peer, StoredPacket,
};
use siphon_pbx_core::{Error, TrunkId, extensions, is_uuid, trunks};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, CurrentOperator};

/// How far back a list looks when nothing says otherwise.
const DEFAULT_HOURS: i64 = 24;
const MAX_HOURS: i64 = 24 * 90;
const DEFAULT_LIMIT: i64 = 200;
const MAX_LIMIT: i64 = 1000;

/// The window a list covers, and which kind of exchange it keeps.
///
/// `kind` left out keeps every kind, which is what a trace of one peer wants. The lists that are about
/// calls ask for `call`: a public SIP port collects tens of thousands of keepalives and registrations a
/// day, so an unfiltered page of the newest two hundred exchanges would be nothing else.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    #[serde(default)]
    hours: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    kind: Option<ExchangeKind>,
}

/// The organisation's recently captured SIP, newest first.
pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Query(asked): Query<Window>,
) -> ApiResult<Json<Vec<ExchangeSummary>>> {
    let (since, limit) = window(asked.hours, asked.limit);
    Ok(Json(
        capture::recent_exchanges(
            &state.database,
            CaptureScope::Tenant(acting.organisation()),
            asked.kind,
            since,
            limit,
        )
        .await?,
    ))
}

/// Every exchange captured recently, newest first, traffic attributed to no organisation included.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(asked): Query<Window>,
) -> ApiResult<Json<Vec<ExchangeSummary>>> {
    let (since, limit) = window(asked.hours, asked.limit);
    Ok(Json(
        capture::recent_exchanges(
            &state.database,
            CaptureScope::Everything,
            asked.kind,
            since,
            limit,
        )
        .await?,
    ))
}

/// `deny_unknown_fields` and `flatten` cannot be combined, so each peer query repeats the window.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionQuery {
    number: String,
    #[serde(default)]
    hours: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    kind: Option<ExchangeKind>,
}

/// One extension's recent SIP: its registrations, the subscriptions its phone holds and the calls
/// addressed to it, whether or not a flow took them.
pub async fn extension(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Query(query): Query<ExtensionQuery>,
) -> ApiResult<Json<Vec<ExchangeSummary>>> {
    if !extensions::exists(&state.database, acting.organisation(), &query.number).await? {
        return Err(Error::NotFound("extension").into());
    }
    let (since, limit) = window(query.hours, query.limit);
    let kind = query.kind;
    Ok(Json(
        capture::peer_exchanges(
            &state.database,
            acting.organisation(),
            Peer::Extension {
                number: &query.number,
            },
            kind,
            since,
            limit,
        )
        .await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrunkQuery {
    id: String,
    #[serde(default)]
    hours: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    kind: Option<ExchangeKind>,
}

/// One trunk's recent SIP: its own registration, the keepalives either end sends and the calls that
/// crossed it.
pub async fn trunk(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Query(query): Query<TrunkQuery>,
) -> ApiResult<Json<Vec<ExchangeSummary>>> {
    if !is_uuid(&query.id) {
        return Err(Error::NotFound("trunk").into());
    }
    let id = TrunkId::new(query.id.clone());
    // Reads the trunk first, so a trunk of another organisation is "not found" rather than empty.
    trunks::get(&state.database, acting.organisation(), &id).await?;
    let (since, limit) = window(query.hours, query.limit);
    let kind = query.kind;
    Ok(Json(
        capture::peer_exchanges(
            &state.database,
            acting.organisation(),
            Peer::Trunk { id: &id },
            kind,
            since,
            limit,
        )
        .await?,
    ))
}

/// How far back a list reaches and how much of it is answered, both clamped.
fn window(hours: Option<i64>, limit: Option<i64>) -> (jiff::Timestamp, i64) {
    let hours = hours.unwrap_or(DEFAULT_HOURS).clamp(1, MAX_HOURS);
    let limit = limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let since = jiff::Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_hours(hours))
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    (since, limit)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExchangeQuery {
    id: String,
}

/// One packet as the exchange's page shows it: SIP as text, anything else by its shape alone.
#[derive(Serialize)]
pub struct PacketView {
    #[serde(flatten)]
    packet: StoredPacket,
    /// Milliseconds after the first packet of the exchange.
    offset_ms: i64,
    /// The SIP message itself, when the packet is one.
    text: Option<String>,
    bytes: usize,
}

#[derive(Serialize)]
pub struct ExchangeView {
    call_id: String,
    started_at: jiff::Timestamp,
    packets: Vec<PacketView>,
    /// What the RTCP says about how the call sounded, when there was any.
    quality: Option<Quality>,
    /// Whether the exchange had more packets than one page shows.
    truncated: bool,
    /// Who it concerns; `None` for traffic that names no organisation.
    attributed: Option<Attributed>,
}

async fn packets(
    state: &AppState,
    scope: CaptureScope<'_>,
    call_id: &str,
) -> ApiResult<Vec<StoredPacket>> {
    if call_id.trim().is_empty() {
        return Err(ApiError::invalid("name the exchange to look at"));
    }
    Ok(
        capture::exchange_packets(&state.database, scope, call_id, MAX_EXCHANGE_PACKETS + 1)
            .await?,
    )
}

/// Everything captured under one Call-ID of the organisation's.
pub async fn exchange(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Query(query): Query<ExchangeQuery>,
) -> ApiResult<Json<ExchangeView>> {
    view(&state, CaptureScope::Tenant(acting.organisation()), query).await
}

/// Everything captured under any Call-ID.
pub async fn operator_exchange(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(query): Query<ExchangeQuery>,
) -> ApiResult<Json<ExchangeView>> {
    view(&state, CaptureScope::Everything, query).await
}

async fn view(
    state: &AppState,
    scope: CaptureScope<'_>,
    query: ExchangeQuery,
) -> ApiResult<Json<ExchangeView>> {
    let mut stored = packets(state, scope, &query.id).await?;
    let truncated = stored.len() as i64 > MAX_EXCHANGE_PACKETS;
    stored.truncate(usize::try_from(MAX_EXCHANGE_PACKETS).unwrap_or(usize::MAX));
    let quality = capture::quality(&stored);
    let started_at = stored
        .first()
        .map(|packet| packet.captured_at)
        .unwrap_or_else(jiff::Timestamp::now);
    let packets = stored
        .into_iter()
        .map(|packet| PacketView {
            offset_ms: packet
                .captured_at
                .duration_since(started_at)
                .as_millis()
                .try_into()
                .unwrap_or(0),
            text: packet.text(),
            bytes: packet.payload.len(),
            packet,
        })
        .collect();
    let attributed = capture::attribution_of(&state.database, scope, &query.id).await?;
    Ok(Json(ExchangeView {
        call_id: query.id,
        started_at,
        packets,
        quality,
        truncated,
        attributed,
    }))
}

/// One of the organisation's exchanges as a pcap file, frames rebuilt around each captured payload.
pub async fn pcap(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Query(query): Query<ExchangeQuery>,
) -> ApiResult<Response> {
    pcap_file(&state, CaptureScope::Tenant(acting.organisation()), query).await
}

/// Any exchange as a pcap file.
pub async fn operator_pcap(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(query): Query<ExchangeQuery>,
) -> ApiResult<Response> {
    pcap_file(&state, CaptureScope::Everything, query).await
}

async fn pcap_file(
    state: &AppState,
    scope: CaptureScope<'_>,
    query: ExchangeQuery,
) -> ApiResult<Response> {
    let mut stored = packets(state, scope, &query.id).await?;
    stored.truncate(usize::try_from(MAX_EXCHANGE_PACKETS).unwrap_or(usize::MAX));
    let file = capture::as_pcap(&stored);
    let name: String = query
        .id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '-'
            }
        })
        .take(60)
        .collect();
    let disposition = HeaderValue::from_str(&format!("attachment; filename=\"{name}.pcap\""))
        .unwrap_or(HeaderValue::from_static(
            "attachment; filename=\"exchange.pcap\"",
        ));
    Ok((
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/vnd.tcpdump.pcap"),
            ),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        file,
    )
        .into_response())
}
