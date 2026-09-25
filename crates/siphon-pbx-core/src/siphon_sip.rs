//! siphon-sip's configuration, as siphon-pbx writes it.
//!
//! An operator never edits siphon-sip's YAML: siphon-pbx renders it. This is the pure part, a typed
//! rendering of exactly the settings siphon-pbx controls, under the keys siphon-sip 1.9.0 reads.
//! Everything else is left to siphon-sip's defaults.
//!
//! On siphon-sip 1.9.0 calls reach siphon-pbx with no script: `control.inbound` hands every INVITE to
//! the control application. REGISTER still needs a script, so a minimal one challenges each REGISTER
//! against the database credential backend (the `sip_credentials` view) with the request's own SIP
//! domain as the realm, and stores the binding; it registers no `on_invite`, so INVITEs fall through
//! to `control.inbound`. Phones authenticate against the same HA1 view siphon-pbx fills.
//!
//! siphon-sip expands `${NAME}` anywhere in its configuration from its environment, with no way to
//! escape it, so a value containing that sequence is refused here rather than silently changed there.

use serde::Serialize;
use std::collections::BTreeMap;

/// The SQL the database credential backend runs: the `sip_credentials` view, by username and realm.
/// `$1` is the digest username (the extension number), `$2` the realm (the organisation's SIP domain).
pub const CREDENTIAL_QUERY: &str =
    "SELECT ha1_md5, ha1_sha256 FROM sip_credentials WHERE username = $1 AND realm = $2";

/// The media profile the control application answers a plain prompt leg with — an announcement, an IVR
/// menu or a voicemail greeting. `answer_anchored(profile = ANCHOR_PROFILE, ws_uri = None)` anchors the
/// single leg's audio at siphon-rtp so the app can play prompts, collect DTMF and record; it is the
/// plain (no WebSocket, no AI DSP) counterpart of the built-in `voice_ai` bridge. Without this rendered
/// entry the app would fall back to `voice_ai`, whose bridge and DSP flags do not belong on a prompt leg.
pub const ANCHOR_PROFILE: &str = "ivr_anchor";

/// The profile a leg toward a carrier is dialled with. A trunk takes plain RTP, while a desk phone may
/// insist on SRTP, so the call is anchored at siphon-rtp and the two are bridged: without it the
/// phone's own SDP goes to the carrier untouched, crypto lines, private `c=` address and all.
pub const TRUNK_PROFILE: &str = "trunk";

/// The profile a leg toward one of the organisation's own phones is dialled with. Anchored for the
/// same reason, and left on SRTP because that is what a phone that asked for it expects back.
pub const PHONE_PROFILE: &str = "phone";

/// What siphon-pbx sets in siphon-sip's configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Telephony {
    /// The address siphon-sip advertises to phones and trunks. On a NAT'd host (AWS) this is the
    /// public address; media is advertised at the matching address by siphon-rtp.
    pub advertised_address: String,
    /// The domains siphon-sip treats as its own: every organisation's SIP domain, so it accepts their
    /// phones' REGISTERs, plus the advertised address.
    pub local_domains: Vec<String>,
    /// Where siphon-sip listens for SIP, over UDP and TCP.
    pub sip_listen: String,
    /// The minimal REGISTER script siphon-sip runs. It handles REGISTER only; INVITEs fall through to
    /// the control plane.
    pub script_path: String,
    /// The libpq URL siphon-sip's credential backend reads the `sip_credentials` view through, as a
    /// login role that is a member of `siphon_sip_auth` and can read nothing else.
    pub credentials_url: String,
    /// Where siphon-sip's control plane listens.
    pub control_listen: String,
    /// The control application siphon-pbx connects as.
    pub control_app: String,
    /// That application's bearer token.
    pub control_token: String,
    /// The media engine's control address.
    pub engine_address: String,
    /// The secret siphon-sip presents to the media engine.
    pub engine_secret: String,
    /// Where siphon-sip sends the SIP it captures over HEP: siphon-pbx's collector.
    pub hep_endpoint: String,
    /// Where siphon-sip serves Prometheus metrics.
    pub metrics_listen: String,
    /// Where siphon-sip takes the proxy's re-encrypted SIP/TLS. The proxy re-encrypts onto this
    /// listener rather than forwarding plain TCP because only an inbound TLS connection is registered
    /// for reuse, which is what lets siphon-sip ring a phone that registered through the proxy; an
    /// inbound plain-TCP connection is not, leaving no route back to it.
    ///
    /// On the compose network the proxy reaches it across the bridge, so it binds every interface, **on
    /// the same port a phone dials** — siphon-sip writes the port it bound into the Contact and
    /// Record-Route it hands the phone (`advertise` sets the host only), so a port of its own would name
    /// one the proxy does not serve. Being in separate namespaces, the number is free on both sides. On
    /// the host's own namespace the proxy is the same machine and holds that port, so this binds
    /// loopback on a port of its own and the phone can reach it only by reusing the connection its ring
    /// arrived on; the proxy's upstream must be overridden to match.
    pub tls_listen: String,
    /// Where siphon-sip polls for the carriers a call may go out through, served by siphon-pbx's
    /// internal gateway route. `None` renders no `gateway` block, and no call can be placed out.
    pub gateway_url: Option<String>,
    /// What siphon-sip presents on that poll: the shared registration token as a bearer.
    pub gateway_auth_header: String,
    /// The trunks siphon-sip registers to, one `registrant.entries` entry each. Empty renders no
    /// `registrant` block. Read from the database and their passwords opened, so this is not committed.
    pub registrants: Vec<RegistrantEntry>,
    /// The networks the TLS proxy opens the re-encrypted SIP hop from, as CIDRs. They become
    /// `security.trusted_cidrs`, whose rendered type says what that exempts and why the proxy needs it.
    /// Must not be empty, and each entry must be a CIDR (`198.51.100.7/32`, not `198.51.100.7`), or
    /// nothing is rendered — siphon-sip drops an entry it cannot parse without saying so, which would
    /// leave the proxy scoring against the ceilings it fronts every phone through.
    pub sip_tls_proxy_cidrs: Vec<String>,
}

