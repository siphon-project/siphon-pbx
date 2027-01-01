//! `/trunks`: the organisation's trunks. A trunk's password is write-only: it comes in a body and
//! never goes out in one, and no answer here may be cached.
//!
//! Creating, changing and deleting one all ask for the trunk hosts to be resolved again
//! ([`siphon_pbx_core::trunk_hosts`]), and asks siphon-sip to re-read the trunks and carriers siphon-pbx
//! serves it ([`siphon_pbx_core::system::refresh`]), so a saved trunk is live at once rather than on the
//! next poll, and asks this node to decide again which trunks it registers
//! ([`siphon_pbx_core::trunk_ownership`]). None of them can fail the write.
//! A trunk whose host is a DNS name is recognised as a configured
//! peer only once that name's addresses are known, and editing the trunk is the first thing an operator
//! reaches for, so making them wait out the interval is the one delay they would notice. It is a nudge,
//! not a lookup: nothing resolves in a request's path either.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use serde::Serialize;
use siphon_pbx_core::TrunkId;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::error::Error;
use siphon_pbx_core::operator_tokens::Scope;
use siphon_pbx_core::registrations::{self, TrunkRegistration};
use siphon_pbx_core::system::sip_admin::GatewayGroup;
use siphon_pbx_core::tenants;
use siphon_pbx_core::trunks::{self, Authentication, Direction, TrunkSettings, Written};

use super::operator::organisation_id;
use super::operator_system::Reading;
use crate::AppState;
use crate::error::ApiResult;
use crate::operator_access;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};

/// The header every trunk answer carries: a trunk is the organisation's account with a carrier, not
/// something for a cache to keep.
fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// What every write to a trunk asks for afterwards: the trunk hosts resolved again, siphon-sip to re-read
/// the trunks and carriers siphon-pbx serves it ([`siphon_pbx_core::system::refresh`]), and this node to
/// decide again now which trunks it registers, so a trunk that started registering is taken at once rather
/// than at the next heartbeat (that beat refreshes siphon-sip again if it changed what this node serves).
/// Nudges, so none of them can block the save or fail it. Every other live node is asked for the same nudges
/// in the background ([`crate::cluster_trunks`]), so the trunk applies cluster-wide within a request's time
/// rather than at each node's next heartbeat. One function, so the console's routes and the operator's
/// cannot drift apart.
fn changed(state: &AppState) {
    crate::cluster_trunks::nudge_here(state);
    crate::cluster_trunks::announce(state);
}

/// The organisation's trunks, by name. Whether each has a password, never the password.
pub async fn list(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
) -> ApiResult<impl IntoResponse> {
    let trunks = trunks::list(&state.database, acting.organisation()).await?;
    Ok((no_store(), Json(trunks)))
}

pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let trunk = trunks::get(&state.database, acting.organisation(), &TrunkId::new(id)).await?;
    Ok((no_store(), Json(trunk)))
}

/// The outbound-registration state of the organisation's registering trunks, by trunk. The Trunks
/// page polls this; a trunk not in the answer has reported no state yet.
pub async fn registrations(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
) -> ApiResult<impl IntoResponse> {
    let states: Vec<TrunkRegistration> =
        registrations::list_trunks(&state.database, acting.organisation()).await?;
    Ok((no_store(), Json(states)))
}

/// What this node's siphon-sip makes of a trunk's carrier, from its OPTIONS probes.
#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TrunkHealthState {
    /// At least one of the trunk's destinations answers its probes.
    Healthy,
    /// siphon-sip built the trunk's destinations, none answers yet and at least one has not had a probe
    /// answer since it was built: a trunk just saved, or any trunk just after siphon-sip started, until its
    /// first probe round trip. A destination that never answers goes down on its first failed probe.
    Checking,
    /// siphon-sip built the trunk's destinations and none of them answers.
    Down,
    /// siphon-sip has no destination for the trunk although it serves the trunk as a carrier, which is
    /// what a host that does not resolve looks like: a row it cannot build is not reported at all.
    NoAddress,
    /// The trunk is inbound only, so siphon-sip never places a call through it and never probes it.
    NotServed,
}

