//! `/mailboxes`

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::mailboxes::{self, Mailbox, MailboxSettings};
use siphon_pbx_flow::ids::MailboxId;

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentUser};
use axum::response::IntoResponse;
use siphon_pbx_core::voicemail;

pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Mailbox>>> {
    Ok(Json(
        mailboxes::list(&state.database, &user.tenant_id).await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<MailboxSettings>,
) -> ApiResult<(StatusCode, Json<Mailbox>)> {
    let created =
        mailboxes::create(&state.database, Actor::User(&user), &user.tenant_id, &body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn update(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<MailboxSettings>,
) -> ApiResult<Json<Mailbox>> {
    Ok(Json(
        mailboxes::update(
            &state.database,
            Actor::User(&user),
            &user.tenant_id,
            &MailboxId::from(id),
            &body,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    mailboxes::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &MailboxId::from(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn messages(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<voicemail::Message>>> {
    Ok(Json(
        voicemail::list(&state.database, &user.tenant_id, &MailboxId::from(id)).await?,
    ))
}

pub async fn message_audio(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path((mailbox, message)): Path<(String, String)>,
) -> ApiResult<axum::response::Response> {
    let audio = voicemail::audio(
        &state.database,
        state.sip_notifier.as_deref(),
        &user.tenant_id,
        &MailboxId::from(mailbox),
        &message,
    )
    .await?;
    Ok((
        [
            (axum::http::header::CONTENT_TYPE, "audio/wav"),
            (axum::http::header::CACHE_CONTROL, "private, no-store"),
        ],
        audio,
    )
        .into_response())
}

pub async fn delete_message(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path((mailbox, message)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    voicemail::delete(
        &state.database,
        state.sip_notifier.as_deref(),
        &user.tenant_id,
        &MailboxId::from(mailbox),
        &message,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
