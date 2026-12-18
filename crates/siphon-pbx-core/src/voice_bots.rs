//! An organisation's voice bots, and the secret each proves itself with.
//!
//! A voice bot is the thing that talks to the caller. It has a name of its own because a flow's voice
//! block says which bot it wants, and an organisation may have several: a receptionist, an out-of-hours
//! assistant, one per language. A bot is reached at an endpoint — the media engine dials its WebSocket and
//! becomes its client, so the bot hears the caller as linear PCM and speaks back the same way without ever
//! touching RTP, a codec or SIP. What is stored here is a bot's name, where to dial it, and how to tell its
//! reports apart from a stranger's — nothing else.
//!
//! **A flow names a bot by [`crate::VoiceBotId`], never by its name**, so renaming one leaves every
//! published flow version pointing at the same bot. The rule for a version published before a flow could
//! name one lives in the flow crate, in `siphon_pbx_flow::directory::choose_voice_bot`, because the
//! validator and the executor both have to give it the same answer.
//!
//! **Deliberately not stored here: anything about recognition, language models or synthesis.** The bot
//! runs all three itself and holds its own credentials for them. Copying an organisation's provider keys
//! through the PBX on every call would multiply the places one can leak and make rotating one
//! meaningless, and it would put the PBX in the business of a chain it does not run. What a bot is
//! handed per call is only what it cannot work out for itself: what the block is for, which options it
//! may report, and which call it is on. So the disclosure an operator is owed is short and exact — the
//! caller's audio and the block's instructions leave the machine for the bot, and where the bot sends
//! them next is the bot's configuration, not the PBX's.
//!
//! Two rules about the credential, enforced rather than advised, and the same two [`crate::ai`]'s
//! providers keep:
//!
//!   * plain `ws://` is only ever allowed to a loopback address written out — the shape of a bot on the
//!     same host. A caller's voice crossing a network in clear is worse than no feature at all, and so
//!     is a URL from which a bot's reply could be forged;
//!   * the secret goes in and never comes back out, sealed under the master key with the table, the
//!     column and **the bot's own row** bound to it, so a sealed value lifted into another bot's row does
//!     not open there either.
//!
//! **The secret never travels in a URL.** It goes from the bot to us, in an `Authorization` header over
//! HTTPS. What does travel in the URL the engine dials is the call's own session token, and that is not
//! a credential: it names one live call, grants nothing beyond it, is minted per call and dies with the
//! call. See [`crate::voice_sessions`].

use std::fmt;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use tokio_postgres::{GenericClient, Row};

use siphon_pbx_flow::model::Reference;

use crate::ai::providers::{BaseUrl, ProviderKind, opened_api_key};
use crate::audit::{self, Actor, SecretAuthority};
use crate::call_context::BotContext;
use crate::config::environment;
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate};
use crate::references::ensure_unused;
use crate::seal::{self, Context, MasterKey, SealError};
use crate::trunks::SourceNetwork;
use crate::voice_bot_audio::{self, AudioSettings};
pub use crate::voice_bot_instance::{
    InstanceNetwork, InstanceRefusal, MAX_INSTANCE_NETWORK, check_instance,
};
use crate::voice_bot_media::BotMedia;
use crate::{AiModelId, AiProviderId, AiVoiceId, TenantId, VoiceBotId, clean_name, is_uuid};

/// The longest endpoint accepted, matching the column.
const MAX_ENDPOINT: usize = 512;
/// The longest prepare URL accepted, matching the column.
const MAX_PREPARE_URL: usize = 512;
/// The longest instance domain accepted, matching the column: a DNS name's own limit.
const MAX_INSTANCE_DOMAIN: usize = 253;
/// The longest identifier of a model the runtime loads itself, matching the column.
const MAX_LOCAL_MODEL: usize = 128;
/// The longest secret accepted, in characters.
const MAX_SECRET_CHARS: usize = 512;
/// The shortest secret accepted. It authenticates every report a bot makes, so a short one is worse
/// than none: none at least fails closed on a deployment that has to keep the endpoint on loopback.
const MIN_SECRET_CHARS: usize = 16;
/// Where the secret is sealed: the table and column, with the organisation as the row.
const SEALED_TABLE: &str = "voice_bots";
const SEALED_COLUMN: &str = "secret";

/// A bot's shared secret as submitted. Never shown: its `Debug` says nothing of it, and it cannot be
/// serialized.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(transparent)]
pub struct BotSecret(String);

impl BotSecret {
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// Whether `presented` is this secret. Compared in constant time, so a wrong guess tells a caller
    /// nothing about how much of it was right.
    pub fn matches(&self, presented: &str) -> bool {
        equal_in_constant_time(&self.0, presented)
    }

    /// The secret itself, for sealing it and nothing else. Crate-private, so nothing outside this crate
    /// can read one back out, and never formatted: `Debug` stays redacted.
    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

/// Whether `presented` equals `stored`, compared in constant time so a wrong guess tells a caller
/// nothing about how much of it was right.
///
/// Shared by the two credentials a voice session accepts — an endpoint bot's own secret and the
/// deployment's voice-runtime token — because a comparison that short-circuits on one of them and not the
/// other would be a difference nobody meant to make.
fn equal_in_constant_time(stored: &str, presented: &str) -> bool {
    let stored = stored.as_bytes();
    let presented = presented.as_bytes();
    stored.len() == presented.len()
        && stored
            .iter()
            .zip(presented)
            .fold(0u8, |difference, (left, right)| difference | (left ^ right))
            == 0
}

impl fmt::Debug for BotSecret {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("BotSecret(..)")
    }
}

/// A WebSocket endpoint as it will be stored: trimmed, without a trailing slash, and checkable.
///
/// Parsed by hand rather than through a URL type, as [`crate::ai::providers::BaseUrl`] is and for the
/// same reasons: the column holds a text form this has to agree with exactly, and the rule about what
/// may carry a caller's voice is about the host, which is the part worth being explicit over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    uri: String,
    host: String,
    secure: bool,
}

impl Endpoint {
    /// Parse an endpoint, or say what is wrong with it.
    pub fn parse(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        let refused = |reason: &str| {
            Error::Invalid(format!(
                "{trimmed:?} is not a bot address: {reason}. Give one such as wss://bot.example.com/stream, or ws://127.0.0.1:9001/stream for a bot on this machine"
            ))
        };
        if trimmed.len() > MAX_ENDPOINT {
            return Err(Error::Invalid(format!(
                "a bot address may have at most {MAX_ENDPOINT} characters"
            )));
        }
        let (secure, rest) = match trimmed.split_once("://") {
            Some(("wss", rest)) => (true, rest),
            Some(("ws", rest)) => (false, rest),
            _ => return Err(refused("it must begin ws:// or wss://")),
        };
        // Trailing slashes go: the call's own parameters are appended with a `?`, and a path ending in
        // two slashes is a different path on some servers.
        let rest = rest.trim_end_matches('/');
        let (authority, path) = rest.split_once('/').map_or((rest, ""), |(authority, _)| {
            (authority, &rest[authority.len()..])
        });
        if authority.is_empty() {
            return Err(refused("it names no host"));
        }
        if authority.contains('@') {
            return Err(refused(
                "it must not carry a user name or a password; the secret is a setting of its own",
            ));
        }
        if rest.contains('?') || rest.contains('#') {
            return Err(refused(
                "it must have no query string and no fragment: the call's own parameters are added to it",
            ));
        }
        // The media engine expands `{call_id}` and three other placeholders in the address it dials,
        // and refuses the whole call rather than passing an unknown one through — so a stray brace here
        // would not be a cosmetic problem, it would be every call to this bot failing to be answered.
        if rest.contains('{') || rest.contains('}') {
            return Err(refused(
                "it must have no braces in it: the media engine reads those as placeholders and refuses an address with one it does not know",
            ));
        }
        if rest.chars().any(char::is_whitespace) || rest.chars().any(char::is_control) {
            return Err(refused("it must have no spaces in it"));
        }
        let host = match authority.strip_prefix('[') {
            Some(inside) => match inside.split_once(']') {
                Some((address, _)) => format!("[{address}]"),
                None => return Err(refused("an IPv6 address must be in brackets")),
            },
            None => authority
                .split_once(':')
                .map_or(authority, |(host, _)| host)
                .to_owned(),
        };
        if host.is_empty() || host == "[]" {
            return Err(refused("it names no host"));
        }
        Ok(Self {
            uri: format!("{}://{authority}{path}", if secure { "wss" } else { "ws" }),
            host,
            secure,
        })
    }

    /// The endpoint as it is stored.
    pub fn as_str(&self) -> &str {
        &self.uri
    }

    /// The host on its own: where a caller's voice goes, said as a fact rather than a setting.
    pub fn host(&self) -> &str {
        &self.host
    }

    /// Whether a caller's audio and a session token may cross this endpoint: over TLS, or to a loopback
    /// address written out. A name is not a loopback address, however it usually resolves.
    pub fn is_protected(&self) -> bool {
        self.secure || is_loopback(&self.host)
    }

    /// The address the media engine dials for one call: this endpoint, the engine's own `{call_id}`
    /// placeholder, and the call's session token.
    ///
    /// `{call_id}` is left for siphon-sip to expand, which it does against the A-leg's SIP Call-ID —
    /// the same identifier every call record, capture and CDR row is keyed on, so the bot and the PBX
    /// join on it with nothing to agree beforehand. The token is substituted here, because only this
    /// process knows it.
    /// `session` is the token of a live session naming this call: a voice session
    /// ([`crate::voice_sessions`]) for a bot, a transcription session ([`crate::transcribers`]) for a
    /// transcriber. Taken as a string rather than as either type, because this builds an address and the
    /// two kinds of session are indistinguishable at that level — a second builder per kind would be two
    /// places for the placeholder and the escaping rule to drift.
    ///
    /// **A bare host keeps a path of `/`.** The stored form drops trailing slashes, so `ws://host:9001/`
    /// is stored as `ws://host:9001`, and appending the query to that gives `ws://host:9001?call=..`, whose
    /// request target the engine sends as `?call=..` rather than `/?call=..`. Some servers answer that 403.
    /// A path the administrator gave is kept as given.
    pub fn for_call(&self, session: &str) -> String {
        let has_path = self
            .uri
            .split_once("://")
            .is_some_and(|(_, rest)| rest.contains('/'));
        let slash = if has_path { "" } else { "/" };
        format!("{}{slash}?call={{call_id}}&session={session}", self.uri)
    }
}

/// Whether `host` is a loopback address written out.
pub(crate) fn is_loopback(host: &str) -> bool {
    written_out_address(host).is_some_and(|address| address.is_loopback())
}

/// `host` as an IP address, when it is one written out (an IPv6 one in its brackets), and `None` for a name.
pub(crate) fn written_out_address(host: &str) -> Option<IpAddr> {
    host.trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<IpAddr>()
        .ok()
}

/// The variable naming the private networks a voice bot may be reached on over plain `ws://`.
pub const PRIVATE_NETWORKS_VARIABLE: &str = environment::VOICE_BOT_PRIVATE_NETWORKS;

/// The ranges an operator may name in [`PRIVATE_NETWORKS_VARIABLE`], and nothing else.
///
/// **Why these four and why not link-local.** Each is a range no one can be routed to from the internet,
/// so a network inside one is a network the operator runs (or rents, privately): RFC 1918's three IPv4
/// ranges, RFC 6598's shared address space (`100.64.0.0/10`, which carrier-grade NAT and several overlay
/// and cloud private networks use), and IPv6 unique local addresses (RFC 4193, `fc00::/7`). Link-local
/// (`169.254.0.0/16`, `fe80::/10`) is refused even though it is not routed either: it is one link, not a
/// subnet a bot is deployed on, its addresses are self-assigned rather than planned, an IPv6 one needs a
/// zone identifier no bot address can carry, and `169.254.169.254` is where cloud machines serve their
/// instance metadata, which is not somewhere a caller's audio should be pointed by a typo. Loopback needs
/// no listing: it is allowed already, written out.
///
/// Anything outside these is refused when the configuration is loaded, so naming a public range by mistake
/// stops the process with a reason rather than quietly letting a caller's voice cross the internet in
/// clear text.
const PRIVATE_RANGES: [(SourceNetwork, &str); 5] = [
    (
        SourceNetwork::written_out(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 0)), 8),
        "RFC 1918",
    ),
    (
        SourceNetwork::written_out(IpAddr::V4(Ipv4Addr::new(172, 16, 0, 0)), 12),
        "RFC 1918",
    ),
    (
        SourceNetwork::written_out(IpAddr::V4(Ipv4Addr::new(192, 168, 0, 0)), 16),
        "RFC 1918",
    ),
    (
        SourceNetwork::written_out(IpAddr::V4(Ipv4Addr::new(100, 64, 0, 0)), 10),
        "RFC 6598",
    ),
    (
        SourceNetwork::written_out(IpAddr::V6(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0)), 7),
        "RFC 4193",
    ),
];

/// The private networks the operator says a voice bot may be reached on over plain `ws://`
/// ([`PRIVATE_NETWORKS_VARIABLE`]). Empty, which is the default, changes nothing: a bot is reached over
/// `wss://`, or over `ws://` to a loopback address written out, exactly as before the setting existed.
///
/// A deployment setting rather than an organisation's, deliberately: which networks are private to this
/// machine is a fact about where the machine runs, which only whoever runs it knows, and an organisation
/// that could widen it could point every one of its callers' voices anywhere in clear text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrivateNetworks(Vec<SourceNetwork>);

impl PrivateNetworks {
    /// None listed: today's rule exactly.
    pub fn none() -> Self {
        Self::default()
    }

    /// Each entry as a network, or why one is refused. A network must lie wholly inside one of the
    /// private ranges (RFC 1918, RFC 6598 and RFC 4193; not link-local); a prefix of zero cannot, so it is refused
    /// too, with the deployment-network parser's own reason.
    pub fn parse<S: AsRef<str>>(entries: &[S]) -> Result<Self> {
        let mut networks = Vec::with_capacity(entries.len());
        for entry in entries {
            let entry = entry.as_ref().trim();
            if entry.is_empty() {
                continue;
            }
            let network = SourceNetwork::parse_deployment_network(entry)?;
            if !PRIVATE_RANGES
                .iter()
                .any(|(range, _)| network.lies_within(range))
            {
                return Err(Error::Invalid(format!(
                    "{network} is not a private network: a voice bot reached over plain ws:// carries every caller's voice and the bot's secret in clear text, so only a network inside 10.0.0.0/8, 172.16.0.0/12 or 192.168.0.0/16 (RFC 1918), 100.64.0.0/10 (RFC 6598) or fc00::/7 (RFC 4193) may be named. Serve a bot anywhere else over wss://"
                )));
            }
            networks.push(network);
        }
        Ok(Self(networks))
    }

    /// Whether nothing is listed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `address` is in one of the listed networks.
    pub(crate) fn contains(&self, address: IpAddr) -> bool {
        self.0.iter().any(|network| network.contains(address))
    }

    /// Whether `network` lies wholly inside one of the listed networks.
    pub(crate) fn covers(&self, network: &SourceNetwork) -> bool {
        self.0.iter().any(|listed| network.lies_within(listed))
    }
}

impl fmt::Display for PrivateNetworks {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, network) in self.0.iter().enumerate() {
            if index > 0 {
                formatter.write_str(", ")?;
            }
            write!(formatter, "{network}")?;
        }
        Ok(())
    }
}

/// Whether a caller's voice and a bot's secret may cross `endpoint`: the one check every path that accepts
/// a bot's address goes through — an organisation's bot saved in the console or the API, the operator's bot
/// saved in the console, and `siphon-pbx voice-bot apply`. One function, so the three cannot come to accept
/// different addresses.
///
/// Allowed: `wss://` anywhere; `ws://` to a loopback address written out; and `ws://` to an IP address
/// **written out** inside one of the operator's [`PrivateNetworks`]. A name is refused even where it
/// resolves into a listed network today, because what it resolves to can change after this check, and then
/// the audio would go wherever the name points next, in clear text, with nothing having said so.
///
/// Over such a `ws://` endpoint the bot's secret, which travels as `Authorization: Bearer` on the
/// WebSocket upgrade, crosses that private network in clear text too. That is what naming the network
/// accepts.
pub fn check_bot_endpoint(endpoint: &Endpoint, private_networks: &PrivateNetworks) -> Result<()> {
    check_plain_transport(
        &PlainTransport {
            address: endpoint.as_str(),
            host: endpoint.host(),
            secure: endpoint.is_protected(),
            scheme: "ws://",
            exposure: "every caller's voice would cross the network in clear text",
            instead: "serve the bot over wss://, or run it on this machine and reach it over loopback",
            crossing: "the bot's secret then crosses that network in clear text too",
        },
        private_networks,
    )
}

