//! Asking an organisation's endpoint for the audio to play on one call.
//!
//! A remote announcement is audio another system chooses per call: the PBX POSTs what it may say about
//! the call ([`AnnouncementRequest`], the same versioned context a voice bot is given) and plays the audio
//! that comes back, a WAV or an Ogg Opus file. This module is that one request. Whether the bytes are audio
//! the media engine can play, and the conversion to the WAV it plays, is decided by
//! [`crate::announcement_audio::normalise`], which is [`crate::wav::normalise`] for a WAV.
//!
//! The rules, each enforced here rather than left to the caller:
//!
//!   * **https only.** The URL is checked when it is saved ([`check_url`]) and again before every
//!     request. A URL carrying a user name or password is refused: the request is signed, so the address
//!     needs no credential, and one would be shown in the console.
//!   * **Signed.** Every request carries `X-Siphon-Timestamp` (Unix seconds) and `X-Siphon-Signature`, the
//!     lowercase hex `HMAC-SHA256(secret, timestamp + "." + body)` of the exact bytes sent, which is the
//!     recording upload's scheme ([`crate::recording_delivery::sign`]), so one receiver verifies both. A
//!     request is never sent unsigned.
//!   * **Screened.** Every address the host resolves to is checked against the operator's
//!     [`Destinations`] and the connection goes to the address that was checked, so a URL an
//!     organisation typed cannot reach a service inside the network unless the operator allowed it.
//!   * **No redirects.** A signed POST is not re-sent to wherever an answer points; a 3xx is an
//!     answer that is not audio.
//!   * **A caller is waiting in silence**, so the whole request has [`DEADLINE`], and the body is read
//!     through the prompt ceiling.
//!   * **The URL is never put in an error whole.** Its query string may be a signed URL's secret, so
//!     errors name the host alone; the signing secret is never in one at all.

use std::fmt;
use std::time::Duration;

use hyper::Uri;
use serde::Serialize;

use crate::call_context::CallContext;
use crate::https::{self, Destinations, HttpError, Limits, Request};
use crate::prompts::MAX_PROMPT_BYTES;
use crate::recording_delivery;

/// How long the endpoint has to answer with the whole file. The caller hears silence meanwhile.
pub const DEADLINE: Duration = Duration::from_secs(5);

/// The longest URL accepted. Nothing an endpoint is reached by needs more.
pub const MAX_URL_LENGTH: usize = 2048;

/// What the endpoint is told: the call's identifier, and as much of the call as the endpoint's `context`
/// setting allows.
///
/// The bot brief's own rule for `context`: left out entirely, never sent as `null`, at
/// [`crate::call_context::BotContext::None`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AnnouncementRequest {
    /// The SIP Call-ID, so the endpoint's logs can be lined up with the PBX's.
    pub call_id: String,
    /// The caller's own label for a call placed through the API (`destination.external_ref`), so the endpoint
    /// can tie the audio to the order the call was placed for. Left out for a call that was not placed, and
    /// never the organisation's own `external_ref`, which stays inside `context`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub external_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<CallContext>,
}

/// The secret an endpoint's requests are signed with. Never shown: its `Debug` says nothing of it and it
/// cannot be serialized.
#[derive(Clone, PartialEq, Eq)]
pub struct SigningSecret(String);

impl SigningSecret {
    pub fn new(secret: String) -> Self {
        Self(secret)
    }

    /// The secret itself, for the one signature it is used in.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SigningSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SigningSecret(..)")
    }
}

/// Why no audio came back. No variant carries the URL whole or the signing secret.
#[derive(Debug, thiserror::Error)]
pub enum RemoteAudioError {
    /// The URL is not one audio may be asked for at.
    #[error("{0}")]
    Url(String),
    /// Reaching the endpoint failed: a refused address, TLS, the deadline, a body over the ceiling.
    #[error(transparent)]
    Http(#[from] HttpError),
    /// The endpoint answered something other than 200.
    #[error("{host} answered {status} rather than audio")]
    Status { host: String, status: u16 },
    /// The endpoint answered 200 with nothing in it.
    #[error("{host} answered with no audio")]
    Empty { host: String },
    /// The endpoint has no signing secret, so nothing may be sent to it: an unsigned request is never made.
    #[error(
        "{host} has no signing secret, so it is not asked: rotate a signing secret for the endpoint"
    )]
    Unsigned { host: String },
}