/// A trunk siphon-sip registers to, for `registrant.entries`. The URIs are already formed; the contact
/// is left to siphon-sip, which fills it with its advertised address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistrantEntry {
    /// The address-of-record, `sip:<user>@<host>`.
    pub aor: String,
    /// The registrar, `sip:<host>:<port>`.
    pub registrar: String,
    pub user: String,
    pub password: String,
    pub realm: Option<String>,
    pub interval_secs: Option<u32>,
    /// `udp`, `tcp` or `tls`.
    pub transport: String,
}

/// Why siphon-sip's configuration could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RenderError {
    #[error(
        "the {field} contains \"${{\", which siphon-sip would replace from its environment; choose a value without it"
    )]
    Expansion { field: &'static str },
    #[error("cannot write siphon-sip's configuration: {0}")]
    Yaml(String),
    #[error(
        "name the networks the TLS proxy reaches siphon-sip's TLS listener from: every phone's SIP arrives through it, so without them siphon-sip's per-source ceilings bind on the proxy rather than on anything abusive"
    )]
    NoProxyNetworks,
    #[error(
        "the TLS proxy network \"{value}\" is not a usable CIDR: write a single host as \"198.51.100.7/32\", and never a whole address family (\"0.0.0.0/0\"), which would exempt every caller from the abuse controls"
    )]
    ProxyNetwork { value: String },
}

/// What siphon-sip calls itself in its `Server` and `User-Agent` headers.
const PRODUCT: &str = "SIPhon PBX";

/// How often siphon-sip re-reads the carriers. Short: a trunk added in the UI should work within a
/// poll, and the answer is a handful of rows from the same host.
const GATEWAY_REFRESH_SECS: u64 = 15;
/// How long siphon-sip waits for that answer.
const GATEWAY_TIMEOUT_MS: u64 = 2_000;

/// How long siphon-sip keeps a call for siphon-pbx after the control connection drops.
const REATTACH_GRACE_SECS: u64 = 10;
/// How long siphon-sip waits for siphon-pbx to act on a handed-over call before answering it itself.
const HANDOFF_DEADLINE_MS: u64 = 3_000;
/// How long siphon-sip waits for the media engine to answer a command.
const ENGINE_TIMEOUT_MS: u64 = 2_000;
/// How long the credential backend caches a successful lookup: long enough that a registration storm
/// does not become a query storm, short enough that a rotated password takes effect promptly.
const CREDENTIAL_CACHE_TTL_SECS: u64 = 300;

/// Where siphon-sip finds the http extension's config, which it must to inject the `http` namespace the
/// REGISTER script pushes registration state through (`siphon-bin` gates the namespace on
/// `extensions.http` resolving to a loadable file). The compose stack mounts a minimal file there.
const HTTP_EXTENSION_CONFIG: &str = "/etc/siphon/http.yaml";

/// The self-signed certificate chain and private key securing the internal Caddy->siphon-sip TLS hop,
/// generated into a volume by the compose stack and mounted read-only here. It never faces a phone
/// (Caddy terminates the phone's own TLS with its issued certificate); Caddy skips verification of this
/// one, so a self-signed pair is enough. Read by siphon-sip as file paths (`tls.certificate` /
/// `tls.private_key`).
const TLS_CERTIFICATE: &str = "/etc/siphon/tls/tls.crt";
const TLS_PRIVATE_KEY: &str = "/etc/siphon/tls/tls.key";

/// Whether `value` is a CIDR siphon-sip will accept, and narrow enough to mean something. It parses the
/// same shapes `ipnet::IpNet` does, which is what siphon-sip reads a CIDR with: an address, a `/`, and a
/// prefix length the family allows. A bare address (`198.51.100.7` where `198.51.100.7/32` was meant) is
/// the documented mistake, and each consumer of `security.trusted_cidrs` drops an entry it cannot parse
/// *silently*, so a typo would read as a working exemption and behave as none.
///
/// A prefix of zero is refused on top of that: siphon-sip would take it, and it would exempt every
/// caller on the internet from the abuse controls.
fn is_usable_cidr(value: &str) -> bool {
    let Some((address, prefix)) = value.split_once('/') else {
        return false;
    };
    let Ok(prefix) = prefix.parse::<u8>() else {
        return false;
    };
    match address.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => (1..=32).contains(&prefix),
        Ok(std::net::IpAddr::V6(_)) => (1..=128).contains(&prefix),
        Err(_) => false,
    }
}

#[derive(Serialize)]
struct Document<'a> {
    listen: Listen<'a>,
    tls: TlsServer,
    domain: Domain<'a>,
    advertised_address: &'a str,
    script: Script<'a>,
    auth: Auth<'a>,
    registrar: Registrar,
    server: ServerIdentity,
    #[serde(skip_serializing_if = "Option::is_none")]
    registrant: Option<Registrant<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gateway: Option<Gateway<'a>>,
    control: Control<'a>,
    media: Media<'a>,
    tracing: Tracing<'a>,
    metrics: Metrics<'a>,
    security: Security<'a>,
    extensions: Extensions,
}

