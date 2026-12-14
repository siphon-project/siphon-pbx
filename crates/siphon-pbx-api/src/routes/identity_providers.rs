//! Signing in through an organisation's identity provider: the administrator's configuration under
//! `/identity-provider`, and the two public routes a browser takes through the provider,
//! `/session/oidc/start` and `/session/oidc/callback`, with `/session/methods` telling the sign-in page
//! which of them to offer.
//!
//! **The configuration is an administrator's alone** and is not a section anybody can be granted: an identity
//! provider decides who is let in and as what, so a grant over it would be a way to become an administrator.
//! Saving it takes the organisation's own administrator (an operator acting as the organisation is refused,
//! since the record decides where the stored client secret is sent), and so does removing it.
//!
//! **The two browser routes are navigations, not API calls**, so every answer to them is a redirect: a
//! person who lands on a JSON error after coming back from their provider has nowhere to go. Success sets
//! the session cookie and sends the browser to where it asked to be; any refusal sends it to the sign-in
//! page with `?oidc_error=<code>`, and the log carries the reason. The cookie is `SameSite=Strict` as ever:
//! the provider's redirect back is cross-site, so the browser does not send that cookie on it, and nothing
//! here reads one. What links the callback to its start is server-side state (see
//! [`siphon_pbx_core::identity_providers`]).
//!
//! Both routes count against the sign-in throttle like a password sign-in: a start is handed back once it
//! has redirected, and a callback once it has signed somebody in, so what stays counted is what failed.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, LOCATION, SET_COOKIE};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::hostnames;
use siphon_pbx_core::identity_providers::{
    self, Callback, Finished, IdentityProvider, LinkStatus, Settings, SignInMethods, Start,
};
use siphon_pbx_core::sessions::SESSION_LIFETIME;
use siphon_pbx_core::tenants;
use siphon_pbx_core::{TenantId, UserId};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::forwarded_prefix::LinkPrefix;
use crate::routes::operator::organisation_id;
use crate::section;
use crate::session::{
    Acting, ApiJson, CurrentOperator, Destroying, HandlingASecret, SignedIn, session_cookie,
    start_cookie,
};
use crate::site::{RequestHost, TenantSite};
use crate::{ClientAddress, sign_in_throttle};

/// The provider as configured, with where it has to be told to send the browser: one redirect URI for each
/// of the organisation's hostnames.
#[derive(Serialize)]
pub struct View {
    identity_provider: Option<IdentityProvider>,
    redirect_uris: Vec<String>,
}

async fn view(state: &AppState, tenant: &TenantId, prefix: &str) -> ApiResult<View> {
    let redirect_uris = hostnames::list(&state.database, tenant)
        .await?
        .iter()
        .map(|host| identity_providers::redirect_uri(&state.public_address, host, prefix))
        .collect();
    Ok(View {
        identity_provider: identity_providers::get(&state.database, tenant).await?,
        redirect_uris,
    })
}

/// The organisation's identity provider, if it has one. Its client secret is never shown, only whether
/// there is one.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    LinkPrefix(prefix): LinkPrefix,
) -> ApiResult<Json<View>> {
    Ok(Json(view(&state, acting.organisation(), &prefix).await?))
}

/// Save the organisation's identity provider, replacing what it had. The provider's metadata is fetched
/// first, through the operator's policy for where providers may be, and a provider that cannot be used is
/// refused before anything is stored.
pub async fn put(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::AdminOnly>,
    LinkPrefix(prefix): LinkPrefix,
    ApiJson(body): ApiJson<Settings>,
) -> ApiResult<Json<View>> {
    identity_providers::set(
        &state.database,
        &state.identity_providers,
        state.master_key.as_deref(),
        Actor::User(&user),
        &user.tenant_id,
        &body,
        jiff::Timestamp::now(),
    )
    .await?;
    tracing::info!(organisation = %user.tenant_id, user = %user.user_id, "identity provider saved");
    Ok(Json(view(&state, &user.tenant_id, &prefix).await?))
}

/// Remove the organisation's identity provider. People linked to it stay linked, but those without a
/// password have no way in until one is configured again.
pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::AdminOnly>,
) -> ApiResult<StatusCode> {
    identity_providers::remove(
        &state.database,
        &state.identity_providers,
        Actor::User(&user),
        &user.tenant_id,
    )
    .await?;
    tracing::info!(organisation = %user.tenant_id, user = %user.user_id, "identity provider removed");
    Ok(StatusCode::NO_CONTENT)
}

/// How people may sign in to the organisation whose hostname this is. Needs no session: the sign-in page
/// reads it to know what to offer. It says nothing of the provider but that it is offered.
pub async fn methods(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
) -> ApiResult<Response> {
    let methods = identity_providers::sign_in_methods(&state.database, &tenant).await?;
    Ok(not_cached((StatusCode::OK, Json(methods))).into_response())
}

