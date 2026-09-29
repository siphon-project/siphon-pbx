//! `/calls`: the call history.
//!
//! Without a Call-ID it lists the organisation's calls of the last hours, newest first. A call is
//! named by its SIP Call-ID, which can hold characters a path segment cannot, so it is a query
//! parameter, as on the capture pages.

use axum::Json;
use axum::extract::{Path, Query, State};
use serde::Deserialize;
use siphon_pbx_core::calls::{self, Call};
use siphon_pbx_core::transcripts::{self, StoredTranscript};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::session::{Acting, ReachingCallContent};

/// How far back the list looks when nothing says otherwise, and at most: a month, about as long as
/// the capture of a call is kept.
const DEFAULT_HOURS: i64 = 24;
const MAX_HOURS: i64 = 24 * 31;
/// How many calls the list holds when nothing says otherwise, and at most.
const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 500;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallQuery {
    #[serde(default)]
    call_id: Option<String>,
    #[serde(default)]
    hours: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

/// The calls carrying a SIP Call-ID, or else the organisation's recent calls, newest first: the flow
/// version each entered, the final response siphon-pbx sent, how it ended and the path it took.
pub async fn list(
    State(state): State<AppState>,
    acting: Acting,
    Query(query): Query<CallQuery>,
) -> ApiResult<Json<Vec<Call>>> {
    if let Some(call_id) = &query.call_id {
        if query.hours.is_some() || query.limit.is_some() {
            return Err(ApiError::invalid(
                "a call named by its Call-ID takes no hours or limit",
            ));
        }
        if call_id.trim().is_empty() {
            return Err(ApiError::invalid("name the call to look at"));
        }
        return Ok(Json(
            calls::by_sip_call_id(&state.database, acting.organisation(), call_id).await?,
        ));
    }
    let hours = query.hours.unwrap_or(DEFAULT_HOURS);
    if !(1..=MAX_HOURS).contains(&hours) {
        return Err(ApiError::invalid(format!(
            "hours must be from 1 to {MAX_HOURS}"
        )));
    }
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(ApiError::invalid(format!(
            "limit must be from 1 to {MAX_LIMIT}"
        )));
    }
    let since = jiff::Timestamp::now()
        .checked_sub(jiff::SignedDuration::from_hours(hours))
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH);
    Ok(Json(
        calls::list(&state.database, acting.organisation(), since, limit).await?,
    ))
}

/// The transcript of one of the organisation's calls, with its summary where one was made.
///
/// Its own route rather than a field on the call: a transcript is the largest thing a call has and the
/// list shows a hundred calls at a time, so it is read when one is opened and not before. Not found is the
/// ordinary answer — a call is transcribed only where its flow had a Transcribe step in it.
///
/// [`ReachingCallContent`]: the transcript and its summary are what was said, so an operator acting as the
/// organisation is refused. That the call happened, how it ended and the path it took are in [`list`],
/// which they may read.
pub async fn transcript(
    State(state): State<AppState>,
    ReachingCallContent(user): ReachingCallContent,
    Path(id): Path<String>,
) -> ApiResult<Json<StoredTranscript>> {
    Ok(Json(
        transcripts::get(&state.database, &user.tenant_id, &id).await?,
    ))
}
