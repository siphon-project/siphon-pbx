//! Web-call tokens: how an organisation's backend lets a browser call into one flow or number of the
//! organisation over WebSocket, without the browser registering or holding any credential of its own.
//!
//! `POST /web-calls` takes an organisation's API token with the `calls:web` scope and answers with a token
//! good for one call and a few seconds (10 to 120, 30 unless asked), the WebSocket address and SIP URI to call,
//! the header the token goes in, and the ICE servers the browser needs: TURN credentials tagged `wc-<id>` so
//! the relay's logs say which web call an allocation is. The backend hands the lot to the browser, which puts
//! the token in `X-Siphon-Web-Call-Token` on its INVITE. `GET /web-calls/{id}` reads back what became of it.
//!
//! **A token, never a session**, exactly as `POST /calls` is: no cookie, no `X-Requested-With`, and a request
//! carrying an `Origin` is refused, so a page in a browser can never ask for one. The token is checked against
//! the organisation whose hostname the request was sent to.
//!
//! The operator's routes do the same for an organisation the operator names (`calls:web` operator scope), and
//! set the organisation's limits: how many web calls may be up at once and how many tokens may be issued in a
//! minute.
//!
//! Only the token's hash is kept, so it is shown here and nowhere else, and every answer is `no-store`.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::api_tokens::{Scope, TokenGrant};
use siphon_pbx_core::audit::{self, Actor};
use siphon_pbx_core::hostnames::{self, Hostname};
use siphon_pbx_core::operators::SessionOperator;
use siphon_pbx_core::turn_credentials::IceServer;
use siphon_pbx_core::web_calls::{self, DefaultFlow, Issuance, Limits, NewWebCall, Target};
use siphon_pbx_core::{FlowId, TenantId, instances, tenants};

use super::extensions::organisation;
use super::placed_calls::token_with;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::session::{ApiJson, CurrentOperator};
use crate::site::{RequestHost, TenantSite};

fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// A web-call token to ask for: a flow or a number, or neither, which is the organisation's default flow.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NewWebCallRequest {
    /// The id of one of the organisation's flows, entered at its live version. With no `number` either, the
    /// call enters the organisation's default flow.
    #[serde(default)]
    flow: Option<String>,
    /// A number one of the organisation's published flows claims, entered as a call to that number is.
    #[serde(default)]
    number: Option<String>,
    /// The backend's own label for the call (1 to 64 of letters, digits and `. _ : -`), kept on the call's
    /// record and sent to a voice bot in its brief.
    #[serde(default)]
    marker: Option<String>,
    /// The name the call is shown as, in place of whatever the browser sends.
    #[serde(default)]
    caller_name: Option<String>,
    /// How long the token lasts, in seconds: 10 to 120, 30 when left out.
    #[serde(default)]
    ttl_secs: Option<u32>,
}

/// What asking for a token answers. The token is in no other answer.
#[derive(Debug, Serialize)]
struct IssuedWebCall {
    id: String,
    /// `swc_` and 64 hex characters, single use.
    token: String,
    expires_at: jiff::Timestamp,
    /// Where the browser opens its WebSocket: `wss://<the organisation's hostname>/sip`.
    wss_url: String,
    /// What the browser calls: `sip:web-call@<the organisation's SIP domain>`.
    sip_uri: String,
    /// The header the token goes in on the INVITE.
    token_header: &'static str,
    flow: Option<String>,
    number: Option<String>,
    marker: Option<String>,
    /// TURN credentials for the browser's peer connection, one entry per live node's relay; empty when this
    /// deployment has no relay configured.
    ice_servers: Vec<IceServer>,
}

/// Who asked, for the audit log.
enum By<'a> {
    Token(&'a TokenGrant),
    Operator(&'a SessionOperator),
}

/// What the request names: `Some` for a flow or a number, `None` for neither, which asks for the default flow.
/// Both is refused.
fn target_of(request: &NewWebCallRequest) -> ApiResult<Option<Target>> {
    match (&request.flow, &request.number) {
        (Some(flow), None) => {
            let flow = flow.trim();
            if siphon_pbx_core::is_uuid(flow) {
                Ok(Some(Target::Flow(FlowId::new(flow))))
            } else {
                Err(ApiError::invalid("flow is a flow's id"))
            }
        }
        (None, Some(number)) => {
            let number = number.trim();
            if siphon_pbx_flow::validate::is_dialable(number) {
                Ok(Some(Target::Number(number.to_owned())))
            } else {
                Err(ApiError::invalid(
                    "number is a number: an optional + and up to 32 digits",
                ))
            }
        }
        (None, None) => Ok(None),
        (Some(_), Some(_)) => Err(ApiError::invalid(
            "name at most one target: flow (an id) or number, or neither for the default flow",
        )),
    }
}

/// The flow a web call with no named target enters: the organisation's default flow, resolved now so the
/// token is pinned to it. See [`web_calls::default_flow`] for what the default is and why two are refused.
async fn default_target(state: &AppState, tenant: &TenantId) -> ApiResult<Target> {
    let refuse = |code: &'static str, message: String| {
        tracing::info!(organisation = %tenant, code, "a web call with no target could not enter the default flow");
        Err(ApiError::new(StatusCode::CONFLICT, code, message))
    };
    match web_calls::default_flow(&state.database, tenant).await? {
        DefaultFlow::Found(flow) => Ok(Target::Flow(flow)),
        DefaultFlow::Missing => refuse(
            "no_default_flow",
            "the organisation has no default flow, so a web call must name a flow or a number"
                .to_owned(),
        ),
        DefaultFlow::Ambiguous(flows) => refuse(
            "ambiguous_default_flow",
            format!(
                "the organisation has {} flows made from the default flow, so which one is meant is not known: name a flow",
                flows.len()
            ),
        ),
        DefaultFlow::Unpublished(flow) => refuse(
            "default_flow_unpublished",
            format!(
                "the default flow {flow} has no published version, so it cannot take a call: publish it or name a flow"
            ),
        ),
        DefaultFlow::NotInbound(flow) => refuse(
            "default_flow_not_inbound",
            format!(
                "the default flow {flow} is not an inbound flow, so a browser's call cannot enter it: name a flow"
            ),
        ),
    }
}