/// One trunk's health. The counts are `null` when siphon-sip reported no group for the trunk, which is
/// not the same as a group that reports zero.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct TrunkHealth {
    pub trunk_id: TrunkId,
    pub state: TrunkHealthState,
    /// Destinations currently answering.
    pub up: Option<u32>,
    /// Destinations siphon-sip built.
    pub total: Option<u32>,
    /// The most OPTIONS in a row a destination has missed.
    pub checks_missed: Option<u32>,
    /// How many misses mark a destination down.
    pub failure_threshold: Option<u32>,
}

/// One trunk's health from the gateway group siphon-sip reports for it, if it reports one.
///
/// **An outbound-capable trunk with no group is `NoAddress`, not unknown.** Every outbound and both-way
/// trunk is served to siphon-sip as a gateway ([`crate::internal`]'s carrier list), so siphon-sip either
/// builds the group or rejects the row; the one rejection that leaves the trunk perfectly configured is a
/// host that does not resolve, and siphon-sip reports a rejected row nowhere. The same reading is wrong for
/// the moment between saving a trunk and siphon-sip's next read of the carrier list, which is why a save
/// asks it to refresh at once. An inbound-only trunk is never served, so for it absence is the normal case.
fn health_of(trunk_id: TrunkId, direction: Direction, group: Option<&GatewayGroup>) -> TrunkHealth {
    let (state, up, total, checks_missed, failure_threshold) = match (direction, group) {
        (Direction::Inbound, _) => (TrunkHealthState::NotServed, None, None, None, None),
        (_, None) => (TrunkHealthState::NoAddress, None, None, None, None),
        (_, Some(group)) => {
            let state = if group.total == 0 {
                TrunkHealthState::NoAddress
            } else if group.up > 0 {
                TrunkHealthState::Healthy
            } else if group.awaiting_first_probe() {
                TrunkHealthState::Checking
            } else {
                TrunkHealthState::Down
            };
            (
                state,
                Some(group.up),
                Some(group.total),
                Some(group.checks_missed()),
                Some(group.failure_threshold),
            )
        }
    };
    TrunkHealth {
        trunk_id,
        state,
        up,
        total,
        checks_missed,
        failure_threshold,
    }
}

/// The health of the organisation's trunks, as siphon-sip's OPTIONS probes see their carriers.
///
/// **This node's view:** every node's siphon-sip probes on its own, so another node may see a carrier
/// differently. Only groups named by one of THIS organisation's trunk ids are read, so another
/// organisation's group and the Teams group in the same admin answer never reach the caller. When the admin
/// API is not configured or does not answer, the reading says so with its reason rather than a state.
pub async fn health(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
) -> ApiResult<impl IntoResponse> {
    let trunks = trunks::list(&state.database, acting.organisation()).await?;
    let reading: Reading<Vec<TrunkHealth>> = match &state.sip_admin {
        None => Reading::not_configured(),
        Some(admin) => match admin.gateways().await {
            Ok(groups) => Reading::read(
                trunks
                    .into_iter()
                    .map(|trunk| {
                        let group = groups.iter().find(|group| group.name == trunk.id.as_str());
                        health_of(trunk.id, trunk.direction, group)
                    })
                    .collect(),
            ),
            Err(error) => {
                tracing::warn!(%error, "siphon-sip's gateway health could not be read");
                Reading::unavailable(error)
            }
        },
    };
    Ok((no_store(), Json(reading)))
}

