//! The origin gate: whether the TLS proxy may let a browser's WebSocket upgrade on `/sip` through to siphon-sip.
//!
//! The proxy asks `GET /ws/allowed` on the internal listener, with the upgrade's own `Host` and `Origin`
//! headers, before it proxies an upgrade that carries an `Origin` (an upgrade with none, which is every client
//! that is not a browser, is not asked about at all). 200 lets it through and 403 is passed to the browser.
//! What an organisation's list means is [`siphon_pbx_core::websocket_origins::decide`].
//!
//! **Not cached, anywhere.** The proxy asks on every upgrade and this reads the organisation's list on every
//! question, so a removed origin is refused from the next upgrade on. An upgrade already open stays open: the
//! gate is at the door.
//!
//! A host that is no organisation's (the operator address, a name nobody has) is let through, as it is
//! without the gate: it has no list. In single-organisation mode every host is the one organisation's.
//! When the database cannot say, the answer is 503 and nothing gets through, which is no worse than the calls
//! it would have carried.

use axum::extract::State;
use axum::http::header::{HOST, ORIGIN};
use axum::http::{HeaderMap, StatusCode};
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::websocket_origins::{self, Header, Verdict};

use crate::AppState;
use crate::site::{self, Site};

/// The most of a refused origin a log line carries.
const LOGGED_ORIGIN_CHARS: usize = 120;

fn origin_header(headers: &HeaderMap) -> Header<'_> {
    let mut values = headers.get_all(ORIGIN).iter();
    match (values.next(), values.next()) {
        (None, _) => Header::Absent,
        (Some(value), None) => value.to_str().map_or(Header::Unreadable, Header::Value),
        (Some(_), Some(_)) => Header::Unreadable,
    }
}

/// 200 when the upgrade may go on, 403 when the organisation's list refuses its Origin, 503 when the database
/// cannot say.
pub async fn allowed(State(state): State<AppState>, headers: HeaderMap) -> StatusCode {
    let host = headers
        .get(HOST)
        .and_then(|value| value.to_str().ok())
        .and_then(Hostname::from_authority);
    let tenant = match site::site_of(&state, host.as_ref()).await {
        Ok(Site::Tenant(tenant)) => tenant,
        Ok(Site::Operator | Site::Unknown) => return StatusCode::OK,
        Err(error) => {
            tracing::error!(%error, "cannot tell whose websocket upgrade this is");
            return StatusCode::SERVICE_UNAVAILABLE;
        }
    };
    let (origins, hostnames) = match websocket_origins::for_gate(&state.database, &tenant).await {
        Ok(found) => found,
        Err(error) => {
            tracing::error!(%error, organisation = %tenant, "cannot read the organisation's websocket origins");
            return StatusCode::SERVICE_UNAVAILABLE;
        }
    };
    let header = origin_header(&headers);
    match websocket_origins::decide(&origins, &hostnames, header) {
        Verdict::Allow => StatusCode::OK,
        Verdict::Refuse => {
            state.metrics.websocket_origin_refused();
            let origin: String = match header {
                Header::Value(text) => text.chars().take(LOGGED_ORIGIN_CHARS).collect(),
                Header::Absent | Header::Unreadable => "(unreadable)".to_owned(),
            };
            tracing::warn!(organisation = %tenant, %origin, "a websocket upgrade from an origin the organisation does not list was refused");
            StatusCode::FORBIDDEN
        }
    }
}
