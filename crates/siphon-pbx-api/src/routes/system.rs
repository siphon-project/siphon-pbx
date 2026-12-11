//! Status, setting an organisation up by its invite, signing in and out on its hostname, its
//! settings, and the running instances.

use axum::Json;
use axum::extract::State;
use axum::http::header::SET_COOKIE;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::accounts::{self, PasswordChange, PasswordChanged};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::branding::{self, PublicBrand};
use siphon_pbx_core::instances::{self, Instance};
use siphon_pbx_core::invites::{self, InviteDetails};
use siphon_pbx_core::locale::{self, Locale};
use siphon_pbx_core::migrate::latest_version;
use siphon_pbx_core::organisation::{self, Organisation};
use siphon_pbx_core::permissions::{self, Section, Sections};
use siphon_pbx_core::second_factor::SignedIn as SignInAttempt;
use siphon_pbx_core::second_factor_policy::{
    SecondFactorReport, SecondFactorStanding, SignedInWith,
};
use siphon_pbx_core::sessions::{self, SESSION_LIFETIME, SessionUser};
use siphon_pbx_core::setup::TenantSetup;
use siphon_pbx_core::users::{self, Role};
use siphon_pbx_core::views::{self, VIEW_SESSION_LIFETIME};
use siphon_pbx_core::{Error, FlowId, TenantId, operators};
use siphon_pbx_flow::countries::{COUNTRIES, Country};
use siphon_pbx_flow::ids::{ExtensionId, LanguageTag};
use siphon_pbx_flow::numbers::NumberPlan;

use crate::error::{ApiError, ApiResult};
use crate::routes::{identity_providers, second_factor};
use crate::section;
use crate::session::{
    Acting, ApiJson, ByTrustedProxy, CurrentOperator, SignedIn, end_cookie, session_cookie,
    start_cookie, token, view_cookie, with_cookie,
};
use crate::site::{AccessRefused, Site, TenantSite};
use crate::{AppState, ClientAddress, sign_in_throttle};

/// What the UI needs before anyone signs in: which site it is on and, at the operator address,
/// whether the first operator is still to be created.
#[derive(Serialize)]
#[serde(tag = "site", rename_all = "snake_case")]
pub enum Status {
    Operator {
        setup_required: bool,
        release: &'static str,
        schema_version: i32,
        brand: PublicBrand,
        /// The deployment's own country and network rules refuse the address this request came from:
        /// every other request from it is refused, and the page says so.
        access_refused: bool,
    },
    /// An organisation's hostname. Whether the organisation has an administrator yet is not said:
    /// the invite link is what sets it up.
    Organisation {
        release: &'static str,
        schema_version: i32,
        brand: PublicBrand,
        /// The operator has disabled the organisation: every other request here is refused, and the page
        /// says so instead of offering a sign-in that cannot succeed.
        disabled: bool,
        /// The organisation's own access rules, or the deployment's country and network rules, refuse the
        /// address this request came from: every other request from it is refused, and the page says so.
        access_refused: bool,
        /// It is the deployment's rules that refuse it, which only the operator can change, rather than the
        /// organisation's.
        refused_by_deployment: bool,
    },
    /// A host siphon-pbx does not serve is told nothing more, not even whose deployment it is: it gets
    /// no brand.
    Unknown,
}