/// What the operator's console needs to know to offer the way back: which ways in an organisation allows.
/// The same three flags its own sign-in page reads, and nothing of the provider.
pub async fn operator_methods(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<SignInMethods>> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    Ok(Json(
        identity_providers::sign_in_methods(&state.database, &tenant).await?,
    ))
}

/// What allowing every way in again did.
#[derive(Serialize)]
pub struct Reset {
    /// False when the organisation did not allow its identity provider only, so there was nothing to undo.
    changed: bool,
}

/// The way back for an organisation that allows its identity provider only while the provider is down:
/// allow every way in again. This changes that one setting and nothing else (the client secret and the
/// group mappings are not read), and only from the provider-only setting, so it can never turn the
/// provider on. Recorded in the organisation's own audit log as the operator. 404 for an organisation
/// without a provider.
pub async fn operator_reset_methods(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Reset>> {
    let tenant = organisation_id(&id)?;
    let changed = identity_providers::allow_every_way_in(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
    )
    .await?;
    tracing::warn!(organisation = %tenant, operator = %operator.operator_id, changed, "an organisation's sign-in methods were reset to all from the operator console");
    Ok(Json(Reset { changed }))
}

/// Refuse a password sign-in, or a password change, when the organisation has passwords switched off. 403
/// rather than 401: whoever asks is not signed out by it.
pub(crate) async fn require_password(state: &AppState, tenant: &TenantId) -> ApiResult<()> {
    let SignInMethods { password, .. } =
        identity_providers::sign_in_methods(&state.database, tenant).await?;
    allowed(password, identity_providers::password_refusal_message())
}

/// Refuse a passkey sign-in when the organisation has passkeys switched off.
pub(crate) async fn require_passkey(state: &AppState, tenant: &TenantId) -> ApiResult<()> {
    let SignInMethods { passkey, .. } =
        identity_providers::sign_in_methods(&state.database, tenant).await?;
    allowed(passkey, identity_providers::passkey_refusal_message())
}

fn allowed(on: bool, message: &'static str) -> ApiResult<()> {
    if on {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "sign_in_method_not_allowed",
            message,
        ))
    }
}

fn not_cached<R: IntoResponse>(response: R) -> impl IntoResponse {
    (
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        response,
    )
}

/// A redirect the browser follows with a GET, never cached.
fn redirect(location: &str) -> ApiResult<Response> {
    let location = HeaderValue::from_str(location).map_err(|_| {
        ApiError::new(
            StatusCode::BAD_GATEWAY,
            "oidc_unavailable",
            "the identity provider's address cannot be used as a redirect",
        )
    })?;
    Ok((
        StatusCode::FOUND,
        [
            (LOCATION, location),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
    )
        .into_response())
}

/// The sign-in page, told why somebody was sent back to it.
fn sign_in_page_with(code: &str) -> ApiResult<Response> {
    redirect(&format!("/?oidc_error={code}"))
}

#[derive(Deserialize)]
pub struct StartQuery {
    /// Where to go once signed in: a path on this site, and nothing else is believed.
    r#return: Option<String>,
}

/// Send the browser to the organisation's identity provider.
pub async fn start(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    RequestHost(host): RequestHost,
    LinkPrefix(prefix): LinkPrefix,
    client: ClientAddress,
    Query(query): Query<StartQuery>,
) -> ApiResult<Response> {
    let admitted = sign_in_throttle::admit(&state, client, "organisation")?;
    let started = identity_providers::start(
        &state.database,
        &state.identity_providers,
        state.master_key.as_deref(),
        &state.public_address,
        &tenant,
        &host,
        &prefix,
        query.r#return.as_deref().unwrap_or("/"),
        jiff::Timestamp::now(),
    )
    .await;
    // A start is no failed guess whatever came of it: the table is capped on its own account.
    state.sign_in_throttle.hand_back(admitted);
    match started? {
        Start::Redirect(url) => redirect(&url),
        Start::NotAvailable => sign_in_page_with("oidc_not_allowed"),
        Start::TooMany => sign_in_page_with("oidc_busy"),
        Start::Unavailable => sign_in_page_with("oidc_unavailable"),
    }
}

/// What the provider's redirect carries in its query.
#[derive(Deserialize)]
pub struct CallbackQuery {
    state: Option<String>,
    code: Option<String>,
    error: Option<String>,
}

/// Where the provider sends the browser back to: finish the sign-in on the hostname it started on, set the
/// session cookie, and send the browser on.
pub async fn callback(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    RequestHost(host): RequestHost,
    client: ClientAddress,
    Query(query): Query<CallbackQuery>,
) -> ApiResult<Response> {
    let admitted = sign_in_throttle::admit(&state, client, "organisation")?;
    let Some(callback_state) = query.state.filter(|state| !state.is_empty()) else {
        state.metrics.sign_in(false);
        tracing::info!(organisation = %tenant, "an identity provider callback carried no state");
        return sign_in_page_with("oidc_expired");
    };
    let callback_state_for_link = callback_state.clone();
    let finished = identity_providers::finish(
        &state.database,
        &state.identity_providers,
        state.master_key.as_deref(),
        &state.public_address,
        &tenant,
        &host,
        &Callback {
            state: callback_state,
            code: query.code,
            error: query.error,
        },
        jiff::Timestamp::now(),
    )
    .await?;
    match finished {
        Finished::Done {
            session,
            return_path,
        } => {
            state.sign_in_throttle.hand_back(admitted);
            state.metrics.sign_in(true);
            let cookie = start_cookie(
                session_cookie(state.secure_cookies),
                &session.token,
                SESSION_LIFETIME,
                state.secure_cookies,
            )?;
            let mut response = redirect(&return_path)?;
            response.headers_mut().append(SET_COOKIE, cookie);
            Ok(response)
        }
        Finished::Refused(refusal) => {
            state.metrics.sign_in(false);
            sign_in_page_with(refusal.code())
        }
        // A link is no sign-in: the person is already signed in, and the answer is not theirs to finish
        // from here, because the cookie did not come with the provider's redirect.
        Finished::LinkReady { return_path } => {
            state.sign_in_throttle.hand_back(admitted);
            // A state is base64url, so it needs no encoding in a query.
            same_site_hop(&format!("{return_path}?link={callback_state_for_link}"))
        }
        Finished::LinkRefused(refusal) => same_site_hop(&format!(
            "{}?link_error={}",
            identity_providers::LINK_RETURN_PATH,
            refusal.code()
        )),
    }
}

/// A page that sends the browser on from our own site. The provider's redirect is a cross-site navigation, and
/// a `SameSite=Strict` cookie is withheld from every request of a navigation that began cross-site,
/// redirects included, so a 302 would arrive at the console signed out. A document of ours that navigates
/// on its own is a same-site initiator, and the next request carries the cookie. `location` is a path of this
/// site made of what the server wrote (a state is base64url, a code is one of ours), never the provider's text.
fn same_site_hop(location: &str) -> ApiResult<Response> {
    let escaped: String = location
        .chars()
        .filter(|character| character.is_ascii_alphanumeric() || "/?=&-_.%".contains(*character))
        .collect();
    let page = format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Continue</title>\
         <meta http-equiv=\"refresh\" content=\"0;url={escaped}\"></head>\
         <body><p><a href=\"{escaped}\">Continue</a></p></body></html>"
    );
    Ok((
        StatusCode::OK,
        [
            (
                CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            ),
            (CACHE_CONTROL, HeaderValue::from_static("no-store")),
        ],
        page,
    )
        .into_response())
}

