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
//! **An organisation's members are refused by default, and every handler names its section.** Every
//! extractor above but [`SignedIn`] takes a [`Scope`] marker from [`crate::section`] as a type parameter
//! (`Acting<section::Flows>`), with no default, so a handler cannot be written without saying which part of
//! the console it belongs to. An administrator gets through whatever it says. A member gets through only
//! when the marker is a grantable section and one of their permission groups grants it, and is otherwise
//! answered 403 `section_required` (a section they could be granted) or `admin_only` (one nobody can be
//! granted: users, tokens, access rules, audit, captures, the groups themselves). A handler is also open to
//! members when wrapped in [`MembersToo`], and then reads through a [`Viewer`] that shows a member only what
//! is theirs, widened to everything of its section when a group grants it.
//!
//! One rule is not decided here, because it needs the stored row rather than the request: a trunk, an AI
//! provider or the voice bot that holds a secret cannot be changed at all by an operator acting as the
//! organisation, since the record decides where the secret is sent. The core write refuses it against the
//! row it has locked, and it is answered as [`Refused::ASecret`].
//!
//! **Adding a handler is choosing one of these.** A handler that deletes, that touches a credential or a
//! secret, or that opens what a caller said must not take [`Acting`].

use std::marker::PhantomData;
use std::time::Duration;

use axum::Json;
use axum::extract::{FromRequest, FromRequestParts, MatchedPath, Request};
use axum::http::StatusCode;
use axum::http::header::{AUTHORIZATION, COOKIE, SET_COOKIE};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use serde::de::DeserializeOwned;
use siphon_pbx_core::access::Viewer;
use siphon_pbx_core::audit;
use siphon_pbx_core::operators::{self, SessionOperator};
use siphon_pbx_core::permissions::{self, Section, Sections};
use siphon_pbx_core::second_factor_policy::SecondFactorStanding;
use siphon_pbx_core::sessions::{self, SessionUser};
use siphon_pbx_core::users::Role;
use siphon_pbx_core::{TenantId, views};

use crate::AppState;
use crate::error::ApiError;
use crate::section::{Need, Scope};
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

/// The answer to a member of the organisation reaching a handler that is an administrator's and that no
/// group can grant. 403, not 401: the session is good, and the page must not sign them out over it.
pub fn admin_only() -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "admin_only",
        "this needs an administrator of the organisation",
    )
}

/// The answer to a member reaching a handler of a section none of their groups grants. A different code
/// from [`admin_only`], so the console can tell "ask for this permission" from "this is not grantable".
pub fn section_required(section: Section) -> ApiError {
    ApiError::new(
        StatusCode::FORBIDDEN,
        "section_required",
        format!(
            "this needs an administrator of the organisation, or a permission group that grants {}",
            section.as_str()
        ),
    )
}

/// Who is on an organisation's hostname, before anything about the handler they reached is applied.
pub enum Present {
    /// The organisation's own signed-in user, of either role, with the sections their groups grant (read
    /// for a member only: an administrator holds every one and needs no lookup).
    User(SessionUser, Sections),
    /// An operator inside a live session in the organisation.
    Operator {
        organisation: TenantId,
        operator: SessionOperator,
    },
}

