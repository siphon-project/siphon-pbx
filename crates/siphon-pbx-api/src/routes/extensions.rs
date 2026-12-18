//! `/extensions`, and the SIP credentials their phones register with.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use siphon_pbx_core::audit::{Actor, SecretAuthority};
use siphon_pbx_core::error::Error;
use siphon_pbx_core::extensions::{
    self, CallForwarding, Extension, ExtensionUpdate, NewExtension, Written,
};
use siphon_pbx_core::hostnames;
use siphon_pbx_core::ims_registrations::{self, LineRegistrations};
use siphon_pbx_core::mailboxes::{self, Mailbox};
use siphon_pbx_core::operator_tokens::Scope;
use siphon_pbx_core::registrations::{self, ExtensionRegistration};
use siphon_pbx_core::sip_credentials::{self, CredentialState};
use siphon_pbx_core::tenants;
use siphon_pbx_core::{FlowId, TenantId, UserId};
use siphon_pbx_flow::ids::ExtensionId;

use super::operator::organisation_id;
use super::webrtc::IceServers;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::operator_access;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying, HandlingASecret, MembersToo};

/// The extensions the signed-in user may see: every one for an administrator, for a member the ones they hold
/// (which is how the You page shows a member their do-not-disturb and forwards).
pub async fn list(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Extensions>>,
) -> ApiResult<Json<Vec<Extension>>> {
    Ok(Json(
        extensions::list_visible(&state.database, &acting.viewer()).await?,
    ))
}

pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
    ApiJson(body): ApiJson<NewExtension>,
) -> ApiResult<(StatusCode, Json<Extension>)> {
    let created = extensions::create(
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
    acting: Acting<section::Extensions>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<ExtensionUpdate>,
) -> ApiResult<Json<Extension>> {
    let number = ExtensionId::from(number);
    Ok(Json(
        extensions::update(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &number,
            &body,
        )
        .await?,
    ))
}

pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Extensions>,
    Path(number): Path<String>,
) -> ApiResult<StatusCode> {
    extensions::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &ExtensionId::from(number),
    )
    .await?;
    // Its credential went with it.
    state.credential_cache.changed();
    Ok(StatusCode::NO_CONTENT)
}

/// Give the extension the mailbox of its own back, after an administrator took it away. An extension
/// is created with one, so this is the way back rather than the way in; taking it away is deleting the
/// mailbox, messages and all.
pub async fn create_mailbox(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
    Path(number): Path<String>,
) -> ApiResult<(StatusCode, Json<Mailbox>)> {
    let mailbox = mailboxes::create_for_extension(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &ExtensionId::from(number),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(mailbox)))
}

/// Which extensions have a credential, and whether it still matches the organisation's SIP domain.
/// Never a password.
pub async fn credentials(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
) -> ApiResult<Json<Vec<CredentialState>>> {
    Ok(Json(
        sip_credentials::list(&state.database, acting.organisation()).await?,
    ))
}

/// Which extensions' phones are registered right now, with their live contacts. The Extensions page
/// polls this to show registration state; an extension not in the answer is offline.
pub async fn registrations(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
) -> ApiResult<Json<Vec<ExtensionRegistration>>> {
    Ok(Json(
        registrations::list_extensions(&state.database, acting.organisation()).await?,
    ))
}

/// Which devices of the organisation's IMS lines (the mobile, the desk phone) are registered to the IMS,
/// as the S-CSCF reported in its third-party REGISTERs. The Extensions page polls this beside
/// [`registrations`]; an extension with no IMS line is not in the answer.
pub async fn ims_registrations(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
) -> ApiResult<Json<Vec<LineRegistrations>>> {
    Ok(Json(
        ims_registrations::list(&state.database, acting.organisation()).await?,
    ))
}

