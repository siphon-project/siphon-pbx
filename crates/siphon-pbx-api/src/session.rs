//! Who is asking: the session cookies, the signed-in user or operator, and JSON bodies with API-shaped
//! errors.
//!
//! A user's session and an operator's are held in different cookies and each is checked only on its
//! own site: a user's on its organisation's hostnames, an operator's at the operator address.
//!
//! A third cookie holds an operator acting as an organisation ([`siphon_pbx_core::views`]), on that
//! organisation's own hostname. **Who can reach which handler is decided here, by which extractor each
//! handler takes**, and that is the enforcement, with the one exception set out below:
//!
//! - [`Acting`] resolves one of the organisation's administrators *or* an operator acting as it, and says
//!   which, so the change is recorded in the organisation's audit log against whoever really made it.
//!   Reads and ordinary changes take it.
//! - [`Destroying`], [`HandlingASecret`] and [`ReachingCallContent`] resolve the organisation's own
//!   administrator **only**. They are the three carve-outs: an operator acting as the organisation is
//!   refused, with a code naming which one, so the console can show the action as unavailable rather than
//!   broken.
//! - [`SignedIn`] stays on the handlers about the signed-in account's own way in (its password, its second
//!   factor, its passkeys), for a user of either role. An operator acting as the organisation has no
//!   account in it, which is a different answer again.
//!
//! **An organisation's members are refused by default.** Every extractor above but [`SignedIn`] answers a
//! member 403 `admin_only`, so a handler is an administrator's unless it was opted in by wrapping its
//! extractor in [`MembersToo`], and a handler added later is an administrator's unless somebody decides
//! otherwise. A handler opted in reads through the extractor's [`Viewer`], and the core query it calls
//! shows a member only what is theirs.
//!
//! One rule is not decided here, because it needs the stored row rather than the request: a trunk, an AI
//! provider or the voice bot that holds a secret cannot be changed at all by an operator acting as the
//! organisation, since the record decides where the secret is sent. The core write refuses it against the
//! row it has locked, and it is answered as [`Refused::ASecret`].
//!
//! **Adding a handler is choosing one of these.** A handler that deletes, that touches a credential or a
//! secret, or that opens what a caller said must not take [`Acting`].

use std::time::Duration;

use axum::Json;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, COOKIE, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::audit;
use siphon_pbx_core::operators::{self, SessionOperator};
use siphon_pbx_core::sessions::{self, SessionUser};
use siphon_pbx_core::users::Role;
use siphon_pbx_core::{TenantId, views};

use crate::AppState;
use crate::error::ApiError;
use crate::site::{OperatorSite, TenantSite};

/// The cookie of a user's session, on an organisation's hostname.
pub const SESSION_COOKIE: &str = "siphon_pbx_session";
/// The cookie of an operator's session, at the operator address.
pub const OPERATOR_COOKIE: &str = "siphon_pbx_operator";
/// The cookie of an operator acting as an organisation, on that organisation's hostname. It is its own
/// cookie, never the user's, so it neither overwrites a real session in the same browser nor is mistaken
/// for one by a release that knows nothing of it.
pub const VIEW_COOKIE: &str = "siphon_pbx_view";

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

/// The name the cookie of an operator acting as an organisation goes by; see [`session_cookie`].
pub fn view_cookie(secure: bool) -> &'static str {
    if secure {
        "__Host-siphon_pbx_view"
    } else {
        VIEW_COOKIE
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

/// Why a handler is closed to an operator acting as an organisation, and what they are told instead of a
/// bare 403. Each has its own code, so the console can show exactly the affected control as unavailable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refused {
    /// It destroys something. An operator may change an organisation's configuration and not throw any
    /// of it away: a deletion is what nobody can undo for them afterwards.
    Destroying,
    /// It issues, rotates or revokes a credential or a secret, or changes a record that holds one. The
    /// first are the ones that would let an operator act as the organisation *after* the session ends,
    /// outside all of this; the second would let them keep the secret and send it somewhere of their own.
    ASecret,
    /// It opens what a caller said: a voicemail recording, a transcript or a summary. Recorded human
    /// speech is a different category from configuration, and the metadata beside it is not carved out:
    /// an operator sees that a mailbox has messages, and who left them when, but not what is in them.
    CallContent,
    /// It changes what a voice bot of the organisation is told about the organisation's calls: who called,
    /// on which number. That is a disclosure of the organisation's callers to a third party, and whether to
    /// make it is the organisation's own decision, in either direction.
    Disclosure,
    /// It is about the signed-in account's own way in, and an operator acting as an organisation has no
    /// account in it. Not a carve-out but a category error, answered distinguishably so the console does
    /// not read it as a stale session and sign the operator out.
    OwnAccount,
}