/// Create a trunk. A digest trunk's password is sealed under the master key, so without one the trunk
/// is refused.
pub async fn create(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
    ApiJson(body): ApiJson<TrunkSettings>,
) -> ApiResult<impl IntoResponse> {
    // A digest trunk is created with a password, so an operator acting as the organisation can add one
    // recognised by its source network and not one that authenticates.
    if body.authentication == Authentication::Digest {
        acting.may_set_a_secret()?;
    }
    let created = trunks::create(
        &state.database,
        acting.audit_actor(),
        acting.secret_authority(),
        acting.organisation(),
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    changed(&state);
    Ok((StatusCode::CREATED, no_store(), Json(created)))
}

/// Change a trunk. A digest trunk sent without a password, or with an empty one, keeps the one it has.
pub async fn update(
    State(state): State<AppState>,
    acting: Acting<section::Trunks>,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<TrunkSettings>,
) -> ApiResult<impl IntoResponse> {
    let id = TrunkId::new(id);
    // Sending a password is refused to an operator here, from the body alone. A trunk that already holds
    // one is refused to an operator as a whole by the core write, against the row it locks: its host, port
    // and transport are where that password is sent, and clearing it by moving to authentication by IP is
    // a change to it like any other. A trunk holding no password stays fixable from inside the
    // organisation.
    if body.password.is_some() {
        acting.may_set_a_secret()?;
    }
    let updated = trunks::update(
        &state.database,
        acting.audit_actor(),
        acting.secret_authority(),
        acting.organisation(),
        state.master_key.as_deref(),
        &id,
        &body,
    )
    .await?;
    changed(&state);
    Ok((no_store(), Json(updated)))
}

/// Delete a trunk, its password and its source networks with it.
pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Trunks>,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    trunks::delete(
        &state.database,
        Actor::User(&user),
        &user.tenant_id,
        &TrunkId::new(id),
    )
    .await?;
    changed(&state);
    Ok((StatusCode::NO_CONTENT, no_store()))
}

/// A trunk as the operator reads it: the trunk, and where its outbound registration stands over every live
/// node ([`registrations::summarise`]). Read-only, and only in the operator's reads.
#[derive(Serialize)]
struct OperatorTrunk {
    #[serde(flatten)]
    trunk: trunks::Trunk,
    registration: registrations::RegistrationSummary,
}

fn with_registration(trunk: trunks::Trunk, reports: &[TrunkRegistration]) -> OperatorTrunk {
    let own: Vec<&TrunkRegistration> = reports
        .iter()
        .filter(|report| report.trunk_id == trunk.id)
        .collect();
    let registration = registrations::summarise(trunk.registers, &own);
    OperatorTrunk {
        trunk,
        registration,
    }
}

/// An organisation's trunks, for the operator: from the console or with a `trunks:read` token. As the
/// organisation's own list answers, for an organisation that exists, each with its registration; an unknown
/// one is a 404, not an empty list.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    let reports = registrations::list_trunks(&state.database, &tenant).await?;
    let listed: Vec<OperatorTrunk> = trunks::list(&state.database, &tenant)
        .await?
        .into_iter()
        .map(|trunk| with_registration(trunk, &reports))
        .collect();
    Ok((no_store(), Json(listed)))
}

/// One of an organisation's trunks, for the operator, with its registration.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path((id, trunk_id)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    let trunk = trunks::get(&state.database, &tenant, &TrunkId::new(trunk_id)).await?;
    let reports = registrations::list_trunks(&state.database, &tenant).await?;
    Ok((no_store(), Json(with_registration(trunk, &reports))))
}

/// Set an organisation's trunk of this name to exactly the body: created (201) when it has none, changed
/// (200) when it has one, from the console or with a `trunks:write` token. Idempotent by the name.
///
/// **A password is a secret and needs more than `trunks:write`.** A body that sets one, and any change that
/// moves a trunk holding one or clears its password, is refused with 403 `missing_scope` unless the token
/// also carries `trunks:secrets`; that refusal is recorded in the deployment's audit log against the token
/// (a refusal that is not a route's scope is not otherwise seen by `operator_access`). The write itself,
/// its checks and its audit entry in the organisation's own log are [`trunks::put_by_name`]'s, which is
/// [`create`] and [`update`] composed: there is one implementation of a trunk write.
pub async fn operator_put(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, name)): Path<(String, String)>,
    ApiJson(body): ApiJson<TrunkSettings>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    let secrets = operator_access::secret_authority(&operator, Scope::TrunksSecrets);
    let (trunk, written) = match trunks::put_by_name(
        &state.database,
        Actor::Operator(&operator),
        secrets,
        &tenant,
        state.master_key.as_deref(),
        &name,
        &body,
    )
    .await
    {
        Ok(done) => done,
        Err(error @ Error::NeedsSecretScope(scope)) => {
            operator_access::record_secret_refusal(
                &state,
                &operator,
                &format!("PUT /operator/organisations/{tenant}/trunks/by-name/{name}"),
                scope,
            )
            .await;
            return Err(error.into());
        }
        Err(error) => return Err(error.into()),
    };
    changed(&state);
    tracing::info!(
        organisation = %tenant,
        operator = %operator.operator_id,
        trunk = %trunk.id,
        created = written == Written::Created,
        "an organisation's trunk was set by the operator"
    );
    let status = match written {
        Written::Created => StatusCode::CREATED,
        Written::Updated => StatusCode::OK,
    };
    Ok((status, no_store(), Json(trunk)))
}

