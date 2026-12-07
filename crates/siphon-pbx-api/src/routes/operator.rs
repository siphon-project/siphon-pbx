//! The operator address: the first operator, the operators invited after them, operators signing in
//! and out, and the organisations they run, with their hostnames and the invites for their first
//! administrators.

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::accounts::{self, PasswordChange, PasswordChanged};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::hostnames::{self, Hostname};
use siphon_pbx_core::ims_lines::{self, ImsLine, NewImsLine};
use siphon_pbx_core::ims_registrations::{self, LineRegistrations};
use siphon_pbx_core::invite_email::{self, Emailed, Invited};
use siphon_pbx_core::locale::{self, Locale};
use siphon_pbx_core::operators::{
    self, JoiningOperator, NewOperator, OPERATOR_SESSION_LIFETIME, OperatorInviteDetails,
    OperatorRecord, SessionOperator,
};
use siphon_pbx_core::organisation::{self, Organisation};
use siphon_pbx_core::second_factor::SignedIn;
use siphon_pbx_core::second_factor_policy::{
    SecondFactorReport, SecondFactorStanding, SignedInWith,
};
use siphon_pbx_core::tenants::{self, Tenant};
use siphon_pbx_core::{Error, OperatorId, TenantId, invites, is_uuid, views};
use siphon_pbx_flow::countries::{COUNTRIES, Country};
use siphon_pbx_flow::numbers::NumberPlan;
use siphon_pbx_flow::schedule::ZoneName;

use crate::error::{ApiError, ApiResult};
use crate::forwarded_prefix::LinkPrefix;
use crate::routes::second_factor;
use crate::routes::system::{DiallingPlanState, LocaleChoice};
use crate::session::{
    ApiJson, CurrentOperator, CurrentOperatorWithStanding, end_cookie, operator_cookie,
    start_cookie, token, with_cookie,
};
use crate::site::OperatorSite;
use crate::{AppState, ClientAddress, sign_in_throttle};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupBody {
    code: String,
    operator: NewOperator,
}

#[derive(Serialize)]
pub struct Me {
    operator: SessionOperator,
    /// The language the operator chose, or null when they have not.
    locale: Option<Locale>,
    /// Whether a second factor is required of them and where this session stands: `grace` carries the
    /// deadline, and `enrolment_only` means the session reaches nothing but enrolling.
    second_factor: SecondFactorReport,
}

impl Me {
    async fn of(
        state: &AppState,
        operator: SessionOperator,
        standing: SecondFactorStanding,
    ) -> ApiResult<Self> {
        let locale = locale::operator(&state.database, &operator).await?;
        Ok(Self {
            operator,
            locale,
            second_factor: standing.report(),
        })
    }
}

/// Create the first operator with the one-time code from the log, and sign them in.
pub async fn setup(
    State(state): State<AppState>,
    _site: OperatorSite,
    ApiJson(body): ApiJson<SetupBody>,
) -> ApiResult<impl IntoResponse> {
    if !state.setup.accepts(body.code.trim()) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "setup_code",
            "the setup code is not right; it is printed in the server's log",
        ));
    }
    let operator = operators::create_first(&state.database, &body.operator).await?;
    state.setup.close();
    tracing::info!(operator = %operator, "the first operator was created");
    let session =
        operators::start_session(&state.database, &operator, SignedInWith::Invite).await?;
    signed_in(&state, &session.token, StatusCode::CREATED).await
}

