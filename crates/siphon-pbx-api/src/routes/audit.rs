//! `/audit`: who changed what and when, newest first. An organisation reads its own changes; the
//! operator reads every change, the system's own included, at `/operator/audit`.

use axum::Json;
use axum::extract::{Query, State};
use serde::Deserialize;
use siphon_pbx_core::audit::{self, AuditScope, Entry};

use crate::AppState;
use crate::error::ApiResult;
use crate::session::{CurrentOperator, CurrentUser};

/// How many entries a page holds when nothing says otherwise, and at most.
const DEFAULT_LIMIT: i64 = 100;
const MAX_LIMIT: i64 = 500;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    /// Only entries written before the entry with this id: the next page of older ones.
    #[serde(default)]
    before: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
}

/// The organisation's changes.
pub async fn list(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    Query(page): Query<Page>,
) -> ApiResult<Json<Vec<Entry>>> {
    entries(&state, AuditScope::Tenant(&user.tenant_id), page).await
}

/// Every change, the system's own included.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(_): CurrentOperator,
    Query(page): Query<Page>,
) -> ApiResult<Json<Vec<Entry>>> {
    entries(&state, AuditScope::Everything, page).await
}

async fn entries(
    state: &AppState,
    scope: AuditScope<'_>,
    page: Page,
) -> ApiResult<Json<Vec<Entry>>> {
    let limit = page.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    Ok(Json(
        audit::list(&state.database, scope, page.before, limit).await?,
    ))
}
