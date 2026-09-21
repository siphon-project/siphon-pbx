//! Status, setting an organisation up by its invite, signing in and out on its hostname, its
//! settings, and the running instances.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::accounts::{self, PasswordChange, PasswordChanged};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::instances::{self, Instance};
use siphon_pbx_core::invites::{self, InviteDetails};
use siphon_pbx_core::migrate::latest_version;
use siphon_pbx_core::organisation::{self, Organisation};
use siphon_pbx_core::second_factor::SignedIn;
use siphon_pbx_core::sessions::{self, SESSION_LIFETIME, SessionUser};
use siphon_pbx_core::setup::TenantSetup;
use siphon_pbx_core::{FlowId, TenantId, operators};
use siphon_pbx_flow::numbers::NumberPlan;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::routes::second_factor;
use crate::session::{
    ApiJson, CurrentOperator, CurrentUser, end_cookie, session_cookie, start_cookie, token,
    with_cookie,
};
use crate::site::{Site, TenantSite};

/// What the UI needs before anyone signs in: which site it is on and, at the operator address,
/// whether the first operator is still to be created.
#[derive(Serialize)]
#[serde(tag = "site", rename_all = "snake_case")]
pub enum Status {
    Operator {
        setup_required: bool,
        release: &'static str,
        schema_version: i32,
    },
    /// An organisation's hostname. Whether the organisation has an administrator yet is not said:
    /// the invite link is what sets it up.
    Organisation {
        release: &'static str,
        schema_version: i32,
    },
    /// A host siphon-pbx does not serve is told nothing more.
    Unknown,
}

