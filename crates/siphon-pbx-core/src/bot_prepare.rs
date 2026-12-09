//! Telling a voice bot about a call before it is answered, and telling it when the call is not coming.
//!
//! A Prepare bot flow block keeps the caller ringing while the bot gets ready (a CRM lookup, a model
//! session opened). Two signed posts go to the bot's **prepare address**, which is a setting of the bot:
//!
//! **`prepare`**, when the block starts:
//!
//! ```json
//! {"event":"prepare","session":"<token>","call_id":"<SIP Call-ID>",
//!  "context":{..},"brief_url":"https://pbx.example.com/voice/sessions/<token>",
//!  "ready_url":"https://pbx.example.com/voice/sessions/<token>/ready","deadline_secs":10}
//! ```
//!
//! `context` is the call's context at the bot's own `context` level and is left out for a bot set to none.
//! The bot reads the rest of its brief at `brief_url` and, when it is ready, posts to `ready_url` (a Bearer
//! request with the bot's secret, as for a report), optionally naming the instance that is to take the media
//! connection (`{"connect":"wss://.."}`).
//!
//! **`cancelled`**, when the call will not be handed over: it hung up, the wait ran out, or a different bot
//! took it. One try, no retry: the bot's own deadline is the backstop.
//!
//! ```json
//! {"event":"cancelled","session":"<token>","call_id":"<SIP Call-ID>"}
//! ```
//!
//! **Signed exactly as a recording delivery is** ([`crate::recording_delivery::sign`]): the request carries
//! `X-Siphon-Timestamp` (Unix seconds) and `X-Siphon-Signature`, the lowercase hex of
//! `HMAC-SHA256(secret, timestamp + "." + body)` over the raw body bytes. The bot's secret itself is never
//! sent, and a bot with no secret is posted to only where the post cannot leave the machine's own network
//! ([`crate::voice_bots::check_prepare_url`]).
//!
//! **The address is checked again immediately before every send**, not only when it was saved: the secret
//! may have been removed since, and an unsigned post of a call's brief to a public name is exactly what the
//! save refuses.

use std::time::Duration;

use serde::Serialize;

use crate::call_context::CallContext;
use crate::https::{self, HttpError, Limits, Request};
use crate::recording_delivery;
use crate::voice_bots::{self, PrepareSettings, PrivateNetworks};

/// How long a post to a bot may take in all. The caller is ringing while it runs, and a bot that takes
/// longer than this to acknowledge a call it was told about is one the flow should leave by `unavailable`.
pub const DEADLINE: Duration = Duration::from_secs(3);

/// The most of a bot's answer that is read. It is never shown: only the status says anything.
const MAX_RESPONSE_BYTES: usize = 4 * 1024;

/// Why a post to a bot did not go, or was not accepted.
#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// The bot has no prepare address.
    #[error(
        "the voice bot has no prepare address, so it cannot be told about the call before it is answered"
    )]
    NoPrepareUrl,
    /// The stored address no longer passes the rule it was saved under.
    #[error("the voice bot's prepare address is not acceptable now: {0}")]
    NotAcceptable(String),
    /// The request could not be built, sent or answered.
    #[error("{0}")]
    Http(#[from] HttpError),
    /// The bot answered with a status that is not a success.
    #[error("the voice bot's prepare address answered {0}")]
    Status(u16),
}

/// The body of a `prepare` post.
#[derive(Debug, Serialize)]
struct PrepareBody<'a> {
    event: &'static str,
    session: &'a str,
    call_id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<&'a CallContext>,
    brief_url: String,
    ready_url: String,
    deadline_secs: u16,
}

/// The body of a `cancelled` post.
#[derive(Debug, Serialize)]
struct CancelledBody<'a> {
    event: &'static str,
    session: &'a str,
    call_id: &'a str,
}

/// Where a session's brief is read, absolute, under the address bots reach this PBX at.
pub fn brief_url(base_url: &str, session: &str) -> String {
    format!(
        "{}/voice/sessions/{session}",
        base_url.trim_end_matches('/')
    )
}

/// Where a bot says it is ready, absolute.
pub fn ready_url(base_url: &str, session: &str) -> String {
    format!("{}/ready", brief_url(base_url, session))
}

/// The bytes of a `prepare` post.
pub fn prepare_body(
    base_url: &str,
    session: &str,
    call_id: &str,
    context: Option<&CallContext>,
    deadline_secs: u16,
) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&PrepareBody {
        event: "prepare",
        session,
        call_id,
        context,
        brief_url: brief_url(base_url, session),
        ready_url: ready_url(base_url, session),
        deadline_secs,
    })
}

