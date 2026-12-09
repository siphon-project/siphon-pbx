//! Arnacon: `/arnacon` for an organisation and `/operator/arnacon` for the operator.
//!
//! The sponsor's phone app calls over HTTPS and a WebRTC data channel instead of SIP, and siphon-sip will
//! terminate that protocol on one app listener. An organisation's administrator binds each app identity to
//! one of its extensions (`siphon_pbx_core::arnacon`), as it binds a Teams user.
//!
//! **Calls are not wired to these bindings yet**: this is the data model, the API and the console. A binding
//! is refused where it could do nothing (a deployment with no app listener domain), and an identity another
//! extension already holds, in this organisation or any other, is refused with a code of its own. Taking a
//! binding away is always accepted.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::Serialize;
use siphon_pbx_core::arnacon::{self, ArnaconLine, NewArnaconLine};
use siphon_pbx_core::arnacon_config::ArnaconConfig;
use siphon_pbx_core::error::Error;

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator};

/// The deployment as an Arnacon app endpoint: what the operator console shows.
#[derive(Debug, Serialize)]
pub struct ArnaconDeployment {
    /// Whether this deployment is an Arnacon endpoint at all: an app listener domain is configured.
    pub enabled: bool,
    /// The SIP domain of the app listener, which an identity is routed under as `sip:<identity>@<domain>`.
    /// `None` when not enabled.
    pub domain: Option<String>,
}

impl ArnaconDeployment {
    fn of(config: &ArnaconConfig) -> Self {
        Self {
            enabled: config.is_enabled(),
            domain: config.domain(),
        }
    }
}

/// An organisation's Arnacon connection, as its administrator reads it.
#[derive(Debug, Serialize)]
pub struct ArnaconConnection {
    #[serde(flatten)]
    pub deployment: ArnaconDeployment,
    /// Its extensions that an app identity calls as, by extension number.
    pub lines: Vec<ArnaconLine>,
}

/// Refused because this deployment is no Arnacon endpoint, so a binding could reach nothing.
fn not_enabled() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "arnacon_not_enabled",
        "this deployment is not an Arnacon endpoint: it needs SIPHON_PBX_ARNACON_DOMAIN first",
    )
}

/// Refused because another extension already holds the identity. An identity is one extension's across the
/// whole deployment, so the holder may be in another organisation.
fn identity_taken(message: String) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, "arnacon_identity_taken", message)
}

/// The deployment as an Arnacon endpoint.
pub async fn operator_status(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> Json<ArnaconDeployment> {
    Json(ArnaconDeployment::of(&state.arnacon))
}

/// The organisation's Arnacon connection: the deployment's domain and its own lines.
pub async fn connection(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
) -> ApiResult<Json<ArnaconConnection>> {
    let lines = arnacon::list(&state.database, acting.organisation()).await?;
    Ok(Json(ArnaconConnection {
        deployment: ArnaconDeployment::of(&state.arnacon),
        lines,
    }))
}

/// Bind one of the organisation's extensions to an app identity, replacing what it had.
///
/// [`Acting`]: an ordinary change, so an operator acting as the organisation may make it, recorded against
/// them. Refused on a deployment that is no Arnacon endpoint, and when another extension holds the identity.
pub async fn bind(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<NewArnaconLine>,
) -> ApiResult<Json<ArnaconLine>> {
    if !state.arnacon.is_enabled() {
        return Err(not_enabled());
    }
    let organisation = acting.organisation();
    let line = arnacon::bind(
        &state.database,
        acting.audit_actor(),
        organisation,
        &number,
        &body,
    )
    .await
    .map_err(|error| match error {
        Error::Conflict(message) => identity_taken(message),
        other => ApiError::from(other),
    })?;
    // An identity it replaced has its app sessions ended, on this node now and on the others within a sync.
    state.credential_cache.changed();
    tracing::info!(organisation = %organisation, extension = %number, "Arnacon line bound");
    Ok(Json(line))
}

/// Take an extension's Arnacon line away; the app identity is untouched.
///
/// [`Acting`], not `Destroying`, for the reason a Teams line's is: nothing is lost that the audit log does
/// not hold, and binding the same identity again restores it. Accepted on any deployment.
pub async fn unbind(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
    Path(number): Path<String>,
) -> ApiResult<StatusCode> {
    let organisation = acting.organisation();
    arnacon::unbind(&state.database, acting.audit_actor(), organisation, &number).await?;
    // Its app sessions end, on this node now and on the others within a sync.
    state.credential_cache.changed();
    tracing::info!(organisation = %organisation, extension = %number, "Arnacon line unbound");
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_deployment_is_enabled_by_its_domain_alone() {
        let off = ArnaconDeployment::of(&ArnaconConfig::default());
        assert!(!off.enabled);
        assert_eq!(off.domain, None);
        let blank = ArnaconDeployment::of(&ArnaconConfig {
            domain: Some("  ".to_owned()),
            ..Default::default()
        });
        assert!(!blank.enabled);
        let on = ArnaconDeployment::of(&ArnaconConfig {
            domain: Some(" Apps.Example.com ".to_owned()),
            ..Default::default()
        });
        assert!(on.enabled);
        assert_eq!(on.domain.as_deref(), Some("apps.example.com"));
    }
}
