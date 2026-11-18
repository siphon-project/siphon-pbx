//! `/mailboxes`
//!
//! Reading a mailbox, playing a message and deleting one are the routes an organisation's members reach
//! ([`MembersToo`]): a member sees the mailboxes of the extensions they hold and no other, filtered in the
//! core query through the extractor's [`Viewer`](siphon_pbx_core::access::Viewer). Creating, changing and
//! deleting a mailbox, and saying who shares one, stay an administrator's.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Deserialize;
use siphon_pbx_core::UserId;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::mailboxes::{self, Mailbox, MailboxSettings};
use siphon_pbx_flow::ids::MailboxId;

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying, MembersToo, ReachingCallContent};
use axum::response::IntoResponse;
use siphon_pbx_core::voicemail;

/// The mailboxes the signed-in user may see: every one for an administrator, for a member the mailboxes of
/// the extensions they hold and the shared ones they were given.
pub async fn list(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Mailboxes>>,
) -> ApiResult<Json<Vec<Mailbox>>> {
    Ok(Json(
        mailboxes::list(&state.database, &acting.viewer()).await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::Mailboxes>,
    ApiJson(body): ApiJson<MailboxSettings>,
) -> ApiResult<(StatusCode, Json<Mailbox>)> {
    let created = mailboxes::create(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &body,
    )
    .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn update(
    State(state): State<AppState>,
    acting: Acting<section::Mailboxes>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<MailboxSettings>,
) -> ApiResult<Json<Mailbox>> {
    Ok(Json(
        mailboxes::update(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &MailboxId::from(id),
            &body,
        )
        .await?,
    ))
}

/// Who reads a shared mailbox besides the organisation's administrators.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MailboxMembers {
    members: Vec<UserId>,
}

/// Give a shared mailbox to exactly these users of the organisation, replacing whoever had it before. A
/// mailbox of an extension's own is refused: whoever holds the extension reads it.
///
/// [`Acting`]: who may read a mailbox is configuration, like who holds an extension, so an operator acting
/// as the organisation may change it. Reading the messages is still a member's own, through the carve-out.
pub async fn set_members(
    State(state): State<AppState>,
    acting: Acting<section::Mailboxes>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<MailboxMembers>,
) -> ApiResult<Json<Mailbox>> {
    Ok(Json(
        mailboxes::set_members(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &MailboxId::from(id),
            &body.members,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Mailboxes>,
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

/// What a mailbox holds: one entry per message, with who left it, when and how long it is.
///
/// [`Acting`], not a carve-out: this is the metadata, which an operator acting as the organisation may
/// read. The audio behind it is [`message_audio`], which they may not.
pub async fn messages(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Mailboxes>>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<voicemail::Message>>> {
    Ok(Json(
        voicemail::list(&state.database, &acting.viewer(), &MailboxId::from(id)).await?,
    ))
}

/// A message's audio.
///
/// [`ReachingCallContent`]: recorded human speech is not configuration, so an operator acting as the
/// organisation is refused. There is a second reason beyond privacy: reading a message marks it heard and
/// pushes the mailbox's new state to every phone watching it, so an operator playing one would put the
/// organisation's message-waiting light out.
pub async fn message_audio(
    State(state): State<AppState>,
    MembersToo(ReachingCallContent(user, granted)): MembersToo<
        ReachingCallContent<section::Mailboxes>,
    >,
    Path((mailbox, message)): Path<(String, String)>,
) -> ApiResult<axum::response::Response> {
    let audio = voicemail::audio(
        &state.database,
        state.sip_notifier.as_deref(),
        &granted.viewer(&user),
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

/// Delete a message.
///
/// [`Destroying`]: a recording is named outright among the things an operator acting as the organisation
/// may not throw away, and nobody can undo it for them afterwards.
pub async fn delete_message(
    State(state): State<AppState>,
    MembersToo(Destroying(user, granted)): MembersToo<Destroying<section::Mailboxes>>,
    Path((mailbox, message)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    voicemail::delete(
        &state.database,
        state.sip_notifier.as_deref(),
        &granted.viewer(&user),
        &MailboxId::from(mailbox),
        &message,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