/// A new password for the extension's phone, replacing the one it had. It is in this answer and
/// nowhere else, so the answer must not be cached.
///
/// [`HandlingASecret`]: a password issued here goes on working long after any operator session ends, so an
/// operator acting as the organisation is refused. The same holds for revoking one, for an API token, and
/// for a provisioning link, which hands a phone its credential.
pub async fn issue_credential(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::Extensions>,
    Path(number): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let issued = sip_credentials::issue(
        &state.database,
        Actor::User(&user),
        // The organisation's own user: an operator in a view never gets here ([`HandlingASecret`]).
        SecretAuthority::Granted,
        &user.tenant_id,
        &ExtensionId::from(number),
    )
    .await?;
    state.credential_cache.changed();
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
    HandlingASecret(user, _): HandlingASecret<section::Extensions>,
    Path(number): Path<String>,
) -> ApiResult<StatusCode> {
    let number = ExtensionId::from(number);
    sip_credentials::revoke(
        &state.database,
        Actor::User(&user),
        SecretAuthority::Granted,
        &user.tenant_id,
        &number,
    )
    .await?;
    state.credential_cache.changed();
    tracing::info!(organisation = %user.tenant_id, extension = %number, "SIP credential revoked");
    Ok(StatusCode::NO_CONTENT)
}

/// What an extension's device credential is issued with. Both are optional: no `label` is an unnamed device,
/// no `ttl_secs` is a credential that does not expire.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceCredentialBody {
    label: Option<String>,
    /// How long it works, in seconds: at least 60 and at most 365 days.
    ttl_secs: Option<u64>,
}

/// An extension's device credentials, oldest first: id, username, label, realm, when it was issued and when it
/// expires. Never a password. An unknown extension is 404.
pub async fn device_credentials(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
    Path(number): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let number = ExtensionId::from(number);
    extensions::get(&state.database, acting.organisation(), &number).await?;
    Ok((
        no_store(),
        Json(sip_credentials::list_devices(&state.database, acting.organisation(), &number).await?),
    ))
}

/// A credential for one more device of the extension, with a username of its own, leaving the main credential
/// and the other devices' alone. The password is in this answer and nowhere else, so it must not be cached.
///
/// [`HandlingASecret`], for the same reasons as [`issue_credential`].
pub async fn issue_device_credential(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::Extensions>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<DeviceCredentialBody>,
) -> ApiResult<impl IntoResponse> {
    let issued = sip_credentials::issue_device(
        &state.database,
        Actor::User(&user),
        // The organisation's own user: an operator in a view never gets here ([`HandlingASecret`]).
        SecretAuthority::Granted,
        &user.tenant_id,
        &ExtensionId::from(number),
        body.label,
        body.ttl_secs.map(std::time::Duration::from_secs),
    )
    .await?;
    state.credential_cache.changed();
    tracing::info!(organisation = %user.tenant_id, device = %issued.username, "SIP device credential issued");
    Ok((
        StatusCode::CREATED,
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        Json(issued),
    ))
}

/// Take one device's credential away: that device can no longer register and what it registered is removed.
pub async fn revoke_device_credential(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::Extensions>,
    Path((number, id)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    let number = ExtensionId::from(number);
    sip_credentials::revoke_device(
        &state.database,
        Actor::User(&user),
        SecretAuthority::Granted,
        &user.tenant_id,
        &number,
        &id,
    )
    .await?;
    state.credential_cache.changed();
    tracing::info!(organisation = %user.tenant_id, extension = %number, credential = %id, "SIP device credential revoked");
    Ok(StatusCode::NO_CONTENT)
}

/// Who holds an extension, as set: a user of the organisation, or null for nobody.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HolderBody {
    holder: Option<UserId>,
}

/// Say who holds the extension, or that nobody does. The holder sees its mailbox's messages when they are
/// a member; an administrator sees them anyway.
pub async fn set_holder(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<HolderBody>,
) -> ApiResult<Json<Extension>> {
    Ok(Json(
        extensions::set_holder(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &ExtensionId::from(number),
            body.holder.as_ref(),
        )
        .await?,
    ))
}

