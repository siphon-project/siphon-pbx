//! Microsoft Teams Direct Routing: `/teams` for an organisation, `/operator/teams` and an organisation's
//! `teams-label` for the operator.
//!
//! Who does what, and why:
//! - **The operator** gives an organisation its subdomain label (`<label>.<base>`), because the name has to
//!   be in DNS and covered by the SBC certificate, neither of which an organisation controls.
//! - **The organisation's administrator** binds its own extensions to the E.164 numbers of its Teams users,
//!   because they hold the Teams tenant, and a number they bind can only ever reach their own extensions
//!   (`siphon_pbx_core::teams`).
//!
//! Neither is accepted where it could do nothing: a label on a deployment that is no Teams SBC, or a line in
//! an organisation that has no label (or on such a deployment), is refused with a code of its own rather than
//! stored. Taking either away is always accepted.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::config::TeamsConfig;
use siphon_pbx_core::teams::{self, NewTeamsLine, TeamsLine};
use siphon_pbx_core::tenants::{self, Tenant};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::routes::operator::organisation_id;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator};

/// The deployment as a Teams Direct Routing SBC: what the operator console shows, and what the carrier
/// trunk in the carrier's own Microsoft 365 tenant is made from.
#[derive(Debug, Serialize)]
pub struct TeamsDeployment {
    /// Whether this deployment is a Teams SBC at all: an SBC FQDN is configured.
    pub enabled: bool,
    /// The SBC's base FQDN, the carrier trunk Microsoft sends OPTIONS to. `None` when not enabled.
    pub sbc_fqdn: Option<String>,
    /// The port of the Teams listener, the carrier trunk's `-SIPSignalingPort`.
    pub port: u16,
}

impl TeamsDeployment {
    fn of(config: &TeamsConfig) -> Self {
        Self {
            enabled: config.is_enabled(),
            sbc_fqdn: config.sbc_fqdn(),
            port: config.port,
        }
    }
}

/// An organisation's Teams connection, as its administrator reads it.
#[derive(Debug, Serialize)]
pub struct TeamsConnection {
    #[serde(flatten)]
    pub deployment: TeamsDeployment,
    /// The organisation's subdomain label, once the operator has given it one.
    pub label: Option<String>,
    /// The derived trunk the organisation is in Teams, `<label>.<base>`: what its Microsoft 365 tenant adds
    /// as a domain and to a voice route. `None` until both the label and the base exist.
    pub fqdn: Option<String>,
    /// Its extensions that ring a Teams user, by extension number.
    pub lines: Vec<TeamsLine>,
}

/// `<label>.<base>`, when there is both.
fn derived_trunk(label: Option<&str>, base: Option<&str>) -> Option<String> {
    Some(format!("{}.{}", label?, base?))
}

/// Refused because this deployment is no Teams SBC, so the setting asked for could reach nothing.
fn not_enabled() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "teams_not_enabled",
        "this deployment is not a Microsoft Teams SBC: it needs SIPHON_PBX_TEAMS_SBC_FQDN and the Teams layer first",
    )
}

/// Refused because the organisation has no Teams subdomain, so no call from or to Teams can reach it.
fn not_connected() -> ApiError {
    ApiError::new(
        StatusCode::CONFLICT,
        "teams_not_connected",
        "this organisation is not connected to Microsoft Teams yet: ask your operator to give it a Teams subdomain",
    )
}

// ── the operator ────────────────────────────────────────────────────────────────────────────────────

