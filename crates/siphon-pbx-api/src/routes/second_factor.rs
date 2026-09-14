//! Two-step sign-in: completing a sign-in with a code from an authenticator app or a recovery code, and
//! a signed-in account turning its own second factor on and off. The same for an organisation's users on
//! its hostnames and for operators at the operator address.
//!
//! A wrong code or password answers 403, never 401: the UI signs out on a 401 anywhere but the sign-in
//! itself, and a mistyped code is no reason to. A second factor locked by too many wrong codes in a row
//! answers 429, with `Retry-After` saying when to try again.

use axum::Json;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::second_factor::{
    self, Completion, Confirmation, PasswordChecked, PendingSignIn, SecondStep, Status,
};

use crate::AppState;
use crate::error::{ApiError, ApiResult};
use crate::routes::{operator, system};
use crate::session::{
    ApiJson, CurrentOperator, CurrentUser, operator_cookie, session_cookie, token,
};
use crate::site::{OperatorSite, TenantSite};

/// An answer that must not be cached: what it carries is shown this once.
pub(crate) fn not_cached(body: impl IntoResponse) -> Response {
    (
        [(CACHE_CONTROL, HeaderValue::from_static("no-store"))],
        body,
    )
        .into_response()
}

/// The answer to a right password for an account with a second factor on: no session yet, only the
/// pending sign-in a code completes.
pub fn asked(pending: PendingSignIn) -> Response {
    #[derive(Serialize)]
    struct Asked {
        second_factor: PendingSignIn,
    }
    not_cached(Json(Asked {
        second_factor: pending,
    }))
}

/// What completes a pending sign-in: its token, and either a code from the app or a recovery code. No
/// `Debug`, so no code can end up in a log.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SecondStepBody {
    pending: String,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    recovery_code: Option<String>,
}

impl SecondStepBody {
    fn step(&self) -> ApiResult<SecondStep<'_>> {
        match (&self.code, &self.recovery_code) {
            (Some(code), None) => Ok(SecondStep::Code(code)),
            (None, Some(code)) => Ok(SecondStep::RecoveryCode(code)),
            _ => Err(ApiError::invalid(
                "send either a code from the authenticator app or a recovery code",
            )),
        }
    }
}

/// A code from the app, confirming an enrolment.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CodeBody {
    code: String,
}

/// The account's password, confirming a change.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PasswordBody {
    pub(crate) password: String,
}

/// The whole seconds from `now` until `until`, rounded up and never less than one, as `Retry-After`
/// gives them.
fn seconds_until(until: jiff::Timestamp, now: jiff::Timestamp) -> u64 {
    let wait = until.duration_since(now);
    let seconds = wait.as_secs() + i64::from(wait.subsec_nanos() > 0);
    u64::try_from(seconds).unwrap_or(0).max(1)
}

/// Complete a sign-in to the organisation whose hostname this is. Another organisation's pending
/// sign-in is not found here.
pub async fn complete_sign_in(
    State(state): State<AppState>,
    TenantSite(tenant): TenantSite,
    ApiJson(body): ApiJson<SecondStepBody>,
) -> ApiResult<Response> {
    let now = jiff::Timestamp::now();
    let completion = second_factor::complete_user_sign_in(
        &state.database,
        state.master_key.as_deref(),
        &tenant,
        body.pending.trim(),
        body.step()?,
        now,
    )
    .await?;
    match completion {
        Completion::SignedIn(session) => {
            state.metrics.sign_in(true);
            system::signed_in(&state, &tenant, &session.token).await
        }
        Completion::WrongCode => {
            state.metrics.sign_in(false);
            Err(ApiError::wrong_code())
        }
        Completion::SignInAgain => {
            state.metrics.sign_in(false);
            Err(ApiError::sign_in_again())
        }
        Completion::Locked { until } => {
            state.metrics.sign_in(false);
            tracing::warn!(organisation = %tenant, "a sign-in was refused: two-step sign-in is locked after too many wrong codes");
            Err(ApiError::second_factor_locked(seconds_until(until, now)))
        }
    }
}