/// `wss://` or `ws://` for the scheme the PBX itself is reached over, then the host (and port, if it is not
/// the scheme's default) and the path the PBX's siphon-sip takes browsers' WebSockets on.
fn wss_url(state: &AppState, host: &Hostname) -> String {
    websocket_address(&state.public_address.origin(host))
}

/// The WebSocket address for a page `origin` (`https://host[:port]`): `wss://` for a secure origin, `ws://`
/// for a plain one, then `/sip`.
fn websocket_address(origin: &str) -> String {
    match origin.strip_prefix("https://") {
        Some(rest) => format!("wss://{rest}/sip"),
        None => format!("ws://{}/sip", origin.trim_start_matches("http://")),
    }
}

/// Ask for a token for `tenant`, answering at `host`: what both the organisation's route and the operator's
/// do once they know who is asking.
async fn issue(
    state: &AppState,
    tenant: &TenantId,
    host: &Hostname,
    request: NewWebCallRequest,
    by: By<'_>,
) -> ApiResult<Response> {
    let named = target_of(&request)?;
    // The SIP URI names the organisation's own domain: without one, nothing a browser could call is
    // addressed to the organisation, so the token would be useless and is not issued.
    let Some(sip_domain) = tenants::sip_domain(&state.database, tenant).await? else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "no_sip_domain",
            "the organisation has no SIP domain, so there is nothing for a browser to call: the operator sets one",
        ));
    };
    let target = match named {
        Some(target) => target,
        None => default_target(state, tenant).await?,
    };
    let now = jiff::Timestamp::now();
    let new = NewWebCall {
        target: target.clone(),
        marker: request.marker.clone(),
        caller_name: request.caller_name,
        ttl_secs: request.ttl_secs,
    };
    let issued = match web_calls::issue(&state.database, tenant, &new, now).await? {
        Issuance::Issued(issued) => issued,
        Issuance::TooMany { limit, retry_after } => {
            tracing::info!(organisation = %tenant, limit, "an organisation asked for more web-call tokens than it may in a minute");
            return Err(ApiError::too_many(
                "rate_limited",
                format!("this organisation may be issued {limit} web-call tokens a minute"),
                retry_after,
            ));
        }
    };
    let (flow, number) = match &target {
        Target::Flow(flow) => (Some(flow.as_str().to_owned()), None),
        Target::Number(number) => (None, Some(number.clone())),
    };
    let subject = format!(
        "{}{}",
        flow.as_deref().or(number.as_deref()).unwrap_or_default(),
        request
            .marker
            .as_deref()
            .map(|marker| format!(" ({marker})"))
            .unwrap_or_default()
    );
    // After the token exists, so a refused ask is not audited as issued. A token that is issued and then cannot
    // be audited is still issued, so the failure is logged rather than answered.
    let audited = match by {
        By::Token(grant) => {
            audit::record_token_action(&state.database, tenant, grant, "web_call.issued", &subject)
                .await
        }
        By::Operator(operator) => {
            audit::record_action(
                &state.database,
                tenant,
                Actor::Operator(operator),
                "web_call.issued",
                &subject,
            )
            .await
        }
    };
    if let Err(error) = audited {
        tracing::error!(organisation = %tenant, web_call = issued.id, %error, "a web-call token was issued and could not be audited");
    }
    let ice_servers = match state.turn.as_deref() {
        Some(turn) => {
            let node_uris = instances::live_turn_uris(&state.database).await?;
            turn.ice_servers(
                &node_uris,
                &format!("wc-{}", issued.id),
                now,
                (host.as_str(), state.public_address.effective_port()),
            )
        }
        None => Vec::new(),
    };
    Ok((
        StatusCode::CREATED,
        no_store(),
        Json(IssuedWebCall {
            wss_url: wss_url(state, host),
            sip_uri: format!("sip:web-call@{sip_domain}"),
            token_header: web_calls::HEADER,
            expires_at: issued.expires_at,
            id: issued.id,
            token: issued.token,
            flow,
            number,
            marker: request.marker,
            ice_servers,
        }),
    )
        .into_response())
}