/// The deployment as a Teams SBC.
pub async fn operator_status(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
) -> Json<TeamsDeployment> {
    Json(TeamsDeployment::of(&state.teams))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamsLabelBody {
    teams_label: String,
}

/// Give an organisation its Teams subdomain label, replacing the one it had. Refused on a deployment that
/// is no Teams SBC (there would be no `<base>` to be a subdomain of), and when another organisation holds
/// the label.
pub async fn set_label(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<TeamsLabelBody>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    if !state.teams.is_enabled() {
        return Err(not_enabled());
    }
    tenants::set_teams_label(&state.database, &operator, &tenant, Some(&body.teams_label)).await?;
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, "Teams label set");
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

/// Take an organisation's Teams subdomain label away: calls from Teams for it are nobody's from then on.
/// Its Teams lines are kept, so giving the label back restores them. Accepted on any deployment.
pub async fn clear_label(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<Tenant>> {
    let tenant = organisation_id(&id)?;
    tenants::set_teams_label(&state.database, &operator, &tenant, None).await?;
    tracing::info!(organisation = %tenant, operator = %operator.operator_id, "Teams label cleared");
    Ok(Json(tenants::get(&state.database, &tenant).await?))
}

// ── the organisation ────────────────────────────────────────────────────────────────────────────────

/// The organisation's Teams connection: the deployment's SBC, its own derived trunk, and its lines.
pub async fn connection(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
) -> ApiResult<Json<TeamsConnection>> {
    let organisation = acting.organisation();
    let deployment = TeamsDeployment::of(&state.teams);
    let label = tenants::teams_label(&state.database, organisation).await?;
    let fqdn = derived_trunk(label.as_deref(), deployment.sbc_fqdn.as_deref());
    let lines = teams::list(&state.database, organisation).await?;
    Ok(Json(TeamsConnection {
        deployment,
        label,
        fqdn,
        lines,
    }))
}

/// Bind one of the organisation's extensions to a Teams user's number, replacing what it had.
///
/// [`Acting`]: an ordinary change, so an operator acting as the organisation may make it, recorded against
/// them. Refused on a deployment that is no Teams SBC and in an organisation without a Teams subdomain,
/// since neither could ever ring the line.
pub async fn bind(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
    Path(number): Path<String>,
    ApiJson(body): ApiJson<NewTeamsLine>,
) -> ApiResult<Json<TeamsLine>> {
    if !state.teams.is_enabled() {
        return Err(not_enabled());
    }
    let organisation = acting.organisation();
    if tenants::teams_label(&state.database, organisation)
        .await?
        .is_none()
    {
        return Err(not_connected());
    }
    let line = teams::bind(
        &state.database,
        acting.audit_actor(),
        organisation,
        &number,
        &body,
    )
    .await?;
    tracing::info!(organisation = %organisation, extension = %number, "Teams line bound");
    Ok(Json(line))
}

/// Take an extension's Teams line away; the Teams user is untouched.
///
/// [`Acting`], not `Destroying`, deliberately: nothing is lost that the audit log does not hold, binding the
/// same number again restores it, and a [`bind`] (which an operator may make) already replaces a line. A
/// carve-out here would refuse an operator only the long way round of what they may do directly.
pub async fn unbind(
    State(state): State<AppState>,
    acting: Acting<section::Integrations>,
    Path(number): Path<String>,
) -> ApiResult<StatusCode> {
    let organisation = acting.organisation();
    teams::unbind(&state.database, acting.audit_actor(), organisation, &number).await?;
    tracing::info!(organisation = %organisation, extension = %number, "Teams line unbound");
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_derived_trunk_is_the_label_under_the_base_and_nothing_without_either() {
        assert_eq!(
            derived_trunk(Some("office"), Some("sbc.example.com")).as_deref(),
            Some("office.sbc.example.com")
        );
        assert_eq!(derived_trunk(None, Some("sbc.example.com")), None);
        assert_eq!(derived_trunk(Some("office"), None), None);
    }

    #[test]
    fn the_deployment_is_enabled_by_its_sbc_fqdn_alone() {
        let off = TeamsDeployment::of(&TeamsConfig::default());
        assert!(!off.enabled);
        assert_eq!(off.sbc_fqdn, None);
        let on = TeamsDeployment::of(&TeamsConfig {
            sbc_fqdn: Some(" SBC.example.com ".to_owned()),
            ..TeamsConfig::default()
        });
        assert!(on.enabled);
        assert_eq!(on.sbc_fqdn.as_deref(), Some("sbc.example.com"));
        assert_eq!(on.port, 5068);
    }
}
