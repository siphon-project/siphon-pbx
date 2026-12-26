//! `GET /calls/events`: the organisation's calls and queues as they happen, as a server-sent events stream.
//!
//! **A token, never a session.** The stream is for a program of the organisation's own, so it takes an API token
//! with the `calls:events` scope and nothing else: no cookie, and a request carrying an `Origin` is refused, as
//! the other token routes refuse one ([`crate::routes::placed_calls::token_with`]). The console has no use for
//! it: it reads `GET /calls/live`.
//!
//! **Each event** has the cursor as its `id:`, its type as `event:` and the event as JSON in `data:`. A client
//! that lost its connection carries on from the last `id` it saw, as `Last-Event-ID`, which a browser's
//! `EventSource` sends by itself, or as `?after=`; the header wins when both are sent. Without either the stream
//! starts at the newest event there is now. A cursor that is not one the stream gave out is `400
//! invalid_cursor`; one older than the log is kept ([`call_events::RETAINED`]) is `410 cursor_expired`, which
//! tells the program events were lost and it has to start again from `GET /calls/live`.
//!
//! **Where the events come from, and why none is lost,** is in [`crate::call_event_stream`]: every node reads one
//! table, so the order is the same whichever node a program is connected to, and a stream that cannot keep up
//! reads what it missed from that table at its own cursor.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{FromRequestParts, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use axum::response::sse::{Event, KeepAlive, Sse};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::api_tokens::Scope;
use siphon_pbx_core::call_events::{self, CallEventKind, MAX_PAGE, StoredEvent};
use siphon_pbx_core::cdr::Cursor;
use tokio::sync::broadcast::error::RecvError;

use crate::AppState;
use crate::call_event_stream::Subscription;
use crate::error::{ApiError, ApiResult};
use crate::routes::placed_calls::token_with;
use crate::site::TenantSite;

/// How often an idle stream sends a comment, so a proxy that closes a silent connection does not.
const KEEP_ALIVE: Duration = Duration::from_secs(15);

/// How long a client refused for having too many streams is told to wait before opening another.
const TOO_MANY_RETRY: Duration = Duration::from_secs(5);

/// How long a new stream waits for the node's poller to find where the log ends before it is refused.
const POLLER_START: Duration = Duration::from_secs(5);

/// The header a client names the last event it saw in, on reconnecting.
const LAST_EVENT_ID: &str = "last-event-id";

/// The organisation of a program that may follow its events: a token with `calls:events`, and only a token.
pub struct FollowingCalls(TenantId);

impl FromRequestParts<AppState> for FollowingCalls {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
        token_with(
            state,
            &tenant,
            &parts.headers,
            Scope::CallsEvents,
            "follow call events",
        )
        .await?;
        Ok(Self(tenant))
    }
}

#[derive(Debug, Deserialize)]
pub struct After {
    after: Option<String>,
}

/// An event as a client reads it: where it stands in the stream, when it happened, which call it is about, and
/// the fields of its type.
#[derive(Debug, Serialize)]
struct Wire<'a> {
    id: String,
    at: jiff::Timestamp,
    call_id: Option<&'a str>,
    sip_call_id: &'a str,
    external_ref: Option<&'a str>,
    #[serde(flatten)]
    kind: &'a CallEventKind,
}

/// The cursor a request resumes from: `Last-Event-ID`, else `?after=`, else none, which starts at now.
fn resume_from(headers: &HeaderMap, query: &After) -> Result<Option<Cursor>, ApiError> {
    let invalid = || {
        ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_cursor",
            "that is not an event id this stream gave out: pass back the id of an event, unchanged",
        )
    };
    let from_header = match headers.get(LAST_EVENT_ID) {
        Some(value) => Some(value.to_str().map_err(|_| invalid())?),
        None => None,
    };
    let text = from_header
        .filter(|text| !text.is_empty())
        .or(query.after.as_deref().filter(|text| !text.is_empty()));
    text.map(|text| Cursor::decode(text).map_err(|_| invalid()))
        .transpose()
}

/// One stream's state while it is read: where it is, and what it has still to send.
struct Delivery {
    subscription: Subscription,
    state: AppState,
    tenant: TenantId,
    /// The last event sent, or where the stream started.
    cursor: Option<Cursor>,
    /// Whether to read the log at `cursor` before taking anything from the channel: at the start of a resumed
    /// stream, and after the channel dropped events this stream had not read.
    catching_up: bool,
    backlog: VecDeque<Arc<StoredEvent>>,
}

