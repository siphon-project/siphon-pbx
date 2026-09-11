//! Who is asking: the session cookie, the signed-in user, and JSON bodies with API-shaped errors.

use axum::Json;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::header::{COOKIE, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use siphon_pbx_core::sessions::{self, SESSION_LIFETIME, SessionUser};

use crate::AppState;
use crate::error::ApiError;

/// The session cookie's name.
pub const SESSION_COOKIE: &str = "siphon_pbx_session";

/// The session token from a request's cookies, if it carries one.
pub fn token(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|header| header.split(';'))
        .filter_map(|pair| pair.trim().split_once('='))
        .find(|(name, _)| *name == SESSION_COOKIE)
        .map(|(_, value)| value.to_owned())
        .filter(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
}

/// A `Set-Cookie` header starting a session. HttpOnly so page scripts cannot read it, SameSite
/// Strict so no other site can make the browser send it.
pub fn start_cookie(token: &str, secure: bool) -> Result<HeaderValue, ApiError> {
    let mut cookie = format!(
        "{SESSION_COOKIE}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}",
        SESSION_LIFETIME.as_secs()
    );
    if secure {
        cookie.push_str("; Secure");
    }
    HeaderValue::from_str(&cookie)
        .map_err(|_| ApiError::invalid("the session token cannot be sent as a cookie"))
}

/// A `Set-Cookie` header ending the session in the browser.
pub fn end_cookie(secure: bool) -> HeaderValue {
    if secure {
        HeaderValue::from_static(
            "siphon_pbx_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0; Secure",
        )
    } else {
        HeaderValue::from_static(
            "siphon_pbx_session=; Path=/; HttpOnly; SameSite=Strict; Max-Age=0",
        )
    }
}

/// Add a cookie header to a response's headers.
pub fn with_cookie(value: HeaderValue) -> [(axum::http::HeaderName, HeaderValue); 1] {
    [(SET_COOKIE, value)]
}

/// The signed-in user. Handlers that take it answer 401 without a valid session.
pub struct CurrentUser(pub SessionUser);

impl FromRequestParts<AppState> for CurrentUser {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let token = token(&parts.headers).ok_or_else(ApiError::unauthorized)?;
        let user = sessions::user(&state.database, &token)
            .await?
            .ok_or_else(ApiError::unauthorized)?;
        Ok(Self(user))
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
            token(&cookies(&["theme=dark; siphon_pbx_session=00ff; lang=nl"])),
            Some("00ff".to_owned())
        );
        assert_eq!(
            token(&cookies(&["theme=dark", "siphon_pbx_session=abc123"])),
            Some("abc123".to_owned())
        );
        assert_eq!(token(&cookies(&["theme=dark"])), None);
        assert_eq!(token(&cookies(&["siphon_pbx_session="])), None);
        assert_eq!(token(&cookies(&["siphon_pbx_session=../x"])), None);
    }

    #[test]
    fn cookies_are_http_only_and_same_site_strict() {
        let cookie = start_cookie("00ff", true).expect("cookie");
        let text = cookie.to_str().expect("ascii");
        assert!(text.starts_with("siphon_pbx_session=00ff; Path=/; HttpOnly; SameSite=Strict"));
        assert!(text.ends_with("; Secure"));
        assert!(
            !start_cookie("00ff", false)
                .expect("cookie")
                .to_str()
                .expect("ascii")
                .contains("Secure")
        );
        assert!(
            end_cookie(false)
                .to_str()
                .expect("ascii")
                .contains("Max-Age=0")
        );
    }
}
