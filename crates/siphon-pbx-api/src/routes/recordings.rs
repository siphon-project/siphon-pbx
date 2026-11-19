//! `/recordings`: an organisation's recordings across calls, one by id, and its audio.
//!
//! **Two ways in.** The console reaches these with a session, on the same terms as a call's own recording
//! routes: an administrator reads everything, a member the recordings of calls whose content is theirs,
//! and an operator acting as the organisation reads the list and the metadata but is refused the audio
//! ([`ReachingCallContent`]). A program that takes recordings off the PBX reaches them with one of the
//! organisation's API tokens carrying `recordings:read`, and reads every recording of the organisation:
//! the token is the organisation's own credential, issued by its administrator for that purpose.
//!
//! **A request presenting `Authorization` is decided by it alone**, never by a session cookie beside it,
//! as an operator token is: the token must be the organisation's, unexpired and carry the scope. A token
//! request carrying an `Origin` is refused, as every token route here refuses one, so a page in a browser
//! cannot use a token it was handed.

use std::time::Instant;

use axum::Json;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::api_tokens::{self, Scope};
use siphon_pbx_core::call_recordings::{self, Cursor, Filter, Page, Recording, Source};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, MembersToo, ReachingCallContent};
use crate::site::TenantSite;

/// How many recordings a page holds when the request does not say.
const DEFAULT_LIMIT: i64 = 50;

/// The organisation's token on this request, as the viewer it reads through, when the request presents
/// one; `None` when it presents no `Authorization` at all, which leaves it to the session.
async fn by_token(parts: &mut Parts, state: &AppState) -> Result<Option<Viewer>, ApiError> {
    if !parts.headers.contains_key(header::AUTHORIZATION) {
        return Ok(None);
    }
    if parts.headers.contains_key(header::ORIGIN) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "forbidden",
            "an API token is for programs, not for pages in a browser",
        ));
    }
    let unauthorized = || {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "that is not an API token of this organisation, or it has expired",
        )
    };
    let presented = crate::operator_access::bearer(&parts.headers)
        .ok_or_else(unauthorized)?
        .to_owned();
    let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
    let grant = api_tokens::authenticate(&state.database, &tenant, &presented)
        .await?
        .ok_or_else(unauthorized)?;
    if !grant.scopes.contains(&Scope::RecordingsRead) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "insufficient_scope",
            "this token may not read recordings: it needs the recordings:read scope",
        ));
    }
    if let Err(wait) = state.token_limits.admit(&grant.id, Instant::now()) {
        tracing::info!(organisation = %tenant, token = %grant.id, "an API token went past its request limit");
        return Err(ApiError::too_many(
            "rate_limited",
            "this token has sent too many requests; wait and try again",
            wait,
        ));
    }
    Ok(Some(Viewer::Everything(tenant)))
}

/// Whoever may read the organisation's recordings' metadata: a session as [`Acting`] (members too, an
/// operator acting as the organisation too), or a token with `recordings:read`.
pub struct ReadingRecordings(pub Viewer);

impl FromRequestParts<AppState> for ReadingRecordings {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(viewer) = by_token(parts, state).await? {
            return Ok(Self(viewer));
        }
        let MembersToo(acting) =
            MembersToo::<Acting<section::Recordings>>::from_request_parts(parts, state).await?;
        Ok(Self(acting.viewer()))
    }
}

/// Whoever may hear a recording: a session as [`ReachingCallContent`] (members too, an operator acting as
/// the organisation refused), or a token with `recordings:read`.
pub struct HearingRecordings(pub Viewer);

impl FromRequestParts<AppState> for HearingRecordings {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(viewer) = by_token(parts, state).await? {
            return Ok(Self(viewer));
        }
        let MembersToo(ReachingCallContent(user, granted)) =
            MembersToo::<ReachingCallContent<section::Recordings>>::from_request_parts(
                parts, state,
            )
            .await?;
        Ok(Self(granted.viewer(&user)))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecordingsQuery {
    /// RFC 3339: recordings that started at or after this.
    #[serde(default)]
    from: Option<String>,
    /// RFC 3339: recordings that started before this.
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    source: Option<String>,
    /// The `next` of the page before.
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
}

fn instant(name: &str, text: Option<&str>) -> Result<Option<jiff::Timestamp>, ApiError> {
    text.map(|text| {
        text.parse::<jiff::Timestamp>().map_err(|_| {
            ApiError::invalid(format!(
                "{name} is a time with its offset, such as 2026-10-24T09:00:00Z"
            ))
        })
    })
    .transpose()
}

/// The organisation's recordings, newest first, a page at a time. Each carries its call's facts.
pub async fn list(
    State(state): State<AppState>,
    ReadingRecordings(viewer): ReadingRecordings,
    Query(query): Query<RecordingsQuery>,
) -> ApiResult<Json<Page>> {
    let source = match query.source.as_deref() {
        None => None,
        Some("own") => Some(Source::Own),
        Some("siprec") => Some(Source::Siprec),
        Some(_) => return Err(ApiError::invalid("source is own or siprec")),
    };
    let filter = Filter {
        from: instant("from", query.from.as_deref())?,
        to: instant("to", query.to.as_deref())?,
        source,
    };
    let cursor = query.cursor.as_deref().map(Cursor::decode).transpose()?;
    Ok(Json(
        call_recordings::list(
            &state.database,
            &viewer,
            &filter,
            cursor.as_ref(),
            query.limit.unwrap_or(DEFAULT_LIMIT),
        )
        .await?,
    ))
}

/// One recording and its call. Metadata, which an operator acting as the organisation may read.
pub async fn get(
    State(state): State<AppState>,
    ReadingRecordings(viewer): ReadingRecordings,
    Path(id): Path<String>,
) -> ApiResult<Json<Recording>> {
    Ok(Json(
        call_recordings::get(&state.database, &viewer, &id).await?,
    ))
}

/// A recording's audio, with the content type of its format. Refused to an operator acting as the
/// organisation, as a call's own recording audio is.
pub async fn audio(
    State(state): State<AppState>,
    HearingRecordings(viewer): HearingRecordings,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let audio = call_recordings::file(&state.database, &viewer, &id).await?;
    Ok((
        [
            (header::CONTENT_TYPE, audio.format.content_type()),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        audio.bytes,
    )
        .into_response())
}
