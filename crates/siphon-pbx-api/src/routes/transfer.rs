//! `/settings/transfer-destinations`: where the organisation's voice bot may hand a caller on, and the
//! operator's read and write of the same, and its deployment-wide policy on any number.
//!
//! Reading and writing are an administrator's (members are kept out by [`Acting`] and [`Destroying`]). A write
//! replaces the whole list, so it removes whatever it leaves out, and takes [`Destroying`]: an operator acting as
//! the organisation does not delete, and sets the list over its own route instead, recorded in the
//! organisation's own audit log as the operator. That route takes an operator token with `organisations:write`,
//! so a provisioning system can set an organisation's destinations from its own records. An organisation's
//! own API token with `transfers:read` or `transfers:write` reaches the same two routes, through the same
//! checks, recorded in the audit log as the token.

use axum::Json;
use axum::extract::{FromRequestParts, Path, State};
use axum::http::header;
use axum::http::request::Parts;
use siphon_pbx_core::TenantId;
use siphon_pbx_core::api_tokens::{Scope, TokenGrant};
use siphon_pbx_core::audit::{Actor, Author};
use siphon_pbx_core::sessions::SessionUser;
use siphon_pbx_core::transfer_destinations::{
    self, TransferPolicy, TransferSettings, TransferSettingsView,
};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::routes::operator::organisation_id;
use crate::routes::placed_calls::token_with;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying};
use crate::site::TenantSite;

/// How a request to the organisation's transfer settings was admitted: an administrator's session, or one of
/// its API tokens. A request presenting `Authorization` is decided by the token alone, never by a cookie
/// beside it.
enum Admitted {
    /// A session reading: an administrator, or an operator acting as the organisation.
    Session(Acting<section::Integrations>),
    /// The organisation's own administrator writing: an operator acting as it does not delete, and a write
    /// replaces the list.
    Writing(SessionUser),
    Token(TokenGrant),
}

/// Who is using the organisation's transfer settings, and which organisation it is.
pub struct TransferAccess {
    tenant: TenantId,
    admitted: Admitted,
}

impl TransferAccess {
    /// Who the audit log records the change as: the account, or the token.
    fn author(&self) -> Author<'_> {
        match &self.admitted {
            Admitted::Session(acting) => Author::Account(acting.audit_actor()),
            Admitted::Writing(user) => Author::Account(Actor::User(user)),
            Admitted::Token(grant) => Author::Token(grant),
        }
    }
}

/// The token on the request, when it presents `Authorization`, as the organisation's own with `scope`.
async fn transfer_token(
    parts: &mut Parts,
    state: &AppState,
    scope: Scope,
    purpose: &str,
) -> Result<Option<TransferAccess>, ApiError> {
    if !parts.headers.contains_key(header::AUTHORIZATION) {
        return Ok(None);
    }
    let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
    let grant = token_with(state, &tenant, &parts.headers, scope, purpose).await?;
    Ok(Some(TransferAccess {
        tenant,
        admitted: Admitted::Token(grant),
    }))
}

/// Whoever may read the transfer settings: an administrator's session, or a token with `transfers:read`.
pub struct ReadingTransfers(pub TransferAccess);

impl FromRequestParts<AppState> for ReadingTransfers {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(access) =
            transfer_token(parts, state, Scope::TransfersRead, "read transfer settings").await?
        {
            return Ok(Self(access));
        }
        let acting = Acting::<section::Integrations>::from_request_parts(parts, state).await?;
        Ok(Self(TransferAccess {
            tenant: acting.organisation().clone(),
            admitted: Admitted::Session(acting),
        }))
    }
}

/// Whoever may replace the transfer settings: the organisation's own administrator, or a token with
/// `transfers:write`.
pub struct WritingTransfers(pub TransferAccess);

impl FromRequestParts<AppState> for WritingTransfers {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        if let Some(access) = transfer_token(
            parts,
            state,
            Scope::TransfersWrite,
            "change transfer settings",
        )
        .await?
        {
            return Ok(Self(access));
        }
        let Destroying(user, _) =
            Destroying::<section::Integrations>::from_request_parts(parts, state).await?;
        Ok(Self(TransferAccess {
            tenant: user.tenant_id.clone(),
            admitted: Admitted::Writing(user),
        }))
    }
}

/// The organisation's transfer destinations, whether it allows any number, and whether the operator lets it.
pub async fn get(
    State(state): State<AppState>,
    ReadingTransfers(access): ReadingTransfers,
) -> ApiResult<Json<TransferSettingsView>> {
    Ok(Json(
        transfer_destinations::get(&state.database, &access.tenant).await?,
    ))
}

/// Replace them. 409 `any_number_not_allowed` when it turns any number on while the operator forbids it, 409
/// `conflict` when it leaves out a destination a flow's voice block still names, and 422 when a destination does
/// not hold up against the organisation's own extensions and queues.
pub async fn put(
    State(state): State<AppState>,
    WritingTransfers(access): WritingTransfers,
    ApiJson(body): ApiJson<TransferSettings>,
) -> ApiResult<Json<TransferSettingsView>> {
    Ok(Json(
        transfer_destinations::replace(&state.database, access.author(), &access.tenant, &body)
            .await?,
    ))
}

/// An organisation's transfer settings, read from the console or with an `organisations:read` token.
pub async fn operator_get(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
    Path(id): Path<String>,
) -> ApiResult<Json<TransferSettingsView>> {
    let tenant = organisation_id(&id)?;
    Ok(Json(
        transfer_destinations::get(&state.database, &tenant).await?,
    ))
}

/// Replace an organisation's transfer settings from the console or with an `organisations:write` token,
/// recorded in the organisation's own audit log as the operator.
pub async fn operator_put(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    Path(id): Path<String>,
    ApiJson(body): ApiJson<TransferSettings>,
) -> ApiResult<Json<TransferSettingsView>> {
    let tenant = organisation_id(&id)?;
    let written =
        transfer_destinations::replace(&state.database, Actor::Operator(&operator), &tenant, &body)
            .await?;
    tracing::info!(
        organisation = %tenant,
        operator = %operator.operator_id,
        destinations = written.destinations.len(),
        allow_any_number = written.allow_any_number,
        "an organisation's transfer destinations were set by the operator"
    );
    Ok(Json(written))
}

/// Whether organisations may let their voice bot send a caller to any number.
pub async fn operator_policy(
    State(state): State<AppState>,
    CurrentOperator(_operator): CurrentOperator,
) -> ApiResult<Json<TransferPolicy>> {
    Ok(Json(transfer_destinations::policy(&state.database).await?))
}

/// Set it, for every organisation at once. Recorded in the deployment's audit log when it changes.
pub async fn operator_set_policy(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<TransferPolicy>,
) -> ApiResult<Json<TransferPolicy>> {
    Ok(Json(
        transfer_destinations::set_policy(&state.database, &operator, body).await?,
    ))
}