impl Refused {
    /// The code the answer carries.
    pub fn code(self) -> &'static str {
        match self {
            Self::Destroying => "destructive_in_a_view",
            Self::ASecret => "secret_in_a_view",
            Self::CallContent => "call_content_in_a_view",
            Self::Disclosure => "disclosure_in_a_view",
            Self::OwnAccount => "no_account_in_a_view",
        }
    }

    /// What the operator is told, which says what to do instead.
    fn message(self) -> &'static str {
        match self {
            Self::Destroying => {
                "nothing can be deleted while acting as the organisation from the operator console. Ask the organisation to delete it."
            }
            Self::ASecret => {
                "credentials and secrets cannot be issued, rotated or revoked while acting as the organisation from the operator console, and a trunk, provider or voice bot holding one cannot be changed: a secret would still work after the session ends, and a moved record would send the stored one elsewhere. Ask the organisation to change them."
            }
            Self::CallContent => {
                "recorded audio, transcripts and summaries cannot be opened while acting as the organisation from the operator console. Which messages and calls there are is here; what was said in them is not."
            }
            Self::Disclosure => {
                "what a voice bot or an announcement endpoint is told about the organisation's calls cannot be changed while acting as the organisation from the operator console: who called and on which number is the organisation's to disclose. Ask the organisation to change it."
            }
            Self::OwnAccount => {
                "this changes the signed-in account's own way in, and an operator acting as the organisation has no account in it."
            }
        }
    }
}

impl From<Refused> for ApiError {
    /// 403, never 401: the session is perfectly good and the console must not sign anybody out over it.
    fn from(refused: Refused) -> Self {
        Self::new(StatusCode::FORBIDDEN, refused.code(), refused.message())
    }
}

/// The answer to a member of the organisation reaching a handler that is an administrator's. 403, not
/// 401: the session is good, and the page must not sign them out over it.
pub fn admin_only() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "admin_only",
        "this needs an administrator of the organisation",
    )
}

/// Who is on an organisation's hostname, before anything about the handler they reached is applied.
pub enum Present {
    /// The organisation's own signed-in user, of either role.
    User(SessionUser),
    /// An operator inside a live session in the organisation.
    Operator {
        organisation: TenantId,
        operator: SessionOperator,
    },
}

/// Who is on the organisation's hostname: its own user's session if the request carries one, otherwise an
/// operator's session inside it, otherwise 401. The view cookie is only looked at when there is no user
/// session, so an ordinary request costs the same as it did before operators could enter.
async fn present(parts: &mut Parts, state: &AppState) -> Result<Present, ApiError> {
    let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
    if let Some(token) = token(&parts.headers, session_cookie(state.secure_cookies))
        && let Some(user) = sessions::user(&state.database, &tenant, &token).await?
    {
        return Ok(Present::User(user));
    }
    if let Some(token) = token(&parts.headers, view_cookie(state.secure_cookies))
        && let Some(viewing) = views::viewer(&state.database, &tenant, &token).await?
    {
        return Ok(Present::Operator {
            organisation: viewing.tenant,
            operator: viewing.operator,
        });
    }
    Err(ApiError::unauthorized())
}

/// Whether a handler lets the organisation's members in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Members {
    /// The default: only an administrator, or an operator acting as the organisation, gets through.
    Refused,
    /// The handler was opted in with [`MembersToo`], and reads through a [`Viewer`] that shows a member
    /// only what is theirs.
    Admitted,
}

/// **The one place a member is kept out.** Every organisation extractor but [`SignedIn`] passes the user
/// through here, so a handler that takes one of them is an administrator's unless it was wrapped in
/// [`MembersToo`].
fn admit(user: SessionUser, members: Members) -> Result<SessionUser, ApiError> {
    match (members, user.role) {
        (Members::Refused, Role::Member) => Err(admin_only()),
        (Members::Refused | Members::Admitted, Role::Admin | Role::Member) => Ok(user),
    }
}

/// An extractor about the organisation whose hostname the request was sent to, built from who is
/// [`Present`] and whether the handler lets members in.
pub trait OfTheOrganisation: Sized {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError>;
}

/// The organisation's own user, or [`Refused`] for an operator acting as it.
fn own_user(present: Present, members: Members, refused: Refused) -> Result<SessionUser, ApiError> {
    match present {
        Present::User(user) => admit(user, members),
        Present::Operator { .. } => Err(refused.into()),
    }
}