/// The addon extensions siphon-sip loads. Only `http`, whose namespace the REGISTER script uses to
/// push registration state back to siphon-pbx; siphon-sip injects it only when this points at a
/// loadable config file (`siphon-bin` `ext/http.rs`), so it is always rendered for the telephony stack.
#[derive(Serialize)]
struct Extensions {
    http: &'static str,
}

/// Outbound registrations: the trunks siphon-sip registers to.
#[derive(Serialize)]
struct Registrant<'a> {
    entries: Vec<RegistrantYaml<'a>>,
}

#[derive(Serialize)]
struct RegistrantYaml<'a> {
    aor: &'a str,
    registrar: &'a str,
    user: &'a str,
    password: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    realm: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    interval: Option<u32>,
    transport: &'a str,
}

/// The networks siphon-sip exempts from its abuse controls: the TLS proxy's own, and nothing else.
///
/// The exemption is needed because the proxy terminates each phone's TLS and opens its own connection, so
/// it is the source of every phone's SIP. `security.connection_limits` is always on and keys on the
/// source, and its per-source ceilings would bind on the proxy — one address fronting every phone — long
/// before they bound on anything abusive; `failed_auth_ban`, were it configured, would ban the proxy
/// rather than the phone flooding it. Authentication is unaffected either way: a REGISTER still needs a
/// valid digest.
///
/// What it deliberately does **not** cover any more is the private address space at large. It used to be
/// `10.0.0.0/8`, `172.16.0.0/12` and `192.168.0.0/16`, on the grounds that the proxy's own address was
/// somewhere in there — which also exempted every other host on any of those networks, for a decision
/// that was only ever about one container. This is the proxy's network and nothing else. Narrowing it
/// changes nothing for phones, trunks or the internal stack: a phone reaches siphon-sip through the proxy
/// and a carrier from a public address, and neither was exempt before or is now.
///
/// The phone's own address is still not what siphon-sip sees. That needs the PROXY protocol on the hop,
/// which siphon-sip 1.10.0 reads on a `listen.tls` entry, and which the front does not yet write where a
/// server can read it: it completes the upstream TLS handshake first and puts the header inside the
/// session, so siphon-sip sees a ClientHello and drops the connection.
#[derive(Serialize)]
struct Security<'a> {
    trusted_cidrs: Vec<&'a str>,
}

#[derive(Serialize)]
struct Listen<'a> {
    udp: Vec<&'a str>,
    tcp: Vec<&'a str>,
    /// SIP over TLS, for the re-encrypted hop from the TLS-terminating proxy. See
    /// [`Telephony::tls_listen`].
    tls: Vec<&'a str>,
}

/// The certificate `listen.tls` presents. siphon-sip reads both as file paths. See [`TLS_CERTIFICATE`].
#[derive(Serialize)]
struct TlsServer {
    certificate: &'static str,
    private_key: &'static str,
}

#[derive(Serialize)]
struct Domain<'a> {
    local: Vec<&'a str>,
}

#[derive(Serialize)]
struct Script<'a> {
    path: &'a str,
}

#[derive(Serialize)]
struct Auth<'a> {
    backend: &'static str,
    database: Database<'a>,
}

#[derive(Serialize)]
struct Database<'a> {
    url: &'a str,
    query: &'static str,
    ha1: bool,
    cache_ttl_secs: u64,
}

#[derive(Serialize)]
struct Registrar {
    backend: &'static str,
}

/// What this product calls itself on the wire. A carrier and a phone both read it, and it is the PBX
/// they are talking to, not the SIP stack inside it.
#[derive(Serialize)]
struct ServerIdentity {
    server_header: &'static str,
    user_agent_header: &'static str,
}

/// Where siphon-sip reads the carriers a call may be placed out through. An http source rather than
/// this file, so adding or changing a trunk applies on the next poll instead of needing a restart.
#[derive(Serialize)]
struct Gateway<'a> {
    backend: &'static str,
    http: GatewaySource<'a>,
}

#[derive(Serialize)]
struct GatewaySource<'a> {
    url: String,
    refresh_secs: u64,
    timeout_ms: u64,
    /// The same shared token the registration ingest takes, so one secret serves both directions.
    auth_header: &'a str,
}

#[derive(Serialize)]
struct Control<'a> {
    listen: &'a str,
    apps: Vec<ControlApp<'a>>,
    inbound: Inbound<'a>,
    limits: ControlLimits,
}

#[derive(Serialize)]
struct ControlApp<'a> {
    name: &'a str,
    token: &'a str,
    per_call_connect: bool,
    on_lost: &'static str,
}

#[derive(Serialize)]
struct Inbound<'a> {
    app: &'a str,
    mode: &'static str,
}

#[derive(Serialize)]
struct ControlLimits {
    reattach_grace_secs: u64,
    handoff_deadline_ms: u64,
}

#[derive(Serialize)]
struct Media<'a> {
    backend: &'static str,
    siphon_rtp: Engine<'a>,
    profiles: BTreeMap<&'static str, MediaProfile>,
}

#[derive(Serialize)]
struct Engine<'a> {
    address: &'a str,
    control_secret: &'a str,
    timeout_ms: u64,
}

/// A user-defined media profile: siphon-sip applies the `offer` flags to an incoming offer and the
/// `answer` flags to the SDP it returns.
#[derive(Serialize)]
struct MediaProfile {
    offer: NgFlags,
    answer: NgFlags,
}

