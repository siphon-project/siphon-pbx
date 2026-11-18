//! Passkeys: a signed-in account adding, renaming and deleting its own, and signing in with one. The same
//! for an organisation's users on its hostnames and for operators at the operator address.
//!
//! Every ceremony's options and answers are marked not to be cached. A refused passkey answers 403, never
//! 401, like a wrong code: the UI signs out on a 401 anywhere but the sign-in itself. An answer to a
//! ceremony that expired or was already answered says so with its own code, so the page starts another. A
//! ceremony finishes only on the hostname it was started on: an answer sent to another hostname, even one of
//! the same organisation, finds none and is answered the same way.
//!
//! Adding a passkey takes the account's password twice, as deleting one takes it once: with the request for
//! the options, so a wrong one is refused before the browser makes a passkey that could never be stored,
//! and with the passkey itself, when it is stored. A wrong password answers 403 (`password`) and stores
//! nothing. Asking for sign-in options needs no session, so each site lets at most
//! [`SIGN_IN_CEREMONY_LIMIT`] sign-ins wait at once; past that it answers 429 without writing anything, with
//! `Retry-After` set to a ceremony's lifetime, by when every one waiting has expired.
//!
//! A ceremony's relying party ID is an organisation's first hostname on every one of its hostnames, and
//! the operator address for an operator. The origin a browser reports is taken to be the hostname the
//! request was sent to with the scheme and port of `SIPHON_PBX_PUBLIC_URL`, and no other. siphon-pbx
//! cannot see how a browser reached it through a reverse proxy, so every hostname has to be reached the
//! way the public URL says: the same scheme on the same port. A hostname reached another way gets passkeys
//! that never verify there, never passkeys that verify for another site.
//!
//! The first hostname serves `/.well-known/webauthn`, the related origins document listing the origin of
//! every hostname of its organisation, which a browser fetches before it uses a passkey made for the first
//! hostname on another of them. It is revalidated on every use, since hostnames come and go.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use siphon_pbx_core::PasskeyId;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::hostnames::Hostname;
use siphon_pbx_core::passkeys::{
    self, AssertionCredential, CEREMONY_LIFETIME, Finished, NewPasskey, Passkey, RelyingParty,
    SIGN_IN_CEREMONY_LIMIT, SignInStart,
};
use siphon_pbx_core::second_factor::PasswordChecked;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::routes::second_factor::{PasswordBody, not_cached};
use crate::routes::{identity_providers, operator, system};
use crate::session::{ApiJson, CurrentOperator, SignedIn, operator_cookie, session_cookie, token};
use crate::site::{OperatorSite, RequestHost, TenantSite};

/// A passkey's new name.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameBody {
    name: String,
}

/// The relying party of a ceremony on `host`.
fn relying_party(state: &AppState, host: &Hostname) -> ApiResult<RelyingParty> {
    Ok(RelyingParty::at(&state.public_address, host)?)
}

/// The signed-in user's passkeys, each saying whether it is still usable.
pub async fn list(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> ApiResult<Json<Vec<Passkey>>> {
    Ok(Json(
        passkeys::list(&state.database, &state.public_address, Actor::User(&user)).await?,
    ))
}

/// The signed-in operator's passkeys, each saying whether it is still usable.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<Json<Vec<Passkey>>> {
    Ok(Json(
        passkeys::list(
            &state.database,
            &state.public_address,
            Actor::Operator(&operator),
        )
        .await?,
    ))
}

/// The related origins document on an organisation's first hostname: the origin of every one of its
/// hostnames, as JSON, revalidated on every use. Any other hostname of the organisation has none; the
/// operator address and a host that is no site are not found before this.
pub async fn related_origins(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    RequestHost(host): RequestHost,
) -> ApiResult<Response> {
    match passkeys::related_origins(&state.database, &state.public_address, &tenant, &host).await? {
        Some(document) => Ok((
            [(CACHE_CONTROL, HeaderValue::from_static("no-cache"))],
            Json(document),
        )
            .into_response()),
        None => Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "only the organisation's first hostname has a related origins document",
        )),
    }
}

/// Options for adding a passkey to the signed-in user, on the hostname this is, with their password.
pub async fn start_registration(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    RequestHost(host): RequestHost,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordBody>,
) -> ApiResult<Response> {
    let token =
        token(&headers, session_cookie(state.secure_cookies)).ok_or_else(ApiError::unauthorized)?;
    registration_options(&state, Actor::User(&user), &host, &token, &body.password).await
}

