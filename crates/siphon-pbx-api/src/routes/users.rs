//! `/users`: an organisation's people, their roles, and the one-time links that add somebody; and
//! `/join`, where somebody opens such a link.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::invite_email::{self, Emailed, Invited};
use siphon_pbx_core::second_factor_policy::SignedInWith;
use siphon_pbx_core::users::{self, Joining, People, Role, User, UserInviteDetails};
use siphon_pbx_core::{Error, UserId, hostnames, sessions};
use siphon_pbx_flow::ids::LanguageTag;

use crate::AppState;
use crate::error::ApiResult;
use crate::forwarded_prefix::LinkPrefix;
use crate::routes::system::signed_in;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying, HandlingASecret};
use crate::site::TenantSite;

/// Everybody in the organisation, with the extensions each holds, and the invites nobody has used yet.
pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
) -> ApiResult<Json<People>> {
    Ok(Json(
        users::list(&state.database, acting.organisation()).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteRequest {
    email: String,
    role: Role,
}

/// An invite just made, with the link that is shown this once, and what became of emailing it.
#[derive(Serialize)]
pub struct Invitation {
    id: String,
    email: String,
    role: Role,
    expires_at: jiff::Timestamp,
    link: String,
    /// `emailed`, and `email_error` when the mail server did not take it.
    #[serde(flatten)]
    emailed: Emailed,
}

/// Invite somebody to join the organisation as an administrator or a member. The link opens the join
/// page on the organisation's first hostname and carries a token that is not kept, so this is the only
/// time it is shown, and the answer must not be cached.
///
/// The link is also emailed to the invited address, through the organisation's mail server or the instance
/// default. The invite is made first: with no server, or one that refuses or does not answer, the answer
/// is still the invite and its link, and says which of those happened.
///
/// [`HandlingASecret`]: the link is a way in that goes on working after any operator session ends, so an
/// operator acting as the organisation is refused, as for any other credential.
pub async fn invite(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::AdminOnly>,
    LinkPrefix(prefix): LinkPrefix,
    ApiJson(body): ApiJson<InviteRequest>,
) -> ApiResult<impl IntoResponse> {
    let tenant = &user.tenant_id;
    let hostname = hostnames::list(&state.database, tenant)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| {
            Error::Conflict("the organisation has no hostname to open the link on".to_owned())
        })?;
    let issued = users::invite(
        &state.database,
        Actor::User(&user),
        tenant,
        &body.email,
        body.role,
    )
    .await?;
    tracing::info!(organisation = %tenant, user = %user.user_id, role = issued.role.as_str(), "user invite issued");
    let link = state
        .public_address
        .link(&hostname, &format!("{prefix}/join?invite={}", issued.token));
    let emailed = invite_email::send(
        &state.database,
        state.master_key.as_deref(),
        &invite_email::Invitation {
            to: &issued.email,
            invited_by: &user.name,
            invited: Invited::Join {
                organisation: tenant,
                role: issued.role,
            },
            link: &link,
            expires_at: issued.expires_at,
        },
        state.invite_email_deadline,
    )
    .await;
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(Invitation {
            id: issued.id,
            email: issued.email,
            role: issued.role,
            expires_at: issued.expires_at,
            link,
            emailed,
        }),
    ))
}

/// Withdraw an invite nobody has used yet: its link stops working. [`HandlingASecret`], as issuing it is.
pub async fn withdraw_invite(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::AdminOnly>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    users::withdraw_invite(&state.database, Actor::User(&user), &user.tenant_id, &id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoleBody {
    role: Role,
}

/// Make a user an administrator or a member. The organisation's last administrator stays one.
pub async fn set_role(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<RoleBody>,
) -> ApiResult<Json<User>> {
    let changed = users::set_role(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &UserId::new(id),
        body.role,
    )
    .await?;
    tracing::info!(organisation = %acting.organisation(), user = %changed.id, role = changed.role.as_str(), "role changed");
    Ok(Json(changed))
}

/// Remove a user from the organisation: their sessions end at once, and the extensions they held stay,
/// held by nobody. Nobody removes themselves, and the last administrator stays.
pub async fn remove(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::AdminOnly>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let removed = UserId::new(id);
    users::remove(&state.database, &user, &user.tenant_id, &removed).await?;
    tracing::info!(organisation = %user.tenant_id, user = %user.user_id, %removed, "user removed");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinInviteBody {
    invite: String,
}

/// What an invite to join the organisation says, for the join page. No session is needed; the token
/// travels in the body rather than the URL, so it stays out of access logs.
pub async fn join_invite(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    ApiJson(body): ApiJson<JoinInviteBody>,
) -> ApiResult<Json<UserInviteDetails>> {
    Ok(Json(
        users::peek_invite(&state.database, &tenant, body.invite.trim()).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinBody {
    invite: String,
    name: String,
    password: String,
}

/// Accept an invite to join the organisation: create the account with the invite's address and role,
/// and sign the new user in.
pub async fn join(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    ApiJson(body): ApiJson<JoinBody>,
) -> ApiResult<impl IntoResponse> {
    let joining = Joining {
        name: body.name,
        password: body.password,
    };
    let user = users::accept_invite(&state.database, &tenant, body.invite.trim(), &joining).await?;
    tracing::info!(organisation = %tenant, %user, "a user joined through an invite");
    let session = sessions::start(&state.database, &user, SignedInWith::Invite).await?;
    Ok((
        StatusCode::CREATED,
        signed_in(&state, &tenant, &session.token).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NameBody {
    pub name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpokenLanguageBody {
    /// A BCP 47 tag such as `en`, `zh-Hant`, `en-GB` or `es-419`, or null to clear it.
    pub spoken_language: Option<LanguageTag>,
}

/// Set, or clear with a null, the language somebody speaks on a call. Not the language the console speaks to
/// them. An administrator's, for any user of the organisation; each user sets their own at
/// `/session/spoken-language`.
pub async fn set_spoken_language(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<SpokenLanguageBody>,
) -> ApiResult<Json<User>> {
    let changed = users::set_spoken_language(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &UserId::new(id),
        body.spoken_language.as_ref(),
    )
    .await?;
    tracing::info!(organisation = %acting.organisation(), user = %changed.id, "spoken language set");
    Ok(Json(changed))
}

/// Change somebody's display name. Trimmed, not empty, at most 80 characters.
pub async fn rename(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<NameBody>,
) -> ApiResult<Json<User>> {
    let renamed = users::rename(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &UserId::new(id),
        &body.name,
    )
    .await?;
    tracing::info!(organisation = %acting.organisation(), user = %renamed.id, "user renamed");
    Ok(Json(renamed))
}