/// The subset of siphon-sip's NG flags the anchor profile sets. Every other flag keeps siphon-sip's
/// default, so `transport_protocol` is deliberately left unset: the leg mirrors whatever the phone
/// offered, and an SDES-SRTP phone keeps SRTP instead of being downgraded to plaintext RTP.
#[derive(Serialize)]
struct NgFlags {
    ice: &'static str,
    dtls: &'static str,
    replace: Vec<&'static str>,
    /// The transport the rewritten SDP offers. `None` leaves whatever the other side asked for, which
    /// is what a single anchored leg wants; a bridged pair names it, so each side gets what it takes.
    #[serde(skip_serializing_if = "Option::is_none")]
    transport_protocol: Option<&'static str>,
    /// Source-gate flags for the leg. Empty keeps siphon-rtp's default gate, which accepts media only
    /// from the address the SDP signalled. See [`PHONE_GATE`].
    #[serde(skip_serializing_if = "Vec::is_empty")]
    flags: Vec<&'static str>,
}

/// The source gate a leg toward one of the organisation's own phones is dialled with.
///
/// A desk phone behind NAT answers with its LAN address in `c=`, then sends its media from its NAT's
/// public binding. Under the default gate those two never match: the relay drops the phone's audio
/// instead of forwarding it, and keeps sending the other party's audio to the private address, where
/// it goes nowhere. Both directions are silent while the call itself looks healthy. `symmetric` lets
/// the relay latch onto wherever the phone's media actually comes from.
///
/// It is the weakest of siphon-rtp's gates, so it is set on this profile only: a trunk signals a
/// routable address and keeps the strict gate.
///
/// The tighter setting is `received_from`, which hands siphon-rtp the address siphon-sip saw the phone's
/// signalling arrive from. It would gate the leg to `Exact(that address)` — the port is never gated, so a
/// NAT rebinding one is still fine — and it would also aim the relay there for the pre-latch window
/// instead of at the LAN address the phone signalled. Both need the address to be the *phone's*, and
/// through the TLS proxy it is the proxy's, until the hop carries a PROXY header siphon-sip can read.
/// Handing the engine the proxy's address as a phone's media source would be a worse guess than the
/// private one it has now, so the hint stays off, and `symmetric` carries the leg until then.
const PHONE_GATE: &str = "symmetric";

/// The plain single-leg anchor: strip ICE and DTLS (a SIP desk phone offers neither) and let siphon-rtp
/// own the o= line, on both directions. See [`ANCHOR_PROFILE`].
fn anchor_profile() -> MediaProfile {
    let flags = || NgFlags {
        ice: "remove",
        dtls: "off",
        replace: vec!["origin"],
        transport_protocol: None,
        flags: Vec::new(),
    };
    MediaProfile {
        offer: flags(),
        answer: flags(),
    }
}

/// A leg dialled toward `transport`, anchored at siphon-rtp so the relay owns the addresses and the
/// crypto rather than passing the other leg's SDP through, gated by `gate` on ingress. See
/// [`TRUNK_PROFILE`], [`PHONE_PROFILE`], [`PHONE_GATE`].
fn bridged_profile(transport: &'static str, gate: Option<&'static str>) -> MediaProfile {
    let flags = move || NgFlags {
        ice: "remove",
        dtls: "off",
        replace: vec!["origin", "session-connection"],
        transport_protocol: Some(transport),
        flags: gate.into_iter().collect(),
    };
    MediaProfile {
        offer: flags(),
        answer: flags(),
    }
}

#[derive(Serialize)]
struct Tracing<'a> {
    hep: Hep<'a>,
}

#[derive(Serialize)]
struct Hep<'a> {
    endpoint: &'a str,
    version: u8,
    transport: &'static str,
}

#[derive(Serialize)]
struct Metrics<'a> {
    prometheus: Prometheus<'a>,
}

#[derive(Serialize)]
struct Prometheus<'a> {
    listen: &'a str,
    path: &'static str,
}