/// Who is on the organisation's hostname: its own user's session if the request carries one, otherwise an
/// operator's session inside it, otherwise 401. The view cookie is only looked at when there is no user
/// session, so an ordinary request costs the same as it did before operators could enter. A member's
/// sections are read afresh with every request, so a change to a group takes effect on the next one.
async fn present(parts: &mut Parts, state: &AppState) -> Result<Present, ApiError> {
    let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
    // Signed in by a trusted proxy, the proxy is the only way anybody is present: no cookie is looked at, so
    // neither a session nor an operator's view can be carried in beside it.
    if let Some(proxy) = &state.trusted_proxy {
        let user = crate::trusted_proxy::user(parts, state, proxy, &tenant).await?;
        let sections = sections_of(state, &tenant, &user).await?;
        return Ok(Present::User(user, sections));
    }
    if let Some(token) = token(&parts.headers, session_cookie(state.secure_cookies))
        && let Some((user, standing)) =
            sessions::user_with_standing(&state.database, &tenant, &token).await?
    {
        // A session restricted to enrolling reaches what enrolling takes and nothing else. Decided here, in
        // the one place every extractor resolves the user, so no handler can skip it.
        if standing.is_enrolment_only()
            && !crate::enrolment_access::organisation_allows(
                parts.method.as_str(),
                matched_path(parts),
            )
        {
            return Err(crate::enrolment_access::enrolment_required());
        }
        let sections = sections_of(state, &tenant, &user).await?;
        return Ok(Present::User(user, sections));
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

/// The sections `user` holds: every one for an administrator, what their groups grant for a member.
async fn sections_of(
    state: &AppState,
    tenant: &TenantId,
    user: &SessionUser,
) -> Result<Sections, ApiError> {
    Ok(match user.role {
        Role::Admin => Sections::every(),
        Role::Member => permissions::sections_of(&state.database, tenant, &user.user_id).await?,
    })
}

/// The user a trusted proxy says a request to the organisation's hostname is, when the deployment names one:
/// `Some` with that user (or the request's refusal), `None` when no trusted proxy signs people in. For the
/// handler that says who is signed in, which reads the session cookie itself otherwise.
pub struct ByTrustedProxy(pub Option<SessionUser>);

impl FromRequestParts<AppState> for ByTrustedProxy {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        let Some(proxy) = &state.trusted_proxy else {
            return Ok(Self(None));
        };
        let TenantSite(tenant) = TenantSite::from_request_parts(parts, state).await?;
        Ok(Self(Some(
            crate::trusted_proxy::user(parts, state, proxy, &tenant).await?,
        )))
    }
}

/// Whether a handler lets the organisation's members in regardless of their groups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Members {
    /// The default: an administrator, an operator acting as the organisation, or a member whose groups
    /// grant the handler's section gets through.
    Refused,
    /// The handler was opted in with [`MembersToo`], and reads through a [`Viewer`] that shows a member
    /// only what is theirs (or everything of its section, when a group grants it).
    Admitted,
}

/// **The one place a member is kept out.** Every organisation extractor but [`SignedIn`] passes the user
/// through here, so a handler that takes one of them is an administrator's, or a section's, unless it was
/// wrapped in [`MembersToo`].
fn admit(
    user: SessionUser,
    sections: &Sections,
    members: Members,
    need: Need,
) -> Result<SessionUser, ApiError> {
    match (members, user.role) {
        (Members::Refused | Members::Admitted, Role::Admin) | (Members::Admitted, Role::Member) => {
            Ok(user)
        }
        (Members::Refused, Role::Member) => match need {
            Need::Section(section) if sections.contains(section) => Ok(user),
            Need::Section(section) => Err(section_required(section)),
            Need::Administrator => Err(admin_only()),
        },
    }
}

/// An extractor about the organisation whose hostname the request was sent to, built from who is
/// [`Present`] and whether the handler lets members in.
pub trait OfTheOrganisation: Sized {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError>;
}

/// The organisation's own user and the sections they hold, or [`Refused`] for an operator acting as it.
fn own_user(
    present: Present,
    members: Members,
    need: Need,
    refused: Refused,
) -> Result<(SessionUser, Sections), ApiError> {
    match present {
        Present::User(user, sections) => {
            admit(user, &sections, members, need).map(|user| (user, sections))
        }
        Present::Operator { .. } => Err(refused.into()),
    }
}

/// The sections a user holds, carried by the extractors that reach a handler of section `S`, so the handler
/// can read through the right [`Viewer`].
pub struct Granted<S: Scope> {
    sections: Sections,
    scope: PhantomData<fn() -> S>,
}

impl<S: Scope> Granted<S> {
    fn new(sections: Sections) -> Self {
        Self {
            sections,
            scope: PhantomData,
        }
    }

    /// Who `user` reads as in this handler's section: their own, unless a group grants the section.
    pub fn viewer(&self, user: &SessionUser) -> Viewer {
        match S::NEED {
            Need::Section(section) => Viewer::for_user_in(user, &self.sections, section),
            Need::Administrator => Viewer::for_user(user),
        }
    }
}

/// A handler an organisation's members may reach as well as its administrators, reading through a
/// [`Viewer`] so a member sees only what is theirs, or everything of its section when a group grants it.
/// What an operator acting as the organisation may do is still `T`'s to say.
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
/// [`Acting`] or one of the three carve-outs, which name their section.
pub struct SignedIn(pub SessionUser);

