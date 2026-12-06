//! `/calls`: the call history.
//!
//! Without a Call-ID it lists the organisation's calls of the last hours, newest first. A call is
//! named by its SIP Call-ID, which can hold characters a path segment cannot, so it is a query
//! parameter, as on the capture pages. With `linked_call_id` (a call's id, not a Call-ID) it lists the
//! calls placed on behalf of that call, oldest first.
//!
//! Both routes are an organisation's members' too ([`MembersToo`]): a member is shown the calls their
//! extensions placed, were rung by or left in a mailbox of theirs, and the transcript of the ones whose
//! conversation was theirs. The filter is the core query's, through the extractor's viewer.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::IntoResponse;
use serde::Deserialize;
use siphon_pbx_core::call_recordings::{self, Part};
use siphon_pbx_core::calls::{self, Call};
use siphon_pbx_core::transcripts::{self, StoredTranscript};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, Destroying, MembersToo, ReachingCallContent};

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
    linked_call_id: Option<String>,
    #[serde(default)]
    hours: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

/// The calls carrying a SIP Call-ID, or else the organisation's recent calls, newest first: the flow
/// version each entered, the final response siphon-pbx sent, how it ended and the path it took. A member
/// gets their own calls only, each saying whether it was one they missed.
pub async fn list(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Calls>>,
    Query(query): Query<CallQuery>,
) -> ApiResult<Json<Vec<Call>>> {
    if let Some(root) = &query.linked_call_id {
        if query.call_id.is_some() || query.hours.is_some() || query.limit.is_some() {
            return Err(ApiError::invalid(
                "the calls linked to a call take no Call-ID, hours or limit",
            ));
        }
        if !siphon_pbx_core::is_uuid(root) {
            return Err(ApiError::invalid("linked_call_id is a call id (a UUID)"));
        }
        return Ok(Json(
            calls::linked_to(&state.database, &acting.viewer(), root).await?,
        ));
    }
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
            calls::by_sip_call_id(&state.database, &acting.viewer(), call_id).await?,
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
        calls::list(&state.database, &acting.viewer(), since, limit).await?,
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
///
/// A member reads the transcript of a call they placed, answered, or that ended in a mailbox of theirs.
/// A call their phone only rang while a colleague took it is not found for them, exactly as a call with no
/// transcript, so the answer does not say that anything was said.
pub async fn transcript(
    State(state): State<AppState>,
    MembersToo(ReachingCallContent(user, granted)): MembersToo<ReachingCallContent<section::Calls>>,
    Path(id): Path<String>,
) -> ApiResult<Json<StoredTranscript>> {
    Ok(Json(
        transcripts::get(&state.database, &granted.viewer(&user), &id).await?,
    ))
}

/// The parts a call's audio was recorded in: one entry each, with when it started, how long it plays and
/// what it costs to store.
///
/// [`Acting`], not a carve-out: this is the metadata, which an operator acting as the organisation may
/// read — that a call was recorded, in how many parts, and of what length. The audio behind it is
/// [`recording_audio`], which they may not. The same line voicemail draws between a mailbox's list and
/// its messages.
///
/// An empty list is the ordinary answer: a call is recorded only where its flow had a Record step in it.
///
/// **Why a call has parts at all** is the media engine's doing rather than a product choice: bridging a
/// second party onto an answered caller replaces the engine's session for the call, which closes whatever
/// was recording it, so the recording carries on as a new part. See `siphon_pbx_control::media_intent`.
pub async fn recording(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Recordings>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<Part>>> {
    Ok(Json(
        call_recordings::parts(&state.database, &acting.viewer(), &id).await?,
    ))
}

/// One part's audio, served as the format it was stored in.
///
/// [`ReachingCallContent`]: a recording is what the two parties said to each other, the same category as
/// a voicemail message and a transcript, so an operator acting as the organisation is refused. How many
/// parts there are and how long they play is [`recording`], which they may read.
///
/// A member hears the recording of a call they placed, one their own phone answered, or one that ended in
/// a mailbox they may see. A call their phone only rang while a colleague took it is not found for them,
/// exactly as an unrecorded call is, so the answer does not say that anything was recorded.
pub async fn recording_audio(
    State(state): State<AppState>,
    MembersToo(ReachingCallContent(user, granted)): MembersToo<
        ReachingCallContent<section::Recordings>,
    >,
    Path((id, position)): Path<(String, i32)>,
) -> ApiResult<axum::response::Response> {
    let audio =
        call_recordings::audio(&state.database, &granted.viewer(&user), &id, position).await?;
    Ok((
        [
            (
                axum::http::header::CONTENT_TYPE,
                audio.format.content_type(),
            ),
            (axum::http::header::CACHE_CONTROL, "private, no-store"),
        ],
        audio.bytes,
    )
        .into_response())
}

/// Delete a call's recording, every part of it.
///
/// [`Destroying`]: a recording is named outright among the things an operator acting as the organisation
/// may not throw away, and nobody can undo it for them afterwards.
///
/// Every part goes together. Deleting one part and keeping the rest is not offered: the parts are one
/// recording split by how the media engine works, not separate things an operator chose to keep.
pub async fn delete_recording(
    State(state): State<AppState>,
    MembersToo(Destroying(user, granted)): MembersToo<Destroying<section::Recordings>>,
    Path(id): Path<String>,
) -> ApiResult<axum::http::StatusCode> {
    call_recordings::delete(&state.database, &granted.viewer(&user), &id).await?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}