/// The number an extension shows when it calls out, as set: one of the organisation's own, or null for the
/// trunk's own.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutboundCallerIdBody {
    outbound_caller_id: Option<String>,
}

/// Say which of the organisation's own numbers calls from the extension show the called party, or that they
/// show the trunk's own. A number the organisation's flows do not claim is refused.
pub async fn set_outbound_caller_id(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<OutboundCallerIdBody>,
) -> ApiResult<Json<Extension>> {
    Ok(Json(
        extensions::set_outbound_caller_id(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &ExtensionId::from(number),
            body.outbound_caller_id.as_deref(),
        )
        .await?,
    ))
}

/// The outbound flow an extension's calls out run, as set: one of the organisation's own outbound flows, or
/// null for the organisation's.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutboundFlowBody {
    outbound_flow_id: Option<FlowId>,
}

/// Say which outbound flow calls placed from the extension run, or with null that they run the
/// organisation's. Another organisation's flow is not found, and an inbound flow is refused.
pub async fn set_outbound_flow(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<OutboundFlowBody>,
) -> ApiResult<Json<Extension>> {
    Ok(Json(
        extensions::set_outbound_flow(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &ExtensionId::from(number),
            body.outbound_flow_id.as_ref(),
        )
        .await?,
    ))
}

/// Whether an extension's phone may register, as set.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistrationBody {
    allowed: bool,
}

/// Switch registration off or on for an extension. Off, its phone's REGISTER is refused and the bindings it
/// holds are dropped on every node; the extension stays a valid target (it reads as unavailable) and its
/// credential is kept, so on again it registers with the password it has.
pub async fn set_registration(
    State(state): State<AppState>,
    acting: Acting<section::Extensions>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<RegistrationBody>,
) -> ApiResult<Json<Extension>> {
    let extension = extensions::set_registration_allowed(
        &state.database,
        acting.audit_actor(),
        acting.organisation(),
        &ExtensionId::from(number),
        body.allowed,
    )
    .await?;
    // Recorded with the write; this only makes this node act on it now rather than within a few seconds.
    state.credential_cache.changed();
    Ok(Json(extension))
}

/// Whether an extension is on do-not-disturb, as set.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DoNotDisturbBody {
    on: bool,
}

/// Put an extension on do-not-disturb, or take it off. An administrator may for any extension; a member only
/// for one they hold, and any other is not found.
pub async fn set_do_not_disturb(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Extensions>>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<DoNotDisturbBody>,
) -> ApiResult<Json<Extension>> {
    let number = ExtensionId::from(number);
    extensions::ensure_visible(&state.database, &acting.viewer(), &number).await?;
    Ok(Json(
        extensions::set_do_not_disturb(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &number,
            body.on,
        )
        .await?,
    ))
}

/// Whether an extension withholds its caller ID by default, as set.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WithholdCallerIdBody {
    on: bool,
}

/// Make an extension withhold its caller ID by default, or present it (TS 24.607 originating identification
/// restriction). On, a call the extension places is anonymous unless that call carries `Privacy: none`; an
/// emergency call always presents. An administrator may for any extension; a member only for one they hold,
/// and any other is not found.
pub async fn set_withhold_caller_id(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Extensions>>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<WithholdCallerIdBody>,
) -> ApiResult<Json<Extension>> {
    let number = ExtensionId::from(number);
    extensions::ensure_visible(&state.database, &acting.viewer(), &number).await?;
    Ok(Json(
        extensions::set_withhold_caller_id(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &number,
            body.on,
        )
        .await?,
    ))
}

/// Whether an extension rejects calls from anonymous callers, as set.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RejectAnonymousBody {
    on: bool,
}

