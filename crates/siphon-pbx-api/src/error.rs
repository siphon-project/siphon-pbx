//! Errors as the API reports them: a status code and `{"error": {"code", "message"}}`.

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::http::header::RETRY_AFTER;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use siphon_pbx_core::Error;
use siphon_pbx_core::ai::copilot::CopilotError;
use siphon_pbx_core::caddy::ProxyError;
use siphon_pbx_core::mail::MailError;
use siphon_pbx_core::passkeys::PasskeyRefusal;

use crate::session::Refused;

/// An error on its way to the client.
#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    /// How many seconds to wait before trying again, sent as `Retry-After`.
    retry_after: Option<u64>,
    /// The setting a refusal is about and what it takes, for a refusal that names one.
    ///
    /// Boxed, with the flow's id beside it, so an error stays small enough to be returned by value.
    field: Option<Box<Field>>,
    /// The flow a refusal is about, for one that names an existing flow: what a retry recognises it by.
    flow_id: Option<String>,
    /// Every reason a flow cannot be the default flow template, for the refusal that lists them.
    reasons: Vec<Reason>,
}

/// One reason a flow cannot be the template: a machine code, words and the block it is about.
#[derive(Debug, Serialize)]
struct Reason {
    code: siphon_pbx_core::default_flow_template::RefusalCode,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    node: Option<String>,
}

/// The setting a refusal is about, and what it takes.
#[derive(Debug)]
struct Field {
    field: String,
    allowed: String,
}

#[derive(Serialize)]
struct Body<'a> {
    error: Detail<'a>,
}

#[derive(Serialize)]
struct Detail<'a> {
    code: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    allowed: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    flow_id: Option<&'a str>,
    #[serde(skip_serializing_if = "<[Reason]>::is_empty")]
    reasons: &'a [Reason],
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retry_after: None,
            field: None,
            flow_id: None,
            reasons: Vec::new(),
        }
    }

    /// No session, or it expired.
    pub fn unauthorized() -> Self {
        Self::new(StatusCode::UNAUTHORIZED, "unauthorized", "sign in first")
    }

    /// The current password sent with a password change is not right. 403 rather than 401: the
    /// session is fine, and the UI signs out on a 401.
    pub fn wrong_current_password() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "current_password",
            "the current password is not right",
        )
    }

    /// A code sent for a second step, or to confirm an enrolment, is not right. 403 for the same reason
    /// as a wrong current password.
    pub fn wrong_code() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "second_factor",
            "the code is not right",
        )
    }

    /// A pending sign-in is gone: it expired, had too many wrong codes, or is not this site's. Only
    /// the password starts another.
    pub fn sign_in_again() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "sign_in_again",
            "this sign-in has expired or had too many wrong codes; sign in again",
        )
    }

    /// Too many wrong codes in a row have locked the account's second factor for `retry_after` more
    /// seconds. 429 rather than 401 or 403: nothing sent is checked until the lock ends, `Retry-After`
    /// says when that is, and the UI signs nobody out on it.
    pub fn second_factor_locked(retry_after: u64) -> Self {
        let minutes = retry_after.div_ceil(60).max(1);
        let unit = if minutes == 1 { "minute" } else { "minutes" };
        Self {
            retry_after: Some(retry_after),
            ..Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "second_factor_locked",
                format!(
                    "too many wrong codes in a row have locked two-step sign-in for this account; try again in {minutes} {unit}"
                ),
            )
        }
    }

    /// Too many wrong passwords for this account, from anywhere, have locked its password sign-in for
    /// `retry_after` more. 429 rather than 401: the password was not looked at, so saying it is wrong would
    /// be untrue, and a right one is refused too (refusing only wrong ones would tell a guesser which guess
    /// was right). Passkey and identity provider sign-in are not affected, which the message says.
    pub fn account_locked(retry_after: std::time::Duration) -> Self {
        let minutes = retry_after.as_secs().div_ceil(60).max(1);
        let unit = if minutes == 1 { "minute" } else { "minutes" };
        Self::too_many(
            "account_locked",
            format!(
                "too many wrong passwords have locked password sign-in for this account; try again in {minutes} {unit}, or sign in another way"
            ),
            retry_after,
        )
    }

    /// The password sent to confirm a change is not right. 403 for the same reason as a wrong current
    /// password.
    pub fn wrong_password() -> Self {
        Self::new(
            StatusCode::FORBIDDEN,
            "password",
            "the password is not right",
        )
    }

    /// As many passkey sign-ins as the limit allows already wait on this site, and nothing was written.
    /// 429 rather than 403: nothing sent was wrong, and `Retry-After` says when every one waiting now has
    /// expired.
    pub fn too_many_passkey_sign_ins(retry_after: u64) -> Self {
        Self {
            retry_after: Some(retry_after),
            ..Self::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_passkey_sign_ins",
                "too many passkey sign-ins are waiting here; try again in a few minutes",
            )
        }
    }

    /// The address this sign-in came from has sent too many wrong passwords in its current window, and
    /// nothing sent is checked until `retry_after` has passed. 429 rather than 401: the password was not
    /// looked at, so saying it is wrong would be untrue, and a right one is refused too until the window
    /// ends (refusing only wrong ones would tell a guesser which guess was right).
    pub fn too_many_sign_ins(retry_after: std::time::Duration) -> Self {
        let minutes = retry_after.as_secs().div_ceil(60).max(1);
        let unit = if minutes == 1 { "minute" } else { "minutes" };
        Self::too_many(
            "too_many_sign_ins",
            format!(
                "too many wrong passwords have been sent from this address; try again in {minutes} {unit}"
            ),
            retry_after,
        )
    }

    /// 429 with `Retry-After`, rounded up to whole seconds so a client that waits that long is let in.
    pub fn too_many(
        code: &'static str,
        message: impl Into<String>,
        retry_after: std::time::Duration,
    ) -> Self {
        let seconds = retry_after
            .as_secs()
            .saturating_add(u64::from(retry_after.subsec_nanos() > 0))
            .max(1);
        Self {
            retry_after: Some(seconds),
            ..Self::new(StatusCode::TOO_MANY_REQUESTS, code, message)
        }
    }

    /// The request is not acceptable as sent.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", message)
    }

    pub fn status(&self) -> StatusCode {
        self.status
    }

    /// The code the answer carries, which is what a client keys its handling on.
    pub fn code(&self) -> &'static str {
        self.code
    }
}