/// The bytes of a `cancelled` post.
pub fn cancelled_body(session: &str, call_id: &str) -> Result<Vec<u8>, serde_json::Error> {
    serde_json::to_vec(&CancelledBody {
        event: "cancelled",
        session,
        call_id,
    })
}

/// Sign `body` and post it to the bot's prepare address, within [`DEADLINE`].
///
/// Succeeds only on a 2xx. Redirects are never followed and the answer is capped (both are
/// [`crate::https`]'s rule), and a bot's answer text is not put in the error: only its status.
pub async fn deliver(
    settings: &PrepareSettings,
    private_networks: &PrivateNetworks,
    body: Vec<u8>,
) -> Result<(), DeliveryError> {
    let Some(stored) = settings.prepare_url.as_deref() else {
        return Err(DeliveryError::NoPrepareUrl);
    };
    let url = voice_bots::check_prepare_url(stored, private_networks, settings.secret.is_some())
        .map_err(|error| DeliveryError::NotAcceptable(error.to_string()))?;
    let timestamp = jiff::Timestamp::now().as_second().to_string();
    let mut request = Request::post(&url, "application/json", body.clone())?
        .header("x-siphon-timestamp", &timestamp)?;
    if let Some(secret) = &settings.secret {
        let signature = recording_delivery::sign(secret.expose(), &timestamp, &body);
        request = request.header("x-siphon-signature", &signature)?;
    }
    let answer = https::send(
        request,
        Limits {
            deadline: DEADLINE,
            max_response_bytes: MAX_RESPONSE_BYTES,
        },
    )
    .await?;
    if answer.is_success() {
        Ok(())
    } else {
        Err(DeliveryError::Status(answer.status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::voice_bots::BotSecret;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// One request as a server read it off the wire.
    #[derive(Debug)]
    struct Received {
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    }

    impl Received {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(name))
                .map(|(_, value)| value.as_str())
        }
    }

    /// A loopback server that answers one request with `status` and hands back what it was sent.
    async fn serve_once(status: u16) -> (String, tokio::task::JoinHandle<Received>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("address");
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("accept");
            let mut raw = Vec::new();
            let mut chunk = [0u8; 1024];
            let (head_end, length) = loop {
                let read = stream.read(&mut chunk).await.expect("read");
                raw.extend_from_slice(&chunk[..read]);
                if let Some(end) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                    let head = String::from_utf8_lossy(&raw[..end]).to_lowercase();
                    let length = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .and_then(|value| value.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    break (end + 4, length);
                }
                assert!(read > 0, "the client closed before sending its headers");
            };
            while raw.len() < head_end + length {
                let read = stream.read(&mut chunk).await.expect("read body");
                assert!(read > 0, "the client closed mid-body");
                raw.extend_from_slice(&chunk[..read]);
            }
            let head = String::from_utf8_lossy(&raw[..head_end]).to_string();
            let headers = head
                .lines()
                .skip(1)
                .filter_map(|line| line.split_once(':'))
                .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
                .collect();
            stream
                .write_all(
                    format!(
                        "HTTP/1.1 {status} X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .expect("answer");
            Received {
                headers,
                body: raw[head_end..head_end + length].to_vec(),
            }
        });
        (format!("http://{address}/prepare"), task)
    }

    fn settings(url: &str, secret: Option<&str>) -> PrepareSettings {
        PrepareSettings {
            hosted: false,
            prepare_url: Some(url.to_owned()),
            instance_domain: None,
            instance_network: crate::voice_bots::InstanceNetwork::default(),
            secret: secret.map(BotSecret::new),
        }
    }

    /// An independent verifier: HMAC-SHA256 straight from the primitive over `timestamp.body`, not through
    /// [`recording_delivery::sign`], so a mistake in `sign` cannot pass its own test.
    fn expected_signature(secret: &str, timestamp: &str, body: &[u8]) -> String {
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, secret.as_bytes());
        let mut message = timestamp.as_bytes().to_vec();
        message.push(b'.');
        message.extend_from_slice(body);
        ring::hmac::sign(&key, &message)
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    #[test]
    fn the_prepare_body_has_the_documented_fields_and_leaves_context_out_for_none() {
        let body = prepare_body(
            "https://pbx.example.com/",
            "tok.node-a",
            "abc@192.0.2.1",
            None,
            10,
        )
        .expect("body");
        let value: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(value["event"], "prepare");
        assert_eq!(value["session"], "tok.node-a");
        assert_eq!(value["call_id"], "abc@192.0.2.1");
        assert_eq!(
            value["brief_url"],
            "https://pbx.example.com/voice/sessions/tok.node-a"
        );
        assert_eq!(
            value["ready_url"],
            "https://pbx.example.com/voice/sessions/tok.node-a/ready"
        );
        assert_eq!(value["deadline_secs"], 10);
        assert!(value.get("context").is_none(), "{value}");
        assert!(value.get("secret").is_none());
    }

    #[test]
    fn the_cancelled_body_names_the_session_and_the_call_and_nothing_else() {
        let body = cancelled_body("tok", "abc@192.0.2.1").expect("body");
        let value: serde_json::Value = serde_json::from_slice(&body).expect("json");
        assert_eq!(
            value,
            serde_json::json!({"event":"cancelled","session":"tok","call_id":"abc@192.0.2.1"})
        );
    }

    #[tokio::test]
    async fn a_post_carries_a_signature_an_independent_hmac_agrees_with_and_never_the_secret() {
        let (url, server) = serve_once(200).await;
        let secret = "a-long-enough-secret";
        let body =
            prepare_body("http://127.0.0.1:8080", "tok", "abc@192.0.2.1", None, 10).expect("body");
        deliver(
            &settings(&url, Some(secret)),
            &PrivateNetworks::none(),
            body.clone(),
        )
        .await
        .expect("delivered");
        let received = server.await.expect("server");
        assert_eq!(received.body, body, "the body arrives as it was signed");
        let timestamp = received.header("x-siphon-timestamp").expect("timestamp");
        assert!(
            timestamp.bytes().all(|byte| byte.is_ascii_digit()),
            "{timestamp}"
        );
        assert_eq!(
            received.header("x-siphon-signature"),
            Some(expected_signature(secret, timestamp, &received.body).as_str())
        );
        // The control: a different secret would have signed differently, so agreement above is not trivial.
        assert_ne!(
            received.header("x-siphon-signature"),
            Some(expected_signature("another-secret-entirely", timestamp, &received.body).as_str())
        );
        assert!(
            !received
                .headers
                .iter()
                .any(|(_, value)| value.contains(secret)),
            "the secret itself was sent: {:?}",
            received.headers
        );
    }

    #[tokio::test]
    async fn a_bot_without_a_secret_is_posted_to_unsigned_on_loopback_only() {
        let (url, server) = serve_once(204).await;
        deliver(
            &settings(&url, None),
            &PrivateNetworks::none(),
            b"{}".to_vec(),
        )
        .await
        .expect("delivered to loopback");
        let received = server.await.expect("server");
        assert!(received.header("x-siphon-signature").is_none());
        assert!(received.header("x-siphon-timestamp").is_some());
        // The same bot at a public address is refused before anything is sent: the re-check, not the save.
        let refused = deliver(
            &settings("https://bot.example.com/prepare", None),
            &PrivateNetworks::none(),
            b"{}".to_vec(),
        )
        .await;
        assert!(
            matches!(refused, Err(DeliveryError::NotAcceptable(_))),
            "{refused:?}"
        );
        // And with a secret the very same address passes the re-check (it then fails to connect, which is
        // the transport and not the rule).
        let signed = deliver(
            &settings("https://bot.invalid/prepare", Some("a-long-enough-secret")),
            &PrivateNetworks::none(),
            b"{}".to_vec(),
        )
        .await;
        assert!(
            !matches!(signed, Err(DeliveryError::NotAcceptable(_))),
            "{signed:?}"
        );
    }

    #[tokio::test]
    async fn a_non_success_answer_is_an_error_naming_the_status_only() {
        let (url, server) = serve_once(500).await;
        let error = deliver(
            &settings(&url, Some("a-long-enough-secret")),
            &PrivateNetworks::none(),
            b"{}".to_vec(),
        )
        .await
        .expect_err("a 500 is not accepted");
        server.await.expect("server");
        assert!(matches!(error, DeliveryError::Status(500)), "{error:?}");
    }

    #[tokio::test]
    async fn a_bot_with_no_prepare_address_cannot_be_told() {
        let mut none = settings("http://127.0.0.1:1/prepare", None);
        none.prepare_url = None;
        let error = deliver(&none, &PrivateNetworks::none(), b"{}".to_vec())
            .await
            .expect_err("nothing to post to");
        assert!(matches!(error, DeliveryError::NoPrepareUrl), "{error:?}");
    }
}
