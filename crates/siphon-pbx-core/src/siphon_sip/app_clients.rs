//! siphon-sip's `app_clients`: the Arnacon app listener, when the deployment is an Arnacon endpoint.
//!
//! siphon-sip terminates the Arnacon app protocol itself (HTTPS `/notify` and a WebRTC data channel) and asks
//! siphon-pbx, over the internal routes, whose signature a request carries, whether an identity may still
//! call, and to wake an app that is not connected (`crate::arnacon_wrapper`). This renders the one listener
//! that does that. It serves plain HTTP on the stack's network: the TLS proxy terminates the app's HTTPS for
//! the Arnacon domain and carries it here (`crate::caddy::NodeSites::arnacon`), and nothing publishes it.
//!
//! **Read from siphon-sip's `app_clients` (upstream P34), which no released siphon-sip has yet.** A siphon-sip
//! that does not know the key refuses to start on a file carrying it, so this is rendered only on a deployment
//! that names an Arnacon domain, and naming one needs a siphon-sip that has P34.

use serde::Serialize;

use super::RenderError;

/// The listener's name in siphon-sip: what its logs, metrics and its requests to siphon-pbx carry.
pub const LISTENER_NAME: &str = "arnacon";

/// How long siphon-sip waits for siphon-pbx's answer to a verify or a recheck before refusing (503).
pub const AUTH_TIMEOUT_MS: u64 = 5_000;
/// How long it waits for the answer to a wake before failing the call (480 Wake Failed). A wake runs the
/// identity's push plan to its end before it answers, and that takes a few chain lookups and the push
/// service's own round trips, so this outlasts `arnacon_notifier::PUSH_DEADLINE`.
pub const WAKE_TIMEOUT_MS: u64 = 15_000;
/// How long a woken app has to answer siphon-sip's offer before the call fails (480 App Not Reached).
pub const WAKE_ANSWER_TIMEOUT_MS: u64 = 30_000;
/// How long an app's data channel is kept with no call on it. While it is up the app counts as present, and a
/// call to it rings over the channel instead of waking it.
pub const IDLE_TIMEOUT_MS: u64 = 300_000;
/// How long a data channel lives at most, however busy, before the app signs a new offer. It bounds how long
/// a session a node could not revoke (one that fell behind pruned changes) outlives its binding, when it
/// places no call that the per-call recheck would refuse.
pub const MAX_SESSION_MS: u64 = 43_200_000;

/// The deployment as an Arnacon endpoint, as siphon-sip has to be told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArnaconListener {
    /// Where the listener binds: an address and a port on the stack's network, never published.
    pub listen: String,
    /// The SIP domain the apps are users in: the Arnacon domain.
    pub domain: String,
    /// siphon-pbx's `/internal/arnacon/auth` and `/internal/arnacon/wake`, over loopback.
    pub auth_url: String,
    pub wake_url: String,
    /// The file holding the shared token siphon-pbx's internal routes take, as siphon-sip reads it.
    pub bearer_token_file: String,
}

#[derive(Serialize)]
pub(super) struct AppClient<'a> {
    name: &'static str,
    listen: &'a str,
    domain: &'a str,
    auth: Webhook<'a>,
    idle_timeout_ms: u64,
    max_session_ms: u64,
    wake: Wake<'a>,
}

#[derive(Serialize)]
struct Webhook<'a> {
    url: &'a str,
    timeout_ms: u64,
    bearer_token_file: &'a str,
}

#[derive(Serialize)]
struct Wake<'a> {
    url: &'a str,
    timeout_ms: u64,
    answer_timeout_ms: u64,
    bearer_token_file: &'a str,
}