/// A handler an organisation's members may reach as well as its administrators, reading through a
/// [`Viewer`] so a member sees only what is theirs. What an operator acting as the organisation may do is
/// still `T`'s to say.
///
/// Opting a handler in is a decision about that handler alone, and the filter behind it lives in the core
/// query it calls, never here.
pub struct MembersToo<T>(pub T);

impl<T: OfTheOrganisation> FromRequestParts<AppState> for MembersToo<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        Ok(Self(T::from_present(
            present(parts, state).await?,
            Members::Admitted,
        )?))
    }
}

/// The signed-in user of the organisation whose hostname the request was sent to, **of either role**.
/// Handlers that take it answer 404 on any other site, and 401 without a valid session of that
/// organisation.
///
/// Only the handlers about that user's **own** way in take it: their password, their second factor, their
/// passkeys. An operator acting as the organisation is answered [`Refused::OwnAccount`] rather than 401,
/// because there is nothing there for them to sign in to. Anything about the organisation itself takes
/// [`Acting`] or one of the three carve-outs, which keep a member out unless wrapped in [`MembersToo`].
pub struct SignedIn(pub SessionUser);

impl FromRequestParts<AppState> for SignedIn {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        Ok(Self(own_user(
            present(parts, state).await?,
            Members::Admitted,
            Refused::OwnAccount,
        )?))
    }
}

/// Implement [`FromRequestParts`] for an organisation extractor by refusing members, which is what every
/// one of them does unless it is wrapped in [`MembersToo`].
macro_rules! refusing_members {
    ($extractor:ty) => {
        impl FromRequestParts<AppState> for $extractor {
            type Rejection = ApiError;

            async fn from_request_parts(
                parts: &mut Parts,
                state: &AppState,
            ) -> Result<Self, ApiError> {
                <$extractor>::from_present(present(parts, state).await?, Members::Refused)
            }
        }
    };
}

/// The organisation's own user, in a handler that destroys something. An operator acting as the
/// organisation is refused with [`Refused::Destroying`].
pub struct Destroying(pub SessionUser);

impl OfTheOrganisation for Destroying {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError> {
        own_user(present, members, Refused::Destroying).map(Self)
    }
}
refusing_members!(Destroying);

/// The organisation's own user, in a handler that issues, rotates or revokes a credential or a secret. An
/// operator acting as the organisation is refused with [`Refused::ASecret`].
///
/// A write that only *may* carry a secret (a trunk, an AI provider, the voice bot) takes [`Acting`]
/// instead and calls [`Acting::may_set_a_secret`] when the request it was sent actually carries one. Such
/// a record that already holds a secret is closed to an operator as a whole, by the core write itself.
pub struct HandlingASecret(pub SessionUser);

impl OfTheOrganisation for HandlingASecret {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError> {
        own_user(present, members, Refused::ASecret).map(Self)
    }
}
refusing_members!(HandlingASecret);

/// The organisation's own user, in a handler that opens what a caller said. An operator acting as the
/// organisation is refused with [`Refused::CallContent`].
pub struct ReachingCallContent(pub SessionUser);

impl OfTheOrganisation for ReachingCallContent {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError> {
        own_user(present, members, Refused::CallContent).map(Self)
    }
}
refusing_members!(ReachingCallContent);

/// Whoever is acting as an organisation on one of its own hostnames: one of its administrators, or an
/// operator inside a live session opened from the operator console.
///
/// Handlers that read, and handlers that make an ordinary change, take this. It carries **who**, not just
/// which organisation, because every change it makes is recorded in that organisation's audit log against
/// whoever really made it: an operator's write is `actor_kind = 'operator'` with the operator's own id and
/// name, never the organisation's user. See [`Acting::audit_actor`].
///
/// A handler that destroys something, that issues or revokes a credential or a secret, or that opens what
/// a caller said must take [`Destroying`], [`HandlingASecret`] or [`ReachingCallContent`] instead.
pub enum Acting {
    /// The organisation's own signed-in user.
    TheOrganisationsUser(SessionUser),
    /// An operator inside a live session in the organisation.
    AnOperator {
        organisation: TenantId,
        operator: SessionOperator,
    },
}

impl Acting {
    /// The organisation being acted on.
    pub fn organisation(&self) -> &TenantId {
        match self {
            Self::TheOrganisationsUser(user) => &user.tenant_id,
            Self::AnOperator { organisation, .. } => organisation,
        }
    }

    /// Who reads: everything for an administrator or an operator acting as the organisation, only their
    /// own for a member (who is only ever here through [`MembersToo`]).
    pub fn viewer(&self) -> Viewer {
        match self {
            Self::TheOrganisationsUser(user) => Viewer::for_user(user),
            Self::AnOperator { organisation, .. } => Viewer::Everything(organisation.clone()),
        }
    }

