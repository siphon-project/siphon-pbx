//! `/captures`: the calls the collector has seen, what was said on the wire, and a pcap of it. An
//! organisation reads the calls its own flows took, on its hostname; the operator reads every call
//! at `/operator/captures`, traffic no flow took included, with the organisation that claimed each.
//!
//! A call is named by its Call-ID, which can hold characters a path segment cannot, so it is a query
//! parameter rather than part of the path.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::capture::rtcp::Quality;
use siphon_pbx_core::capture::{
    self, CallSummary, CaptureScope, ClaimedBy, MAX_CALL_PACKETS, StoredPacket,
};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::session::{CurrentOperator, CurrentUser};

/// How far back the list looks when nothing says otherwise.
const DEFAULT_HOURS: i64 = 24;
const MAX_HOURS: i64 = 24 * 90;
const DEFAULT_LIMIT: i64 = 200;
const MAX_LIMIT: i64 = 1000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    #[serde(default)]
    hours: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

/// The organisation's calls captured recently, newest first.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(window): Query<Window>,
) -> ApiResult<Json<Vec<CallSummary>>> {
    recent(&state, CaptureScope::Tenant(&user.tenant_id), window).await
}

/// Every call captured recently, newest first, traffic no organisation's flow took included.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(window): Query<Window>,
) -> ApiResult<Json<Vec<CallSummary>>> {
    recent(&state, CaptureScope::Everything, window).await
}

async fn recent(
    state: &AppState,
    scope: CaptureScope<'_>,
    window: Window,
) -> ApiResult<Json<Vec<CallSummary>>> {
    let hours = window.hours.unwrap_or(DEFAULT_HOURS).clamp(1, MAX_HOURS);
    let limit = window.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let since = jiff::Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_hours(hours))
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    Ok(Json(
        capture::recent_calls(&state.database, scope, since, limit).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallQuery {
    id: String,
}

/// One packet as the call page shows it: SIP as text, anything else by its shape alone.
#[derive(Serialize)]
pub struct PacketView {
    #[serde(flatten)]
    packet: StoredPacket,
    /// Milliseconds after the first packet of the call.
    offset_ms: i64,
    /// The SIP message itself, when the packet is one.
    text: Option<String>,
    bytes: usize,
}

#[derive(Serialize)]
pub struct CallView {
    call_id: String,
    started_at: jiff::Timestamp,
    packets: Vec<PacketView>,
    /// What the RTCP says about how the call sounded, when there was any.
    quality: Option<Quality>,
    /// Whether the call had more packets than one page shows.
    truncated: bool,
    /// The organisation whose flow took the call; `None` for traffic no flow took.
    claimed_by: Option<ClaimedBy>,
}

async fn packets(
    state: &AppState,
    scope: CaptureScope<'_>,
    call_id: &str,
) -> ApiResult<Vec<StoredPacket>> {
    if call_id.trim().is_empty() {
        return Err(ApiError::invalid("name the call to look at"));
    }
    Ok(capture::call_packets(&state.database, scope, call_id, MAX_CALL_PACKETS + 1).await?)
}

/// Everything captured for one of the organisation's calls.
pub async fn call(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(query): Query<CallQuery>,
) -> ApiResult<Json<CallView>> {
    view(&state, CaptureScope::Tenant(&user.tenant_id), query).await
}

/// Everything captured for any call.
pub async fn operator_call(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(query): Query<CallQuery>,
) -> ApiResult<Json<CallView>> {
    view(&state, CaptureScope::Everything, query).await
}

async fn view(
    state: &AppState,
    scope: CaptureScope<'_>,
    query: CallQuery,
) -> ApiResult<Json<CallView>> {
    let mut stored = packets(state, scope, &query.id).await?;
    let truncated = stored.len() as i64 > MAX_CALL_PACKETS;
    stored.truncate(usize::try_from(MAX_CALL_PACKETS).unwrap_or(usize::MAX));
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
    let claimed_by = capture::claim_of(&state.database, &query.id).await?;
    Ok(Json(CallView {
        call_id: query.id,
        started_at,
        packets,
        quality,
        truncated,
        claimed_by,
    }))
}

/// One of the organisation's calls as a pcap file, frames rebuilt around each captured payload.
pub async fn pcap(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(query): Query<CallQuery>,
) -> ApiResult<Response> {
    pcap_file(&state, CaptureScope::Tenant(&user.tenant_id), query).await
}

/// Any call as a pcap file.
pub async fn operator_pcap(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(query): Query<CallQuery>,
) -> ApiResult<Response> {
    pcap_file(&state, CaptureScope::Everything, query).await
}

async fn pcap_file(
    state: &AppState,
    scope: CaptureScope<'_>,
    query: CallQuery,
) -> ApiResult<Response> {
    let mut stored = packets(state, scope, &query.id).await?;
    stored.truncate(usize::try_from(MAX_CALL_PACKETS).unwrap_or(usize::MAX));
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
            "attachment; filename=\"call.pcap\"",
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