/// Options for adding a passkey to the signed-in operator, with their password.
pub async fn operator_start_registration(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    RequestHost(host): RequestHost,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordBody>,
) -> ApiResult<Response> {
    let token = token(&headers, operator_cookie(state.secure_cookies))
        .ok_or_else(ApiError::unauthorized)?;
    registration_options(
        &state,
        Actor::Operator(&operator),
        &host,
        &token,
        &body.password,
    )
    .await
}

async fn registration_options(
    state: &AppState,
    account: Actor<'_>,
    host: &Hostname,
    token: &str,
    password: &str,
) -> ApiResult<Response> {
    match passkeys::start_registration(
        &state.database,
        &relying_party(state, host)?,
        account,
        token,
        password,
        jiff::Timestamp::now(),
    )
    .await?
    {
        PasswordChecked::Done(options) => Ok(not_cached(Json(options))),
        PasswordChecked::WrongPassword => Err(ApiError::wrong_password()),
    }
}

/// Add the passkey the browser answered the registration options with to the signed-in user, with their
/// password.
pub async fn finish_registration(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    RequestHost(host): RequestHost,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewPasskey>,
) -> ApiResult<Response> {
    let token =
        token(&headers, session_cookie(state.secure_cookies)).ok_or_else(ApiError::unauthorized)?;
    let passkey = add(&state, Actor::User(&user), &host, &token, &body).await?;
    tracing::info!(organisation = %user.tenant_id, user = %user.user_id, passkey = %passkey.id, "passkey added");
    Ok(not_cached((StatusCode::CREATED, Json(passkey))))
}

/// Add the passkey the browser answered with to the signed-in operator, with their password.
pub async fn operator_finish_registration(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    RequestHost(host): RequestHost,
    headers: HeaderMap,
    ApiJson(body): ApiJson<NewPasskey>,
) -> ApiResult<Response> {
    let token = token(&headers, operator_cookie(state.secure_cookies))
        .ok_or_else(ApiError::unauthorized)?;
    let passkey = add(&state, Actor::Operator(&operator), &host, &token, &body).await?;
    tracing::info!(operator = %operator.operator_id, passkey = %passkey.id, "passkey added");
    Ok(not_cached((StatusCode::CREATED, Json(passkey))))
}

async fn add(
    state: &AppState,
    account: Actor<'_>,
    host: &Hostname,
    token: &str,
    body: &NewPasskey,
) -> ApiResult<Passkey> {
    match passkeys::finish_registration(
        &state.database,
        &relying_party(state, host)?,
        account,
        token,
        body,
        jiff::Timestamp::now(),
    )
    .await?
    {
        PasswordChecked::Done(Finished::Done(passkey)) => Ok(passkey),
        PasswordChecked::Done(Finished::Refused(refusal)) => Err(refusal.into()),
        PasswordChecked::WrongPassword => Err(ApiError::wrong_password()),
    }
}

/// The answer to a sign-in start: its options, or 429 while as many sign-ins as the limit allows wait.
fn sign_in_options(start: SignInStart) -> ApiResult<Response> {
    match start {
        SignInStart::Started(options) => Ok(not_cached(Json(options))),
        SignInStart::TooMany => Err(ApiError::too_many_passkey_sign_ins(
            CEREMONY_LIFETIME.as_secs(),
        )),
    }
}

/// Rename one of the signed-in user's passkeys.
pub async fn rename(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<RenameBody>,
) -> ApiResult<Json<Passkey>> {
    Ok(Json(
        passkeys::rename(
            &state.database,
            &state.public_address,
            Actor::User(&user),
            &PasskeyId::new(id),
            &body.name,
        )
        .await?,
    ))
}

/// Rename one of the signed-in operator's passkeys.
pub async fn operator_rename(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<RenameBody>,
) -> ApiResult<Json<Passkey>> {
    Ok(Json(
        passkeys::rename(
            &state.database,
            &state.public_address,
            Actor::Operator(&operator),
            &PasskeyId::new(id),
            &body.name,
        )
        .await?,
    ))
}

/// Delete one of the signed-in user's passkeys, with their password.
pub async fn delete(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    headers: HeaderMap,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<PasswordBody>,
) -> ApiResult<StatusCode> {
    let token =
        token(&headers, session_cookie(state.secure_cookies)).ok_or_else(ApiError::unauthorized)?;
    remove(&state, Actor::User(&user), &token, id, &body.password).await?;
    tracing::info!(organisation = %user.tenant_id, user = %user.user_id, "passkey deleted");
    Ok(StatusCode::NO_CONTENT)
}