/// Check that `url` is one audio may be asked for at: absolute https with a host, no user name or
/// password, and not over [`MAX_URL_LENGTH`]. Where it points is checked on every request, since a
/// name resolves differently over time.
pub fn check_url(url: &str) -> Result<Uri, RemoteAudioError> {
    let url = url.trim();
    if url.len() > MAX_URL_LENGTH {
        return Err(RemoteAudioError::Url(format!(
            "an endpoint's URL may be at most {MAX_URL_LENGTH} characters"
        )));
    }
    let uri: Uri = url
        .parse()
        .map_err(|_| RemoteAudioError::Url("this is not a URL".to_owned()))?;
    if uri.scheme_str() != Some("https") {
        return Err(RemoteAudioError::Url(
            "audio is asked for over https only: give an https:// address".to_owned(),
        ));
    }
    let authority = uri
        .authority()
        .ok_or_else(|| RemoteAudioError::Url("the URL names no host".to_owned()))?;
    if authority.as_str().contains('@') {
        return Err(RemoteAudioError::Url(
            "a URL with a user name or password in it is refused: the request is signed, so the address needs no credential"
                .to_owned(),
        ));
    }
    if authority.host().is_empty() {
        return Err(RemoteAudioError::Url("the URL names no host".to_owned()));
    }
    Ok(uri)
}

/// POST `request` to `url` as JSON, signed with `signing_secret`, and return the audio the endpoint
/// answered with.
pub async fn request_audio(
    url: &str,
    signing_secret: &SigningSecret,
    request: &AnnouncementRequest,
    destinations: &Destinations,
) -> Result<Vec<u8>, RemoteAudioError> {
    request_audio_within(url, signing_secret, request, destinations, DEADLINE).await
}