/// Render siphon-sip's configuration.
pub fn render(telephony: &Telephony) -> Result<String, RenderError> {
    let mut fields: Vec<(&'static str, &str)> = vec![
        ("advertised address", &telephony.advertised_address),
        ("SIP listen address", &telephony.sip_listen),
        ("script path", &telephony.script_path),
        ("credentials database URL", &telephony.credentials_url),
        ("control listen address", &telephony.control_listen),
        ("control application name", &telephony.control_app),
        ("control token", &telephony.control_token),
        ("media engine address", &telephony.engine_address),
        ("media engine secret", &telephony.engine_secret),
        ("HEP endpoint", &telephony.hep_endpoint),
        ("metrics listen address", &telephony.metrics_listen),
        ("TLS listen address", &telephony.tls_listen),
    ];
    for domain in &telephony.local_domains {
        fields.push(("local domain", domain));
    }
    for cidr in &telephony.sip_tls_proxy_cidrs {
        fields.push(("TLS proxy network", cidr));
    }
    for entry in &telephony.registrants {
        fields.push(("trunk address of record", &entry.aor));
        fields.push(("trunk registrar", &entry.registrar));
        fields.push(("trunk user", &entry.user));
        fields.push(("trunk password", &entry.password));
        if let Some(realm) = &entry.realm {
            fields.push(("trunk realm", realm));
        }
        fields.push(("trunk transport", &entry.transport));
    }
    for (field, value) in fields {
        if value.contains("${") {
            return Err(RenderError::Expansion { field });
        }
    }
    if telephony.sip_tls_proxy_cidrs.is_empty() {
        return Err(RenderError::NoProxyNetworks);
    }
    if let Some(value) = telephony
        .sip_tls_proxy_cidrs
        .iter()
        .find(|cidr| !is_usable_cidr(cidr))
    {
        return Err(RenderError::ProxyNetwork {
            value: value.clone(),
        });
    }
    let proxy_networks: Vec<&str> = telephony
        .sip_tls_proxy_cidrs
        .iter()
        .map(String::as_str)
        .collect();
    let registrant = (!telephony.registrants.is_empty()).then(|| Registrant {
        entries: telephony
            .registrants
            .iter()
            .map(|entry| RegistrantYaml {
                aor: &entry.aor,
                registrar: &entry.registrar,
                user: &entry.user,
                password: &entry.password,
                realm: entry.realm.as_deref(),
                interval: entry.interval_secs,
                transport: &entry.transport,
            })
            .collect(),
    });
    let document = Document {
        listen: Listen {
            udp: vec![&telephony.sip_listen],
            tcp: vec![&telephony.sip_listen],
            tls: vec![&telephony.tls_listen],
        },
        tls: TlsServer {
            certificate: TLS_CERTIFICATE,
            private_key: TLS_PRIVATE_KEY,
        },
        domain: Domain {
            local: telephony.local_domains.iter().map(String::as_str).collect(),
        },
        advertised_address: &telephony.advertised_address,
        script: Script {
            path: &telephony.script_path,
        },
        auth: Auth {
            backend: "database",
            database: Database {
                url: &telephony.credentials_url,
                query: CREDENTIAL_QUERY,
                ha1: true,
                cache_ttl_secs: CREDENTIAL_CACHE_TTL_SECS,
            },
        },
        registrar: Registrar { backend: "memory" },
        server: ServerIdentity {
            server_header: PRODUCT,
            user_agent_header: PRODUCT,
        },
        registrant,
        gateway: telephony.gateway_url.as_ref().map(|url| Gateway {
            backend: "http",
            http: GatewaySource {
                url: url.clone(),
                refresh_secs: GATEWAY_REFRESH_SECS,
                timeout_ms: GATEWAY_TIMEOUT_MS,
                auth_header: &telephony.gateway_auth_header,
            },
        }),
        control: Control {
            listen: &telephony.control_listen,
            apps: vec![ControlApp {
                name: &telephony.control_app,
                token: &telephony.control_token,
                per_call_connect: false,
                on_lost: "hangup",
            }],
            inbound: Inbound {
                app: &telephony.control_app,
                mode: "deferred",
            },
            limits: ControlLimits {
                reattach_grace_secs: REATTACH_GRACE_SECS,
                handoff_deadline_ms: HANDOFF_DEADLINE_MS,
            },
        },
        media: Media {
            backend: "siphon-rtp",
            siphon_rtp: Engine {
                address: &telephony.engine_address,
                control_secret: &telephony.engine_secret,
                timeout_ms: ENGINE_TIMEOUT_MS,
            },
            profiles: BTreeMap::from([
                (ANCHOR_PROFILE, anchor_profile()),
                (TRUNK_PROFILE, bridged_profile("RTP/AVP", None)),
                (PHONE_PROFILE, bridged_profile("RTP/SAVP", Some(PHONE_GATE))),
            ]),
        },
        tracing: Tracing {
            hep: Hep {
                endpoint: &telephony.hep_endpoint,
                version: 3,
                transport: "udp",
            },
        },
        metrics: Metrics {
            prometheus: Prometheus {
                listen: &telephony.metrics_listen,
                path: "/metrics",
            },
        },
        security: Security {
            trusted_cidrs: proxy_networks,
        },
        extensions: Extensions {
            http: HTTP_EXTENSION_CONFIG,
        },
    };
    let yaml = serde_yaml_ng::to_string(&document)
        .map_err(|error| RenderError::Yaml(error.to_string()))?;
    Ok(format!(
        "# Written by siphon-pbx. Changes made here are lost the next time it writes this file.\n{yaml}"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_yaml_ng::Value;

    fn telephony() -> Telephony {
        Telephony {
            advertised_address: "192.0.2.10".to_owned(),
            local_domains: vec!["office.example.com".to_owned(), "192.0.2.10".to_owned()],
            sip_listen: "0.0.0.0:5060".to_owned(),
            script_path: "/etc/siphon/scripts/pbx_register.py".to_owned(),
            credentials_url: "postgresql://siphon_sip@postgres:5432/siphon_pbx".to_owned(),
            control_listen: "127.0.0.1:9092".to_owned(),
            control_app: "pbx".to_owned(),
            control_token: "3f9a0c5e7b1d".to_owned(),
            engine_address: "127.0.0.1:8081".to_owned(),
            engine_secret: "a1b2c3d4e5f6".to_owned(),
            hep_endpoint: "127.0.0.1:9060".to_owned(),
            metrics_listen: "0.0.0.0:8888".to_owned(),
            tls_listen: "0.0.0.0:5061".to_owned(),
            gateway_url: Some("http://127.0.0.1:8080/internal/gateways".to_owned()),
            gateway_auth_header: "Bearer test-token".to_owned(),
            registrants: Vec::new(),
            sip_tls_proxy_cidrs: vec!["192.0.2.7/32".to_owned()],
        }
    }

    /// The strings under `security.trusted_cidrs`.
    fn trusted_cidrs(config: &Value) -> Vec<&str> {
        config["security"]["trusted_cidrs"]
            .as_sequence()
            .unwrap_or_else(|| panic!("trusted_cidrs is not a sequence"))
            .iter()
            .map(text)
            .collect()
    }

    fn rendered() -> Value {
        let text = render(&telephony()).unwrap_or_else(|error| panic!("render: {error}"));
        serde_yaml_ng::from_str(&text).unwrap_or_else(|error| panic!("not YAML: {error}\n{text}"))
    }

    #[test]
    fn no_trunks_render_no_registrant_block() {
        let config = rendered();
        assert!(
            config.get("registrant").is_none(),
            "an empty trunk list must not render a registrant block"
        );
    }

    #[test]
    fn the_http_extension_is_configured_so_the_register_script_can_push_state() {
        let config = rendered();
        assert_eq!(text(&config["extensions"]["http"]), "/etc/siphon/http.yaml");
    }

    #[test]
    fn a_registering_trunk_becomes_a_registrant_entry() {
        let mut telephony = telephony();
        telephony.registrants = vec![RegistrantEntry {
            aor: "sip:6001@trunk.example.com".to_owned(),
            registrar: "sip:trunk.example.com:5060".to_owned(),
            user: "6001".to_owned(),
            password: "s3cret".to_owned(),
            realm: Some("trunk.example.com".to_owned()),
            interval_secs: Some(300),
            transport: "udp".to_owned(),
        }];
        let yaml = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_yaml_ng::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        let entry = &config["registrant"]["entries"][0];
        assert_eq!(text(&entry["aor"]), "sip:6001@trunk.example.com");
        assert_eq!(text(&entry["registrar"]), "sip:trunk.example.com:5060");
        assert_eq!(text(&entry["user"]), "6001");
        assert_eq!(text(&entry["password"]), "s3cret");
        assert_eq!(text(&entry["realm"]), "trunk.example.com");
        assert_eq!(entry["interval"].as_u64(), Some(300));
        assert_eq!(text(&entry["transport"]), "udp");
        // The contact is left out, so siphon-sip fills it with its advertised address.
        assert!(entry.get("contact").is_none());
    }

    #[test]
    fn a_trunk_value_siphon_sip_would_expand_is_refused() {
        let mut telephony = telephony();
        telephony.registrants = vec![RegistrantEntry {
            aor: "sip:6001@trunk.example.com".to_owned(),
            registrar: "sip:trunk.example.com:5060".to_owned(),
            user: "6001".to_owned(),
            password: "pa${SECRET}word".to_owned(),
            realm: None,
            interval_secs: None,
            transport: "udp".to_owned(),
        }];
        assert!(matches!(
            render(&telephony),
            Err(RenderError::Expansion {
                field: "trunk password"
            })
        ));
    }

    fn text(value: &Value) -> &str {
        value
            .as_str()
            .unwrap_or_else(|| panic!("{value:?} is not a string"))
    }

    #[test]
    fn every_setting_siphon_pbx_controls_is_under_the_key_siphon_sip_reads() {
        let config = rendered();
        assert_eq!(text(&config["listen"]["udp"][0]), "0.0.0.0:5060");
        assert_eq!(text(&config["listen"]["tcp"][0]), "0.0.0.0:5060");
        // The re-encrypted hop from the TLS proxy lands on the TLS listener, whose certificate is the
        // internal self-signed pair the compose stack generates.
        assert_eq!(text(&config["listen"]["tls"][0]), "0.0.0.0:5061");
        assert_eq!(
            text(&config["tls"]["certificate"]),
            "/etc/siphon/tls/tls.crt"
        );
        assert_eq!(
            text(&config["tls"]["private_key"]),
            "/etc/siphon/tls/tls.key"
        );
        assert_eq!(text(&config["domain"]["local"][0]), "office.example.com");
        assert_eq!(text(&config["domain"]["local"][1]), "192.0.2.10");
        assert_eq!(text(&config["advertised_address"]), "192.0.2.10");
        assert_eq!(
            text(&config["script"]["path"]),
            "/etc/siphon/scripts/pbx_register.py"
        );
        // REGISTER authenticates against the sip_credentials view as pre-hashed HA1s.
        assert_eq!(text(&config["auth"]["backend"]), "database");
        assert_eq!(
            text(&config["auth"]["database"]["url"]),
            "postgresql://siphon_sip@postgres:5432/siphon_pbx"
        );
        assert_eq!(text(&config["auth"]["database"]["query"]), CREDENTIAL_QUERY);
        assert_eq!(config["auth"]["database"]["ha1"].as_bool(), Some(true));
        assert_eq!(text(&config["registrar"]["backend"]), "memory");
        assert_eq!(text(&config["control"]["listen"]), "127.0.0.1:9092");
        let app = &config["control"]["apps"][0];
        assert_eq!(text(&app["name"]), "pbx");
        assert_eq!(text(&app["token"]), "3f9a0c5e7b1d");
        assert_eq!(app["per_call_connect"].as_bool(), Some(false));
        assert_eq!(text(&app["on_lost"]), "hangup");
        // Calls reach the control app with no script: the inbound handoff, un-answered.
        assert_eq!(text(&config["control"]["inbound"]["app"]), "pbx");
        assert_eq!(text(&config["control"]["inbound"]["mode"]), "deferred");
        assert_eq!(
            config["control"]["limits"]["handoff_deadline_ms"].as_u64(),
            Some(3_000)
        );
        assert_eq!(text(&config["media"]["backend"]), "siphon-rtp");
        assert_eq!(
            text(&config["media"]["siphon_rtp"]["address"]),
            "127.0.0.1:8081"
        );
        assert_eq!(
            text(&config["media"]["siphon_rtp"]["control_secret"]),
            "a1b2c3d4e5f6"
        );
        assert_eq!(
            text(&config["tracing"]["hep"]["endpoint"]),
            "127.0.0.1:9060"
        );
        assert_eq!(text(&config["tracing"]["hep"]["transport"]), "udp");
        assert_eq!(
            text(&config["metrics"]["prometheus"]["listen"]),
            "0.0.0.0:8888"
        );
    }

    #[test]
    fn nothing_else_is_set() {
        let config = rendered();
        let mut keys: Vec<&str> = config
            .as_mapping()
            .unwrap_or_else(|| panic!("the document is not a mapping"))
            .keys()
            .map(text)
            .collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            vec![
                "advertised_address",
                "auth",
                "control",
                "domain",
                "extensions",
                "gateway",
                "listen",
                "media",
                "metrics",
                "registrar",
                "script",
                "security",
                "server",
                "tls",
                "tracing"
            ]
        );
    }

    #[test]
    fn the_carriers_are_read_from_siphon_pbx_rather_than_this_file() {
        let config = rendered();
        let gateway = &config["gateway"];
        assert_eq!(text(&gateway["backend"]), "http");
        assert_eq!(
            text(&gateway["http"]["url"]),
            "http://127.0.0.1:8080/internal/gateways"
        );
        assert_eq!(text(&gateway["http"]["auth_header"]), "Bearer test-token");
        // Short enough that a trunk added in the UI works without anyone restarting anything.
        assert!(
            gateway["http"]["refresh_secs"]
                .as_u64()
                .is_some_and(|seconds| seconds <= 30),
            "the carriers are re-read often enough to matter"
        );
    }

    #[test]
    fn a_carrier_leg_is_offered_plain_rtp_and_a_phone_leg_the_secure_one() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for direction in ["offer", "answer"] {
            assert_eq!(
                text(&profiles[TRUNK_PROFILE][direction]["transport_protocol"]),
                "RTP/AVP",
                "a carrier takes plain RTP ({direction})"
            );
            assert_eq!(
                text(&profiles[PHONE_PROFILE][direction]["transport_protocol"]),
                "RTP/SAVP",
                "a phone that asked for SRTP gets it back ({direction})"
            );
            // Both replace the connection address, so a phone's private one never leaves the building.
            let replaced: Vec<&str> = profiles[TRUNK_PROFILE][direction]["replace"]
                .as_sequence()
                .unwrap_or_else(|| panic!("replace is not a sequence"))
                .iter()
                .map(text)
                .collect();
            assert!(
                replaced.contains(&"session-connection"),
                "the relay owns the connection address ({direction})"
            );
        }
        // The single anchored leg names no transport: it keeps whatever the one side asked for.
        assert!(
            profiles[ANCHOR_PROFILE]["offer"]["transport_protocol"].is_null(),
            "the prompt anchor does not force a transport"
        );
    }

    #[test]
    fn a_phone_leg_latches_onto_where_its_media_really_comes_from() {
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for direction in ["offer", "answer"] {
            let gates: Vec<&str> = profiles[PHONE_PROFILE][direction]["flags"]
                .as_sequence()
                .unwrap_or_else(|| panic!("the phone leg names no flags ({direction})"))
                .iter()
                .map(text)
                .collect();
            assert!(
                gates.contains(&PHONE_GATE),
                "a phone behind NAT answers with its LAN address, so its leg latches ({direction})"
            );
            // The weakest gate is set on the one leg that cannot do without it, and nowhere else.
            assert!(
                profiles[TRUNK_PROFILE][direction]["flags"].is_null(),
                "a carrier signals a routable address and keeps the strict gate ({direction})"
            );
            assert!(
                profiles[ANCHOR_PROFILE][direction]["flags"].is_null(),
                "the prompt anchor keeps the strict gate ({direction})"
            );
        }
    }

    #[test]
    fn no_leg_is_handed_a_source_hint_while_the_proxy_is_the_source() {
        // `received_from` would tell the engine where a party's signalling came from. Through the TLS
        // proxy that is the proxy, not the phone, so the hint would aim the relay at the proxy for the
        // pre-latch window — a worse guess than the private address the phone signalled. See PHONE_GATE.
        let config = rendered();
        let profiles = &config["media"]["profiles"];
        for profile in [ANCHOR_PROFILE, TRUNK_PROFILE, PHONE_PROFILE] {
            for direction in ["offer", "answer"] {
                assert!(
                    profiles[profile][direction]["received_from"].is_null(),
                    "{profile} carries no source hint ({direction})"
                );
            }
        }
    }

    #[test]
    fn the_product_names_itself_on_the_wire() {
        let config = rendered();
        assert_eq!(text(&config["server"]["server_header"]), "SIPhon PBX");
        assert_eq!(text(&config["server"]["user_agent_header"]), "SIPhon PBX");
    }

    #[test]
    fn only_the_fronting_proxy_is_exempt_from_the_abuse_controls() {
        // Not the private address space it happens to sit in. Every phone's SIP arrives through the
        // proxy, so the proxy needs the exemption; nothing else on 10/8 or 192.168/16 ever did.
        let config = rendered();
        assert_eq!(trusted_cidrs(&config), vec!["192.0.2.7/32"]);
        for wider in ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"] {
            assert!(
                !trusted_cidrs(&config).contains(&wider),
                "{wider} is no longer exempt wholesale"
            );
        }
    }

    #[test]
    fn several_proxy_networks_are_all_exempt() {
        let mut telephony = telephony();
        telephony.sip_tls_proxy_cidrs =
            vec!["192.0.2.7/32".to_owned(), "2001:db8::7/128".to_owned()];
        let yaml = render(&telephony).unwrap_or_else(|error| panic!("render: {error}"));
        let config: Value =
            serde_yaml_ng::from_str(&yaml).unwrap_or_else(|error| panic!("not YAML: {error}"));
        assert_eq!(
            trusted_cidrs(&config),
            vec!["192.0.2.7/32", "2001:db8::7/128"]
        );
    }

    #[test]
    fn an_exemption_siphon_sip_would_drop_or_stretch_too_far_is_refused() {
        // siphon-sip drops an entry it cannot parse without a word, and would take a /0 at face value.
        // Both are silent in the running stack, so they stop here.
        for value in [
            "198.51.100.7",
            "0.0.0.0/0",
            "::/0",
            "192.0.2.0/33",
            "not a cidr",
            "192.0.2.0/",
            "/24",
        ] {
            let mut telephony = telephony();
            telephony.sip_tls_proxy_cidrs = vec![value.to_owned()];
            assert_eq!(
                render(&telephony),
                Err(RenderError::ProxyNetwork {
                    value: value.to_owned()
                }),
                "{value} must not reach siphon-sip"
            );
        }
        let mut telephony = telephony();
        telephony.sip_tls_proxy_cidrs = Vec::new();
        assert_eq!(render(&telephony), Err(RenderError::NoProxyNetworks));
    }

    #[test]
    fn a_plain_anchor_profile_is_offered_for_prompt_legs() {
        let config = rendered();
        let profile = &config["media"]["profiles"][ANCHOR_PROFILE];
        for direction in ["offer", "answer"] {
            let flags = &profile[direction];
            assert_eq!(text(&flags["ice"]), "remove", "{direction} ice");
            assert_eq!(text(&flags["dtls"]), "off", "{direction} dtls");
            assert_eq!(text(&flags["replace"][0]), "origin", "{direction} replace");
            // transport_protocol is unset so an SDES-SRTP leg is not downgraded to plaintext RTP.
            assert!(
                flags["transport_protocol"].is_null(),
                "{direction} must not force a transport protocol"
            );
        }
    }

    #[test]
    fn the_internal_hop_shares_the_port_a_phone_reaches_by_default() {
        // Deliberate, and the reason it is asserted: siphon-sip writes the port it BOUND into the
        // Contact and Record-Route it hands a phone — `advertise` sets the host only — so a hop on a
        // port of its own tells the phone to send in-dialog requests where the proxy does not listen.
        // On the compose network the proxy is in another namespace, so the same number is free on both
        // and the phone is handed a port that is really served. Only a stack sharing the host's
        // namespace has to diverge, and then both sides move together (the test below).
        let config = rendered();
        let listeners: Vec<&str> = config["listen"]["tls"]
            .as_sequence()
            .unwrap_or_else(|| panic!("listen.tls is not a sequence"))
            .iter()
            .map(text)
            .collect();
        assert_eq!(listeners, vec!["0.0.0.0:5061"]);
    }

    #[test]
    fn a_stack_on_the_host_namespace_keeps_the_internal_hop_to_loopback() {
        // There the proxy holds 5061 on this very machine, so the hop takes a port of its own and a
        // phone can reach it only by reusing the connection its ring arrived on (upstream P23).
        let mut telephony = telephony();
        telephony.tls_listen = "127.0.0.1:5062".to_owned();
        let config: Value = serde_yaml_ng::from_str(&render(&telephony).expect("render"))
            .expect("the rendered configuration parses");
        assert_eq!(text(&config["listen"]["tls"][0]), "127.0.0.1:5062");
    }

    #[test]
    fn a_tls_listener_backs_the_re_encrypted_hop_from_the_proxy() {
        // The proxy terminates the phone's TLS and re-encrypts to this listener, rather than
        // forwarding plain TCP: only a TLS (or WS) inbound connection is registered for reuse, so this
        // is what lets siphon-sip ring a phone that registered through the proxy. The listener needs a
        // certificate, so the block must always be present alongside it.
        let config = rendered();
        let tls_listeners: Vec<&str> = config["listen"]["tls"]
            .as_sequence()
            .unwrap_or_else(|| panic!("listen.tls is not a sequence"))
            .iter()
            .map(text)
            .collect();
        assert_eq!(tls_listeners, vec!["0.0.0.0:5061"]);
        assert_eq!(
            text(&config["tls"]["certificate"]),
            "/etc/siphon/tls/tls.crt"
        );
        assert_eq!(
            text(&config["tls"]["private_key"]),
            "/etc/siphon/tls/tls.key"
        );
    }

    #[test]
    fn a_value_siphon_sip_would_expand_from_its_environment_is_refused() {
        let mut telephony = telephony();
        telephony.control_token = "abc${HOME}".to_owned();
        assert_eq!(
            render(&telephony),
            Err(RenderError::Expansion {
                field: "control token"
            })
        );
        let mut telephony = self::telephony();
        telephony.local_domains = vec!["${DOMAIN}".to_owned()];
        assert_eq!(
            render(&telephony),
            Err(RenderError::Expansion {
                field: "local domain"
            })
        );
    }

    #[test]
    fn the_same_settings_always_render_the_same_file() {
        assert_eq!(render(&telephony()), render(&telephony()));
    }
}