/// Make an extension reject calls from anonymous callers, or take them (TS 24.611 anonymous communication
/// rejection). On, a call placed to the extension itself whose caller withheld their identity is refused
/// `433 Anonymity Disallowed`, before its forwards and do-not-disturb apply; a ring group it belongs to rings
/// the others. An administrator may for any extension; a member only for one they hold, and any other is not
/// found.
pub async fn set_reject_anonymous(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Extensions>>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<RejectAnonymousBody>,
) -> ApiResult<Json<Extension>> {
    let number = ExtensionId::from(number);
    extensions::ensure_visible(&state.database, &acting.viewer(), &number).await?;
    Ok(Json(
        extensions::set_reject_anonymous(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &number,
            body.on,
        )
        .await?,
    ))
}

/// Say where an extension forwards its calls: every call, a call that finds it busy, and a call it rings for
/// the no-answer time without an answer. An extension of the organisation, or a number outside written with a
/// `+`; a number the organisation's plan names as an emergency number is refused. An administrator may for any
/// extension; a member only for one they hold, and any other is not found.
pub async fn set_forwarding(
    State(state): State<AppState>,
    MembersToo(acting): MembersToo<Acting<section::Extensions>>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<CallForwarding>,
) -> ApiResult<Json<Extension>> {
    let number = ExtensionId::from(number);
    extensions::ensure_visible(&state.database, &acting.viewer(), &number).await?;
    Ok(Json(
        extensions::set_forwarding(
            &state.database,
            acting.audit_actor(),
            acting.organisation(),
            &number,
            &body,
        )
        .await?,
    ))
}

// ---- The operator's: an organisation's extensions, set by a provisioning system ----

/// The header every operator answer about an extension carries: what a phone registers with is in the same
/// family as these answers, and none is for a cache to keep.
fn no_store() -> [(axum::http::HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// The organisation an operator route names, which has to exist: an unknown one is a 404, never an empty
/// answer or a database error.
pub(crate) async fn organisation(state: &AppState, id: &str) -> ApiResult<TenantId> {
    let tenant = organisation_id(id)?;
    tenants::get(&state.database, &tenant).await?;
    Ok(tenant)
}

/// An organisation's extensions, for the operator: from the console or with an `extensions:read` token. As the
/// organisation's own list answers.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    Ok((
        no_store(),
        Json(extensions::list(&state.database, &tenant).await?),
    ))
}

/// One of an organisation's extensions, for the operator.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let extension = extensions::get(&state.database, &tenant, &ExtensionId::from(number)).await?;
    Ok((no_store(), Json(extension)))
}

/// The extension a provisioning system sets: its name, and whether it has a mailbox.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PutBody {
    name: String,
    /// Takes effect at creation only. Left out: a new extension gets a mailbox and an existing one is not
    /// asked. Given and different from an existing extension's mailbox: refused with 422.
    voicemail: Option<bool>,
}

/// Set an organisation's extension of this number to this name: created (201) when it has none, renamed (200)
/// when it has one, from the console or with an `extensions:write` token. Idempotent by the number.
///
/// `voicemail` is for creation: a different value on an extension that exists is a 422 that says to use the
/// mailbox route, and nothing is changed. The checks and the audit entry in the organisation's own log are
/// [`extensions::put`]'s, which is [`create`] and [`update`] composed.
pub async fn operator_put(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
    ApiJson(body): ApiJson<PutBody>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let (extension, written) = extensions::put(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &ExtensionId::from(number),
        &body.name,
        body.voicemail,
    )
    .await?;
    tracing::info!(
        organisation = %tenant,
        operator = %operator.operator_id,
        extension = %extension.number,
        created = written == Written::Created,
        "an organisation's extension was set by the operator"
    );
    let status = match written {
        Written::Created => StatusCode::CREATED,
        Written::Updated => StatusCode::OK,
    };
    Ok((status, no_store(), Json(extension)))
}

/// Delete an organisation's extension, its credential and its own mailbox with it, from the console or with an
/// `extensions:write` token. Refused with 409 while a flow, a queue, a forward or a number still uses it, as the
/// organisation's own deletion is. The organisation's own deletion is closed to an operator inside a view of
/// it ([`Destroying`]); this is the operator's own route, and a token's `extensions:write` is the scope for it.
pub async fn operator_delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    extensions::delete(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &ExtensionId::from(number),
    )
    .await?;
    // Its credential went with it.
    state.credential_cache.changed();
    Ok((StatusCode::NO_CONTENT, no_store()))
}