impl From<Error> for ApiError {
    fn from(error: Error) -> Self {
        match error {
            Error::NotFound(what) => Self::new(
                StatusCode::NOT_FOUND,
                "not_found",
                format!("{what} not found"),
            ),
            Error::Conflict(message) => Self::new(StatusCode::CONFLICT, "conflict", message),
            Error::Invalid(message) => Self::invalid(message),
            // 422 with every reason, each by a machine code and the block, so a console can mark them all.
            Error::TemplateRefused(refusals) => {
                let message = format!(
                    "this flow cannot be the default flow template: {}",
                    siphon_pbx_core::default_flow_template::summary(&refusals)
                );
                Self {
                    reasons: refusals
                        .into_iter()
                        .map(|refusal| Reason {
                            code: refusal.code,
                            message: refusal.message,
                            node: refusal.node.map(|node| node.to_string()),
                        })
                        .collect(),
                    ..Self::new(
                        StatusCode::UNPROCESSABLE_ENTITY,
                        "template_refused",
                        message,
                    )
                }
            }
            // 400 rather than the 422 of a refused setting elsewhere, with the setting named and what it
            // takes beside the message, so a console can put the refusal on the row it is about.
            Error::AudioSetting(refusal) => Self {
                field: Some(Box::new(Field {
                    field: refusal.field.clone(),
                    allowed: refusal.allowed.clone(),
                })),
                ..Self::new(
                    StatusCode::BAD_REQUEST,
                    "invalid_audio_setting",
                    refusal.to_string(),
                )
            },
            Error::Database(error) => {
                tracing::error!(%error, "database error");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "database",
                    "the database could not complete the request",
                )
            }
            Error::Corrupt { what, reason } => {
                tracing::error!(what, reason, "stored data could not be read");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "corrupt",
                    format!("stored {what} could not be read"),
                )
            }
            Error::Random => {
                tracing::error!("the system random number generator failed");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "the server could not complete the request",
                )
            }
            // The same refusal, and the same code, as every other secret an operator acting as the
            // organisation is kept from: the console shows it the same way.
            Error::HoldsASecret(_) => Refused::ASecret.into(),
            Error::DisclosureInAView => Refused::Disclosure.into(),
            // The token's scope, not the organisation: the same answer and code as a route the token has no
            // scope for, so one client branch handles both.
            error @ Error::NeedsSecretScope(_) => {
                Self::new(StatusCode::FORBIDDEN, "missing_scope", error.to_string())
            }
            // The operator's decision, not the request's: its own code, so the console can say who decides.
            error @ Error::OrganisationBotsNotAllowed => Self::new(
                StatusCode::CONFLICT,
                "organisation_bots_not_allowed",
                error.to_string(),
            ),
            error @ Error::OrganisationTranslatorsNotAllowed => Self::new(
                StatusCode::CONFLICT,
                "translators_provided_by_deployment",
                error.to_string(),
            ),
            error @ Error::OrganisationEndpointsNotAllowed => Self::new(
                StatusCode::CONFLICT,
                "organisation_endpoints_not_allowed",
                error.to_string(),
            ),
            error @ Error::AnyNumberNotAllowed => Self::new(
                StatusCode::CONFLICT,
                "any_number_not_allowed",
                error.to_string(),
            ),
            // 409, not 403: nothing is wrong with who is asking, only with what the rules would be after.
            error @ Error::WouldRefuseTheRequester(_) => Self::new(
                StatusCode::CONFLICT,
                "access_would_refuse_you",
                error.to_string(),
            ),
            // 409: nothing is wrong with who is asking, only with what the account would be left with.
            error @ Error::SecondFactorRequired(_) => Self::new(
                StatusCode::CONFLICT,
                "second_factor_required",
                error.to_string(),
            ),
            // 429 with Retry-After, the same whatever the password sent was and whether or not the address
            // is an account.
            Error::AccountLocked { retry_after } => Self::account_locked(retry_after),
            error @ Error::EnrolFirst => {
                Self::new(StatusCode::CONFLICT, "enrol_first", error.to_string())
            }
            // How the deployment is set up, not who is asking: its own code, so the console can say the
            // database is what is missing.
            error @ Error::GeoDatabaseMissing(_) => Self::new(
                StatusCode::CONFLICT,
                "geo_database_missing",
                error.to_string(),
            ),
            // The proxy's own answer, said as it gave it: the change was not kept. 502 for a proxy that
            // answered and refused, 503 for one that did not answer, and 500 for a file that could not be
            // written, which is this machine's fault rather than the proxy's.
            Error::Proxy(error) => {
                let (status, code) = match &error {
                    ProxyError::Refused { .. } => (StatusCode::BAD_GATEWAY, "proxy_refused"),
                    ProxyError::Unreachable(_) => {
                        (StatusCode::SERVICE_UNAVAILABLE, "proxy_unreachable")
                    }
                    ProxyError::Directory(_) | ProxyError::Write(_) => {
                        (StatusCode::INTERNAL_SERVER_ERROR, "proxy_not_written")
                    }
                };
                tracing::error!(%error, "a change to the TLS proxy's configuration was not kept");
                Self::new(status, code, error.to_string())
            }
            // Not a stale revision and not a clash of names: the flow has changes nobody published, which
            // is its own code so a provisioning system can tell "wait for the administrator" from "retry".
            error @ Error::DraftPending(_) => {
                Self::new(StatusCode::CONFLICT, "draft_pending", error.to_string())
            }
            // The flow it would have made is there: its id with the refusal, so a retry is recognisable.
            error @ Error::FlowExists { .. } => {
                let flow_id = match &error {
                    Error::FlowExists { id, .. } => Some(id.as_str().to_owned()),
                    _ => None,
                };
                Self {
                    flow_id,
                    ..Self::new(StatusCode::CONFLICT, "flow_exists", error.to_string())
                }
            }
            error @ Error::NoticeUsedByDefaultFlowTemplate => Self::new(
                StatusCode::CONFLICT,
                "notice_used_by_default_flow_template",
                error.to_string(),
            ),
            // How the deployment is set up, not the request.
            error @ Error::NoDeploymentVoiceBot => Self::new(
                StatusCode::CONFLICT,
                "no_deployment_voice_bot",
                error.to_string(),
            ),
            // The flow, not the request or the deployment: the block that names the bot is gone.
            error @ Error::NoVoiceBlock => {
                Self::new(StatusCode::CONFLICT, "no_voice_block", error.to_string())
            }
            // A request that cannot be taken as it stands: the notice has to be uploaded before the setting that
            // plays it is turned on. Its own code, so a console can point at the upload.
            error @ Error::RecordingNoticeMissing => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "recording_notice_missing",
                error.to_string(),
            ),
            // How this siphon-pbx is set up, not who is asking.
            error @ Error::ProxyNotConfigured => Self::new(
                StatusCode::CONFLICT,
                "proxy_not_configured",
                error.to_string(),
            ),
            // How this siphon-pbx is set up, not the request: said as it is, since only whoever runs it
            // can fix it.
            error @ Error::MasterKeyMissing => {
                tracing::error!(%error, "a request needed the master key");
                Self::new(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "master_key",
                    error.to_string(),
                )
            }
        }
    }
}