async fn request_audio_within(
    url: &str,
    signing_secret: &SigningSecret,
    request: &AnnouncementRequest,
    destinations: &Destinations,
    deadline: Duration,
) -> Result<Vec<u8>, RemoteAudioError> {
    let uri = check_url(url)?;
    let host = uri.host().unwrap_or("").to_owned();
    let body = serde_json::to_vec(request).map_err(|error| {
        RemoteAudioError::Url(format!("the request could not be written: {error}"))
    })?;
    // The signature covers the bytes that are sent, so the body is serialised once and signed as it is.
    let timestamp = jiff::Timestamp::now().as_second().to_string();
    let signature = recording_delivery::sign(signing_secret.expose(), &timestamp, &body);
    let outgoing = Request::post(&uri.to_string(), "application/json", body)?
        .header("accept", "audio/wav, audio/ogg")?
        .header("x-siphon-timestamp", &timestamp)?
        .secret_header("x-siphon-signature", &signature)?
        .screened(destinations);
    let response = https::send(
        outgoing,
        Limits {
            deadline,
            max_response_bytes: MAX_PROMPT_BYTES,
        },
    )
    .await?;
    if response.status != 200 {
        return Err(RemoteAudioError::Status {
            host,
            status: response.status,
        });
    }
    if response.body.is_empty() {
        return Err(RemoteAudioError::Empty { host });
    }
    Ok(response.body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::call_context::OrganisationContext;
    use crate::file_server::{FileServer, Route};

    const SECRET: &str = "sig_do_not_print_me";

    fn secret() -> SigningSecret {
        SigningSecret::new(SECRET.to_owned())
    }

    /// The signature a receiver computes: independent of [`recording_delivery::sign`], straight from the
    /// scheme's definition, so the two cannot share a bug.
    fn independent_signature(secret: &str, timestamp: &str, body: &[u8]) -> String {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
        let mut message = format!("{timestamp}.").into_bytes();
        message.extend_from_slice(body);
        ring::hmac::sign(&key, &message)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn request() -> AnnouncementRequest {
        AnnouncementRequest {
            call_id: "b2b-1@example.invalid".to_owned(),
            external_ref: None,
            context: None,
        }
    }

    #[test]
    fn only_an_https_url_with_a_host_and_no_credentials_is_accepted() {
        assert!(check_url("https://audio.example.com/announce").is_ok());
        assert!(check_url("https://192.0.2.7:8443/announce?sig=abc").is_ok());
        for refused in [
            "http://audio.example.com/announce",
            "ftp://audio.example.com/a.wav",
            "https://user:secret@audio.example.com/announce",
            "https://user@audio.example.com/announce",
            "/announce",
            "not a url",
            "",
        ] {
            let error = check_url(refused).expect_err(refused);
            assert!(
                matches!(error, RemoteAudioError::Url(_)),
                "{refused}: {error}"
            );
            assert!(!error.to_string().contains("secret"), "{error}");
        }
        let long = format!("https://audio.example.com/{}", "a".repeat(MAX_URL_LENGTH));
        assert!(matches!(check_url(&long), Err(RemoteAudioError::Url(_))));
    }

    #[test]
    fn the_request_leaves_out_the_context_entirely_when_there_is_none() {
        assert_eq!(
            serde_json::to_value(request()).expect("json"),
            serde_json::json!({"call_id": "b2b-1@example.invalid"})
        );
    }

    #[test]
    fn a_placed_calls_label_is_named_at_the_top_beside_the_call_id() {
        let placed = AnnouncementRequest {
            external_ref: Some("order-1234".to_owned()),
            ..request()
        };
        assert_eq!(
            serde_json::to_value(placed).expect("json"),
            serde_json::json!({"call_id": "b2b-1@example.invalid", "external_ref": "order-1234"})
        );
    }

    #[test]
    fn the_request_carries_the_context_in_the_bots_versioned_shape() {
        let with_context = AnnouncementRequest {
            context: Some(CallContext {
                version: crate::call_context::CONTEXT_VERSION,
                organisation: OrganisationContext {
                    id: crate::TenantId::new("00000000-0000-4000-8000-000000000001"),
                    external_ref: Some("customer-7".to_owned()),
                    name: "Example".to_owned(),
                    time_zone: "Europe/Amsterdam".to_owned(),
                    locale: None,
                },
                called: None,
                caller: None,
                direction: None,
                trunk: None,
                destinations: Vec::new(),
                any_number: false,
                before: Vec::new(),
            }),
            ..request()
        };
        let json = serde_json::to_value(&with_context).expect("json");
        assert_eq!(json["context"]["version"], 1);
        assert_eq!(
            json["context"]["organisation"]["id"],
            "00000000-0000-4000-8000-000000000001"
        );
        assert_eq!(
            json["context"]["organisation"]["external_ref"],
            "customer-7"
        );
    }

    #[tokio::test]
    async fn the_request_arrives_as_a_signed_json_post_and_the_audio_comes_back() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(b"RIFF-audio".to_vec()));
        let audio = request_audio(
            &server.url("/announce"),
            &secret(),
            &request(),
            &FileServer::destinations(),
        )
        .await
        .expect("the audio");
        assert_eq!(audio, b"RIFF-audio");
        let seen = server.requests();
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "POST");
        assert_eq!(seen[0].header("content-type"), Some("application/json"));
        let body: serde_json::Value = serde_json::from_slice(&seen[0].body).expect("json");
        assert_eq!(
            body,
            serde_json::json!({"call_id": "b2b-1@example.invalid"})
        );
    }

    #[tokio::test]
    async fn the_signature_verifies_over_the_exact_body_sent_and_not_over_another() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(b"RIFF".to_vec()));
        request_audio(
            &server.url("/announce"),
            &secret(),
            &request(),
            &FileServer::destinations(),
        )
        .await
        .expect("the audio");
        let seen = &server.requests()[0];
        let timestamp = seen.header("x-siphon-timestamp").expect("a timestamp");
        let signature = seen.header("x-siphon-signature").expect("a signature");
        // The timestamp is Unix seconds and recent.
        let sent: i64 = timestamp.parse().expect("Unix seconds");
        assert!(
            (jiff::Timestamp::now().as_second() - sent).abs() < 60,
            "{timestamp}"
        );
        assert_eq!(
            signature,
            independent_signature(SECRET, timestamp, &seen.body)
        );
        // Negative controls beside the positive one above: another body, another timestamp or another
        // secret does not verify.
        assert_ne!(
            signature,
            independent_signature(SECRET, timestamp, b"{\"call_id\":\"other\"}")
        );
        assert_ne!(signature, independent_signature(SECRET, "1", &seen.body));
        assert_ne!(
            signature,
            independent_signature("another secret", timestamp, &seen.body)
        );
    }

    #[tokio::test]
    async fn no_authorization_header_is_sent_and_a_request_with_a_context_is_signed_over_it() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(b"RIFF".to_vec()));
        let with_context = AnnouncementRequest {
            context: Some(CallContext {
                version: crate::call_context::CONTEXT_VERSION,
                organisation: OrganisationContext {
                    id: crate::TenantId::new("00000000-0000-4000-8000-000000000001"),
                    external_ref: None,
                    name: "Example".to_owned(),
                    time_zone: "Europe/Amsterdam".to_owned(),
                    locale: None,
                },
                called: None,
                caller: None,
                direction: None,
                trunk: None,
                destinations: Vec::new(),
                any_number: false,
                before: Vec::new(),
            }),
            ..request()
        };
        request_audio(
            &server.url("/announce"),
            &secret(),
            &with_context,
            &FileServer::destinations(),
        )
        .await
        .expect("the audio");
        let seen = &server.requests()[0];
        assert_eq!(seen.header("authorization"), None);
        assert!(seen.body.len() > 40, "the context is in the body");
        assert_eq!(
            seen.header("x-siphon-signature"),
            Some(
                independent_signature(
                    SECRET,
                    seen.header("x-siphon-timestamp").expect("a timestamp"),
                    &seen.body
                )
                .as_str()
            )
        );
    }

    #[tokio::test]
    async fn an_answer_other_than_200_with_audio_is_an_error_naming_the_host_not_the_url() {
        let server = FileServer::start().await;
        server.set("/missing", Route::Status(404));
        server.set("/broken", Route::Status(500));
        server.set("/empty", Route::Status(200));
        for (path, expected) in [
            ("/missing?sig=topsecret", Some(404)),
            ("/broken?sig=topsecret", Some(500)),
            ("/empty?sig=topsecret", None),
        ] {
            let error = request_audio(
                &server.url(path),
                &secret(),
                &request(),
                &FileServer::destinations(),
            )
            .await
            .expect_err(path);
            match expected {
                Some(code) => assert!(
                    matches!(error, RemoteAudioError::Status { status, .. } if status == code),
                    "{path}: {error}"
                ),
                None => assert!(matches!(error, RemoteAudioError::Empty { .. }), "{error}"),
            }
            assert!(!error.to_string().contains("topsecret"), "{error}");
            assert!(error.to_string().contains("127.0.0.1"), "{error}");
        }
    }

    #[tokio::test]
    async fn a_redirect_is_not_followed() {
        let server = FileServer::start().await;
        server.set(
            "/moved",
            Route::Redirect {
                status: 302,
                location: "/announce".to_owned(),
            },
        );
        server.set("/announce", Route::Audio(b"RIFF".to_vec()));
        let error = request_audio(
            &server.url("/moved"),
            &secret(),
            &request(),
            &FileServer::destinations(),
        )
        .await
        .expect_err("a redirect");
        assert!(
            matches!(error, RemoteAudioError::Status { status: 302, .. }),
            "{error}"
        );
        assert!(
            server
                .requests()
                .iter()
                .all(|seen| seen.path != "/announce")
        );
    }

    #[tokio::test]
    async fn an_answer_over_the_ceiling_fails() {
        let server = FileServer::start().await;
        server.set("/huge", Route::Audio(vec![0u8; MAX_PROMPT_BYTES + 1]));
        let error = request_audio(
            &server.url("/huge"),
            &secret(),
            &request(),
            &FileServer::destinations(),
        )
        .await
        .expect_err("over the ceiling");
        assert!(
            matches!(error, RemoteAudioError::Http(HttpError::TooLarge { .. })),
            "{error}"
        );
    }

    #[tokio::test]
    async fn an_endpoint_that_says_nothing_fails_on_the_deadline() {
        let server = FileServer::start().await;
        server.set("/silent", Route::Silent);
        let error = request_audio_within(
            &server.url("/silent"),
            &secret(),
            &request(),
            &FileServer::destinations(),
            Duration::from_millis(300),
        )
        .await
        .expect_err("the deadline");
        assert!(
            matches!(error, RemoteAudioError::Http(HttpError::Timeout { .. })),
            "{error}"
        );
    }

    #[tokio::test]
    async fn the_public_policy_refuses_a_loopback_endpoint_before_anything_is_sent() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Audio(b"RIFF".to_vec()));
        let error = request_audio(
            &server.url("/announce"),
            &secret(),
            &request(),
            &Destinations::public(),
        )
        .await
        .expect_err("loopback under the public policy");
        assert!(
            matches!(error, RemoteAudioError::Http(HttpError::NotPublic { .. })),
            "{error}"
        );
        assert!(server.requests().is_empty());
        // Positive control: the policy that admits it gets the audio from the same endpoint.
        request_audio(
            &server.url("/announce"),
            &secret(),
            &request(),
            &FileServer::destinations(),
        )
        .await
        .expect("the audio under the test policy");
    }

    #[tokio::test]
    async fn an_error_never_carries_the_signing_secret() {
        let server = FileServer::start().await;
        server.set("/announce", Route::Status(401));
        let error = request_audio(
            &server.url("/announce"),
            &secret(),
            &request(),
            &FileServer::destinations(),
        )
        .await
        .expect_err("a refusal");
        assert!(!error.to_string().contains(SECRET), "{error}");
        assert!(!format!("{error:?}").contains(SECRET), "{error:?}");
        assert!(!format!("{:?}", secret()).contains(SECRET));
    }
}
