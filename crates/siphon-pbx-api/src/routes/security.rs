//! `/operator/security/geo`: the deployment's own country and network rules, and the state of the databases
//! they place addresses by. `/operator/security/addresses`: the deployment's own address rules, which the TLS
//! proxy enforces ([`siphon_pbx_core::proxy_rules`]). `/operator/security/certificate`: the deployment's
//! wildcard certificate, which the TLS proxy obtains through a DNS provider
//! ([`siphon_pbx_core::wildcard_certificate`]). The operator's alone, at the console, and never an
//! operator token's: a rule applies to every organisation, every call and every phone at once.
//!
//! The rules are enforced by the site middleware ([`crate::site::resolve`]) on every site, by the call
//! resolver and by the registration check (`/internal/registration-access`). A change here forgets this
//! process's copy at once, which all three share.

use std::net::IpAddr;

use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use serde::Serialize;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::caddy::CertificateIssuer;
use siphon_pbx_core::geo::{self, GeoRules, GeoStatus};
use siphon_pbx_core::proxy_rules::{self, AddressRules, WrittenRules};
use siphon_pbx_core::wildcard_certificate::{self, WildcardView, WrittenWildcard};

use crate::AppState;
use crate::client_address::ClientAddress;
use crate::error::ApiResult;
use crate::session::{ApiJson, CurrentOperator};