impl FromRequestParts<AppState> for SignedIn {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        own_user(
            present(parts, state).await?,
            Members::Admitted,
            Need::Administrator,
            Refused::OwnAccount,
        )
        .map(|(user, _)| Self(user))
    }
}

/// Implement [`FromRequestParts`] for an organisation extractor by refusing members its section does not
/// reach, which is what every one of them does unless it is wrapped in [`MembersToo`].
macro_rules! refusing_members {
    ($extractor:ident) => {
        impl<S: Scope> FromRequestParts<AppState> for $extractor<S> {
            type Rejection = ApiError;

            async fn from_request_parts(
                parts: &mut Parts,
                state: &AppState,
            ) -> Result<Self, ApiError> {
                <$extractor<S>>::from_present(present(parts, state).await?, Members::Refused)
            }
        }
    };
}

/// The organisation's own user, in a handler of section `S` that destroys something. An operator acting
/// as the organisation is refused with [`Refused::Destroying`].
pub struct Destroying<S: Scope>(pub SessionUser, pub Granted<S>);

impl<S: Scope> OfTheOrganisation for Destroying<S> {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError> {
        own_user(present, members, S::NEED, Refused::Destroying)
            .map(|(user, sections)| Self(user, Granted::new(sections)))
    }
}
refusing_members!(Destroying);

/// The organisation's own user, in a handler of section `S` that issues, rotates or revokes a credential
/// or a secret. An operator acting as the organisation is refused with [`Refused::ASecret`].
///
/// A member whose group grants the section may handle its secrets: a trunk's password is the trunk
/// section's, and withholding it would make the grant decorative.
///
/// A write that only *may* carry a secret (a trunk, an AI provider, the voice bot) takes [`Acting`]
/// instead and calls [`Acting::may_set_a_secret`] when the request it was sent actually carries one. Such
/// a record that already holds a secret is closed to an operator as a whole, by the core write itself.
pub struct HandlingASecret<S: Scope>(pub SessionUser, pub PhantomData<fn() -> S>);

impl<S: Scope> OfTheOrganisation for HandlingASecret<S> {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError> {
        own_user(present, members, S::NEED, Refused::ASecret)
            .map(|(user, _)| Self(user, PhantomData))
    }
}
refusing_members!(HandlingASecret);

/// The organisation's own user, in a handler of section `S` that opens what a caller said. An operator
/// acting as the organisation is refused with [`Refused::CallContent`].
pub struct ReachingCallContent<S: Scope>(pub SessionUser, pub Granted<S>);

impl<S: Scope> OfTheOrganisation for ReachingCallContent<S> {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError> {
        own_user(present, members, S::NEED, Refused::CallContent)
            .map(|(user, sections)| Self(user, Granted::new(sections)))
    }
}
refusing_members!(ReachingCallContent);

/// Who is acting inside an [`Acting`].
enum Who {
    /// The organisation's own signed-in user.
    TheOrganisationsUser(SessionUser),
    /// An operator inside a live session in the organisation.
    AnOperator {
        organisation: TenantId,
        operator: SessionOperator,
    },
}

/// Whoever is acting as an organisation on one of its own hostnames, in a handler of section `S`: one of
/// its administrators, a member whose permission groups grant `S`, or an operator inside a live session
/// opened from the operator console.
///
/// Handlers that read, and handlers that make an ordinary change, take this. It carries **who**, not just
/// which organisation, because every change it makes is recorded in that organisation's audit log against
/// whoever really made it: an operator's write is `actor_kind = 'operator'` with the operator's own id and
/// name, never the organisation's user. See [`Acting::audit_actor`].
///
/// A handler that destroys something, that issues or revokes a credential or a secret, or that opens what
/// a caller said must take [`Destroying`], [`HandlingASecret`] or [`ReachingCallContent`] instead.
pub struct Acting<S: Scope> {
    who: Who,
    sections: Sections,
    scope: PhantomData<fn() -> S>,
}

impl<S: Scope> Acting<S> {
    /// The organisation being acted on.
    pub fn organisation(&self) -> &TenantId {
        match &self.who {
            Who::TheOrganisationsUser(user) => &user.tenant_id,
            Who::AnOperator { organisation, .. } => organisation,
        }
    }