impl From<MailError> for ApiError {
    /// A message that did not leave. What the server said comes back in the message, since that is what an
    /// administrator fixes their settings from; none of these is 401 or 403, so nobody is signed out.
    fn from(error: MailError) -> Self {
        let message = error.to_string();
        match error {
            MailError::NotConfigured => {
                Self::new(StatusCode::CONFLICT, "mail_not_configured", message)
            }
            MailError::Message(_) => Self::invalid(message),
            MailError::Delivery { .. } => {
                Self::new(StatusCode::BAD_GATEWAY, "mail_delivery_failed", message)
            }
            MailError::TimedOut { .. } => {
                Self::new(StatusCode::GATEWAY_TIMEOUT, "mail_timed_out", message)
            }
            MailError::Store(error) => error.into(),
        }
    }
}

impl From<CopilotError> for ApiError {
    /// A drafting that produced nothing. Each variant carries the provider's own words where there are
    /// any, because that is what an administrator fixes their settings from; none is 401 or 403, so
    /// nobody is signed out of the editor by a model being unreachable.
    ///
    /// The codes are distinct on purpose: the console says "nothing is set up for this" very differently
    /// from "the provider refused" and from "it answered three times and never gave us a flow", and the
    /// last of those is the one where the right next step is to reword the description.
    fn from(error: CopilotError) -> Self {
        let message = error.to_string();
        match error {
            CopilotError::Brief(_) => Self::invalid(message),
            CopilotError::NotConfigured { .. } => {
                Self::new(StatusCode::CONFLICT, "copilot_not_configured", message)
            }
            CopilotError::Unreachable { .. } => {
                Self::new(StatusCode::BAD_GATEWAY, "copilot_unreachable", message)
            }
            CopilotError::Refused { .. } | CopilotError::NotAnAnswer { .. } => {
                Self::new(StatusCode::BAD_GATEWAY, "copilot_refused", message)
            }
            // Not a gateway fault: the provider answered every time, and what it said was not a flow.
            // 422, so the console puts the administrator back in the description box rather than
            // suggesting the endpoint is broken.
            CopilotError::NeverADocument { .. } => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "copilot_no_draft",
                message,
            ),
        }
    }
}

