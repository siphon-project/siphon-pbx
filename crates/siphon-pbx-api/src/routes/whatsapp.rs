//! WhatsApp Business Calling: `/whatsapp` for an organisation.
//!
//! The deployment says whether it takes WhatsApp calls at all (Meta's networks are configured), and the
//! organisation's administrator binds the numbers it owns that Meta delivers calls for, because they hold
//! the business account that points Meta at this deployment. A number is the organisation's own (it is in
//! its list of numbers) and unique across the deployment (`siphon_pbx_core::whatsapp`).
//!
//! Binding is refused where it could do nothing, on a deployment that takes no WhatsApp calls, with a code
//! of its own rather than stored. Taking a number away is always accepted.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Serialize;
use siphon_pbx_core::whatsapp::{self, WhatsAppNumber};
use siphon_pbx_core::{hostnames, tenants};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::Acting;

/// The port Meta is pointed at: the deployment's public SIP TLS listener, which is the TLS proxy's.
pub const SIP_TLS_PORT: u16 = 5061;

/// The deployment as a WhatsApp Business Calling endpoint, and this organisation's numbers on it.
#[derive(Debug, Serialize)]
pub struct WhatsAppConnection {
    /// Whether this deployment takes WhatsApp calls at all: Meta's networks are configured.
    pub enabled: bool,
    /// The port of the SIP TLS listener Meta is pointed at.
    pub port: u16,
    /// The organisation's hostnames, which the TLS listener has a certificate for: what the business
    /// number's SIP server is set to on Meta's side, the first being the one to use.
    pub hostnames: Vec<String>,
    /// The organisation's SIP domain, when it has one.
    pub sip_domain: Option<String>,
    /// The numbers the organisation takes WhatsApp calls on.
    pub numbers: Vec<WhatsAppNumber>,
}

/// Refused because this deployment names no network of Meta's, so a number bound could never be called.
fn not_enabled() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "whatsapp_not_enabled",
        "this deployment does not take WhatsApp calls: it needs SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS and the WhatsApp layer first",
    )
}

/// The organisation's WhatsApp connection: whether the deployment takes WhatsApp calls, where Meta is
/// pointed, and its numbers.
pub async fn connection(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
) -> ApiResult<Json<WhatsAppConnection>> {
    let organisation = acting.organisation();
    Ok(Json(WhatsAppConnection {
        enabled: state.whatsapp.is_enabled(),
        port: SIP_TLS_PORT,
        hostnames: hostnames::list(&state.database, organisation)
            .await?
            .iter()
            .map(ToString::to_string)
            .collect(),
        sip_domain: tenants::sip_domain(&state.database, organisation).await?,
        numbers: whatsapp::list(&state.database, organisation).await?,
    }))
}

/// Bind one of the organisation's own numbers to take WhatsApp calls. Accepted again for a number already
/// bound, which changes nothing.
///
/// [`Acting`]: an ordinary change, so an operator acting as the organisation may make it, recorded against
/// them. Refused on a deployment that takes no WhatsApp calls (409), for a number the organisation does not
/// own or that is no number (422), and for one another organisation has bound (409).
pub async fn bind(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
    Path(number): Path<String>,
) -> ApiResult<Json<WhatsAppNumber>> {
    if !state.whatsapp.is_enabled() {
        return Err(not_enabled());
    }
    let organisation = acting.organisation();
    let bound =
        whatsapp::bind(&state.database, acting.audit_actor(), organisation, &number).await?;
    tracing::info!(organisation = %organisation, number = %bound.number, "WhatsApp number bound");
    Ok(Json(bound))
}

/// Stop taking WhatsApp calls on a number; it stays the organisation's own.
///
/// [`Acting`], not `Destroying`, for the reason a Teams line's unbinding is: nothing is lost that the audit
/// log does not hold, and binding the number again restores it.
pub async fn unbind(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
    Path(number): Path<String>,
) -> ApiResult<StatusCode> {
    let organisation = acting.organisation();
    whatsapp::unbind(&state.database, acting.audit_actor(), organisation, &number).await?;
    tracing::info!(organisation = %organisation, number = %number, "WhatsApp number unbound");
    Ok(StatusCode::NO_CONTENT)
}