/// Complete an operator's sign-in.
pub async fn operator_complete_sign_in(
    State(state): State<AppState>,
    _site: OperatorSite,
    ApiJson(body): ApiJson<SecondStepBody>,
) -> ApiResult<Response> {
    let now = jiff::Timestamp::now();
    let completion = second_factor::complete_operator_sign_in(
        &state.database,
        state.master_key.as_deref(),
        body.pending.trim(),
        body.step()?,
        now,
    )
    .await?;
    match completion {
        Completion::SignedIn(session) => {
            state.metrics.sign_in(true);
            operator::signed_in(&state, &session.token, StatusCode::OK).await
        }
        Completion::WrongCode => {
            state.metrics.sign_in(false);
            Err(ApiError::wrong_code())
        }
        Completion::SignInAgain => {
            state.metrics.sign_in(false);
            Err(ApiError::sign_in_again())
        }
        Completion::Locked { until } => {
            state.metrics.sign_in(false);
            tracing::warn!(
                "an operator's sign-in was refused: two-step sign-in is locked after too many wrong codes"
            );
            Err(ApiError::second_factor_locked(seconds_until(until, now)))
        }
    }
}

/// Whether the signed-in user's second factor is on, and how many recovery codes are left.
pub async fn status(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Json<Status>> {
    Ok(Json(
        second_factor::status(&state.database, Actor::User(&user)).await?,
    ))
}

/// Whether the signed-in operator's second factor is on, and how many recovery codes are left.
pub async fn operator_status(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<Json<Status>> {
    Ok(Json(
        second_factor::status(&state.database, Actor::Operator(&operator)).await?,
    ))
}

/// Start turning the signed-in user's second factor on: the secret for the app, shown this once.
pub async fn start_enrolment(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
) -> ApiResult<Response> {
    enrol(&state, Actor::User(&user)).await
}

/// Start turning the signed-in operator's second factor on.
pub async fn operator_start_enrolment(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
) -> ApiResult<Response> {
    enrol(&state, Actor::Operator(&operator)).await
}

async fn enrol(state: &AppState, account: Actor<'_>) -> ApiResult<Response> {
    let enrolment = second_factor::start_enrolment(
        &state.database,
        state.master_key.as_deref(),
        account,
        jiff::Timestamp::now(),
    )
    .await?;
    Ok(not_cached(Json(enrolment)))
}

/// Turn the signed-in user's second factor on with a code from the app: the recovery codes, shown this
/// once. The user's other sessions end; the one this request was sent in goes on.
pub async fn confirm_enrolment(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    headers: HeaderMap,
    ApiJson(body): ApiJson<CodeBody>,
) -> ApiResult<Response> {
    let token =
        token(&headers, session_cookie(state.secure_cookies)).ok_or_else(ApiError::unauthorized)?;
    let answer = confirm(&state, Actor::User(&user), &token, &body.code).await?;
    tracing::info!(organisation = %user.tenant_id, user = %user.user_id, "two-step sign-in turned on, other sessions ended");
    Ok(answer)
}

/// Turn the signed-in operator's second factor on with a code from the app.
pub async fn operator_confirm_enrolment(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    headers: HeaderMap,
    ApiJson(body): ApiJson<CodeBody>,
) -> ApiResult<Response> {
    let token = token(&headers, operator_cookie(state.secure_cookies))
        .ok_or_else(ApiError::unauthorized)?;
    let answer = confirm(&state, Actor::Operator(&operator), &token, &body.code).await?;
    tracing::info!(operator = %operator.operator_id, "two-step sign-in turned on, other sessions ended");
    Ok(answer)
}

async fn confirm(
    state: &AppState,
    account: Actor<'_>,
    token: &str,
    code: &str,
) -> ApiResult<Response> {
    match second_factor::confirm_enrolment(
        &state.database,
        state.master_key.as_deref(),
        account,
        token,
        code,
        jiff::Timestamp::now(),
    )
    .await?
    {
        Confirmation::Confirmed(recovery_codes) => Ok(not_cached(Json(recovery_codes))),
        Confirmation::WrongCode => Err(ApiError::wrong_code()),
    }
}

/// Turn the signed-in user's second factor off, with their password.
pub async fn disable(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordBody>,
) -> ApiResult<StatusCode> {
    let token =
        token(&headers, session_cookie(state.secure_cookies)).ok_or_else(ApiError::unauthorized)?;
    turn_off(&state, Actor::User(&user), &token, &body.password).await?;
    tracing::info!(organisation = %user.tenant_id, user = %user.user_id, "two-step sign-in turned off");
    Ok(StatusCode::NO_CONTENT)
}

/// Turn the signed-in operator's second factor off, with their password.
pub async fn operator_disable(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordBody>,
) -> ApiResult<StatusCode> {
    let token = token(&headers, operator_cookie(state.secure_cookies))
        .ok_or_else(ApiError::unauthorized)?;
    turn_off(&state, Actor::Operator(&operator), &token, &body.password).await?;
    tracing::info!(operator = %operator.operator_id, "two-step sign-in turned off");
    Ok(StatusCode::NO_CONTENT)
}

async fn turn_off(
    state: &AppState,
    account: Actor<'_>,
    token: &str,
    password: &str,
) -> ApiResult<()> {
    match second_factor::disable(&state.database, account, token, password).await? {
        PasswordChecked::Done(()) => Ok(()),
        PasswordChecked::WrongPassword => Err(ApiError::wrong_password()),
    }
}

/// New recovery codes for the signed-in user, with their password: shown this once, and the old ones
/// stop working.
pub async fn regenerate_recovery_codes(
    State(state): State<AppState>,
    CurrentUser(user): CurrentUser,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordBody>,
) -> ApiResult<Response> {
    let token =
        token(&headers, session_cookie(state.secure_cookies)).ok_or_else(ApiError::unauthorized)?;
    regenerate(&state, Actor::User(&user), &token, &body.password).await
}

/// New recovery codes for the signed-in operator, with their password.
pub async fn operator_regenerate_recovery_codes(
    State(state): State<AppState>,
    CurrentOperator(operator): CurrentOperator,
    headers: HeaderMap,
    ApiJson(body): ApiJson<PasswordBody>,
) -> ApiResult<Response> {
    let token = token(&headers, operator_cookie(state.secure_cookies))
        .ok_or_else(ApiError::unauthorized)?;
    regenerate(&state, Actor::Operator(&operator), &token, &body.password).await
}

async fn regenerate(
    state: &AppState,
    account: Actor<'_>,
    token: &str,
    password: &str,
) -> ApiResult<Response> {
    match second_factor::regenerate_recovery_codes(&state.database, account, token, password)
        .await?
    {
        PasswordChecked::Done(recovery_codes) => Ok(not_cached(Json(recovery_codes))),
        PasswordChecked::WrongPassword => Err(ApiError::wrong_password()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> jiff::Timestamp {
        text.parse().expect("a timestamp")
    }

    #[test]
    fn retry_after_is_whole_seconds_rounded_up_and_never_less_than_one() {
        let now = at("2026-09-14T09:00:00Z");
        assert_eq!(seconds_until(at("2026-09-14T09:15:00Z"), now), 900);
        assert_eq!(seconds_until(at("2026-09-14T09:14:59.001Z"), now), 900);
        assert_eq!(seconds_until(at("2026-09-14T09:00:00.2Z"), now), 1);
        assert_eq!(seconds_until(now, now), 1);
        assert_eq!(seconds_until(at("2026-09-14T08:59:00Z"), now), 1);
    }
}