/// The response signing an operator in: who they are, and their session's cookie.
pub(crate) async fn signed_in(
    state: &AppState,
    token: &str,
    status: StatusCode,
) -> ApiResult<Response> {
    let (operator, standing) = operators::session_operator_with_standing(&state.database, token)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    let cookie = start_cookie(
        operator_cookie(state.secure_cookies),
        token,
        OPERATOR_SESSION_LIFETIME,
        state.secure_cookies,
    )?;
    let me = Me::of(state, operator, standing).await?;
    Ok((status, with_cookie(cookie), Json(me)).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignIn {
    email: String,
    password: String,
}

/// Sign an operator in.
pub async fn sign_in(
    State(state): State<AppState>,
    _site: OperatorSite,
    client: ClientAddress,
    ApiJson(body): ApiJson<SignIn>,
) -> ApiResult<impl IntoResponse> {
    let admitted = sign_in_throttle::admit(&state, client, "console")?;
    let attempt = match operators::sign_in(
        &state.database,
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
        Some(SignedIn::Session(session)) => {
            state.sign_in_throttle.hand_back(admitted);
            state.metrics.sign_in(true);
            signed_in(&state, &session.token, StatusCode::OK).await
        }
        // Counted as a sign-in once its second step is done or refused. The password was right, so it is no
        // failure here; the second factor locks out on its own.
        Some(SignedIn::SecondFactor(pending)) => {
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

/// Sign the operator out: end the session and clear the cookie.
pub async fn sign_out(
    State(state): State<AppState>,
    _site: OperatorSite,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let name = operator_cookie(state.secure_cookies);
    if let Some(token) = token(&headers, name) {
        operators::end_session(&state.database, &token).await?;
    }
    Ok((
        StatusCode::NO_CONTENT,
        with_cookie(end_cookie(name, state.secure_cookies)?),
    ))
}

/// The signed-in operator.
pub async fn session(
    State(state): State<AppState>,
    CurrentOperatorWithStanding(operator, standing): CurrentOperatorWithStanding,
) -> ApiResult<Json<Me>> {
    Ok(Json(Me::of(&state, operator, standing).await?))
}

/// Choose the language the signed-in operator sees, or clear the choice with a null.
pub async fn set_own_locale(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<LocaleChoice>,
) -> ApiResult<Json<LocaleChoice>> {
    let locale = locale::set_operator(&state.database, &operator, body.locale).await?;
    Ok(Json(LocaleChoice { locale }))
}

/// Change the signed-in operator's own password. Their other sessions end; the one this request was
/// sent in goes on.
pub async fn change_password(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordChange>,
) -> ApiResult<StatusCode> {
    let token = token(&headers, operator_cookie(state.secure_cookies))
        .ok_or_else(ApiError::unauthorized)?;
    match accounts::change_password(&state.database, Actor::Operator(&operator), &token, &body)
        .await?
    {
        PasswordChanged::Changed => {
            tracing::info!(operator = %operator.operator_id, "password changed, other sessions ended");
            Ok(StatusCode::NO_CONTENT)
        }
        PasswordChanged::WrongCurrentPassword => Err(ApiError::wrong_current_password()),
    }
}

/// An organisation's id from a URL. One that is not a UUID is not found, rather than a database
/// error.
pub(crate) fn organisation_id(id: &str) -> ApiResult<TenantId> {
    if is_uuid(id) {
        Ok(TenantId::new(id))
    } else {
        Err(Error::NotFound("organisation").into())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListQuery {
    /// Only the organisation with this external reference.
    #[serde(default)]
    external_ref: Option<String>,
}

/// Every organisation; with `?external_ref=`, the one organisation that has it, or none.
pub async fn list(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<Tenant>>> {
    match query.external_ref {
        Some(reference) => Ok(Json(
            tenants::with_external_ref(&state.database, &reference)
                .await?
                .into_iter()
                .collect(),
        )),
        None => Ok(Json(tenants::list(&state.database).await?)),
    }
}

/// An organisation to create, with its dialling plan, which is required, and optionally what the operator
/// would otherwise set on it one request at a time afterwards: its first hostname, its SIP domain, its IMS
/// domain, and the invite for its first administrator. All of it or none of it is created. A body without a
/// `dialling_plan` is refused as it is read, naming the field; one whose plan is unusable is refused before
/// anything is written. `GET /operator/dialling-plans` has a plan for each common country to start from.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewOrganisation {
    name: String,
    time_zone: ZoneName,
    dialling_plan: NumberPlan,
    #[serde(default)]
    hostname: Option<String>,
    #[serde(default)]
    sip_domain: Option<String>,
    #[serde(default)]
    ims_domain: Option<String>,
    #[serde(default)]
    invite: Option<OrganisationInvite>,
}

impl NewOrganisation {
    /// What to provision, each part read by the function its own route reads it with.
    fn provision(self, external_ref: Option<String>) -> ApiResult<tenants::Provision> {
        let hostname = |text: Option<String>| text.as_deref().map(Hostname::parse).transpose();
        Ok(tenants::Provision {
            organisation: Organisation {
                name: self.name,
                time_zone: self.time_zone,
            },
            dialling_plan: self.dialling_plan,
            external_ref,
            hostname: hostname(self.hostname)?,
            sip_domain: hostname(self.sip_domain)?,
            ims_domain: hostname(self.ims_domain)?,
            invite: self.invite.map(|invite| tenants::NewInvite {
                email: invite.email,
                locale: invite.locale,
            }),
        })
    }
}

/// An organisation just created, with the invite for its first administrator when one was asked for. The
/// invite's link carries a token that is not kept, so this answer is the only time it is shown: an answer
/// about an organisation that already existed never carries one.
#[derive(Serialize)]
pub struct CreatedOrganisation {
    #[serde(flatten)]
    organisation: Tenant,
    #[serde(skip_serializing_if = "Option::is_none")]
    invitation: Option<Invitation>,
}

/// Create what `provision` says and answer as both create routes do: 201 with the organisation, and the
/// invite's link when one was issued; 200 with the organisation alone when its external reference already
/// named one.
async fn provisioned(
    state: &AppState,
    prefix: &str,
    operator: &SessionOperator,
    provision: &tenants::Provision,
) -> ApiResult<Response> {
    match tenants::provision(
        &state.database,
        operator,
        state.public_address.host(),
        provision,
    )
    .await?
    {
        tenants::Provisioned::Existing(tenant) => {
            tracing::info!(organisation = %tenant, operator = %operator.operator_id, "organisation already provisioned under its external reference");
            Ok((
                StatusCode::OK,
                Json(tenants::get(&state.database, &tenant).await?),
            )
                .into_response())
        }
        tenants::Provisioned::Created { tenant, invite } => {
            // A SIP domain given at creation is a realm another organisation may have held before.
            if provision.sip_domain.is_some() {
                state.credential_cache.changed();
            }
            tracing::info!(organisation = %tenant, operator = %operator.operator_id, invited = invite.is_some(), "organisation created");
            let invitation = match invite {
                Some(issued) => Some(invitation(state, prefix, operator, &tenant, issued).await?),
                None => None,
            };
            Ok((
                StatusCode::CREATED,
                [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
                Json(CreatedOrganisation {
                    organisation: tenants::get(&state.database, &tenant).await?,
                    invitation,
                }),
            )
                .into_response())
        }
    }
}

/// Create an organisation, with whatever else the body names in the same transaction. Without those it has
/// no hostname and no administrator yet. Not idempotent: each request makes another organisation, which is
/// what `PUT /operator/organisations/by-ref/{external_ref}` is for.
pub async fn create(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    LinkPrefix(prefix): LinkPrefix,
    ApiJson(body): ApiJson<NewOrganisation>,
) -> ApiResult<Response> {
    let provision = body.provision(None)?;
    provisioned(&state, &prefix, &operator, &provision).await
}

/// Create the organisation with this external reference unless one already has it: 201 and the new
/// organisation the first time, 200 and the existing one, **unchanged**, every time after. The body is read
/// and checked each time and applied only when the organisation is created; this never updates one, so a
/// retried or replayed request is harmless. Two requests racing with one reference make one organisation.
pub async fn provision_by_reference(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    LinkPrefix(prefix): LinkPrefix,
    Path(external_ref): Path<String>,
    ApiJson(body): ApiJson<NewOrganisation>,
) -> ApiResult<Response> {
    let provision = body.provision(Some(external_ref))?;
    provisioned(&state, &prefix, &operator, &provision).await
}

/// The dialling conventions of each country in the built-in table, by name: what the create form starts a
/// new organisation's plan from. The same for every operator; the plan an organisation is created with is
/// the one the request carries, which may differ from any of these.
pub async fn dialling_plans(CurrentOperator(_): CurrentOperator) -> Json<&'static [Country]> {
    Json(COUNTRIES)
}

/// One organisation.
pub async fn get(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Tenant>> {
    Ok(Json(
        tenants::get(&state.database, &organisation_id(&id)?).await?,
    ))
}

/// Rename an organisation or change its time zone.
pub async fn update(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<Organisation>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    organisation::update(&state.database, Actor::Operator(&operator), &tenant, &body).await?;
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

/// Disable an organisation: no new call to or from it, nobody signs in on its hostnames, its tokens are
/// refused. Its data is kept and a call already up carries on. 200 with the organisation, whether it was
/// enabled or already disabled.
pub async fn disable(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    if let tenants::Switched::Changed {
        withdrew_app_identities,
    } = tenants::disable(&state.database, &operator, &tenant).await?
    {
        // Its Arnacon app sessions end on this node now, and on the others within a sync. Its SIP
        // credentials stay as they were, so an organisation with no line asks siphon-sip for nothing.
        if withdrew_app_identities {
            state.credential_cache.changed();
        }
        tracing::warn!(organisation = %tenant, operator = %operator.operator_id, "organisation disabled: its calls, sign-ins and tokens are refused from now on");
    }
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

/// Enable a disabled organisation again. 200 with the organisation, whether it was disabled or not.
pub async fn enable(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    if matches!(
        tenants::enable(&state.database, &operator, &tenant).await?,
        tenants::Switched::Changed { .. }
    ) {
        tracing::info!(organisation = %tenant, operator = %operator.operator_id, "organisation enabled");
    }
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

/// Delete a disabled organisation and everything it has. 409, naming what, while it is enabled or still has
/// a number, a trunk or an IMS line another system routes calls here by.
pub async fn delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let tenant = organisation_id(&id)?;
    // Calls placed through the API claim no capture, so the originator's own registry counts them. It is this
    // process's memory: see `tenants::delete` for what that means once there is more than one instance.
    let placed = state
        .originate
        .as_ref()
        .map_or(0, |originate| originate.calls_in_progress(&tenant));
    tenants::delete(&state.database, &operator, &tenant, placed).await?;
    // Its credentials went with it.
    state.credential_cache.changed();
    tracing::warn!(organisation = %tenant, operator = %operator.operator_id, "organisation deleted with all of its data");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewHostname {
    hostname: String,
}

/// Give an organisation a hostname: requests to it are that organisation's from now on.
pub async fn add_hostname(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<NewHostname>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    let hostname = Hostname::parse(&body.hostname)?;
    hostnames::add(
        &state.database,
        &operator,
        &tenant,
        &hostname,
        state.public_address.host(),
    )
    .await?;
    tracing::info!(organisation = %tenant, %hostname, operator = %operator.operator_id, "hostname added");
    Ok((
        StatusCode::CREATED,
        Json(tenants::get(&state.database, &tenant).await?),
    ))
}

/// Take a hostname away from an organisation: requests to it are no organisation's from now on, and
/// sessions started there stop working there.
pub async fn remove_hostname(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, hostname)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let tenant = organisation_id(&id)?;
    let hostname = Hostname::parse(&hostname).map_err(|_| Error::NotFound("hostname"))?;
    hostnames::remove(&state.database, &operator, &tenant, &hostname).await?;
    tracing::info!(organisation = %tenant, %hostname, operator = %operator.operator_id, "hostname removed");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SipDomainBody {
    sip_domain: Option<String>,
}

/// Give an organisation the SIP domain its phones register in, or take it away with `null`.
/// Credentials issued for an earlier domain stop working, since their digests were made for it.
pub async fn set_sip_domain(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<SipDomainBody>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    let domain = body
        .sip_domain
        .as_deref()
        .map(Hostname::parse)
        .transpose()?;
    tenants::set_sip_domain(&state.database, &operator, &tenant, domain.as_ref()).await?;
    state.credential_cache.changed();
    tracing::info!(organisation = %tenant, sip_domain = ?domain.as_ref().map(Hostname::as_str), operator = %operator.operator_id, "SIP domain set");
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalRefBody {
    external_ref: Option<String>,
}

/// Give an organisation the operator's own identifier for it, or take it away with `null`. Printable ASCII,
/// 1 to 128 characters once trimmed, and unique across the deployment: one another organisation has is
/// answered 409.
pub async fn set_external_ref(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ExternalRefBody>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    tenants::set_external_ref(
        &state.database,
        &operator,
        &tenant,
        body.external_ref.as_deref(),
    )
    .await?;
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, "external reference set");
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

/// An organisation's dialling plan, in exactly the shape its own `GET /organisation/dialling-plan` answers:
/// `null` for one created before a plan was required, whose plan nobody has set since.
pub async fn dialling_plan(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<DiallingPlanState>> {
    let tenant = organisation_id(&id)?;
    let plan = organisation::dialling_plan(&state.database, &tenant).await?;
    Ok(Json(DiallingPlanState { plan }))
}

/// Set an organisation's dialling plan, or replace it: how an operator, or a program with one of their tokens,
/// gives a plan to an organisation created before one was required. Read, checked and answered exactly as the
/// organisation's own `PUT /organisation/dialling-plan` is, a null plan refused included, and recorded in the
/// organisation's own log as the operator, with the token when one was used.
pub async fn update_dialling_plan(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<DiallingPlanState>,
) -> ApiResult<Json<DiallingPlanState>> {
    let tenant = organisation_id(&id)?;
    let plan = body.into_plan()?;
    let plan = organisation::set_dialling_plan(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &plan,
    )
    .await?;
    tracing::info!(organisation = %tenant, country_code = %plan.country_code, operator = %operator.operator_id, "dialling plan set");
    Ok(Json(DiallingPlanState { plan: Some(plan) }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImsDomainBody {
    ims_domain: Option<String>,
}

/// Give an organisation the IMS home domain its public identities are in, or take it away with `null`.
/// Several organisations may share one: the operator's own IMS domain is the usual answer.
pub async fn set_ims_domain(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ImsDomainBody>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    let domain = body
        .ims_domain
        .as_deref()
        .map(Hostname::parse)
        .transpose()?;
    tenants::set_ims_domain(&state.database, &operator, &tenant, domain.as_ref()).await?;
    tracing::info!(organisation = %tenant, ims_domain = ?domain.as_ref().map(Hostname::as_str), operator = %operator.operator_id, "IMS domain set");
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ImsPcscfBody {
    ims_pcscf: Option<String>,
}

/// Give an organisation the internet-facing P-CSCF its IMS desk phones register through, or take it
/// away with `null`. A provisioning link for an extension with a desk IMS identity points the phone
/// there over TLS.
pub async fn set_ims_pcscf(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ImsPcscfBody>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    let pcscf = body.ims_pcscf.as_deref().map(Hostname::parse).transpose()?;
    tenants::set_ims_pcscf(&state.database, &operator, &tenant, pcscf.as_ref()).await?;
    tracing::info!(organisation = %tenant, ims_pcscf = ?pcscf.as_ref().map(Hostname::as_str), operator = %operator.operator_id, "IMS P-CSCF set");
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConferenceFactoryUriBody {
    conference_factory_uri: Option<String>,
}

/// Give an organisation the URI its IMS core takes a conference factory request at, or take it away with
/// `null`. An originating call to it is continued to the core unchanged instead of being read as a dialled
/// number. It is matched on scheme, user and host, so the URI parameters, header fields and port of what is
/// given, and of the Request-URI it is compared against, play no part.
pub async fn set_conference_factory_uri(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<ConferenceFactoryUriBody>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    tenants::set_conference_factory_uri(
        &state.database,
        &operator,
        &tenant,
        body.conference_factory_uri.as_deref(),
    )
    .await?;
    tracing::info!(organisation = %tenant, conference_factory_uri = ?body.conference_factory_uri, operator = %operator.operator_id, "conference factory URI set");
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

/// The organisation's IMS lines: which of its extensions are reached through an IMS core, and at which
/// public identity.
pub async fn ims_lines(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<ImsLine>>> {
    let tenant = organisation_id(&id)?;
    // Answered for an organisation that exists, so a mistyped id is a 404 rather than an empty list.
    tenants::get(&state.database, &tenant).await?;
    Ok(Json(ims_lines::list(&state.database, &tenant).await?))
}

/// Which devices of the organisation's IMS lines are registered to the IMS, as the S-CSCF reported.
/// Read-only: the state is the S-CSCF's, and nothing here changes it.
pub async fn ims_registrations(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<LineRegistrations>>> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    Ok(Json(
        ims_registrations::list(&state.database, &tenant).await?,
    ))
}

/// Bind one of the organisation's extensions to an IMS public identity, replacing what it had.
///
/// **The operator's, and never an organisation's.** The binding decides whose flow a call for that identity
/// runs, so an organisation that could bind any identity could take another organisation's calls. The
/// identity itself is provisioned on the subscriber side; this only references it.
pub async fn bind_ims_line(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, extension)): Path<(String, String)>,
    ApiJson(body): ApiJson<NewImsLine>,
) -> ApiResult<Json<ImsLine>> {
    let tenant = organisation_id(&id)?;
    let line = ims_lines::bind(&state.database, &operator, &tenant, &extension, &body).await?;
    tracing::info!(organisation = %tenant, extension, impu = line.impu, operator = %operator.operator_id, "IMS line bound");
    Ok(Json(line))
}

/// Take an extension's IMS line away. The subscriber is untouched.
pub async fn unbind_ims_line(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, extension)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let tenant = organisation_id(&id)?;
    ims_lines::unbind(&state.database, &operator, &tenant, &extension).await?;
    tracing::info!(organisation = %tenant, extension, operator = %operator.operator_id, "IMS line unbound");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InviteRequest {
    email: String,
}

/// An invite for an organisation's first administrator.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OrganisationInvite {
    email: String,
    /// The language the administrator starts in once they accept it; none leaves it to them.
    #[serde(default)]
    locale: Option<Locale>,
}

/// An invite just issued. The link carries its token, which is not kept, so this is the only time it
/// is shown.
#[derive(Serialize)]
pub struct Invitation {
    email: String,
    expires_at: jiff::Timestamp,
    link: String,
    /// `emailed`, and `email_error` when the mail server did not take it.
    #[serde(flatten)]
    emailed: Emailed,
}

/// Email an invite an operator issued, through the instance default. The invite exists already, so this
/// answers with what happened and never fails the request.
async fn email_invite(
    state: &AppState,
    operator: &SessionOperator,
    issued: &invites::IssuedInvite,
    invited: Invited<'_>,
    link: &str,
) -> Emailed {
    invite_email::send(
        &state.database,
        state.master_key.as_deref(),
        &invite_email::Invitation {
            to: &issued.email,
            invited_by: &operator.name,
            invited,
            link,
            expires_at: issued.expires_at,
        },
        state.invite_email_deadline,
    )
    .await
}

/// Invite an organisation's first administrator. The link opens setup on the organisation's first
/// hostname, with the operator address's scheme and port; an invite issued before is void. The link is
/// also emailed to the invited address through the instance's default mail server, when there is one.
pub async fn invite(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    LinkPrefix(prefix): LinkPrefix,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<OrganisationInvite>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    let issued = invites::issue_with_locale(
        &state.database,
        &tenant,
        &body.email,
        body.locale,
        &operator,
    )
    .await?;
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, "invite issued");
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(invitation(&state, &prefix, &operator, &tenant, issued).await?),
    ))
}

/// What the operator is answered for an invite just issued: its link, on the organisation's first hostname
/// with the operator address's scheme and port, and whether it was emailed. Never logged.
async fn invitation(
    state: &AppState,
    prefix: &str,
    operator: &SessionOperator,
    tenant: &TenantId,
    issued: invites::IssuedInvite,
) -> ApiResult<Invitation> {
    let hostname = hostnames::list(&state.database, tenant)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| {
            Error::Conflict(
                "the organisation lost its last hostname while the invite was issued; give it one and issue the invite again"
                    .to_owned(),
            )
        })?;
    let link = state.public_address.link(
        &hostname,
        &format!("{prefix}/setup?invite={}", issued.token),
    );
    let emailed = email_invite(
        state,
        operator,
        &issued,
        Invited::SetUp {
            organisation: tenant,
        },
        &link,
    )
    .await;
    Ok(Invitation {
        email: issued.email,
        expires_at: issued.expires_at,
        link,
        emailed,
    })
}

/// Every operator of this siphon-pbx.
pub async fn operators(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> ApiResult<Json<Vec<OperatorRecord>>> {
    Ok(Json(operators::list(&state.database).await?))
}

/// Invite somebody to become an operator. The link opens the join page at the operator address, and
/// carries a token that is not kept, so this is the only time it is shown. An open invite for the same
/// address issued before is void. The link is also emailed to the invited address through the instance's
/// default mail server, when there is one.
pub async fn invite_operator(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    LinkPrefix(prefix): LinkPrefix,
    ApiJson(body): ApiJson<InviteRequest>,
) -> ApiResult<impl IntoResponse> {
    let issued = operators::invite(&state.database, &operator, &body.email).await?;
    tracing::info!(operator = %operator.operator_id, "operator invite issued");
    let link = state.public_address.link(
        state.public_address.host(),
        &format!("{prefix}/join?invite={}", issued.token),
    );
    let emailed = email_invite(&state, &operator, &issued, Invited::Operate, &link).await;
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(Invitation {
            email: issued.email,
            expires_at: issued.expires_at,
            link,
            emailed,
        }),
    ))
}

/// Remove another operator. Their sessions end at once, and the invites they issued that nobody has
/// used yet stop working. Nobody removes themselves, which is also why the last operator stays.
pub async fn remove_operator(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    if !is_uuid(&id) {
        return Err(Error::NotFound("operator").into());
    }
    let removed = OperatorId::new(id);
    operators::remove(&state.database, &operator, &removed).await?;
    tracing::info!(operator = %operator.operator_id, %removed, "operator removed");
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinInviteBody {
    invite: String,
}

/// What an invite to become an operator says, for the join page. No session is needed; the token
/// travels in the body rather than the URL, so it stays out of access logs.
pub async fn join_invite(
    State(state): State<AppState>,
    _site: OperatorSite,
    ApiJson(body): ApiJson<JoinInviteBody>,
) -> ApiResult<Json<OperatorInviteDetails>> {
    Ok(Json(
        operators::peek_invite(&state.database, body.invite.trim()).await?,
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinBody {
    invite: String,
    name: String,
    password: String,
}

/// Accept an invite to become an operator: create the account with the invite's address, and sign the
/// new operator in.
pub async fn join(
    State(state): State<AppState>,
    _site: OperatorSite,
    ApiJson(body): ApiJson<JoinBody>,
) -> ApiResult<impl IntoResponse> {
    let joining = JoiningOperator {
        name: body.name,
        password: body.password,
    };
    let operator = operators::accept_invite(&state.database, body.invite.trim(), &joining).await?;
    tracing::info!(%operator, "an operator joined through an invite");
    let session =
        operators::start_session(&state.database, &operator, SignedInWith::Invite).await?;
    signed_in(&state, &session.token, StatusCode::CREATED).await
}

/// A way into an organisation just made. The link carries its token, which is not kept, so this is the
/// only time it is shown. No `Debug`: a link that can be printed ends up in a log.
#[derive(Serialize)]
pub struct ViewLink {
    /// When the link stops working, whether or not it has been opened.
    expires_at: jiff::Timestamp,
    link: String,
}

/// Enter an organisation and act as it: make a one-time link the operator opens on the organisation's
/// first hostname, where it becomes a session in that organisation. The link takes the operator address's
/// scheme and port.
///
/// The organisation is not told, by decision, and nothing about entering goes in either audit log. What
/// **is** recorded is every change made inside, in the organisation's own log as the operator. The one
/// line written here is server-side, so the box's own logs show who entered which organisation and when.
pub async fn view(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    LinkPrefix(prefix): LinkPrefix,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    let operator_token = token(&headers, operator_cookie(state.secure_cookies))
        .ok_or_else(ApiError::unauthorized)?;
    let issued = views::issue(&state.database, &tenant, &operator_token).await?;
    let hostname = hostnames::list(&state.database, &tenant)
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| {
            Error::Conflict(
                "the organisation lost its last hostname while the link was made; give it one and make the link again"
                    .to_owned(),
            )
        })?;
    tracing::info!(
        organisation = %tenant,
        operator = %operator.operator_id,
        "an operator entered an organisation from the operator console"
    );
    let link = state
        .public_address
        .link(&hostname, &format!("{prefix}/view?token={}", issued.token));
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(ViewLink {
            expires_at: issued.expires_at,
            link,
        }),
    ))
}
