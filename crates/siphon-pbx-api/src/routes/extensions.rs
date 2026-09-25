//! `/extensions`, and the SIP credentials their phones register with.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::extensions::{self, Extension, ExtensionUpdate, NewExtension};
use siphon_pbx_core::mailboxes::{self, Mailbox};
use siphon_pbx_core::registrations::{self, ExtensionRegistration};
use siphon_pbx_core::sip_credentials::{self, CredentialState};
use siphon_pbx_flow::ids::ExtensionId;

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentUser};

pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<Extension>>> {
    Ok(Json(
        extensions::list(&state.database, &user.tenant_id).await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<NewExtension>,
) -> ApiResult<(StatusCode, Json<Extension>)> {
    let created =
        extensions::create(&state.database, Actor::User(&user), &user.tenant_id, &body).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

pub async fn update(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<ExtensionUpdate>,
) -> ApiResult<Json<Extension>> {
    let number = ExtensionId::from(number);
    Ok(Json(
        extensions::update(
            &state.database,
            Actor::User(&user),
            &user.tenant_id,
            &number,
            &body,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(number): Path<String>,
) -> ApiResult<StatusCode> {
    extensions::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &ExtensionId::from(number),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Give the extension the mailbox of its own back, after an administrator took it away. An extension
/// is created with one, so this is the way back rather than the way in; taking it away is deleting the
/// mailbox, messages and all.
pub async fn create_mailbox(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(number): Path<String>,
) -> ApiResult<(StatusCode, Json<Mailbox>)> {
    let mailbox = mailboxes::create_for_extension(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &ExtensionId::from(number),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(mailbox)))
}

/// Which extensions have a credential, and whether it still matches the organisation's SIP domain.
/// Never a password.
pub async fn credentials(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<CredentialState>>> {
    Ok(Json(
        sip_credentials::list(&state.database, &user.tenant_id).await?,
    ))
}

/// Which extensions' phones are registered right now, with their live contacts. The Extensions page
/// polls this to show registration state; an extension not in the answer is offline.
pub async fn registrations(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Vec<ExtensionRegistration>>> {
    Ok(Json(
        registrations::list_extensions(&state.database, &user.tenant_id).await?,
    ))
}

/// A new password for the extension's phone, replacing the one it had. It is in this answer and
/// nowhere else, so the answer must not be cached.
pub async fn issue_credential(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(number): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let issued = sip_credentials::issue(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &ExtensionId::from(number),
    )
    .await?;
    tracing::info!(organisation = %user.tenant_id, extension = %issued.username, "SIP credential issued");
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(issued),
    ))
}

/// Take the extension's credential away: its phone can no longer register.
pub async fn revoke_credential(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Path(number): Path<String>,
) -> ApiResult<StatusCode> {
    let number = ExtensionId::from(number);
    sip_credentials::revoke(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &number,
    )
    .await?;
    tracing::info!(organisation = %user.tenant_id, extension = %number, "SIP credential revoked");
    Ok(StatusCode::NO_CONTENT)
}