/// Delete one of the signed-in operator's passkeys, with their password.
pub async fn operator_delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    headers: HeaderMap,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<PasswordBody>,
) -> ApiResult<StatusCode> {
    let token = token(&headers, operator_cookie(state.secure_cookies))
        .ok_or_else(ApiError::unauthorized)?;
    remove(
        &state,
        Actor::Operator(&operator),
        &token,
        id,
        &body.password,
    )
    .await?;
    tracing::info!(operator = %operator.operator_id, "passkey deleted");
    Ok(StatusCode::NO_CONTENT)
}

async fn remove(
    state: &AppState,
    account: Actor<'_>,
    token: &str,
    id: String,
    password: &str,
) -> ApiResult<()> {
    match passkeys::delete(
        &state.database,
        account,
        token,
        &PasskeyId::new(id),
        password,
    )
    .await?
    {
        PasswordChecked::Done(()) => Ok(()),
        PasswordChecked::WrongPassword => Err(ApiError::wrong_password()),
    }
}

/// Options for signing in with a passkey to the organisation whose hostname this is. Needs no session, so
/// at most [`SIGN_IN_CEREMONY_LIMIT`] wait on the organisation at once.
pub async fn start_sign_in(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    RequestHost(host): RequestHost,
) -> ApiResult<Response> {
    identity_providers::require_password_and_passkey(&state, &tenant).await?;
    let start = passkeys::start_user_sign_in(
        &state.database,
        &tenant,
        &relying_party(&state, &host)?,
        SIGN_IN_CEREMONY_LIMIT,
        jiff::Timestamp::now(),
    )
    .await?;
    if matches!(start, SignInStart::TooMany) {
        tracing::warn!(organisation = %tenant, "a passkey sign-in was refused: as many sign-ins as the limit allows already wait");
    }
    sign_in_options(start)
}

/// Options for an operator's sign-in with a passkey. Needs no session, so at most
/// [`SIGN_IN_CEREMONY_LIMIT`] wait at the operator address at once.
pub async fn operator_start_sign_in(
    State(state): State<AppState>,
    _site: OperatorSite,
    RequestHost(host): RequestHost,
) -> ApiResult<Response> {
    let start = passkeys::start_operator_sign_in(
        &state.database,
        &relying_party(&state, &host)?,
        SIGN_IN_CEREMONY_LIMIT,
        jiff::Timestamp::now(),
    )
    .await?;
    if matches!(start, SignInStart::TooMany) {
        tracing::warn!(
            "an operator's passkey sign-in was refused: as many sign-ins as the limit allows already wait"
        );
    }
    sign_in_options(start)
}

/// Sign in to the organisation whose hostname this is with the passkey the browser answered with: a
/// session, answered like a sign-in with a password.
pub async fn sign_in(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    RequestHost(host): RequestHost,
    ApiJson(credential): ApiJson<AssertionCredential>,
) -> ApiResult<Response> {
    identity_providers::require_password_and_passkey(&state, &tenant).await?;
    let finished = passkeys::finish_user_sign_in(
        &state.database,
        &tenant,
        &relying_party(&state, &host)?,
        &credential,
        jiff::Timestamp::now(),
    )
    .await?;
    match finished {
        Finished::Done(session) => {
            state.metrics.sign_in(true);
            Ok(not_cached(
                system::signed_in(&state, &tenant, &session.token).await?,
            ))
        }
        Finished::Refused(refusal) => {
            state.metrics.sign_in(false);
            Err(refusal.into())
        }
    }
}

/// Sign an operator in with the passkey the browser answered with.
pub async fn operator_sign_in(
    State(state): State<AppState>,
    _site: OperatorSite,
    RequestHost(host): RequestHost,
    ApiJson(credential): ApiJson<AssertionCredential>,
) -> ApiResult<Response> {
    let finished = passkeys::finish_operator_sign_in(
        &state.database,
        &relying_party(&state, &host)?,
        &credential,
        jiff::Timestamp::now(),
    )
    .await?;
    match finished {
        Finished::Done(session) => {
            state.metrics.sign_in(true);
            Ok(not_cached(
                operator::signed_in(&state, &session.token, StatusCode::OK).await?,
            ))
        }
        Finished::Refused(refusal) => {
            state.metrics.sign_in(false);
            Err(refusal.into())
        }
    }
}