/// The body of a request as a request for a token, or why it is not one.
fn read_request(body: &[u8]) -> ApiResult<NewWebCallRequest> {
    serde_json::from_slice(body).map_err(|error| {
        ApiError::invalid(format!(
            "the request is {{\"flow\": \"<id>\"}} or {{\"number\": \"<number>\"}}, or neither for the default flow, with an optional marker, caller_name and ttl_secs: {error}"
        ))
    })
}

/// `POST /web-calls`: a token for one call into a flow or number of the organisation, or its default flow.
pub async fn create(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    RequestHost(host): RequestHost,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let result = async {
        let grant = token_with(
            &state,
            &tenant,
            &headers,
            Scope::CallsWeb,
            "ask for web-call tokens",
        )
        .await?;
        issue(
            &state,
            &tenant,
            &host,
            read_request(&body)?,
            By::Token(&grant),
        )
        .await
    }
    .await;
    result.unwrap_or_else(IntoResponse::into_response)
}

/// `GET /web-calls/{id}`: what became of a token of the organisation.
pub async fn read(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Response {
    let result = async {
        token_with(&state, &tenant, &headers, Scope::CallsWeb, "read web calls").await?;
        let call = web_calls::read(&state.database, &tenant, &id, jiff::Timestamp::now()).await?;
        ApiResult::Ok((no_store(), Json(call)).into_response())
    }
    .await;
    result.unwrap_or_else(IntoResponse::into_response)
}

/// `POST /operator/organisations/{id}/web-calls`: the same, for an organisation the operator names, from the
/// console or with a `calls:web` operator token. The browser is sent to the organisation's first hostname.
pub async fn operator_create(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(request): ApiJson<NewWebCallRequest>,
) -> ApiResult<Response> {
    let tenant = organisation(&state, &id).await?;
    let Some(host) = hostnames::list(&state.database, &tenant)
        .await?
        .into_iter()
        .next()
    else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "no_hostname",
            "the organisation has no hostname, so there is no address for a browser to open its WebSocket to",
        ));
    };
    issue(&state, &tenant, &host, request, By::Operator(&operator)).await
}

/// `GET /operator/organisations/{id}/web-calls/{call}`: what became of one of the organisation's tokens.
pub async fn operator_read(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path((id, call)): Path<(String, String)>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let call = web_calls::read(&state.database, &tenant, &call, jiff::Timestamp::now()).await?;
    Ok((no_store(), Json(call)))
}

/// `GET /operator/organisations/{id}/web-call-limits`: the organisation's limits, its own or the defaults.
pub async fn operator_limits(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    Ok((
        no_store(),
        Json(web_calls::limits(&state.database, &tenant).await?),
    ))
}

/// `PUT /operator/organisations/{id}/web-call-limits`: set the organisation's limits.
pub async fn operator_set_limits(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(limits): ApiJson<Limits>,
) -> ApiResult<impl IntoResponse> {
    let tenant = organisation(&state, &id).await?;
    let set = web_calls::set_limits(&state.database, &tenant, limits).await?;
    audit::record_action(
        &state.database,
        &tenant,
        Actor::Operator(&operator),
        "web_call_limits.changed",
        &format!("{} at once, {} a minute", set.concurrent, set.per_minute),
    )
    .await?;
    Ok((no_store(), Json(set)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secure_origin_is_sent_to_wss_and_a_plain_one_to_ws_keeping_a_port() {
        assert_eq!(
            websocket_address("https://office.example.com"),
            "wss://office.example.com/sip"
        );
        assert_eq!(
            websocket_address("https://office.example.com:8443"),
            "wss://office.example.com:8443/sip"
        );
        assert_eq!(
            websocket_address("http://office.test"),
            "ws://office.test/sip"
        );
        assert_eq!(
            websocket_address("http://office.test:8080"),
            "ws://office.test:8080/sip"
        );
    }

    fn request(flow: Option<&str>, number: Option<&str>) -> NewWebCallRequest {
        NewWebCallRequest {
            flow: flow.map(str::to_owned),
            number: number.map(str::to_owned),
            marker: None,
            caller_name: None,
            ttl_secs: None,
        }
    }

    const FLOW: &str = "5b0c3f7e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";

    #[test]
    fn a_flow_a_number_and_neither_each_parse_to_their_target() {
        assert_eq!(
            target_of(&request(Some(FLOW), None)).unwrap(),
            Some(Target::Flow(FlowId::new(FLOW)))
        );
        assert_eq!(
            target_of(&request(None, Some(" +15550100 "))).unwrap(),
            Some(Target::Number("+15550100".to_owned()))
        );
        assert_eq!(target_of(&request(None, None)).unwrap(), None);
    }

    #[test]
    fn both_a_flow_and_a_number_are_refused_and_so_are_values_that_are_neither() {
        assert!(target_of(&request(Some(FLOW), Some("+15550100"))).is_err());
        assert!(target_of(&request(Some("not-an-id"), None)).is_err());
        assert!(target_of(&request(None, Some("not a number"))).is_err());
    }
}