/// The `app_clients` list: one listener, or none for a deployment that is no Arnacon endpoint.
///
/// A listen address siphon-sip cannot bind ends it, and a webhook that is not plain HTTP to loopback would
/// make siphon-sip refuse the bearer token (it sends one only over https, or http to a loopback host), so
/// either is refused here instead.
pub(super) fn app_clients(
    listener: Option<&ArnaconListener>,
) -> Result<Vec<AppClient<'_>>, RenderError> {
    let Some(listener) = listener else {
        return Ok(Vec::new());
    };
    if listener.listen.parse::<std::net::SocketAddr>().is_err() {
        return Err(RenderError::ArnaconListen {
            value: listener.listen.clone(),
        });
    }
    for url in [&listener.auth_url, &listener.wake_url] {
        if !is_loopback_http(url) {
            return Err(RenderError::ArnaconWebhook { value: url.clone() });
        }
    }
    Ok(vec![AppClient {
        name: LISTENER_NAME,
        listen: &listener.listen,
        domain: &listener.domain,
        auth: Webhook {
            url: &listener.auth_url,
            timeout_ms: AUTH_TIMEOUT_MS,
            bearer_token_file: &listener.bearer_token_file,
        },
        idle_timeout_ms: IDLE_TIMEOUT_MS,
        max_session_ms: MAX_SESSION_MS,
        wake: Wake {
            url: &listener.wake_url,
            timeout_ms: WAKE_TIMEOUT_MS,
            answer_timeout_ms: WAKE_ANSWER_TIMEOUT_MS,
            bearer_token_file: &listener.bearer_token_file,
        },
    }])
}

/// Whether `url` is `http://` to a loopback address, which is where siphon-pbx's internal routes are.
fn is_loopback_http(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    authority
        .parse::<std::net::SocketAddr>()
        .map(|address| address.ip().is_loopback())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listener() -> ArnaconListener {
        ArnaconListener {
            listen: "0.0.0.0:9443".to_owned(),
            domain: "apps.example.com".to_owned(),
            auth_url: "http://127.0.0.1:8080/internal/arnacon/auth".to_owned(),
            wake_url: "http://127.0.0.1:8080/internal/arnacon/wake".to_owned(),
            bearer_token_file: "/secrets/registration_token".to_owned(),
        }
    }

    #[test]
    fn the_listener_is_rendered_under_the_keys_siphon_sip_reads() {
        // P34's `AppClientConfig` denies unknown fields, so every key is asserted by name.
        let rendered =
            serde_json::to_value(app_clients(Some(&listener())).expect("rendered")).expect("json");
        assert_eq!(
            rendered,
            serde_json::json!([{
                "name": "arnacon",
                "listen": "0.0.0.0:9443",
                "domain": "apps.example.com",
                "auth": {
                    "url": "http://127.0.0.1:8080/internal/arnacon/auth",
                    "timeout_ms": 5000,
                    "bearer_token_file": "/secrets/registration_token"
                },
                "idle_timeout_ms": 300000,
                "max_session_ms": 43200000,
                "wake": {
                    "url": "http://127.0.0.1:8080/internal/arnacon/wake",
                    "timeout_ms": 15000,
                    "answer_timeout_ms": 30000,
                    "bearer_token_file": "/secrets/registration_token"
                }
            }])
        );
        // P34's bounds: idle 10 s to 1 h, session 1 min to 1 day, answer 1 s to 5 min.
        assert!((10_000..=3_600_000).contains(&IDLE_TIMEOUT_MS));
        assert!((60_000..=86_400_000).contains(&MAX_SESSION_MS));
        assert!((1_000..=300_000).contains(&WAKE_ANSWER_TIMEOUT_MS));
        // A wake is answered after its push plan has run, so siphon-sip waits longer than the push may take.
        assert!(u128::from(WAKE_TIMEOUT_MS) > crate::arnacon_notifier::PUSH_DEADLINE.as_millis());
        // No endpoint renders no listener.
        assert!(app_clients(None).expect("nothing").is_empty());
    }

    #[test]
    fn a_listener_siphon_sip_could_not_start_or_would_send_no_token_on_is_refused() {
        let bad_listen = ArnaconListener {
            listen: "apps.example.com:9443".to_owned(),
            ..listener()
        };
        assert!(matches!(
            app_clients(Some(&bad_listen)),
            Err(RenderError::ArnaconListen { .. })
        ));
        for url in [
            "https://127.0.0.1:8080/internal/arnacon/auth",
            "http://192.0.2.10:8080/internal/arnacon/auth",
            "http://localhost:8080/internal/arnacon/auth",
        ] {
            let bad = ArnaconListener {
                auth_url: url.to_owned(),
                ..listener()
            };
            assert!(
                matches!(
                    app_clients(Some(&bad)),
                    Err(RenderError::ArnaconWebhook { .. })
                ),
                "{url}"
            );
        }
        // The control: IPv6 loopback is loopback too.
        let six = ArnaconListener {
            wake_url: "http://[::1]:8080/internal/arnacon/wake".to_owned(),
            ..listener()
        };
        assert!(app_clients(Some(&six)).is_ok());
    }
}
