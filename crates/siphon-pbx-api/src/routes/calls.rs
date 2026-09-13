//! `/calls`: the call history.
//!
//! A call is named by its SIP Call-ID, which can hold characters a path segment cannot, so it is a
//! query parameter, as on the capture pages.

use axum::Json;
use axum::extract::{Query, State};
use serde::Deserialize;
use siphon_pbx_core::calls::{self, Call};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::session::CurrentUser;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallQuery {
    call_id: String,
}

/// The calls carrying this SIP Call-ID: the flow version each entered, the final response siphon-pbx
/// sent, how it ended and the path it took.
pub async fn by_call_id(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(query): Query<CallQuery>,
) -> ApiResult<Json<Vec<Call>>> {
    if query.call_id.trim().is_empty() {
        return Err(ApiError::invalid("name the call to look at"));
    }
    Ok(Json(
        calls::by_sip_call_id(&state.database, &user.tenant_id, &query.call_id).await?,
    ))
}