/// What [`check_plain_transport`] is asked about: an address that is reached over a transport which is
/// either protected (TLS, or loopback written out) or not, and the words that say what is at stake.
pub struct PlainTransport<'a> {
    /// The address as it is stored, named in a refusal.
    pub address: &'a str,
    /// Its host, as written.
    pub host: &'a str,
    /// Whether it is protected already: TLS, or a loopback address written out. Then nothing is checked.
    pub secure: bool,
    /// The plain scheme, such as `ws://`, named in a refusal.
    pub scheme: &'a str,
    /// What would cross the network in clear text, as a clause: "every caller's voice would ...".
    pub exposure: &'a str,
    /// What to do instead.
    pub instead: &'a str,
    /// The sentence completing "name that network in ..., and give the address as an IP address inside it;".
    pub crossing: &'a str,
}

/// Whether an address may be reached over a plain (unencrypted) transport: the one check behind
/// [`check_bot_endpoint`] and every other receiver that is allowed onto a private network the operator named
/// ([`PRIVATE_NETWORKS_VARIABLE`]), so they cannot come to accept different addresses.
///
/// Allowed: a protected transport; and plain to an IP address **written out** inside one of the operator's
/// [`PrivateNetworks`]. A name is refused even where it resolves into a listed network today, because what it
/// resolves to can change after this check.
pub fn check_plain_transport(
    transport: &PlainTransport<'_>,
    private_networks: &PrivateNetworks,
) -> Result<()> {
    if transport.secure {
        return Ok(());
    }
    let refused = |reason: String| {
        Error::Invalid(format!(
            "{} is plain {} to a host that is not loopback, so {}: {}. {reason}",
            transport.address, transport.scheme, transport.exposure, transport.instead
        ))
    };
    if private_networks.is_empty() {
        return Err(refused(format!(
            "For a receiver on a private network this deployment runs, name that network in {PRIVATE_NETWORKS_VARIABLE} and give the address as an IP address inside it; {}",
            transport.crossing
        )));
    }
    match written_out_address(transport.host) {
        Some(address) if private_networks.contains(address) => Ok(()),
        Some(_) => Err(refused(format!(
            "Its address is outside the private networks {PRIVATE_NETWORKS_VARIABLE} names ({private_networks})"
        ))),
        None => Err(refused(format!(
            "Plain {} to a private network takes an IP address written out, not a name: what a name resolves to can change after this check ({PRIVATE_NETWORKS_VARIABLE} names {private_networks})",
            transport.scheme
        ))),
    }
}

/// The DNS suffix under which a voice bot may name the instance that takes a call's media connection.
///
/// A bot behind a load balancer is told, per call, to be reached at the address its endpoint names; the bot
/// may answer that the call should go to one particular instance instead, and this is how far that answer
/// is trusted. A bare lowercase name of at least two labels, such as `bots.example.com`: no scheme, no port,
/// no wildcard (every subdomain is covered already, see [`Self::covers`]) and not an IP address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceDomain(String);

impl InstanceDomain {
    /// Parse an instance domain, or say what is wrong with it. Upper case is folded to lower; a trailing
    /// dot is refused, because the column and every comparison hold the name without one.
    pub fn parse(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        let refused = |reason: &str| {
            Error::Invalid(format!(
                "{trimmed:?} is not an instance domain: {reason}. Give a bare DNS name such as bots.example.com"
            ))
        };
        if trimmed.is_empty() {
            return Err(refused("it is empty"));
        }
        if trimmed.len() > MAX_INSTANCE_DOMAIN {
            return Err(refused(&format!(
                "it may have at most {MAX_INSTANCE_DOMAIN} characters"
            )));
        }
        if trimmed.contains("://") {
            return Err(refused("it must be a name, with no scheme"));
        }
        if trimmed.contains('*') {
            return Err(refused(
                "it must have no wildcard: the domain and every subdomain of it are covered already",
            ));
        }
        if trimmed.contains(':') || trimmed.contains('/') {
            return Err(refused("it must have no port and no path"));
        }
        if trimmed.starts_with('.') || trimmed.ends_with('.') {
            return Err(refused("it must not begin or end with a dot"));
        }
        let name = trimmed.to_ascii_lowercase();
        let labels: Vec<&str> = name.split('.').collect();
        if labels.len() < 2 {
            return Err(refused(
                "it needs at least two labels, since a single one such as com would cover every host under it",
            ));
        }
        for label in &labels {
            let well_formed = !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
            if !well_formed {
                return Err(refused(
                    "each label is 1 to 63 letters, digits or hyphens, and does not begin or end with a hyphen; spell an international name in its xn-- form",
                ));
            }
        }
        // A name whose last label is all digits is an IP address written out, or reads like one.
        if labels
            .last()
            .is_some_and(|label| label.bytes().all(|byte| byte.is_ascii_digit()))
        {
            return Err(refused("it is an IP address, not a name"));
        }
        Ok(Self(name))
    }

    /// The domain as it is stored.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether `host` is this domain or a name under it.
    ///
    /// **On a label boundary**: `bots.example.com` covers `bots.example.com` and `a.bots.example.com` and
    /// not `evilbots.example.com`, which merely ends in the same characters. Case is ignored and one
    /// trailing dot (a fully qualified name) is. An IP address, written out or in brackets, is never
    /// covered, nor is anything with a port, a path or a user name in it: this is asked about a host and
    /// answers no to anything that is not one.
    pub fn covers(&self, host: &str) -> bool {
        let host = host.strip_suffix('.').unwrap_or(host);
        if host.is_empty()
            || host.contains(['[', ']', ':', '/', '@', '?', '#', '*'])
            || host.chars().any(|character| character.is_whitespace())
            || host.parse::<IpAddr>().is_ok()
        {
            return false;
        }
        let host = host.to_ascii_lowercase();
        host == self.0
            || host.strip_suffix(self.0.as_str()).is_some_and(|prefix| {
                prefix.ends_with('.') && prefix.len() > 1 && !prefix.contains("..")
            })
    }
}

impl fmt::Display for InstanceDomain {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// The address a call's brief is posted to while the caller is still ringing, checked.
///
/// The one rule [`crate::recording_delivery::check_address`] holds a recording receiver to (`https://`
/// anywhere; plain `http://` to a loopback address written out or an address written out inside one of the
/// operator's [`PrivateNetworks`]), at most 512 characters, and no query string: what is
/// posted is the call, and a query is somewhere a stray credential would sit.
///
/// `signed` is whether the bot has a secret to sign the post with. Without one the post carries nothing
/// that proves it is ours, and it carries the brief, so it may go only where it cannot leave the machine's
/// own network: a loopback address or an address inside a private network the operator named, written
/// out. Over `https` to a name it would be a call's details handed to whoever answers, unsigned.
pub fn check_prepare_url(
    text: &str,
    private_networks: &PrivateNetworks,
    signed: bool,
) -> Result<String> {
    let trimmed = text.trim();
    if trimmed.chars().count() > MAX_PREPARE_URL {
        return Err(Error::Invalid(format!(
            "a prepare URL may have at most {MAX_PREPARE_URL} characters"
        )));
    }
    if trimmed.contains('?') {
        return Err(Error::Invalid(format!(
            "{trimmed:?} is not a prepare address: it must have no query string. Give one such as https://bot.example.com/prepare"
        )));
    }
    let (url, host) = crate::recording_delivery::check_address(
        trimmed,
        private_networks,
        &crate::recording_delivery::AddressWords {
            noun: "prepare address",
            example: "https://bot.example.com/prepare",
            credentials: "the bot's secret is a setting of its own",
            exposure: "the call's brief would cross the network in clear text",
            instead: "serve the bot's prepare address over https://, or run the bot on this machine and reach it over loopback",
            crossing: "the brief and its signature then cross that network in clear text too",
        },
    )?;
    if !signed
        && !(is_loopback(&host)
            || written_out_address(&host).is_some_and(|address| private_networks.contains(address)))
    {
        return Err(Error::Invalid(format!(
            "{url} would be posted the call's brief with no signature, because this bot has no secret to sign it with: give the bot a secret, or use an address on this machine or inside a private network {PRIVATE_NETWORKS_VARIABLE} names"
        )));
    }
    Ok(url)
}

/// What a write says about the prepare settings and the instance settings, settled against what is stored:
/// the value the bot ends up with, `None` (or an empty list) for none.
///
/// **Absent keeps the stored value, an empty string clears it, and anything else replaces it** — the
/// convention `secret` and `audio` use, spelt the way a string spells "nothing". A new bot has no stored
/// value, so absent is none.
///
/// Only a bot somebody else runs may have either: a hosted bot is the deployment's own runtime, which
/// needs no webhook to be told about a call and is never the place a connection is steered away from. A
/// value is refused on one, and a stored value is dropped when a bot turns into one, as its secret is.
fn settled_prepare(
    kind: BotKind,
    settings: &VoiceBotSettings,
    stored: (Option<&str>, Option<&str>, &[String]),
    signed: bool,
    private_networks: &PrivateNetworks,
) -> Result<(Option<String>, Option<String>, Vec<String>)> {
    fn requested(value: &Option<String>) -> Option<&str> {
        value.as_deref().map(str::trim)
    }
    if kind == BotKind::Hosted {
        for (given, field) in [
            (requested(&settings.prepare_url), "prepare URL"),
            (requested(&settings.instance_domain), "instance domain"),
        ] {
            if given.is_some_and(|given| !given.is_empty()) {
                return Err(not_for_this_kind(
                    BotKind::Hosted,
                    field,
                    "this deployment runs it, so there is no other party to tell about a call or to steer a connection to",
                ));
            }
        }
        if settings
            .instance_network
            .as_ref()
            .is_some_and(|given| !given.is_empty())
        {
            return Err(not_for_this_kind(
                BotKind::Hosted,
                "instance network",
                "this deployment runs it, so there is no other party to tell about a call or to steer a connection to",
            ));
        }
        return Ok((None, None, Vec::new()));
    }
    let prepare_url = match requested(&settings.prepare_url) {
        None => stored.0.map(str::to_owned),
        Some("") => None,
        Some(given) => Some(check_prepare_url(given, private_networks, signed)?),
    };
    let instance_domain = match requested(&settings.instance_domain) {
        None => stored.1.map(str::to_owned),
        Some("") => None,
        Some(given) => Some(InstanceDomain::parse(given)?.0),
    };
    let instance_network = match settings.instance_network.as_deref() {
        None => stored.2.to_vec(),
        Some([]) => Vec::new(),
        Some(given) => InstanceNetwork::parse(given, private_networks)?.to_strings(),
    };
    Ok((prepare_url, instance_domain, instance_network))
}

/// How a bot is reached, which is the one thing 0041 deliberately left unsaid.
///
/// Both kinds are ordinary and both are meant to stay. A flow's voice block names a bot and cannot tell
/// them apart: what a flow chooses is which bot takes the call, not how the deployment gets hold of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotKind {
    /// A WebSocket somebody else serves. The administrator gives its address and the secret its reports
    /// are proved with, and everything about the conversation — recognition, the model, the voice — is
    /// that bot's own business and none of ours.
    Endpoint,
    /// One this deployment runs. It has no address of its own, because the address the media engine dials
    /// is the deployment's voice runtime; what the administrator chooses is which of the organisation's
    /// models and voices do the three jobs a conversation needs.
    Hosted,
}

impl BotKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Endpoint => "endpoint",
            Self::Hosted => "hosted",
        }
    }

    fn from_stored(word: &str) -> Result<Self> {
        match word {
            "endpoint" => Ok(Self::Endpoint),
            "hosted" => Ok(Self::Hosted),
            other => Err(Error::Corrupt {
                what: "voice bot",
                reason: format!("{other:?} is not a kind of voice bot"),
            }),
        }
    }
}

/// One of the three jobs a spoken conversation needs.
///
/// Named as jobs rather than as capabilities because that is how an administrator reads them, and because
/// what each one *sends* is the disclosure — which is why the sentence lives here, beside the code that
/// builds the brief, rather than in the browser where it would drift from what is actually sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Hearing the caller.
    SpeechToText,
    /// Deciding what to say.
    LanguageModel,
    /// Saying it.
    TextToSpeech,
}

impl Role {
    /// Every role, in the order a turn goes through them, which is the order the console asks for them.
    pub const ALL: [Self; 3] = [Self::SpeechToText, Self::LanguageModel, Self::TextToSpeech];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::SpeechToText => "speech_to_text",
            Self::LanguageModel => "language_model",
            Self::TextToSpeech => "text_to_speech",
        }
    }

    /// What a hosted bot's call sends to the provider serving this role, said in a sentence the console
    /// prints as it stands.
    ///
    /// **This has to read differently from a prompt's disclosure, and it does.** Generating a prompt sends
    /// a sentence an administrator typed, once, and [`crate::ai::providers::Capability::sends`] says so. A
    /// bot sends what a caller is saying while they are saying it, for as long as the call lasts. Those
    /// are not the same thing to agree to, and one wording covering both would be the kind of disclosure
    /// that is technically true and useless.
    pub fn sends(self) -> &'static str {
        match self {
            Self::SpeechToText => {
                "the caller\u{2019}s voice as audio, continuously, from the moment the bot takes the call until the call ends."
            }
            Self::LanguageModel => {
                "what the caller said, as text, on every turn of the conversation, together with everything said earlier on the call and the bot\u{2019}s instructions."
            }
            Self::TextToSpeech => {
                "what the bot says back to the caller, as text, on every turn of the conversation."
            }
        }
    }

    /// What a model running inside the voice runtime sends, which is nothing.
    pub fn sends_when_local(self) -> &'static str {
        "nothing. This model runs inside the PBX\u{2019}s own voice runtime, so no audio and no text leave this machine for it."
    }

    /// Which capability of an AI provider serves this role, or none where the role is served by an
    /// `ai_voices` row rather than an `ai_models` one.
    fn capability(self) -> Option<crate::ai::providers::Capability> {
        use crate::ai::providers::Capability;
        match self {
            Self::SpeechToText => Some(Capability::SpeechToText),
            Self::LanguageModel => Some(Capability::LanguageModel),
            Self::TextToSpeech => None,
        }
    }
}

/// One of a hosted bot's swappable roles: something the organisation configured, or a model the voice
/// runtime loads into its own process.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Chosen<Id> {
    /// A model or a voice set up under AI providers, with its own sealed key.
    Configured(Id),
    /// A model the runtime loads itself, named by the identifier it is loaded with. Nothing leaves the
    /// machine for it — and a runtime built without the local models refuses such a call outright rather
    /// than serving half of it, which is what makes this honest rather than optimistic.
    Local(String),
}

impl<Id> Chosen<Id> {
    /// The configured row's identifier, where one is named.
    pub fn configured(&self) -> Option<&Id> {
        match self {
            Self::Configured(id) => Some(id),
            Self::Local(_) => None,
        }
    }

    /// The local model's identifier, where one is named.
    pub fn local(&self) -> Option<&str> {
        match self {
            Self::Configured(_) => None,
            Self::Local(model) => Some(model),
        }
    }
}

/// Which interface the voice runtime speaks for one role of one call.
///
/// A provider dialect, or `local` for a model in the runtime's own process. Not [`ProviderKind`] itself,
/// because `local` is not a provider: it has no base URL, no key and no account.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum RuntimeDialect {
    #[serde(rename = "cartesia")]
    Cartesia,
    #[serde(rename = "deepgram")]
    Deepgram,
    #[serde(rename = "openai-compatible")]
    OpenAiCompatible,
    #[serde(rename = "anthropic")]
    Anthropic,
    #[serde(rename = "local")]
    Local,
}

impl From<ProviderKind> for RuntimeDialect {
    fn from(kind: ProviderKind) -> Self {
        match kind {
            ProviderKind::Cartesia => Self::Cartesia,
            ProviderKind::Deepgram => Self::Deepgram,
            ProviderKind::OpenAiCompatible => Self::OpenAiCompatible,
            ProviderKind::Anthropic => Self::Anthropic,
        }
    }
}

/// A provider's key on its way to the voice runtime, and the **only** type in this crate that serializes
/// one.
///
/// Deliberately not [`crate::ai::providers::ApiKey`], which cannot be serialized at all: making a key
/// travel needed a type that says so, in one place, with a `Debug` that shows nothing and a name that
/// tells a reader what they are looking at. A value of this type exists for the length of one HTTP
/// response to the voice runtime over loopback, and is never stored, never logged and never in a URL.
#[derive(Clone, PartialEq, Eq)]
pub struct RuntimeKey(String);