impl From<PasskeyRefusal> for ApiError {
    /// A passkey answer that is not a credential at all is 422. Any other refusal is 403 rather than
    /// 401, like a wrong code, since the UI signs out on a 401: a ceremony that expired or was already
    /// answered as `passkey_expired`, so the page starts one again, and everything else as `passkey`.
    fn from(refusal: PasskeyRefusal) -> Self {
        let message = refusal.to_string();
        match refusal {
            PasskeyRefusal::Malformed(_) => Self::invalid(message),
            PasskeyRefusal::CeremonyNotFound => {
                Self::new(StatusCode::FORBIDDEN, "passkey_expired", message)
            }
            PasskeyRefusal::Verification(_)
            | PasskeyRefusal::UnknownCredential
            | PasskeyRefusal::WrongUser
            | PasskeyRefusal::PossibleClone => Self::new(StatusCode::FORBIDDEN, "passkey", message),
        }
    }
}

impl From<JsonRejection> for ApiError {
    fn from(rejection: JsonRejection) -> Self {
        Self::new(rejection.status(), "bad_request", rejection.body_text())
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Body {
            error: Detail {
                code: self.code,
                message: &self.message,
                field: self.field.as_ref().map(|field| field.field.as_str()),
                allowed: self.field.as_ref().map(|field| field.allowed.as_str()),
                flow_id: self.flow_id.as_deref(),
                reasons: &self.reasons,
            },
        };
        let mut response = (self.status, Json(body)).into_response();
        if let Some(seconds) = self.retry_after {
            response
                .headers_mut()
                .insert(RETRY_AFTER, HeaderValue::from(seconds));
        }
        response
    }
}