    /// Who the audit log records a change as. An operator's write is recorded in the organisation's own
    /// log as the operator, so the organisation can tell a change it did not make from one it did, and so
    /// can the operator months later.
    pub fn audit_actor(&self) -> audit::Actor<'_> {
        match self {
            Self::TheOrganisationsUser(user) => audit::Actor::User(user),
            Self::AnOperator { operator, .. } => audit::Actor::Operator(operator),
        }
    }

    /// Refuse the request when an operator is making it and it sets or clears one of the organisation's
    /// stored secrets: a trunk's password, an AI provider's key, the voice bot's secret.
    ///
    /// This is the half of the rule the request alone decides: a body carrying a new secret. The other
    /// half is about what is stored: **a record that already holds a secret may not be changed at all by
    /// an operator**, because its host, port, transport, base URL or kind decide where that secret is sent
    /// next, and keeping the secret while moving the record would hand it to a host the operator chose.
    /// That half is enforced in the core write, against the row it has locked (see `Error::HoldsASecret`),
    /// and answered with the same code. A record holding no secret stays an operator's to change, which
    /// keeps a carrier host or an endpoint fixable where there is nothing to send anywhere.
    pub fn may_set_a_secret(&self) -> Result<(), ApiError> {
        match self {
            Self::TheOrganisationsUser(_) => Ok(()),
            Self::AnOperator { .. } => Err(Refused::ASecret.into()),
        }
    }
}

impl OfTheOrganisation for Acting {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError> {
        match present {
            Present::User(user) => admit(user, members).map(Self::TheOrganisationsUser),
            Present::Operator {
                organisation,
                operator,
            } => Ok(Self::AnOperator {
                organisation,
                operator,
            }),
        }
    }
}
refusing_members!(Acting);

/// The signed-in operator, or an operator token acting as one. Handlers that take it answer 404 anywhere but
/// the operator address, and 401 without a valid operator session or token.
///
/// A request presenting an `Authorization` header is decided by that alone, and never by the session
/// cookie beside it: the token must be valid, and the route the request matched must be one
/// [`crate::operator_access::ROUTES`] opens to a token with a scope it carries. What it gets is the same
/// operator a session would give, with the token named on it ([`SessionOperator::via_token`]), so the
/// handler answers exactly as it does for the console and the audit log records both.
pub struct CurrentOperator(pub SessionOperator);

impl FromRequestParts<AppState> for CurrentOperator {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        OperatorSite::from_request_parts(parts, state).await?;
        if parts.headers.contains_key(AUTHORIZATION) {
            return crate::operator_access::by_token(parts, state)
                .await
                .map(Self);
        }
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
    fn a_view_of_an_organisation_is_its_own_cookie_and_never_read_as_a_users() {
        // Both live on the same hostname, so a browser can hold one of each: an administrator's own session
        // and, in another window, an operator acting as the organisation. Reading either for the other would
        // hand one of them the other's rights.
        let both = cookies(&["siphon_pbx_session=00ff; siphon_pbx_view=abcd"]);
        assert_eq!(token(&both, SESSION_COOKIE), Some("00ff".to_owned()));
        assert_eq!(token(&both, VIEW_COOKIE), Some("abcd".to_owned()));
        assert_eq!(
            token(&cookies(&["siphon_pbx_view=abcd"]), SESSION_COOKIE),
            None
        );
        assert_eq!(
            token(&cookies(&["siphon_pbx_session=00ff"]), VIEW_COOKIE),
            None
        );
        assert_eq!(view_cookie(false), VIEW_COOKIE);
        assert_eq!(view_cookie(true), "__Host-siphon_pbx_view");
    }

    #[test]
    fn each_refusal_has_a_code_of_its_own_and_says_what_to_do() {
        // The console shows a different control as unavailable for each, so two of them sharing a code
        // would make one of them unactionable.
        let all = [
            Refused::Destroying,
            Refused::ASecret,
            Refused::CallContent,
            Refused::OwnAccount,
        ];
        let mut codes: Vec<&str> = all.iter().map(|refused| refused.code()).collect();
        codes.sort_unstable();
        let mut distinct = codes.clone();
        distinct.dedup();
        assert_eq!(codes, distinct, "two refusals share a code");
        for refused in all {
            let error = ApiError::from(refused);
            // 403, not 401: the session is good, and the page signs nobody out on a 403.
            assert_eq!(error.status(), StatusCode::FORBIDDEN, "{refused:?}");
            assert_eq!(error.code(), refused.code(), "{refused:?}");
            assert!(refused.message().ends_with('.'), "{refused:?}");
            assert!(refused.message().len() > 40, "{refused:?}");
        }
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
