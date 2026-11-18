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
use siphon_pbx_core::registrations::{self, TrunkRegistration};
use siphon_pbx_core::system::sip_admin::GatewayGroup;
use siphon_pbx_core::trunks::{self, Authentication, Direction, TrunkSettings};

use super::operator_system::Reading;
use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, Destroying};

/// The header every trunk answer carries: a trunk is the organisation's account with a carrier, not
/// something for a cache to keep.
fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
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
        acting.organisation(),
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    state.trunk_hosts.resolve_soon();
    // And siphon-sip re-reads the trunks and carriers siphon-pbx serves it, rather than waiting out its
    // poll. A nudge, so this cannot block the save or fail it: see `system::refresh`.
    state.provisioning_refresh.refresh_soon();
    // And this node decides again now which trunks it registers, so a trunk that started registering is
    // taken at once rather than at the next heartbeat; that beat refreshes siphon-sip again if it changed
    // what this node serves.
    state.trunk_ownership.beat_soon();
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
        acting.organisation(),
        state.master_key.as_deref(),
        &id,
        &body,
    )
    .await?;
    state.trunk_hosts.resolve_soon();
    // And siphon-sip re-reads the trunks and carriers siphon-pbx serves it, rather than waiting out its
    // poll. A nudge, so this cannot block the save or fail it: see `system::refresh`.
    state.provisioning_refresh.refresh_soon();
    // And this node decides again now which trunks it registers, so a trunk that started registering is
    // taken at once rather than at the next heartbeat; that beat refreshes siphon-sip again if it changed
    // what this node serves.
    state.trunk_ownership.beat_soon();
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
    state.trunk_hosts.resolve_soon();
    // And siphon-sip re-reads the trunks and carriers siphon-pbx serves it, rather than waiting out its
    // poll. A nudge, so this cannot block the save or fail it: see `system::refresh`.
    state.provisioning_refresh.refresh_soon();
    // And this node decides again now which trunks it registers, so a trunk that started registering is
    // taken at once rather than at the next heartbeat; that beat refreshes siphon-sip again if it changed
    // what this node serves.
    state.trunk_ownership.beat_soon();
    Ok((StatusCode::NO_CONTENT, no_store()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::system::sip_admin::GatewayDestination;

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
