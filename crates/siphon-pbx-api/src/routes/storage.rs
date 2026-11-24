//! What the deployment stores, for the operator's Storage page.
//!
//! The last measurement the leader took and not a scan, so reading it costs the same on a large database as on
//! an empty one. `measured_at` says how old it is, and is null before the first measurement.

use axum::Json;
use axum::extract::State;
use siphon_pbx_core::storage::{self, View};

use crate::AppState;
use crate::error::ApiResult;
use crate::session::CurrentOperator;

/// The last measurement, per organisation and per kind, with each kind's retention beside it.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<View>> {
    let connection = state.database.get().await?;
    Ok(Json(
        storage::view(&*connection, state.retention_fallbacks).await?,
    ))
}
