//! Time-limited TURN credentials for siphon-rtp's built-in TURN server (the coturn `use-auth-secret`
//! REST profile): the username is `<unix expiry>:<tag>` and the credential is the standard base64 of
//! the HMAC-SHA-1 of that username under the shared secret.
//!
//! siphon-rtp holds no per-user state: it recomputes the HMAC and checks the expiry, so a credential
//! minted here is good anywhere the secret is, for as long as its expiry says. The secret is read from
//! the same file siphon-rtp reads (`--turn-secret-file`, created by `init-secrets`) with the same rule:
//! all surrounding whitespace is trimmed and an empty file is refused, so both sides key the HMAC with
//! the same bytes.

use std::path::Path;

use ring::hmac;
use serde::Serialize;

use crate::base64_standard;

/// How long a credential is good for when nothing says otherwise.
pub const DEFAULT_CREDENTIAL_TTL_SECS: u64 = 3600;
/// The shortest credential lifetime accepted: a call needs the allocation for its whole length, and a
/// browser refreshes before expiry.
pub const MIN_CREDENTIAL_TTL_SECS: u64 = 60;
/// The longest credential lifetime accepted: a leaked credential is a free relay until it expires.
pub const MAX_CREDENTIAL_TTL_SECS: u64 = 86_400;

/// Why a TURN setting was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TurnError {
    #[error("the TURN secret is empty")]
    EmptySecret,
    #[error("cannot read the TURN secret file {path}: {reason}")]
    Unreadable { path: String, reason: String },
    #[error("TURN URI {uri:?}: {reason}")]
    Uri { uri: String, reason: String },
    #[error(
        "the TURN credential lifetime {seconds} is outside {MIN_CREDENTIAL_TTL_SECS} to {MAX_CREDENTIAL_TTL_SECS} seconds"
    )]
    Lifetime { seconds: u64 },
}

/// The shared secret credentials are an HMAC under.
///
/// Deliberately has no `Display` and no `Serialize`, and its `Debug` says nothing of the bytes, so the
/// secret cannot reach a log line, an error body or a JSON document by being formatted.
#[derive(Clone, PartialEq, Eq)]
pub struct TurnSecret(Vec<u8>);

impl TurnSecret {
    /// The secret `text` holds, as siphon-rtp reads it: all surrounding whitespace trimmed, and nothing
    /// left an error.
    pub fn new(text: &str) -> Result<Self, TurnError> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return Err(TurnError::EmptySecret);
        }
        Ok(Self(trimmed.as_bytes().to_vec()))
    }

    /// The secret in the file at `path`.
    pub fn from_file(path: &Path) -> Result<Self, TurnError> {
        let text = std::fs::read_to_string(path).map_err(|error| TurnError::Unreadable {
            path: path.display().to_string(),
            reason: error.to_string(),
        })?;
        Self::new(&text).map_err(|error| match error {
            TurnError::EmptySecret => TurnError::Unreadable {
                path: path.display().to_string(),
                reason: "the file is empty".to_owned(),
            },
            other => other,
        })
    }
}

impl std::fmt::Debug for TurnSecret {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("TurnSecret(<redacted>)")
    }
}

/// A username and credential pair for one client, and when it stops working.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TurnCredential {
    pub username: String,
    pub credential: String,
    /// The Unix time the credential expires at: the number in the username.
    pub expires_at: u64,
}

/// The credential for `tag` that is good from `now` for `lifetime_seconds`.
///
/// `tag` is what the TURN server sees after the colon and nothing else: it identifies the holder in
/// siphon-rtp's logs and must not hold a colon-sensitive meaning of its own.
pub fn mint(
    secret: &TurnSecret,
    tag: &str,
    now: jiff::Timestamp,
    lifetime_seconds: u64,
) -> TurnCredential {
    let now_seconds = u64::try_from(now.as_second()).unwrap_or(0);
    let expires_at = now_seconds.saturating_add(lifetime_seconds);
    credential_for(secret, expires_at, tag)
}

/// The credential for an expiry written out, which is how a test builds an expired one.
pub fn credential_for(secret: &TurnSecret, expires_at: u64, tag: &str) -> TurnCredential {
    let username = format!("{expires_at}:{tag}");
    let key = hmac::Key::new(hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY, &secret.0);
    let credential = base64_standard::encode(hmac::sign(&key, username.as_bytes()).as_ref());
    TurnCredential {
        username,
        credential,
        expires_at,
    }
}

/// One entry of the `iceServers` list a browser is given.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: String,
    pub credential: String,
}

/// The URI a node with `SIPHON_PBX_TURN_TLS` registers for `turns:` on organisation hosts. It names no host, because
/// the host is the organisation's own and is only known per request: each answer replaces `%HOST%` with the host
/// the browser opened its WebSocket on and `%PORT%` with the port that address uses (443).
pub const ORGANISATION_HOST_URI: &str = "turns:%HOST%:%PORT%?transport=tcp";

