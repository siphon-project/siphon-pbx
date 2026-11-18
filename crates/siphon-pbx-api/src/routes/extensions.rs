//! `/extensions`, and the SIP credentials their phones register with.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderValue, StatusCode};
use axum::response::IntoResponse;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::extensions::{self, CallForwarding, Extension, ExtensionUpdate, NewExtension};
use siphon_pbx_core::ims_registrations::{self, LineRegistrations};
use siphon_pbx_core::mailboxes::{self, Mailbox};
use siphon_pbx_core::registrations::{self, ExtensionRegistration};
use siphon_pbx_core::sip_credentials::{self, CredentialState};
use siphon_pbx_core::{FlowId, UserId};
use siphon_pbx_flow::ids::ExtensionId;

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying, HandlingASecret, MembersToo};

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
        &user.tenant_id,
        &number,
    )
    .await?;
    state.credential_cache.changed();
    tracing::info!(organisation = %user.tenant_id, extension = %number, "SIP credential revoked");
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
