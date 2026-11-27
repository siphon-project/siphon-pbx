//! Which site a request is for, from the host it was sent to: the operator address (the host of the
//! public URL), one of an organisation's hostnames, or neither.
//!
//! The host is not a security boundary: any client can send any Host. What it decides is which kind
//! of session a request can use and whose, and a session is only valid on the site it belongs to.
//! A reverse proxy in front of siphon-pbx must pass the Host header on unchanged.

use axum::extract::{FromRequestParts, Request, State};
use axum::http::StatusCode;
use axum::http::header::HOST;
use axum::http::request::Parts;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::access_rules::Decision;
use siphon_pbx_core::geo::Verdict;
use siphon_pbx_core::hostnames::{self, Hostname};
use siphon_pbx_core::tenants;

use crate::AppState;
use crate::client_address::ClientAddress;
use crate::error::ApiError;
use crate::single_organisation;

/// The one path a host that is no site is answered on: the UI asks it what to show.
const STATUS_PATH: &str = "/status";

/// The site a request is served for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Site {
    /// The operator address.
    Operator,
    /// One of an organisation's hostnames.
    Tenant(TenantId),
    /// Any other host.
    Unknown,
}

/// Decide the site of an API request and keep it with the request. Every request looks its host up
/// afresh, so a hostname given to or taken from an organisation counts at once on every instance. A
/// host that is no site gets 404 on everything but the status.
pub async fn resolve(State(state): State<AppState>, mut request: Request, next: Next) -> Response {
    let host = request_host(&request);
    // In single-organisation mode the host decides nothing: the request is the organisation's, or the
    // operator's when it presents a token to the operator's API (which the gate has already refused
    // anywhere a token may not go). Not the operator address, so a session cookie is no way in.
    let operators = state.single_organisation.is_some()
        && single_organisation::is_the_operators(request.uri().path(), request.headers());
    let (site, disabled) = if operators {
        (Site::Operator, false)
    } else {
        match lookup(&state, host.as_ref()).await {
            Ok(found) => found,
            Err(error) => return ApiError::from(error).into_response(),
        }
    };
    // **The one gate for everything on a disabled organisation's hostnames.** Signing in, a session, a
    // passkey, an API token, `/mcp`, a provisioning link, an operator's way in and every page's data all
    // arrive here first, so closing them here closes them all, including any route added later. Only what
    // the page needs to say so is left open.
    if disabled && !open_while_disabled(request.uri().path()) {
        return organisation_disabled().into_response();
    }
    if site == Site::Unknown && request.uri().path() != STATUS_PATH {
        return ApiError::new(
            StatusCode::NOT_FOUND,
            "unknown_site",
            // Names no product, stock or branded: a host that is no site learns nothing about what
            // answers it.
            "nothing is served at this address",
        )
        .into_response();
    }
    // **The deployment's own country and network rules, then the organisation's own address rules**, both
    // after the hostname has settled whose request this is. The deployment's are the operator's and the same
    // on every site, the console included, so they come first: an organisation's rules can only narrow what
    // they let through. An organisation's rules can only refuse a request already resolved to its own
    // organisation, so no organisation's rules reach another's hostnames. What a refused page needs to say
    // so stays open, as it does for a disabled organisation, and is told the decision so it can.
    if site != Site::Unknown {
        let path = request.uri().path().to_owned();
        let address =
            match ClientAddress::of(request.extensions(), request.headers(), &path, &state) {
                Ok(ClientAddress(address)) => address,
                Err(error) => return error.into_response(),
            };
        let geo = match state.geo.decide(&state.database, Some(address)).await {
            Ok(decision) => decision,
            Err(error) => return ApiError::from(error).into_response(),
        };
        if let Verdict::Refused(dimension) = geo.verdict {
            if !open_while_disabled(&path) {
                tracing::info!(
                    %address,
                    country = geo.placement.country_text(),
                    asn = geo.placement.asn_text(),
                    refused_by = dimension.described(),
                    path,
                    site = ?site,
                    "refused by the deployment's country and network rules"
                );
                return deployment_refused().into_response();
            }
            request.extensions_mut().insert(AccessRefused {
                by_deployment: true,
            });
        } else if let Site::Tenant(tenant) = &site {
            let decision = match state
                .access_rules
                .decide(&state.database, tenant, address)
                .await
            {
                Ok(decision) => decision,
                Err(error) => return ApiError::from(error).into_response(),
            };
            if decision == Decision::Refused {
                if !open_while_disabled(&path) {
                    tracing::info!(
                        tenant = %tenant,
                        %address,
                        path,
                        "refused by the organisation's own access rules"
                    );
                    return access_refused().into_response();
                }
                request.extensions_mut().insert(AccessRefused {
                    by_deployment: false,
                });
            }
        }
    }
    request.extensions_mut().insert(site);
    if let Some(host) = host {
        request.extensions_mut().insert(RequestHost(host));
    }
    next.run(request).await
}

/// The site a request sent to `host` is for. The UI's own pages are not behind [`resolve`], so they ask
/// this directly: what a page shows of the deployment's brand depends on the site, as the status does.
pub(crate) async fn site_of(
    state: &AppState,
    host: Option<&Hostname>,
) -> Result<Site, siphon_pbx_core::Error> {
    Ok(lookup(state, host).await?.0)
}