/// `uri` with the organisation-host placeholder filled in for `host` and `port`; any other URI as it is.
pub fn for_host(uri: &str, host: &str, port: u16) -> String {
    if uri == ORGANISATION_HOST_URI {
        format!("turns:{host}:{port}?transport=tcp")
    } else {
        uri.to_owned()
    }
}

/// Refuse a URI that is not `stun:`, `turn:` or `turns:` followed by a host, an optional port and an
/// optional `?transport=udp` or `?transport=tcp` (RFC 7064, RFC 7065).
pub fn check_uri(uri: &str) -> Result<(), TurnError> {
    if uri == ORGANISATION_HOST_URI {
        return Ok(());
    }
    let refuse = |reason: &str| TurnError::Uri {
        uri: uri.to_owned(),
        reason: reason.to_owned(),
    };
    let rest = ["stun:", "turn:", "turns:"]
        .iter()
        .find_map(|scheme| uri.strip_prefix(scheme))
        .ok_or_else(|| refuse("the scheme must be stun:, turn: or turns:"))?;
    let (authority, query) = match rest.split_once('?') {
        Some((authority, query)) => (authority, Some(query)),
        None => (rest, None),
    };
    if let Some(query) = query
        && !matches!(query, "transport=udp" | "transport=tcp")
    {
        return Err(refuse("the only query is ?transport=udp or ?transport=tcp"));
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(bracketed) => {
            let (host, after) = bracketed
                .split_once(']')
                .ok_or_else(|| refuse("an unclosed IPv6 bracket"))?;
            if host.parse::<std::net::Ipv6Addr>().is_err() {
                return Err(refuse("not an IPv6 address"));
            }
            match after {
                "" => (host, None),
                other => (
                    host,
                    Some(
                        other
                            .strip_prefix(':')
                            .ok_or_else(|| refuse("text after the IPv6 address"))?,
                    ),
                ),
            }
        }
        None => match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    if host.is_empty() {
        return Err(refuse("no host"));
    }
    if !host
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b':'))
    {
        return Err(refuse("the host holds a character a host cannot"));
    }
    if let Some(port) = port
        && !port.parse::<u16>().is_ok_and(|port| port != 0)
    {
        return Err(refuse("the port is not 1 to 65535"));
    }
    Ok(())
}

/// What this deployment hands out TURN credentials with: the secret, the URIs this node's relay is
/// reached at, and how long a credential lasts.
#[derive(Debug, Clone)]
pub struct TurnSettings {
    secret: TurnSecret,
    uris: Vec<String>,
    credential_ttl_secs: u64,
}

impl TurnSettings {
    /// Settings from a secret, URIs and a lifetime, each checked. No URIs is refused: a secret that
    /// names nowhere to use it is a half-applied configuration.
    pub fn new(
        secret: TurnSecret,
        uris: Vec<String>,
        credential_ttl_secs: u64,
    ) -> Result<Self, TurnError> {
        if uris.is_empty() {
            return Err(TurnError::Uri {
                uri: String::new(),
                reason: "no URI is given".to_owned(),
            });
        }
        for uri in &uris {
            check_uri(uri)?;
        }
        if !(MIN_CREDENTIAL_TTL_SECS..=MAX_CREDENTIAL_TTL_SECS).contains(&credential_ttl_secs) {
            return Err(TurnError::Lifetime {
                seconds: credential_ttl_secs,
            });
        }
        Ok(Self {
            secret,
            uris,
            credential_ttl_secs,
        })
    }

    /// The URIs this node's relay is reached at.
    pub fn uris(&self) -> &[String] {
        &self.uris
    }

    /// How long a credential lasts, in seconds.
    pub fn credential_ttl_secs(&self) -> u64 {
        self.credential_ttl_secs
    }

    /// A credential for `tag`, good from `now`.
    pub fn mint(&self, tag: &str, now: jiff::Timestamp) -> TurnCredential {
        mint(&self.secret, tag, now, self.credential_ttl_secs)
    }