/// Switch registration off or on for an organisation's extension, as the organisation's own route does,
/// with an `extensions:write` token. The credential is untouched: it is neither read nor set here.
pub async fn operator_set_registration(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
    ApiJson(body): ApiJson<RegistrationBody>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let extension = extensions::set_registration_allowed(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &ExtensionId::from(number),
        body.allowed,
    )
    .await?;
    state.credential_cache.changed();
    Ok((no_store(), Json(extension)))
}

/// Say which of an organisation's own numbers calls from its extension show, as its own route does. A
/// number the organisation does not own is a 422.
pub async fn operator_set_outbound_caller_id(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
    ApiJson(body): ApiJson<OutboundCallerIdBody>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let extension = extensions::set_outbound_caller_id(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &ExtensionId::from(number),
        body.outbound_caller_id.as_deref(),
    )
    .await?;
    Ok((no_store(), Json(extension)))
}

/// Say which outbound flow calls placed from an organisation's extension run, as its own route does.
pub async fn operator_set_outbound_flow(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
    ApiJson(body): ApiJson<OutboundFlowBody>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let extension = extensions::set_outbound_flow(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &ExtensionId::from(number),
        body.outbound_flow_id.as_ref(),
    )
    .await?;
    Ok((no_store(), Json(extension)))
}

/// Give an organisation's extension the mailbox of its own, as its own route does: the way to turn voicemail
/// on after the extension was created without it. 409 when it already has one.
pub async fn operator_create_mailbox(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let mailbox = mailboxes::create_for_extension(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &ExtensionId::from(number),
    )
    .await?;
    Ok((StatusCode::CREATED, no_store(), Json(mailbox)))
}

/// A new password for an organisation's extension's phone, replacing the one it had, with an
/// `extensions:credentials` token. It is in this answer and nowhere else.
///
/// **`extensions:write` reaches no credential.** The route table asks for `extensions:credentials`, and the
/// write asks again: the core's [`SecretAuthority`] is decided here from the token's scopes
/// ([`operator_access::secret_authority`]), so a request that got past the table without the scope is still
/// refused, with 403 `missing_scope` naming it and recorded against the token. An operator in a console
/// session holds no token and is refused as it is inside a view of the organisation.
pub async fn operator_issue_credential(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let number = ExtensionId::from(number);
    let issued = match sip_credentials::issue(
        &state.database,
        Actor::Operator(&operator),
        operator_access::secret_authority(&operator, Scope::ExtensionsCredentials),
        &tenant,
        &number,
    )
    .await
    {
        Ok(issued) => issued,
        Err(error) => {
            return Err(
                refused_credential(&state, &operator, "POST", &tenant, &number, error).await,
            );
        }
    };
    state.credential_cache.changed();
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, extension = %issued.username, "SIP credential issued by the operator");
    Ok((StatusCode::CREATED, no_store(), Json(issued)))
}

/// The ICE servers a provisioned phone asks for before it places a call, with an `extensions:credentials`
/// token: the same `{"ice_servers": [...]}` as the signed-in user's `GET /webrtc/ice-servers`, minted by the
/// same function, with the `turns:` URIs on the organisation's first hostname.
///
/// The TURN credential is tagged `ext-<organisation id>-<extension number>`, so siphon-rtp's logs say whose
/// allocation a relay is. It cannot collide with a user's `m-<user id>` or a web call's `wc-<id>`, and the
/// organisation id keeps two organisations' extension `201` apart. It is a bearer secret until it expires, so
/// it is never cached, and a phone asks again before each call. Empty without a configured relay. An unknown
/// extension, or one of another organisation, is 404.
pub async fn operator_ice_servers(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let number = ExtensionId::from(number);
    extensions::get(&state.database, &tenant, &number).await?;
    if state.turn.is_none() {
        return Ok((no_store(), Json(IceServers::default())));
    }
    let Some(host) = hostnames::list(&state.database, &tenant)
        .await?
        .into_iter()
        .next()
    else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "no_hostname",
            "the organisation has no hostname, so there is no address for a phone to reach a relay on",
        ));
    };
    let ice_servers = super::webrtc::relay_ice_servers(
        &state,
        &format!("ext-{tenant}-{number}"),
        host.as_str(),
        jiff::Timestamp::now(),
    )
    .await?;
    Ok((no_store(), Json(IceServers { ice_servers })))
}