/// `GET /calls/events`.
pub async fn stream(
    State(state): State<AppState>,
    FollowingCalls(tenant): FollowingCalls,
    headers: HeaderMap,
    Query(query): Query<After>,
) -> ApiResult<impl IntoResponse> {
    let resume = resume_from(&headers, &query)?;
    // Before reading where to start, so an event appended in between reaches this stream on the channel.
    let mut subscription = state
        .call_event_streams
        .open(&state.database, &tenant)
        .map_err(|_| {
            ApiError::too_many(
                "too_many_streams",
                "this organisation already has as many call event streams open on this node as it may; close one",
                TOO_MANY_RETRY,
            )
        })?;
    // Before the stream's own read of the log, so that read reaches at least where the channel begins.
    if !matches!(
        tokio::time::timeout(POLLER_START, subscription.until_polling()).await,
        Ok(Ok(()))
    ) {
        tracing::error!(
            organisation = %tenant,
            "the call events poller did not find where the log ends in time; refusing the stream so the client retries"
        );
        return Err(ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            // The poller waits only on reading the log, so this is the database's answer.
            "database",
            "the call events cannot be read just now; try again",
        ));
    }
    let connection = state.database.get().await?;
    let (cursor, catching_up) = match resume {
        Some(cursor) => {
            if call_events::is_expired(&*connection, &cursor).await? {
                return Err(ApiError::new(
                    StatusCode::GONE,
                    "cursor_expired",
                    "events after that id are no longer kept: read GET /calls/live and follow the stream from now",
                ));
            }
            (Some(cursor), true)
        }
        // A stream from now reads the log once too, for the reason above: what it reads twice is dropped by its
        // cursor.
        None => (
            call_events::newest_committed_cursor(&*connection).await?,
            true,
        ),
    };
    drop(connection);
    let delivery = Delivery {
        subscription,
        state,
        tenant,
        cursor,
        catching_up,
        backlog: VecDeque::new(),
    };
    let events = futures_util::stream::unfold(delivery, next_event);
    Ok((
        // A reverse proxy that buffers a response would hold the events back until it filled.
        [(
            HeaderName::from_static("x-accel-buffering"),
            HeaderValue::from_static("no"),
        )],
        Sse::new(events).keep_alive(KeepAlive::new().interval(KEEP_ALIVE).text("keep-alive")),
    ))
}

/// The next event this stream sends, or `None` when it has to end.
///
/// It ends only when the log cannot be read at all while catching up: the client reconnects with the last id it
/// has, and nothing is skipped. An event that cannot be put on the wire is logged and left out, which is a bug
/// to fix and not a reason to cut every client's stream.
async fn next_event(mut delivery: Delivery) -> Option<(Result<Event, Infallible>, Delivery)> {
    loop {
        if let Some(stored) = delivery.backlog.pop_front() {
            delivery.cursor = Some(stored.cursor);
            match wire_event(&stored) {
                Ok(event) => return Some((Ok(event), delivery)),
                Err(error) => {
                    tracing::error!(
                        organisation = %delivery.tenant,
                        sip_call_id = %stored.event.sip_call_id,
                        kind = stored.event.kind.name(),
                        %error,
                        "a call event could not be written to a stream; leaving it out"
                    );
                    continue;
                }
            }
        }
        if delivery.catching_up {
            let page = match read_behind(&delivery).await {
                Ok(page) => page,
                Err(error) => {
                    tracing::error!(
                        organisation = %delivery.tenant,
                        %error,
                        "a call event stream could not read the log to catch up; ending it so the client resumes"
                    );
                    return None;
                }
            };
            delivery.catching_up = page.more;
            delivery
                .backlog
                .extend(page.events.into_iter().map(Arc::new));
            continue;
        }
        match delivery.subscription.receiver.recv().await {
            Ok(stored) => {
                if stored.tenant == delivery.tenant && Some(stored.cursor) > delivery.cursor {
                    delivery.backlog.push_back(stored);
                }
            }
            Err(RecvError::Lagged(skipped)) => {
                tracing::warn!(
                    organisation = %delivery.tenant,
                    skipped,
                    "a call event stream fell behind; reading what it missed from the log"
                );
                delivery.catching_up = true;
            }
            Err(RecvError::Closed) => return None,
        }
    }
}

async fn read_behind(delivery: &Delivery) -> siphon_pbx_core::Result<call_events::Page> {
    let connection = delivery.state.database.get().await?;
    call_events::read_after(
        &*connection,
        &delivery.tenant,
        delivery.cursor.as_ref(),
        MAX_PAGE,
    )
    .await
}

fn wire_event(stored: &StoredEvent) -> Result<Event, axum::Error> {
    let cursor = stored.cursor.encode();
    let wire = Wire {
        id: cursor.clone(),
        at: stored.event.at,
        call_id: stored.event.call_id.as_deref(),
        sip_call_id: &stored.event.sip_call_id,
        external_ref: stored.event.external_ref.as_deref(),
        kind: &stored.event.kind,
    };
    Event::default()
        .id(cursor)
        .event(stored.event.kind.name())
        .json_data(&wire)
}