/// The databases, the rules, and which rules are being ignored for want of their database.
pub async fn geo_status(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<GeoStatus>> {
    Ok(Json(state.geo.status(&state.database).await?))
}

/// Replace the rules. 409 `geo_database_missing` for a rule whose database is not loaded, 409
/// `access_would_refuse_you` when the rules would refuse the address this request came from.
pub async fn set_geo_rules(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ClientAddress(address): ClientAddress,
    ApiJson(rules): ApiJson<GeoRules>,
) -> ApiResult<Json<GeoStatus>> {
    geo::set(
        &state.database,
        Actor::Operator(&operator),
        state.geo.databases(),
        rules,
        address,
    )
    .await?;
    state.geo.forget();
    tracing::info!(operator = %operator.operator_id, "the deployment's country and network rules were changed");
    Ok(Json(state.geo.status(&state.database).await?))
}

/// Remove every rule, which opens the deployment to every place again.
pub async fn clear_geo_rules(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<StatusCode> {
    let removed = geo::clear(&state.database, Actor::Operator(&operator)).await?;
    state.geo.forget();
    tracing::info!(operator = %operator.operator_id, removed, "the deployment's country and network rules were cleared");
    Ok(StatusCode::NO_CONTENT)
}

/// The deployment's address rules for the proxy, where the console is, and the address this request came
/// from as the proxy saw it, which a rule may not refuse.
#[derive(Debug, Serialize)]
pub struct AddressStatus {
    /// Whether this siphon-pbx can reach a proxy to apply rules to (`SIPHON_PBX_PROXY_DIR`).
    configured: bool,
    /// The host the console-only list applies at.
    console_host: String,
    rules: AddressRules,
    your_address: IpAddr,
    /// What a rate limit may be, so the console can say it before a save is refused.
    rate_limit_bounds: RateLimitBounds,
}

/// The bounds [`proxy_rules::RateLimit::check`] holds a rate limit to.
#[derive(Debug, Serialize)]
pub struct RateLimitBounds {
    min_events: u32,
    max_events: u32,
    min_events_per_minute: u32,
    min_window_seconds: u32,
    max_window_seconds: u32,
    /// The prefix an IPv6 address is counted under.
    ipv6_prefix: u8,
}

const RATE_LIMIT_BOUNDS: RateLimitBounds = RateLimitBounds {
    min_events: proxy_rules::MIN_EVENTS,
    max_events: proxy_rules::MAX_EVENTS,
    min_events_per_minute: proxy_rules::MIN_EVENTS_PER_MINUTE,
    min_window_seconds: proxy_rules::MIN_WINDOW_SECONDS,
    max_window_seconds: proxy_rules::MAX_WINDOW_SECONDS,
    ipv6_prefix: siphon_pbx_core::caddy::RATE_LIMIT_IPV6_PREFIX,
};

async fn address_status(state: &AppState, address: IpAddr) -> ApiResult<AddressStatus> {
    Ok(AddressStatus {
        configured: state.proxy.is_some(),
        console_host: state.public_address.host().as_str().to_owned(),
        rules: proxy_rules::rules(&state.database).await?,
        your_address: address,
        rate_limit_bounds: RATE_LIMIT_BOUNDS,
    })
}

fn proxy(state: &AppState) -> ApiResult<&proxy_rules::Proxy> {
    Ok(state
        .proxy
        .as_deref()
        .ok_or(siphon_pbx_core::Error::ProxyNotConfigured)?)
}

/// The address rules, and whether a proxy is there to apply them to.
pub async fn addresses(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    ClientAddress(address): ClientAddress,
) -> ApiResult<Json<AddressStatus>> {
    Ok(Json(address_status(&state, address).await?))
}

/// Replace the address rules and the rate limit, in the database and in the proxy at once: a write without a
/// `rate_limit` removes it. 409 `proxy_not_configured` without a proxy, 409 `access_would_refuse_you` for
/// rules that would refuse the address this request came from at the console, 422 for a rate limit outside
/// its bounds, and the proxy's own refusal (502 `proxy_refused`, 503 `proxy_unreachable`), in which case
/// nothing changed.
pub async fn set_addresses(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ClientAddress(address): ClientAddress,
    ApiJson(written): ApiJson<WrittenRules>,
) -> ApiResult<Json<AddressStatus>> {
    let proxy = proxy(&state)?;
    let rules = written.parse()?;
    proxy_rules::set(
        &state.database,
        Actor::Operator(&operator),
        proxy,
        rules,
        address,
    )
    .await?;
    tracing::info!(operator = %operator.operator_id, "the deployment's address rules were changed and the TLS proxy took them");
    Ok(Json(address_status(&state, address).await?))
}

/// Remove every address rule, in the database and in the proxy at once.
pub async fn clear_addresses(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<StatusCode> {
    let proxy = proxy(&state)?;
    proxy_rules::clear(&state.database, Actor::Operator(&operator), proxy).await?;
    tracing::info!(operator = %operator.operator_id, "the deployment's address rules were cleared and the TLS proxy took it");
    Ok(StatusCode::NO_CONTENT)
}

/// Load the render of the stored rules into the proxy again: after the proxy was restarted from a file that
/// went missing, or to make sure it runs what is stored. Recorded, since it is a change to what the proxy
/// runs.
pub async fn reload_proxy(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ClientAddress(address): ClientAddress,
) -> ApiResult<Json<AddressStatus>> {
    let proxy = proxy(&state)?;
    let written = proxy_rules::reapply(&state.database, proxy).await?;
    let subject = match written {
        siphon_pbx_core::caddy::Written::Unchanged => "the file already held the render",
        siphon_pbx_core::caddy::Written::Created | siphon_pbx_core::caddy::Written::Replaced => {
            "the file now holds the render"
        }
    };
    // The proxy already took it, so a failure to record it is said loudly rather than answered as a failure.
    if let Err(error) = siphon_pbx_core::audit::record_stack_change(
        &state.database,
        &operator,
        "proxy.reloaded",
        subject,
    )
    .await
    {
        tracing::error!(%error, operator = %operator.operator_id, "the TLS proxy was reloaded and the audit log could not record it");
    }
    tracing::info!(operator = %operator.operator_id, "the TLS proxy was loaded with the stored address rules");
    Ok(Json(address_status(&state, address).await?))
}

/// The deployment's wildcard certificate as an operator is shown it: never a credential, only whether each is
/// stored.
#[derive(Debug, Serialize)]
pub struct CertificateStatus {
    /// Whether this siphon-pbx can reach a proxy to load the wildcard into (`SIPHON_PBX_PROXY_DIR`).
    configured: bool,
    /// Which kind of authority the proxy issues from: with `internal`, the wildcard is issued by Caddy's
    /// own authority and the DNS provider is not used.
    issuer: CertificateIssuer,
    /// The host the console is served at, which a base may not sit one label above.
    console_host: String,
    wildcard: Option<WildcardView>,
    /// What can be said about issuance. The proxy does not report which certificates it holds through its
    /// admin API, so this says where to look rather than claim an issuance nobody here saw.
    issuance: &'static str,
}

/// What the console says about issuance, for each case.
const ISSUANCE_NONE: &str =
    "No wildcard certificate is configured: every name is issued on demand.";
const ISSUANCE_ACME: &str = "Configured. The proxy obtains the wildcard from its ACME authority through the DNS provider, and siphon-pbx cannot see whether it has: check the proxy's log for the name, and until it is issued a name under the base is not served.";
const ISSUANCE_INTERNAL: &str = "Configured. The proxy issues the wildcard from its own authority; the DNS provider is not used. siphon-pbx cannot see the issuance itself: check the proxy's log for the name.";

async fn certificate_status(state: &AppState) -> ApiResult<CertificateStatus> {
    let wildcard = wildcard_certificate::view(&state.database).await?;
    let issuer = state
        .proxy
        .as_deref()
        .map_or(CertificateIssuer::Acme, |proxy| proxy.issuer);
    let issuance = match (&wildcard, issuer) {
        (None, _) => ISSUANCE_NONE,
        (Some(_), CertificateIssuer::Acme) => ISSUANCE_ACME,
        (Some(_), CertificateIssuer::Internal) => ISSUANCE_INTERNAL,
    };
    Ok(CertificateStatus {
        configured: state.proxy.is_some(),
        issuer,
        console_host: state.public_address.host().as_str().to_owned(),
        wildcard,
        issuance,
    })
}

/// The wildcard certificate, without its credentials.
pub async fn certificate(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<CertificateStatus>> {
    Ok(Json(certificate_status(&state).await?))
}

/// Set the wildcard certificate, in the database and in the proxy at once. A credential left out is kept as
/// stored where it still belongs (the same provider, and for Route 53 the same access key id). 409
/// `proxy_not_configured` without a proxy, 422 for a base or a credential that is not one (never repeating a
/// credential), and the proxy's own refusal (502 `proxy_refused`, 503 `proxy_unreachable`), cleaned of every
/// credential, in which case nothing changed.
pub async fn set_certificate(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(written): ApiJson<WrittenWildcard>,
) -> ApiResult<Json<CertificateStatus>> {
    let proxy = proxy(&state)?;
    let view =
        wildcard_certificate::set(&state.database, Actor::Operator(&operator), proxy, &written)
            .await?;
    tracing::info!(operator = %operator.operator_id, site = %view.site, provider = view.provider.as_str(), "the deployment's wildcard certificate was set and the TLS proxy took it");
    Ok(Json(certificate_status(&state).await?))
}

/// Remove the wildcard certificate, in the database and in the proxy at once. 404 when there is none.
pub async fn clear_certificate(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<StatusCode> {
    let proxy = proxy(&state)?;
    if !wildcard_certificate::clear(&state.database, Actor::Operator(&operator), proxy).await? {
        return Err(siphon_pbx_core::Error::NotFound("wildcard certificate").into());
    }
    tracing::info!(operator = %operator.operator_id, "the deployment's wildcard certificate was removed and the TLS proxy took it");
    Ok(StatusCode::NO_CONTENT)
}
