//! Pulling call detail records by cursor: `GET /cdrs` for an organisation, `GET /operator/cdrs` for the
//! operator.
//!
//! The records are the frozen ones the webhook delivers (`siphon_pbx_core::cdr`), returned exactly as they
//! were stored. A page carries `next_cursor`, which the caller passes back to carry on; it is opaque, and
//! nothing may be derived from it. A page may be short or empty while a transaction that wrote a record is
//! empty because nothing new has been stored yet, so a poller keeps calling
//! with the last `next_cursor` it was given and never treats an empty page as the end for good.
//!
//! **Who may pull.** At an organisation's own hostname: an administrator, a member whose permission groups
//! grant the calls section, or an operator acting as the organisation (as for the call history), and a program
//! holding one of the organisation's API tokens with `cdrs:read`, which reads every record of the
//! organisation. A request presenting `Authorization` is decided by it alone, as for recordings. At the
//! operator address: a signed-in operator, or an operator token with `cdrs:read`, over every organisation or
//! the one named.

use axum::Json;
use axum::extract::{FromRequestParts, Query, State};
use axum::http::header::CACHE_CONTROL;
use axum::http::request::Parts;
use axum::http::{HeaderName, HeaderValue, StatusCode, header};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use siphon_pbx_core::api_tokens::Scope;
use siphon_pbx_core::cdr::{self, Cursor, MAX_PAGE, Order, Scope as Records};
use siphon_pbx_core::{TenantId, tenants};

use super::extensions::organisation;
use super::placed_calls::token_with;
use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::section;
use crate::session::{Acting, CurrentOperator};
use crate::site::TenantSite;

/// How many records a page holds when the request does not say.
const DEFAULT_LIMIT: i64 = 100;

fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// A page of records.
#[derive(Debug, Serialize)]
pub struct CdrPage {
    /// The records as they were frozen, oldest first.
    cdrs: Vec<Value>,
    /// Where to carry on: the last record's position. When the page is empty, the cursor the request came
    /// with, so a poller can always resume; null only when there was no cursor and no record yet.
    next_cursor: Option<String>,
    /// Whether the page stopped at its limit with more behind it.
    more: bool,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullQuery {
    /// The `next_cursor` of the page before.
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    /// `oldest` (the default) or `newest`.
    #[serde(default)]
    order: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OperatorPullQuery {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    /// `oldest` (the default) or `newest`.
    #[serde(default)]
    order: Option<String>,
    /// Only this organisation's records, by its id.
    #[serde(default)]
    organisation: Option<String>,
    /// Only this organisation's records, by its external reference.
    #[serde(default)]
    external_ref: Option<String>,
}

fn limit_of(limit: Option<i64>) -> ApiResult<i64> {
    let limit = limit.unwrap_or(DEFAULT_LIMIT);
    if (1..=MAX_PAGE).contains(&limit) {
        Ok(limit)
    } else {
        Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "invalid_limit",
            format!("limit is a number from 1 to {MAX_PAGE}"),
        ))
    }
}

async fn pull(
    state: &AppState,
    scope: Records<'_>,
    cursor: Option<&str>,
    limit: Option<i64>,
    order: Option<&str>,
) -> ApiResult<impl IntoResponse + use<>> {
    let limit = limit_of(limit)?;
    let order = order.map(Order::parse).transpose()?.unwrap_or_default();
    let given = cursor
        .map(|text| {
            Cursor::decode(text).map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_cursor",
                    "cursor is not one this list gave out: pass back the next_cursor of a page, unchanged",
                )
            })
        })
        .transpose()?;
    let page = cdr::page_in(&state.database, scope, order, given.as_ref(), limit).await?;
    let next_cursor = page
        .records
        .last()
        .map(|stored| stored.cursor.encode())
        .or_else(|| given.map(|cursor| cursor.encode()));
    Ok((
        no_store(),
        Json(CdrPage {
            cdrs: page
                .records
                .into_iter()
                .map(|stored| stored.record)
                .collect(),
            next_cursor,
            more: page.more,
        }),
    ))
}

/// The organisation reading its records: a session in the calls section, or a token with `cdrs:read`.
pub struct ReadingCdrs(pub TenantId);

impl FromRequestParts<AppState> for ReadingCdrs {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if parts.headers.contains_key(header::AUTHORIZATION) {
            let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
            token_with(
                state,
                &tenant,
                &parts.headers,
                Scope::CdrsRead,
                "read call detail records",
            )
            .await?;
            return Ok(Self(tenant));
        }
        let acting = Acting::<section::Calls>::from_request_parts(parts, state).await?;
        Ok(Self(acting.organisation().clone()))
    }
}

/// `GET /cdrs`: the organisation's own records after a cursor.
pub async fn list(
    State(state): State<AppState>,
    ReadingCdrs(tenant): ReadingCdrs,
    Query(query): Query<PullQuery>,
) -> ApiResult<impl IntoResponse> {
    pull(
        &state,
        Records::Tenant(&tenant),
        query.cursor.as_deref(),
        query.limit,
        query.order.as_deref(),
    )
    .await
}

/// `GET /operator/cdrs`: every organisation's records after a cursor, or one organisation's.
pub async fn operator_list(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Query(query): Query<OperatorPullQuery>,
) -> ApiResult<impl IntoResponse> {
    let tenant = match (query.organisation.as_deref(), query.external_ref.as_deref()) {
        (Some(_), Some(_)) => {
            return Err(ApiError::invalid(
                "name the organisation by organisation or by external_ref, not both",
            ));
        }
        (Some(id), None) => Some(organisation(&state, id).await?),
        (None, Some(reference)) => Some(
            tenants::with_external_ref(&state.database, reference)
                .await?
                .ok_or(siphon_pbx_core::error::Error::NotFound("organisation"))?
                .id,
        ),
        (None, None) => None,
    };
    let scope = match &tenant {
        Some(tenant) => Records::Tenant(tenant),
        None => Records::All,
    };
    pull(
        &state,
        scope,
        query.cursor.as_deref(),
        query.limit,
        query.order.as_deref(),
    )
    .await
}