/// A handler result.
pub type ApiResult<T> = Result<T, ApiError>;

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::default_flow_template::{DefaultFlowTemplate, Refusal, RefusalCode};
    use siphon_pbx_core::flows::{Claimed, ClaimedBy};
    use siphon_pbx_core::new_organisation_flow::Replaced;
    use siphon_pbx_core::{FlowId, TenantId};
    use siphon_pbx_flow::ids::NodeId;

    /// What a route answers with for an error, as the client reads it.
    async fn answer(error: Error) -> serde_json::Value {
        let response = ApiError::from(error).into_response();
        let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .expect("body");
        serde_json::from_slice(&bytes).expect("json")
    }

    /// The JSON the default-flow template routes emit, pinned to
    /// `web/src/api/default-flow-template.fixture.json`: the console's tests read that same file, so its types
    /// are held to what these serialisers write. Regenerate with SIPHON_PBX_WRITE_FIXTURES=1.
    #[tokio::test]
    async fn the_json_the_console_reads_is_pinned_to_a_fixture_the_server_wrote() {
        let source = TenantId::new("00000000-0000-4000-8000-000000000001");
        let flow = FlowId::new("00000000-0000-4000-8000-000000000002");
        let digest = "3f2a9c1e5b7d8046a1c2e3f405162738495a6b7c8d9e0f1a2b3c4d5e6f708192";
        let document = serde_json::from_str(
            &include_str!("../../siphon-pbx-core/tests/fixtures/default_flow_template.json")
                .replace(
                    "DEPLOYMENT_ENDPOINT",
                    "00000000-0000-4000-8000-0000000000e1",
                ),
        )
        .expect("the template fixture is a flow");
        let template = DefaultFlowTemplate {
            source_organisation_id: source,
            source_flow_id: flow.clone(),
            source_version: 3,
            sha256: digest.to_owned(),
            version: format!("template/{digest}"),
            set_at: "2026-11-25T21:00:00Z".parse().expect("timestamp"),
            set_by: "Example Operator".to_owned(),
            document,
        };
        let refused = answer(Error::TemplateRefused(vec![
            Refusal {
                code: RefusalCode::BotNamed,
                message: "the voice block \u{201c}bot\u{201d} names a bot: a template's bot blocks name no bot, so each organisation reaches the operator's bot".to_owned(),
                node: Some(NodeId::from("bot")),
            },
            Refusal {
                code: RefusalCode::NamesOrganisation,
                message: "the voice bot's instructions (block \u{201c}bot\u{201d}) name Source Office; write {organisation} instead so each organisation's bot names its own".to_owned(),
                node: Some(NodeId::from("bot")),
            },
            Refusal {
                code: RefusalCode::SeveralEntries,
                message: "the flow has 2 entry blocks, a template has one".to_owned(),
                node: None,
            },
        ]))
        .await;
        let served = serde_json::json!({
            "template": template,
            "refused": refused,
            "no_bot": answer(Error::NoDeploymentVoiceBot).await,
            "no_template": answer(Error::Conflict(
                "this deployment has no default flow template: make an organisation's flow the template first".to_owned()
            )).await,
            "replaced": Replaced {
                flow: flow.clone(),
                created: false,
                previous_version: Some(2),
                published_version: 3,
                version: format!("template/{digest}"),
            },
            "replaced_created": Replaced {
                flow: flow.clone(),
                created: true,
                previous_version: None,
                published_version: 1,
                version: format!("template/{digest}"),
            },
            "claims": Claimed {
                numbers: Vec::new(),
                ranges: Vec::new(),
                catch_all: Some(ClaimedBy {
                    flow_id: flow,
                    flow_name: "Every call to the voice bot".to_owned(),
                }),
            },
        });
        let expected = format!("{}\n", serde_json::to_string_pretty(&served).expect("json"));
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../web/src/api/default-flow-template.fixture.json");
        if std::env::var_os("SIPHON_PBX_WRITE_FIXTURES").is_some() {
            std::fs::write(&path, &expected).expect("write fixture");
        }
        let actual = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            actual == expected,
            "web/src/api/default-flow-template.fixture.json is stale; regenerate it with SIPHON_PBX_WRITE_FIXTURES=1\n{expected}"
        );
    }
}
