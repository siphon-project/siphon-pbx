//! Who is asking: the session cookies, the signed-in user or operator, and JSON bodies with API-shaped
//! errors.
//!
//! A user's session and an operator's are held in different cookies and each is checked only on its
//! own site: a user's on its organisation's hostnames, an operator's at the operator address.

use std::time::Duration;

use axum::Json;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use siphon_pbx_core::operators::{self, SessionOperator};
use siphon_pbx_core::sessions::{self, SessionUser};

use crate::AppState;
use crate::error::ApiError;
use crate::site::{OperatorSite, TenantSite};

/// The cookie of a user's session, on an organisation's hostname.
pub const SESSION_COOKIE: &str = "siphon_pbx_session";
/// The cookie of an operator's session, at the operator address.
pub const OPERATOR_COOKIE: &str = "siphon_pbx_operator";

/// The name a user's session cookie goes by. Over HTTPS it carries the `__Host-` prefix: a browser
/// accepts such a cookie only from the host itself, marked Secure and for the whole site, so another
/// hostname under the same domain can neither set it nor overwrite it.
pub fn session_cookie(secure: bool) -> &'static str {
    if secure {
        "__Host-siphon_pbx_session"
    } else {
        SESSION_COOKIE
    }
}

/// The name an operator's session cookie goes by; see [`session_cookie`].
pub fn operator_cookie(secure: bool) -> &'static str {
    if secure {
        "__Host-siphon_pbx_operator"
    } else {
        OPERATOR_COOKIE
    }
}

/// The token in a request's cookie called `name`, if it carries one.
pub fn token(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(cookie, _)| *cookie == name)
        .map(|(_, value)| value.to_owned())
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// A `Set-Cookie` header starting a session that lasts `lifetime`. HttpOnly so page scripts cannot
/// read it, SameSite Strict so no other site can make the browser send it, and with no Domain, so the
/// browser sends it back only to the host that set it.
pub fn start_cookie(
    name: &str,
    token: &str,
    lifetime: Duration,
    secure: bool,
) -> Result<HeaderValue, ApiError> {
    let mut cookie = format!(
        "{name}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
        lifetime.as_secs()
    );
    if secure {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie)
        .map_err(|_| ApiError::invalid("the session token cannot be sent as a cookie"))
}

/// A `Set-Cookie` header ending the session in the cookie called `name` in the browser.
pub fn end_cookie(name: &str, secure: bool) -> Result<HeaderValue, ApiError> {
    let mut cookie = format!("{name}=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0");
    if secure {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie).map_err(|_| ApiError::invalid("the cookie cannot be cleared"))
}

/// Add a cookie header to a response's headers.
pub fn with_cookie(value: HeaderValue) -> [(axum::http::HeaderName, HeaderValue); 1] {
    [(SET_COOKIE, value)]
}

/// The signed-in user of the organisation whose hostname the request was sent to. Handlers that take
/// it answer 404 on any other site, and 401 without a valid session of that organisation.
pub struct CurrentUser(pub SessionUser);

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
        let token = token(&parts.headers, session_cookie(state.secure_cookies))
            .ok_or_else(ApiError::unauthorized)?;
        let user = sessions::user(&state.database, &tenant, &token)
            .await?
            .ok_or_else(ApiError::unauthorized)?;
        Ok(Self(user))
    }
}

/// The signed-in operator. Handlers that take it answer 404 anywhere but the operator address, and 401
/// without a valid operator session.
pub struct CurrentOperator(pub SessionOperator);

impl FromRequestParts<AppState> for CurrentOperator {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        OperatorSite::from_request_parts(parts, state).await?;
        let token = token(&parts.headers, operator_cookie(state.secure_cookies))
            .ok_or_else(ApiError::unauthorized)?;
        let operator = operators::session_operator(&state.database, &token)
            .await?
            .ok_or_else(ApiError::unauthorized)?;
        Ok(Self(operator))
    }
}