impl Serialize for RuntimeKey {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl fmt::Debug for RuntimeKey {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RuntimeKey(..)")
    }
}

/// What the voice runtime needs for one role of one call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RuntimeRole {
    pub dialect: RuntimeDialect,
    /// Where the request goes. Absent for a model in the runtime's own process.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// The provider's own model identifier, or the identifier a local model is loaded with.
    pub model: String,
    /// The provider's own voice identifier, for a kind whose model does not name the voice.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice: Option<String>,
    /// The language a recogniser should expect. Absent lets the provider decide.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub language: Option<String>,
    /// The provider's key, opened. Absent for a local model, and for a provider stored without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<RuntimeKey>,
}

/// Everything the deployment's voice runtime needs to hold one conversation.
///
/// Built per call, in the request that serves the brief, and dropped when that response is written. It is
/// the one thing in a brief that carries a credential, which is why it is absent altogether for a bot
/// somebody else runs: an endpoint bot holds its own credentials and is never given ours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HostedRuntime {
    pub speech_to_text: RuntimeRole,
    pub language_model: RuntimeRole,
    pub text_to_speech: RuntimeRole,
}

/// The deployment's own voice runtime: where the media engine dials it, and the token it authenticates
/// with when it reads a call's brief.
///
/// Configuration, not data: it is the same for every organisation on the instance, so it is read from the
/// environment at start rather than stored per bot. Absent means this deployment runs no bots, which is
/// the ordinary state of a stack that did not deploy the overlay — and then a hosted bot cannot be created
/// and an existing one takes its block's unavailable port.
#[derive(Debug, Clone)]
pub struct VoiceRuntime {
    endpoint: Endpoint,
    token: String,
}

impl VoiceRuntime {
    /// The runtime at `endpoint`, reached with `token`.
    ///
    /// The endpoint is held to the same rule a bot's is: a caller's voice may cross TLS or loopback and
    /// nothing else. In the compose stack the runtime shares the telephony namespace, so it is reached on
    /// loopback and the brief it reads never leaves the host — which is what makes "credentials travel per
    /// call over loopback" a fact about the deployment rather than a hope.
    pub fn new(endpoint: &str, token: &str) -> Result<Self> {
        let endpoint = Endpoint::parse(endpoint)?;
        if !endpoint.is_protected() {
            return Err(Error::Invalid(format!(
                "{} is plain ws:// to a host that is not loopback, so every caller's voice would cross the network in clear text: serve the voice runtime over wss://, or run it beside the PBX and reach it over loopback",
                endpoint.as_str()
            )));
        }
        let token = token.trim();
        if token.chars().count() < MIN_SECRET_CHARS {
            return Err(Error::Invalid(format!(
                "the voice runtime's token needs at least {MIN_SECRET_CHARS} characters: it is the whole of what tells the runtime's requests from a stranger's"
            )));
        }
        Ok(Self {
            endpoint,
            token: token.to_owned(),
        })
    }

    /// Where the media engine dials it.
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Where the media engine dials it for a call being **transcribed** rather than talked to.
    ///
    /// **One runtime, two jobs, so the address has to say which.** The runtime serves every hosted bot
    /// and every hosted transcriber on the instance, and it reads what a session is for off the address
    /// it was dialled at: the two briefs live on different routes and carry different things, so guessing
    /// would be a pipeline built out of the wrong document. The deployment chooses the runtime's *path*
    /// (`docker-compose.voice.yml` picks `/voice`), which is why the job cannot be a path segment and is a
    /// query parameter instead — the same reasoning the runtime's own route comment gives for ignoring
    /// the path.
    ///
    /// **A bot's address is deliberately unchanged**, built by [`Endpoint::for_call`] with no `job` in it,
    /// so nothing about the hosted-bot path moves when this arrives. The runtime reads an address with no
    /// `job` as a bot's, which is what every address it has ever been dialled at was.
    pub fn for_transcription(&self, session: &str) -> String {
        format!("{}&job=transcription", self.endpoint.for_call(session))
    }

    /// Whether `presented` is this runtime's token. Constant time, as a bot secret is.
    pub fn authenticates(&self, presented: &str) -> bool {
        equal_in_constant_time(&self.token, presented)
    }
}

impl fmt::Display for VoiceRuntime {
    /// The address only. Never the token.
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.endpoint.as_str())
    }
}

/// Where a bot — or the organisation's transcriber — is to be reached for one call.
///
/// Returned instead of an [`Endpoint`] so core says nothing about the deployment's own configuration: the
/// adapter knows where the runtime is, and this knows which bots want it.
///
/// Shared with [`crate::transcribers::reach`] rather than copied, because it is the same question about
/// the same two kinds reached by the same engine — the same reason that module already shares
/// [`Endpoint`] rather than carrying a second parser. Which route of the runtime the adapter then dials
/// is the adapter's business: see [`VoiceRuntime::for_transcription`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reach {
    /// At the address the administrator gave.
    At(Endpoint),
    /// At the deployment's own runtime, which serves every hosted bot and every hosted transcriber on
    /// this instance.
    HostedRuntime,
}

/// Which credential authorises reading and reporting on one of this bot's sessions.
///
/// **This is where one bot's secret stops opening another's session, and where the runtime's token stops
/// opening a session that is not the runtime's.** A hosted bot has no secret of its own — the database
/// refuses to store one — so a leaked bot secret has nothing to match, and the runtime token is compared
/// only for a session the runtime is actually serving.
#[derive(Debug)]
pub enum BotAuthentication {
    /// An endpoint bot with a secret stored: the credential presented must be that secret.
    Secret(BotSecret),
    /// An endpoint bot with no secret stored, which authenticates nothing. Refused: the alternative is an
    /// endpoint anybody can report to as soon as a token leaks.
    NoSecret,
    /// A hosted bot: the credential presented must be the deployment's voice-runtime token.
    TheRuntime,
}

/// One role of a hosted bot as the console shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BotRole {
    pub role: Role,
    /// The organisation's own name for the model or voice, or the identifier a local model is loaded with.
    pub name: String,
    /// Whether this role runs inside the voice runtime rather than at a provider.
    pub is_local: bool,
    /// The organisation's name for the provider serving it. Absent for a local model.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_name: Option<String>,
    /// The host a call for this role reaches. Absent for a local model, which reaches nothing.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_host: Option<String>,
    /// What this role sends off the machine, in a sentence the console prints as it stands.
    pub sends: &'static str,
}

/// One of the organisation's bots as read back: whether it has a secret, never the secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VoiceBot {
    pub id: VoiceBotId,
    /// What an author picks it out by. Unique within the organisation, and never what a flow stores.
    pub name: String,
    /// How this bot is reached. Neither kind is the real one.
    pub kind: BotKind,
    /// Where the administrator said the bot is. Absent for a hosted bot, whose address is the
    /// deployment's own runtime rather than anything anybody typed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// The host of `endpoint`: where a caller's voice goes, said as a fact rather than a setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub endpoint_host: Option<String>,
    /// Whether a caller's audio crosses a network in the clear to reach this bot. False for `wss` and
    /// for a bot on loopback; there is no third case, because the other addresses are refused.
    pub is_protected: bool,
    pub has_secret: bool,
    /// What does the three jobs of a conversation, for a hosted bot, and what each one sends off the
    /// machine. Empty for an endpoint bot, which runs its own and is told nothing about ours.
    pub roles: Vec<BotRole>,
    /// How much of each call its brief carries: see [`crate::call_context`].
    pub context: BotContext,
    /// What that setting sends, [`BotContext::sends`], so the console cannot show the setting without it.
    pub context_sends: &'static str,
    /// How the media engine treats the bot's audio: see [`crate::voice_bot_media`].
    pub media: BotMedia,
    /// What that setting does, [`BotMedia::describes`], so the console cannot show the setting without it.
    pub media_describes: &'static str,
    /// The audio settings the bot changes from its `media` preset, each one the engine's own name: see
    /// [`crate::voice_bot_audio`]. `{}` when it changes none.
    pub audio: AudioSettings,
    /// Where the call's brief is posted while the caller is still ringing. Absent for a bot that is told
    /// nothing before the call is answered, and always for a hosted bot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prepare_url: Option<String>,
    /// The DNS suffix under which the bot may name the instance that takes the media connection. Absent
    /// when it may not, and always for a hosted bot.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instance_domain: Option<String>,
    /// The networks within which the bot may name that instance by IP address (see [`InstanceNetwork`]).
    /// Absent when it may not, and always for a hosted bot.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub instance_network: Vec<String>,
    pub created_at: jiff::Timestamp,
    pub updated_at: jiff::Timestamp,
}

/// A bot as configured.
///
/// One struct rather than a tagged pair, because a `POST` that names no kind is an endpoint bot — which is
/// what every bot was and what the harness, the console and any client written before this still send. The
/// combinations that make no sense are refused when it is checked, which turns it into an internal enum
/// where they are not representable.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceBotSettings {
    pub name: String,
    /// Absent means `endpoint`.
    #[serde(default)]
    pub kind: Option<BotKind>,
    /// Where an endpoint bot is. Refused on a hosted one.
    #[serde(default)]
    pub endpoint: Option<String>,
    /// Write-only. On a change, none (or an empty one) keeps the stored secret. Refused on a hosted bot,
    /// which authenticates as the deployment's runtime and has nothing of its own to prove.
    #[serde(default)]
    pub secret: Option<BotSecret>,
    /// Which of the organisation's language models decides what the bot says. Required on a hosted bot.
    #[serde(default)]
    pub language_model: Option<AiModelId>,
    /// Which of the organisation's recognisers hears the caller, or a local model instead. Exactly one.
    #[serde(default)]
    pub speech_to_text: Option<AiModelId>,
    #[serde(default)]
    pub local_speech_to_text: Option<String>,
    /// Which of the organisation's voices speaks, or a local model instead. Exactly one.
    #[serde(default)]
    pub voice: Option<AiVoiceId>,
    #[serde(default)]
    pub local_voice: Option<String>,
    /// How much of each call the bot's brief carries. Absent means `none` for a new bot, and the stored
    /// setting for a change, so a client written before this existed changes nothing by leaving it out.
    #[serde(default)]
    pub context: Option<BotContext>,
    /// How the media engine treats the bot's audio. Absent means `engine_turns` for a new bot, and the stored
    /// setting for a change.
    #[serde(default)]
    pub media: Option<BotMedia>,
    /// The audio settings the bot changes from its `media` preset, as one object that replaces what is
    /// stored: absent keeps the stored settings (none for a new bot), `{}` clears them. Read by
    /// [`voice_bot_audio::requested`], so a setting the engine does not name, or a value it does not take, is
    /// refused by name. Refused while the operator lets organisations use only its own bot.
    #[serde(default)]
    pub audio: Option<serde_json::Value>,
    /// Where the call's brief is posted while the caller is still ringing (see [`check_prepare_url`]).
    /// Absent keeps the stored address (none for a new bot) and an empty string clears it. Refused on a
    /// hosted bot, and, as it sends the call's details off the machine, an organisation's own to change.
    #[serde(default)]
    pub prepare_url: Option<String>,
    /// The DNS suffix under which the bot may name the instance that takes the media connection (see
    /// [`InstanceDomain`]). Absent keeps the stored one and an empty string clears it. Refused on a hosted
    /// bot.
    #[serde(default)]
    pub instance_domain: Option<String>,
    /// The networks within which the bot may name that instance by IP address (see [`InstanceNetwork`]):
    /// one to eight CIDRs, each wholly inside a private network the deployment names. Absent keeps the
    /// stored list and an empty list clears it. Refused on a hosted bot.
    #[serde(default)]
    pub instance_network: Option<Vec<String>>,
}

/// The columns [`from_row`] reads, in its order.
///
/// The three roles are joined rather than fetched afterwards, so listing an organisation's bots is one
/// query however many of them name a provider. Left joins throughout: an endpoint bot names none of them,
/// and a role is either a configured row or a local identifier.
const COLUMNS: &str = "voice_bots.id::text, voice_bots.name, voice_bots.endpoint,
     voice_bots.secret IS NOT NULL, voice_bots.created_at, voice_bots.updated_at, voice_bots.kind,
     language_model.name, language_model_provider.name, language_model_provider.base_url,
     speech_to_text.name, speech_to_text_provider.name, speech_to_text_provider.base_url,
     voice_bots.local_speech_to_text,
     voice.name, voice_provider.name, voice_provider.base_url, voice_bots.local_voice,
     voice_bots.context, voice_bots.media, voice_bots.audio::text,
     voice_bots.prepare_url, voice_bots.instance_domain, voice_bots.instance_network::text[]";

/// The joins [`COLUMNS`] reads. Each role reaches its provider through the composite key, so a join can
/// never wander into another organisation's row even if an id were somehow wrong.
const FROM: &str = "FROM voice_bots
     LEFT JOIN ai_models language_model
         ON language_model.tenant_id = voice_bots.tenant_id
        AND language_model.id = voice_bots.language_model_id
     LEFT JOIN ai_providers language_model_provider
         ON language_model_provider.tenant_id = language_model.tenant_id
        AND language_model_provider.id = language_model.provider_id
     LEFT JOIN ai_models speech_to_text
         ON speech_to_text.tenant_id = voice_bots.tenant_id
        AND speech_to_text.id = voice_bots.speech_to_text_id
     LEFT JOIN ai_providers speech_to_text_provider
         ON speech_to_text_provider.tenant_id = speech_to_text.tenant_id
        AND speech_to_text_provider.id = speech_to_text.provider_id
     LEFT JOIN ai_voices voice
         ON voice.tenant_id = voice_bots.tenant_id AND voice.id = voice_bots.voice_id
     LEFT JOIN ai_providers voice_provider
         ON voice_provider.tenant_id = voice.tenant_id
        AND voice_provider.id = voice.provider_id";

/// One role as the console shows it, read from the row.
///
/// `configured` is where the configured name sits, with the provider's name and base URL in the two
/// columns after it; `local` is where the local identifier sits, and is `None` for the language model
/// because there is no local one — an open-weight model served over the `v1` shape is an
/// `openai-compatible` provider whose base URL is on the organisation's own hardware.
///
/// `None` where the bot names neither, which is every role of an endpoint bot.
fn role_from_row(
    row: &Row,
    role: Role,
    configured: usize,
    local: Option<usize>,
) -> Option<BotRole> {
    if let Some(name) = row.get::<_, Option<String>>(configured) {
        let base_url: Option<String> = row.get(configured + 2);
        return Some(BotRole {
            role,
            name,
            is_local: false,
            provider_name: row.get(configured + 1),
            endpoint_host: base_url
                .map(|url| BaseUrl::parse(&url).map_or(url, |parsed| parsed.host().to_owned())),
            sends: role.sends(),
        });
    }
    local
        .and_then(|column| row.get::<_, Option<String>>(column))
        .map(|model| BotRole {
            role,
            name: model,
            is_local: true,
            provider_name: None,
            endpoint_host: None,
            sends: role.sends_when_local(),
        })
}

fn from_row(row: &Row) -> Result<VoiceBot> {
    let kind = BotKind::from_stored(row.get(6))?;
    let context = BotContext::from_stored(row.get(18))?;
    let media = BotMedia::from_stored(row.get(19))?;
    let audio = voice_bot_audio::from_stored(row.get(20))?;
    let endpoint: Option<String> = row.get(2);
    let parsed = endpoint.as_deref().map(Endpoint::parse);
    Ok(VoiceBot {
        id: VoiceBotId::new(row.get::<_, String>(0)),
        name: row.get(1),
        kind,
        // Stored and unparseable: shown as it stands rather than hiding a row nobody could then fix.
        endpoint_host: match (&endpoint, &parsed) {
            (Some(_), Some(Ok(parsed))) => Some(parsed.host().to_owned()),
            (Some(endpoint), _) => Some(endpoint.clone()),
            (None, _) => None,
        },
        // A hosted bot's audio goes to the deployment's own runtime, whose address is held to the same
        // rule at start, so there is nothing in this row that could make it unprotected.
        is_protected: match &parsed {
            Some(parsed) => parsed.as_ref().is_ok_and(Endpoint::is_protected),
            None => kind == BotKind::Hosted,
        },
        endpoint,
        has_secret: row.get(3),
        roles: [
            role_from_row(row, Role::SpeechToText, 10, Some(13)),
            role_from_row(row, Role::LanguageModel, 7, None),
            role_from_row(row, Role::TextToSpeech, 14, Some(17)),
        ]
        .into_iter()
        .flatten()
        .collect(),
        context,
        context_sends: context.sends(),
        media,
        media_describes: media.describes(),
        audio,
        prepare_url: row.get(21),
        instance_domain: row.get(22),
        instance_network: row.get(23),
        created_at: crate::time::timestamp(row.get::<_, SystemTime>(4))?,
        updated_at: crate::time::timestamp(row.get::<_, SystemTime>(5))?,
    })
}