/// Whether the signed-in person is linked to the organisation's identity provider, whether a link can be
/// made, and whether unlinking would leave them a way in.
pub async fn link_status(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> ApiResult<Json<LinkStatus>> {
    Ok(Json(
        identity_providers::link_status(&state.database, &user.tenant_id, &user.user_id).await?,
    ))
}

/// Start linking the signed-in person to the identity provider: a navigation, answered with a redirect to the
/// provider like a sign-in. The ceremony is bound to this user.
pub async fn link_start(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    RequestHost(host): RequestHost,
    LinkPrefix(prefix): LinkPrefix,
) -> ApiResult<Response> {
    let started = identity_providers::start_link(
        &state.database,
        &state.identity_providers,
        state.master_key.as_deref(),
        &state.public_address,
        &host,
        &prefix,
        &user,
        jiff::Timestamp::now(),
    )
    .await?;
    let back = |code: &str| {
        redirect(&format!(
            "{}?link_error={code}",
            identity_providers::LINK_RETURN_PATH
        ))
    };
    match started {
        Start::Redirect(url) => redirect(&url),
        Start::NotAvailable => back("oidc_not_allowed"),
        Start::TooMany => back("oidc_busy"),
        Start::Unavailable => back("oidc_unavailable"),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkBody {
    state: String,
}

/// Complete the link the signed-in person started: only the user who started it can.
pub async fn link_complete(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    ApiJson(body): ApiJson<LinkBody>,
) -> ApiResult<Json<LinkStatus>> {
    identity_providers::complete_link(&state.database, &user, &body.state, jiff::Timestamp::now())
        .await?;
    tracing::info!(organisation = %user.tenant_id, user = %user.user_id, "linked to the identity provider");
    Ok(Json(
        identity_providers::link_status(&state.database, &user.tenant_id, &user.user_id).await?,
    ))
}

/// Unlink the signed-in person from the identity provider.
pub async fn unlink_own(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
) -> ApiResult<Json<LinkStatus>> {
    identity_providers::unlink(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &user.user_id,
    )
    .await?;
    tracing::info!(organisation = %user.tenant_id, user = %user.user_id, "unlinked from the identity provider");
    Ok(Json(
        identity_providers::link_status(&state.database, &user.tenant_id, &user.user_id).await?,
    ))
}

/// Unlink somebody from the identity provider, as an administrator.
pub async fn unlink_user(
    State(state): State<AppState>,
    acting: Acting<section::AdminOnly>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    identity_providers::unlink(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &UserId::new(id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