/// Which site this is, and what is running. Needs no session, and is answered on any host.
pub async fn status(
    State(state): State<AppState>,
    site: Site,
    refused: Option<axum::Extension<AccessRefused>>,
) -> ApiResult<Json<Status>> {
    Ok(Json(match site {
        Site::Operator => Status::Operator {
            setup_required: !operators::exist(&state.database).await?,
            release: state.release,
            schema_version: latest_version(),
            brand: branding::get(&state.database).await?.public(),
            access_refused: refused.is_some(),
        },
        Site::Tenant(tenant) => Status::Organisation {
            release: state.release,
            schema_version: latest_version(),
            brand: branding::get(&state.database).await?.public(),
            disabled: siphon_pbx_core::tenants::is_disabled(&state.database, &tenant).await?,
            access_refused: refused.is_some(),
            refused_by_deployment: refused
                .as_ref()
                .is_some_and(|refused| refused.by_deployment),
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

/// Who the app is being used by, and which organisation it is showing.
#[derive(Serialize)]
pub struct Me {
    /// The signed-in user; absent when an operator is acting as the organisation, who has no account in
    /// it.
    #[serde(skip_serializing_if = "Option::is_none")]
    user: Option<MeUser>,
    organisation: Organisation,
    /// Present when an operator is acting as this organisation, so the app shows a banner saying whose
    /// organisation this is and when the session ends, and offers the way out of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    view: Option<ViewInfo>,
    /// The language the signed-in user chose, or null when they have not (and always for an operator
    /// acting as the organisation, who has no account in it).
    locale: Option<Locale>,
    /// The language the organisation's people see until they choose one, or null when it has not said.
    default_locale: Option<Locale>,
    /// The language the signed-in user speaks on a call, or null when they have not said (and always for an
    /// operator acting as the organisation). Not `locale`, which is the language the app speaks to them.
    spoken_language: Option<LanguageTag>,
}

/// The signed-in user as the app sees them: who they are, their role, and the extensions they hold, which
/// is what a member's voicemail is.
#[derive(Serialize)]
pub struct MeUser {
    #[serde(flatten)]
    user: SessionUser,
    extensions: Vec<ExtensionId>,
    /// The console sections they may manage beyond their own extensions, voicemail and calls: every
    /// section for an administrator, the union of their permission groups' for a member.
    sections: Vec<Section>,
    /// Whether a second factor is required of them and where this session stands: `grace` carries the
    /// deadline, and `enrolment_only` means the session reaches nothing but enrolling.
    second_factor: SecondFactorReport,
}

/// Who is acting as an organisation from the operator console, for the banner its app shows.
#[derive(Serialize)]
pub struct ViewInfo {
    /// The operator's name, as the banner names them.
    operator: String,
    /// When the session ends whatever happens, which the banner counts down to.
    expires_at: jiff::Timestamp,
}

/// Set the organisation up by accepting its invite, and sign its new administrator in.
pub async fn setup(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    ApiJson(body): ApiJson<SetupBody>,
) -> ApiResult<impl IntoResponse> {
    let user = invites::accept(&state.database, &tenant, body.invite.trim(), &body.setup).await?;
    tracing::info!(organisation = %tenant, "an organisation was set up through its invite");
    let session = sessions::start(&state.database, &user, SignedInWith::Invite).await?;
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
    let (user, standing) = sessions::user_with_standing(&state.database, tenant, token)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    me_of(state, user, standing).await
}

/// Who `user` is with their organisation, as `GET /session` answers it.
async fn me_of(
    state: &AppState,
    user: SessionUser,
    standing: SecondFactorStanding,
) -> ApiResult<Me> {
    let organisation = organisation::get(&state.database, &user.tenant_id).await?;
    let extensions =
        users::held_extensions(&state.database, &user.tenant_id, &user.user_id).await?;
    let sections = match user.role {
        Role::Admin => Sections::every(),
        Role::Member => {
            permissions::sections_of(&state.database, &user.tenant_id, &user.user_id).await?
        }
    };
    let locale = locale::user(&state.database, &user).await?;
    let default_locale = locale::organisation_default(&state.database, &user.tenant_id).await?;
    let spoken_language = users::spoken_language(&state.database, &user).await?;
    Ok(Me {
        user: Some(MeUser {
            user,
            extensions,
            sections: sections.iter().collect(),
            second_factor: standing.report(),
        }),
        organisation,
        view: None,
        locale,
        default_locale,
        spoken_language,
    })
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
    client: ClientAddress,
    ApiJson(body): ApiJson<SignIn>,
) -> ApiResult<Response> {
    // An organisation that signs in through its identity provider only takes no password, and says so
    // before it counts anything against the address: nothing was guessed.
    identity_providers::require_password(&state, &tenant).await?;
    let admitted = sign_in_throttle::admit(&state, client, "organisation")?;
    let attempt = match sessions::sign_in(
        &state.database,
        &tenant,
        &body.email,
        &body.password,
        jiff::Timestamp::now(),
    )
    .await
    {
        Ok(attempt) => attempt,
        Err(error) => {
            state.sign_in_throttle.hand_back(admitted);
            return Err(error.into());
        }
    };
    match attempt {
        Some(SignInAttempt::Session(session)) => {
            state.sign_in_throttle.hand_back(admitted);
            state.metrics.sign_in(true);
            signed_in(&state, &tenant, &session.token).await
        }
        // Counted as a sign-in once its second step is done or refused. The password was right, so it is no
        // failure here; the second factor locks out on its own.
        Some(SignInAttempt::SecondFactor(pending)) => {
            state.sign_in_throttle.hand_back(admitted);
            Ok(second_factor::asked(pending))
        }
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

/// Sign out, or leave an organisation being acted as: end whichever session's cookie the request carries
/// on this organisation, and clear it. It is the one changing request an operator acting as the
/// organisation must always be able to make, which is why it takes neither [`Acting`] nor a carve-out.
pub async fn sign_out(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let mut cleared = HeaderMap::new();
    let user_name = session_cookie(state.secure_cookies);
    if let Some(token) = token(&headers, user_name) {
        sessions::end(&state.database, &tenant, &token).await?;
        cleared.append(SET_COOKIE, end_cookie(user_name, state.secure_cookies)?);
    }
    let view_name = view_cookie(state.secure_cookies);
    if let Some(token) = token(&headers, view_name) {
        views::end(&state.database, &tenant, &token).await?;
        cleared.append(SET_COOKIE, end_cookie(view_name, state.secure_cookies)?);
    }
    Ok((StatusCode::NO_CONTENT, cleared))
}

/// Who is on this organisation's hostname: its own signed-in user, or an operator acting as it.
pub async fn session(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    ByTrustedProxy(proxied): ByTrustedProxy,
    headers: HeaderMap,
) -> ApiResult<Json<Me>> {
    // Signed in by a trusted proxy, nobody is anybody but who it says, and no cookie is read. The proxy owns
    // the person's authentication, a second factor included, as an identity provider does.
    if state.trusted_proxy.is_some() {
        let user = proxied.ok_or_else(ApiError::unauthorized)?;
        return Ok(Json(
            me_of(&state, user, SecondFactorStanding::Exempt).await?,
        ));
    }
    if let Some(token) = token(&headers, session_cookie(state.secure_cookies))
        && sessions::user(&state.database, &tenant, &token)
            .await?
            .is_some()
    {
        return Ok(Json(me(&state, &tenant, &token).await?));
    }
    if let Some(token) = token(&headers, view_cookie(state.secure_cookies))
        && let Some(viewing) = views::viewer(&state.database, &tenant, &token).await?
    {
        return Ok(Json(Me {
            user: None,
            organisation: organisation::get(&state.database, &tenant).await?,
            view: Some(ViewInfo {
                operator: viewing.operator.name,
                expires_at: viewing.expires_at,
            }),
            locale: None,
            default_locale: locale::organisation_default(&state.database, &tenant).await?,
            spoken_language: None,
        }));
    }
    Err(ApiError::unauthorized())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewToken {
    token: String,
}

/// Open a one-time link on the organisation's hostname: exchange it for a session inside the organisation
/// and its cookie. The token travels in the body, so it stays out of access logs, as an invite does.
pub async fn exchange_view(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    ApiJson(body): ApiJson<ViewToken>,
) -> ApiResult<Response> {
    let started = views::exchange(&state.database, &tenant, body.token.trim())
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::NOT_FOUND,
                "view_link",
                "this link is not valid any more",
            )
        })?;
    let organisation = organisation::get(&state.database, &tenant).await?;
    let default_locale = locale::organisation_default(&state.database, &tenant).await?;
    let cookie = start_cookie(
        view_cookie(state.secure_cookies),
        &started.token,
        VIEW_SESSION_LIFETIME,
        state.secure_cookies,
    )?;
    Ok((
        with_cookie(cookie),
        Json(Me {
            user: None,
            organisation,
            view: Some(ViewInfo {
                operator: started.operator.name,
                expires_at: started.expires_at,
            }),
            locale: None,
            default_locale,
            spoken_language: None,
        }),
    )
        .into_response())
}

/// Change the signed-in user's own password. Their other sessions end; the one this request was sent
/// in goes on, so the browser that made the change stays signed in.
pub async fn change_password(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordChange>,
) -> ApiResult<StatusCode> {
    let token =
        token(&headers, session_cookie(state.secure_cookies)).ok_or_else(ApiError::unauthorized)?;
    identity_providers::require_password(&state, &user.tenant_id).await?;
    match accounts::change_password(&state.database, Actor::User(&user), &token, &body).await? {
        PasswordChanged::Changed => {
            tracing::info!(organisation = %user.tenant_id, user = %user.user_id, "password changed, other sessions ended");
            Ok(StatusCode::NO_CONTENT)
        }
        PasswordChanged::WrongCurrentPassword => Err(ApiError::wrong_current_password()),
    }
}

/// A language, or null to clear the choice and fall back to the next one in line.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocaleChoice {
    pub locale: Option<Locale>,
}

/// Choose the language the signed-in user sees, or clear the choice with a null. A user of either role
/// chooses their own; an operator acting as the organisation has no account here to choose for.
pub async fn set_own_locale(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    ApiJson(body): ApiJson<LocaleChoice>,
) -> ApiResult<Json<LocaleChoice>> {
    let locale = locale::set_user(&state.database, &user, body.locale).await?;
    Ok(Json(LocaleChoice { locale }))
}

/// Set the language the signed-in user speaks on a call, or clear it with a null. A user of either role sets
/// their own; an administrator sets somebody else's at `/users/{id}/spoken-language`.
pub async fn set_own_spoken_language(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    ApiJson(body): ApiJson<crate::routes::users::SpokenLanguageBody>,
) -> ApiResult<Json<users::User>> {
    Ok(Json(
        users::set_spoken_language(
            &state.database,
            siphon_pbx_core::audit::Actor::User(&user),
            &user.tenant_id,
            &user.user_id,
            body.spoken_language.as_ref(),
        )
        .await?,
    ))
}

/// Change the signed-in user's own display name. A user of either role changes their own.
pub async fn rename_self(
    State(state): State<AppState>,
    SignedIn(user): SignedIn,
    ApiJson(body): ApiJson<crate::routes::users::NameBody>,
) -> ApiResult<Json<users::User>> {
    Ok(Json(
        users::rename(
            &state.database,
            siphon_pbx_core::audit::Actor::User(&user),
            &user.tenant_id,
            &user.user_id,
            &body.name,
        )
        .await?,
    ))
}

/// Set the language the organisation's people see until they choose one, or clear it with a null. An
/// organisation setting, so an administrator's (or an operator acting as the organisation); a member is
/// refused. Every one of its people reads it from their session, which is why it has no route of its own.
pub async fn set_default_locale(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
    ApiJson(body): ApiJson<LocaleChoice>,
) -> ApiResult<Json<LocaleChoice>> {
    let locale = locale::set_organisation_default(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        body.locale,
    )
    .await?;
    Ok(Json(LocaleChoice { locale }))
}

/// The organisation's settings.
pub async fn organisation(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
) -> ApiResult<Json<Organisation>> {
    Ok(Json(
        organisation::get(&state.database, acting.organisation()).await?,
    ))
}

/// Change the organisation's settings.
pub async fn update_organisation(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
    ApiJson(body): ApiJson<Organisation>,
) -> ApiResult<Json<Organisation>> {
    Ok(Json(
        organisation::update(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &body,
        )
        .await?,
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
    acting: Acting<section::Settings>,
) -> ApiResult<Json<OutboundFlowState>> {
    let flow_id = organisation::outbound_flow(&state.database, acting.organisation()).await?;
    Ok(Json(OutboundFlowState { flow_id }))
}

/// Choose the flow outbound calls run, or take it away with a null id.
pub async fn set_outbound_flow(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
    ApiJson(body): ApiJson<OutboundFlowState>,
) -> ApiResult<Json<OutboundFlowState>> {
    let flow_id = organisation::set_outbound_flow(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        body.flow_id.as_ref(),
    )
    .await?;
    Ok(Json(OutboundFlowState { flow_id }))
}

/// How the organisation's people dial. `plan` is null until an administrator has said.
///
/// The body and the answer of both routes that set it: the organisation's own and the operator's
/// (`routes::operator::update_dialling_plan`), so the two read and answer the same shape.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DiallingPlanState {
    #[serde(default)]
    pub plan: Option<NumberPlan>,
}

impl DiallingPlanState {
    /// The plan a write carries. A null or absent plan is refused, naming the field: once an organisation has
    /// a plan it keeps one, since without it a divert or a call out to a full number fails every call. The
    /// plan itself is checked where it is stored, by `organisation::set_dialling_plan`.
    ///
    /// The one reading of a write for both routes that take one, so the operator's cannot come to accept what
    /// the organisation's refuses.
    pub(crate) fn into_plan(self) -> Result<NumberPlan, Error> {
        self.plan.ok_or_else(|| {
            Error::Invalid(
                "plan: a dialling plan cannot be removed; send another plan to replace it"
                    .to_owned(),
            )
        })
    }
}

/// The dialling conventions of each country in the built-in table, by name, to start the organisation's
/// own plan from. The same for every organisation.
pub async fn dialling_plans(_acting: Acting<section::Settings>) -> Json<&'static [Country]> {
    Json(COUNTRIES)
}

/// The organisation's dialling conventions.
pub async fn dialling_plan(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
) -> ApiResult<Json<DiallingPlanState>> {
    let plan = organisation::dialling_plan(&state.database, acting.organisation()).await?;
    Ok(Json(DiallingPlanState { plan }))
}

/// Set the organisation's dialling conventions, or replace them. A null plan is refused: once an organisation
/// has a plan it keeps one, since without it a divert or a call out to a full number fails every call.
pub async fn update_dialling_plan(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
    ApiJson(body): ApiJson<DiallingPlanState>,
) -> ApiResult<Json<DiallingPlanState>> {
    let plan = body.into_plan()?;
    let plan = organisation::set_dialling_plan(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &plan,
    )
    .await?;
    Ok(Json(DiallingPlanState { plan: Some(plan) }))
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
    _acting: Acting<section::Settings>,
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
        instances: instances::live(&state.database).await?,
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
