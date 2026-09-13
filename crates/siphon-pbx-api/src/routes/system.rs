//! Status, setup, signing in and out, the organisation, and the running instances.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::instances::{self, Instance};
use siphon_pbx_core::migrate::latest_version;
use siphon_pbx_core::organisation::{self, Organisation};
use siphon_pbx_core::sessions::{self, SessionUser};
use siphon_pbx_core::setup::{self, Setup};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::session::{ApiJson, CurrentUser, end_cookie, start_cookie, token, with_cookie};

#[derive(Serialize)]
pub struct Status {
    setup_required: bool,
    release: &'static str,
    schema_version: i32,
}

/// Whether setup is still to be done, and what is running. Needs no session.
pub async fn status(State(state): State<AppState>) -> ApiResult<Json<Status>> {
    Ok(Json(Status {
        setup_required: !setup::is_complete(&state.database).await?,
        release: state.release,
        schema_version: latest_version(),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupBody {
    code: String,
    setup: Setup,
}

#[derive(Serialize)]
pub struct Me {
    user: SessionUser,
    organisation: Organisation,
}

/// Complete setup with the one-time code from the log, and sign the new administrator in.
pub async fn setup(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<SetupBody>,
) -> ApiResult<impl IntoResponse> {
    if !state.setup.accepts(body.code.trim()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "setup_code",
            "the setup code is not right; it is printed in the siphon-pbx log",
        ));
    }
    let (_, user) = setup::complete(&state.database, &body.setup).await?;
    state.setup.close();
    tracing::info!("setup completed");
    let session = sessions::start(&state.database, &user).await?;
    let me = me(&state, &session.token).await?;
    let cookie = start_cookie(&session.token, state.secure_cookies)?;
    Ok((StatusCode::CREATED, with_cookie(cookie), Json(me)))
}

async fn me(state: &AppState, token: &str) -> ApiResult<Me> {
    let user = sessions::user(&state.database, token)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    let organisation = organisation::get(&state.database, &user.tenant_id).await?;
    Ok(Me { user, organisation })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignIn {
    email: String,
    password: String,
}

/// Sign in.
pub async fn sign_in(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<SignIn>,
) -> ApiResult<impl IntoResponse> {
    let attempt = sessions::sign_in(&state.database, &body.email, &body.password).await?;
    state.metrics.sign_in(attempt.is_some());
    let session = attempt.ok_or_else(|| {
        ApiError::new(
            StatusCode::UNAUTHORIZED,
            "sign_in",
            "the e-mail address or the password is not right",
        )
    })?;
    let me = me(&state, &session.token).await?;
    let cookie = start_cookie(&session.token, state.secure_cookies)?;
    Ok((with_cookie(cookie), Json(me)))
}

/// Sign out: end the session and clear the cookie.
pub async fn sign_out(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    if let Some(token) = token(&headers) {
        sessions::end(&state.database, &token).await?;
    }
    Ok((
        StatusCode::NO_CONTENT,
        with_cookie(end_cookie(state.secure_cookies)),
    ))
}

/// The signed-in user and their organisation.
pub async fn session(State(state): State<AppState>, headers: HeaderMap) -> ApiResult<Json<Me>> {
    let token = token(&headers).ok_or_else(ApiError::unauthorized)?;
    Ok(Json(me(&state, &token).await?))
}

/// The organisation's settings.
pub async fn organisation(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Organisation>> {
    Ok(Json(
        organisation::get(&state.database, &user.tenant_id).await?,
    ))
}

/// Change the organisation's settings.
pub async fn update_organisation(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<Organisation>,
) -> ApiResult<Json<Organisation>> {
    Ok(Json(
        organisation::update(&state.database, &user.tenant_id, &body).await?,
    ))
}

#[derive(Serialize)]
pub struct System {
    release: &'static str,
    schema_version: i32,
    /// Every siphon-pbx process running against this database. More than one during a rolling
    /// upgrade.
    instances: Vec<Instance>,
    /// Whether the process answering takes live calls, and whether siphon-sip's control plane
    /// answered it last time it asked.
    live_calls: LiveCallsStatus,
}

#[derive(Serialize)]
pub struct LiveCallsStatus {
    configured: bool,
    connected: bool,
}

/// This build, every running instance, and the state of live calls.
pub async fn system(
    State(state): State<AppState>,
    CurrentUser(_): CurrentUser,
) -> ApiResult<Json<System>> {
    let live = state.live_calls.snapshot();
    Ok(Json(System {
        release: state.release,
        schema_version: latest_version(),
        instances: instances::running(&state.database).await?,
        live_calls: LiveCallsStatus {
            configured: live.configured,
            connected: live.connected,
        },
    }))
}