/// A bot's id as it arrives from a URL: anything but a UUID names no bot of anybody's.
fn check_id(id: &VoiceBotId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("voice bot"))
    }
}

fn name_taken(name: &str) -> impl FnOnce(tokio_postgres::Error) -> Error {
    let name = name.to_owned();
    conflict_on_duplicate(move || {
        format!("a voice bot named \u{201c}{name}\u{201d} already exists")
    })
}

/// The key the secret is sealed under, or why there is none.
fn sealing_key(key: Option<&MasterKey>) -> Result<&MasterKey> {
    key.ok_or_else(|| {
        Error::Conflict(format!(
            "no master key is configured ({}), so a bot secret cannot be stored: it is sealed under that key",
            environment::MASTER_KEY_FILE
        ))
    })
}

/// Seal a bot's secret to the row it is stored in.
///
/// **The row, not the organisation** — the binding `Context` is documented to take. It was the
/// organisation's id while the organisation *was* the row, and the one bot each organisation already had
/// keeps an id equal to it (migration 0041), so that bot's stored secret still opens under this.
fn seal_secret(key: &MasterKey, id: &VoiceBotId, secret: &BotSecret) -> Result<Vec<u8>> {
    seal::seal(
        key,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
        secret.0.as_bytes(),
    )
    .map_err(|error| match error {
        SealError::Random => Error::Random,
        other => Error::Corrupt {
            what: "master key",
            reason: other.to_string(),
        },
    })
}

/// A secret as submitted; none if empty. No message ever names it.
pub(crate) fn checked_secret(secret: Option<&BotSecret>) -> Result<Option<BotSecret>> {
    let Some(trimmed) = secret
        .map(|secret| secret.0.trim())
        .filter(|trimmed| !trimmed.is_empty())
    else {
        return Ok(None);
    };
    let length = trimmed.chars().count();
    if length > MAX_SECRET_CHARS {
        return Err(Error::Invalid(format!(
            "a bot secret may have at most {MAX_SECRET_CHARS} characters"
        )));
    }
    if length < MIN_SECRET_CHARS {
        return Err(Error::Invalid(format!(
            "a bot secret needs at least {MIN_SECRET_CHARS} characters: it is the whole of what tells this bot's reports from a stranger's"
        )));
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Error::Invalid(
            "a bot secret cannot hold spaces, line breaks or characters outside printable ASCII; check what was pasted"
                .to_owned(),
        ));
    }
    Ok(Some(BotSecret::new(trimmed)))
}

/// An identifier a local model is loaded with, as submitted.
fn checked_local_model(role: Role, model: &str) -> Result<String> {
    let trimmed = model.trim();
    if trimmed.is_empty() {
        return Err(Error::Invalid(format!(
            "the {} model the runtime loads needs a name, such as the size of the recogniser or the name of the voice",
            role.as_str()
        )));
    }
    if trimmed.chars().count() > MAX_LOCAL_MODEL {
        return Err(Error::Invalid(format!(
            "a model identifier may have at most {MAX_LOCAL_MODEL} characters"
        )));
    }
    if !trimmed.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(Error::Invalid(
            "a model identifier holds no spaces and nothing outside printable ASCII, which is how every one of them is spelled".to_owned(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// The roles a hosted bot names, each settled to exactly one thing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostedRoles {
    pub language_model: AiModelId,
    pub speech_to_text: Chosen<AiModelId>,
    pub text_to_speech: Chosen<AiVoiceId>,
}

/// Settings that passed every check. Its `Debug` is safe: [`BotSecret`]'s shows nothing of the secret.
///
/// An enum rather than a struct of options, so the combinations that make no sense — a hosted bot with an
/// endpoint, an endpoint bot naming a model, a recogniser that is both configured and local — cannot be
/// represented past [`checked`] rather than being refused again at each use.
#[derive(Debug)]
enum Checked {
    Endpoint {
        name: String,
        endpoint: Endpoint,
        secret: Option<BotSecret>,
    },
    Hosted {
        name: String,
        roles: HostedRoles,
    },
}

impl Checked {
    fn name(&self) -> &str {
        match self {
            Self::Endpoint { name, .. } | Self::Hosted { name, .. } => name,
        }
    }

    fn kind(&self) -> BotKind {
        match self {
            Self::Endpoint { .. } => BotKind::Endpoint,
            Self::Hosted { .. } => BotKind::Hosted,
        }
    }
}

/// Refuse `field` where the kind being configured has no use for it.
fn not_for_this_kind(kind: BotKind, field: &str, instead: &str) -> Error {
    Error::Invalid(format!(
        "a {} voice bot takes no {field}: {instead}",
        kind.as_str()
    ))
}

/// Check each setting on its own, then that they fit together and fit the kind.
///
/// `runs_bots` is whether this deployment has a voice runtime at all. A hosted bot on a deployment that
/// runs none would be a bot whose every call takes the unavailable port, so it is refused at the door
/// rather than accepted and then silently useless.
///
/// `private_networks` is the operator's [`PrivateNetworks`], which [`check_bot_endpoint`] reads.
fn checked(
    settings: &VoiceBotSettings,
    runs_bots: bool,
    private_networks: &PrivateNetworks,
) -> Result<Checked> {
    let name = clean_name("voice bot", &settings.name)?;
    match settings.kind.unwrap_or(BotKind::Endpoint) {
        BotKind::Endpoint => {
            for (present, field, instead) in [
                (
                    settings.language_model.is_some(),
                    "language model",
                    "it runs its own, and is never given this organisation's",
                ),
                (
                    settings.speech_to_text.is_some() || settings.local_speech_to_text.is_some(),
                    "recogniser",
                    "it runs its own, and is never given this organisation's",
                ),
                (
                    settings.voice.is_some() || settings.local_voice.is_some(),
                    "voice",
                    "it runs its own, and is never given this organisation's",
                ),
            ] {
                if present {
                    return Err(not_for_this_kind(BotKind::Endpoint, field, instead));
                }
            }
            let Some(endpoint) = settings.endpoint.as_deref() else {
                return Err(Error::Invalid(
                    "a voice bot somebody else runs needs its address, such as wss://bot.example.com/stream"
                        .to_owned(),
                ));
            };
            let endpoint = Endpoint::parse(endpoint)?;
            let secret = checked_secret(settings.secret.as_ref())?;
            check_bot_endpoint(&endpoint, private_networks)?;
            Ok(Checked::Endpoint {
                name,
                endpoint,
                secret,
            })
        }
        BotKind::Hosted => {
            if !runs_bots {
                return Err(Error::Conflict(format!(
                    "this deployment runs no voice bots of its own, so there is nothing for one to run in: deploy the voice runtime ({} and {}), or point a bot at an endpoint somebody else runs",
                    environment::VOICE_RUNTIME_URL,
                    environment::VOICE_RUNTIME_TOKEN_FILE
                )));
            }
            if settings.endpoint.is_some() {
                return Err(not_for_this_kind(
                    BotKind::Hosted,
                    "address",
                    "this deployment runs it, so where the media engine dials it is the deployment's own setting",
                ));
            }
            if settings.secret.is_some() {
                return Err(not_for_this_kind(
                    BotKind::Hosted,
                    "secret",
                    "it reads a call's brief as this deployment's own voice runtime, which has a token of its own",
                ));
            }
            let Some(language_model) = settings.language_model.clone() else {
                return Err(Error::Invalid(
                    "a voice bot this PBX runs needs a language model to decide what to say; set one up under AI providers first".to_owned(),
                ));
            };
            let speech_to_text = match (
                settings.speech_to_text.clone(),
                settings.local_speech_to_text.as_deref(),
            ) {
                (Some(model), None) => Chosen::Configured(model),
                (None, Some(model)) => {
                    Chosen::Local(checked_local_model(Role::SpeechToText, model)?)
                }
                (None, None) => {
                    return Err(Error::Invalid(
                        "a voice bot this PBX runs needs something to hear the caller with: one of this organisation's recognisers, or a model the runtime loads itself".to_owned(),
                    ));
                }
                (Some(_), Some(_)) => {
                    return Err(Error::Invalid(
                        "a voice bot hears the caller with one recogniser, not two: name either one of this organisation's or a model the runtime loads itself".to_owned(),
                    ));
                }
            };
            let text_to_speech = match (settings.voice.clone(), settings.local_voice.as_deref()) {
                (Some(voice), None) => Chosen::Configured(voice),
                (None, Some(voice)) => {
                    Chosen::Local(checked_local_model(Role::TextToSpeech, voice)?)
                }
                (None, None) => {
                    return Err(Error::Invalid(
                        "a voice bot this PBX runs needs a voice to speak with: one of this organisation's, or a voice the runtime loads itself".to_owned(),
                    ));
                }
                (Some(_), Some(_)) => {
                    return Err(Error::Invalid(
                        "a voice bot speaks with one voice, not two: name either one of this organisation's or a voice the runtime loads itself".to_owned(),
                    ));
                }
            };
            Ok(Checked::Hosted {
                name,
                roles: HostedRoles {
                    language_model,
                    speech_to_text,
                    text_to_speech,
                },
            })
        }
    }
}

/// Check that each role a hosted bot names exists, belongs to this organisation and is set up for the job.
///
/// The composite foreign keys already make "belongs to this organisation" impossible to get wrong; what
/// they cannot say is that a model set up for recognising speech is not a language model. Without this a
/// bot could name a synthesis-only provider as its recogniser, and the failure would arrive as a caller
/// hearing nothing on a call that looked configured.
async fn refuse_a_role_that_cannot_do_the_job(
    client: &impl GenericClient,
    tenant: &TenantId,
    roles: &HostedRoles,
) -> Result<()> {
    for (role, id) in [
        (Role::LanguageModel, Some(&roles.language_model)),
        (
            Role::SpeechToText,
            match &roles.speech_to_text {
                Chosen::Configured(id) => Some(id),
                Chosen::Local(_) => None,
            },
        ),
    ] {
        let Some(id) = id else { continue };
        let Some(capability) = role.capability() else {
            continue;
        };
        let stored: Option<String> = client
            .query_opt(
                "SELECT capability FROM ai_models
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                &[&tenant.as_str(), &id.as_str()],
            )
            .await?
            .map(|row| row.get(0));
        match stored.as_deref() {
            None => {
                return Err(Error::Invalid(format!(
                    "this organisation has no {} set up with that identifier; add one under AI providers",
                    capability.as_str()
                )));
            }
            Some(stored) if stored != capability.as_str() => {
                return Err(Error::Invalid(format!(
                    "that model is set up for {stored}, not for {}, so it cannot do that job on a call",
                    capability.as_str()
                )));
            }
            Some(_) => {}
        }
    }
    if let Chosen::Configured(voice) = &roles.text_to_speech
        && client
            .query_opt(
                "SELECT 1 FROM ai_voices WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
                &[&tenant.as_str(), &voice.as_str()],
            )
            .await?
            .is_none()
    {
        return Err(Error::Invalid(
            "this organisation has no voice set up with that identifier; add one under AI providers"
                .to_owned(),
        ));
    }
    Ok(())
}

/// The organisation's bots, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<VoiceBot>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} {FROM} WHERE voice_bots.tenant_id = $1::text::uuid
                 ORDER BY voice_bots.name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// One of the organisation's bots.
pub async fn get(database: &Database, tenant: &TenantId, id: &VoiceBotId) -> Result<VoiceBot> {
    check_id(id)?;
    let connection = database.get().await?;
    fetch(&*connection, tenant, id).await
}

async fn fetch(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<VoiceBot> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} {FROM}
                 WHERE voice_bots.tenant_id = $1::text::uuid AND voice_bots.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice bot"))?;
    from_row(&row)
}

/// Every bot the organisation has, as the flow directory names them: which bots exist, and nothing about
/// where any of them is. That is all the validator and the executor need to decide which bot a voice block
/// resolves to, so the endpoint stays out of the snapshot a simulation runs against.
pub async fn ids(database: &Database, tenant: &TenantId) -> Result<Vec<VoiceBotId>> {
    let connection = database.get().await?;
    Ok(connection
        .query(
            "SELECT id::text FROM voice_bots WHERE tenant_id = $1::text::uuid ORDER BY name",
            &[&tenant.as_str()],
        )
        .await?
        .iter()
        .map(|row| VoiceBotId::new(row.get::<_, String>(0)))
        .collect())
}

/// Add a bot. A secret needs the master key to seal it under.
///
/// **Refused while the operator lets organisations use only the bot it provides**
/// ([`Error::OrganisationBotsNotAllowed`]).
///
/// **Refused while a live flow version leaves a voice block unnamed and this would be the second bot.**
/// Such a version resolves to the organisation's bot only while there is exactly one, so adding a second
/// would take every call reaching that block to the block's unavailable port, with nothing having said so.
/// Publishing those flows with a bot chosen is one action and it is the author's to take; breaking calls
/// they are not watching is not something to do on their behalf.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    runs_bots: bool,
    private_networks: &PrivateNetworks,
    settings: &VoiceBotSettings,
) -> Result<VoiceBot> {
    create_with(
        database,
        by,
        authority_of(by),
        Only::NotRequired,
        tenant,
        key,
        runs_bots,
        private_networks,
        settings,
    )
    .await
}

/// What an actor may do about a secret and a disclosure when nothing says otherwise: an organisation's own
/// user may do both, an operator acting as the organisation in a console view neither.
fn authority_of(by: Actor<'_>) -> SecretAuthority {
    match by {
        Actor::User(_) => SecretAuthority::Granted,
        Actor::Operator(_) => SecretAuthority::ClosedInAView,
    }
}

/// Whether a bot being added has to be the organisation's only one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Only {
    /// An administrator adds a bot as the guard on live flows allows.
    NotRequired,
    /// A provisioning system adds the organisation's one bot, which is what keeps an unnamed voice block
    /// meaning something: another bot already there is a conflict.
    Required,
}