/// The site a request sent to `host` is for, and whether it is a disabled organisation's.
async fn lookup(
    state: &AppState,
    host: Option<&Hostname>,
) -> Result<(Site, bool), siphon_pbx_core::Error> {
    // Single-organisation mode: whatever the host, the organisation with the configured reference, which is
    // looked up on every request as a hostname is, so one deleted while the deployment runs is no site.
    if let Some(reference) = &state.single_organisation {
        return Ok(
            match tenants::id_and_state_with_external_ref(&state.database, reference).await? {
                Some((tenant, disabled)) => (Site::Tenant(tenant), disabled),
                None => (Site::Unknown, false),
            },
        );
    }
    Ok(match host {
        Some(host) if host == state.public_address.host() => (Site::Operator, false),
        Some(host) => match hostnames::tenant_and_state_for(&state.database, host).await? {
            Some((tenant, disabled)) => (Site::Tenant(tenant), disabled),
            None => (Site::Unknown, false),
        },
        None => (Site::Unknown, false),
    })
}

/// What a disabled organisation's hostnames still answer, and what an address its rules refuse is still
/// answered: the status, which tells the page the organisation is disabled or refuses it, and the brand's
/// files the page shows that on. Paths as the API router sees them, under
/// `/api/v1`.
fn open_while_disabled(path: &str) -> bool {
    path == STATUS_PATH || path.starts_with("/brand/")
}

/// 403 for anything on a disabled organisation's hostnames. Never 401: nothing is wrong with whoever is
/// asking, and the page must say why rather than send them to a sign-in that cannot succeed.
pub fn organisation_disabled() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "organisation_disabled",
        "this organisation has been disabled by the operator of this service, so nobody can sign in or use it; its data is kept",
    )
}

/// Kept with a request the deployment's or the organisation's access rules refuse, on one of the few paths
/// that still answer it (the status, the brand's files), so the status can tell the page why nothing else
/// will.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AccessRefused {
    /// The deployment's own country and network rules refused it, rather than the organisation's.
    pub by_deployment: bool,
}

/// 403 for a request from an address the organisation's own rules refuse. Never 401, for the reason a
/// disabled organisation's is not: signing in again cannot help.
pub fn access_refused() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "access_refused",
        "this organisation does not allow the address this request came from; an administrator of the organisation can change that from an allowed address, or the operator of this service can clear its rules",
    )
}

/// 403 for a request from a place the deployment's own country and network rules refuse, on any site. The
/// same code as an organisation's refusal, since a page treats both alike; the message says whose rules
/// they are, and names no country or network, which the requester need not learn.
pub fn deployment_refused() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "access_refused",
        "this service is not available from the address this request came from; only the operator of this service can change that",
    )
}

/// The site of `request`, by the host it was sent to.
pub(crate) async fn site_of_request<B>(
    state: &AppState,
    request: &axum::http::Request<B>,
) -> Result<Site, siphon_pbx_core::Error> {
    site_of(state, request_host(request).as_ref()).await
}

/// The hostname a request was sent to, which a passkey ceremony is for. Handlers that take it answer 404
/// when the request named no hostname, which only a request to no site does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestHost(pub Hostname);

impl<S: Send + Sync> FromRequestParts<S> for RequestHost {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, ApiError> {
        parts
            .extensions
            .get::<RequestHost>()
            .cloned()
            .ok_or_else(not_here)
    }
}

/// The host a request was sent to: the authority of an absolute request URI (which HTTP/2 always
/// has), else the one Host header. `None` when neither names a host, or there are several Host
/// headers to choose from.
fn request_host<B>(request: &axum::http::Request<B>) -> Option<Hostname> {
    if let Some(authority) = request.uri().authority() {
        return Hostname::from_authority(authority.as_str());
    }
    let mut hosts = request.headers().get_all(HOST).iter();
    let host = hosts.next()?;
    if hosts.next().is_some() {
        return None;
    }
    Hostname::from_authority(host.to_str().ok()?)
}

/// What a route answers on a site it does not belong to: the same as a route that does not exist.
fn not_here() -> ApiError {
    ApiError::new(StatusCode::NOT_FOUND, "not_found", "no such endpoint")
}

impl<S: Send + Sync> FromRequestParts<S> for Site {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, ApiError> {
        parts.extensions.get::<Site>().cloned().ok_or_else(not_here)
    }
}

/// The organisation whose hostname a request was sent to. Handlers that take it answer 404 on any
/// other site.
pub struct TenantSite(pub TenantId);

impl<S: Send + Sync> FromRequestParts<S> for TenantSite {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, ApiError> {
        match parts.extensions.get::<Site>() {
            Some(Site::Tenant(tenant)) => Ok(Self(tenant.clone())),
            _ => Err(not_here()),
        }
    }
}

/// A request to the operator address. Handlers that take it answer 404 on any other site.
pub struct OperatorSite;

impl<S: Send + Sync> FromRequestParts<S> for OperatorSite {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, ApiError> {
        match parts.extensions.get::<Site>() {
            Some(Site::Operator) => Ok(Self),
            _ => Err(not_here()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;

    fn host_of(uri: &str, hosts: &[&str]) -> Option<String> {
        let mut builder = axum::http::Request::builder().uri(uri);
        for host in hosts {
            builder = builder.header(HOST, *host);
        }
        request_host(&builder.body(Body::empty()).expect("request")).map(|host| host.to_string())
    }

    #[test]
    fn the_host_is_the_absolute_uris_authority_or_the_one_host_header() {
        assert_eq!(
            host_of("/api/v1/status", &["Office.Test:8080"]),
            Some("office.test".to_owned())
        );
        assert_eq!(
            host_of("http://pbx.test/api/v1/status", &["office.test"]),
            Some("pbx.test".to_owned())
        );
        assert_eq!(host_of("/api/v1/status", &[]), None);
        assert_eq!(
            host_of("/api/v1/status", &["office.test", "pbx.test"]),
            None
        );
        assert_eq!(host_of("/api/v1/status", &["office.test/x"]), None);
        assert_eq!(host_of("http://admin@pbx.test/api/v1/status", &[]), None);
    }
}