/// Take an organisation's extension's credential away, with an `extensions:credentials` token: its phone can no
/// longer register.
pub async fn operator_revoke_credential(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let number = ExtensionId::from(number);
    if let Err(error) = sip_credentials::revoke(
        &state.database,
        Actor::Operator(&operator),
        operator_access::secret_authority(&operator, Scope::ExtensionsCredentials),
        &tenant,
        &number,
    )
    .await
    {
        return Err(refused_credential(&state, &operator, "DELETE", &tenant, &number, error).await);
    }
    state.credential_cache.changed();
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, extension = %number, "SIP credential revoked by the operator");
    Ok((StatusCode::NO_CONTENT, no_store()))
}

/// An extension's device credentials for the operator, with an `extensions:read` token: never a password.
pub async fn operator_device_credentials(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let number = ExtensionId::from(number);
    extensions::get(&state.database, &tenant, &number).await?;
    Ok((
        no_store(),
        Json(sip_credentials::list_devices(&state.database, &tenant, &number).await?),
    ))
}

/// A credential for one more device of an organisation's extension, with an `extensions:credentials` token.
/// The password is in this answer and nowhere else. The scope is checked as for the main credential.
pub async fn operator_issue_device_credential(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number)): Path<(String, String)>,
    ApiJson(body): ApiJson<DeviceCredentialBody>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let number = ExtensionId::from(number);
    let issued = match sip_credentials::issue_device(
        &state.database,
        Actor::Operator(&operator),
        operator_access::secret_authority(&operator, Scope::ExtensionsCredentials),
        &tenant,
        &number,
        body.label,
        body.ttl_secs.map(std::time::Duration::from_secs),
    )
    .await
    {
        Ok(issued) => issued,
        Err(error) => {
            return Err(
                refused_credential(&state, &operator, "POST", &tenant, &number, error).await,
            );
        }
    };
    state.credential_cache.changed();
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, device = %issued.username, "SIP device credential issued by the operator");
    Ok((StatusCode::CREATED, no_store(), Json(issued)))
}

/// Take one device's credential away, with an `extensions:credentials` token.
pub async fn operator_revoke_device_credential(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, number, credential_id)): Path<(String, String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let number = ExtensionId::from(number);
    if let Err(error) = sip_credentials::revoke_device(
        &state.database,
        Actor::Operator(&operator),
        operator_access::secret_authority(&operator, Scope::ExtensionsCredentials),
        &tenant,
        &number,
        &credential_id,
    )
    .await
    {
        return Err(refused_credential(&state, &operator, "DELETE", &tenant, &number, error).await);
    }
    state.credential_cache.changed();
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, extension = %number, credential = %credential_id, "SIP device credential revoked by the operator");
    Ok((StatusCode::NO_CONTENT, no_store()))
}

/// The answer to a credential write the core refused, recording a refusal for a missing scope in the
/// deployment's audit log against the token.
async fn refused_credential(
    state: &AppState,
    operator: &siphon_pbx_core::operators::SessionOperator,
    method: &str,
    tenant: &TenantId,
    number: &ExtensionId,
    error: Error,
) -> crate::error::ApiError {
    if let Error::NeedsSecretScope(scope) = &error {
        operator_access::record_secret_refusal(
            state,
            operator,
            &format!("{method} /operator/organisations/{tenant}/extensions/{number}/credential"),
            scope,
        )
        .await;
    }
    error.into()
}