/// [`create`] with the authority over secrets and disclosures stated, for a caller that is neither the
/// organisation's own user nor a console view: an operator token holding the scope for an organisation's bots.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_with(
    database: &Database,
    by: Actor<'_>,
    authority: SecretAuthority,
    only: Only,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    runs_bots: bool,
    private_networks: &PrivateNetworks,
    settings: &VoiceBotSettings,
) -> Result<VoiceBot> {
    let checked = checked(settings, runs_bots, private_networks)?;
    if only == Only::Required && matches!(&checked, Checked::Endpoint { secret: None, .. }) {
        return Err(Error::Invalid(
            "a voice bot set by name needs its secret the first time: it is what tells this bot's reports from a stranger's"
                .to_owned(),
        ));
    }
    let context = settings.context.unwrap_or_default();
    let media = settings.media.unwrap_or_default();
    let audio = voice_bot_audio::requested(settings.audio.as_ref())?.unwrap_or_default();
    voice_bot_audio::check(media, &audio)?;
    let has_secret = matches!(
        &checked,
        Checked::Endpoint {
            secret: Some(_),
            ..
        }
    );
    let (prepare_url, instance_domain, instance_network) = settled_prepare(
        checked.kind(),
        settings,
        (None, None, &[]),
        has_secret,
        private_networks,
    )?;
    // The brief leaves the machine before the call is answered, which is a disclosure like `context`.
    may_change_a_disclosure(
        authority,
        context != BotContext::None || prepare_url.is_some(),
    )?;
    let sealing = match &checked {
        Checked::Endpoint {
            secret: Some(secret),
            ..
        } => Some((sealing_key(key)?, secret)),
        Checked::Endpoint { .. } | Checked::Hosted { .. } => None,
    };
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Serialised per organisation before the count is read. The count is the whole of the second-bot guard,
    // and a guard decided on a count read outside a lock holds only while nobody is racing it: two
    // administrators adding a bot at the same moment would both see "none" and both insert, and a live flow
    // that named no bot would quietly stop resolving to one. The organisation's own row is the thing both
    // transactions have in common, so it is what they queue on.
    transaction
        .execute(
            "SELECT 1 FROM tenants WHERE id = $1::text::uuid FOR UPDATE",
            &[&tenant.as_str()],
        )
        .await?;
    // The operator may let organisations use only the bot it provides. Checked inside the transaction, and
    // held, so the setting cannot be turned off between this answer and the bot being committed.
    crate::deployment_voice_bot::refuse_unless_organisations_may_add_bots(&transaction).await?;
    let existing: i64 = transaction
        .query_one(
            "SELECT count(*) FROM voice_bots WHERE tenant_id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .get(0);
    if only == Only::Required && existing > 0 {
        return Err(Error::Conflict(
            "this organisation already has a voice bot of another name; a second one would make every voice block that names none ambiguous, so remove that one first or set it by its own name"
                .to_owned(),
        ));
    }
    if existing == 1 {
        refuse_a_second_bot_while_a_live_flow_names_none(&transaction, tenant).await?;
    }
    // The id comes first: the secret is sealed to the row it is stored in.
    let id = VoiceBotId::new(
        transaction
            .query_one("SELECT gen_random_uuid()::text", &[])
            .await?
            .get::<_, String>(0),
    );
    let sealed = sealing
        .map(|(master, secret)| seal_secret(master, &id, secret))
        .transpose()?;
    let (endpoint, roles) = match &checked {
        Checked::Endpoint { endpoint, .. } => (Some(endpoint.as_str()), None),
        Checked::Hosted { roles, .. } => (None, Some(roles)),
    };
    if let Some(roles) = roles {
        refuse_a_role_that_cannot_do_the_job(&transaction, tenant, roles).await?;
    }
    let speech_to_text =
        roles.and_then(|roles| roles.speech_to_text.configured().map(AiModelId::as_str));
    let local_speech_to_text = roles.and_then(|roles| roles.speech_to_text.local());
    let voice = roles.and_then(|roles| roles.text_to_speech.configured().map(AiVoiceId::as_str));
    let local_voice = roles.and_then(|roles| roles.text_to_speech.local());
    transaction
        .execute(
            "INSERT INTO voice_bots (id, tenant_id, name, kind, endpoint, secret,
                 language_model_id, speech_to_text_id, local_speech_to_text, voice_id, local_voice,
                 context, media, audio, prepare_url, instance_domain, instance_network)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5, $6::bytea,
                 $7::text::uuid, $8::text::uuid, $9, $10::text::uuid, $11, $12, $13,
                 $14::text::jsonb, $15, $16, $17::text[]::cidr[])",
            &[
                &id.as_str(),
                &tenant.as_str(),
                &checked.name(),
                &checked.kind().as_str(),
                &endpoint,
                &sealed,
                &roles.map(|roles| roles.language_model.as_str()),
                &speech_to_text,
                &local_speech_to_text,
                &voice,
                &local_voice,
                &context.as_str(),
                &media.as_str(),
                &audio.to_json().to_string(),
                &prepare_url,
                &instance_domain,
                &instance_network,
            ],
        )
        .await
        .map_err(name_taken(checked.name()))?;
    let bot = fetch(&transaction, tenant, &id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "voice_bot.created",
        &bot.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(bot)
}

/// The live flow versions whose voice blocks name no bot, refused as a conflict naming them.
///
/// Read off the stored documents rather than remembered anywhere: a published version is immutable, so
/// what it says is the only thing that can answer this.
async fn refuse_a_second_bot_while_a_live_flow_names_none(
    client: &impl GenericClient,
    tenant: &TenantId,
) -> Result<()> {
    let flows = client
        .query(
            "SELECT flows.name, flow_versions.document::text
             FROM flows JOIN flow_versions
               ON flow_versions.flow_id = flows.id AND flow_versions.version = flows.live_version
             WHERE flows.tenant_id = $1::text::uuid
             ORDER BY flows.name",
            &[&tenant.as_str()],
        )
        .await?;
    let mut unnamed = Vec::new();
    for row in &flows {
        let flow: siphon_pbx_flow::model::Flow =
            crate::error::parse_stored("flow version", row.get(1))?;
        if flow
            .nodes
            .iter()
            .any(|node| voice_block_naming_no_bot(&node.block))
        {
            unnamed.push(format!("\u{201c}{}\u{201d}", row.get::<_, String>(0)));
        }
    }
    if unnamed.is_empty() {
        return Ok(());
    }
    Err(Error::Conflict(format!(
        "the live version of flow {} has a voice block that does not say which bot, which works only \
         while there is one bot to mean: publish {} with a bot chosen first, then add this one",
        unnamed.join(", "),
        if unnamed.len() == 1 { "it" } else { "them" }
    )))
}

/// Whether this block hands the caller to a bot without saying which.
fn voice_block_naming_no_bot(block: &siphon_pbx_flow::model::Block) -> bool {
    use siphon_pbx_flow::model::Block;
    match block {
        Block::VoiceBot(block) => block.bot.is_none() && block.pool.is_none(),
        Block::VoiceMenu(block) => block.bot.is_none() && block.pool.is_none(),
        // A Prepare bot block resolves its bot by the same rule, so it too stops meaning anything once
        // there are two.
        Block::PrepareVoiceBot(block) => block.bot.is_none() && block.pool.is_none(),
        _ => false,
    }
}

/// Change a bot. Given no secret it keeps the one stored.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    runs_bots: bool,
    private_networks: &PrivateNetworks,
    id: &VoiceBotId,
    settings: &VoiceBotSettings,
) -> Result<VoiceBot> {
    update_with(
        database,
        by,
        authority_of(by),
        tenant,
        key,
        runs_bots,
        private_networks,
        id,
        settings,
    )
    .await
}

/// [`update`] with the authority stated: see [`create_with`].
#[allow(clippy::too_many_arguments)]
pub(crate) async fn update_with(
    database: &Database,
    by: Actor<'_>,
    authority: SecretAuthority,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    runs_bots: bool,
    private_networks: &PrivateNetworks,
    id: &VoiceBotId,
    settings: &VoiceBotSettings,
) -> Result<VoiceBot> {
    check_id(id)?;
    let checked = checked(settings, runs_bots, private_networks)?;
    let requested_audio = voice_bot_audio::requested(settings.audio.as_ref())?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let stored = transaction
        .query_opt(
            "SELECT secret IS NOT NULL, context, media, audio::text, prepare_url, instance_domain,
                    instance_network::text[]
             FROM voice_bots
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid FOR UPDATE",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice bot"))?;
    let has_secret: bool = stored.get(0);
    let stored_context = BotContext::from_stored(stored.get(1))?;
    let stored_media = BotMedia::from_stored(stored.get(2))?;
    let stored_audio = voice_bot_audio::from_stored(stored.get(3))?;
    let stored_prepare_url: Option<String> = stored.get(4);
    let stored_instance_domain: Option<String> = stored.get(5);
    let stored_instance_network: Vec<String> = stored.get(6);
    // Checked under the preset the bot ends up on, with the settings it ends up with: one rule (the
    // canceller's posture) turns on both, so changing the preset alone can make stored settings unrunnable.
    voice_bot_audio::check(
        settings.media.unwrap_or(stored_media),
        &requested_audio.unwrap_or(stored_audio),
    )?;
    // The operator may let organisations use only the bot it provides; then a bot of their own is kept but
    // not used, and its audio is the operator's decision as much as adding one is. Only a change is refused,
    // so a console that sends the settings back unchanged can still rename the bot.
    if requested_audio.is_some_and(|audio| audio != stored_audio) {
        crate::deployment_voice_bot::refuse_unless_organisations_may_add_bots(&transaction).await?;
    }
    let context = settings.context.unwrap_or(stored_context);
    // The secret travels the other way, from the bot to us, so moving the endpoint hands it to nobody.
    // But the endpoint is where the audio of every call the bot serves is streamed, and one rule for every
    // record holding a secret is one rule nobody has to reason about per record: a bot holding one is the
    // organisation's alone to change.
    authority.may_write(
        "the voice bot",
        has_secret,
        settings.secret.is_some(),
        false,
    )?;
    // A secret submitted with this write signs the post as much as one already stored does.
    let signed = has_secret
        || matches!(
            &checked,
            Checked::Endpoint {
                secret: Some(_),
                ..
            }
        );
    let (prepare_url, instance_domain, instance_network) = settled_prepare(
        checked.kind(),
        settings,
        (
            stored_prepare_url.as_deref(),
            stored_instance_domain.as_deref(),
            &stored_instance_network,
        ),
        signed,
        private_networks,
    )?;
    may_change_a_disclosure(
        authority,
        context != stored_context || prepare_url != stored_prepare_url,
    )?;
    let (endpoint, roles) = match &checked {
        Checked::Endpoint { endpoint, .. } => (Some(endpoint.as_str()), None),
        Checked::Hosted { roles, .. } => (None, Some(roles)),
    };
    // Whether the stored secret stays, and what replaces it otherwise.
    //
    // **A bot turned from an endpoint one into a hosted one loses its secret**, and has to: a hosted bot
    // holds none, the database refuses to store one on it, and a secret kept "in case" would be a
    // credential nobody could see, nobody could rotate and nothing would use. Turning it back needs a new
    // one, which is right — a secret that was written down somewhere while the bot was not using it is not
    // a secret any more.
    let (keep, sealed) = match (&checked, has_secret) {
        (
            Checked::Endpoint {
                secret: Some(secret),
                ..
            },
            _,
        ) => (false, Some(seal_secret(sealing_key(key)?, id, secret)?)),
        (Checked::Endpoint { secret: None, .. }, true) => (true, None),
        (Checked::Endpoint { secret: None, .. }, false) => (false, None),
        (Checked::Hosted { .. }, _) => (false, None),
    };
    if let Some(roles) = roles {
        refuse_a_role_that_cannot_do_the_job(&transaction, tenant, roles).await?;
    }
    let speech_to_text =
        roles.and_then(|roles| roles.speech_to_text.configured().map(AiModelId::as_str));
    let local_speech_to_text = roles.and_then(|roles| roles.speech_to_text.local());
    let voice = roles.and_then(|roles| roles.text_to_speech.configured().map(AiVoiceId::as_str));
    let local_voice = roles.and_then(|roles| roles.text_to_speech.local());
    transaction
        .execute(
            "UPDATE voice_bots SET name = $3, kind = $4, endpoint = $5,
                 secret = CASE WHEN $6::boolean THEN secret ELSE $7::bytea END,
                 language_model_id = $8::text::uuid, speech_to_text_id = $9::text::uuid,
                 local_speech_to_text = $10, voice_id = $11::text::uuid, local_voice = $12,
                 context = $13, media = COALESCE($14, media),
                 audio = COALESCE($15::text::jsonb, audio), prepare_url = $16,
                 instance_domain = $17, instance_network = $18::text[]::cidr[], updated_at = now()
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[
                &tenant.as_str(),
                &id.as_str(),
                &checked.name(),
                &checked.kind().as_str(),
                &endpoint,
                &keep,
                &sealed,
                &roles.map(|roles| roles.language_model.as_str()),
                &speech_to_text,
                &local_speech_to_text,
                &voice,
                &local_voice,
                &context.as_str(),
                &settings.media.map(BotMedia::as_str),
                &requested_audio.map(|audio| audio.to_json().to_string()),
                &prepare_url,
                &instance_domain,
                &instance_network,
            ],
        )
        .await
        .map_err(name_taken(checked.name()))?;
    let bot = fetch(&transaction, tenant, id).await?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "voice_bot.updated",
        &bot.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(bot)
}

/// Refuse a change to what a bot is told about its calls unless `authority` is the organisation's own, or a
/// token that holds the scope for an organisation's bots. Same rule as [`Actor`]'s, with the authority stated.
fn may_change_a_disclosure(authority: SecretAuthority, changes: bool) -> Result<()> {
    match (authority, changes) {
        (SecretAuthority::Granted, _) | (_, false) => Ok(()),
        (SecretAuthority::ClosedInAView | SecretAuthority::WithoutTheScope(_), true) => {
            Err(Error::DisclosureInAView)
        }
    }
}

pub use crate::trunks::Written;

/// The id of the organisation's bot named `name`, if it has one.
async fn id_by_name(
    client: &impl GenericClient,
    tenant: &TenantId,
    name: &str,
) -> Result<Option<VoiceBotId>> {
    Ok(client
        .query_opt(
            "SELECT id::text FROM voice_bots WHERE tenant_id = $1::text::uuid AND name = $2",
            &[&tenant.as_str(), &name],
        )
        .await?
        .map(|row| VoiceBotId::new(row.get::<_, String>(0))))
}

