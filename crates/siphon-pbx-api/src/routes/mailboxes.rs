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