    /// Who reads: everything for an administrator or an operator acting as the organisation, only their
    /// own for a member (who is only ever here through [`MembersToo`], or through a group that grants this
    /// handler's section, which shows them everything of it).
    pub fn viewer(&self) -> Viewer {
        match &self.who {
            Who::TheOrganisationsUser(user) => match S::NEED {
                Need::Section(section) => Viewer::for_user_in(user, &self.sections, section),
                Need::Administrator => Viewer::for_user(user),
            },
            Who::AnOperator { organisation, .. } => Viewer::Everything(organisation.clone()),
        }
    }

    /// Who the audit log records a change as. An operator's write is recorded in the organisation's own
    /// log as the operator, so the organisation can tell a change it did not make from one it did, and so
    /// can the operator months later.
    pub fn audit_actor(&self) -> audit::Actor<'_> {
        match &self.who {
            Who::TheOrganisationsUser(user) => audit::Actor::User(user),
            Who::AnOperator { operator, .. } => audit::Actor::Operator(operator),
        }
    }

    /// What whoever is acting may do with a stored secret: everything for the organisation's own user,
    /// nothing for an operator inside a live session, which is the rule [`Self::may_set_a_secret`] states.
    /// Handed to the core write that needs it, which decides against the row it locks.
    pub fn secret_authority(&self) -> audit::SecretAuthority {
        match &self.who {
            Who::TheOrganisationsUser(_) => audit::SecretAuthority::Granted,
            Who::AnOperator { .. } => audit::SecretAuthority::ClosedInAView,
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
    ///
    /// A member whose group grants the section may set the secrets in it, as an administrator may.
    pub fn may_set_a_secret(&self) -> Result<(), ApiError> {
        match &self.who {
            Who::TheOrganisationsUser(_) => Ok(()),
            Who::AnOperator { .. } => Err(Refused::ASecret.into()),
        }
    }
}

impl<S: Scope> OfTheOrganisation for Acting<S> {
    fn from_present(present: Present, members: Members) -> Result<Self, ApiError> {
        match present {
            Present::User(user, sections) => {
                let user = admit(user, &sections, members, S::NEED)?;
                Ok(Self {
                    who: Who::TheOrganisationsUser(user),
                    sections,
                    scope: PhantomData,
                })
            }
            Present::Operator {
                organisation,
                operator,
            } => Ok(Self {
                who: Who::AnOperator {
                    organisation,
                    operator,
                },
                sections: Sections::none(),
                scope: PhantomData,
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
///
/// A session restricted to enrolling a second factor reaches only what [`crate::enrolment_access`] lists
/// (answered 403 `second_factor_enrolment_required` otherwise); a token is not a session and is never
/// restricted.
pub struct CurrentOperator(pub SessionOperator);

impl FromRequestParts<AppState> for CurrentOperator {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        operator_with_standing(parts, state)
            .await
            .map(|(operator, _)| Self(operator))
    }
}

/// [`CurrentOperator`] and where the session stands against the second factor requirement, for the handler
/// that tells the console (`GET /operator/session`). A token stands as [`SecondFactorStanding::NotRequired`].
pub struct CurrentOperatorWithStanding(pub SessionOperator, pub SecondFactorStanding);

impl FromRequestParts<AppState> for CurrentOperatorWithStanding {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, ApiError> {
        operator_with_standing(parts, state)
            .await
            .map(|(operator, standing)| Self(operator, standing))
    }
}

async fn operator_with_standing(
    parts: &mut Parts,
    state: &AppState,
) -> Result<(SessionOperator, SecondFactorStanding), ApiError> {
    OperatorSite::from_request_parts(parts, state).await?;
    if parts.headers.contains_key(AUTHORIZATION) {
        return crate::operator_access::by_token(parts, state)
            .await
            .map(|operator| (operator, SecondFactorStanding::NotRequired));
    }
    let token = token(&parts.headers, operator_cookie(state.secure_cookies))
        .ok_or_else(ApiError::unauthorized)?;
    let (operator, standing) = operators::session_operator_with_standing(&state.database, &token)
        .await?
        .ok_or_else(ApiError::unauthorized)?;
    if standing.is_enrolment_only()
        && !crate::enrolment_access::operator_allows(parts.method.as_str(), matched_path(parts))
    {
        return Err(crate::enrolment_access::enrolment_required());
    }
    Ok((operator, standing))
}

/// The route the router matched for the request, with the mount prefix, if it matched one.
fn matched_path(parts: &Parts) -> Option<&str> {
    parts
        .extensions
        .get::<MatchedPath>()
        .map(MatchedPath::as_str)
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