/// Set the organisation's bot named `name` to exactly `settings`: create it when there is none, change it
/// when there is. Idempotent by the name, which is unique per organisation. Never renames: `settings.name`
/// has to be `name`, or the request is [`Error::Invalid`].
///
/// `create_with` and `update_with` composed, with their checks, sealing and audit entries, not a second
/// write. **A bot of another name already there is a conflict** (the one-bot rule): one provisioned bot per
/// organisation keeps a voice block that names none meaning that bot.
#[allow(clippy::too_many_arguments)]
pub async fn put_by_name(
    database: &Database,
    by: Actor<'_>,
    authority: SecretAuthority,
    tenant: &TenantId,
    key: Option<&MasterKey>,
    runs_bots: bool,
    private_networks: &PrivateNetworks,
    name: &str,
    settings: &VoiceBotSettings,
) -> Result<(VoiceBot, Written)> {
    let name = clean_name("voice bot", name)?;
    if clean_name("voice bot", &settings.name)? != name {
        return Err(Error::Invalid(format!(
            "the voice bot in the body is named {:?}, not {name:?} as the address says: this address sets the bot it names and never renames one",
            settings.name.trim()
        )));
    }
    for _ in 0..2 {
        let existing = {
            let connection = database.get().await?;
            id_by_name(&*connection, tenant, &name).await?
        };
        if let Some(id) = existing {
            match update_with(
                database,
                by,
                authority,
                tenant,
                key,
                runs_bots,
                private_networks,
                &id,
                settings,
            )
            .await
            {
                Ok(bot) => return Ok((bot, Written::Updated)),
                Err(Error::NotFound(_)) => continue,
                Err(error) => return Err(error),
            }
        }
        match create_with(
            database,
            by,
            authority,
            Only::Required,
            tenant,
            key,
            runs_bots,
            private_networks,
            settings,
        )
        .await
        {
            Ok(bot) => return Ok((bot, Written::Created)),
            Err(Error::Conflict(message)) => {
                let taken = {
                    let connection = database.get().await?;
                    id_by_name(&*connection, tenant, &name).await?
                };
                if taken.is_none() {
                    return Err(Error::Conflict(message));
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(Error::Conflict(format!(
        "a voice bot named {name:?} was being created and deleted at the same time; send the request again"
    )))
}

/// Remove a bot and its secret.
///
/// **Refused while any flow names it**, draft or live version, and the refusal says which — the same guard a
/// prompt, a queue and a schedule have. A published version is immutable, so a bot deleted out from under
/// one could never be put back into it, and every call reaching that block would take its unavailable port
/// with nothing on the canvas saying why. Resolving it to another bot instead is the one answer that is not
/// defensible: the flow says which bot, and a call that reached a different one would be worse than a call
/// that reached none.
///
/// A voice block that names **no** bot holds no reference, so it does not stand in the way. Deleting the
/// last bot an organisation has therefore leaves such a block taking its unavailable port, which is exactly
/// what removing the bot has always meant and what the validator warns about.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(
        &transaction,
        tenant,
        Reference::VoiceBot(&siphon_pbx_flow::ids::VoiceBotId::from(id.as_str())),
        "voice bot",
    )
    .await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM voice_bots WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice bot"))?
        .get(0);
    audit::record(&transaction, Some(tenant), by, "voice_bot.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}

/// How one of the organisation's bots is to be reached, for the handover that dials it. On the call's
/// path, so it is one query and no more.
///
/// The secret is deliberately **not** read here. Only [`authentication`] opens it, and its only caller is
/// the route a bot's own report arrives on — so the master key is touched where a credential is being
/// checked and nowhere near the code that answers a call. The same goes for a hosted bot's provider keys:
/// this says only *that* the call goes to the runtime, and the runtime asks for the rest itself.
///
/// **The bot the deployment's operator provides is reached here too**, when the organisation has no bot of
/// that id: `choose_voice_bot` hands a block naming none to it in an organisation with none of its own, and
/// the call goes to it the way it would go to one of the organisation's. Its id is a random uuid like every
/// bot's, so it can never be mistaken for one of theirs.
///
/// `None` where neither the organisation nor the operator has such a bot. Which bot to ask for is settled
/// before this is called, by `siphon_pbx_flow::directory::choose_voice_bot`, so a `None` here is a bot
/// deleted between the call starting and reaching its voice block rather than a question this function
/// answers.
pub async fn reach(
    database: &Database,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<Option<Reached>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT kind, endpoint, context, media, audio::text FROM voice_bots
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
    else {
        return crate::deployment_voice_bot::reach(&*connection, id).await;
    };
    let context = BotContext::from_stored(row.get(2))?;
    let media = BotMedia::from_stored(row.get(3))?;
    let audio = voice_bot_audio::from_stored(row.get(4))?;
    let reach = match BotKind::from_stored(row.get(0))? {
        BotKind::Hosted => Reach::HostedRuntime,
        BotKind::Endpoint => {
            let endpoint: Option<String> = row.get(1);
            let endpoint = endpoint.ok_or(Error::Corrupt {
                what: "voice bot",
                reason: "it is reached at an endpoint and has none".to_owned(),
            })?;
            Reach::At(Endpoint::parse(&endpoint)?)
        }
    };
    Ok(Some(Reached {
        reach,
        context,
        media,
        audio,
    }))
}

/// How one bot is reached, and how much of a call it is to be told: read together, in the one query the
/// call's path pays for a voice block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reached {
    pub reach: Reach,
    pub context: BotContext,
    /// Which media profile the hand-over names: see [`crate::voice_bot_media`].
    pub media: BotMedia,
    /// The settings the hand-over sends beside that profile as `media_flags`: see
    /// [`crate::voice_bot_audio`].
    pub audio: AudioSettings,
}

/// Which credential authorises reading and reporting on one of this bot's sessions.
///
/// **Which bot is asked for is the whole of the cross-bot refusal.** A session is minted for one bot, and
/// this is called with that bot's id, so another bot's secret is compared against a value it does not
/// equal and the report is refused. Nothing widens to "any secret of this organisation", and nothing
/// widens to "the runtime's token opens anything" either: a hosted bot is the only one that answers
/// [`BotAuthentication::TheRuntime`].
///
/// **A session minted for the operator's bot is authenticated by the operator's bot's secret**, found by the
/// same id when the organisation has no bot of it, and by nothing else: the organisation's own bot secrets
/// are never compared for it, and its secret is never compared for one of theirs.
///
/// `None` where neither the organisation nor the operator has such a bot.
pub async fn authentication(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<Option<BotAuthentication>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT kind, secret FROM voice_bots
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
    else {
        return Ok(
            crate::deployment_voice_bot::authentication(&*connection, key, id)
                .await?
                .map(BotAuthentication::Secret),
        );
    };
    if BotKind::from_stored(row.get(0))? == BotKind::Hosted {
        return Ok(Some(BotAuthentication::TheRuntime));
    }
    let Some(sealed) = row.get::<_, Option<Vec<u8>>>(1) else {
        return Ok(Some(BotAuthentication::NoSecret));
    };
    let opened = seal::open(
        sealing_key(key)?,
        &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
        &sealed,
    )
    .map_err(|error| Error::Corrupt {
        what: "bot secret",
        reason: format!("it will not open: {error}"),
    })?;
    Ok(Some(BotAuthentication::Secret(BotSecret::new(
        String::from_utf8(opened).map_err(|_| Error::Corrupt {
            what: "bot secret",
            reason: "it is not text".to_owned(),
        })?,
    ))))
}

/// What a bot is told about a call before it is answered, and how: the address that is posted to, the
/// secret that signs the post, and the name its instance addresses must be under.
///
/// Read from the stored row on every use rather than copied into a call, so a secret removed or an address
/// changed after a flow was published is what the next call sees.
#[derive(Debug, Clone)]
pub struct PrepareSettings {
    /// Whether the bot is the deployment's own runtime, which is told everything when the media connection
    /// opens and so has no prepare step.
    pub hosted: bool,
    /// Where the call's brief is posted, as stored. Not trusted: checked again by [`check_prepare_url`]
    /// immediately before every send.
    pub prepare_url: Option<String>,
    /// How far a `connect` address the bot names is trusted.
    pub instance_domain: Option<InstanceDomain>,
    /// The networks within which a `connect` address written as an IP is trusted.
    pub instance_network: InstanceNetwork,
    /// The bot's secret, which signs the post and is never sent.
    pub secret: Option<BotSecret>,
}

impl PrepareSettings {
    /// Settings from the stored columns. An instance domain that no longer parses is corrupt, not absent:
    /// treating it as none would quietly refuse every `connect` the bot names.
    pub(crate) fn from_stored(
        hosted: bool,
        prepare_url: Option<String>,
        instance_domain: Option<String>,
        instance_network: Vec<String>,
        secret: Option<BotSecret>,
    ) -> Result<Self> {
        Ok(Self {
            hosted,
            prepare_url,
            instance_domain: instance_domain
                .map(|domain| InstanceDomain::parse(&domain))
                .transpose()
                .map_err(|error| Error::Corrupt {
                    what: "voice bot",
                    reason: format!("its instance domain does not read back: {error}"),
                })?,
            instance_network: InstanceNetwork::from_stored(&instance_network)?,
            secret,
        })
    }
}

/// How one bot is told about a call before it is answered, for the bot a session was minted for.
///
/// The organisation's own bot, or the deployment's when the organisation has none of that id, found the way
/// [`authentication`] finds them. `None` where neither exists. The secret is opened here, so the only
/// callers are the one that signs a post and the route that checks what the bot says back.
pub async fn prepare_settings(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<Option<PrepareSettings>> {
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            "SELECT kind, secret, prepare_url, instance_domain, instance_network::text[] FROM voice_bots
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
    else {
        return crate::deployment_voice_bot::prepare_settings(&*connection, key, id).await;
    };
    let hosted = BotKind::from_stored(row.get(0))? == BotKind::Hosted;
    let secret = match row.get::<_, Option<Vec<u8>>>(1) {
        Some(sealed) => Some(BotSecret::new(
            String::from_utf8(
                seal::open(
                    sealing_key(key)?,
                    &Context::new(SEALED_TABLE, SEALED_COLUMN, id.as_str()),
                    &sealed,
                )
                .map_err(|error| Error::Corrupt {
                    what: "bot secret",
                    reason: format!("it will not open: {error}"),
                })?,
            )
            .map_err(|_| Error::Corrupt {
                what: "bot secret",
                reason: "it is not text".to_owned(),
            })?,
        )),
        None => None,
    };
    Ok(Some(PrepareSettings::from_stored(
        hosted,
        row.get(2),
        row.get(3),
        row.get(4),
        secret,
    )?))
}

/// The columns [`runtime_configuration`] reads, in its order. Every provider's sealed key is in here, so
/// the only caller is the route that serves a brief to the deployment's own runtime.
const RUNTIME_COLUMNS: &str = "voice_bots.kind,
     language_model_provider.id::text, language_model_provider.kind,
     language_model_provider.base_url, language_model_provider.api_key, language_model.model,
     speech_to_text_provider.id::text, speech_to_text_provider.kind,
     speech_to_text_provider.base_url, speech_to_text_provider.api_key, speech_to_text.model,
     speech_to_text.language, voice_bots.local_speech_to_text,
     voice_provider.id::text, voice_provider.kind, voice_provider.base_url, voice_provider.api_key,
     voice.model, voice.voice, voice_bots.local_voice";

/// One role of the brief, from a run of columns starting at `provider`: the provider's id, kind, base URL
/// and sealed key, then the model.
/// Shared with [`crate::transcribers`], whose hosted kind builds the same role out of the same columns in
/// the same order: one reader for the shape, so a key opened for a bot and a key opened for a transcriber
/// cannot come to differ in how they are read.
pub(crate) fn runtime_role_from_row(
    row: &Row,
    key: Option<&MasterKey>,
    provider: usize,
) -> Result<RuntimeRole> {
    let provider_id = AiProviderId::new(row.get::<_, String>(provider));
    let kind = ProviderKind::from_stored(row.get(provider + 1))?;
    let sealed: Option<Vec<u8>> = row.get(provider + 3);
    Ok(RuntimeRole {
        dialect: RuntimeDialect::from(kind),
        // The base URL as stored, not rebuilt from the host: rebuilding would drop a port and a path
        // prefix, and a self-hosted endpoint is usually reached by both.
        base_url: Some(row.get(provider + 2)),
        model: row.get(provider + 4),
        voice: None,
        language: None,
        api_key: opened_api_key(key, &provider_id, sealed)?
            .map(|opened| RuntimeKey(opened.as_str().to_owned())),
    })
}

/// A role the runtime loads into its own process: no address, no key, nothing leaving the machine.
pub(crate) fn local_runtime_role(model: String) -> RuntimeRole {
    RuntimeRole {
        dialect: RuntimeDialect::Local,
        base_url: None,
        model,
        voice: None,
        language: None,
        api_key: None,
    }
}

/// Everything the deployment's voice runtime needs to hold one conversation with this bot, with each
/// provider's key opened under the master key.
///
/// **This is the only place a provider key is put into something that can be serialized, and its lifetime
/// is one HTTP response.** It is called from the route that serves a call's brief, once the presented
/// credential has been checked against the runtime's token, and the value is dropped when that response
/// is written. Nothing stores it: the session store holds the block's instructions and the call's
/// identifier and has never held a credential.
///
/// Refused for a bot somebody else runs. That is not a courtesy — it is the rule that an endpoint bot is
/// never handed this organisation's credentials, stated where the credentials are read.
pub async fn runtime_configuration(
    database: &Database,
    key: Option<&MasterKey>,
    tenant: &TenantId,
    id: &VoiceBotId,
) -> Result<HostedRuntime> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT {RUNTIME_COLUMNS} {FROM}
                 WHERE voice_bots.tenant_id = $1::text::uuid AND voice_bots.id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("voice bot"))?;
    if BotKind::from_stored(row.get(0))? != BotKind::Hosted {
        return Err(Error::Conflict(
            "that voice bot is one somebody else runs, so it holds its own credentials and is not given this organisation's".to_owned(),
        ));
    }
    let language_model = runtime_role_from_row(&row, key, 1)?;
    let speech_to_text = match row.get::<_, Option<String>>(12) {
        Some(local) => local_runtime_role(local),
        None => {
            let mut role = runtime_role_from_row(&row, key, 6)?;
            role.language = row.get(11);
            role
        }
    };
    let text_to_speech = match row.get::<_, Option<String>>(19) {
        Some(local) => local_runtime_role(local),
        None => {
            let mut role = runtime_role_from_row(&row, key, 13)?;
            role.voice = row.get(18);
            role
        }
    };
    Ok(HostedRuntime {
        speech_to_text,
        language_model,
        text_to_speech,
    })
}

/// The bots of `tenant` whose brief would name the model or voice `id`, by name.
///
/// Read before a model or a voice is deleted, so the refusal names the bots that would stop working
/// instead of surfacing a foreign-key error. The constraints are still there behind this, for two
/// administrators racing between the check and the delete.
pub async fn using(
    client: &impl GenericClient,
    tenant: &TenantId,
    id: &str,
) -> Result<Vec<String>> {
    if !is_uuid(id) {
        return Ok(Vec::new());
    }
    Ok(client
        .query(
            "SELECT name FROM voice_bots
             WHERE tenant_id = $1::text::uuid
               AND $2::text::uuid IN (language_model_id, speech_to_text_id, voice_id)
             ORDER BY name",
            &[&tenant.as_str(), &id],
        )
        .await?
        .iter()
        .map(|row| row.get::<_, String>(0))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invalid_message<T: fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// The default: everything off, which is an endpoint bot with no address, so each test says only what
    /// it is about.
    fn bare() -> VoiceBotSettings {
        VoiceBotSettings {
            name: "Assistant".to_owned(),
            kind: None,
            endpoint: None,
            secret: None,
            language_model: None,
            speech_to_text: None,
            local_speech_to_text: None,
            voice: None,
            local_voice: None,
            context: None,
            media: None,
            audio: None,
            prepare_url: None,
            instance_domain: None,
            instance_network: None,
        }
    }

    fn settings(endpoint: &str, secret: Option<&str>) -> VoiceBotSettings {
        VoiceBotSettings {
            endpoint: Some(endpoint.to_owned()),
            secret: secret.map(BotSecret::new),
            ..bare()
        }
    }

    /// A uuid that is one, so `is_uuid` and the column cast both accept it.
    fn identifier(last: u8) -> String {
        format!("aaaaaaaa-0000-4000-8000-0000000000{last:02}")
    }

    /// A hosted bot with every role configured.
    fn hosted() -> VoiceBotSettings {
        VoiceBotSettings {
            kind: Some(BotKind::Hosted),
            language_model: Some(AiModelId::new(identifier(1))),
            speech_to_text: Some(AiModelId::new(identifier(2))),
            voice: Some(AiVoiceId::new(identifier(3))),
            ..bare()
        }
    }

    /// `checked` on a deployment that runs bots, which is what the hosted tests are about.
    fn checked_here(settings: &VoiceBotSettings) -> Result<Checked> {
        checked(settings, true, &PrivateNetworks::none())
    }

    fn domain(text: &str) -> InstanceDomain {
        InstanceDomain::parse(text).expect("an instance domain")
    }

    #[test]
    fn an_instance_domain_covers_itself_and_what_is_under_it_on_a_label_boundary() {
        let bots = domain("bots.example.com");
        assert!(bots.covers("bots.example.com"));
        assert!(bots.covers("a.bots.example.com"));
        assert!(bots.covers("a.b.bots.example.com"));
        // Ends in the same characters, is not under the name.
        assert!(!bots.covers("evilbots.example.com"));
        assert!(!bots.covers("xbots.example.com"));
        assert!(!bots.covers("example.com"));
        assert!(!bots.covers("com"));
        assert!(!bots.covers("bots.example.com.evil.test"));
        assert!(!bots.covers("bots.example.invalid"));
        // The name with something in front that is not a label.
        assert!(!bots.covers(".bots.example.com"));
        assert!(!bots.covers("a..bots.example.com"));
        assert!(!bots.covers(""));
        assert!(!bots.covers("."));
    }

    #[test]
    fn an_instance_domain_ignores_case_and_one_trailing_dot_in_the_host() {
        let bots = domain("bots.example.com");
        assert!(bots.covers("BOTS.Example.COM"));
        assert!(bots.covers("A.Bots.Example.Com"));
        assert!(bots.covers("bots.example.com."));
        assert!(bots.covers("a.bots.example.com."));
        assert!(!bots.covers("bots.example.com.."));
        // Folded when parsed, so a stored one is always lower case.
        assert_eq!(domain("Bots.Example.COM").as_str(), "bots.example.com");
    }

    #[test]
    fn an_instance_domain_never_covers_an_ip_address_or_anything_that_is_not_a_host() {
        let bots = domain("bots.example.com");
        for not_a_host in [
            "192.0.2.7",
            "127.0.0.1",
            "[::1]",
            "::1",
            "[2001:db8::1]",
            "2001:db8::1",
            "bots.example.com:443",
            "bots.example.com/path",
            "user@bots.example.com",
            "bots.example.com?x",
            "*.bots.example.com",
            "a.bots.example.com#x",
            "a b.bots.example.com",
        ] {
            assert!(!bots.covers(not_a_host), "{not_a_host:?} was covered");
        }
        // The positive control: the same domain does cover a plain host under it.
        assert!(bots.covers("a.bots.example.com"));
    }

    #[test]
    fn an_instance_domain_is_a_bare_name_of_at_least_two_labels() {
        for refused in [
            "",
            "   ",
            "com",
            "localhost",
            "https://bots.example.com",
            "bots.example.com:8443",
            "bots.example.com/path",
            "*.bots.example.com",
            "*",
            ".bots.example.com",
            "bots.example.com.",
            "bots..example.com",
            "-bots.example.com",
            "bots-.example.com",
            "bo ts.example.com",
            "bots_1.example.com",
            "b\u{fc}cher.example.com",
            "192.0.2.7",
            "bots.example.123",
        ] {
            assert!(
                InstanceDomain::parse(refused).is_err(),
                "{refused:?} was accepted"
            );
        }
        let long_label = format!("{}.example.com", "a".repeat(64));
        assert!(InstanceDomain::parse(&long_label).is_err());
        let long_name = format!("{}.com", vec!["a".repeat(60); 5].join("."));
        assert!(long_name.len() > MAX_INSTANCE_DOMAIN);
        assert!(InstanceDomain::parse(&long_name).is_err());
        // The controls: the shapes that are accepted.
        for accepted in [
            "bots.example.com",
            "example.com",
            "a-b.example.co.uk",
            "xn--bcher-kva.example.com",
            "1bots.example.com",
        ] {
            assert!(
                InstanceDomain::parse(accepted).is_ok(),
                "{accepted:?} was refused"
            );
        }
    }

    #[test]
    fn a_prepare_url_is_https_anywhere_or_plain_http_only_to_loopback_or_a_named_private_network() {
        let none = PrivateNetworks::none();
        let private = PrivateNetworks::parse(&["10.0.0.0/8"]).expect("networks");
        for refused in [
            "http://bot.example.com/prepare",
            "http://192.0.2.7/prepare",
            "http://10.1.2.3/prepare",
            "ftp://bot.example.com/prepare",
            "bot.example.com/prepare",
            "wss://bot.example.com/prepare",
            "https://",
            "https://user:pass@bot.example.com/prepare",
            "https://bot.example.com/prepare?token=1",
            "https://bot.example.com/prepare#part",
            "https://bot.example.com/pre pare",
        ] {
            assert!(
                check_prepare_url(refused, &none, true).is_err(),
                "{refused:?} was accepted"
            );
        }
        // The controls: the same paths over what is allowed.
        for accepted in [
            "https://bot.example.com/prepare",
            "https://bot.example.com:8443/prepare",
            "http://127.0.0.1:9001/prepare",
            "http://[::1]:9001/prepare",
        ] {
            assert_eq!(
                check_prepare_url(accepted, &none, true).expect("accepted"),
                accepted
            );
        }
        assert!(check_prepare_url("http://10.1.2.3/prepare", &private, true).is_ok());
        assert!(check_prepare_url("http://192.0.2.7/prepare", &private, true).is_err());
        let long = format!("https://bot.example.com/{}", "p".repeat(MAX_PREPARE_URL));
        let message = invalid_message(check_prepare_url(&long, &none, true));
        assert!(message.contains("at most"), "{message}");
        // Worded for what is posted, not for a recording's receiver.
        let message = invalid_message(check_prepare_url("http://bot.example.com/p", &none, true));
        assert!(message.contains("brief"), "{message}");
        assert!(!message.contains("recorded"), "{message}");
    }

    #[test]
    fn a_bot_with_no_secret_may_be_posted_to_only_on_loopback_or_a_named_private_network() {
        let none = PrivateNetworks::none();
        let private = PrivateNetworks::parse(&["10.0.0.0/8"]).expect("networks");
        let message = invalid_message(check_prepare_url(
            "https://bot.example.com/prepare",
            &none,
            false,
        ));
        assert!(message.contains("no signature"), "{message}");
        assert!(check_prepare_url("https://192.0.2.7/prepare", &none, false).is_err());
        assert!(check_prepare_url("https://10.1.2.3/prepare", &none, false).is_err());
        assert!(check_prepare_url("http://127.0.0.1:9001/prepare", &none, false).is_ok());
        assert!(check_prepare_url("http://10.1.2.3/prepare", &private, false).is_ok());
        assert!(check_prepare_url("https://10.1.2.3/prepare", &private, false).is_ok());
        // The positive control: the same public address is fine once the post can be signed.
        assert!(check_prepare_url("https://bot.example.com/prepare", &none, true).is_ok());
    }

    fn with_prepare(prepare_url: Option<&str>, instance_domain: Option<&str>) -> VoiceBotSettings {
        VoiceBotSettings {
            prepare_url: prepare_url.map(str::to_owned),
            instance_domain: instance_domain.map(str::to_owned),
            ..settings("wss://bot.example.com/s", Some("a-long-enough-secret"))
        }
    }

    fn settle(
        settings: &VoiceBotSettings,
        stored: (Option<&str>, Option<&str>),
        signed: bool,
    ) -> Result<(Option<String>, Option<String>)> {
        settled_prepare(
            BotKind::Endpoint,
            settings,
            (stored.0, stored.1, &[]),
            signed,
            &PrivateNetworks::none(),
        )
        .map(|(prepare_url, instance_domain, _)| (prepare_url, instance_domain))
    }

    #[test]
    fn absent_keeps_the_stored_prepare_settings_and_an_empty_string_clears_them() {
        let stored = (
            Some("https://bot.example.com/prepare"),
            Some("bots.example.com"),
        );
        let kept = settle(&with_prepare(None, None), stored, true).expect("kept");
        assert_eq!(
            kept,
            (
                Some("https://bot.example.com/prepare".to_owned()),
                Some("bots.example.com".to_owned())
            )
        );
        let cleared = settle(&with_prepare(Some(" "), Some("")), stored, true).expect("cleared");
        assert_eq!(cleared, (None, None));
        let replaced = settle(
            &with_prepare(
                Some("https://other.example.com/p"),
                Some("Other.Example.com"),
            ),
            stored,
            true,
        )
        .expect("replaced");
        assert_eq!(
            replaced,
            (
                Some("https://other.example.com/p".to_owned()),
                Some("other.example.com".to_owned())
            )
        );
        // A new bot has nothing stored, so absent is none.
        assert_eq!(
            settle(&with_prepare(None, None), (None, None), true).expect("none"),
            (None, None)
        );
    }

    #[test]
    fn a_hosted_bot_takes_neither_prepare_setting_and_drops_what_it_had() {
        let hosted_with = |prepare_url, instance_domain| VoiceBotSettings {
            prepare_url,
            instance_domain,
            ..hosted()
        };
        let settle_hosted = |settings: &VoiceBotSettings| {
            settled_prepare(
                BotKind::Hosted,
                settings,
                (
                    Some("https://bot.example.com/p"),
                    Some("bots.example.com"),
                    &["10.0.0.0/24".to_owned()],
                ),
                false,
                &PrivateNetworks::none(),
            )
            .map(|(prepare_url, instance_domain, instance_network)| {
                assert!(instance_network.is_empty());
                (prepare_url, instance_domain)
            })
        };
        let message = invalid_message(settle_hosted(&hosted_with(
            Some("https://bot.example.com/p".to_owned()),
            None,
        )));
        assert!(message.contains("prepare URL"), "{message}");
        let message = invalid_message(settle_hosted(&hosted_with(
            None,
            Some("bots.example.com".to_owned()),
        )));
        assert!(message.contains("instance domain"), "{message}");
        // The control: left out or empty, it is accepted, and what was stored goes.
        assert_eq!(
            settle_hosted(&hosted_with(None, None)).expect("settled"),
            (None, None)
        );
        assert_eq!(
            settle_hosted(&hosted_with(Some(String::new()), Some(String::new()))).expect("settled"),
            (None, None)
        );
        // And the same two values are fine on a bot somebody else runs.
        assert!(
            settle(
                &with_prepare(Some("https://bot.example.com/p"), Some("bots.example.com")),
                (None, None),
                true
            )
            .is_ok()
        );
    }

    #[test]
    fn a_secret_submitted_with_the_write_lets_a_public_prepare_url_through() {
        let message = invalid_message(settle(
            &with_prepare(Some("https://bot.example.com/prepare"), None),
            (None, None),
            false,
        ));
        assert!(message.contains("no signature"), "{message}");
        assert!(
            settle(
                &with_prepare(Some("https://bot.example.com/prepare"), None),
                (None, None),
                true
            )
            .is_ok()
        );
    }

    #[test]
    fn an_endpoint_keeps_its_port_and_path_and_loses_its_trailing_slashes() {
        let parsed = Endpoint::parse("  wss://bot.example.com/stream/  ").expect("an endpoint");
        assert_eq!(parsed.as_str(), "wss://bot.example.com/stream");
        assert_eq!(parsed.host(), "bot.example.com");
        let loopback = Endpoint::parse("ws://127.0.0.1:9001/stream").expect("an endpoint");
        assert_eq!(loopback.as_str(), "ws://127.0.0.1:9001/stream");
        assert_eq!(loopback.host(), "127.0.0.1");
        let ipv6 = Endpoint::parse("ws://[::1]:9001").expect("an endpoint");
        assert_eq!(ipv6.as_str(), "ws://[::1]:9001");
        assert_eq!(ipv6.host(), "[::1]");
    }

    #[test]
    fn an_endpoint_that_is_not_one_is_refused_and_the_refusal_says_what_to_give() {
        for refused in [
            "",
            "bot.example.com",
            "http://bot.example.com",
            "https://bot.example.com",
            "wss://",
            "wss:///stream",
            "wss://bot.example.com/stream?call=1",
            "wss://bot.example.com/stream#part",
            "wss://bot example.com",
            "wss://user:secret@bot.example.com",
        ] {
            assert!(
                Endpoint::parse(refused).is_err(),
                "{refused:?} was accepted"
            );
        }
        let message = invalid_message(Endpoint::parse("bot.example.com"));
        assert!(message.contains("wss://"), "{message}");
    }

    #[test]
    fn an_endpoint_with_a_brace_is_refused_because_the_engine_reads_it_as_a_placeholder() {
        // Not cosmetic: siphon-sip expands {call_id} and three others in the address it dials and
        // refuses the whole call on one it does not know, so a typo here is every call unanswered.
        let message = invalid_message(Endpoint::parse("ws://127.0.0.1:9001/{callid}"));
        assert!(message.contains("placeholder"), "{message}");
        assert!(Endpoint::parse("ws://127.0.0.1:9001/callid").is_ok());
    }

    #[test]
    fn a_callers_voice_may_cross_tls_or_loopback_and_nothing_else() {
        let protected = |uri: &str| Endpoint::parse(uri).expect("an endpoint").is_protected();
        assert!(protected("wss://bot.example.com/stream"));
        assert!(protected("ws://127.0.0.1:9001"));
        assert!(protected("ws://127.1.2.3:9001"));
        assert!(protected("ws://[::1]:9001"));
        assert!(!protected("ws://bot.example.com/stream"));
        assert!(!protected("ws://192.0.2.7:9001"));
        // A name that usually resolves to loopback is still a name.
        assert!(!protected("ws://localhost:9001"));
    }

    #[test]
    fn a_plain_endpoint_that_is_not_loopback_is_refused_whether_or_not_there_is_a_secret() {
        // The refusal is about the caller's audio, not about the credential: a bot reached in the clear
        // is refused even with no secret at all, which is what tells this rule from the provider one.
        for secret in [None, Some("a-long-enough-secret")] {
            let message =
                invalid_message(checked_here(&settings("ws://bot.example.com/s", secret)));
            assert!(message.contains("clear text"), "{message}");
            assert!(
                !message.contains("a-long-enough-secret"),
                "the secret leaks into {message}"
            );
        }
        // The control: the same shapes that are allowed.
        assert!(
            checked_here(&settings(
                "wss://bot.example.com/s",
                Some("a-long-enough-secret")
            ))
            .is_ok()
        );
        assert!(
            checked_here(&settings(
                "ws://127.0.0.1:9001/s",
                Some("a-long-enough-secret")
            ))
            .is_ok()
        );
        assert!(checked_here(&settings("ws://127.0.0.1:9001/s", None)).is_ok());
    }

    #[test]
    fn a_secret_is_long_printable_and_never_repeated_in_a_refusal() {
        assert!(checked_secret(None).expect("checked").is_none());
        assert!(
            checked_secret(Some(&BotSecret::new("")))
                .expect("checked")
                .is_none()
        );
        let short = invalid_message(checked_secret(Some(&BotSecret::new("tooshort"))));
        assert!(short.contains("at least"), "{short}");
        assert!(!short.contains("tooshort"), "the secret leaks into {short}");
        let spaced = invalid_message(checked_secret(Some(&BotSecret::new(
            "two secrets pasted together",
        ))));
        assert!(spaced.contains("check what was pasted"), "{spaced}");
        // A line ending from a copy is trimmed off; everything else is kept.
        let pasted = checked_secret(Some(&BotSecret::new("  a-long-enough-secret\n")))
            .expect("checked")
            .expect("a secret");
        assert!(pasted.matches("a-long-enough-secret"));
        let long = "s".repeat(MAX_SECRET_CHARS + 1);
        assert!(checked_secret(Some(&BotSecret::new(long))).is_err());
    }

    #[test]
    fn a_secret_matches_only_itself_and_its_debug_says_nothing_of_it() {
        let secret = BotSecret::new("do-not-print-me-either");
        assert!(secret.matches("do-not-print-me-either"));
        assert!(!secret.matches("do-not-print-me-eithe"));
        assert!(!secret.matches("do-not-print-me-eitherr"));
        assert!(!secret.matches(""));
        assert_eq!(format!("{secret:?}"), "BotSecret(..)");
        let debug = format!(
            "{:?}",
            settings("wss://bot.example.com", Some("do-not-print-me-either"))
        );
        assert!(
            !debug.contains("do-not-print-me-either"),
            "the secret leaks into {debug}"
        );
    }

    #[test]
    fn the_address_the_engine_dials_carries_the_engines_own_placeholder_and_the_calls_token() {
        let endpoint = Endpoint::parse("wss://bot.example.com/stream").expect("an endpoint");
        let session = crate::voice_sessions::SessionToken::new("0123456789abcdef");
        let dialled = endpoint.for_call(session.as_str());
        assert_eq!(
            dialled,
            "wss://bot.example.com/stream?call={call_id}&session=0123456789abcdef"
        );
        // `{call_id}` is left for siphon-sip: it expands it against the A-leg's SIP Call-ID, which is
        // what every call record and capture is keyed on, so the two sides join with nothing agreed.
        assert!(dialled.contains("{call_id}"));
    }

    #[test]
    fn a_bare_host_is_dialled_at_the_root_path_and_a_given_path_is_kept() {
        // A bare host used to lose its slash, giving `ws://host:9001?call=..`: the engine then sends a request
        // target of `?call=..`, which some bots answer 403.
        for (given, dialled) in [
            (
                "ws://127.0.0.1:9001",
                "ws://127.0.0.1:9001/?call={call_id}&session=t",
            ),
            (
                "ws://127.0.0.1:9001/",
                "ws://127.0.0.1:9001/?call={call_id}&session=t",
            ),
            (
                "wss://bot.example.com",
                "wss://bot.example.com/?call={call_id}&session=t",
            ),
            (
                "ws://[::1]:9001/",
                "ws://[::1]:9001/?call={call_id}&session=t",
            ),
            // The control: a path the administrator gave is kept exactly, slash and all.
            (
                "wss://bot.example.com/stream",
                "wss://bot.example.com/stream?call={call_id}&session=t",
            ),
            (
                "wss://bot.example.com/a/b",
                "wss://bot.example.com/a/b?call={call_id}&session=t",
            ),
        ] {
            let endpoint = Endpoint::parse(given).expect("an endpoint");
            assert_eq!(endpoint.for_call("t"), dialled, "{given}");
        }
    }

    #[test]
    fn a_bot_naming_no_kind_is_one_somebody_else_runs_which_is_what_every_bot_was() {
        let stored: VoiceBotSettings = serde_json::from_str(
            r#"{"name":"Assistant","endpoint":"wss://bot.example.com/stream"}"#,
        )
        .expect("the shape every client sent before this existed");
        assert_eq!(stored.kind, None);
        let checked = checked_here(&stored).expect("accepted");
        assert_eq!(checked.kind(), BotKind::Endpoint);
    }

    #[test]
    fn a_hosted_bot_takes_no_address_and_no_secret_of_its_own() {
        let with_address = VoiceBotSettings {
            endpoint: Some("wss://bot.example.com/stream".to_owned()),
            ..hosted()
        };
        let message = invalid_message(checked_here(&with_address));
        assert!(message.contains("no address"), "{message}");
        let with_secret = VoiceBotSettings {
            secret: Some(BotSecret::new("a-long-enough-secret")),
            ..hosted()
        };
        let message = invalid_message(checked_here(&with_secret));
        assert!(message.contains("no secret"), "{message}");
        assert!(
            !message.contains("a-long-enough-secret"),
            "the secret leaks into {message}"
        );
        // The control: the same bot with neither is accepted.
        assert!(checked_here(&hosted()).is_ok());
    }

    #[test]
    fn a_bot_somebody_else_runs_is_never_given_one_of_this_organisations_models() {
        for (settings, field) in [
            (
                VoiceBotSettings {
                    language_model: Some(AiModelId::new(identifier(1))),
                    ..settings("wss://bot.example.com/s", None)
                },
                "language model",
            ),
            (
                VoiceBotSettings {
                    speech_to_text: Some(AiModelId::new(identifier(2))),
                    ..settings("wss://bot.example.com/s", None)
                },
                "recogniser",
            ),
            (
                VoiceBotSettings {
                    local_voice: Some("af_heart".to_owned()),
                    ..settings("wss://bot.example.com/s", None)
                },
                "voice",
            ),
        ] {
            let message = invalid_message(checked_here(&settings));
            assert!(message.contains(field), "{message}");
            assert!(message.contains("runs its own"), "{message}");
        }
        // The control: without any of them the same address is accepted.
        assert!(checked_here(&settings("wss://bot.example.com/s", None)).is_ok());
    }

    #[test]
    fn a_hosted_bot_hears_and_speaks_with_exactly_one_thing_each() {
        let both_recognisers = VoiceBotSettings {
            local_speech_to_text: Some("small".to_owned()),
            ..hosted()
        };
        assert!(
            invalid_message(checked_here(&both_recognisers)).contains("not two"),
            "two recognisers were accepted"
        );
        let no_recogniser = VoiceBotSettings {
            speech_to_text: None,
            ..hosted()
        };
        assert!(
            invalid_message(checked_here(&no_recogniser)).contains("hear the caller"),
            "no recogniser was accepted"
        );
        let both_voices = VoiceBotSettings {
            local_voice: Some("af_heart".to_owned()),
            ..hosted()
        };
        assert!(
            invalid_message(checked_here(&both_voices)).contains("not two"),
            "two voices were accepted"
        );
        let no_voice = VoiceBotSettings {
            voice: None,
            ..hosted()
        };
        assert!(
            invalid_message(checked_here(&no_voice)).contains("a voice to speak with"),
            "no voice was accepted"
        );
        let no_model = VoiceBotSettings {
            language_model: None,
            ..hosted()
        };
        assert!(
            invalid_message(checked_here(&no_model)).contains("language model"),
            "no language model was accepted"
        );
        // The controls: one of each, configured or local, in either combination.
        assert!(checked_here(&hosted()).is_ok());
        assert!(
            checked_here(&VoiceBotSettings {
                speech_to_text: None,
                local_speech_to_text: Some("small".to_owned()),
                voice: None,
                local_voice: Some("af_heart".to_owned()),
                ..hosted()
            })
            .is_ok()
        );
    }

    #[test]
    fn a_hosted_bot_is_refused_where_the_deployment_runs_none_and_accepted_where_it_does() {
        // The positive control matters here more than usual: the refusal is about the deployment and not
        // about the settings, so the same settings have to be accepted with the runtime configured or this
        // test would pass against a `checked` that refused every hosted bot.
        match checked(&hosted(), false, &PrivateNetworks::none()) {
            Err(Error::Conflict(message)) => {
                assert!(message.contains("runs no voice bots"), "{message}");
                assert!(
                    message.contains(environment::VOICE_RUNTIME_URL),
                    "the refusal does not name what to set: {message}"
                );
            }
            other => panic!("expected a conflict, got {other:?}"),
        }
        assert!(checked(&hosted(), true, &PrivateNetworks::none()).is_ok());
        // And an endpoint bot is unaffected by the deployment's own configuration, which is the whole of
        // "the overlay not deployed behaves exactly as before".
        assert!(
            checked(
                &settings("wss://bot.example.com/s", None),
                false,
                &PrivateNetworks::none()
            )
            .is_ok()
        );
    }

    #[test]
    fn a_local_models_identifier_is_one_word_of_printable_ascii() {
        assert_eq!(
            checked_local_model(Role::TextToSpeech, "  af_heart\n").expect("accepted"),
            "af_heart"
        );
        assert!(
            invalid_message(checked_local_model(Role::SpeechToText, "   "))
                .contains("needs a name")
        );
        assert!(
            invalid_message(checked_local_model(Role::SpeechToText, "two words"))
                .contains("no spaces")
        );
        assert!(checked_local_model(Role::SpeechToText, &"s".repeat(MAX_LOCAL_MODEL + 1)).is_err());
    }

    #[test]
    fn a_brief_serializes_a_providers_key_and_no_debug_anywhere_shows_it() {
        let runtime = HostedRuntime {
            speech_to_text: RuntimeRole {
                dialect: RuntimeDialect::Local,
                base_url: None,
                model: "small".to_owned(),
                voice: None,
                language: None,
                api_key: None,
            },
            language_model: RuntimeRole {
                dialect: RuntimeDialect::OpenAiCompatible,
                base_url: Some("https://models.example.com".to_owned()),
                model: "a-model".to_owned(),
                voice: None,
                language: None,
                api_key: Some(RuntimeKey("do-not-log-me".to_owned())),
            },
            text_to_speech: RuntimeRole {
                dialect: RuntimeDialect::Cartesia,
                base_url: Some("https://voices.example.com".to_owned()),
                model: "a-voice-model".to_owned(),
                voice: Some("a-voice".to_owned()),
                language: None,
                api_key: Some(RuntimeKey("do-not-log-me-either".to_owned())),
            },
        };
        // The point of the type: the key *does* travel, because the runtime cannot call a provider without
        // it, and it travels here and nowhere else.
        let json = serde_json::to_value(&runtime).expect("serialize");
        assert_eq!(json["language_model"]["api_key"], "do-not-log-me");
        assert_eq!(json["language_model"]["dialect"], "openai-compatible");
        assert_eq!(json["text_to_speech"]["voice"], "a-voice");
        // A local role carries no address and no key at all, rather than an empty one: the runtime reads
        // the absence as "load it yourself", and a null there would be a third state nobody wrote down.
        assert!(json["speech_to_text"].get("base_url").is_none());
        assert!(json["speech_to_text"].get("api_key").is_none());
        assert_eq!(json["speech_to_text"]["dialect"], "local");
        // And the half that has bitten before: a log line carrying the whole thing says nothing.
        let debug = format!("{runtime:?}");
        assert!(!debug.contains("do-not-log-me"), "a key leaks into {debug}");
        assert!(
            debug.contains("RuntimeKey(..)"),
            "the redaction should still say a key is there: {debug}"
        );
    }

    #[test]
    fn the_runtimes_token_is_checked_in_constant_time_and_its_address_obeys_the_audio_rule() {
        let runtime = VoiceRuntime::new("ws://127.0.0.1:9101/voice", "0123456789abcdef0123")
            .expect("a runtime");
        assert!(runtime.authenticates("0123456789abcdef0123"));
        assert!(!runtime.authenticates("0123456789abcdef012"));
        assert!(!runtime.authenticates(""));
        assert_eq!(runtime.endpoint().as_str(), "ws://127.0.0.1:9101/voice");
        // Its `Display` is the address, so a log line naming the runtime never names the token, and its
        // `Debug` is derived — which is why the token is checked for here as well.
        assert_eq!(format!("{runtime}"), "ws://127.0.0.1:9101/voice");
        assert!(VoiceRuntime::new("wss://voice.example.com/voice", "0123456789abcdef0123").is_ok());
        // The same rule a bot's address obeys: a caller's voice crosses TLS or loopback and nothing else.
        let message = invalid_message(VoiceRuntime::new(
            "ws://voice.example.com/voice",
            "0123456789abcdef0123",
        ));
        assert!(message.contains("clear text"), "{message}");
        let short = invalid_message(VoiceRuntime::new("ws://127.0.0.1:9101/voice", "tooshort"));
        assert!(short.contains("at least"), "{short}");
        assert!(!short.contains("tooshort"), "the token leaks into {short}");
    }

    #[test]
    fn what_a_bot_sends_reads_differently_from_what_a_prompt_sends() {
        use crate::ai::providers::Capability;
        // The disclosure requirement, as a test rather than as a comment. Generating a prompt sends text an
        // administrator typed; a bot sends the caller's own voice for the whole call. A wording that
        // covered both would pass a spellcheck and mislead an administrator.
        let prompt = Capability::TextToSpeech.sends();
        assert!(prompt.contains("text you write"), "{prompt}");
        assert!(prompt.contains("No caller"), "{prompt}");
        let hearing = Role::SpeechToText.sends();
        assert!(
            hearing.contains("caller\u{2019}s voice as audio"),
            "{hearing}"
        );
        assert!(hearing.contains("continuously"), "{hearing}");
        assert!(hearing.contains("until the call ends"), "{hearing}");
        assert_ne!(prompt, hearing);
        for role in Role::ALL {
            assert_ne!(role.sends(), prompt, "{role:?} reuses the prompt wording");
            assert!(
                role.sends_when_local().contains("leave this machine"),
                "a local model claims to send something: {}",
                role.sends_when_local()
            );
        }
    }

    /// The operator's private networks, parsed as the configuration parses them.
    fn networks(entries: &[&str]) -> PrivateNetworks {
        PrivateNetworks::parse(entries).expect("private networks")
    }

    /// The verdict of the one shared check on `uri`.
    fn verdict(uri: &str, private_networks: &PrivateNetworks) -> Result<()> {
        check_bot_endpoint(
            &Endpoint::parse(uri).expect("an endpoint"),
            private_networks,
        )
    }

    fn refusal(result: Result<()>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_private_ranges_are_written_out_as_the_networks_they_name() {
        let written: Vec<String> = PRIVATE_RANGES
            .iter()
            .map(|(range, _)| range.to_string())
            .collect();
        assert_eq!(
            written,
            [
                "10.0.0.0/8",
                "172.16.0.0/12",
                "192.168.0.0/16",
                "100.64.0.0/10",
                "fc00::/7"
            ]
        );
        // Each constant is what the parser itself makes of it, so none has a bit set after its prefix.
        for (range, _) in PRIVATE_RANGES {
            assert_eq!(
                SourceNetwork::parse_deployment_network(&range.to_string()).expect("parses"),
                range
            );
        }
    }

    #[test]
    fn a_ws_endpoint_at_an_address_inside_a_named_private_network_is_accepted() {
        let named = networks(&["10.20.0.0/16", "fd12:3456::/32"]);
        assert!(verdict("ws://10.20.30.40:9001/stream", &named).is_ok());
        assert!(verdict("ws://[fd12:3456::7]:9001/stream", &named).is_ok());
        // The positive control: the very same endpoints with nothing named are refused, with today's
        // reason and a pointer to the setting.
        for uri in [
            "ws://10.20.30.40:9001/stream",
            "ws://[fd12:3456::7]:9001/stream",
        ] {
            let message = refusal(verdict(uri, &PrivateNetworks::none()));
            assert!(message.contains("clear text"), "{message}");
            assert!(message.contains(PRIVATE_NETWORKS_VARIABLE), "{message}");
        }
    }

    #[test]
    fn a_ws_endpoint_outside_the_named_networks_is_refused() {
        let named = networks(&["10.20.0.0/16"]);
        // Its control: an address inside is accepted under the same setting.
        assert!(verdict("ws://10.20.0.1:9001", &named).is_ok());
        for uri in [
            "ws://10.21.0.1:9001",
            "ws://192.168.1.1:9001",
            "ws://192.0.2.7:9001",
            "ws://[fd00::1]:9001",
        ] {
            let message = refusal(verdict(uri, &named));
            assert!(message.contains("outside"), "{uri}: {message}");
            assert!(message.contains("10.20.0.0/16"), "{uri}: {message}");
        }
    }

    #[test]
    fn a_name_is_refused_even_inside_a_named_network_because_resolution_can_change() {
        let named = networks(&["10.0.0.0/8"]);
        // Its control: the address the name might resolve to is accepted.
        assert!(verdict("ws://10.0.0.5:9001", &named).is_ok());
        let message = refusal(verdict("ws://bot.internal.example:9001", &named));
        assert!(message.contains("not a name"), "{message}");
        assert!(message.contains("resolves"), "{message}");
        // A name that usually resolves to loopback is still a name.
        assert!(verdict("ws://localhost:9001", &named).is_err());
    }

    #[test]
    fn wss_and_loopback_are_unaffected_by_the_setting() {
        for private_networks in [PrivateNetworks::none(), networks(&["10.0.0.0/8"])] {
            assert!(verdict("wss://bot.example.com/stream", &private_networks).is_ok());
            assert!(verdict("wss://203.0.113.9/stream", &private_networks).is_ok());
            assert!(verdict("ws://127.0.0.1:9001", &private_networks).is_ok());
            assert!(verdict("ws://[::1]:9001", &private_networks).is_ok());
        }
    }

    #[test]
    fn only_a_network_inside_a_private_range_may_be_named() {
        // The controls: one network inside each range, and a single address, are accepted.
        for accepted in [
            "10.0.0.0/8",
            "172.16.0.0/12",
            "172.31.255.0/24",
            "192.168.10.0/24",
            "100.64.0.0/10",
            "100.127.0.0/16",
            "fc00::/7",
            "fd00:1::/48",
            "10.1.2.3",
        ] {
            assert!(
                PrivateNetworks::parse(&[accepted]).is_ok(),
                "{accepted} should be accepted"
            );
        }
        for refused in [
            "198.51.100.0/24",
            "8.8.8.0/24",
            "2001:db8::/32",
            // Wider than the private range it starts in.
            "10.0.0.0/7",
            "172.0.0.0/8",
            "100.0.0.0/8",
            // Link-local, deliberately: see PRIVATE_RANGES.
            "169.254.0.0/16",
            "fe80::/10",
            // Loopback needs no listing and is not a network a bot is deployed on.
            "127.0.0.0/8",
        ] {
            let message = match PrivateNetworks::parse(&[refused]) {
                Err(Error::Invalid(message)) => message,
                other => panic!("{refused} should be refused, got {other:?}"),
            };
            assert!(message.contains("not a private network"), "{message}");
        }
        for unusable in [
            "0.0.0.0/0",
            "::/0",
            "10.0.0.1/8",
            "not-a-network",
            "10.0.0.0/33",
        ] {
            assert!(
                PrivateNetworks::parse(&[unusable]).is_err(),
                "{unusable} should be refused"
            );
        }
        // Blank entries are nothing, which is the unset compose variable.
        assert!(
            PrivateNetworks::parse(&["", " "])
                .expect("blank")
                .is_empty()
        );
    }

    #[test]
    fn an_organisations_bot_takes_a_private_address_only_where_the_network_is_named() {
        let at = settings("ws://10.20.30.40:9001/stream", Some("a-long-enough-secret"));
        let message = invalid_message(checked(&at, true, &PrivateNetworks::none()));
        assert!(message.contains("clear text"), "{message}");
        assert!(checked(&at, true, &networks(&["10.20.0.0/16"])).is_ok());
    }

    #[test]
    fn a_prepare_block_naming_no_bot_counts_as_a_voice_block_naming_none() {
        use siphon_pbx_flow::ids::VoiceBotId;
        use siphon_pbx_flow::model::{Block, PrepareVoiceBot};
        let prepare = |bot: Option<&str>| {
            Block::PrepareVoiceBot(PrepareVoiceBot {
                bot: bot.map(VoiceBotId::from),
                pool: None,
                max_wait_secs: 10,
            })
        };
        assert!(voice_block_naming_no_bot(&prepare(None)));
        // The positive control: naming one is not the thing refused.
        assert!(!voice_block_naming_no_bot(&prepare(Some("assistant"))));
        assert!(!voice_block_naming_no_bot(&Block::HangUp));
    }

    fn private() -> PrivateNetworks {
        PrivateNetworks::parse(&["10.0.0.0/8", "fd00::/8"]).expect("private networks")
    }

    #[test]
    fn a_write_settles_the_instance_network_absent_keeps_empty_clears_a_list_replaces() {
        let stored = ["10.1.0.0/16".to_owned()];
        let settle_network = |given: Option<Vec<&str>>| {
            settled_prepare(
                BotKind::Endpoint,
                &VoiceBotSettings {
                    instance_network: given
                        .map(|list| list.into_iter().map(str::to_owned).collect()),
                    ..settings("wss://bot.example.com/s", Some("a-long-enough-secret"))
                },
                (None, None, &stored),
                true,
                &private(),
            )
            .map(|(_, _, network)| network)
        };
        assert_eq!(settle_network(None).expect("kept"), stored);
        assert!(settle_network(Some(vec![])).expect("cleared").is_empty());
        assert_eq!(
            settle_network(Some(vec!["10.2.0.0/16"])).expect("replaced"),
            ["10.2.0.0/16"]
        );
        assert!(settle_network(Some(vec!["192.0.2.0/24"])).is_err());
        // A hosted bot may not have one.
        let hosted_network = settled_prepare(
            BotKind::Hosted,
            &VoiceBotSettings {
                instance_network: Some(vec!["10.2.0.0/16".to_owned()]),
                ..hosted()
            },
            (None, None, &[]),
            false,
            &private(),
        );
        assert!(invalid_message(hosted_network).contains("instance network"));
    }
}