/// Which site this is, and what is running. Needs no session, and is answered on any host.
pub async fn status(State(state): State<AppState>, site: Site) -> ApiResult<Json<Status>> {
    Ok(Json(match site {
        Site::Operator => Status::Operator {
            setup_required: !operators::exist(&state.database).await?,
            release: state.release,
            schema_version: latest_version(),
        },
        Site::Tenant(_) => Status::Organisation {
            release: state.release,
            schema_version: latest_version(),
        },
        Site::Unknown => Status::Unknown,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteBody {
    invite: String,
}

/// What an invite says, for the setup page on the organisation's hostname. The token travels in the
/// body rather than the URL, so it stays out of access logs.
pub async fn invite(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    ApiJson(body): ApiJson<InviteBody>,
) -> ApiResult<Json<InviteDetails>> {
    Ok(Json(
        invites::peek(&state.database, &tenant, body.invite.trim()).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupBody {
    invite: String,
    setup: TenantSetup,
}

#[derive(Serialize)]
pub struct Me {
    user: SessionUser,
    organisation: Organisation,
}

/// Set the organisation up by accepting its invite, and sign its new administrator in.
pub async fn setup(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    ApiJson(body): ApiJson<SetupBody>,
) -> ApiResult<impl IntoResponse> {
    let user = invites::accept(&state.database, &tenant, body.invite.trim(), &body.setup).await?;
    tracing::info!(organisation = %tenant, "an organisation was set up through its invite");
    let session = sessions::start(&state.database, &user).await?;
    let me = me(&state, &tenant, &session.token).await?;
    let cookie = start_cookie(
        session_cookie(state.secure_cookies),
        &session.token,
        SESSION_LIFETIME,
        state.secure_cookies,
    )?;
    Ok((StatusCode::CREATED, with_cookie(cookie), Json(me)))
}

async fn me(state: &AppState, tenant: &TenantId, token: &str) -> ApiResult<Me> {
    let user = sessions::user(&state.database, tenant, token)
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

/// Sign in to the organisation whose hostname this is.
pub async fn sign_in(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    ApiJson(body): ApiJson<SignIn>,
) -> ApiResult<Response> {
    let attempt = sessions::sign_in(
        &state.database,
        &tenant,
        &body.email,
        &body.password,
        jiff::Timestamp::now(),
    )
    .await?;
    match attempt {
        Some(SignedIn::Session(session)) => {
            state.metrics.sign_in(true);
            signed_in(&state, &tenant, &session.token).await
        }
        // Counted as a sign-in once its second step is done or refused.
        Some(SignedIn::SecondFactor(pending)) => Ok(second_factor::asked(pending)),
        None => {
            state.metrics.sign_in(false);
            Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "sign_in",
                "the e-mail address or the password is not right",
            ))
        }
    }
}

/// The response signing a user in: who they are with their organisation, and their session's cookie.
pub(crate) async fn signed_in(
    state: &AppState,
    tenant: &TenantId,
    token: &str,
) -> ApiResult<Response> {
    let me = me(state, tenant, token).await?;
    let cookie = start_cookie(
        session_cookie(state.secure_cookies),
        token,
        SESSION_LIFETIME,
        state.secure_cookies,
    )?;
    Ok((with_cookie(cookie), Json(me)).into_response())
}

/// Sign out: end the session, if it is this organisation's, and clear the cookie.
pub async fn sign_out(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let name = session_cookie(state.secure_cookies);
    if let Some(token) = token(&headers, name) {
        sessions::end(&state.database, &tenant, &token).await?;
    }
    Ok((
        StatusCode::NO_CONTENT,
        with_cookie(end_cookie(name, state.secure_cookies)?),
    ))
}

/// The signed-in user and their organisation.
pub async fn session(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    headers: HeaderMap,
) -> ApiResult<Json<Me>> {
    let token =
        token(&headers, session_cookie(state.secure_cookies)).ok_or_else(ApiError::unauthorized)?;
    Ok(Json(me(&state, &tenant, &token).await?))
}

/// Change the signed-in user's own password. Their other sessions end; the one this request was sent
/// in goes on, so the browser that made the change stays signed in.
pub async fn change_password(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordChange>,
) -> ApiResult<StatusCode> {
    let token =
        token(&headers, session_cookie(state.secure_cookies)).ok_or_else(ApiError::unauthorized)?;
    match accounts::change_password(&state.database, Actor::User(&user), &token, &body).await? {
        PasswordChanged::Changed => {
            tracing::info!(organisation = %user.tenant_id, user = %user.user_id, "password changed, other sessions ended");
            Ok(StatusCode::NO_CONTENT)
        }
        PasswordChanged::WrongCurrentPassword => Err(ApiError::wrong_current_password()),
    }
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
        organisation::update(&state.database, Actor::User(&user), &user.tenant_id, &body).await?,
    ))
}

/// The flow outbound calls run. `flow_id` is null until an administrator has chosen one, and until
/// then the organisation places no outbound calls.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutboundFlowState {
    #[serde(default)]
    pub flow_id: Option<FlowId>,
}

/// Which flow the organisation's outbound calls run.
pub async fn outbound_flow(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<OutboundFlowState>> {
    let flow_id = organisation::outbound_flow(&state.database, &user.tenant_id).await?;
    Ok(Json(OutboundFlowState { flow_id }))
}

/// Choose the flow outbound calls run, or take it away with a null id.
pub async fn set_outbound_flow(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<OutboundFlowState>,
) -> ApiResult<Json<OutboundFlowState>> {
    let flow_id = organisation::set_outbound_flow(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        body.flow_id.as_ref(),
    )
    .await?;
    Ok(Json(OutboundFlowState { flow_id }))
}

/// How the organisation's people dial. `plan` is null until an administrator has said.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiallingPlanState {
    #[serde(default)]
    pub plan: Option<NumberPlan>,
}

/// The organisation's dialling conventions.
pub async fn dialling_plan(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<DiallingPlanState>> {
    let plan = organisation::dialling_plan(&state.database, &user.tenant_id).await?;
    Ok(Json(DiallingPlanState { plan }))
}

/// Set the organisation's dialling conventions, or clear them with a null plan.
pub async fn update_dialling_plan(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    ApiJson(body): ApiJson<DiallingPlanState>,
) -> ApiResult<Json<DiallingPlanState>> {
    let plan = organisation::set_dialling_plan(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        body.plan.as_ref(),
    )
    .await?;
    Ok(Json(DiallingPlanState { plan }))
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

/// What an organisation is told about the system it runs on: this build, and whether it takes live
/// calls. The schema and the running instances are the operator's.
#[derive(Serialize)]
pub struct OrganisationSystem {
    release: &'static str,
    live_calls: LiveCallsStatus,
}

/// This build and the state of live calls.
pub async fn system(
    State(state): State<AppState>,
    CurrentUser(_): CurrentUser,
) -> ApiResult<Json<OrganisationSystem>> {
    Ok(Json(OrganisationSystem {
        release: state.release,
        live_calls: live_calls(&state),
    }))
}

/// This build, every running instance, and the state of live calls, for the operator.
pub async fn operator_system(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<System>> {
    Ok(Json(System {
        release: state.release,
        schema_version: latest_version(),
        instances: instances::running(&state.database).await?,
        live_calls: live_calls(&state),
    }))
}

fn live_calls(state: &AppState) -> LiveCallsStatus {
    let live = state.live_calls.snapshot();
    LiveCallsStatus {
        configured: live.configured,
        connected: live.connected,
    }
}