/// A JSON body; malformed ones are answered in the API's error shape.
pub struct ApiJson<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let Json(value) = Json::<T>::from_request(request, state).await?;
        Ok(Self(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::operators::OPERATOR_SESSION_LIFETIME;
    use siphon_pbx_core::sessions::SESSION_LIFETIME;

    fn cookies(values: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in values {
            headers.append(COOKIE, HeaderValue::from_str(value).expect("header"));
        }
        headers
    }

    #[test]
    fn the_session_token_is_found_among_other_cookies() {
        assert_eq!(
            token(
                &cookies(&["theme=dark; siphon_pbx_session=00ff; lang=nl"]),
                SESSION_COOKIE
            ),
            Some("00ff".to_owned())
        );
        assert_eq!(
            token(
                &cookies(&["theme=dark", "siphon_pbx_session=abc123"]),
                SESSION_COOKIE
            ),
            Some("abc123".to_owned())
        );
        assert_eq!(token(&cookies(&["theme=dark"]), SESSION_COOKIE), None);
        assert_eq!(
            token(&cookies(&["siphon_pbx_session="]), SESSION_COOKIE),
            None
        );
        assert_eq!(
            token(&cookies(&["siphon_pbx_session=../x"]), SESSION_COOKIE),
            None
        );
    }

    #[test]
    fn a_users_cookie_and_an_operators_cookie_are_never_read_for_each_other() {
        let operator = cookies(&["siphon_pbx_operator=00ff"]);
        assert_eq!(token(&operator, SESSION_COOKIE), None);
        assert_eq!(token(&operator, OPERATOR_COOKIE), Some("00ff".to_owned()));
        assert_eq!(
            token(&cookies(&["siphon_pbx_session=00ff"]), OPERATOR_COOKIE),
            None
        );
    }

    #[test]
    fn a_secure_cookie_is_bound_to_the_host_that_set_it() {
        assert_eq!(session_cookie(false), SESSION_COOKIE);
        assert_eq!(operator_cookie(false), OPERATOR_COOKIE);
        assert_eq!(session_cookie(true), "__Host-siphon_pbx_session");
        assert_eq!(operator_cookie(true), "__Host-siphon_pbx_operator");
        let cookie =
            start_cookie(session_cookie(true), "00ff", SESSION_LIFETIME, true).expect("cookie");
        let text = cookie.to_str().expect("ascii");
        // A browser only accepts a __Host- cookie that is Secure, has Path=/ and names no Domain.
        assert!(text.starts_with("__Host-siphon_pbx_session=00ff; Path=/; "));
        assert!(text.ends_with("; Secure"));
        assert!(!text.contains("Domain"));
        assert_eq!(
            token(
                &cookies(&["siphon_pbx_session=00ff; __Host-siphon_pbx_session=abcd"]),
                session_cookie(true)
            ),
            Some("abcd".to_owned())
        );
        assert_eq!(
            token(&cookies(&["siphon_pbx_session=00ff"]), session_cookie(true)),
            None
        );
    }

    #[test]
    fn cookies_are_http_only_and_same_site_strict() {
        let cookie = start_cookie(SESSION_COOKIE, "00ff", SESSION_LIFETIME, true).expect("cookie");
        let text = cookie.to_str().expect("ascii");
        assert!(text.starts_with("siphon_pbx_session=00ff; Path=/; HttpOnly; SameSite=Strict"));
        assert!(text.ends_with("; Secure"));
        assert!(
            !start_cookie(SESSION_COOKIE, "00ff", SESSION_LIFETIME, false)
                .expect("cookie")
                .to_str()
                .expect("ascii")
                .contains("Secure")
        );
        let operator = start_cookie(OPERATOR_COOKIE, "00ff", OPERATOR_SESSION_LIFETIME, false)
            .expect("cookie");
        assert!(
            operator
                .to_str()
                .expect("ascii")
                .contains(&format!("Max-Age={}", OPERATOR_SESSION_LIFETIME.as_secs()))
        );
        let ended = end_cookie(OPERATOR_COOKIE, false).expect("cookie");
        let ended = ended.to_str().expect("ascii");
        assert!(ended.starts_with("siphon_pbx_operator=; ") && ended.contains("Max-Age=0"));
    }
}