    /// The `iceServers` entries for `node_uris`, one per distinct list, all under one credential minted
    /// for `tag` at `now`. A list that repeats, as it does when every node of a deployment is reached at
    /// the same address, is given once.
    pub fn ice_servers(
        &self,
        node_uris: &[Vec<String>],
        tag: &str,
        now: jiff::Timestamp,
        organisation_host: (&str, u16),
    ) -> Vec<IceServer> {
        let credential = self.mint(tag, now);
        let mut seen: Vec<Vec<String>> = Vec::new();
        for uris in node_uris {
            let mut sorted: Vec<String> = uris
                .iter()
                .map(|uri| for_host(uri, organisation_host.0, organisation_host.1))
                .collect();
            sorted.sort();
            if sorted.is_empty() || seen.contains(&sorted) {
                continue;
            }
            seen.push(sorted);
        }
        seen.into_iter()
            .map(|urls| IceServer {
                urls,
                username: credential.username.clone(),
                credential: credential.credential.clone(),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> jiff::Timestamp {
        jiff::Timestamp::from_second(seconds).expect("a timestamp")
    }

    fn secret(text: &str) -> TurnSecret {
        TurnSecret::new(text).expect("a secret")
    }

    #[test]
    fn siphon_rtps_own_verifier_vector_gives_the_same_credential() {
        // siphon-rtp's credentials.rs (`rest_credentials_authenticate_and_reject_forgery`) builds the
        // password for secret "static-auth-secret" and username "2000000000:webrtc" and requires its
        // verifier to accept it. The expected value below is that HMAC computed outside this code:
        //
        //   printf '2000000000:webrtc' | openssl dgst -sha1 -hmac 'static-auth-secret' -binary | base64
        //   r99F3VpopmtgjRTfn5jGRSPp0Es=
        let minted = credential_for(&secret("static-auth-secret"), 2_000_000_000, "webrtc");
        assert_eq!(minted.username, "2000000000:webrtc");
        assert_eq!(minted.credential, "r99F3VpopmtgjRTfn5jGRSPp0Es=");
    }

    #[test]
    fn a_member_tagged_credential_matches_openssl_too() {
        //   printf '2000000000:m-0190a7c2' | openssl dgst -sha1 -hmac 'static-auth-secret' -binary | base64
        //   Ybyk9rJLZTfTKfuNHE5IorMBsa4=
        let minted = credential_for(&secret("static-auth-secret"), 2_000_000_000, "m-0190a7c2");
        assert_eq!(minted.credential, "Ybyk9rJLZTfTKfuNHE5IorMBsa4=");
    }

    #[test]
    fn the_expiry_is_the_injected_time_plus_the_lifetime() {
        let minted = mint(&secret("static-auth-secret"), "m-1", at(1_000_000), 3600);
        assert_eq!(minted.expires_at, 1_003_600);
        assert_eq!(minted.username, "1003600:m-1");
        // The same instant and secret always give the same credential.
        assert_eq!(
            minted,
            mint(&secret("static-auth-secret"), "m-1", at(1_000_000), 3600)
        );
        // A different instant gives a different one.
        assert_ne!(
            minted.credential,
            mint(&secret("static-auth-secret"), "m-1", at(1_000_001), 3600).credential
        );
    }

    #[test]
    fn the_secret_is_trimmed_the_way_siphon_rtp_trims_its_file() {
        // siphon-rtp: `contents.trim()`, and an empty result is refused.
        assert_eq!(secret("abc\n"), secret("abc"));
        assert_eq!(secret("  abc \r\n"), secret("abc"));
        assert_ne!(secret("abc"), secret("abd"));
        assert_eq!(TurnSecret::new(" \n\t"), Err(TurnError::EmptySecret));
        assert_eq!(TurnSecret::new(""), Err(TurnError::EmptySecret));
    }

    #[test]
    fn a_file_with_a_trailing_newline_gives_the_same_credential_as_the_bare_secret() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-turn-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("directory");
        let path = directory.join("turn_secret");
        std::fs::write(&path, "static-auth-secret\n").expect("write");
        let from_file = TurnSecret::from_file(&path).expect("read");
        assert_eq!(
            credential_for(&from_file, 2_000_000_000, "webrtc").credential,
            "r99F3VpopmtgjRTfn5jGRSPp0Es="
        );
        std::fs::write(&path, "\n").expect("write");
        assert!(matches!(
            TurnSecret::from_file(&path),
            Err(TurnError::Unreadable { .. })
        ));
        assert!(matches!(
            TurnSecret::from_file(&directory.join("absent")),
            Err(TurnError::Unreadable { .. })
        ));
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn the_secret_never_shows_in_debug_output() {
        let secret = secret("do-not-print-this-secret");
        assert_eq!(format!("{secret:?}"), "TurnSecret(<redacted>)");
        let settings = TurnSettings::new(
            secret,
            vec!["turn:192.0.2.10:3478".to_owned()],
            DEFAULT_CREDENTIAL_TTL_SECS,
        )
        .expect("settings");
        for text in [format!("{settings:?}"), format!("{settings:#?}")] {
            assert!(!text.contains("do-not-print"), "{text}");
            assert!(text.contains("<redacted>"), "{text}");
        }
    }

    #[test]
    fn uris_are_stun_turn_or_turns_with_an_optional_transport() {
        for good in [
            "stun:192.0.2.10",
            "stun:192.0.2.10:3478",
            "turn:192.0.2.10:3478",
            "turn:turn.example.com:3478?transport=udp",
            "turn:turn.example.com?transport=tcp",
            "turns:turn.example.com:443?transport=tcp",
            "turns:turn.example.com:5349",
            "turn:[2001:db8::1]:3478",
            "turn:[2001:db8::1]",
        ] {
            assert_eq!(check_uri(good), Ok(()), "{good}");
        }
        for bad in [
            "",
            "turn:",
            "http://192.0.2.10",
            "turn://192.0.2.10:3478",
            "turn:192.0.2.10:0",
            "turn:192.0.2.10:70000",
            "turn:192.0.2.10:abc",
            "turn:192.0.2.10:3478?transport=sctp",
            "turn:192.0.2.10:3478?foo=bar",
            "turn:host name",
            "turn:[2001:db8::1",
            "turn:[not-an-address]:3478",
            "TURN:192.0.2.10",
            "turn:user@192.0.2.10",
        ] {
            assert!(check_uri(bad).is_err(), "{bad:?} was accepted");
        }
    }

    #[test]
    fn the_lifetime_is_bounded_and_a_secret_needs_uris() {
        let build = |uris: Vec<&str>, ttl| {
            TurnSettings::new(
                secret("s"),
                uris.into_iter().map(str::to_owned).collect(),
                ttl,
            )
        };
        assert!(build(vec!["turn:192.0.2.10"], 60).is_ok());
        assert!(build(vec!["turn:192.0.2.10"], 86_400).is_ok());
        assert!(matches!(
            build(vec!["turn:192.0.2.10"], 59),
            Err(TurnError::Lifetime { seconds: 59 })
        ));
        assert!(build(vec!["turn:192.0.2.10"], 86_401).is_err());
        assert!(build(vec![], 3600).is_err());
        assert!(build(vec!["bogus"], 3600).is_err());
    }

    #[test]
    fn ice_servers_are_one_entry_per_distinct_node_list_under_one_credential() {
        let settings = TurnSettings::new(
            secret("static-auth-secret"),
            vec!["turn:192.0.2.10:3478".to_owned()],
            3600,
        )
        .expect("settings");
        let a = vec!["turn:192.0.2.10:3478".to_owned()];
        let b = vec![
            "turn:192.0.2.11:3478".to_owned(),
            "turn:192.0.2.11:3478?transport=tcp".to_owned(),
        ];
        let b_reordered = vec![b[1].clone(), b[0].clone()];
        let servers = settings.ice_servers(
            &[a.clone(), b.clone(), a.clone(), b_reordered, Vec::new()],
            "m-user",
            at(1_000),
            ("office.example.com", 443),
        );
        assert_eq!(servers.len(), 2, "{servers:?}");
        assert_eq!(servers[0].urls, a);
        assert_eq!(servers[1].urls, b);
        assert_eq!(servers[0].username, "4600:m-user");
        assert_eq!(servers[0].username, servers[1].username);
        assert_eq!(servers[0].credential, servers[1].credential);
        assert_eq!(
            servers[0].credential,
            credential_for(&secret("static-auth-secret"), 4_600, "m-user").credential
        );
        assert!(
            settings
                .ice_servers(&[], "m-user", at(1_000), ("office.example.com", 443))
                .is_empty()
        );
    }

    #[test]
    fn the_organisation_host_uri_is_filled_in_per_answer_and_nothing_else_is() {
        let settings = TurnSettings::new(
            secret("static-auth-secret"),
            vec![
                "turn:192.0.2.10:3478".to_owned(),
                ORGANISATION_HOST_URI.to_owned(),
            ],
            3600,
        )
        .expect("the placeholder is a URI settings accept");
        let nodes = vec![
            vec![
                "turn:192.0.2.10:3478".to_owned(),
                ORGANISATION_HOST_URI.to_owned(),
            ],
            // A second node serving the same way is the same entry once the host is filled in.
            vec![
                ORGANISATION_HOST_URI.to_owned(),
                "turn:192.0.2.10:3478".to_owned(),
            ],
        ];
        let office = settings.ice_servers(&nodes, "m-user", at(1_000), ("office.example.com", 443));
        assert_eq!(office.len(), 1, "{office:?}");
        assert_eq!(
            office[0].urls,
            [
                "turn:192.0.2.10:3478",
                "turns:office.example.com:443?transport=tcp"
            ]
        );
        // The same nodes answered on another organisation's host, and on a port the public address names.
        let other = settings.ice_servers(&nodes, "m-user", at(1_000), ("other.example.com", 8443));
        assert_eq!(
            other[0].urls,
            [
                "turn:192.0.2.10:3478",
                "turns:other.example.com:8443?transport=tcp"
            ]
        );
        // A look-alike is not the placeholder: it is refused as the malformed URI it is.
        assert!(check_uri("turns:%HOST%:443").is_err());
    }
}