/// Delete an organisation's trunk, its password and its source networks with it, from the console or with
/// a `trunks:write` token. Recorded in the organisation's own audit log as the operator.
pub async fn operator_delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path((id, trunk_id)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation_id(&id)?;
    tenants::get(&state.database, &tenant).await?;
    trunks::delete(
        &state.database,
        Actor::Operator(&operator),
        &tenant,
        &TrunkId::new(trunk_id),
    )
    .await?;
    changed(&state);
    Ok((StatusCode::NO_CONTENT, no_store()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::system::sip_admin::{DestinationState, GatewayDestination};

    fn group(up: u32, total: u32, missed: u32) -> GatewayGroup {
        GatewayGroup {
            name: "t".to_owned(),
            up,
            total,
            failure_threshold: 3,
            destinations: (0..total)
                .map(|_| GatewayDestination {
                    uri: "sip:carrier.test:5060".to_owned(),
                    healthy: up > 0,
                    checks_missed: missed,
                    state: None,
                })
                .collect(),
        }
    }

    fn state_of(direction: Direction, group: Option<&GatewayGroup>) -> TrunkHealthState {
        health_of(TrunkId::new("t".to_owned()), direction, group).state
    }

    #[test]
    fn a_group_with_a_destination_answering_is_healthy() {
        assert_eq!(
            state_of(Direction::Both, Some(&group(1, 2, 0))),
            TrunkHealthState::Healthy
        );
    }

    #[test]
    fn a_group_with_destinations_and_none_answering_is_down_with_its_misses() {
        let down = health_of(
            TrunkId::new("t".to_owned()),
            Direction::Outbound,
            Some(&group(0, 1, 2)),
        );
        assert_eq!(down.state, TrunkHealthState::Down);
        assert_eq!(down.checks_missed, Some(2));
        assert_eq!(down.failure_threshold, Some(3));
    }

    #[test]
    fn a_group_none_of_whose_destinations_has_answered_a_probe_yet_is_checking_not_down() {
        let mut waiting = group(0, 2, 0);
        waiting.destinations[0].state = Some(DestinationState::Unknown);
        waiting.destinations[1].state = Some(DestinationState::Down);
        assert_eq!(
            state_of(Direction::Both, Some(&waiting)),
            TrunkHealthState::Checking
        );
        // Positive control: once the last unknown destination has failed its first probe the trunk is down.
        waiting.destinations[0].state = Some(DestinationState::Down);
        assert_eq!(
            state_of(Direction::Both, Some(&waiting)),
            TrunkHealthState::Down
        );
        // And a destination that answers makes it healthy whatever the others are.
        let mut answering = group(1, 2, 0);
        answering.destinations[1].state = Some(DestinationState::Unknown);
        assert_eq!(
            state_of(Direction::Outbound, Some(&answering)),
            TrunkHealthState::Healthy
        );
    }

    #[test]
    fn a_group_with_no_destinations_and_a_missing_group_both_mean_no_address() {
        assert_eq!(
            state_of(Direction::Both, Some(&group(0, 0, 0))),
            TrunkHealthState::NoAddress
        );
        assert_eq!(
            state_of(Direction::Outbound, None),
            TrunkHealthState::NoAddress
        );
    }

    #[test]
    fn an_inbound_only_trunk_is_not_served_whatever_siphon_sip_reports() {
        assert_eq!(
            state_of(Direction::Inbound, None),
            TrunkHealthState::NotServed
        );
        assert_eq!(
            state_of(Direction::Inbound, Some(&group(1, 1, 0))),
            TrunkHealthState::NotServed
        );
    }
}
