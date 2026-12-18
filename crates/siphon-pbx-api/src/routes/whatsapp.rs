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
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::trunks::Password;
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

/// What binding a number may carry: the SIP password Meta issued for it, which lets the number place calls
/// to WhatsApp users and not only take them. Write-only: it is sealed and never returned, only whether one is
/// held (`has_password`).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BindBody {
    #[serde(default)]
    password: Option<Password>,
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

/// Bind one of the organisation's own numbers to take WhatsApp calls, optionally storing the SIP password Meta
/// issued for it so the number can place calls too. The body is optional: none binds the number and keeps any
/// password it holds; `{"password": "..."}` stores (or replaces) one. Accepted again for a number already
/// bound.
///
/// [`Acting`]: an ordinary change, so an operator acting as the organisation may bind a number, recorded
/// against them, but **may not set a password** (a stored secret would outlive the session). Refused on a
/// deployment that takes no WhatsApp calls (409), for a number the organisation does not own, that is no number,
/// or a password that cannot be stored (422), for a password with no master key to seal it (409), and for a
/// number another organisation has bound (409). **A malformed body is refused without echoing it**, since it may
/// hold the password.
pub async fn bind(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
    Path(number): Path<String>,
    body: Bytes,
) -> ApiResult<Json<WhatsAppNumber>> {
    if !state.whatsapp.is_enabled() {
        return Err(not_enabled());
    }
    let password = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<BindBody>(&body)
            .map_err(|_| {
                ApiError::new(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "invalid_body",
                    "the body is empty or {\"password\": \"...\"}",
                )
            })?
            .password
    };
    if password.is_some() {
        acting.may_set_a_secret()?;
    }
    let organisation = acting.organisation();
    let bound = whatsapp::bind(
        &state.database,
        acting.audit_actor(),
        acting.secret_authority(),
        state.master_key.as_deref(),
        organisation,
        &number,
        password.as_ref(),
    )
    .await?;
    // The number and the fact of a password, never the password.
    tracing::info!(
        organisation = %organisation,
        number = %bound.number,
        has_password = bound.has_password,
        "WhatsApp number bound"
    );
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
