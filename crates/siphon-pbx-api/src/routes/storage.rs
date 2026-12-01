//! What the deployment stores, for the operator's Storage page.
//!
//! The last measurement the leader took and not a scan, so reading it costs the same on a large database as on
//! an empty one. `measured_at` says how old it is, and is null before the first measurement.
//!
//! **Beside it, translated time.** What a reseller bills by is not a measurement of storage, so it is read as it
//! is asked for, from the calls that ended in a calendar month (`?month=2026-11`, the current month when left
//! out): the seconds each organisation had calls translated, from the call history. See
//! [`siphon_pbx_core::translation_limits::report`] for what it counts and how far back it can reach.

use axum::Json;
use axum::extract::{Query, State};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::storage::{self, View};
use siphon_pbx_core::translation_limits::{self, UsageReport};

use crate::AppState;
use crate::error::ApiResult;
use crate::session::CurrentOperator;

/// What the page can be asked for.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Period {
    /// The month translated time is summed over, as `YYYY-MM` (UTC). The current month when left out.
    month: Option<String>,
}

/// The Storage page: the last measurement, and the month's translated time.
#[derive(Debug, Serialize)]
pub struct Page {
    #[serde(flatten)]
    view: View,
    /// Translated seconds per organisation over the month, for billing.
    translation: UsageReport,
}

/// The last measurement, per organisation and per kind, with each kind's retention beside it, and the
/// organisations' translated seconds over a month.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Query(period): Query<Period>,
) -> ApiResult<Json<Page>> {
    let connection = state.database.get().await?;
    Ok(Json(Page {
        view: storage::view(&*connection, state.retention_fallbacks).await?,
        translation: translation_limits::report(
            &*connection,
            period.month.as_deref(),
            jiff::Timestamp::now(),
        )
        .await?,
    }))
}
