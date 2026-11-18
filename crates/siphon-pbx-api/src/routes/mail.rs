//! `/mail` and `/operator/mail`: the SMTP server mail leaves through, and a test message sent through it.
//!
//! The operator sets the instance default at the operator address; an organisation may set its own on its
//! hostnames, which overrides the default for that organisation only. A server's password is write-only:
//! it comes in a body and never goes out in one, so no answer here may be cached.
//!
//! **An operator acting as an organisation follows the rule every record holding a secret does.** They may
//! not set a password, and a server that holds one is closed to them as a whole by the core write, since
//! moving its host while keeping the password would send the password to a server of their choosing. A
//! server holding no password stays theirs to change. Sending a test is refused outright: it signs in with
//! the organisation's credentials and sends mail as the organisation.

use axum::Json;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::IntoResponse;
use serde::{Deserialize, Serialize};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::branding;
use siphon_pbx_core::mail::{self, MailTransport, Scope, Source, TransportSettings};

use crate::AppState;
use crate::error::ApiResult;
use crate::section;
use crate::session::{Acting, ApiJson, CurrentOperator, Destroying, HandlingASecret};

fn no_store() -> [(HeaderName, HeaderValue); 1] {
    [(CACHE_CONTROL, HeaderValue::from_static("no-store"))]
}

/// Where to send a test message.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestBody {
    to: String,
}

/// A test message that the server took.
#[derive(Serialize)]
pub struct TestSent {
    /// `host:port` of the server it left through.
    server: String,
    /// Which server that was.
    leaves_through: Source,
    /// The address it was sent from.
    from_address: String,
}

/// Resolve the server for `tenant` (or the instance default), send the fixed test message through it, and
/// say where it went. A failure comes back with the server's own words in it.
async fn send_test(
    state: &AppState,
    tenant: Option<&TenantId>,
    to: &str,
) -> ApiResult<impl IntoResponse + use<>> {
    let transport = mail::resolve(&state.database, state.master_key.as_deref(), tenant).await?;
    // A brand that cannot be read refuses the test rather than sending one under the stock name: nobody is
    // kept from signing in by it, and a test is only worth what it says.
    let brand = branding::get(&state.database).await?;
    mail::send(
        &transport,
        &mail::test_message(to, &transport, &brand.product_name),
    )
    .await?;
    Ok((
        no_store(),
        Json(TestSent {
            server: transport.server(),
            leaves_through: transport.source(),
            from_address: transport.from_address(),
        }),
    ))
}

// ── the organisation's own ───────────────────────────────────────────────────────────────────────────

/// The organisation's own server, the instance default beside it, and which of the two its mail leaves
/// through.
pub async fn get(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
) -> ApiResult<impl IntoResponse> {
    let settings = mail::for_organisation(&state.database, acting.organisation()).await?;
    Ok((no_store(), Json(settings)))
}

/// Set the organisation's own server, or change it. Sent without a password it keeps the stored one.
pub async fn set(
    State(state): State<AppState>,
    acting: Acting<section::Settings>,
    ApiJson(body): ApiJson<TransportSettings>,
) -> ApiResult<impl IntoResponse> {
    if body.password.is_some() {
        acting.may_set_a_secret()?;
    }
    let transport = mail::set(
        &state.database,
        acting.audit_actor(),
        Scope::Organisation(acting.organisation()),
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    Ok((no_store(), Json::<MailTransport>(transport)))
}

/// Remove the organisation's own server. Its mail then leaves through the instance default, if any.
pub async fn delete(
    State(state): State<AppState>,
    Destroying(user, _): Destroying<section::Settings>,
) -> ApiResult<StatusCode> {
    mail::delete(
        &state.database,
        Actor::User(&user),
        Scope::Organisation(&user.tenant_id),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Send a test message through whichever server the organisation's mail leaves through.
pub async fn test(
    State(state): State<AppState>,
    HandlingASecret(user, _): HandlingASecret<section::Settings>,
    ApiJson(body): ApiJson<TestBody>,
) -> ApiResult<impl IntoResponse> {
    tracing::info!(organisation = %user.tenant_id, "an administrator is sending a test message");
    send_test(&state, Some(&user.tenant_id), &body.to).await
}

// ── the instance default ─────────────────────────────────────────────────────────────────────────────

/// The instance default, or `null` while there is none.
pub async fn operator_get(
    State(state): State<AppState>,
    _operator: CurrentOperator,
) -> ApiResult<impl IntoResponse> {
    let transport = mail::get(&state.database, Scope::Instance).await?;
    Ok((no_store(), Json::<Option<MailTransport>>(transport)))
}

/// Set the instance default, or change it. Sent without a password it keeps the stored one.
pub async fn operator_set(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<TransportSettings>,
) -> ApiResult<impl IntoResponse> {
    let transport = mail::set(
        &state.database,
        Actor::Operator(&operator),
        Scope::Instance,
        state.master_key.as_deref(),
        &body,
    )
    .await?;
    Ok((no_store(), Json(transport)))
}

/// Remove the instance default. Organisations with a server of their own keep sending through it.
pub async fn operator_delete(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<StatusCode> {
    mail::delete(&state.database, Actor::Operator(&operator), Scope::Instance).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Send a test message through the instance default.
pub async fn operator_test(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    ApiJson(body): ApiJson<TestBody>,
) -> ApiResult<impl IntoResponse> {
    tracing::info!(operator = %operator.operator_id, "an operator is sending a test message");
    send_test(&state, None, &body.to).await
}
