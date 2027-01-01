//! `GET /calls/history`: what happened to one call, while it is up and after it.
//!
//! **Same shape either side of the end.** A call that is up is read from its actor's snapshot (on whichever node
//! carries it, [`cluster_calls::live_history`]); a call that is over from its stored record. Both carry the steps
//! [`siphon_pbx_flow::path`] reads out of the flow's trace, so a program can ask at any moment and keep asking
//! after the call.
//!
//! **A token, never a session.** The organisation's route takes an API token with `calls:history` and nothing
//! else (no cookie, and a request carrying an `Origin` is refused); the operator's, under
//! `/operator/organisations/{id}/calls/history`, takes an operator session or an operator token with the same
//! scope. A call of another organisation is answered "not found", exactly as one that does not exist, so the
//! answer does not say that a Call-ID is somebody else's.
//!
//! The call is named by its SIP Call-ID (`sip_call_id`, what a voice bot's brief and a Prepare request carry as
//! `call_id`) or by its own id (`call_id`); exactly one. A Call-ID names one call in practice, but a caller that
//! redials can reuse it, so the newest call with it answers.

use axum::Json;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use serde::Deserialize;
use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::api_tokens::Scope;
use siphon_pbx_core::call_history::{CallHistory, Lookup};
use siphon_pbx_core::{TenantId, calls};

use super::extensions::organisation;
use crate::AppState;
use crate::cluster_calls;
use crate::error::{ApiError, ApiResult};
use crate::routes::placed_calls::token_with;
use crate::session::CurrentOperator;
use crate::site::TenantSite;

/// The organisation of a program that may read a call's history: a token with `calls:history`, and only a token.
pub struct ReadingHistory(TenantId);

impl FromRequestParts<AppState> for ReadingHistory {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
        token_with(
            state,
            &tenant,
            &parts.headers,
            Scope::CallsHistory,
            "read a call's history",
        )
        .await?;
        Ok(Self(tenant))
    }
}

/// Which call: exactly one of the two names.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Which {
    sip_call_id: Option<String>,
    call_id: Option<String>,
}

impl Which {
    fn lookup(self) -> ApiResult<Lookup> {
        match (self.sip_call_id, self.call_id) {
            (Some(id), None) if !id.is_empty() => Ok(Lookup::SipCallId(id)),
            (None, Some(id)) if !id.is_empty() => Ok(Lookup::CallId(id)),
            _ => Err(ApiError::invalid(
                "name the call by exactly one of sip_call_id (its SIP Call-ID) and call_id (its id)",
            )),
        }
    }
}

/// The history of the call `lookup` names in `tenant`: live if it is up, else from its record.
async fn find(state: &AppState, tenant: &TenantId, lookup: &Lookup) -> ApiResult<CallHistory> {
    let (live, unreachable) = cluster_calls::live_history(state, tenant, lookup).await;
    if let Some(call) = live {
        return Ok(CallHistory::of_live(call));
    }
    let stored = match lookup {
        // Only "no such call" falls through to the 404 below; a failing database is said as one.
        Lookup::CallId(id) => match calls::by_id(&state.database, tenant, id).await {
            Ok(call) => Some(call),
            Err(siphon_pbx_core::Error::NotFound(_)) => None,
            Err(error) => return Err(error.into()),
        },
        Lookup::SipCallId(id) => {
            calls::by_sip_call_id(&state.database, &Viewer::Everything(tenant.clone()), id)
                .await?
                .pop()
        }
    };
    if let Some(call) = stored {
        return Ok(CallHistory::of_record(&call));
    }
    // Not up, not recorded, or up on a node that cannot be asked: the first two say nothing, the last is said.
    if unreachable.is_empty() {
        Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such call",
        ))
    } else {
        Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "node_unreachable",
            format!(
                "the call may be on a node that did not answer: {}",
                unreachable.join(", ")
            ),
        ))
    }
}

/// One call's history, for an organisation's API token.
pub async fn read(
    State(state): State<AppState>,
    ReadingHistory(tenant): ReadingHistory,
    Query(which): Query<Which>,
) -> ApiResult<Json<CallHistory>> {
    let lookup = which.lookup()?;
    Ok(Json(find(&state, &tenant, &lookup).await?))
}

/// One call's history for an organisation the operator names, from the console or with a `calls:history`
/// operator token.
pub async fn operator_read(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
    Query(which): Query<Which>,
) -> ApiResult<Json<CallHistory>> {
    let tenant = organisation(&state, &id).await?;
    let lookup = which.lookup()?;
    Ok(Json(find(&state, &tenant, &lookup).await?))
}
