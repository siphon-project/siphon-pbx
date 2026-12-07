//! Process configuration: where to listen and which database to use.
//!
//! Everything about the PBX itself (extensions, flows, the organisation's time zone) lives in the
//! database and is edited in the UI. This is only what the process needs before it can reach the
//! database. It comes from an optional YAML file, then environment variables, which is how the
//! compose file sets it; a bare binary on a developer machine needs neither.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::hostnames::PublicAddress;
use crate::https::Destinations;
use crate::seal::MasterKey;
use crate::second_factor_policy::SecondFactorConfig;
use crate::security_policy::SecurityConfig;
use crate::voice_bots::{PrivateNetworks, VoiceRuntime};

/// Where siphon-pbx listens when nothing says otherwise: loopback, so a bare binary is not reachable
/// from the network until someone decides it should be.
pub const DEFAULT_LISTEN: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8080));
/// The database a bare binary connects to when nothing says otherwise.
pub const DEFAULT_DATABASE_URL: &str = "postgresql://siphon_pbx@localhost:5432/siphon_pbx";
/// How many Postgres connections the process keeps at most.
pub const DEFAULT_POOL_SIZE: usize = 16;
/// The control-plane application name siphon-sip hands calls to, unless configured otherwise.
pub const DEFAULT_CONTROL_APP: &str = "pbx";
/// Where siphon-sip's script serves the message-summary push route in the shipped telephony stack.
pub const DEFAULT_SIP_NOTIFY_URL: &str = "http://127.0.0.1:8090";

/// How every YAML file siphon-pbx reads is parsed: `siphon-pbx.yaml` here and `brand.yaml`.
///
/// YAML 1.2, as the parser reads it by default, with two of its YAML 1.1 conveniences turned off so a
/// file means what it meant before the parser changed: only `true` and `false` are booleans (`yes`,
/// `no`, `on` and `off` are refused where a boolean is wanted rather than read as one), and `<<` is an
/// ordinary key, so a merge key is refused as an unknown field instead of being expanded. Duplicate
/// keys and more than one document are refused, as before.
fn yaml_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        strict_booleans: true,
        merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary,
        duplicate_keys: serde_saphyr::DuplicateKeyPolicy::Error,
    }
}

/// A YAML file that could not be read as what it should hold: where in the file, by key path and by
/// line and column, and why.
#[derive(Debug)]
pub struct YamlError {
    /// The key path the error is about, such as `database.pool_size`, or `None` for the document
    /// itself (a syntax error, or a file that is not a mapping).
    pub key: Option<String>,
    /// The parser's error, which carries the line and column and the offending line.
    pub source: Box<serde_saphyr::Error>,
}

impl std::fmt::Display for YamlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.key {
            Some(key) => write!(formatter, "{key}: {}", self.source),
            None => write!(formatter, "{}", self.source),
        }
    }
}

impl std::error::Error for YamlError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.source.as_ref())
    }
}

/// Read `text` as a `T`, parsed as [`yaml_options`] says, naming the key path of any error.
pub(crate) fn from_yaml<T: serde::de::DeserializeOwned>(text: &str) -> Result<T, YamlError> {
    let mut key = None;
    serde_saphyr::with_deserializer_from_str_with_options(text, yaml_options(), |deserializer| {
        serde_path_to_error::deserialize(deserializer).map_err(|error| {
            // A key the path cannot spell (a map key that is an enum, such as a brand file's kind) is
            // left out rather than shown as `?`: `assets` still says where to look.
            let segments: Vec<String> = error
                .path()
                .iter()
                .filter(|segment| !matches!(segment, serde_path_to_error::Segment::Unknown))
                .map(ToString::to_string)
                .collect();
            if !segments.is_empty() {
                key = Some(segments.join("."));
            }
            // The parser's own error, so it still gets the line, the column and the snippet.
            error.into_inner()
        })
    })
    .map_err(|source| YamlError {
        key,
        source: Box::new(source),
    })
}

/// A configuration problem, reported before anything starts.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is not valid configuration: {source}")]
    Parse { path: PathBuf, source: YamlError },
    #[error("{variable} is not valid: {reason}")]
    Environment {
        variable: &'static str,
        reason: String,
    },
    #[error("{0}")]
    Invalid(String),
}

/// The process configuration.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// Address and port of the HTTP server (API and UI).
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
    /// The address people use to reach the UI, such as `https://pbx.example.com`. Used for the
    /// setup link in the log, and an `https` address marks the session cookie secure.
    #[serde(default)]
    pub public_url: Option<String>,
    /// Where Prometheus metrics and the health check are served, if anywhere. Kept off the API's
    /// address on purpose: give it an address the monitoring stack can reach and nothing else.
    #[serde(default)]
    pub metrics_listen: Option<SocketAddr>,
    /// Where captured SIP and RTCP arrive over HEP, if anywhere. siphon-sip and siphon-rtp send
    /// here continuously, so any call can be read back afterwards.
    #[serde(default)]
    pub hep_listen: Option<SocketAddr>,
    /// Where siphon-sip's TLS listener binds (`SIPHON_PBX_SIP_TLS_LISTEN`, the value `init-telephony`
    /// renders it from), so a captured TLS leg can show the PBX's public side instead of the proxy's
    /// internal hop. Unset, or binding every interface, shows the packets as siphon-sip reported them.
    /// See [`crate::capture::hop::TlsHop`].
    #[serde(default)]
    pub sip_tls_listen: Option<String>,
    /// A HEP authenticate key senders must carry, when one is configured.
    #[serde(default)]
    pub hep_key: Option<String>,
    /// How long captured SIP and RTCP are kept, in days. A day of traffic is one partition, and a
    /// partition past the window is dropped whole, so a day is the finest this is honoured to.
    #[serde(default = "default_retention_days")]
    pub capture_retention_days: u16,
    /// How long a recorded call's audio is kept, in days.
    ///
    /// Longer than captured SIP by default, because the two are read for different reasons: a capture is
    /// read while something is going wrong now, a recording when a dispute or a review comes up weeks
    /// later. It is a deployment setting and not an organisation's, deliberately: it bounds a disk that
    /// whoever runs the box has to size, and a per-organisation window would let one tenant fill it.
    #[serde(default = "default_recording_retention_days")]
    pub recording_retention_days: u16,
    /// How many calls placed through the API one organisation may have up at once. A deployment setting
    /// rather than an organisation's, because what it bounds is the deployment's trunks and its bill, and an
    /// organisation that could raise its own cap would make it no cap. See
    /// [`crate::originate::DEFAULT_CONCURRENT_CALLS`].
    #[serde(default = "default_originate_concurrent_calls")]
    pub originate_concurrent_calls: u32,
    /// How many calls one organisation may ask for through the API in a minute.
    #[serde(default = "default_originate_calls_per_minute")]
    pub originate_calls_per_minute: u32,
    /// How long a recorded call's upload waits after its first failed attempt before the next one, in
    /// seconds; the wait doubles with every attempt after, up to an hour. See
    /// [`crate::recording_upload::Policy`]. Set short only to watch a retry in an end-to-end test.
    #[serde(default = "default_recording_delivery_first_retry_seconds")]
    pub recording_delivery_first_retry_seconds: u64,
    #[serde(default)]
    pub database: DatabaseConfig,
    /// A Redis or Valkey for siphon-sip's registrar; see [`RedisConfig`]. Unset keeps it in memory.
    #[serde(default)]
    pub redis: RedisConfig,
    /// The TURN relay browsers are given credentials for.
    #[serde(default)]
    pub turn: crate::turn_config::TurnConfig,
    /// siphon-sip's control plane, when this process takes live calls. Without it the API, the UI
    /// and capture work and no call is handed to this process.
    #[serde(default)]
    pub control: Option<ControlConfig>,
    /// A file holding the master key that secrets kept in the database are sealed under, as 64
    /// hexadecimal characters; `init-secrets` creates one. Without it no such secret can be stored.
    #[serde(default)]
    pub master_key_file: Option<PathBuf>,
    /// A file holding the password of the login role siphon-sip's credential backend connects as
    /// (`siphon_sip`, a member of the read-only `siphon_sip_auth`); `init-secrets` creates one. When
    /// set, siphon-pbx ensures that role exists with this password at start. Only the telephony stack
    /// needs it.
    #[serde(default)]
    pub sip_auth_password_file: Option<PathBuf>,
    /// A file holding the shared token siphon-sip presents on siphon-pbx's internal routes (its
    /// provisioning polls, and its script's subscription and third-party REGISTER questions);
    /// `init-secrets` creates one. When set, those routes are served and require it. Only the telephony
    /// stack needs it.
    #[serde(default)]
    pub registration_token_file: Option<PathBuf>,
    /// Where siphon-sip's script serves the route that sends a NOTIFY, as `http://<ip>:<port>`. A
    /// mailbox whose messages change is pushed there, so a phone's message-waiting light follows the
    /// mailbox. It shares the registration token, so without one nothing is pushed. Only the telephony
    /// stack sets it; the default is the loopback address the stack's script listens on.
    #[serde(default = "default_sip_notify_url")]
    pub sip_notify_url: String,
    /// Where siphon-sip serves its admin HTTP API, as `http://<address>:<port>`, which is what the
    /// operator console's System view reads siphon-sip's own state through: its registrations, its live
    /// calls with per-branch outcomes, its bans and its recent warnings.
    ///
    /// Needs [`Config::admin_token_file`] beside it, and one without the other is refused rather than
    /// half-applied: the API answers 401 to an unauthenticated read, and siphon-sip scores every refusal
    /// toward an auto-ban of this address, so a URL without a token is a configuration that would make
    /// siphon-pbx attack itself. Unset means the System view says siphon-sip is not configured for it,
    /// which is a different thing from siphon-sip being down and is shown differently.
    #[serde(default)]
    pub sip_admin_url: Option<String>,
    /// A file holding the bearer token siphon-sip's admin API requires; `init-secrets` creates one, and
    /// `init-telephony` renders the same secret into siphon-sip's own configuration.
    #[serde(default)]
    pub admin_token_file: Option<PathBuf>,
    /// Where siphon-rtp serves `--metrics-addr`, as `http://<address>:<port>`. It is the whole of the
    /// media engine's HTTP surface: `/metrics`, `/healthz` and `/readyz`, and no log and no per-call
    /// listing. Unset means the System view says so.
    #[serde(default)]
    pub media_metrics_url: Option<String>,
    /// Where the stack's Prometheus is, as `http://<host>:<port>`. Rates come from it, because every
    /// number the three components expose is a gauge or a counter and a counter is not a rate. Unset means
    /// the System view shows its graphs as unavailable rather than as flat lines at zero.
    #[serde(default)]
    pub prometheus_url: Option<String>,
    /// Where the deployment's own voice runtime serves the media WebSocket, as `ws://<host>:<port>/<path>`
    /// or `wss://`. Set by the voice overlay and by nothing else, which is what makes running bots opt in:
    /// unset, no bot of this kind can be created and one restored from a dump takes its block's
    /// unavailable port.
    ///
    /// Needs [`Config::voice_runtime_token_file`] beside it, and one without the other is refused rather
    /// than half-applied: the brief a bot reads carries this organisation's provider keys, so an address
    /// with no token would be an address nothing could authenticate to.
    #[serde(default)]
    pub voice_runtime_url: Option<String>,
    /// A file holding the token the voice runtime presents when it reads a call's brief; `init-secrets`
    /// creates one, and the overlay hands the same file to the runtime.
    #[serde(default)]
    pub voice_runtime_token_file: Option<PathBuf>,
    /// Private networks a voice bot may be reached on over plain `ws://`, as CIDRs, for a bot that runs on
    /// a machine of the operator's own without a certificate. Empty, as it is by default, a bot is reached
    /// over `wss://` or over `ws://` to a loopback address written out and nothing else. Each must lie
    /// inside a private range and is checked at load; see [`crate::voice_bots::PrivateNetworks`].
    #[serde(default)]
    pub voice_bot_private_networks: Vec<String>,
    /// A directory that may hold `GeoLite2-Country.mmdb` and `GeoLite2-ASN.mmdb`, the operator's own
    /// downloads under their MaxMind licence, which the deployment's country and network rules place
    /// addresses with ([`crate::geo`]). Unset, as it is by default, geo is unavailable: the console says so
    /// and a rule is refused. Read at start and whenever a file changes.
    #[serde(default)]
    pub geoip_dir: Option<PathBuf>,
    /// The TLS proxy's directory, the volume this process shares with Caddy (`deploy/docker-compose.tls.yml`
    /// mounts it at `/proxy`): where the rendered Caddyfile and Caddy's admin socket are. Set, the
    /// deployment's address rules ([`crate::proxy_rules`]) can be changed from the console and are loaded
    /// into the proxy as they are saved. Unset, as it is by default, they can be read but not changed.
    /// Checked at load to be a path the render can name.
    #[serde(default)]
    pub proxy_dir: Option<PathBuf>,
    /// Where the TLS proxy keeps its certificates, which the render of its configuration names
    /// ([`crate::caddy::CertificateStorage`]): Caddy's own data volume by default, or Postgres, shared by
    /// every node serving the same names. Only which storage: the connection string is Caddy's alone.
    #[serde(default)]
    pub caddy_storage: crate::caddy::CertificateStorage,
    /// Which kind of authority the TLS proxy issues from, read from the same `SIPHON_PBX_CERTIFICATE_ISSUER`
    /// Caddy reads ([`crate::caddy::CertificateIssuer`]): the wildcard certificate's site restates it.
    #[serde(default)]
    pub certificate_issuer: crate::caddy::CertificateIssuer,
    /// siphon-pbx as an application server on an IMS core's Service Control interface (ISC). Empty, as
    /// it is by default, no call is treated as one an S-CSCF handed over, whatever headers it carries.
    #[serde(default)]
    pub isc: IscConfig,
    /// Which siphon-pbx node this process is, when more than one runs on one database. Recorded on the
    /// process's registry row, shown in the System view, and rendered into its siphon-sip as
    /// `server.instance_id` by `init-telephony`, which reads it from this same configuration.
    ///
    /// Defaults to [`crate::instances::NodeId::DEFAULT`], the identity every release before node ids
    /// rendered, so a single-node deployment that sets nothing keeps the calls the media engine holds for it
    /// across the upgrade. Each node of a multi-node deployment sets its own, stable across restarts; see
    /// [`crate::instances::NodeId`] for why a hostname is the wrong default in a container.
    #[serde(default)]
    pub node_id: crate::instances::NodeId,
    /// The address the other nodes on this database reach this one at, when more than one runs. Recorded on
    /// the process's registry row and shown in the System view beside its node id. An IP address, without a
    /// port. Not configured, as it is by default, nothing reaches this node from another.
    #[serde(default)]
    pub cluster_address: Option<std::net::IpAddr>,
    /// The networks the other nodes send their SIP from (`SIPHON_PBX_CLUSTER_NETWORK`), as CIDRs. A call
    /// carrying another node's signed hop header is acted on only from inside one of them; from anywhere
    /// else it is dropped and counted, whatever its signature. They are also rendered into siphon-sip's
    /// abuse-control exemptions, for the reason a carrier's are: a node never presents a digest, so it could
    /// never clear a score. Empty, as it is by default, no call is ever taken as another node's.
    #[serde(default)]
    pub cluster_network: Vec<String>,
    /// The deployment as a Microsoft Teams Direct Routing SBC. Off, as it is by default, until an SBC FQDN
    /// is named; nothing about a deployment without one changes.
    #[serde(default)]
    pub teams: TeamsConfig,
    /// The deployment as a WhatsApp Business Calling endpoint. Off, as it is by default, until Meta's
    /// signalling networks are named; nothing about a deployment without them changes.
    #[serde(default)]
    pub whatsapp: WhatsAppConfig,
    /// The deployment as an Arnacon app endpoint. Off, as it is by default, until a domain is named. Calls
    /// are not routed by it yet: it only enables the line bindings.
    #[serde(default)]
    pub arnacon: ArnaconConfig,
    /// Where a remote announcement's endpoint may be, beyond the public internet. Both settings are the
    /// operator's alone: an organisation types the endpoint's address, so it cannot be the one to say
    /// which networks that address may reach.
    #[serde(default)]
    pub remote_announcements: RemoteAnnouncementsConfig,
    /// Whether every operator, or every organisation's users, must have a second factor, and the grace
    /// they get to enrol. See [`crate::second_factor_policy`].
    #[serde(default)]
    pub second_factor: SecondFactorConfig,
    /// How an account is locked after repeated wrong passwords and how long a session may sit unused. See
    /// [`crate::security_policy`].
    #[serde(default)]
    pub security: SecurityConfig,
    /// Where an organisation's identity provider may be, beyond the public internet. The operator's alone,
    /// for the reason above: an administrator types the provider's address.
    #[serde(default)]
    pub identity_providers: IdentityProvidersConfig,
    /// The networks of the proxies in front of the HTTP server, whose `X-Forwarded-For` is believed.
    ///
    /// A request is from the address that connected unless that address is in one of these networks;
    /// then it is from the rightmost `X-Forwarded-For` entry that is not itself in one, which is the
    /// address the last trusted proxy saw. Anything a client writes into the header itself sits to the
    /// left of that and is never read, and a client connecting straight to the HTTP port, from outside
    /// these networks, cannot name an address at all. The address decides which sign-in throttle a
    /// request counts toward.
    ///
    /// Defaults to [`DEFAULT_TRUSTED_PROXIES`]: loopback and the private ranges, which is where a proxy
    /// on the same machine or the same container network connects from. A deployment whose HTTP port is
    /// reachable from a private network that is not its own proxy narrows it to the proxy's address.
    #[serde(default = "default_trusted_proxies")]
    pub trusted_proxies: Vec<String>,
    /// Serve exactly one organisation, the one with this external reference (`SIPHON_PBX_SINGLE_ORGANISATION`),
    /// whatever host a request names. For a deployment embedded in another product's interface behind that
    /// product's own reverse proxy, where each install is one organisation and the Host header is whatever
    /// the proxy sends. The organisation is created at start when no organisation has the reference. Unset, as
    /// it is by default, hosts decide the site as they always have. Refused together with anything that needs
    /// an organisation to have hostnames of its own: Teams and the TLS proxy's settings.
    #[serde(default)]
    pub single_organisation: Option<String>,
    /// The origins allowed to frame the web interface (`SIPHON_PBX_FRAME_ANCESTORS`), each one exact
    /// `scheme://host[:port]`; see `frame_ancestors`. Set, the content security policy's `frame-ancestors`
    /// names them and `X-Frame-Options` is left out, since it cannot name an origin. Empty, as it is by
    /// default, no page may frame the interface.
    #[serde(default)]
    pub frame_ancestors: Vec<String>,
    /// The networks a trusted reverse proxy connects from (`SIPHON_PBX_TRUSTED_PROXY_SOURCES`), for sign-in
    /// by that proxy: a request whose connecting address is in one of them and that carries the proxy's
    /// secret is the user its identity headers name, and nobody signs in any other way. Needs
    /// [`Config::trusted_proxy_secret_file`] beside it and single-organisation mode; empty, as it is by
    /// default, leaves sign-in as it always was.
    #[serde(default)]
    pub trusted_proxy_sources: Vec<String>,
    /// A file holding the secret the trusted reverse proxy sends in `X-Siphon-Pbx-Proxy-Secret`
    /// (`SIPHON_PBX_TRUSTED_PROXY_SECRET_FILE`). Needs [`Config::trusted_proxy_sources`] beside it.
    #[serde(default)]
    pub trusted_proxy_secret_file: Option<PathBuf>,
    /// The XCAP server for an IMS line's supplementary services (TS 24.623); see [`XcapConfig`]. Unset, as it
    /// is by default, nothing is served.
    #[serde(default)]
    pub xcap: XcapConfig,
}

/// The proxies trusted to name the client, unless the deployment says otherwise: loopback, the RFC 1918
/// ranges and IPv6 unique local addresses (RFC 4193), where a proxy beside siphon-pbx connects from.
pub const DEFAULT_TRUSTED_PROXIES: [&str; 6] = [
    "127.0.0.0/8",
    "::1/128",
    "10.0.0.0/8",
    "172.16.0.0/12",
    "192.168.0.0/16",
    "fc00::/7",
];

/// The shortest secret a trusted reverse proxy may have, in characters.
pub const MIN_TRUSTED_PROXY_SECRET: usize = 32;

fn default_trusted_proxies() -> Vec<String> {
    DEFAULT_TRUSTED_PROXIES.map(str::to_owned).to_vec()
}

/// Where Microsoft Teams' SIP proxies are, in the order Direct Routing tries them: `sip`, then `sip2`, then
/// `sip3`, each on 5061 over TLS. Microsoft's own published service names, not an example.
pub const TEAMS_PROXIES: [&str; 3] = [
    "sip.pstnhub.microsoft.com:5061",
    "sip2.pstnhub.microsoft.com:5061",
    "sip3.pstnhub.microsoft.com:5061",
];

/// The gateway group siphon-sip is served Microsoft's proxies as, over the internal gateway route: what a
/// ring toward a Teams user is placed through in the calls change. A trunk's group is its id, a UUID, so
/// this name cannot collide with one.
pub const TEAMS_GATEWAY_GROUP: &str = "teams";

/// The address ranges Microsoft Teams' SIP proxies send from, as Microsoft publishes them for Direct
/// Routing: two IPv4 `/14`s and one IPv6 `/40`. Wider than any trunk network may be, which is why they are
/// read with `trunks::SourceNetwork::parse_deployment_network`.
pub const TEAMS_SIGNALLING_NETWORKS: [&str; 3] =
    ["52.112.0.0/14", "52.120.0.0/14", "2603:1063:400::/40"];

/// The port Microsoft reaches the SBC on unless the operator says otherwise: the example port in
/// Microsoft's own Direct Routing documentation, and clear of every listener this stack already has.
pub const DEFAULT_TEAMS_PORT: u16 = 5068;

/// The deployment as a Microsoft Teams Direct Routing SBC: one public TLS listener, one certificate, and
/// one FQDN that every organisation's derived trunk is a subdomain of (`<label>.<base>`, the label being
/// `tenants::teams_label`).
///
/// **Enabled exactly when [`TeamsConfig::sbc_fqdn`] is set**, and then [`TeamsConfig::certificate_dir`] is
/// required: a listener with no certificate is one Microsoft cannot complete a handshake with.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamsConfig {
    /// The SBC's base FQDN: the carrier trunk Microsoft's OPTIONS go to, and what every organisation's
    /// derived trunk is a subdomain of. A name, never an address, because it is what the certificate
    /// covers and what a customer tenant verifies a subdomain of.
    #[serde(default)]
    pub sbc_fqdn: Option<String>,
    /// The port of the Teams listener, which is the `-SIPSignalingPort` of the carrier trunk.
    #[serde(default = "default_teams_port")]
    pub port: u16,
    /// The directory holding `fullchain.pem` and `privkey.pem`, as siphon-sip sees it: the certificate
    /// for `<base>` and `*.<base>`. Absolute, since siphon-sip resolves it in its own container.
    #[serde(default)]
    pub certificate_dir: Option<PathBuf>,
    /// The networks Microsoft's SIP proxies send from: trusted, and exempt from the abuse controls.
    #[serde(default = "default_teams_signalling_networks")]
    pub signalling_networks: Vec<String>,
    /// Microsoft's SIP proxies as `host:port`, in the order they are tried. Overridden only to point the
    /// end-to-end test at a fake.
    #[serde(default = "default_teams_proxies")]
    pub proxies: Vec<String>,
    /// A PEM bundle of the authorities Microsoft's proxies' certificates must chain to, as siphon-sip sees
    /// it. **Set, siphon-sip verifies every proxy it dials or probes** (siphon-sip 1.15.1's `verify_server`):
    /// the chain against this bundle, and the proxy's host as a SIP domain, an exact name with no wildcard
    /// (RFC 5922 section 7). Unset, the connection is encrypted and not authenticated, which is what every
    /// release before this one did.
    ///
    /// **Not siphon-sip's bundled roots, and that is measured rather than assumed.** On 2026-10-20 all three
    /// of `sip`, `sip2` and `sip3.pstnhub.microsoft.com` served a leaf naming all three exactly (no wildcard
    /// needed), issued by `DigiCert SHA2 Secure Server CA`, which chains to `DigiCert Global Root CA`. That
    /// root is not in the Mozilla set siphon-sip 1.15.1 bundles (`webpki-roots` 1.0.9 has `DigiCert Global
    /// Root G2` and `G3`, not it), so verifying against the bundled roots would refuse every call to Teams.
    /// The bundle given here replaces those roots for every verified connection, and only the Teams legs and
    /// the Teams probes are verified, so it holds what Microsoft's chains end at and nothing else.
    #[serde(default)]
    pub server_ca: Option<PathBuf>,
}

impl Default for TeamsConfig {
    fn default() -> Self {
        Self {
            sbc_fqdn: None,
            port: DEFAULT_TEAMS_PORT,
            certificate_dir: None,
            signalling_networks: default_teams_signalling_networks(),
            proxies: default_teams_proxies(),
            server_ca: None,
        }
    }
}

fn default_teams_port() -> u16 {
    DEFAULT_TEAMS_PORT
}

fn default_teams_signalling_networks() -> Vec<String> {
    TEAMS_SIGNALLING_NETWORKS.map(str::to_owned).to_vec()
}

fn default_teams_proxies() -> Vec<String> {
    TEAMS_PROXIES.map(str::to_owned).to_vec()
}

/// One of Microsoft's SIP proxies, as a host and a port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamsProxy {
    pub host: String,
    pub port: u16,
}

impl TeamsProxy {
    /// `host:port`, the host a name or an IPv4 literal, or an IPv6 literal in brackets. The port is
    /// required: Microsoft's proxies are on 5061, not on the SIP default a bare host would imply.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let (host, port) = text
            .rsplit_once(':')
            .ok_or_else(|| format!("{text:?} names no port; write it as host:port"))?;
        let port = port
            .parse::<u16>()
            .ok()
            .filter(|port| *port != 0)
            .ok_or_else(|| format!("{text:?}: {port:?} is not a port"))?;
        let literal = host
            .strip_prefix('[')
            .and_then(|inner| inner.strip_suffix(']'))
            .is_some_and(|inner| inner.parse::<std::net::Ipv6Addr>().is_ok());
        if !literal && crate::hostnames::Hostname::parse(host).is_err() {
            return Err(format!("{text:?}: {host:?} is not a host"));
        }
        Ok(Self {
            host: host.to_ascii_lowercase(),
            port,
        })
    }
}

impl TeamsConfig {
    /// The SBC's base FQDN when Teams is enabled, in the canonical form `hostnames::Hostname` writes (lower
    /// case, no trailing dot), so the listener, the certificate's names and the probe's From all agree.
    /// `None` is a deployment without Teams: unset, blank, or (refused at load, so only for a configuration
    /// built by hand) not a name.
    pub fn sbc_fqdn(&self) -> Option<String> {
        self.configured_fqdn()
            .and_then(|fqdn| crate::hostnames::Hostname::parse(fqdn).ok())
            .filter(|hostname| !hostname.is_ip_address())
            .map(|hostname| hostname.as_str().to_owned())
    }

    /// Whether Teams is enabled at all: an SBC FQDN is configured.
    pub fn is_enabled(&self) -> bool {
        self.sbc_fqdn().is_some()
    }

    /// Whether siphon-sip verifies Microsoft's proxies' certificates: Teams is enabled and the authority
    /// they chain to is named. See [`TeamsConfig::server_ca`].
    pub fn verifies_microsoft(&self) -> bool {
        self.is_enabled() && self.server_ca.is_some()
    }

    /// The FQDN as configured, trimmed, blank as unset: an unset compose variable arrives as "".
    fn configured_fqdn(&self) -> Option<&str> {
        self.sbc_fqdn
            .as_deref()
            .map(str::trim)
            .filter(|fqdn| !fqdn.is_empty())
    }

    /// The signalling networks. Every entry was checked when the configuration was loaded, so one that
    /// does not parse cannot occur here; one that somehow did would trust nobody rather than somebody
    /// nobody named.
    pub fn signalling_networks(&self) -> Vec<crate::trunks::SourceNetwork> {
        self.signalling_networks
            .iter()
            .filter_map(|network| {
                crate::trunks::SourceNetwork::parse_deployment_network(network).ok()
            })
            .collect()
    }

    /// Microsoft's proxies, in order, checked when the configuration was loaded.
    pub fn proxies(&self) -> Vec<TeamsProxy> {
        self.proxies
            .iter()
            .filter_map(|proxy| TeamsProxy::parse(proxy).ok())
            .collect()
    }

    fn check(&self) -> Result<(), ConfigError> {
        let Some(fqdn) = self.configured_fqdn() else {
            return Ok(());
        };
        match crate::hostnames::Hostname::parse(fqdn) {
            Ok(hostname) if !hostname.is_ip_address() && fqdn.contains('.') => {}
            _ => {
                return Err(ConfigError::Invalid(format!(
                    "{} {fqdn:?} is not a fully qualified name: Microsoft Teams reaches the SBC by name, and its certificate covers that name and every subdomain of it",
                    environment::TEAMS_SBC_FQDN
                )));
            }
        }
        match &self.certificate_dir {
            None => {
                return Err(ConfigError::Invalid(format!(
                    "{} is set, so {} must name the directory holding the SBC certificate (fullchain.pem and privkey.pem): Microsoft completes no TLS handshake without it",
                    environment::TEAMS_SBC_FQDN,
                    environment::TEAMS_CERTIFICATE_DIR
                )));
            }
            Some(directory) if !directory.is_absolute() => {
                return Err(ConfigError::Invalid(format!(
                    "{} {} is not an absolute path: siphon-sip reads it in its own container",
                    environment::TEAMS_CERTIFICATE_DIR,
                    directory.display()
                )));
            }
            Some(_) => {}
        }
        if let Some(bundle) = &self.server_ca
            && !bundle.is_absolute()
        {
            return Err(ConfigError::Invalid(format!(
                "{} {} is not an absolute path: siphon-sip reads it in its own container",
                environment::TEAMS_SERVER_CA,
                bundle.display()
            )));
        }
        if self.port == 0 {
            return Err(ConfigError::Invalid(format!(
                "{} must be a port Microsoft can reach",
                environment::TEAMS_PORT
            )));
        }
        // The networks are the whole of the trust in Microsoft's proxies, so one that does not parse is
        // refused rather than dropped, as an S-CSCF source is.
        if self.signalling_networks.is_empty() {
            return Err(ConfigError::Invalid(format!(
                "{} is empty, so no call from Microsoft Teams would ever be trusted",
                environment::TEAMS_SIGNALLING_NETWORKS
            )));
        }
        for network in &self.signalling_networks {
            if let Err(error) = crate::trunks::SourceNetwork::parse_deployment_network(network) {
                return Err(ConfigError::Invalid(format!(
                    "{}: {error}",
                    environment::TEAMS_SIGNALLING_NETWORKS
                )));
            }
        }
        if self.proxies.is_empty() {
            return Err(ConfigError::Invalid(format!(
                "{} is empty, so no call could ever ring a Teams user",
                environment::TEAMS_PROXIES
            )));
        }
        for proxy in &self.proxies {
            if let Err(reason) = TeamsProxy::parse(proxy) {
                return Err(ConfigError::Invalid(format!(
                    "{}: {reason}",
                    environment::TEAMS_PROXIES
                )));
            }
        }
        Ok(())
    }
}

/// Meta's SIP host for the WhatsApp Business Calling API: where a call toward a WhatsApp user is sent, over
/// TLS. Meta's own published name, a protocol constant like the Teams proxies, not an example.
pub const WHATSAPP_PROXY: &str = "wa.meta.vc:5061";

/// The gateway group siphon-sip is given Meta's SIP host as. A trunk's group is its id, a UUID, and
/// [`TEAMS_GATEWAY_GROUP`] is `teams`, so this name cannot collide with either.
pub const WHATSAPP_GATEWAY_GROUP: &str = "whatsapp";

/// The deployment as a WhatsApp Business Calling endpoint. Meta connects to the deployment's public SIP
/// TLS listener (the TLS proxy's, with a publicly trusted certificate: Meta does no mutual TLS), so there
/// is no listener or certificate of its own here.
///
/// **Enabled exactly when [`WhatsAppConfig::signalling_networks`] is not empty.** Meta sends every business
/// number's calls from one shared set of published ranges, so recognising it is a deployment-level fact, as
/// [`TeamsConfig::signalling_networks`] is, and the operator supplies the ranges because Meta changes them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhatsAppConfig {
    /// The networks Meta's SIP edge sends from: where a call counts as coming from WhatsApp, trusted, and
    /// exempt from the abuse controls. Empty, as it is by default, WhatsApp is off.
    #[serde(default)]
    pub signalling_networks: Vec<String>,
    /// Meta's SIP host as `host:port`, reached over TLS. Overridden only to point a test at a fake.
    #[serde(default = "default_whatsapp_proxy")]
    pub proxy: String,
}

impl Default for WhatsAppConfig {
    fn default() -> Self {
        Self {
            signalling_networks: Vec::new(),
            proxy: default_whatsapp_proxy(),
        }
    }
}

fn default_whatsapp_proxy() -> String {
    WHATSAPP_PROXY.to_owned()
}

impl WhatsAppConfig {
    /// Whether WhatsApp is enabled at all: at least one signalling network is named.
    pub fn is_enabled(&self) -> bool {
        !self.signalling_networks.is_empty()
    }

    /// The signalling networks. Every entry was checked when the configuration was loaded, so one that
    /// does not parse cannot occur here; one that somehow did would trust nobody rather than somebody
    /// nobody named.
    pub fn signalling_networks(&self) -> Vec<crate::trunks::SourceNetwork> {
        self.signalling_networks
            .iter()
            .filter_map(|network| {
                crate::trunks::SourceNetwork::parse_deployment_network(network).ok()
            })
            .collect()
    }

    /// Meta's SIP host, checked when the configuration was loaded.
    pub fn proxy(&self) -> Option<TeamsProxy> {
        TeamsProxy::parse(&self.proxy).ok()
    }

    fn check(&self) -> Result<(), ConfigError> {
        for network in &self.signalling_networks {
            if let Err(error) = crate::trunks::SourceNetwork::parse_deployment_network(network) {
                return Err(ConfigError::Invalid(format!(
                    "{}: {error}",
                    environment::WHATSAPP_SIGNALLING_NETWORKS
                )));
            }
        }
        if let Err(reason) = TeamsProxy::parse(&self.proxy) {
            return Err(ConfigError::Invalid(format!(
                "{}: {reason}",
                environment::WHATSAPP_PROXY
            )));
        }
        Ok(())
    }
}

/// The deployment as an Arnacon app endpoint: the domain siphon-sip's app listener routes
/// `sip:<identity>@<domain>` by, once calls are wired in.
///
/// **Enabled exactly when [`ArnaconConfig::domain`] is set**, as Teams is by its SBC FQDN. Today this only
/// switches the line bindings (`arnacon::bind`) on and tells the console which domain an identity lives
/// under; no call is routed by it yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArnaconConfig {
    /// The SIP host of the app listener: a name or an address, as siphon-sip is told to serve it.
    #[serde(default)]
    pub domain: Option<String>,
}

impl ArnaconConfig {
    /// The domain when Arnacon is enabled, in the canonical form `hostnames::Hostname` writes. `None` is a
    /// deployment without Arnacon: unset, blank, or (refused at load) not a host.
    pub fn domain(&self) -> Option<String> {
        self.configured_domain()
            .and_then(|domain| crate::hostnames::Hostname::parse(domain).ok())
            .map(|hostname| hostname.as_str().to_owned())
    }

    /// Whether Arnacon is enabled at all: a domain is configured.
    pub fn is_enabled(&self) -> bool {
        self.domain().is_some()
    }

    /// The domain as configured, trimmed, blank as unset: an unset compose variable arrives as "".
    fn configured_domain(&self) -> Option<&str> {
        self.domain
            .as_deref()
            .map(str::trim)
            .filter(|domain| !domain.is_empty())
    }

    fn check(&self) -> Result<(), ConfigError> {
        let Some(domain) = self.configured_domain() else {
            return Ok(());
        };
        crate::hostnames::Hostname::parse(domain).map_err(|error| {
            ConfigError::Invalid(format!(
                "{} {domain:?} is not a SIP host: {error}",
                environment::ARNACON_DOMAIN
            ))
        })?;
        Ok(())
    }
}

/// siphon-pbx as an IMS application server: who may hand it calls on ISC, and what a call for a served
/// user it does not know becomes.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IscConfig {
    /// The addresses or networks the S-CSCFs send from, as `192.0.2.10` or `198.51.100.0/24`.
    ///
    /// **The whole of the trust on this interface.** A call is read as one an S-CSCF handed over — its
    /// `P-Served-User` believed, and the organisation it runs for taken from it — only when it arrives
    /// from one of these. Anybody else can write the same header, so from anywhere else it is ignored and
    /// the call is routed as any other call from that source would be. Empty means no S-CSCF.
    #[serde(default)]
    pub trusted_sources: Vec<String>,
    /// What a call an S-CSCF hands over for a served user no organisation has bound becomes.
    #[serde(default)]
    pub unknown_served_user: UnknownServedUser,
    /// The host the S-CSCF reaches this server at, without a port: the address or name siphon-sip is
    /// reached at (`SIPHON_PBX_SIP_ADDRESS`, which `init-telephony` advertises too).
    ///
    /// It is what tells this server's own Route entries from the S-CSCF's on a handed-over INVITE. An
    /// S-CSCF may put an entry for this server on top of its own (TS 24.229 §5.4.3.2 step 5) or reach it
    /// by next hop with its own entry alone, and the way back is whatever follows this server's own
    /// leading entries. **Required once `trusted_sources` names an S-CSCF**, because without it neither
    /// shape can be read: guessing would send every leg back to this server or drop the S-CSCF's entry.
    #[serde(default)]
    pub sip_address: Option<String>,
}

/// The XCAP server (RFC 4825, with the simservs document of TS 24.623) an IMS front-end reaches an IMS
/// line's supplementary services through, on a listener of its own.
///
/// **Enabled exactly when [`XcapConfig::listen`] is set**, and then both of the others are required: a
/// listener that trusts nobody, or one that authenticates nothing, would be one nobody could use or one
/// anybody could. The listener is never the main one, so nothing here is reachable from the internet-facing
/// side. See `docs/architecture.md` for the front-end's side of the contract.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct XcapConfig {
    /// Where the XCAP server listens (`SIPHON_PBX_XCAP_LISTEN`). Every node serves it.
    #[serde(default)]
    pub listen: Option<SocketAddr>,
    /// The addresses or networks the front-end connects from (`SIPHON_PBX_XCAP_TRUSTED_SOURCES`), as
    /// `192.0.2.10` or `198.51.100.0/24`. A connection from anywhere else is refused before anything is
    /// read. Required once `listen` is set.
    #[serde(default)]
    pub trusted_sources: Vec<String>,
    /// A file holding the bearer token the front-end presents (`SIPHON_PBX_XCAP_TOKEN_FILE`). Required once
    /// `listen` is set.
    #[serde(default)]
    pub token_file: Option<PathBuf>,
    /// The PEM certificate chain the listener presents (`SIPHON_PBX_XCAP_TLS_CERT_FILE`). With
    /// `tls_key_file`, it turns TLS on; unset, the listener speaks plain HTTP. The source and token checks
    /// apply either way.
    #[serde(default)]
    pub tls_cert_file: Option<PathBuf>,
    /// The PEM private key of `tls_cert_file` (`SIPHON_PBX_XCAP_TLS_KEY_FILE`). Required with it.
    #[serde(default)]
    pub tls_key_file: Option<PathBuf>,
    /// A PEM bundle of the certificate authorities a client certificate must chain to
    /// (`SIPHON_PBX_XCAP_TLS_CLIENT_CA_FILE`). Set, a client without such a certificate fails the
    /// handshake: mutual TLS. Needs `tls_cert_file`.
    #[serde(default)]
    pub tls_client_ca_file: Option<PathBuf>,
}

impl XcapConfig {
    /// Whether the listener speaks TLS.
    pub fn tls_enabled(&self) -> bool {
        self.tls_cert_file.is_some()
    }

    /// The TLS settings, built from the three files; `None` when TLS is off. This reads and parses the PEM
    /// and checks the key against the certificate, so a file that is missing, is not PEM or does not match
    /// stops the process at start, naming its variable, rather than at the first connection.
    pub fn tls_server_config(
        &self,
    ) -> Result<Option<tokio_rustls::rustls::ServerConfig>, ConfigError> {
        match (&self.tls_cert_file, &self.tls_key_file) {
            (Some(certificate), Some(key)) => {
                crate::xcap_tls::server_config(certificate, key, self.tls_client_ca_file.as_deref())
                    .map(Some)
            }
            _ => Ok(None),
        }
    }

    fn check_tls(&self) -> Result<(), ConfigError> {
        if self.tls_cert_file.is_some() && self.tls_key_file.is_none() {
            return Err(ConfigError::Invalid(format!(
                "{} is set but {} is not: the listener needs the key of its certificate",
                environment::XCAP_TLS_CERT_FILE,
                environment::XCAP_TLS_KEY_FILE
            )));
        }
        if self.tls_key_file.is_some() && self.tls_cert_file.is_none() {
            return Err(ConfigError::Invalid(format!(
                "{} is set but {} is not: the listener needs the certificate the key belongs to",
                environment::XCAP_TLS_KEY_FILE,
                environment::XCAP_TLS_CERT_FILE
            )));
        }
        if self.tls_client_ca_file.is_some() && self.tls_cert_file.is_none() {
            return Err(ConfigError::Invalid(format!(
                "{} is set but {} is not: client certificates are checked only on a TLS listener",
                environment::XCAP_TLS_CLIENT_CA_FILE,
                environment::XCAP_TLS_CERT_FILE
            )));
        }
        Ok(())
    }

    fn check(&self) -> Result<(), ConfigError> {
        self.check_tls()?;
        // Refused rather than dropped, like the cluster network: a source that did not parse and was
        // dropped would leave the front-end refused, which reads as the server being broken, and a prefix
        // of zero would trust the whole internet to assert identities.
        for source in &self.trusted_sources {
            if let Err(error) = crate::trunks::SourceNetwork::parse_deployment_network(source) {
                return Err(ConfigError::Invalid(format!(
                    "{}: {error}",
                    environment::XCAP_TRUSTED_SOURCES
                )));
            }
        }
        if self.listen.is_none() {
            // A setting that nothing reads is the shape a renamed variable takes: refuse it.
            if !self.trusted_sources.is_empty() {
                return Err(ConfigError::Invalid(format!(
                    "{} is set but {} is not: nothing would be served",
                    environment::XCAP_TRUSTED_SOURCES,
                    environment::XCAP_LISTEN
                )));
            }
            if self.token_file.is_some() {
                return Err(ConfigError::Invalid(format!(
                    "{} is set but {} is not: nothing would be served",
                    environment::XCAP_TOKEN_FILE,
                    environment::XCAP_LISTEN
                )));
            }
            if self.tls_cert_file.is_some() {
                return Err(ConfigError::Invalid(format!(
                    "{} is set but {} is not: nothing would be served",
                    environment::XCAP_TLS_CERT_FILE,
                    environment::XCAP_LISTEN
                )));
            }
            return Ok(());
        }
        if self.trusted_sources.is_empty() {
            return Err(ConfigError::Invalid(format!(
                "{} must name the networks the front-end connects from once {} is set",
                environment::XCAP_TRUSTED_SOURCES,
                environment::XCAP_LISTEN
            )));
        }
        if self.token_file.is_none() {
            return Err(ConfigError::Invalid(format!(
                "{} must name the file holding the front-end's bearer token once {} is set",
                environment::XCAP_TOKEN_FILE,
                environment::XCAP_LISTEN
            )));
        }
        Ok(())
    }

    /// The networks the front-end connects from, checked when the configuration was loaded. One that somehow
    /// did not parse would trust nobody rather than somebody nobody named.
    pub fn networks(&self) -> Vec<crate::trunks::SourceNetwork> {
        self.trusted_sources
            .iter()
            .filter_map(|source| {
                crate::trunks::SourceNetwork::parse_deployment_network(source).ok()
            })
            .collect()
    }

    /// The bearer token, read from `token_file` without surrounding whitespace; `None` when no file is
    /// configured. Refused when empty or when it holds whitespace or anything that cannot be in a header.
    pub fn token(&self) -> Result<Option<String>, ConfigError> {
        let Some(path) = &self.token_file else {
            return Ok(None);
        };
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.clone(),
            source,
        })?;
        let token = text.trim();
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(ConfigError::Invalid(format!(
                "{}: {} does not hold a token: it must be one word of printable characters",
                environment::XCAP_TOKEN_FILE,
                path.display()
            )));
        }
        Ok(Some(token.to_owned()))
    }
}

/// Which destinations a remote announcement's endpoint may be at. See
/// [`crate::remote_audio`]: every request to one is screened by the [`Destinations`] this builds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoteAnnouncementsConfig {
    /// Whether an endpoint may be on a private network, a loopback or a link-local address. Off, as it is
    /// by default, only public addresses are reached, which keeps an address an organisation typed from
    /// reaching a service inside the operator's network. Turn it on for an endpoint that is internal to
    /// the deployment.
    #[serde(default)]
    pub allow_private_networks: bool,
    /// A PEM file of certificate authorities trusted beside the bundled public ones, for an internal
    /// endpoint whose certificate a private authority signed. Unset, as it is by default, only the
    /// bundled roots are trusted.
    #[serde(default)]
    pub trust_anchors_file: Option<PathBuf>,
}

impl RemoteAnnouncementsConfig {
    /// This policy with the environment on top, as every other setting is read: a variable that is set and
    /// not blank wins over the file's key. Blank is unset, so a compose variable passed through empty leaves
    /// the file's value in place. A boolean is `true` or `false` and nothing else, as in the file.
    pub fn with_environment(
        mut self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        if let Some(value) = lookup(environment::REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
        {
            self.allow_private_networks = match value.as_str() {
                "true" => true,
                "false" => false,
                other => {
                    return Err(ConfigError::Environment {
                        variable: environment::REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS,
                        reason: format!("{other:?} is not true or false"),
                    });
                }
            };
        }
        if let Some(path) = lookup(environment::REMOTE_ANNOUNCEMENTS_TRUST_ANCHORS_FILE)
            .map(|path| path.trim().to_owned())
            .filter(|path| !path.is_empty())
        {
            self.trust_anchors_file = Some(PathBuf::from(path));
        }
        Ok(self)
    }

    /// The policy from the environment alone, over the defaults: what a one-shot command that does not read
    /// the YAML file builds, so it holds an address to exactly the rule the server does.
    pub fn from_environment(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, ConfigError> {
        Self::default().with_environment(lookup)
    }

    /// The policy every request to a remote announcement's endpoint is screened by. An unreadable or
    /// unparseable trust anchors file is an error naming the file, so the process stops at start rather
    /// than at the first call that needed it.
    pub fn destinations(&self) -> Result<Destinations, ConfigError> {
        Destinations::configured(
            self.allow_private_networks,
            self.trust_anchors_file.as_deref(),
        )
        .map_err(|error| {
            ConfigError::Invalid(match &self.trust_anchors_file {
                Some(path) => format!(
                    "remote_announcements.trust_anchors_file {}: {error}",
                    path.display()
                ),
                None => format!("remote_announcements: {error}"),
            })
        })
    }
}

/// Which destinations an organisation's identity provider may be at. See [`crate::identity_providers`]:
/// every request to one (its metadata, its keys, its token endpoint) is screened by the [`Destinations`]
/// this builds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdentityProvidersConfig {
    /// Whether a provider may be on a private network, a loopback or a link-local address. Off, as it is by
    /// default, only public addresses are reached, which keeps an address an administrator typed from
    /// reaching a service inside the operator's network. Turn it on for a provider that runs inside the
    /// deployment's own network.
    #[serde(default)]
    pub allow_private_networks: bool,
    /// A PEM file of certificate authorities trusted beside the bundled public ones, for a provider whose
    /// certificate a private authority signed. Unset, as it is by default, only the bundled roots are
    /// trusted.
    #[serde(default)]
    pub trust_anchors_file: Option<PathBuf>,
}

impl IdentityProvidersConfig {
    /// The policy every request to an identity provider is screened by. An unreadable or unparseable trust
    /// anchors file is an error naming the file, so the process stops at start rather than at the first
    /// sign-in that needed it.
    pub fn destinations(&self) -> Result<Destinations, ConfigError> {
        Destinations::configured(
            self.allow_private_networks,
            self.trust_anchors_file.as_deref(),
        )
        .map_err(|error| {
            ConfigError::Invalid(match &self.trust_anchors_file {
                Some(path) => format!(
                    "identity_providers.trust_anchors_file {}: {error}",
                    path.display()
                ),
                None => format!("identity_providers: {error}"),
            })
        })
    }
}

/// What a call for a served user no organisation has an IMS line for becomes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UnknownServedUser {
    /// Refused `404`, so the S-CSCF's default handling decides: with `SESSION_CONTINUED` the session goes
    /// on without this PBX, with `SESSION_TERMINATED` it ends.
    #[default]
    Reject,
    /// Sent back to the S-CSCF unchanged, through the Route it arrived with, so the session continues
    /// as if this PBX were not in its path.
    Continue,
}

impl UnknownServedUser {
    fn parse(text: &str) -> Option<Self> {
        match text.trim() {
            "reject" => Some(Self::Reject),
            "continue" => Some(Self::Continue),
            _ => None,
        }
    }
}

impl IscConfig {
    /// The host this server's own Route entries name, or empty when no S-CSCF is configured, in which
    /// case no call is read as handed over and nothing asks.
    pub fn own_host(&self) -> &str {
        self.sip_address
            .as_deref()
            .map(str::trim)
            .unwrap_or_default()
    }

    /// The trusted sources as networks. Every entry was checked when the configuration was loaded, so an
    /// entry that does not parse cannot occur here; one that somehow did would trust nobody rather than
    /// somebody nobody named.
    pub fn trusted_networks(&self) -> Vec<crate::trunks::SourceNetwork> {
        self.trusted_sources
            .iter()
            .filter_map(|source| crate::trunks::SourceNetwork::parse(source).ok())
            .collect()
    }
}

/// Why `host` cannot be compared with the host of a Route entry, or `None` if it can: an IP literal (an
/// IPv6 one bracketed or not) or a hostname, and never with a port, which a Route entry's host is
/// compared without.
fn own_host_fault(host: &str) -> Option<&'static str> {
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|inner| inner.strip_suffix(']'))
        .unwrap_or(host);
    if unbracketed.parse::<std::net::IpAddr>().is_ok() {
        return None;
    }
    if host.contains(':') {
        return Some("give the host alone, without a port");
    }
    if !host
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '-' | '_'))
    {
        return Some("it is neither an IP address nor a hostname");
    }
    None
}

/// Where siphon-sip's script listens for a message-summary push in the shipped stack: loopback in the
/// network namespace it shares with siphon-pbx (`deploy/siphon-sip/http.yaml`).
fn default_sip_notify_url() -> String {
    DEFAULT_SIP_NOTIFY_URL.to_owned()
}

/// How to reach Postgres.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DatabaseConfig {
    /// A `postgresql://` URL. It may carry the password, but `password_file` is preferred.
    #[serde(default = "default_database_url")]
    pub url: String,
    /// A file holding the password, as a secrets volume provides it.
    #[serde(default)]
    pub password_file: Option<PathBuf>,
    #[serde(default = "default_pool_size")]
    pub pool_size: usize,
    /// A `postgresql://` URL for a role that can create roles and grant on the database, which only
    /// `siphon-pbx init-database` reads (`crate::database_roles`): the server never connects with it. It
    /// names the same database as `url`, or none.
    #[serde(default)]
    pub admin_url: Option<String>,
    /// A file holding that role's password.
    #[serde(default)]
    pub admin_password_file: Option<PathBuf>,
    /// A PEM file of the certificates a database's certificate is verified against, for a URL with
    /// `sslmode=require` (`crate::db`); without one, the compiled-in web roots. Read by every connection
    /// `url` and `admin_url` make.
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
}

/// A Redis or Valkey for siphon-sip's registrar, which `init-telephony` renders into siphon-sip's
/// configuration (`crate::siphon_sip::RegistrarStore`). siphon-pbx itself never connects to it.
///
/// Unset, the registrar stays in siphon-sip's memory, as it always was. Every secret is a file, so none is
/// ever written into this configuration: the URL is refused if it carries one.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RedisConfig {
    /// `redis://host:port/db`, `rediss://` for TLS, or `redis+sentinel://h1,h2/master/db` (and
    /// `rediss+sentinel://`) for the primary a set of Sentinels names. Checked by
    /// `crate::siphon_sip::check_redis_url`.
    #[serde(default)]
    pub url: Option<String>,
    /// A file holding the password the server takes (`AUTH`).
    #[serde(default)]
    pub password_file: Option<PathBuf>,
    /// A file holding the password the Sentinels take, for a Sentinel URL.
    #[serde(default)]
    pub sentinel_password_file: Option<PathBuf>,
    /// A PEM file of the CA the server's certificate is verified against, for a TLS URL. Without one, the
    /// public roots.
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
}

impl RedisConfig {
    /// Refuse a URL siphon-sip could not be given, and a setting the URL's form has no use for: a
    /// password file with no URL is the shape a mistyped variable takes, and a CA beside a plain URL
    /// would be silently ignored, which is the one failure that must not be silent for TLS.
    fn check(&self) -> Result<(), ConfigError> {
        let Some(url) = &self.url else {
            if self.password_file.is_some()
                || self.sentinel_password_file.is_some()
                || self.ca_file.is_some()
            {
                return Err(ConfigError::Invalid(
                    "redis: a password or CA file is set without redis.url, so nothing would read it"
                        .to_owned(),
                ));
            }
            return Ok(());
        };
        let scheme = crate::siphon_sip::check_redis_url(url)
            .map_err(|reason| ConfigError::Invalid(format!("redis.url: {reason}")))?;
        if self.sentinel_password_file.is_some() && !scheme.is_sentinel() {
            return Err(ConfigError::Invalid(
                "redis.sentinel_password_file needs a redis+sentinel:// or rediss+sentinel:// URL"
                    .to_owned(),
            ));
        }
        if self.ca_file.is_some() && !scheme.is_tls() {
            return Err(ConfigError::Invalid(
                "redis.ca_file needs a rediss:// or rediss+sentinel:// URL".to_owned(),
            ));
        }
        Ok(())
    }

    /// The server's password, read from `password_file` without surrounding whitespace; `None` when no
    /// file is configured. An empty file is refused rather than read as no password.
    pub fn password(&self) -> Result<Option<String>, ConfigError> {
        read_secret(self.password_file.as_deref(), "Redis password")
    }

    /// The Sentinels' password, read the same way from `sentinel_password_file`.
    pub fn sentinel_password(&self) -> Result<Option<String>, ConfigError> {
        read_secret(
            self.sentinel_password_file.as_deref(),
            "Redis Sentinel password",
        )
    }
}

/// A secret read from `path` without surrounding whitespace, `None` without a path. Refused when empty.
fn read_secret(path: Option<&Path>, what: &str) -> Result<Option<String>, ConfigError> {
    let Some(path) = path else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_owned(),
        source,
    })?;
    let secret = text.trim();
    if secret.is_empty() {
        return Err(ConfigError::Invalid(format!(
            "{} does not hold a {what}: it is empty",
            path.display()
        )));
    }
    Ok(Some(secret.to_owned()))
}

/// Where siphon-sip's control plane is, and how this process authenticates to it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ControlConfig {
    /// The control plane's WebSocket URL, `ws://` or `wss://`.
    pub url: String,
    /// The application siphon-sip hands calls to; siphon-sip configures the token for this name.
    #[serde(default = "default_control_app")]
    pub app: String,
    /// A file holding the application's bearer token, as a secrets volume provides it.
    pub token_file: PathBuf,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: default_database_url(),
            password_file: None,
            pool_size: DEFAULT_POOL_SIZE,
            admin_url: None,
            admin_password_file: None,
            ca_file: None,
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            listen: default_listen(),
            public_url: None,
            metrics_listen: None,
            hep_listen: None,
            sip_tls_listen: None,
            hep_key: None,
            capture_retention_days: default_retention_days(),
            recording_retention_days: default_recording_retention_days(),
            originate_concurrent_calls: default_originate_concurrent_calls(),
            originate_calls_per_minute: default_originate_calls_per_minute(),
            recording_delivery_first_retry_seconds: default_recording_delivery_first_retry_seconds(
            ),
            database: DatabaseConfig::default(),
            redis: RedisConfig::default(),
            turn: Default::default(),
            control: None,
            master_key_file: None,
            sip_auth_password_file: None,
            registration_token_file: None,
            voice_runtime_url: None,
            voice_runtime_token_file: None,
            voice_bot_private_networks: Vec::new(),
            geoip_dir: None,
            proxy_dir: None,
            caddy_storage: crate::caddy::CertificateStorage::FileSystem,
            certificate_issuer: crate::caddy::CertificateIssuer::Acme,
            sip_notify_url: default_sip_notify_url(),
            sip_admin_url: None,
            admin_token_file: None,
            media_metrics_url: None,
            prometheus_url: None,
            isc: IscConfig::default(),
            node_id: crate::instances::NodeId::default(),
            cluster_address: None,
            cluster_network: Vec::new(),
            teams: TeamsConfig::default(),
            whatsapp: WhatsAppConfig::default(),
            arnacon: ArnaconConfig::default(),
            remote_announcements: RemoteAnnouncementsConfig::default(),
            second_factor: SecondFactorConfig::default(),
            security: SecurityConfig::default(),
            identity_providers: IdentityProvidersConfig::default(),
            trusted_proxies: default_trusted_proxies(),
            single_organisation: None,
            frame_ancestors: Vec::new(),
            trusted_proxy_sources: Vec::new(),
            trusted_proxy_secret_file: None,
            xcap: XcapConfig::default(),
        }
    }
}

fn default_listen() -> SocketAddr {
    DEFAULT_LISTEN
}

fn default_database_url() -> String {
    DEFAULT_DATABASE_URL.to_owned()
}

fn default_pool_size() -> usize {
    DEFAULT_POOL_SIZE
}

fn default_retention_days() -> u16 {
    crate::capture::DEFAULT_RETENTION_DAYS
}

fn default_recording_retention_days() -> u16 {
    crate::call_recordings::DEFAULT_RETENTION_DAYS
}

fn default_originate_concurrent_calls() -> u32 {
    crate::originate::DEFAULT_CONCURRENT_CALLS
}

fn default_originate_calls_per_minute() -> u32 {
    crate::originate::DEFAULT_CALLS_PER_MINUTE
}

fn default_recording_delivery_first_retry_seconds() -> u64 {
    crate::recording_upload::Policy::default()
        .first_retry
        .as_secs()
}

fn default_control_app() -> String {
    DEFAULT_CONTROL_APP.to_owned()
}

/// Environment variables that override the file.
pub mod environment {
    pub const LISTEN: &str = "SIPHON_PBX_LISTEN";
    pub const PUBLIC_URL: &str = "SIPHON_PBX_PUBLIC_URL";
    pub const METRICS_LISTEN: &str = "SIPHON_PBX_METRICS_LISTEN";
    pub const HEP_LISTEN: &str = "SIPHON_PBX_HEP_LISTEN";
    pub const HEP_KEY: &str = "SIPHON_PBX_HEP_KEY";
    pub const CAPTURE_RETENTION_DAYS: &str = "SIPHON_PBX_CAPTURE_RETENTION_DAYS";
    pub const RECORDING_RETENTION_DAYS: &str = "SIPHON_PBX_RECORDING_RETENTION_DAYS";
    /// See `Config::originate_concurrent_calls`.
    pub const ORIGINATE_CONCURRENT_CALLS: &str = "SIPHON_PBX_ORIGINATE_CONCURRENT_CALLS";
    /// See `Config::originate_calls_per_minute`.
    pub const ORIGINATE_CALLS_PER_MINUTE: &str = "SIPHON_PBX_ORIGINATE_CALLS_PER_MINUTE";
    /// See `Config::recording_delivery_first_retry_seconds`.
    pub const RECORDING_DELIVERY_FIRST_RETRY_SECONDS: &str =
        "SIPHON_PBX_RECORDING_DELIVERY_FIRST_RETRY_SECONDS";
    pub const DATABASE_URL: &str = "SIPHON_PBX_DATABASE_URL";
    pub const DATABASE_PASSWORD_FILE: &str = "SIPHON_PBX_DATABASE_PASSWORD_FILE";
    /// See `DatabaseConfig::admin_url`. Blank is unset.
    pub const DATABASE_ADMIN_URL: &str = "SIPHON_PBX_DATABASE_ADMIN_URL";
    /// See `DatabaseConfig::admin_password_file`. Blank is unset.
    pub const DATABASE_ADMIN_PASSWORD_FILE: &str = "SIPHON_PBX_DATABASE_ADMIN_PASSWORD_FILE";
    /// See `DatabaseConfig::ca_file`. Blank is unset.
    pub const DATABASE_CA_FILE: &str = "SIPHON_PBX_DATABASE_CA_FILE";
    /// See `RedisConfig::url`. Blank is unset, for this and the three files after it.
    pub const REDIS_URL: &str = "SIPHON_PBX_REDIS_URL";
    pub const REDIS_PASSWORD_FILE: &str = "SIPHON_PBX_REDIS_PASSWORD_FILE";
    pub const REDIS_SENTINEL_PASSWORD_FILE: &str = "SIPHON_PBX_REDIS_SENTINEL_PASSWORD_FILE";
    pub const REDIS_CA_FILE: &str = "SIPHON_PBX_REDIS_CA_FILE";
    pub const MASTER_KEY_FILE: &str = "SIPHON_PBX_MASTER_KEY_FILE";
    pub const SIP_AUTH_PASSWORD_FILE: &str = "SIPHON_PBX_SIP_AUTH_PASSWORD_FILE";
    pub const REGISTRATION_TOKEN_FILE: &str = "SIPHON_PBX_REGISTRATION_TOKEN_FILE";
    pub const SIP_NOTIFY_URL: &str = "SIPHON_PBX_SIP_NOTIFY_URL";
    pub const CONTROL_URL: &str = "SIPHON_PBX_CONTROL_URL";
    pub const CONTROL_APP: &str = "SIPHON_PBX_CONTROL_APP";
    pub const CONTROL_TOKEN_FILE: &str = "SIPHON_PBX_CONTROL_TOKEN_FILE";
    pub const SIP_ADMIN_URL: &str = "SIPHON_PBX_SIP_ADMIN_URL";
    pub const ADMIN_TOKEN_FILE: &str = "SIPHON_PBX_ADMIN_TOKEN_FILE";
    pub const MEDIA_METRICS_URL: &str = "SIPHON_PBX_MEDIA_METRICS_URL";
    pub const PROMETHEUS_URL: &str = "SIPHON_PBX_PROMETHEUS_URL";
    pub const VOICE_RUNTIME_URL: &str = "SIPHON_PBX_VOICE_RUNTIME_URL";
    pub const VOICE_RUNTIME_TOKEN_FILE: &str = "SIPHON_PBX_VOICE_RUNTIME_TOKEN_FILE";
    /// Comma-separated private networks a voice bot may be reached on over plain `ws://`. See
    /// `crate::voice_bots::PrivateNetworks`.
    pub const VOICE_BOT_PRIVATE_NETWORKS: &str = "SIPHON_PBX_VOICE_BOT_PRIVATE_NETWORKS";
    /// `true` or `false`; blank is unset. See `RemoteAnnouncementsConfig::allow_private_networks`.
    pub const REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS: &str =
        "SIPHON_PBX_REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS";
    /// A PEM file path; blank is unset. See `RemoteAnnouncementsConfig::trust_anchors_file`.
    pub const REMOTE_ANNOUNCEMENTS_TRUST_ANCHORS_FILE: &str =
        "SIPHON_PBX_REMOTE_ANNOUNCEMENTS_TRUST_ANCHORS_FILE";
    /// `true` or `false`; blank is unset. See `SecondFactorConfig::require_operators`.
    pub const REQUIRE_SECOND_FACTOR_OPERATORS: &str = "SIPHON_PBX_REQUIRE_SECOND_FACTOR_OPERATORS";
    /// `true` or `false`; blank is unset. See `SecondFactorConfig::require_organisations`.
    pub const REQUIRE_SECOND_FACTOR_ORGANISATIONS: &str =
        "SIPHON_PBX_REQUIRE_SECOND_FACTOR_ORGANISATIONS";
    /// Whole days; blank is unset. See `SecondFactorConfig::grace_days`.
    pub const SECOND_FACTOR_GRACE_DAYS: &str = "SIPHON_PBX_SECOND_FACTOR_GRACE_DAYS";
    /// Whole wrong passwords, at least 1; blank is unset. See `SecurityConfig::account_lockout_failures`.
    pub const ACCOUNT_LOCKOUT_FAILURES: &str = "SIPHON_PBX_ACCOUNT_LOCKOUT_FAILURES";
    /// Whole minutes, at least 1; blank is unset. See `SecurityConfig::account_lockout_window_minutes`.
    pub const ACCOUNT_LOCKOUT_WINDOW_MINUTES: &str = "SIPHON_PBX_ACCOUNT_LOCKOUT_WINDOW_MINUTES";
    /// Whole minutes, at least 1; blank is unset. See `SecurityConfig::account_lockout_minutes`.
    pub const ACCOUNT_LOCKOUT_MINUTES: &str = "SIPHON_PBX_ACCOUNT_LOCKOUT_MINUTES";
    /// Whole minutes, 0 is off; blank is unset. See `SecurityConfig::operator_session_idle_minutes`.
    pub const OPERATOR_SESSION_IDLE_MINUTES: &str = "SIPHON_PBX_OPERATOR_SESSION_IDLE_MINUTES";
    /// Whole minutes, 0 is off; blank is unset. See `SecurityConfig::session_idle_minutes`.
    pub const SESSION_IDLE_MINUTES: &str = "SIPHON_PBX_SESSION_IDLE_MINUTES";
    /// The directory the geo databases are read from. Blank is unset. See `Config::geoip_dir`.
    pub const GEOIP_DIR: &str = "SIPHON_PBX_GEOIP_DIR";
    /// The TLS proxy's directory. Blank is unset. See `Config::proxy_dir`.
    pub const PROXY_DIR: &str = "SIPHON_PBX_PROXY_DIR";
    /// `file_system` or `postgresql`. Blank is `file_system`. See `Config::caddy_storage`.
    pub const CADDY_STORAGE: &str = "SIPHON_PBX_CADDY_STORAGE";
    /// The TLS proxy's issuer, as Caddy reads it: `internal` is Caddy's own authority, anything else an ACME
    /// one. See `Config::certificate_issuer`.
    pub const CERTIFICATE_ISSUER: &str = "SIPHON_PBX_CERTIFICATE_ISSUER";
    /// Where the XCAP server listens. Blank is unset. See `XcapConfig::listen`.
    pub const XCAP_LISTEN: &str = "SIPHON_PBX_XCAP_LISTEN";
    /// Comma-separated addresses or networks the XCAP front-end connects from. Blank is unset. See
    /// `XcapConfig::trusted_sources`.
    pub const XCAP_TRUSTED_SOURCES: &str = "SIPHON_PBX_XCAP_TRUSTED_SOURCES";
    /// The file holding the XCAP front-end's bearer token. Blank is unset. See `XcapConfig::token_file`.
    pub const XCAP_TOKEN_FILE: &str = "SIPHON_PBX_XCAP_TOKEN_FILE";
    /// The PEM certificate chain the XCAP listener presents; with the key it turns TLS on. Blank is unset.
    /// See `XcapConfig::tls_cert_file`.
    pub const XCAP_TLS_CERT_FILE: &str = "SIPHON_PBX_XCAP_TLS_CERT_FILE";
    /// The PEM private key of the XCAP listener's certificate. Blank is unset. See
    /// `XcapConfig::tls_key_file`.
    pub const XCAP_TLS_KEY_FILE: &str = "SIPHON_PBX_XCAP_TLS_KEY_FILE";
    /// The PEM bundle of authorities an XCAP client certificate must chain to (mutual TLS). Blank is unset.
    /// See `XcapConfig::tls_client_ca_file`.
    pub const XCAP_TLS_CLIENT_CA_FILE: &str = "SIPHON_PBX_XCAP_TLS_CLIENT_CA_FILE";
    /// Comma-separated addresses or networks the S-CSCFs send from. See `IscConfig::trusted_sources`.
    pub const ISC_TRUSTED_SOURCES: &str = "SIPHON_PBX_ISC_TRUSTED_SOURCES";
    /// `reject` or `continue`. See `IscConfig::unknown_served_user`.
    pub const ISC_UNKNOWN_SERVED_USER: &str = "SIPHON_PBX_ISC_UNKNOWN_SERVED_USER";
    /// The host phones, trunks and the S-CSCF reach this machine at. See `IscConfig::sip_address`.
    pub const SIP_ADDRESS: &str = "SIPHON_PBX_SIP_ADDRESS";
    /// Where siphon-sip's TLS listener binds. See `Config::sip_tls_listen`.
    pub const SIP_TLS_LISTEN: &str = "SIPHON_PBX_SIP_TLS_LISTEN";
    /// This process's node id. Blank is unset, so a compose variable passed through empty takes the
    /// default. See `Config::node_id`.
    pub const NODE_ID: &str = "SIPHON_PBX_NODE_ID";
    /// The address the other nodes reach this one at. Blank is unset. See `Config::cluster_address`.
    pub const CLUSTER_ADDRESS: &str = "SIPHON_PBX_CLUSTER_ADDRESS";
    /// The networks the other nodes send their SIP from, comma-separated CIDRs. Blank is unset. See
    /// `Config::cluster_network`.
    pub const CLUSTER_NETWORK: &str = "SIPHON_PBX_CLUSTER_NETWORK";
    /// The Teams SBC's base FQDN; set, the deployment is a Direct Routing SBC. See `TeamsConfig::sbc_fqdn`.
    pub const TEAMS_SBC_FQDN: &str = "SIPHON_PBX_TEAMS_SBC_FQDN";
    /// The Teams listener's port. See `TeamsConfig::port`.
    pub const TEAMS_PORT: &str = "SIPHON_PBX_TEAMS_PORT";
    /// The directory holding the SBC certificate. See `TeamsConfig::certificate_dir`.
    pub const TEAMS_CERTIFICATE_DIR: &str = "SIPHON_PBX_TEAMS_CERTIFICATE_DIR";
    /// Comma-separated networks Microsoft's proxies send from. See `TeamsConfig::signalling_networks`.
    pub const TEAMS_SIGNALLING_NETWORKS: &str = "SIPHON_PBX_TEAMS_SIGNALLING_NETWORKS";
    /// Comma-separated `host:port` of Microsoft's proxies, in order. See `TeamsConfig::proxies`.
    pub const TEAMS_PROXIES: &str = "SIPHON_PBX_TEAMS_PROXIES";
    /// The authorities Microsoft's proxies' certificates chain to; set, they are verified. See
    /// `TeamsConfig::server_ca`.
    pub const TEAMS_SERVER_CA: &str = "SIPHON_PBX_TEAMS_SERVER_CA";
    /// Comma-separated networks Meta's SIP edge sends from; set, the deployment takes WhatsApp calls. See
    /// `WhatsAppConfig::signalling_networks`.
    pub const WHATSAPP_SIGNALLING_NETWORKS: &str = "SIPHON_PBX_WHATSAPP_SIGNALLING_NETWORKS";
    /// Meta's SIP host as `host:port`. See `WhatsAppConfig::proxy`.
    pub const WHATSAPP_PROXY: &str = "SIPHON_PBX_WHATSAPP_PROXY";
    /// The Arnacon app listener's SIP domain; set, the deployment is an Arnacon endpoint. See
    /// `ArnaconConfig::domain`.
    pub const ARNACON_DOMAIN: &str = "SIPHON_PBX_ARNACON_DOMAIN";
    /// Comma-separated networks of the proxies whose `X-Forwarded-For` is believed. Blank keeps the
    /// default. See `Config::trusted_proxies`.
    pub const TRUSTED_PROXIES: &str = "SIPHON_PBX_TRUSTED_PROXIES";
    /// The external reference of the one organisation this deployment serves. Blank is unset. See
    /// `Config::single_organisation`.
    pub const SINGLE_ORGANISATION: &str = "SIPHON_PBX_SINGLE_ORGANISATION";
    /// Comma-separated origins allowed to frame the web interface. Blank is unset. See
    /// `Config::frame_ancestors`.
    pub const FRAME_ANCESTORS: &str = "SIPHON_PBX_FRAME_ANCESTORS";
    /// Comma-separated networks the trusted reverse proxy connects from. Blank is unset. See
    /// `Config::trusted_proxy_sources`.
    pub const TRUSTED_PROXY_SOURCES: &str = "SIPHON_PBX_TRUSTED_PROXY_SOURCES";
    /// A file holding the trusted reverse proxy's secret. Blank is unset. See
    /// `Config::trusted_proxy_secret_file`.
    pub const TRUSTED_PROXY_SECRET_FILE: &str = "SIPHON_PBX_TRUSTED_PROXY_SECRET_FILE";
}

/// The non-blank entries of a comma-separated list, or `None` when there are none, so an unset compose
/// variable (which arrives as "") leaves the default in place rather than emptying it.
pub(crate) fn listed(value: &str) -> Option<Vec<String>> {
    let entries: Vec<String> = value
        .split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect();
    (!entries.is_empty()).then_some(entries)
}

impl Config {
    /// Read the configuration: the YAML file if one is given, then the environment on top.
    /// `lookup` reads an environment variable; the binary passes `std::env::var`.
    #[allow(clippy::too_many_lines)] // one field per setting, each read, defaulted and checked in turn
    pub fn load(
        file: Option<&Path>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ConfigError> {
        let mut config = match file {
            Some(path) => {
                let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
                    path: path.to_owned(),
                    source,
                })?;
                from_yaml(&text).map_err(|source| ConfigError::Parse {
                    path: path.to_owned(),
                    source,
                })?
            }
            None => Self::default(),
        };
        if let Some(listen) = lookup(environment::LISTEN) {
            config.listen = listen.parse().map_err(|error| ConfigError::Environment {
                variable: environment::LISTEN,
                reason: format!("{error}"),
            })?;
        }
        if let Some(url) = lookup(environment::PUBLIC_URL) {
            config.public_url = Some(url);
        }
        if let Some(listen) = lookup(environment::METRICS_LISTEN) {
            config.metrics_listen =
                Some(listen.parse().map_err(|error| ConfigError::Environment {
                    variable: environment::METRICS_LISTEN,
                    reason: format!("{error}"),
                })?);
        }
        if let Some(listen) = lookup(environment::HEP_LISTEN) {
            config.hep_listen = Some(listen.parse().map_err(|error| ConfigError::Environment {
                variable: environment::HEP_LISTEN,
                reason: format!("{error}"),
            })?);
        }
        if let Some(listen) =
            lookup(environment::SIP_TLS_LISTEN).filter(|listen| !listen.trim().is_empty())
        {
            config.sip_tls_listen = Some(listen);
        }
        if let Some(key) = lookup(environment::HEP_KEY) {
            config.hep_key = Some(key);
        }
        if let Some(days) = lookup(environment::CAPTURE_RETENTION_DAYS) {
            config.capture_retention_days =
                days.parse().map_err(|error| ConfigError::Environment {
                    variable: environment::CAPTURE_RETENTION_DAYS,
                    reason: format!("{error}"),
                })?;
        }
        if let Some(days) = lookup(environment::RECORDING_RETENTION_DAYS) {
            config.recording_retention_days =
                days.parse().map_err(|error| ConfigError::Environment {
                    variable: environment::RECORDING_RETENTION_DAYS,
                    reason: format!("{error}"),
                })?;
        }
        if let Some(calls) = lookup(environment::ORIGINATE_CONCURRENT_CALLS) {
            config.originate_concurrent_calls =
                calls.parse().map_err(|error| ConfigError::Environment {
                    variable: environment::ORIGINATE_CONCURRENT_CALLS,
                    reason: format!("{error}"),
                })?;
        }
        if let Some(calls) = lookup(environment::ORIGINATE_CALLS_PER_MINUTE) {
            config.originate_calls_per_minute =
                calls.parse().map_err(|error| ConfigError::Environment {
                    variable: environment::ORIGINATE_CALLS_PER_MINUTE,
                    reason: format!("{error}"),
                })?;
        }
        // Blank is unset: the compose file passes the variable through empty when nobody set it.
        if let Some(seconds) = lookup(environment::RECORDING_DELIVERY_FIRST_RETRY_SECONDS)
            .filter(|seconds| !seconds.trim().is_empty())
        {
            config.recording_delivery_first_retry_seconds =
                seconds.parse().map_err(|error| ConfigError::Environment {
                    variable: environment::RECORDING_DELIVERY_FIRST_RETRY_SECONDS,
                    reason: format!("{error}"),
                })?;
        }
        if let Some(url) = lookup(environment::DATABASE_URL) {
            config.database.url = url;
        }
        if let Some(path) = lookup(environment::DATABASE_PASSWORD_FILE) {
            config.database.password_file = Some(PathBuf::from(path));
        }
        // Blank is unset: the compose layer passes both through, empty when a deployment sets neither.
        if let Some(url) =
            lookup(environment::DATABASE_ADMIN_URL).filter(|url| !url.trim().is_empty())
        {
            config.database.admin_url = Some(url);
        }
        if let Some(path) =
            lookup(environment::DATABASE_ADMIN_PASSWORD_FILE).filter(|path| !path.trim().is_empty())
        {
            config.database.admin_password_file = Some(PathBuf::from(path));
        }
        if let Some(path) =
            lookup(environment::DATABASE_CA_FILE).filter(|path| !path.trim().is_empty())
        {
            config.database.ca_file = Some(PathBuf::from(path));
        }
        // Blank is unset: the compose layer passes all four through, empty when a deployment sets none.
        let set = |variable: &str| lookup(variable).filter(|value| !value.trim().is_empty());
        if let Some(url) = set(environment::REDIS_URL) {
            config.redis.url = Some(url.trim().to_owned());
        }
        if let Some(path) = set(environment::REDIS_PASSWORD_FILE) {
            config.redis.password_file = Some(PathBuf::from(path));
        }
        if let Some(path) = set(environment::REDIS_SENTINEL_PASSWORD_FILE) {
            config.redis.sentinel_password_file = Some(PathBuf::from(path));
        }
        if let Some(path) = set(environment::REDIS_CA_FILE) {
            config.redis.ca_file = Some(PathBuf::from(path));
        }
        config.turn.apply_environment(&lookup)?;
        if let Some(path) = lookup(environment::MASTER_KEY_FILE) {
            config.master_key_file = Some(PathBuf::from(path));
        }
        if let Some(path) = lookup(environment::SIP_AUTH_PASSWORD_FILE) {
            config.sip_auth_password_file = Some(PathBuf::from(path));
        }
        if let Some(path) = lookup(environment::REGISTRATION_TOKEN_FILE) {
            config.registration_token_file = Some(PathBuf::from(path));
        }
        if let Some(url) = lookup(environment::SIP_NOTIFY_URL) {
            config.sip_notify_url = url;
        }
        if let Some(url) = lookup(environment::SIP_ADMIN_URL) {
            config.sip_admin_url = Some(url);
        }
        if let Some(path) = lookup(environment::ADMIN_TOKEN_FILE) {
            config.admin_token_file = Some(PathBuf::from(path));
        }
        if let Some(url) = lookup(environment::MEDIA_METRICS_URL) {
            config.media_metrics_url = Some(url);
        }
        if let Some(url) = lookup(environment::PROMETHEUS_URL) {
            config.prometheus_url = Some(url);
        }
        if let Some(url) = lookup(environment::VOICE_RUNTIME_URL) {
            config.voice_runtime_url = Some(url);
        }
        if let Some(path) = lookup(environment::VOICE_RUNTIME_TOKEN_FILE) {
            config.voice_runtime_token_file = Some(PathBuf::from(path));
        }
        // Blank is unset, as for the Teams lists below: the compose layer passes the variable through.
        if let Some(networks) = lookup(environment::VOICE_BOT_PRIVATE_NETWORKS)
            .as_deref()
            .and_then(listed)
        {
            config.voice_bot_private_networks = networks;
        }
        config.remote_announcements = config.remote_announcements.with_environment(&lookup)?;
        config.second_factor = config.second_factor.with_environment(&lookup)?;
        config.second_factor.validate()?;
        config.security = config.security.with_environment(&lookup)?;
        config.security.validate()?;
        if let Some(directory) = lookup(environment::GEOIP_DIR)
            .map(|directory| directory.trim().to_owned())
            .filter(|directory| !directory.is_empty())
        {
            config.geoip_dir = Some(PathBuf::from(directory));
        }
        if let Some(directory) = lookup(environment::PROXY_DIR)
            .map(|directory| directory.trim().to_owned())
            .filter(|directory| !directory.is_empty())
        {
            config.proxy_dir = Some(PathBuf::from(directory));
        }
        if let Some(storage) = lookup(environment::CADDY_STORAGE) {
            config.caddy_storage =
                crate::caddy::CertificateStorage::parse(&storage).map_err(|reason| {
                    ConfigError::Environment {
                        variable: environment::CADDY_STORAGE,
                        reason,
                    }
                })?;
        }
        if let Some(issuer) = lookup(environment::CERTIFICATE_ISSUER) {
            config.certificate_issuer = crate::caddy::CertificateIssuer::classify(&issuer);
        }
        if let Some(sources) = lookup(environment::ISC_TRUSTED_SOURCES) {
            config.isc.trusted_sources = sources
                .split(',')
                .map(str::trim)
                .filter(|source| !source.is_empty())
                .map(str::to_owned)
                .collect();
        }
        if let Some(address) = lookup(environment::SIP_ADDRESS) {
            config.isc.sip_address = Some(address);
        }
        if let Some(policy) = lookup(environment::ISC_UNKNOWN_SERVED_USER) {
            config.isc.unknown_served_user =
                UnknownServedUser::parse(&policy).ok_or_else(|| ConfigError::Environment {
                    variable: environment::ISC_UNKNOWN_SERVED_USER,
                    reason: format!("{policy:?} is neither reject nor continue"),
                })?;
        }
        if let Some(node) = lookup(environment::NODE_ID).filter(|node| !node.trim().is_empty()) {
            config.node_id = crate::instances::NodeId::parse(&node).map_err(|error| {
                ConfigError::Environment {
                    variable: environment::NODE_ID,
                    reason: error.to_string(),
                }
            })?;
        }
        if let Some(address) =
            lookup(environment::CLUSTER_ADDRESS).filter(|address| !address.trim().is_empty())
        {
            config.cluster_address =
                Some(
                    address
                        .trim()
                        .parse()
                        .map_err(|_| ConfigError::Environment {
                            variable: environment::CLUSTER_ADDRESS,
                            reason: format!("{address:?} is not an IP address"),
                        })?,
                );
        }
        if let Some(networks) = lookup(environment::CLUSTER_NETWORK) {
            config.cluster_network = networks
                .split(',')
                .map(str::trim)
                .filter(|network| !network.is_empty())
                .map(str::to_owned)
                .collect();
        }
        if let Some(listen) =
            lookup(environment::XCAP_LISTEN).filter(|listen| !listen.trim().is_empty())
        {
            config.xcap.listen =
                Some(
                    listen
                        .trim()
                        .parse()
                        .map_err(|error| ConfigError::Environment {
                            variable: environment::XCAP_LISTEN,
                            reason: format!("{error}"),
                        })?,
                );
        }
        if let Some(sources) = lookup(environment::XCAP_TRUSTED_SOURCES)
            .as_deref()
            .and_then(listed)
        {
            config.xcap.trusted_sources = sources;
        }
        if let Some(path) =
            lookup(environment::XCAP_TOKEN_FILE).filter(|path| !path.trim().is_empty())
        {
            config.xcap.token_file = Some(PathBuf::from(path.trim()));
        }
        for (variable, target) in [
            (
                environment::XCAP_TLS_CERT_FILE,
                &mut config.xcap.tls_cert_file,
            ),
            (
                environment::XCAP_TLS_KEY_FILE,
                &mut config.xcap.tls_key_file,
            ),
            (
                environment::XCAP_TLS_CLIENT_CA_FILE,
                &mut config.xcap.tls_client_ca_file,
            ),
        ] {
            if let Some(path) = lookup(variable).filter(|path| !path.trim().is_empty()) {
                *target = Some(PathBuf::from(path.trim()));
            }
        }
        // Blank is unset throughout: the compose layer passes each variable through, and an unset one
        // arrives as "". So a deployment without Teams, whose variables are all blank, keeps the defaults.
        if let Some(fqdn) =
            lookup(environment::TEAMS_SBC_FQDN).filter(|fqdn| !fqdn.trim().is_empty())
        {
            config.teams.sbc_fqdn = Some(fqdn);
        }
        if let Some(port) = lookup(environment::TEAMS_PORT).filter(|port| !port.trim().is_empty()) {
            config.teams.port = port
                .trim()
                .parse()
                .map_err(|error| ConfigError::Environment {
                    variable: environment::TEAMS_PORT,
                    reason: format!("{error}"),
                })?;
        }
        if let Some(directory) =
            lookup(environment::TEAMS_CERTIFICATE_DIR).filter(|path| !path.trim().is_empty())
        {
            config.teams.certificate_dir = Some(PathBuf::from(directory.trim()));
        }
        if let Some(networks) = lookup(environment::TEAMS_SIGNALLING_NETWORKS)
            .as_deref()
            .and_then(listed)
        {
            config.teams.signalling_networks = networks;
        }
        if let Some(proxies) = lookup(environment::TEAMS_PROXIES)
            .as_deref()
            .and_then(listed)
        {
            config.teams.proxies = proxies;
        }
        if let Some(bundle) =
            lookup(environment::TEAMS_SERVER_CA).filter(|path| !path.trim().is_empty())
        {
            config.teams.server_ca = Some(PathBuf::from(bundle.trim()));
        }
        if let Some(networks) = lookup(environment::WHATSAPP_SIGNALLING_NETWORKS)
            .as_deref()
            .and_then(listed)
        {
            config.whatsapp.signalling_networks = networks;
        }
        if let Some(proxy) =
            lookup(environment::WHATSAPP_PROXY).filter(|proxy| !proxy.trim().is_empty())
        {
            config.whatsapp.proxy = proxy.trim().to_owned();
        }
        if let Some(domain) =
            lookup(environment::ARNACON_DOMAIN).filter(|domain| !domain.trim().is_empty())
        {
            config.arnacon.domain = Some(domain);
        }
        if let Some(proxies) = lookup(environment::TRUSTED_PROXIES)
            .as_deref()
            .and_then(listed)
        {
            config.trusted_proxies = proxies;
        }
        if let Some(reference) = lookup(environment::SINGLE_ORGANISATION)
            .map(|reference| reference.trim().to_owned())
            .filter(|reference| !reference.is_empty())
        {
            config.single_organisation = Some(reference);
        }
        if let Some(origins) = lookup(environment::FRAME_ANCESTORS)
            .as_deref()
            .and_then(listed)
        {
            config.frame_ancestors = origins;
        }
        if let Some(sources) = lookup(environment::TRUSTED_PROXY_SOURCES)
            .as_deref()
            .and_then(listed)
        {
            config.trusted_proxy_sources = sources;
        }
        if let Some(path) = lookup(environment::TRUSTED_PROXY_SECRET_FILE)
            .map(|path| path.trim().to_owned())
            .filter(|path| !path.is_empty())
        {
            config.trusted_proxy_secret_file = Some(PathBuf::from(path));
        }
        config.control = control_from(
            config.control.take(),
            lookup(environment::CONTROL_URL),
            lookup(environment::CONTROL_APP),
            lookup(environment::CONTROL_TOKEN_FILE).map(PathBuf::from),
        )?;
        config.check()?;
        Ok(config)
    }

    fn check(&self) -> Result<(), ConfigError> {
        if let Some(directory) = &self.proxy_dir {
            crate::caddy::ProxyDirectory::new(directory.clone()).map_err(|error| {
                ConfigError::Invalid(format!("{}: {error}", environment::PROXY_DIR))
            })?;
        }
        if self.capture_retention_days == 0 {
            return Err(ConfigError::Invalid(
                "capture_retention_days must be at least 1; capture is turned off by leaving hep_listen unset".to_owned(),
            ));
        }
        if self.capture_retention_days > crate::capture::MAX_RETENTION_DAYS {
            return Err(ConfigError::Invalid(format!(
                "capture_retention_days must be at most {}; a day of captured traffic is one partition, and a longer window than that belongs somewhere other than Postgres",
                crate::capture::MAX_RETENTION_DAYS
            )));
        }
        if self.recording_retention_days == 0 {
            return Err(ConfigError::Invalid(
                "recording_retention_days must be at least 1; call recording is turned off by drawing no Record step in any flow".to_owned(),
            ));
        }
        if self.recording_retention_days > crate::call_recordings::MAX_RETENTION_DAYS {
            return Err(ConfigError::Invalid(format!(
                "recording_retention_days must be at most {}; recorded audio is roughly 960 KB a minute of call, and a longer window than that belongs in an archive rather than in the database the PBX answers calls out of",
                crate::call_recordings::MAX_RETENTION_DAYS
            )));
        }
        // Zero would refuse every call while looking configured: no call placed through the API is turned
        // off by issuing no token that may place one.
        if self.originate_concurrent_calls == 0 || self.originate_calls_per_minute == 0 {
            return Err(ConfigError::Invalid(
                "originate_concurrent_calls and originate_calls_per_minute must be at least 1; calls placed through the API are turned off by issuing no token with the calls:originate scope".to_owned(),
            ));
        }
        if !(1..=3600).contains(&self.recording_delivery_first_retry_seconds) {
            return Err(ConfigError::Invalid(
                "recording_delivery_first_retry_seconds must be 1 to 3600: the wait between a recorded call's upload attempts starts there and doubles up to an hour".to_owned(),
            ));
        }
        // Refused rather than dropped, like a trusted source on ISC below: dropping a proxy that did not parse
        // would make every request through it count as the proxy's, so one client's failed sign-ins would
        // throttle everybody behind it.
        for proxy in &self.trusted_proxies {
            if let Err(error) = crate::trunks::SourceNetwork::parse_deployment_network(proxy) {
                return Err(ConfigError::Invalid(format!("trusted_proxies: {error}")));
            }
        }
        // The cluster network is half of the trust in another node's hop (the signature is the other half),
        // so one that does not parse is refused rather than dropped, as an S-CSCF source is: dropped, every
        // node's calls to this one would be refused as forged, which reads as the cluster being broken
        // rather than as a typo. A prefix of zero is refused with it, since it would trust the internet.
        for network in &self.cluster_network {
            if let Err(error) = crate::trunks::SourceNetwork::parse_deployment_network(network) {
                return Err(ConfigError::Invalid(format!(
                    "{}: {error}",
                    environment::CLUSTER_NETWORK
                )));
            }
        }
        // A trusted source is the whole of the trust on ISC, so one that does not parse is refused rather
        // than dropped: dropping it would leave the S-CSCF untrusted and every IMS call routed as a
        // stranger's, which reads as the PBX ignoring the IMS rather than as a typo.
        for source in &self.isc.trusted_sources {
            if let Err(error) = crate::trunks::SourceNetwork::parse(source) {
                return Err(ConfigError::Invalid(format!(
                    "isc.trusted_sources: {error}"
                )));
            }
        }
        if !self.isc.trusted_sources.is_empty() {
            let host = self.isc.own_host();
            if host.is_empty() {
                return Err(ConfigError::Invalid(
                    "isc.sip_address (SIPHON_PBX_SIP_ADDRESS) must name the host the S-CSCF reaches this server at once isc.trusted_sources is set: without it the S-CSCF's Route entry cannot be told from this server's own, and no call it hands over can be sent back".to_owned(),
                ));
            }
            if let Some(reason) = own_host_fault(host) {
                return Err(ConfigError::Invalid(format!(
                    "isc.sip_address {host:?}: {reason}"
                )));
            }
        }
        self.teams.check()?;
        self.check_whatsapp()?;
        self.arnacon.check()?;
        self.xcap.check()?;
        self.check_single_organisation()?;
        // Refused rather than dropped: a typo dropped would leave the embedding page showing a refused frame,
        // which reads as the embedding being broken rather than as the setting being wrong.
        self.frame_ancestors()?;
        self.check_trusted_proxy()?;
        self.redis.check()?;
        self.turn.check()?;
        // Refused rather than dropped, like a trusted source: a public range named by mistake must stop
        // the process, not quietly let a caller's voice cross the internet in clear text, and a typo must
        // not quietly leave the bot unreachable either.
        self.voice_bot_private_networks()?;
        if self.database.pool_size == 0 {
            return Err(ConfigError::Invalid(
                "database.pool_size must be at least 1".to_owned(),
            ));
        }
        if let Some(url) = &self.public_url
            && let Err(error) = PublicAddress::parse(url.trim_end_matches('/'))
        {
            return Err(ConfigError::Invalid(format!("public_url: {error}")));
        }
        if let Some(control) = &self.control {
            if !(control.url.starts_with("ws://") || control.url.starts_with("wss://")) {
                return Err(ConfigError::Invalid(format!(
                    "control.url must start with ws:// or wss://, not {:?}",
                    control.url
                )));
            }
            if control.app.trim().is_empty() {
                return Err(ConfigError::Invalid(
                    "control.app must name the application siphon-sip hands calls to".to_owned(),
                ));
            }
        }
        // A URL without a token would present nothing to an API that answers 401 and scores every
        // refusal toward an auto-ban of this address, so it is refused rather than half-applied. A token
        // without a URL is refused too: it names a secret nothing reads, which is the shape a renamed
        // variable takes and the one worth catching.
        match (&self.sip_admin_url, &self.admin_token_file) {
            (Some(_), Some(_)) | (None, None) => {}
            (Some(_), None) => {
                return Err(ConfigError::Invalid(format!(
                    "{} needs {} beside it: siphon-sip's admin API requires a bearer token on every request, including the reads",
                    environment::SIP_ADMIN_URL,
                    environment::ADMIN_TOKEN_FILE
                )));
            }
            (None, Some(_)) => {
                return Err(ConfigError::Invalid(format!(
                    "{} is set but {} is not, so nothing reads that token",
                    environment::ADMIN_TOKEN_FILE,
                    environment::SIP_ADMIN_URL
                )));
            }
        }
        for (variable, value) in [
            (environment::SIP_ADMIN_URL, self.sip_admin_url.as_deref()),
            (
                environment::MEDIA_METRICS_URL,
                self.media_metrics_url.as_deref(),
            ),
            (environment::PROMETHEUS_URL, self.prometheus_url.as_deref()),
        ] {
            if let Some(url) = value
                && !(url.starts_with("http://") || url.starts_with("https://"))
            {
                return Err(ConfigError::Invalid(format!(
                    "{variable} must start with http:// or https://, not {url:?}"
                )));
            }
        }
        Ok(())
    }

    /// Single-organisation mode: the reference is one an organisation can carry, and nothing is set that
    /// needs an organisation to have hostnames of its own. Each refusal names the key that is set and the
    /// mode, so the one to remove is plain.
    /// Sign-in by a trusted proxy is all or nothing: its networks and its secret together, and only where the
    /// deployment serves one organisation, since the proxy names a user and never an organisation.
    fn check_trusted_proxy(&self) -> Result<(), ConfigError> {
        let sources = ("trusted_proxy_sources", environment::TRUSTED_PROXY_SOURCES);
        let secret = (
            "trusted_proxy_secret_file",
            environment::TRUSTED_PROXY_SECRET_FILE,
        );
        let (missing, given) = match (
            self.trusted_proxy_sources.is_empty(),
            self.trusted_proxy_secret_file.is_none(),
        ) {
            (true, true) => return Ok(()),
            (false, false) => {
                if self.single_organisation.is_none() {
                    return Err(ConfigError::Invalid(format!(
                        "{} ({}) and {} ({}) need single_organisation ({}): the trusted proxy names a user, never an organisation",
                        sources.0,
                        sources.1,
                        secret.0,
                        secret.1,
                        environment::SINGLE_ORGANISATION
                    )));
                }
                // Refused rather than dropped: a network dropped for a typo would lock everybody out, and one
                // read wider than meant would trust addresses nobody named.
                for network in &self.trusted_proxy_sources {
                    crate::trunks::SourceNetwork::parse_deployment_network(network)
                        .map_err(|error| ConfigError::Invalid(format!("{}: {error}", sources.1)))?;
                }
                return Ok(());
            }
            (true, false) => (sources, secret),
            (false, true) => (secret, sources),
        };
        Err(ConfigError::Invalid(format!(
            "{} ({}) is set, so {} ({}) must be too: sign-in by a trusted proxy needs both the networks it connects from and its secret",
            given.0, given.1, missing.0, missing.1
        )))
    }

    /// The trusted reverse proxy's networks and secret, `None` when sign-in by a trusted proxy is off. The
    /// secret is read from its file now, without surrounding whitespace, and refused when it is shorter than
    /// [`MIN_TRUSTED_PROXY_SECRET`] characters: it is the whole of the proxy's authority over who anybody is.
    pub fn trusted_proxy(
        &self,
    ) -> Result<Option<(Vec<crate::trunks::SourceNetwork>, String)>, ConfigError> {
        let Some(path) = &self.trusted_proxy_secret_file else {
            return Ok(None);
        };
        let mut sources = Vec::new();
        for network in &self.trusted_proxy_sources {
            sources.push(
                crate::trunks::SourceNetwork::parse_deployment_network(network).map_err(
                    |error| {
                        ConfigError::Invalid(format!(
                            "{}: {error}",
                            environment::TRUSTED_PROXY_SOURCES
                        ))
                    },
                )?,
            );
        }
        let secret = read_secret(Some(path), "trusted proxy secret")?.unwrap_or_default();
        if secret.chars().count() < MIN_TRUSTED_PROXY_SECRET {
            return Err(ConfigError::Invalid(format!(
                "{} ({}) holds a secret shorter than {MIN_TRUSTED_PROXY_SECRET} characters: it decides who every request is, so make it long and random",
                path.display(),
                environment::TRUSTED_PROXY_SECRET_FILE
            )));
        }
        Ok(Some((sources, secret)))
    }

    /// WhatsApp's own settings, and the listener Meta connects to: the deployment's public SIP TLS
    /// listener, which is the TLS proxy's. Without the proxy there is none, and Meta, which connects only
    /// over TLS, could never reach the deployment.
    fn check_whatsapp(&self) -> Result<(), ConfigError> {
        self.whatsapp.check()?;
        if self.whatsapp.is_enabled() && self.proxy_dir.is_none() {
            return Err(ConfigError::Invalid(format!(
                "{} is set, so {} must name the TLS proxy's directory: Meta connects to the deployment's public SIP TLS listener, which is the proxy's, and there is none without it",
                environment::WHATSAPP_SIGNALLING_NETWORKS,
                environment::PROXY_DIR
            )));
        }
        Ok(())
    }

    fn check_single_organisation(&self) -> Result<(), ConfigError> {
        let Some(reference) = &self.single_organisation else {
            return Ok(());
        };
        crate::tenants::check_external_ref(reference).map_err(|error| {
            ConfigError::Invalid(format!("{}: {error}", environment::SINGLE_ORGANISATION))
        })?;
        let refuse = |file_key: &str, variable: &str, why: &str| {
            Err(ConfigError::Invalid(format!(
                "single_organisation ({}) cannot be combined with {file_key} ({variable}): {why}",
                environment::SINGLE_ORGANISATION
            )))
        };
        if self.teams.is_enabled() {
            return refuse(
                "teams.sbc_fqdn",
                environment::TEAMS_SBC_FQDN,
                "Microsoft Teams Direct Routing needs a certificate and a subdomain for each organisation's hostname, and this mode gives the organisation none",
            );
        }
        if self.whatsapp.is_enabled() {
            return refuse(
                "whatsapp.signalling_networks",
                environment::WHATSAPP_SIGNALLING_NETWORKS,
                "WhatsApp numbers belong to organisations, and this mode has one organisation to bind them to, with no hostnames of its own",
            );
        }
        if self.arnacon.is_enabled() {
            return refuse(
                "arnacon.domain",
                environment::ARNACON_DOMAIN,
                "the Arnacon app listener is a public endpoint of its own, and this mode serves its one organisation only through the embedding product's proxy",
            );
        }
        if self.proxy_dir.is_some() {
            return refuse(
                "proxy_dir",
                environment::PROXY_DIR,
                "the TLS proxy issues a certificate for each hostname an organisation has, and this mode gives it none",
            );
        }
        if self.caddy_storage != crate::caddy::CertificateStorage::FileSystem {
            return refuse(
                "caddy_storage",
                environment::CADDY_STORAGE,
                "it is the TLS proxy's certificate storage, and this mode runs without that proxy layer",
            );
        }
        if self.certificate_issuer != crate::caddy::CertificateIssuer::Acme {
            return refuse(
                "certificate_issuer",
                environment::CERTIFICATE_ISSUER,
                "it is the TLS proxy's issuer, and this mode runs without that proxy layer",
            );
        }
        Ok(())
    }

    /// The bearer token siphon-sip's admin API requires, read from `admin_token_file` without surrounding
    /// whitespace; `None` when no file is configured, so the System view reads nothing from siphon-sip.
    ///
    /// Refused unless it is hexadecimal, as `init-secrets` writes it. An empty file is refused outright:
    /// siphon-sip treats an empty token as no authentication at all, so presenting one would produce 401s
    /// that read as a mismatch while the real fault is a secret that was never written.
    pub fn admin_token(&self) -> Result<Option<String>, ConfigError> {
        let Some(path) = &self.admin_token_file else {
            return Ok(None);
        };
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.clone(),
            source,
        })?;
        let token = text.trim();
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ConfigError::Invalid(format!(
                "{} does not hold an admin token: it must be hexadecimal, as init-secrets writes it",
                path.display()
            )));
        }
        Ok(Some(token.to_owned()))
    }

    /// The trusted proxies as networks. Every entry was checked when the configuration was loaded, so one
    /// that does not parse cannot occur here; one that somehow did would trust no proxy rather than one
    /// nobody named.
    pub fn trusted_proxy_networks(&self) -> Vec<crate::trunks::SourceNetwork> {
        self.trusted_proxies
            .iter()
            .filter_map(|proxy| crate::trunks::SourceNetwork::parse_deployment_network(proxy).ok())
            .collect()
    }

    /// Whether the session cookie may only travel over HTTPS.
    pub fn secure_cookies(&self) -> bool {
        self.public_url
            .as_deref()
            .is_some_and(|url| url.starts_with("https://"))
    }

    /// The base address for links written to the log, and the operator address: the public URL, or
    /// the listen address. An address that listens everywhere (`0.0.0.0`, `[::]`) is not one anybody
    /// can open, so it is written as `localhost`.
    pub fn base_url(&self) -> String {
        match &self.public_url {
            Some(url) => url.trim_end_matches('/').to_owned(),
            None if self.listen.ip().is_unspecified() => {
                format!("http://localhost:{}", self.listen.port())
            }
            None => format!("http://{}", self.listen),
        }
    }

    /// The operator address. `check` refuses a public URL this cannot read, so it only fails for a
    /// configuration that did not come through [`Config::load`].
    pub fn public_address(&self) -> Result<PublicAddress, ConfigError> {
        PublicAddress::parse(&self.base_url())
            .map_err(|error| ConfigError::Invalid(error.to_string()))
    }

    /// The networks the other nodes send their SIP from, each checked when the configuration was loaded.
    /// One that somehow did not parse would trust nobody rather than somebody nobody named.
    pub fn cluster_networks(&self) -> Vec<crate::trunks::SourceNetwork> {
        self.cluster_network
            .iter()
            .filter_map(|network| {
                crate::trunks::SourceNetwork::parse_deployment_network(network).ok()
            })
            .collect()
    }

    /// The master key, read from `master_key_file` without surrounding whitespace; `None` when no
    /// file is configured. An error names the file and never repeats what is in it.
    pub fn master_key(&self) -> Result<Option<MasterKey>, ConfigError> {
        let Some(path) = &self.master_key_file else {
            return Ok(None);
        };
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.clone(),
            source,
        })?;
        MasterKey::from_hex(text.trim()).map(Some).ok_or_else(|| {
            ConfigError::Invalid(format!(
                "{} does not hold a master key: it must be 64 hexadecimal characters",
                path.display()
            ))
        })
    }

    /// The password of siphon-sip's credential-backend login role, read from `sip_auth_password_file`
    /// without surrounding whitespace; `None` when no file is configured. Refused unless it is
    /// hexadecimal, so it can be put into a role's password with no quoting question.
    pub fn sip_auth_password(&self) -> Result<Option<String>, ConfigError> {
        let Some(path) = &self.sip_auth_password_file else {
            return Ok(None);
        };
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.clone(),
            source,
        })?;
        let password = text.trim();
        if password.is_empty() || !password.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ConfigError::Invalid(format!(
                "{} does not hold a SIP auth password: it must be hexadecimal",
                path.display()
            )));
        }
        Ok(Some(password.to_owned()))
    }

    /// The shared token the internal registration-ingest routes require, read from
    /// `registration_token_file` without surrounding whitespace; `None` when no file is configured, so
    /// the routes are not served. Refused unless it is hexadecimal, as `init-secrets` writes it.
    pub fn registration_token(&self) -> Result<Option<String>, ConfigError> {
        let Some(path) = &self.registration_token_file else {
            return Ok(None);
        };
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.clone(),
            source,
        })?;
        let token = text.trim();
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(ConfigError::Invalid(format!(
                "{} does not hold a registration token: it must be hexadecimal",
                path.display()
            )));
        }
        Ok(Some(token.to_owned()))
    }

    /// What this deployment mints TURN credentials with, or `None` where it runs no relay.
    pub fn turn(&self) -> Result<Option<crate::turn_credentials::TurnSettings>, ConfigError> {
        self.turn.settings()
    }

    /// The private networks a voice bot may be reached on over plain `ws://`: none unless the operator
    /// named some. The same answer for the server and for `siphon-pbx voice-bot apply`, which both read it
    /// from here, so the one-shot accepts exactly the bots the console does.
    pub fn voice_bot_private_networks(&self) -> Result<PrivateNetworks, ConfigError> {
        PrivateNetworks::parse(&self.voice_bot_private_networks).map_err(|error| {
            ConfigError::Environment {
                variable: environment::VOICE_BOT_PRIVATE_NETWORKS,
                reason: match error {
                    crate::error::Error::Invalid(reason) => reason,
                    other => other.to_string(),
                },
            }
        })
    }

    /// The origins allowed to frame the web interface, each in the form a browser reports it, or none.
    pub fn frame_ancestors(&self) -> Result<Vec<String>, ConfigError> {
        crate::frame_ancestors::parse(&self.frame_ancestors).map_err(|reason| {
            ConfigError::Environment {
                variable: environment::FRAME_ANCESTORS,
                reason,
            }
        })
    }

    /// The deployment's own voice runtime, or `None` where it runs no bots of its own.
    ///
    /// Both halves or neither. An address with no token is refused outright rather than serving briefs
    /// nothing can authenticate to, and a token with no address is refused too: it would be a credential
    /// live on an endpoint no call ever reaches, which is the kind of configuration that reads as working.
    pub fn voice_runtime(&self) -> Result<Option<VoiceRuntime>, ConfigError> {
        match (&self.voice_runtime_url, &self.voice_runtime_token_file) {
            (None, None) => Ok(None),
            (Some(_), None) => Err(ConfigError::Invalid(format!(
                "{} is set without {}: a call's brief carries the organisation's provider keys, so the runtime has to authenticate for it",
                environment::VOICE_RUNTIME_URL,
                environment::VOICE_RUNTIME_TOKEN_FILE
            ))),
            (None, Some(_)) => Err(ConfigError::Invalid(format!(
                "{} is set without {}: nothing would dial the runtime, so the token would sit on an endpoint no call reaches",
                environment::VOICE_RUNTIME_TOKEN_FILE,
                environment::VOICE_RUNTIME_URL
            ))),
            (Some(url), Some(path)) => {
                let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
                    path: path.clone(),
                    source,
                })?;
                let token = text.trim();
                if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(ConfigError::Invalid(format!(
                        "{} does not hold a voice runtime token: it must be hexadecimal, as init-secrets writes it",
                        path.display()
                    )));
                }
                VoiceRuntime::new(url, token)
                    .map(Some)
                    .map_err(|error| ConfigError::Invalid(error.to_string()))
            }
        }
    }
}

/// The control-plane settings: the file's, with any environment variable on top. A partial setting
/// is refused rather than half-applied, since a URL without a token (or the reverse) can only fail
/// later, at the first call.
fn control_from(
    file: Option<ControlConfig>,
    url: Option<String>,
    app: Option<String>,
    token_file: Option<PathBuf>,
) -> Result<Option<ControlConfig>, ConfigError> {
    if url.is_none() && app.is_none() && token_file.is_none() {
        return Ok(file);
    }
    let url = url.or_else(|| file.as_ref().map(|control| control.url.clone()));
    let token_file = token_file.or_else(|| file.as_ref().map(|control| control.token_file.clone()));
    let app = app
        .or_else(|| file.as_ref().map(|control| control.app.clone()))
        .unwrap_or_else(default_control_app);
    match (url, token_file) {
        (Some(url), Some(token_file)) => Ok(Some(ControlConfig {
            url,
            app,
            token_file,
        })),
        _ => Err(ConfigError::Invalid(format!(
            "the control plane needs both a URL and a token file ({} and {})",
            environment::CONTROL_URL,
            environment::CONTROL_TOKEN_FILE
        ))),
    }
}

impl ControlConfig {
    /// The application's bearer token, read from its file without surrounding whitespace.
    pub fn token(&self) -> Result<String, ConfigError> {
        let text =
            std::fs::read_to_string(&self.token_file).map_err(|source| ConfigError::Read {
                path: self.token_file.clone(),
                source,
            })?;
        let token = text.trim();
        if token.is_empty() {
            return Err(ConfigError::Invalid(format!(
                "{} is empty; it should hold the control plane token",
                self.token_file.display()
            )));
        }
        Ok(token.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn environment(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        move |key| map.get(key).cloned()
    }

    #[test]
    fn nothing_configured_means_loopback_and_a_local_database() {
        let config = Config::load(None, environment(&[])).expect("defaults");
        assert_eq!(config.listen, "127.0.0.1:8080".parse().expect("address"));
        assert_eq!(config.database.url, DEFAULT_DATABASE_URL);
        assert_eq!(config.database.pool_size, DEFAULT_POOL_SIZE);
        assert!(!config.secure_cookies());
        assert_eq!(
            config.metrics_listen, None,
            "metrics are off unless an address is given"
        );
        assert_eq!(config.base_url(), "http://127.0.0.1:8080");
    }

    #[test]
    fn a_node_is_the_default_one_until_the_environment_names_another() {
        let unset = Config::load(None, environment(&[])).expect("defaults");
        assert_eq!(unset.node_id.as_str(), crate::instances::NodeId::DEFAULT);
        // Compose passes an unset variable through as an empty string, which must mean the same thing.
        let blank =
            Config::load(None, environment(&[(environment::NODE_ID, "  ")])).expect("blank");
        assert_eq!(blank.node_id.as_str(), crate::instances::NodeId::DEFAULT);
        let named = Config::load(None, environment(&[(environment::NODE_ID, "pbx-node-2")]))
            .expect("named");
        assert_eq!(named.node_id.as_str(), "pbx-node-2");
    }

    #[test]
    fn the_trusted_proxies_are_the_private_ranges_until_the_environment_names_others() {
        let unset = Config::load(None, environment(&[])).expect("defaults");
        assert_eq!(unset.trusted_proxies, DEFAULT_TRUSTED_PROXIES);
        assert_eq!(
            unset.trusted_proxy_networks().len(),
            DEFAULT_TRUSTED_PROXIES.len()
        );
        let private = |address: &str| {
            unset
                .trusted_proxy_networks()
                .iter()
                .any(|network| network.contains(address.parse().expect("address")))
        };
        for address in [
            "127.0.0.1",
            "::1",
            "10.1.2.3",
            "172.18.0.4",
            "192.168.1.9",
            "fd00::7",
        ] {
            assert!(private(address), "{address} is trusted by default");
        }
        for address in ["192.0.2.10", "2001:db8::1", "198.51.100.1"] {
            assert!(!private(address), "{address} is not trusted by default");
        }
        // Compose passes an unset variable through as an empty string, which must keep the default.
        let blank =
            Config::load(None, environment(&[(environment::TRUSTED_PROXIES, " ")])).expect("blank");
        assert_eq!(blank.trusted_proxies, DEFAULT_TRUSTED_PROXIES);
        let named = Config::load(
            None,
            environment(&[(environment::TRUSTED_PROXIES, "198.51.100.7, 2001:db8::/48")]),
        )
        .expect("named");
        assert_eq!(named.trusted_proxies, ["198.51.100.7", "2001:db8::/48"]);
        assert_eq!(named.trusted_proxy_networks().len(), 2);
    }

    #[test]
    fn a_trusted_proxy_that_is_not_a_network_is_refused() {
        for refused in ["pbx.example.com", "198.51.100.7/24", "0.0.0.0/0"] {
            let error = Config::load(
                None,
                environment(&[(environment::TRUSTED_PROXIES, refused)]),
            )
            .expect_err(refused);
            assert!(
                error.to_string().contains("trusted_proxies"),
                "{refused}: {error}"
            );
        }
    }

    #[test]
    fn a_cluster_network_is_a_list_of_cidrs_and_a_bad_one_is_refused() {
        let unset = Config::load(None, environment(&[])).expect("defaults");
        assert!(unset.cluster_networks().is_empty());
        let set = Config::load(
            None,
            environment(&[(
                environment::CLUSTER_NETWORK,
                " 198.51.100.0/24 , 203.0.113.7 ,",
            )]),
        )
        .expect("networks");
        assert_eq!(
            set.cluster_networks()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["198.51.100.0/24".to_owned(), "203.0.113.7/32".to_owned()]
        );
        for bad in ["not-a-network", "0.0.0.0/0", "198.51.100.1/24"] {
            match Config::load(None, environment(&[(environment::CLUSTER_NETWORK, bad)])) {
                Err(ConfigError::Invalid(message)) => {
                    assert!(message.contains(environment::CLUSTER_NETWORK), "{message}")
                }
                other => panic!("{bad:?} should be refused, got {other:?}"),
            }
        }
    }

    fn xcap_environment(
        listen: &str,
        sources: &str,
        token_file: &str,
    ) -> impl Fn(&str) -> Option<String> + use<> {
        let map: HashMap<String, String> = [
            (environment::XCAP_LISTEN, listen),
            (environment::XCAP_TRUSTED_SOURCES, sources),
            (environment::XCAP_TOKEN_FILE, token_file),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
        move |key| map.get(key).cloned()
    }

    fn refused_naming(result: Result<Config, ConfigError>, variable: &str) {
        match result {
            Err(error) => assert!(error.to_string().contains(variable), "{variable}: {error}"),
            Ok(config) => panic!("should be refused naming {variable}, loaded {config:?}"),
        }
    }

    #[test]
    fn xcap_is_off_unless_a_listener_is_named_and_blank_variables_leave_it_off() {
        let unset = Config::load(None, environment(&[])).expect("defaults");
        assert_eq!(unset.xcap, XcapConfig::default());
        // The compose layer passes every variable through, so an unset one arrives blank.
        let blank = Config::load(None, xcap_environment("", "", "")).expect("blank");
        assert_eq!(blank.xcap.listen, None);
        // The positive control: all three, and it is on.
        let on = Config::load(
            None,
            xcap_environment(
                "0.0.0.0:8091",
                " 198.51.100.0/24 , 203.0.113.7 ,",
                "/run/secrets/xcap",
            ),
        )
        .expect("xcap");
        assert_eq!(on.xcap.listen, "0.0.0.0:8091".parse().ok());
        assert_eq!(
            on.xcap
                .networks()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["198.51.100.0/24".to_owned(), "203.0.113.7/32".to_owned()]
        );
        assert_eq!(on.xcap.token_file, Some(PathBuf::from("/run/secrets/xcap")));
    }

    #[test]
    fn a_listener_with_no_trusted_sources_or_no_token_file_is_refused_naming_the_variable() {
        refused_naming(
            Config::load(
                None,
                xcap_environment("0.0.0.0:8091", "", "/run/secrets/xcap"),
            ),
            environment::XCAP_TRUSTED_SOURCES,
        );
        refused_naming(
            Config::load(
                None,
                xcap_environment("0.0.0.0:8091", " , ", "/run/secrets/xcap"),
            ),
            environment::XCAP_TRUSTED_SOURCES,
        );
        refused_naming(
            Config::load(
                None,
                xcap_environment("0.0.0.0:8091", "198.51.100.0/24", ""),
            ),
            environment::XCAP_TOKEN_FILE,
        );
    }

    #[test]
    fn a_trusted_source_that_does_not_parse_or_holds_every_address_is_refused_naming_the_variable()
    {
        for bad in [
            "not-a-network",
            "0.0.0.0/0",
            "::/0",
            "198.51.100.1/24",
            "198.51.100.0/24,not-a-network",
        ] {
            refused_naming(
                Config::load(
                    None,
                    xcap_environment("0.0.0.0:8091", bad, "/run/secrets/xcap"),
                ),
                environment::XCAP_TRUSTED_SOURCES,
            );
        }
    }

    #[test]
    fn a_listen_address_that_is_not_one_is_refused_naming_the_variable() {
        refused_naming(
            Config::load(
                None,
                xcap_environment("not-an-address", "198.51.100.0/24", "/run/secrets/xcap"),
            ),
            environment::XCAP_LISTEN,
        );
    }

    #[test]
    fn trusted_sources_or_a_token_file_without_a_listener_are_refused_rather_than_ignored() {
        refused_naming(
            Config::load(None, xcap_environment("", "198.51.100.0/24", "")),
            environment::XCAP_TRUSTED_SOURCES,
        );
        refused_naming(
            Config::load(None, xcap_environment("", "", "/run/secrets/xcap")),
            environment::XCAP_TOKEN_FILE,
        );
    }

    #[test]
    fn xcap_settings_in_the_file_are_read_and_checked_like_the_environment() {
        let on: Config = from_yaml(
            "xcap:\n  listen: 0.0.0.0:8091\n  trusted_sources: [198.51.100.0/24]\n  token_file: /run/secrets/xcap\n",
        )
        .expect("parses");
        assert!(on.check().is_ok());
        let half: Config = from_yaml("xcap:\n  listen: 0.0.0.0:8091\n").expect("parses");
        refused_naming(
            half.check().map(|()| half.clone()),
            environment::XCAP_TRUSTED_SOURCES,
        );
        assert!(from_yaml::<Config>("xcap:\n  unknown: 1\n").is_err());
    }

    fn xcap_tls_fixture(name: &str) -> String {
        format!(
            "{}/tests/fixtures/xcap-tls/{name}",
            env!("CARGO_MANIFEST_DIR")
        )
    }

    /// An XCAP listener that is otherwise complete, with `tls` variables on top.
    fn xcap_tls_environment(tls: &[(&'static str, String)]) -> impl Fn(&str) -> Option<String> {
        let mut map: HashMap<String, String> = [
            (environment::XCAP_LISTEN, "0.0.0.0:8091"),
            (environment::XCAP_TRUSTED_SOURCES, "198.51.100.0/24"),
            (environment::XCAP_TOKEN_FILE, "/run/secrets/xcap"),
        ]
        .into_iter()
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect();
        for (key, value) in tls {
            map.insert((*key).to_owned(), value.clone());
        }
        move |key| map.get(key).cloned()
    }

    #[test]
    fn xcap_tls_is_off_by_default_on_with_a_certificate_and_a_key_and_mutual_with_a_client_ca() {
        let off = Config::load(
            None,
            xcap_environment("0.0.0.0:8091", "198.51.100.0/24", "/t"),
        )
        .expect("plain");
        assert!(!off.xcap.tls_enabled());
        assert!(off.xcap.tls_server_config().expect("no tls").is_none());
        let blank = Config::load(
            None,
            xcap_tls_environment(&[
                (environment::XCAP_TLS_CERT_FILE, " ".to_owned()),
                (environment::XCAP_TLS_KEY_FILE, String::new()),
                (environment::XCAP_TLS_CLIENT_CA_FILE, String::new()),
            ]),
        )
        .expect("blank variables are unset");
        assert!(!blank.xcap.tls_enabled());

        let tls = Config::load(
            None,
            xcap_tls_environment(&[
                (
                    environment::XCAP_TLS_CERT_FILE,
                    xcap_tls_fixture("server.crt"),
                ),
                (
                    environment::XCAP_TLS_KEY_FILE,
                    xcap_tls_fixture("server.key"),
                ),
            ]),
        )
        .expect("tls");
        assert!(tls.xcap.tls_enabled());
        assert!(tls.xcap.tls_server_config().expect("builds").is_some());
        let mutual = Config::load(
            None,
            xcap_tls_environment(&[
                (
                    environment::XCAP_TLS_CERT_FILE,
                    xcap_tls_fixture("server.crt"),
                ),
                (
                    environment::XCAP_TLS_KEY_FILE,
                    xcap_tls_fixture("server.key"),
                ),
                (
                    environment::XCAP_TLS_CLIENT_CA_FILE,
                    xcap_tls_fixture("ca.crt"),
                ),
            ]),
        )
        .expect("mutual tls");
        assert!(mutual.xcap.tls_server_config().expect("builds").is_some());
    }

    #[test]
    fn xcap_tls_settings_that_do_not_make_a_listener_are_refused_naming_the_variable() {
        let certificate = || xcap_tls_fixture("server.crt");
        let key = || xcap_tls_fixture("server.key");
        refused_naming(
            Config::load(
                None,
                xcap_tls_environment(&[(environment::XCAP_TLS_CERT_FILE, certificate())]),
            ),
            environment::XCAP_TLS_KEY_FILE,
        );
        refused_naming(
            Config::load(
                None,
                xcap_tls_environment(&[(environment::XCAP_TLS_KEY_FILE, key())]),
            ),
            environment::XCAP_TLS_CERT_FILE,
        );
        refused_naming(
            Config::load(
                None,
                xcap_tls_environment(&[(
                    environment::XCAP_TLS_CLIENT_CA_FILE,
                    xcap_tls_fixture("ca.crt"),
                )]),
            ),
            environment::XCAP_TLS_CLIENT_CA_FILE,
        );
        // TLS settings without a listener serve nothing.
        refused_naming(
            Config::load(
                None,
                environment(&[
                    (environment::XCAP_TLS_CERT_FILE, "/c"),
                    (environment::XCAP_TLS_KEY_FILE, "/k"),
                ]),
            ),
            environment::XCAP_TLS_CERT_FILE,
        );
    }

    #[test]
    fn xcap_tls_files_that_cannot_be_used_stop_the_start_naming_the_variable() {
        fn built(certificate: &str, key: &str, client_ca: Option<&str>) -> Result<(), ConfigError> {
            let mut tls = vec![
                (environment::XCAP_TLS_CERT_FILE, certificate.to_owned()),
                (environment::XCAP_TLS_KEY_FILE, key.to_owned()),
            ];
            if let Some(client_ca) = client_ca {
                tls.push((environment::XCAP_TLS_CLIENT_CA_FILE, client_ca.to_owned()));
            }
            let config = Config::load(None, xcap_tls_environment(&tls))?;
            config.xcap.tls_server_config().map(|_| ())
        }
        let naming = |result: Result<(), ConfigError>, variable: &str| match result {
            Err(error) => assert!(error.to_string().contains(variable), "{variable}: {error}"),
            Ok(()) => panic!("should be refused naming {variable}"),
        };
        let certificate = xcap_tls_fixture("server.crt");
        let key = xcap_tls_fixture("server.key");
        let ca = xcap_tls_fixture("ca.crt");
        // The positive control: the same three files together build.
        built(&certificate, &key, Some(&ca)).expect("a complete mutual TLS setup builds");

        let missing = xcap_tls_fixture("absent.pem");
        naming(built(&missing, &key, None), environment::XCAP_TLS_CERT_FILE);
        naming(
            built(&certificate, &missing, None),
            environment::XCAP_TLS_KEY_FILE,
        );
        naming(
            built(&certificate, &key, Some(&missing)),
            environment::XCAP_TLS_CLIENT_CA_FILE,
        );
        // A file that is not PEM holds no certificate, no key and no authority.
        let not_pem = xcap_tls_fixture("generate.sh");
        naming(built(&not_pem, &key, None), environment::XCAP_TLS_CERT_FILE);
        naming(
            built(&certificate, &not_pem, None),
            environment::XCAP_TLS_KEY_FILE,
        );
        naming(
            built(&certificate, &key, Some(&not_pem)),
            environment::XCAP_TLS_CLIENT_CA_FILE,
        );
        // A key that is another certificate's.
        naming(
            built(&certificate, &xcap_tls_fixture("client.key"), None),
            environment::XCAP_TLS_KEY_FILE,
        );
    }

    #[test]
    fn xcap_tls_settings_in_the_file_are_read_and_checked_like_the_environment() {
        let complete: Config = from_yaml(
            "xcap:\n  listen: 0.0.0.0:8091\n  trusted_sources: [198.51.100.0/24]\n  token_file: /t\n  tls_cert_file: /c\n  tls_key_file: /k\n  tls_client_ca_file: /ca\n",
        )
        .expect("parses");
        assert_eq!(complete.xcap.tls_client_ca_file, Some(PathBuf::from("/ca")));
        assert!(complete.check().is_ok());
        let keyless: Config = from_yaml(
            "xcap:\n  listen: 0.0.0.0:8091\n  trusted_sources: [198.51.100.0/24]\n  token_file: /t\n  tls_cert_file: /c\n",
        )
        .expect("parses");
        refused_naming(
            keyless.check().map(|()| keyless.clone()),
            environment::XCAP_TLS_KEY_FILE,
        );
    }

    #[test]
    fn the_xcap_token_is_read_trimmed_and_an_empty_or_spaced_one_is_refused() {
        let directory = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/xcap-token-test")
            .join(std::process::id().to_string());
        std::fs::create_dir_all(&directory).expect("directory");
        let configured = |name: &str, text: &str| {
            let path = directory.join(name);
            std::fs::write(&path, text).expect("write");
            XcapConfig {
                token_file: Some(path),
                ..XcapConfig::default()
            }
        };
        assert_eq!(
            configured("good", "3f9a0c5e7b1d\n").token().expect("token"),
            Some("3f9a0c5e7b1d".to_owned())
        );
        assert!(configured("empty", "\n").token().is_err());
        assert!(configured("spaced", "two words").token().is_err());
        assert_eq!(XcapConfig::default().token().expect("none"), None);
        let missing = XcapConfig {
            token_file: Some(directory.join("missing")),
            ..XcapConfig::default()
        };
        assert!(matches!(missing.token(), Err(ConfigError::Read { .. })));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_cluster_address_is_an_ip_address_and_unset_when_blank() {
        let unset = Config::load(None, environment(&[])).expect("defaults");
        assert_eq!(unset.cluster_address, None);
        let blank =
            Config::load(None, environment(&[(environment::CLUSTER_ADDRESS, " ")])).expect("blank");
        assert_eq!(blank.cluster_address, None);
        let set = Config::load(
            None,
            environment(&[(environment::CLUSTER_ADDRESS, "198.51.100.12")]),
        )
        .expect("an address");
        assert_eq!(
            set.cluster_address,
            Some("198.51.100.12".parse().expect("address"))
        );
        let message = match Config::load(
            None,
            environment(&[(environment::CLUSTER_ADDRESS, "node-2.example.com")]),
        ) {
            Err(error @ ConfigError::Environment { .. }) => error.to_string(),
            other => panic!("expected an environment error, got {other:?}"),
        };
        assert!(message.contains(environment::CLUSTER_ADDRESS), "{message}");
    }

    #[test]
    fn a_node_id_that_cannot_be_rendered_safely_is_refused_by_its_variable() {
        let message = match Config::load(None, environment(&[(environment::NODE_ID, "node ${X}")]))
        {
            Err(error @ ConfigError::Environment { .. }) => error.to_string(),
            other => panic!("expected an environment error, got {other:?}"),
        };
        assert!(message.contains(environment::NODE_ID), "{message}");
    }

    #[test]
    fn the_admin_url_is_read_only_when_set_and_blank_is_unset() {
        let config = Config::load(
            None,
            environment(&[
                (
                    environment::DATABASE_ADMIN_URL,
                    "postgresql://admin@db-1,db-2/siphon_pbx?target_session_attrs=read-write",
                ),
                (
                    environment::DATABASE_ADMIN_PASSWORD_FILE,
                    "/run/secrets/admin",
                ),
            ]),
        )
        .expect("config");
        assert_eq!(
            config.database.admin_url.as_deref(),
            Some("postgresql://admin@db-1,db-2/siphon_pbx?target_session_attrs=read-write")
        );
        assert_eq!(
            config.database.admin_password_file,
            Some(PathBuf::from("/run/secrets/admin"))
        );
        let blank = Config::load(
            None,
            environment(&[
                (environment::DATABASE_ADMIN_URL, " "),
                (environment::DATABASE_ADMIN_PASSWORD_FILE, ""),
            ]),
        )
        .expect("config");
        assert_eq!(blank.database.admin_url, None);
        assert_eq!(blank.database.admin_password_file, None);
    }

    #[test]
    fn the_registrar_store_is_unset_unless_a_url_is_given_and_blank_is_unset() {
        assert_eq!(
            Config::load(None, environment(&[])).expect("config").redis,
            RedisConfig::default()
        );
        let blank = Config::load(
            None,
            environment(&[
                (environment::REDIS_URL, " "),
                (environment::REDIS_PASSWORD_FILE, ""),
                (environment::REDIS_SENTINEL_PASSWORD_FILE, ""),
                (environment::REDIS_CA_FILE, ""),
            ]),
        )
        .expect("config");
        assert_eq!(blank.redis, RedisConfig::default());
        let set = Config::load(
            None,
            environment(&[
                (environment::REDIS_URL, "rediss://198.51.100.20:6380/0"),
                (environment::REDIS_PASSWORD_FILE, "/run/redis/password"),
                (environment::REDIS_CA_FILE, "/run/redis/ca.pem"),
            ]),
        )
        .expect("config");
        assert_eq!(
            set.redis,
            RedisConfig {
                url: Some("rediss://198.51.100.20:6380/0".to_owned()),
                password_file: Some(PathBuf::from("/run/redis/password")),
                sentinel_password_file: None,
                ca_file: Some(PathBuf::from("/run/redis/ca.pem")),
            }
        );
    }

    #[test]
    fn the_registrar_store_is_read_from_the_file_and_the_environment_overrides_it() {
        let file: Config = from_yaml(
            "redis:\n  url: redis+sentinel://198.51.100.21,198.51.100.22/primary/1\n  password_file: /run/redis/password\n  sentinel_password_file: /run/redis/sentinel\n",
        )
        .expect("yaml");
        assert_eq!(
            file.redis.url.as_deref(),
            Some("redis+sentinel://198.51.100.21,198.51.100.22/primary/1")
        );
        assert_eq!(
            file.redis.sentinel_password_file,
            Some(PathBuf::from("/run/redis/sentinel"))
        );
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-redis-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        std::fs::write(&path, "redis:\n  url: redis://198.51.100.20:6379\n").expect("write");
        let overridden = Config::load(
            Some(&path),
            environment(&[(environment::REDIS_URL, "redis://198.51.100.30:6379")]),
        )
        .expect("load");
        assert_eq!(
            overridden.redis.url.as_deref(),
            Some("redis://198.51.100.30:6379")
        );
        let kept = Config::load(Some(&path), environment(&[])).expect("load");
        assert_eq!(
            kept.redis.url.as_deref(),
            Some("redis://198.51.100.20:6379")
        );
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn nothing_set_means_no_turn_relay_and_blank_variables_are_unset() {
        let none = Config::load(None, environment(&[])).expect("load");
        assert_eq!(none.turn, crate::turn_config::TurnConfig::default());
        assert!(none.turn().expect("turn").is_none());
        let blank = Config::load(
            None,
            environment(&[
                (crate::turn_config::TURN_SECRET_FILE, " "),
                (crate::turn_config::TURN_URIS, ""),
                (crate::turn_config::TURN_CREDENTIAL_TTL_SECS, ""),
            ]),
        )
        .expect("blank is unset");
        assert!(blank.turn().expect("turn").is_none());
        assert_eq!(blank.turn.credential_ttl_secs, 3600);
    }

    #[test]
    fn a_secret_and_uris_give_a_relay_and_the_environment_beats_the_file() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-turn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("directory");
        let secret = directory.join("turn_secret");
        std::fs::write(&secret, "static-auth-secret\n").expect("secret");
        let file = directory.join("siphon-pbx.yaml");
        std::fs::write(
            &file,
            format!(
                "turn:\n  secret_file: {}\n  uris:\n    - turn:192.0.2.10:3478\n  credential_ttl_secs: 600\n",
                secret.display()
            ),
        )
        .expect("file");
        let from_file = Config::load(Some(&file), environment(&[])).expect("load");
        let settings = from_file.turn().expect("turn").expect("a relay");
        assert_eq!(settings.uris(), ["turn:192.0.2.10:3478"]);
        assert_eq!(settings.credential_ttl_secs(), 600);

        let from_environment = Config::load(
            Some(&file),
            environment(&[
                (
                    crate::turn_config::TURN_URIS,
                    "turn:192.0.2.20:3478, turn:192.0.2.20:3478?transport=tcp",
                ),
                (crate::turn_config::TURN_CREDENTIAL_TTL_SECS, "7200"),
            ]),
        )
        .expect("load");
        let settings = from_environment.turn().expect("turn").expect("a relay");
        assert_eq!(
            settings.uris(),
            ["turn:192.0.2.20:3478", "turn:192.0.2.20:3478?transport=tcp"]
        );
        assert_eq!(settings.credential_ttl_secs(), 7200);
        // The secret read is the file's, trimmed as siphon-rtp trims it.
        let minted = settings.mint("m-1", jiff::Timestamp::from_second(1_000).expect("time"));
        assert_eq!(
            minted,
            crate::turn_credentials::credential_for(
                &crate::turn_credentials::TurnSecret::new("static-auth-secret").expect("secret"),
                8_200,
                "m-1"
            )
        );
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    /// Each refusal beside the configuration that differs from it only in what is refused.
    #[test]
    fn half_a_turn_setting_a_bad_uri_and_a_lifetime_out_of_range_are_refused() {
        let load = |pairs: &[(&str, &str)]| Config::load(None, environment(pairs));
        let secret = (crate::turn_config::TURN_SECRET_FILE, "/secrets/turn_secret");
        let uris = (crate::turn_config::TURN_URIS, "turn:192.0.2.10:3478");
        assert!(load(&[secret, uris]).is_ok());
        assert!(load(&[secret]).is_err(), "a secret with no URI");
        assert!(load(&[uris]).is_err(), "URIs with no secret");
        assert!(
            load(&[secret, (crate::turn_config::TURN_URIS, "http://192.0.2.10")]).is_err(),
            "a URI that is not stun:, turn: or turns:"
        );
        assert!(
            load(&[
                secret,
                (
                    crate::turn_config::TURN_URIS,
                    "turn:192.0.2.10:3478?transport=sctp"
                )
            ])
            .is_err()
        );
        for (seconds, accepted) in [
            ("59", false),
            ("60", true),
            ("86400", true),
            ("86401", false),
            ("soon", false),
        ] {
            let outcome = load(&[
                secret,
                uris,
                (crate::turn_config::TURN_CREDENTIAL_TTL_SECS, seconds),
            ]);
            assert_eq!(outcome.is_ok(), accepted, "{seconds}");
        }
    }

    /// The switch registers the organisation-host `turns:` placeholder beside the listed URIs, or alone when none
    /// is listed, which is how a deployment with no public 3478 runs. Each beside the switch off.
    #[test]
    fn the_tls_switch_adds_the_organisation_host_uri_beside_the_others_or_stands_alone() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-turns-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("directory");
        let secret_path = directory.join("turn_secret");
        std::fs::write(&secret_path, "static-auth-secret").expect("secret");
        let secret = (
            crate::turn_config::TURN_SECRET_FILE,
            secret_path.to_str().expect("path"),
        );
        let uris = (
            crate::turn_config::TURN_URIS,
            "turn:192.0.2.10:3478,turn:192.0.2.10:3478?transport=tcp",
        );
        let on = (crate::turn_config::TURN_TLS, "true");
        let load = |pairs: &[(&str, &str)]| Config::load(None, environment(pairs));
        let uris_of = |config: &Config| {
            config
                .turn()
                .expect("turn")
                .expect("a relay")
                .uris()
                .to_vec()
        };

        // Positive control: switch off, the URIs are exactly what was listed.
        let off = load(&[secret, uris, (crate::turn_config::TURN_TLS, "false")]).expect("load");
        assert_eq!(
            uris_of(&off),
            ["turn:192.0.2.10:3478", "turn:192.0.2.10:3478?transport=tcp"]
        );
        assert_eq!(off.turn.effective_uris(), uris_of(&off));

        // Mixed: the listed ones, then the placeholder each answer fills in with the host it is given on.
        let mixed = load(&[secret, uris, on]).expect("load");
        let expected = [
            "turn:192.0.2.10:3478",
            "turn:192.0.2.10:3478?transport=tcp",
            crate::turn_credentials::ORGANISATION_HOST_URI,
        ];
        assert_eq!(uris_of(&mixed), expected);
        assert_eq!(mixed.turn.effective_uris(), expected);

        // Turns only: the switch alone gives the one URI, and no UDP or plain TCP one.
        let only = load(&[secret, on]).expect("load");
        assert_eq!(
            uris_of(&only),
            [crate::turn_credentials::ORGANISATION_HOST_URI]
        );
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn the_tls_switch_needs_a_secret_and_is_true_or_false_and_nothing_else() {
        let load = |pairs: &[(&str, &str)]| Config::load(None, environment(pairs));
        let secret = (crate::turn_config::TURN_SECRET_FILE, "/secrets/turn_secret");
        assert!(load(&[secret, (crate::turn_config::TURN_TLS, "true")]).is_ok());
        assert!(
            load(&[(crate::turn_config::TURN_TLS, "true")]).is_err(),
            "the switch with no secret to mint under"
        );
        assert!(load(&[secret, (crate::turn_config::TURN_TLS, "yes")]).is_err());
        // Blank is unset, as for every other variable of the section.
        assert!(
            load(&[(crate::turn_config::TURN_TLS, " ")])
                .expect("load")
                .turn()
                .expect("turn")
                .is_none()
        );
    }

    #[test]
    fn a_missing_or_empty_turn_secret_file_stops_the_process_when_the_relay_is_read() {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-config-turn-empty-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("directory");
        let path = directory.join("turn_secret");
        let config = |path: &Path| {
            Config::load(
                None,
                environment(&[
                    (
                        crate::turn_config::TURN_SECRET_FILE,
                        path.to_str().expect("path"),
                    ),
                    (crate::turn_config::TURN_URIS, "turn:192.0.2.10:3478"),
                ]),
            )
            .expect("the setting itself is whole")
        };
        assert!(config(&path).turn().is_err(), "no such file");
        std::fs::write(&path, "\n").expect("write");
        assert!(config(&path).turn().is_err(), "an empty file");
        std::fs::write(&path, "static-auth-secret").expect("write");
        assert!(config(&path).turn().expect("turn").is_some());
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    /// Each refusal beside the configuration that differs from it only in what is refused, and loads.
    #[test]
    fn a_registrar_store_siphon_sip_could_not_be_given_is_refused_beside_one_it_can() {
        let load = |pairs: &[(&str, &str)]| Config::load(None, environment(pairs));
        for (refused, accepted) in [
            (
                vec![(environment::REDIS_URL, "redis://:secret@198.51.100.20")],
                vec![(environment::REDIS_URL, "redis://198.51.100.20")],
            ),
            (
                vec![(environment::REDIS_PASSWORD_FILE, "/run/redis/password")],
                vec![
                    (environment::REDIS_URL, "redis://198.51.100.20"),
                    (environment::REDIS_PASSWORD_FILE, "/run/redis/password"),
                ],
            ),
            (
                vec![
                    (environment::REDIS_URL, "redis://198.51.100.20"),
                    (environment::REDIS_CA_FILE, "/run/redis/ca.pem"),
                ],
                vec![
                    (environment::REDIS_URL, "rediss://198.51.100.20"),
                    (environment::REDIS_CA_FILE, "/run/redis/ca.pem"),
                ],
            ),
            (
                vec![
                    (environment::REDIS_URL, "redis://198.51.100.20"),
                    (environment::REDIS_SENTINEL_PASSWORD_FILE, "/run/redis/s"),
                ],
                vec![
                    (
                        environment::REDIS_URL,
                        "redis+sentinel://198.51.100.20/primary",
                    ),
                    (environment::REDIS_SENTINEL_PASSWORD_FILE, "/run/redis/s"),
                ],
            ),
        ] {
            assert!(
                matches!(load(&refused), Err(ConfigError::Invalid(_))),
                "{refused:?} loaded"
            );
            assert!(load(&accepted).is_ok(), "{accepted:?} was refused");
        }
    }

    #[test]
    fn a_refused_registrar_url_is_not_repeated_in_the_error() {
        let error = Config::load(
            None,
            environment(&[(environment::REDIS_URL, "redis://:hunter2@198.51.100.20")]),
        )
        .expect_err("refused");
        assert!(!error.to_string().contains("hunter2"), "{error}");
    }

    #[test]
    fn the_registrar_store_passwords_are_read_from_their_files_trimmed_and_never_empty() {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-config-redis-secret-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let password = directory.join("password");
        let empty = directory.join("empty");
        std::fs::write(&password, "s3cret p@ss\n").expect("write");
        std::fs::write(&empty, "\n").expect("write");
        let with = |path: &Path| RedisConfig {
            url: Some("redis+sentinel://198.51.100.20/primary".to_owned()),
            password_file: Some(path.to_owned()),
            sentinel_password_file: Some(path.to_owned()),
            ca_file: None,
        };
        assert_eq!(
            with(&password).password().expect("read").as_deref(),
            Some("s3cret p@ss")
        );
        assert_eq!(
            with(&password)
                .sentinel_password()
                .expect("read")
                .as_deref(),
            Some("s3cret p@ss")
        );
        assert!(matches!(
            with(&empty).password(),
            Err(ConfigError::Invalid(_))
        ));
        let missing = directory.join("missing");
        assert!(matches!(
            with(&missing).password(),
            Err(ConfigError::Read { path, .. }) if path == missing
        ));
        assert_eq!(RedisConfig::default().password().expect("none"), None);
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn the_database_ca_file_is_read_only_when_set_and_blank_is_unset() {
        let config = Config::load(
            None,
            environment(&[(environment::DATABASE_CA_FILE, "/secrets/database-ca.crt")]),
        )
        .expect("config");
        assert_eq!(
            config.database.ca_file,
            Some(PathBuf::from("/secrets/database-ca.crt"))
        );
        let blank = Config::load(None, environment(&[(environment::DATABASE_CA_FILE, " ")]))
            .expect("config");
        assert_eq!(blank.database.ca_file, None);
    }

    #[test]
    fn the_environment_overrides_the_file() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        std::fs::write(
            &path,
            "listen: 0.0.0.0:9000\npublic_url: https://pbx.example.com/\ndatabase:\n  url: postgresql://a@db/a\n  pool_size: 4\n",
        )
        .expect("write");
        let config = Config::load(
            Some(&path),
            environment(&[
                (environment::DATABASE_URL, "postgresql://b@db/b"),
                (environment::DATABASE_PASSWORD_FILE, "/run/secrets/db"),
                (environment::METRICS_LISTEN, "0.0.0.0:9109"),
                (environment::HEP_LISTEN, "0.0.0.0:9060"),
                (environment::SIP_TLS_LISTEN, "127.0.0.1:5062"),
                // Not the default, so this proves the override rather than agreeing with it.
                (environment::CAPTURE_RETENTION_DAYS, "14"),
            ]),
        )
        .expect("load");
        assert_eq!(config.listen, "0.0.0.0:9000".parse().expect("address"));
        assert_eq!(config.database.url, "postgresql://b@db/b");
        assert_eq!(
            config.database.password_file,
            Some(PathBuf::from("/run/secrets/db"))
        );
        assert_eq!(config.database.pool_size, 4);
        assert_eq!(config.metrics_listen, "0.0.0.0:9109".parse().ok());
        assert_eq!(config.hep_listen, "0.0.0.0:9060".parse().ok());
        assert_eq!(config.sip_tls_listen.as_deref(), Some("127.0.0.1:5062"));
        assert_eq!(config.capture_retention_days, 14);
        assert!(config.secure_cookies());
        assert_eq!(config.base_url(), "https://pbx.example.com");
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn a_bad_value_is_reported_by_its_key_path_and_its_line() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-path-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        std::fs::write(
            &path,
            "listen: 127.0.0.1:9090\ndatabase:\n  url: postgresql://a@db/a\n  pool_size: many\n",
        )
        .expect("write");
        let message = match Config::load(Some(&path), environment(&[])) {
            Err(error @ ConfigError::Parse { .. }) => error.to_string(),
            other => panic!("expected a parse error, got {other:?}"),
        };
        assert!(message.contains("database.pool_size"), "{message}");
        assert!(message.contains("line 4"), "{message}");
        // The positive control: the same file with a number there is read.
        std::fs::write(
            &path,
            "listen: 127.0.0.1:9090\ndatabase:\n  url: postgresql://a@db/a\n  pool_size: 4\n",
        )
        .expect("write");
        let config = Config::load(Some(&path), environment(&[])).expect("load");
        assert_eq!(config.database.pool_size, 4);
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn a_merge_key_a_repeated_key_or_a_second_document_is_refused() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-yaml-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        for text in [
            "database:\n  <<: {url: postgresql://a@db/a}\n  pool_size: 2\n",
            "listen: 127.0.0.1:8080\nlisten: 127.0.0.1:9090\n",
            "listen: 127.0.0.1:8080\n---\nlisten: 127.0.0.1:9090\n",
        ] {
            std::fs::write(&path, text).expect("write");
            assert!(
                matches!(
                    Config::load(Some(&path), environment(&[])),
                    Err(ConfigError::Parse { .. })
                ),
                "{text:?} was taken"
            );
        }
        // The positive control: the same settings written once, in one document, are read.
        std::fs::write(
            &path,
            "listen: 127.0.0.1:9090\ndatabase:\n  url: postgresql://a@db/a\n  pool_size: 2\n",
        )
        .expect("write");
        let config = Config::load(Some(&path), environment(&[])).expect("load");
        assert_eq!(config.listen, "127.0.0.1:9090".parse().expect("address"));
        assert_eq!(config.database.url, "postgresql://a@db/a");
        assert_eq!(config.database.pool_size, 2);
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn no_s_cscf_is_trusted_until_one_is_named() {
        let config = Config::load(None, environment(&[])).expect("defaults");
        assert!(config.isc.trusted_sources.is_empty());
        assert!(config.isc.trusted_networks().is_empty());
        assert_eq!(config.isc.unknown_served_user, UnknownServedUser::Reject);
    }

    #[test]
    fn the_isc_settings_come_from_the_file_and_the_environment_overrides_them() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-isc-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        std::fs::write(
            &path,
            "isc:\n  trusted_sources: [192.0.2.10]\n  unknown_served_user: continue\n  sip_address: pbx.ims.example.test\n",
        )
        .expect("write");
        let from_file = Config::load(Some(&path), environment(&[])).expect("load");
        assert_eq!(from_file.isc.trusted_sources, ["192.0.2.10"]);
        assert_eq!(from_file.isc.own_host(), "pbx.ims.example.test");
        assert_eq!(
            from_file.isc.unknown_served_user,
            UnknownServedUser::Continue
        );
        let overridden = Config::load(
            Some(&path),
            environment(&[
                (
                    environment::ISC_TRUSTED_SOURCES,
                    "198.51.100.0/24, 203.0.113.7",
                ),
                (environment::ISC_UNKNOWN_SERVED_USER, "reject"),
                (environment::SIP_ADDRESS, "192.0.2.40"),
            ]),
        )
        .expect("load");
        assert_eq!(overridden.isc.own_host(), "192.0.2.40");
        assert_eq!(
            overridden.isc.trusted_sources,
            ["198.51.100.0/24", "203.0.113.7"]
        );
        assert_eq!(
            overridden.isc.unknown_served_user,
            UnknownServedUser::Reject
        );
        let networks = overridden.isc.trusted_networks();
        assert!(
            networks
                .iter()
                .any(|network| network.contains("198.51.100.9".parse().expect("address")))
        );
        assert!(
            !networks
                .iter()
                .any(|network| network.contains("192.0.2.10".parse().expect("address")))
        );
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn an_isc_setting_that_cannot_be_honoured_is_refused() {
        for (variable, value) in [
            (environment::ISC_TRUSTED_SOURCES, "scscf.example.test"),
            (environment::ISC_TRUSTED_SOURCES, "198.51.100.1/24"),
            (environment::ISC_UNKNOWN_SERVED_USER, "ignore"),
        ] {
            assert!(
                Config::load(
                    None,
                    environment(&[(variable, value), (environment::SIP_ADDRESS, "192.0.2.40")])
                )
                .is_err(),
                "{variable}={value} was accepted"
            );
        }
    }

    #[test]
    fn an_s_cscf_cannot_be_trusted_without_naming_the_host_it_reaches_this_server_at() {
        // Without it a handed-over INVITE's Route cannot be read: which entries are this server's own
        // and which is the S-CSCF's is exactly what this host decides.
        for address in [None, Some(""), Some("   ")] {
            let mut variables = vec![(environment::ISC_TRUSTED_SOURCES, "192.0.2.30")];
            if let Some(address) = address {
                variables.push((environment::SIP_ADDRESS, address));
            }
            assert!(
                Config::load(None, environment(&variables)).is_err(),
                "{address:?} was accepted"
            );
        }
        // A port would never match a Route entry's host, which is compared without one.
        for address in ["pbx.ims.example.test:5060", "192.0.2.40:5060", "pbx ims"] {
            assert!(
                Config::load(
                    None,
                    environment(&[
                        (environment::ISC_TRUSTED_SOURCES, "192.0.2.30"),
                        (environment::SIP_ADDRESS, address),
                    ])
                )
                .is_err(),
                "{address:?} was accepted"
            );
        }
        for address in [
            "pbx.ims.example.test",
            "192.0.2.40",
            "2001:db8::40",
            "[2001:db8::40]",
        ] {
            let config = Config::load(
                None,
                environment(&[
                    (environment::ISC_TRUSTED_SOURCES, "192.0.2.30"),
                    (environment::SIP_ADDRESS, address),
                ]),
            )
            .unwrap_or_else(|error| panic!("{address:?}: {error}"));
            assert_eq!(config.isc.own_host(), address);
        }
        // With no S-CSCF it is not asked for: a PBX outside an IMS core starts as it always did.
        assert!(Config::load(None, environment(&[])).is_ok());
    }

    #[test]
    fn teams_is_off_unless_an_sbc_fqdn_is_named_and_then_defaults_to_microsofts_own_settings() {
        // Unset and blank are one thing: the compose layer passes every variable through, so a deployment
        // without Teams sees all five as "".
        let blank = [
            (environment::TEAMS_SBC_FQDN, ""),
            (environment::TEAMS_PORT, ""),
            (environment::TEAMS_CERTIFICATE_DIR, ""),
            (environment::TEAMS_SIGNALLING_NETWORKS, ""),
            (environment::TEAMS_PROXIES, ""),
            (environment::TEAMS_SERVER_CA, ""),
        ];
        for variables in [&[][..], &blank[..]] {
            let config = Config::load(None, environment(variables)).expect("defaults");
            assert!(!config.teams.is_enabled(), "{variables:?}");
            assert_eq!(config.teams, TeamsConfig::default(), "{variables:?}");
        }

        let config = Config::load(
            None,
            environment(&[
                (environment::TEAMS_SBC_FQDN, " SBC.Example.COM. "),
                (environment::TEAMS_CERTIFICATE_DIR, "/etc/siphon/teams"),
            ]),
        )
        .expect("enabled");
        assert!(config.teams.is_enabled());
        assert_eq!(config.teams.sbc_fqdn().as_deref(), Some("sbc.example.com"));
        assert_eq!(config.teams.port, 5068);
        assert_eq!(
            config.teams.certificate_dir.as_deref(),
            Some(Path::new("/etc/siphon/teams"))
        );
        // Microsoft's published ranges, trusted as the /14s they are, not split or narrowed.
        assert_eq!(
            config
                .teams
                .signalling_networks()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["52.112.0.0/14", "52.120.0.0/14", "2603:1063:400::/40"]
        );
        assert!(
            config
                .teams
                .signalling_networks()
                .iter()
                .any(|network| network.contains("52.114.0.1".parse().expect("address")))
        );
        assert_eq!(
            config.teams.proxies(),
            [
                TeamsProxy {
                    host: "sip.pstnhub.microsoft.com".to_owned(),
                    port: 5061
                },
                TeamsProxy {
                    host: "sip2.pstnhub.microsoft.com".to_owned(),
                    port: 5061
                },
                TeamsProxy {
                    host: "sip3.pstnhub.microsoft.com".to_owned(),
                    port: 5061
                },
            ]
        );
    }

    #[test]
    fn every_teams_setting_comes_from_the_environment() {
        let config = Config::load(
            None,
            environment(&[
                (environment::TEAMS_SBC_FQDN, "sbc.example.test"),
                (environment::TEAMS_PORT, "5069"),
                (environment::TEAMS_CERTIFICATE_DIR, "/certificates/live/sbc"),
                (
                    environment::TEAMS_SIGNALLING_NETWORKS,
                    "127.0.0.1, 198.51.100.0/24",
                ),
                (environment::TEAMS_PROXIES, "127.0.0.1:15061,[::1]:15062"),
                (
                    environment::TEAMS_SERVER_CA,
                    " /certificates/microsoft-roots.pem ",
                ),
            ]),
        )
        .expect("load");
        assert_eq!(config.teams.port, 5069);
        assert_eq!(
            config.teams.server_ca.as_deref(),
            Some(Path::new("/certificates/microsoft-roots.pem"))
        );
        assert_eq!(
            config
                .teams
                .signalling_networks()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            ["127.0.0.1/32", "198.51.100.0/24"]
        );
        assert_eq!(
            config.teams.proxies(),
            [
                TeamsProxy {
                    host: "127.0.0.1".to_owned(),
                    port: 15061
                },
                TeamsProxy {
                    host: "[::1]".to_owned(),
                    port: 15062
                },
            ]
        );
    }

    /// **Microsoft's certificates are verified exactly when the authority they chain to is named**, and only
    /// on an SBC: siphon-sip's bundled roots do not hold that authority, so verifying without one would refuse
    /// every call to Teams. The control is the same SBC without it, which verifies nothing, as before.
    #[test]
    fn microsofts_certificates_are_verified_only_once_the_authority_they_chain_to_is_named() {
        let enabled = [
            (environment::TEAMS_SBC_FQDN, "sbc.example.com"),
            (environment::TEAMS_CERTIFICATE_DIR, "/etc/siphon/teams"),
        ];
        let plain = Config::load(None, environment(&enabled)).expect("an SBC");
        assert!(!plain.teams.verifies_microsoft());
        let mut named = enabled.to_vec();
        named.push((
            environment::TEAMS_SERVER_CA,
            "/etc/siphon/teams/microsoft.pem",
        ));
        let verified = Config::load(None, environment(&named)).expect("an SBC that verifies");
        assert!(verified.teams.verifies_microsoft());
        // Not an SBC at all, a bundle named or not: nothing to verify.
        let not_an_sbc = TeamsConfig {
            server_ca: Some(PathBuf::from("/etc/siphon/teams/microsoft.pem")),
            ..TeamsConfig::default()
        };
        assert!(!not_an_sbc.verifies_microsoft());
    }

    #[test]
    fn single_organisation_mode_is_off_unless_a_reference_is_named() {
        let unset = Config::load(None, environment(&[])).expect("defaults");
        assert_eq!(unset.single_organisation, None);
        // Compose passes an unset variable through as an empty string.
        let blank = Config::load(
            None,
            environment(&[(environment::SINGLE_ORGANISATION, "  ")]),
        )
        .expect("blank");
        assert_eq!(blank.single_organisation, None);
        let named = Config::load(
            None,
            environment(&[(environment::SINGLE_ORGANISATION, " install-0042 ")]),
        )
        .expect("named");
        assert_eq!(named.single_organisation.as_deref(), Some("install-0042"));
    }

    #[test]
    fn frame_ancestors_are_none_unless_named_and_are_read_from_the_file_or_the_environment() {
        let unset = Config::load(None, environment(&[])).expect("defaults");
        assert_eq!(unset.frame_ancestors().expect("none"), Vec::<String>::new());
        // Compose passes an unset variable through as an empty string.
        let blank = Config::load(None, environment(&[(environment::FRAME_ANCESTORS, " , ")]))
            .expect("blank");
        assert_eq!(blank.frame_ancestors().expect("none"), Vec::<String>::new());
        let named = Config::load(
            None,
            environment(&[(
                environment::FRAME_ANCESTORS,
                "https://Console.example.com/, https://cloud.example.com:8443",
            )]),
        )
        .expect("named");
        assert_eq!(
            named.frame_ancestors().expect("parses"),
            vec![
                "https://console.example.com".to_owned(),
                "https://cloud.example.com:8443".to_owned(),
            ]
        );
        let from_file: Config =
            from_yaml("frame_ancestors: [\"https://console.example.com\"]\n").expect("parses");
        assert_eq!(
            from_file.frame_ancestors().expect("parses"),
            vec!["https://console.example.com".to_owned()]
        );
    }

    #[test]
    fn the_self_keyword_is_a_frame_ancestor_from_the_environment() {
        let config = Config::load(
            None,
            environment(&[(environment::FRAME_ANCESTORS, "'self'")]),
        )
        .expect("named");
        assert_eq!(
            config.frame_ancestors().expect("parses"),
            vec!["'self'".to_owned()]
        );
    }

    #[test]
    fn a_frame_ancestor_that_is_not_an_origin_stops_the_start_naming_its_variable() {
        let message = Config::load(
            None,
            environment(&[(
                environment::FRAME_ANCESTORS,
                "https://console.example.com, https://*.example.com",
            )]),
        )
        .expect_err("refused")
        .to_string();
        assert!(message.contains(environment::FRAME_ANCESTORS), "{message}");
        assert!(message.contains("https://*.example.com"), "{message}");
    }

    #[test]
    fn a_single_organisation_reference_that_is_not_one_is_refused_naming_its_variable() {
        for refused in ["a\u{e9}b", &"x".repeat(200)] {
            let message = Config::load(
                None,
                environment(&[(environment::SINGLE_ORGANISATION, refused)]),
            )
            .expect_err("refused")
            .to_string();
            assert!(
                message.contains(environment::SINGLE_ORGANISATION),
                "{message}"
            );
        }
    }

    #[test]
    fn single_organisation_mode_refuses_what_needs_hostnames_naming_the_key() {
        let mode = (environment::SINGLE_ORGANISATION, "install-0042");
        // The positive control: the mode alone starts, and so does each refused setting without it.
        assert!(Config::load(None, environment(&[mode])).is_ok());
        let teams = [
            (environment::TEAMS_SBC_FQDN, "sbc.example.com"),
            (environment::TEAMS_CERTIFICATE_DIR, "/etc/siphon/teams"),
        ];
        assert!(Config::load(None, environment(&teams)).is_ok());
        let proxy = [(environment::PROXY_DIR, "/proxy")];
        assert!(Config::load(None, environment(&proxy)).is_ok());
        let storage = [(environment::CADDY_STORAGE, "postgresql")];
        assert!(Config::load(None, environment(&storage)).is_ok());
        let issuer = [(environment::CERTIFICATE_ISSUER, "internal")];
        assert!(Config::load(None, environment(&issuer)).is_ok());

        for (variable, settings) in [
            (environment::TEAMS_SBC_FQDN, &teams[..]),
            (environment::PROXY_DIR, &proxy[..]),
            (environment::CADDY_STORAGE, &storage[..]),
            (environment::CERTIFICATE_ISSUER, &issuer[..]),
        ] {
            let mut variables = settings.to_vec();
            variables.push(mode);
            let message = Config::load(None, environment(&variables))
                .expect_err(variable)
                .to_string();
            assert!(message.contains(variable), "{variable}: {message}");
            assert!(
                message.contains(environment::SINGLE_ORGANISATION),
                "{variable}: {message}"
            );
        }
    }

    #[test]
    fn single_organisation_mode_refuses_a_proxy_directory_from_the_file_naming_the_key() {
        let with_proxy: Config =
            from_yaml("single_organisation: install-0042\nproxy_dir: /proxy\n").expect("parses");
        let message = with_proxy.check().expect_err("refused").to_string();
        assert!(message.contains("proxy_dir"), "{message}");
        assert!(message.contains("single_organisation"), "{message}");
        // The positive control: the same file without the proxy directory is fine.
        let alone: Config = from_yaml("single_organisation: install-0042\n").expect("parses");
        assert!(alone.check().is_ok());
    }

    #[test]
    fn sign_in_by_a_trusted_proxy_needs_its_networks_its_secret_and_single_organisation_mode() {
        let mode = (environment::SINGLE_ORGANISATION, "install-0042");
        let sources = (environment::TRUSTED_PROXY_SOURCES, "198.51.100.0/24");
        let secret = (
            environment::TRUSTED_PROXY_SECRET_FILE,
            "/run/secrets/proxy-secret",
        );
        // The positive control: all three start, and off is the default.
        let on = Config::load(None, environment(&[mode, sources, secret])).expect("all three");
        assert_eq!(on.trusted_proxy_sources, ["198.51.100.0/24"]);
        let off = Config::load(None, environment(&[mode])).expect("off");
        assert!(off.trusted_proxy_sources.is_empty() && off.trusted_proxy_secret_file.is_none());
        assert!(off.trusted_proxy().expect("off").is_none());
        // Compose passes unset variables through blank, which is off too.
        let blank = Config::load(
            None,
            environment(&[
                mode,
                (environment::TRUSTED_PROXY_SOURCES, " "),
                (environment::TRUSTED_PROXY_SECRET_FILE, " "),
            ]),
        )
        .expect("blank");
        assert!(blank.trusted_proxy().expect("blank").is_none());

        for (variables, named) in [
            (&[mode, sources][..], environment::TRUSTED_PROXY_SECRET_FILE),
            (&[mode, secret][..], environment::TRUSTED_PROXY_SOURCES),
            (&[sources, secret][..], environment::SINGLE_ORGANISATION),
            (
                &[
                    mode,
                    secret,
                    (
                        environment::TRUSTED_PROXY_SOURCES,
                        "198.51.100.0/24, nonsense",
                    ),
                ][..],
                environment::TRUSTED_PROXY_SOURCES,
            ),
            (
                &[
                    mode,
                    secret,
                    (environment::TRUSTED_PROXY_SOURCES, "0.0.0.0/0"),
                ][..],
                environment::TRUSTED_PROXY_SOURCES,
            ),
        ] {
            let message = Config::load(None, environment(variables))
                .expect_err(named)
                .to_string();
            assert!(message.contains(named), "{named}: {message}");
        }
    }

    #[test]
    fn arnacon_is_off_unless_a_domain_is_named() {
        for variables in [
            &[][..],
            &[(environment::ARNACON_DOMAIN, "")][..],
            &[(environment::ARNACON_DOMAIN, "   ")][..],
        ] {
            let config = Config::load(None, environment(variables)).expect("defaults");
            assert!(!config.arnacon.is_enabled(), "{variables:?}");
            assert_eq!(config.arnacon.domain(), None, "{variables:?}");
        }
        let config = Config::load(
            None,
            environment(&[(environment::ARNACON_DOMAIN, " Apps.Example.COM ")]),
        )
        .expect("enabled");
        assert!(config.arnacon.is_enabled());
        assert_eq!(config.arnacon.domain().as_deref(), Some("apps.example.com"));
    }

    #[test]
    fn an_arnacon_domain_that_is_not_a_host_is_refused_naming_its_variable() {
        // The positive control: a host is accepted.
        assert!(
            Config::load(
                None,
                environment(&[(environment::ARNACON_DOMAIN, "apps.example.com")])
            )
            .is_ok()
        );
        for refused in ["apps example.com", "apps.example.com:5060", "*.example.com"] {
            let message =
                Config::load(None, environment(&[(environment::ARNACON_DOMAIN, refused)]))
                    .expect_err(refused)
                    .to_string();
            assert!(
                message.contains(environment::ARNACON_DOMAIN),
                "{refused}: {message}"
            );
        }
    }

    #[test]
    fn a_trusted_proxys_secret_is_read_from_its_file_and_a_short_one_is_refused() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-proxy-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("directory");
        let long = directory.join("long");
        std::fs::write(&long, format!("{}\n", "k".repeat(MIN_TRUSTED_PROXY_SECRET)))
            .expect("write");
        let short = directory.join("short");
        std::fs::write(&short, "k".repeat(MIN_TRUSTED_PROXY_SECRET - 1)).expect("write");
        let with = |path: &std::path::Path| {
            Config::load(
                None,
                environment(&[
                    (environment::SINGLE_ORGANISATION, "install-0042"),
                    (
                        environment::TRUSTED_PROXY_SOURCES,
                        "198.51.100.7/32,2001:db8::/48",
                    ),
                    (
                        environment::TRUSTED_PROXY_SECRET_FILE,
                        path.to_str().expect("utf-8"),
                    ),
                ]),
            )
            .expect("loads")
        };
        let (networks, secret) = with(&long).trusted_proxy().expect("read").expect("on");
        assert_eq!(networks.len(), 2);
        assert_eq!(secret, "k".repeat(MIN_TRUSTED_PROXY_SECRET));
        let message = with(&short).trusted_proxy().expect_err("short").to_string();
        assert!(
            message.contains(environment::TRUSTED_PROXY_SECRET_FILE),
            "{message}"
        );
        assert!(with(&directory.join("absent")).trusted_proxy().is_err());
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn single_organisation_mode_refuses_an_arnacon_domain_naming_the_key() {
        let domain = (environment::ARNACON_DOMAIN, "apps.example.com");
        let mode = (environment::SINGLE_ORGANISATION, "install-0042");
        assert!(Config::load(None, environment(&[domain])).is_ok());
        assert!(Config::load(None, environment(&[mode])).is_ok());
        let message = Config::load(None, environment(&[domain, mode]))
            .expect_err("refused")
            .to_string();
        assert!(message.contains(environment::ARNACON_DOMAIN), "{message}");
        assert!(
            message.contains(environment::SINGLE_ORGANISATION),
            "{message}"
        );
    }

    #[test]
    fn a_teams_setting_that_cannot_be_honoured_is_refused_naming_its_variable() {
        let enabled = [
            (environment::TEAMS_SBC_FQDN, "sbc.example.com"),
            (environment::TEAMS_CERTIFICATE_DIR, "/etc/siphon/teams"),
        ];
        // The positive control: these two alone are a working configuration.
        assert!(Config::load(None, environment(&enabled)).is_ok());

        // An FQDN without a certificate directory is a listener no handshake can complete on.
        let message = Config::load(
            None,
            environment(&[(environment::TEAMS_SBC_FQDN, "sbc.example.com")]),
        )
        .expect_err("no certificate")
        .to_string();
        assert!(
            message.contains(environment::TEAMS_CERTIFICATE_DIR),
            "{message}"
        );

        for (variable, value) in [
            (environment::TEAMS_SBC_FQDN, "192.0.2.10"),
            (environment::TEAMS_SBC_FQDN, "sbc"),
            (environment::TEAMS_SBC_FQDN, "sbc.example.com:5068"),
            (environment::TEAMS_SBC_FQDN, "*.example.com"),
            (environment::TEAMS_CERTIFICATE_DIR, "certificates/sbc"),
            (environment::TEAMS_PORT, "0"),
            (environment::TEAMS_PORT, "teams"),
            (environment::TEAMS_SIGNALLING_NETWORKS, "52.112.0.1/14"),
            (environment::TEAMS_SIGNALLING_NETWORKS, "0.0.0.0/0"),
            (environment::TEAMS_PROXIES, "sip.pstnhub.microsoft.com"),
            (environment::TEAMS_PROXIES, "sip pstnhub:5061"),
            (environment::TEAMS_SERVER_CA, "microsoft-roots.pem"),
        ] {
            let mut variables = enabled.to_vec();
            variables.retain(|(name, _)| *name != variable);
            variables.push((variable, value));
            let refused = Config::load(None, environment(&variables));
            let message = match refused {
                Ok(_) => panic!("{variable}={value} was accepted"),
                Err(error) => error.to_string(),
            };
            assert!(message.contains(variable), "{variable}={value}: {message}");
        }
    }

    #[test]
    fn whatsapp_is_off_unless_networks_are_named_and_then_defaults_to_metas_host() {
        // Blank, as an unset compose variable arrives, is unset.
        for variables in [
            vec![],
            vec![
                (environment::WHATSAPP_SIGNALLING_NETWORKS, ""),
                (environment::WHATSAPP_PROXY, ""),
            ],
            vec![(environment::WHATSAPP_SIGNALLING_NETWORKS, " , ")],
        ] {
            let config = Config::load(None, environment(&variables)).expect("loads");
            assert!(!config.whatsapp.is_enabled(), "{variables:?}");
            assert_eq!(config.whatsapp, WhatsAppConfig::default(), "{variables:?}");
        }
        let config = Config::load(None, environment(&whatsapp_enabled())).expect("loads");
        assert!(config.whatsapp.is_enabled());
        assert_eq!(config.whatsapp.proxy, "wa.meta.vc:5061");
        assert_eq!(
            config.whatsapp.proxy(),
            Some(TeamsProxy {
                host: "wa.meta.vc".to_owned(),
                port: 5061,
            })
        );
        assert_eq!(
            config
                .whatsapp
                .signalling_networks()
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>(),
            vec!["192.0.2.0/24", "2001:db8::/32"]
        );
    }

    fn whatsapp_enabled() -> Vec<(&'static str, &'static str)> {
        vec![
            (
                environment::WHATSAPP_SIGNALLING_NETWORKS,
                "192.0.2.0/24, 2001:db8::/32",
            ),
            (environment::PROXY_DIR, "/proxy"),
        ]
    }

    #[test]
    fn every_whatsapp_setting_comes_from_the_environment() {
        let mut variables = whatsapp_enabled();
        variables.push((environment::WHATSAPP_PROXY, "[::1]:15061"));
        let config = Config::load(None, environment(&variables)).expect("loads");
        assert_eq!(
            config.whatsapp.proxy(),
            Some(TeamsProxy {
                host: "[::1]".to_owned(),
                port: 15061,
            })
        );
        assert_eq!(config.whatsapp.signalling_networks.len(), 2);
    }

    #[test]
    fn a_whatsapp_setting_that_cannot_be_honoured_is_refused_naming_its_variable() {
        // The positive control: these alone are a working configuration.
        assert!(Config::load(None, environment(&whatsapp_enabled())).is_ok());

        for (variable, value) in [
            (environment::WHATSAPP_SIGNALLING_NETWORKS, "192.0.2.1/24"),
            (environment::WHATSAPP_SIGNALLING_NETWORKS, "0.0.0.0/0"),
            (environment::WHATSAPP_SIGNALLING_NETWORKS, "not-a-network"),
            (environment::WHATSAPP_PROXY, "wa.meta.vc"),
            (environment::WHATSAPP_PROXY, "wa meta:5061"),
            (environment::WHATSAPP_PROXY, "wa.meta.vc:0"),
        ] {
            let mut variables = whatsapp_enabled();
            variables.retain(|(name, _)| *name != variable);
            variables.push((variable, value));
            let message = match Config::load(None, environment(&variables)) {
                Ok(_) => panic!("{variable}={value} was accepted"),
                Err(error) => error.to_string(),
            };
            assert!(message.contains(variable), "{variable}={value}: {message}");
        }
    }

    #[test]
    fn whatsapp_needs_the_public_tls_listener_which_is_the_proxys() {
        let mut variables = whatsapp_enabled();
        variables.retain(|(name, _)| *name != environment::PROXY_DIR);
        let message = Config::load(None, environment(&variables))
            .expect_err("no proxy")
            .to_string();
        assert!(message.contains(environment::PROXY_DIR), "{message}");
        // The positive control: the proxy alone, with WhatsApp off, is as valid as ever.
        assert!(Config::load(None, environment(&[(environment::PROXY_DIR, "/proxy")])).is_ok());
    }

    #[test]
    fn whatsapp_is_refused_in_single_organisation_mode_naming_both_variables() {
        // Called directly: through `load` the proxy WhatsApp needs is refused in this mode first, so the
        // WhatsApp refusal itself is only reachable on a configuration built by hand.
        let mut config = Config::load(None, environment(&[])).expect("loads");
        config.single_organisation = Some("install-0042".to_owned());
        // The positive control: the mode without WhatsApp passes this check.
        assert!(config.check_single_organisation().is_ok());
        config.whatsapp.signalling_networks = vec!["192.0.2.0/24".to_owned()];
        let message = config
            .check_single_organisation()
            .expect_err("refused")
            .to_string();
        assert!(
            message.contains(environment::WHATSAPP_SIGNALLING_NETWORKS),
            "{message}"
        );
        assert!(
            message.contains(environment::SINGLE_ORGANISATION),
            "{message}"
        );
    }

    #[test]
    fn voice_bot_private_networks_are_none_unless_named_and_a_public_one_stops_the_load() {
        // Unset, and blank as an unset compose variable arrives: none, which is today's rule.
        for variables in [
            vec![],
            vec![(environment::VOICE_BOT_PRIVATE_NETWORKS, "")],
            vec![(environment::VOICE_BOT_PRIVATE_NETWORKS, " , ")],
        ] {
            let config = Config::load(None, environment(&variables)).expect("loads");
            assert!(
                config
                    .voice_bot_private_networks()
                    .expect("networks")
                    .is_empty()
            );
        }
        // Named: each one, read as the networks the check uses.
        let config = Config::load(
            None,
            environment(&[(
                environment::VOICE_BOT_PRIVATE_NETWORKS,
                "10.20.0.0/16, fd12:3456::/32",
            )]),
        )
        .expect("loads");
        assert_eq!(
            config
                .voice_bot_private_networks()
                .expect("networks")
                .to_string(),
            "10.20.0.0/16, fd12:3456::/32"
        );
        // A public range, the whole internet, link-local or a typo stops the load, naming the variable.
        for value in [
            "198.51.100.0/24",
            "10.0.0.0/8,203.0.113.0/24",
            "0.0.0.0/0",
            "::/0",
            "169.254.0.0/16",
            "10.0.0.0/33",
            "ten.zero",
        ] {
            let message = match Config::load(
                None,
                environment(&[(environment::VOICE_BOT_PRIVATE_NETWORKS, value)]),
            ) {
                Ok(_) => panic!("{value} was accepted"),
                Err(error) => error.to_string(),
            };
            assert!(
                message.contains(environment::VOICE_BOT_PRIVATE_NETWORKS),
                "{value}: {message}"
            );
        }
    }

    #[test]
    fn remote_announcements_reach_only_public_addresses_until_the_operator_says_otherwise() {
        let default = Config::load(None, environment(&[])).expect("config");
        assert!(!default.remote_announcements.allow_private_networks);
        assert_eq!(default.remote_announcements.trust_anchors_file, None);
        let policy = default.remote_announcements.destinations().expect("policy");
        assert!(!policy.admits("127.0.0.1".parse().expect("address")));
        assert!(policy.admits("203.0.113.9".parse().expect("address")));

        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-config-remote-announcements-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        let anchors =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/database-tls/ca-rsa.crt");
        std::fs::write(
            &path,
            format!(
                "remote_announcements:\n  allow_private_networks: true\n  trust_anchors_file: {}\n",
                anchors.display()
            ),
        )
        .expect("write");
        let configured = Config::load(Some(&path), environment(&[])).expect("load");
        assert!(configured.remote_announcements.allow_private_networks);
        assert_eq!(
            configured
                .remote_announcements
                .trust_anchors_file
                .as_deref(),
            Some(anchors.as_path())
        );
        let policy = configured
            .remote_announcements
            .destinations()
            .expect("policy");
        assert!(policy.admits("127.0.0.1".parse().expect("address")));

        // A key that is not one of the two is refused, as everywhere else in the file.
        std::fs::write(
            &path,
            "remote_announcements:\n  allow_private_network: true\n",
        )
        .expect("write");
        assert!(matches!(
            Config::load(Some(&path), environment(&[])),
            Err(ConfigError::Parse { .. })
        ));
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn the_security_settings_read_from_the_file_and_the_environment_wins() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-security-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        let default = Config::load(None, environment(&[])).expect("load");
        assert_eq!(default.security, SecurityConfig::default());
        std::fs::write(
            &path,
            "security:\n  account_lockout_failures: 5\n  session_idle_minutes: 20\n",
        )
        .expect("write");
        let from_file = Config::load(Some(&path), environment(&[])).expect("load");
        assert_eq!(from_file.security.account_lockout_failures, 5);
        assert_eq!(from_file.security.session_idle_minutes, 20);
        assert_eq!(from_file.security.account_lockout_minutes, 15);
        let overridden = Config::load(
            Some(&path),
            environment(&[(environment::ACCOUNT_LOCKOUT_FAILURES, "7")]),
        )
        .expect("load");
        assert_eq!(overridden.security.account_lockout_failures, 7);
        assert_eq!(overridden.security.session_idle_minutes, 20);
        // A misspelt key is refused, and a lockout of nothing stops the load.
        std::fs::write(&path, "security:\n  lockout_failures: 5\n").expect("write");
        assert!(Config::load(Some(&path), environment(&[])).is_err());
        let zero = Config::load(
            None,
            environment(&[(environment::ACCOUNT_LOCKOUT_MINUTES, "0")]),
        )
        .expect_err("zero");
        assert!(
            zero.to_string().contains("account_lockout_minutes"),
            "{zero}"
        );
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn the_second_factor_requirement_reads_from_the_file_and_the_environment_wins() {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-config-second-factor-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        // Nothing is required by default, with a fourteen day grace.
        let default = Config::load(None, environment(&[])).expect("load");
        assert_eq!(default.second_factor, SecondFactorConfig::default());
        assert!(!default.second_factor.require_operators);
        assert_eq!(default.second_factor.grace_days, 14);
        std::fs::write(
            &path,
            "second_factor:\n  require_operators: true\n  grace_days: 3\n",
        )
        .expect("write");
        let from_file = Config::load(Some(&path), environment(&[])).expect("load");
        assert!(from_file.second_factor.require_operators);
        assert!(!from_file.second_factor.require_organisations);
        assert_eq!(from_file.second_factor.grace_days, 3);
        let overridden = Config::load(
            Some(&path),
            environment(&[
                (environment::REQUIRE_SECOND_FACTOR_OPERATORS, "false"),
                (environment::REQUIRE_SECOND_FACTOR_ORGANISATIONS, "true"),
                (environment::SECOND_FACTOR_GRACE_DAYS, "0"),
            ]),
        )
        .expect("load");
        assert!(!overridden.second_factor.require_operators);
        assert!(overridden.second_factor.require_organisations);
        assert_eq!(overridden.second_factor.grace_days, 0);
        // A misspelt key is refused rather than ignored, and a grace past the limit stops the load.
        std::fs::write(&path, "second_factor:\n  require_operator: true\n").expect("write");
        assert!(Config::load(Some(&path), environment(&[])).is_err());
        let too_long = Config::load(
            None,
            environment(&[(environment::SECOND_FACTOR_GRACE_DAYS, "3651")]),
        )
        .expect_err("past the limit");
        assert!(too_long.to_string().contains("grace_days"), "{too_long}");
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn the_environment_wins_over_the_files_remote_announcement_policy_and_blank_is_unset() {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-config-remote-announcements-env-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        let anchors =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/database-tls/ca-rsa.crt");
        std::fs::write(
            &path,
            "remote_announcements:\n  allow_private_networks: false\n  trust_anchors_file: /from/the/file.pem\n",
        )
        .expect("write");
        let from_file = Config::load(Some(&path), environment(&[])).expect("load");
        assert!(!from_file.remote_announcements.allow_private_networks);
        let overridden = Config::load(
            Some(&path),
            environment(&[
                (
                    environment::REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS,
                    "true",
                ),
                (
                    environment::REMOTE_ANNOUNCEMENTS_TRUST_ANCHORS_FILE,
                    anchors.to_str().expect("a path"),
                ),
            ]),
        )
        .expect("load");
        assert!(overridden.remote_announcements.allow_private_networks);
        assert_eq!(
            overridden
                .remote_announcements
                .trust_anchors_file
                .as_deref(),
            Some(anchors.as_path())
        );
        // Blank, as a compose variable passed through empty arrives, leaves the file's values.
        let blank = Config::load(
            Some(&path),
            environment(&[
                (
                    environment::REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS,
                    " ",
                ),
                (environment::REMOTE_ANNOUNCEMENTS_TRUST_ANCHORS_FILE, ""),
            ]),
        )
        .expect("load");
        assert_eq!(blank.remote_announcements, from_file.remote_announcements);
        // Neither `yes` nor `1` is a boolean, as in the file, and the refusal names the variable.
        for value in ["yes", "1", "TRUE"] {
            let error = Config::load(
                Some(&path),
                environment(&[(
                    environment::REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS,
                    value,
                )]),
            )
            .expect_err(value);
            assert!(
                error
                    .to_string()
                    .contains(environment::REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS),
                "{value}: {error}"
            );
        }
        // The one-shot's helper reads the same variables over the defaults.
        let policy = RemoteAnnouncementsConfig::from_environment(environment(&[(
            environment::REMOTE_ANNOUNCEMENTS_ALLOW_PRIVATE_NETWORKS,
            "true",
        )]))
        .expect("from the environment")
        .destinations()
        .expect("policy");
        assert!(policy.admits("127.0.0.1".parse().expect("address")));
        let default = RemoteAnnouncementsConfig::from_environment(environment(&[]))
            .expect("defaults")
            .destinations()
            .expect("policy");
        assert!(!default.admits("127.0.0.1".parse().expect("address")));
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn an_unreadable_trust_anchors_file_stops_the_policy_and_names_the_file() {
        let missing = RemoteAnnouncementsConfig {
            allow_private_networks: false,
            trust_anchors_file: Some(PathBuf::from("/nonexistent/announcement-ca.pem")),
        };
        let error = missing.destinations().expect_err("a missing file");
        assert!(
            error
                .to_string()
                .contains("/nonexistent/announcement-ca.pem"),
            "{error}"
        );
        assert!(matches!(error, ConfigError::Invalid(_)));
    }

    #[test]
    fn identity_providers_reach_only_public_addresses_until_the_operator_says_otherwise() {
        let default = Config::load(None, environment(&[])).expect("config");
        assert!(!default.identity_providers.allow_private_networks);
        assert_eq!(default.identity_providers.trust_anchors_file, None);
        let policy = default.identity_providers.destinations().expect("policy");
        assert!(!policy.admits("127.0.0.1".parse().expect("address")));
        assert!(policy.admits("203.0.113.9".parse().expect("address")));

        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-config-identity-providers-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        let anchors =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/database-tls/ca-rsa.crt");
        std::fs::write(
            &path,
            format!(
                "identity_providers:\n  allow_private_networks: true\n  trust_anchors_file: {}\n",
                anchors.display()
            ),
        )
        .expect("write");
        let configured = Config::load(Some(&path), environment(&[])).expect("load");
        assert!(configured.identity_providers.allow_private_networks);
        // The announcements' own setting is a different one: allowing one does not allow the other.
        assert!(!configured.remote_announcements.allow_private_networks);
        let policy = configured
            .identity_providers
            .destinations()
            .expect("policy");
        assert!(policy.admits("127.0.0.1".parse().expect("address")));

        std::fs::write(
            &path,
            "identity_providers:\n  allow_private_network: true\n",
        )
        .expect("write");
        assert!(matches!(
            Config::load(Some(&path), environment(&[])),
            Err(ConfigError::Parse { .. })
        ));
        std::fs::remove_dir_all(&directory).expect("cleanup");

        let missing = IdentityProvidersConfig {
            allow_private_networks: false,
            trust_anchors_file: Some(PathBuf::from("/nonexistent/idp-ca.pem")),
        };
        let error = missing.destinations().expect_err("a missing file");
        assert!(
            error.to_string().contains("/nonexistent/idp-ca.pem"),
            "{error}"
        );
    }

    #[test]
    fn typos_and_bad_values_are_refused() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-config-typo-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        std::fs::write(&path, "listen_on: 0.0.0.0:9000\n").expect("write");
        assert!(matches!(
            Config::load(Some(&path), environment(&[])),
            Err(ConfigError::Parse { .. })
        ));
        std::fs::remove_dir_all(&directory).expect("cleanup");
        assert!(matches!(
            Config::load(None, environment(&[(environment::LISTEN, "everywhere")])),
            Err(ConfigError::Environment { .. })
        ));
        assert!(matches!(
            Config::load(
                None,
                environment(&[(environment::PUBLIC_URL, "pbx.example.com")])
            ),
            Err(ConfigError::Invalid(_))
        ));
    }

    #[test]
    fn a_retention_of_nothing_or_of_years_is_refused() {
        let retention = |days: &str| {
            Config::load(
                None,
                environment(&[(environment::CAPTURE_RETENTION_DAYS, days)]),
            )
        };
        assert_eq!(
            retention("7").expect("load").capture_retention_days,
            crate::capture::DEFAULT_RETENTION_DAYS,
            "seven days is the default and is of course allowed"
        );
        // A day of captured traffic is one partition, so the window has both ends.
        assert!(matches!(retention("0"), Err(ConfigError::Invalid(_))));
        assert!(
            retention(&crate::capture::MAX_RETENTION_DAYS.to_string()).is_ok(),
            "the longest window is itself allowed"
        );
        assert!(matches!(
            retention(&(crate::capture::MAX_RETENTION_DAYS + 1).to_string()),
            Err(ConfigError::Invalid(_))
        ));
        assert!(matches!(
            retention("a fortnight"),
            Err(ConfigError::Environment { .. })
        ));
    }

    #[test]
    fn the_first_wait_between_upload_attempts_is_a_minute_unless_set_and_never_zero_or_over_an_hour()
     {
        let first = |seconds: &str| {
            Config::load(
                None,
                environment(&[(environment::RECORDING_DELIVERY_FIRST_RETRY_SECONDS, seconds)]),
            )
        };
        assert_eq!(
            Config::load(None, environment(&[]))
                .expect("load")
                .recording_delivery_first_retry_seconds,
            60
        );
        assert_eq!(
            first("2")
                .expect("load")
                .recording_delivery_first_retry_seconds,
            2
        );
        assert!(matches!(first("0"), Err(ConfigError::Invalid(_))));
        assert!(matches!(first("3601"), Err(ConfigError::Invalid(_))));
        assert!(matches!(
            first("soon"),
            Err(ConfigError::Environment { .. })
        ));
        // Blank is unset, which is how the compose file passes it through when nobody set it.
        assert_eq!(
            first(" ")
                .expect("load")
                .recording_delivery_first_retry_seconds,
            60
        );
    }

    #[test]
    fn the_caps_on_calls_placed_through_the_api_are_read_from_the_environment_and_never_zero() {
        let caps = |concurrent: &str, per_minute: &str| {
            Config::load(
                None,
                environment(&[
                    (environment::ORIGINATE_CONCURRENT_CALLS, concurrent),
                    (environment::ORIGINATE_CALLS_PER_MINUTE, per_minute),
                ]),
            )
        };
        let defaults = Config::load(None, environment(&[])).expect("load");
        assert_eq!(
            (
                defaults.originate_concurrent_calls,
                defaults.originate_calls_per_minute
            ),
            (
                crate::originate::DEFAULT_CONCURRENT_CALLS,
                crate::originate::DEFAULT_CALLS_PER_MINUTE
            )
        );
        let raised = caps("50", "600").expect("load");
        assert_eq!(
            (
                raised.originate_concurrent_calls,
                raised.originate_calls_per_minute
            ),
            (50, 600)
        );
        assert!(matches!(caps("0", "20"), Err(ConfigError::Invalid(_))));
        assert!(matches!(caps("5", "0"), Err(ConfigError::Invalid(_))));
        assert!(matches!(
            caps("five", "20"),
            Err(ConfigError::Environment { .. })
        ));
    }

    /// The same both ends for recorded audio, which has its own window because it is kept for a different
    /// reason and costs far more per day. The two are asserted to be independent: setting one must not
    /// move the other, which is the mistake a single shared variable would make easy.
    #[test]
    fn a_recording_window_of_nothing_or_of_years_is_refused() {
        let retention = |days: &str| {
            Config::load(
                None,
                environment(&[(environment::RECORDING_RETENTION_DAYS, days)]),
            )
        };
        assert_eq!(
            retention("30").expect("load").recording_retention_days,
            crate::call_recordings::DEFAULT_RETENTION_DAYS,
            "thirty days is the default and is of course allowed"
        );
        assert!(matches!(retention("0"), Err(ConfigError::Invalid(_))));
        assert!(
            retention(&crate::call_recordings::MAX_RETENTION_DAYS.to_string()).is_ok(),
            "the longest window is itself allowed"
        );
        assert!(matches!(
            retention(&(crate::call_recordings::MAX_RETENTION_DAYS + 1).to_string()),
            Err(ConfigError::Invalid(_))
        ));
        assert!(matches!(
            retention("a fortnight"),
            Err(ConfigError::Environment { .. })
        ));
        // Independent of the capture window, which is the point of there being two.
        let only_recordings = retention("90").expect("load");
        assert_eq!(
            only_recordings.capture_retention_days,
            crate::capture::DEFAULT_RETENTION_DAYS
        );
        let only_captures = Config::load(
            None,
            environment(&[(environment::CAPTURE_RETENTION_DAYS, "14")]),
        )
        .expect("load");
        assert_eq!(only_captures.capture_retention_days, 14);
        assert_eq!(
            only_captures.recording_retention_days,
            crate::call_recordings::DEFAULT_RETENTION_DAYS
        );
    }

    #[test]
    fn the_operator_address_is_the_public_url_or_where_the_server_listens() {
        let everywhere = Config::load(None, environment(&[(environment::LISTEN, "0.0.0.0:8080")]))
            .expect("load");
        assert_eq!(
            everywhere.base_url(),
            "http://localhost:8080",
            "an address that listens everywhere is reached as localhost"
        );
        assert_eq!(
            everywhere
                .public_address()
                .expect("operator address")
                .host()
                .as_str(),
            "localhost"
        );
        let everywhere_v6 =
            Config::load(None, environment(&[(environment::LISTEN, "[::]:8080")])).expect("load");
        assert_eq!(everywhere_v6.base_url(), "http://localhost:8080");
        let specific = Config::load(
            None,
            environment(&[(environment::LISTEN, "192.0.2.10:8080")]),
        )
        .expect("load");
        assert_eq!(specific.base_url(), "http://192.0.2.10:8080");

        let public = Config::load(
            None,
            environment(&[(environment::PUBLIC_URL, "https://pbx.example.com/")]),
        )
        .expect("load");
        assert_eq!(
            public
                .public_address()
                .expect("operator address")
                .host()
                .as_str(),
            "pbx.example.com"
        );
        assert!(matches!(
            Config::load(
                None,
                environment(&[(environment::PUBLIC_URL, "https://pbx_example.com")])
            ),
            Err(ConfigError::Invalid(_))
        ));
    }

    const CONTROL_URL: &str = "ws://127.0.0.1:9092/control/ws";
    const TOKEN_FILE: &str = "/secrets/control_token";

    #[test]
    fn the_control_plane_is_off_until_a_url_is_given() {
        let config = Config::load(None, environment(&[])).expect("defaults");
        assert_eq!(config.control, None);
    }

    #[test]
    fn the_control_plane_comes_from_the_environment() {
        let config = Config::load(
            None,
            environment(&[
                (environment::CONTROL_URL, CONTROL_URL),
                (environment::CONTROL_TOKEN_FILE, TOKEN_FILE),
            ]),
        )
        .expect("load");
        assert_eq!(
            config.control,
            Some(ControlConfig {
                url: CONTROL_URL.to_owned(),
                app: "pbx".to_owned(),
                token_file: PathBuf::from(TOKEN_FILE),
            })
        );
        let named = Config::load(
            None,
            environment(&[
                (environment::CONTROL_URL, "wss://sip.example.com/control/ws"),
                (environment::CONTROL_APP, "office"),
                (environment::CONTROL_TOKEN_FILE, TOKEN_FILE),
            ]),
        )
        .expect("load");
        assert_eq!(
            named.control.map(|control| control.app),
            Some("office".to_owned())
        );
    }

    #[test]
    fn an_incomplete_or_malformed_control_plane_setting_is_refused() {
        let cases: [&[(&str, &str)]; 5] = [
            &[(environment::CONTROL_URL, CONTROL_URL)],
            &[(environment::CONTROL_TOKEN_FILE, TOKEN_FILE)],
            &[(environment::CONTROL_APP, "pbx")],
            &[
                (environment::CONTROL_URL, "http://127.0.0.1:9092/control/ws"),
                (environment::CONTROL_TOKEN_FILE, TOKEN_FILE),
            ],
            &[
                (environment::CONTROL_URL, CONTROL_URL),
                (environment::CONTROL_APP, " "),
                (environment::CONTROL_TOKEN_FILE, TOKEN_FILE),
            ],
        ];
        for pairs in cases {
            assert!(
                matches!(
                    Config::load(None, environment(pairs)),
                    Err(ConfigError::Invalid(_))
                ),
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn the_control_token_is_read_from_its_file_trimmed_and_never_empty() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-control-token-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("control_token");
        let control = ControlConfig {
            url: CONTROL_URL.to_owned(),
            app: "pbx".to_owned(),
            token_file: path.clone(),
        };
        std::fs::write(&path, "3f9a0c\n").expect("write");
        assert_eq!(control.token().expect("token"), "3f9a0c");
        std::fs::write(&path, " \n").expect("write");
        assert!(matches!(control.token(), Err(ConfigError::Invalid(_))));
        std::fs::remove_file(&path).expect("remove");
        assert!(matches!(control.token(), Err(ConfigError::Read { .. })));
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    /// A master key as its file holds it: 64 hexadecimal characters.
    const MASTER_KEY: &str = "3a5c7e9b1d2f4a6c8e0b2d4f6a8c0e1b3d5f7a9c2e4b6d8f0a1c3e5b7d9f2a4c";

    #[test]
    fn the_master_key_file_comes_from_the_file_and_the_environment_overrides_it() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-master-key-file-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("siphon-pbx.yaml");
        std::fs::write(&path, "master_key_file: /etc/siphon-pbx/master_key\n").expect("write");
        assert_eq!(
            Config::load(Some(&path), environment(&[]))
                .expect("load")
                .master_key_file,
            Some(PathBuf::from("/etc/siphon-pbx/master_key"))
        );
        assert_eq!(
            Config::load(
                Some(&path),
                environment(&[(environment::MASTER_KEY_FILE, "/secrets/master_key")])
            )
            .expect("load")
            .master_key_file,
            Some(PathBuf::from("/secrets/master_key"))
        );
        let unset = Config::load(None, environment(&[])).expect("defaults");
        assert_eq!(unset.master_key_file, None);
        assert!(matches!(unset.master_key(), Ok(None)));
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn the_geo_directory_comes_from_the_environment_and_blank_is_unset() {
        assert_eq!(
            Config::load(None, environment(&[(environment::GEOIP_DIR, "/geoip")]))
                .expect("load")
                .geoip_dir,
            Some(PathBuf::from("/geoip"))
        );
        for blank in ["", "  "] {
            assert_eq!(
                Config::load(None, environment(&[(environment::GEOIP_DIR, blank)]))
                    .expect("load")
                    .geoip_dir,
                None,
                "{blank:?}"
            );
        }
        assert_eq!(
            Config::load(None, environment(&[]))
                .expect("defaults")
                .geoip_dir,
            None
        );
    }

    #[test]
    fn the_proxy_directory_comes_from_the_environment_and_must_be_one_the_render_can_name() {
        assert_eq!(
            Config::load(None, environment(&[(environment::PROXY_DIR, "/proxy")]))
                .expect("load")
                .proxy_dir,
            Some(PathBuf::from("/proxy"))
        );
        assert_eq!(
            Config::load(None, environment(&[(environment::PROXY_DIR, " ")]))
                .expect("load")
                .proxy_dir,
            None
        );
        assert_eq!(
            Config::load(None, environment(&[]))
                .expect("defaults")
                .proxy_dir,
            None
        );
        for refused in ["proxy", "/proxy dir", "/proxy/../etc"] {
            assert!(
                Config::load(None, environment(&[(environment::PROXY_DIR, refused)])).is_err(),
                "{refused:?}"
            );
        }
    }

    #[test]
    fn the_proxy_keeps_its_certificates_on_its_own_volume_unless_told_postgresql() {
        use crate::caddy::CertificateStorage;
        let storage = |value: &str| {
            Config::load(None, environment(&[(environment::CADDY_STORAGE, value)]))
                .map(|config| config.caddy_storage)
        };
        assert_eq!(
            Config::load(None, environment(&[]))
                .expect("defaults")
                .caddy_storage,
            CertificateStorage::FileSystem
        );
        // What the tls layer passes when SIPHON_PBX_CADDY_STORAGE_DSN is unset: blank.
        assert_eq!(storage("").expect("blank"), CertificateStorage::FileSystem);
        assert_eq!(
            storage("postgresql").expect("postgresql"),
            CertificateStorage::Postgresql
        );
        // A connection string here is refused at start, without being written into the log.
        let refused = storage("postgres://caddy:not-a-real-password@db.example.com/caddy")
            .expect_err("a connection string is not a storage")
            .to_string();
        assert!(refused.contains(environment::CADDY_STORAGE), "{refused}");
        assert!(!refused.contains("not-a-real-password"), "{refused}");
    }

    #[test]
    fn the_proxy_issues_from_acme_unless_told_internal_as_caddy_reads_the_same_variable() {
        use crate::caddy::CertificateIssuer;
        let issuer = |value: &str| {
            Config::load(
                None,
                environment(&[(environment::CERTIFICATE_ISSUER, value)]),
            )
            .expect("a configuration")
            .certificate_issuer
        };
        assert_eq!(
            Config::load(None, environment(&[]))
                .expect("defaults")
                .certificate_issuer,
            CertificateIssuer::Acme
        );
        assert_eq!(issuer("internal"), CertificateIssuer::Internal);
        assert_eq!(issuer(" internal "), CertificateIssuer::Internal);
        for acme in ["", "acme", "acme https://acme.example.com/directory"] {
            assert_eq!(issuer(acme), CertificateIssuer::Acme, "{acme:?}");
        }
    }

    #[test]
    fn the_master_key_is_read_from_its_file_trimmed() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-master-key-read-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("master_key");
        let config = Config::load(
            None,
            environment(&[(
                environment::MASTER_KEY_FILE,
                path.to_str().expect("a UTF-8 path"),
            )]),
        )
        .expect("load");
        std::fs::write(&path, format!("{MASTER_KEY}\n")).expect("write");
        let key = config
            .master_key()
            .expect("a readable key")
            .expect("a configured key");
        assert_eq!(
            Some(key.id()),
            MasterKey::from_hex(MASTER_KEY).map(|key| key.id())
        );
        std::fs::remove_file(&path).expect("remove");
        assert!(matches!(config.master_key(), Err(ConfigError::Read { .. })));
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn a_malformed_master_key_is_refused_without_repeating_the_file() {
        let directory = std::env::temp_dir().join(format!(
            "siphon-pbx-master-key-malformed-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&directory).expect("temp dir");
        let path = directory.join("master_key");
        let config = Config::load(
            None,
            environment(&[(
                environment::MASTER_KEY_FILE,
                path.to_str().expect("a UTF-8 path"),
            )]),
        )
        .expect("load");
        let with_a_letter_replaced = format!("{}g{}", &MASTER_KEY[..40], &MASTER_KEY[41..]);
        for contents in [
            String::new(),
            " \n".to_owned(),
            MASTER_KEY[..63].to_owned(),
            format!("{MASTER_KEY}0"),
            format!("{} {}", &MASTER_KEY[..32], &MASTER_KEY[32..]),
            with_a_letter_replaced,
            "correct horse battery staple, not a key at all".to_owned(),
        ] {
            std::fs::write(&path, &contents).expect("write");
            let error = config.master_key().expect_err("a malformed key");
            assert!(matches!(error, ConfigError::Invalid(_)), "{error:?}");
            let message = error.to_string();
            let debug = format!("{error:?}");
            assert!(
                message.contains(&path.display().to_string()),
                "the error does not name the file: {message}"
            );
            let contents = contents.trim();
            for window in contents.as_bytes().windows(12) {
                let window = String::from_utf8_lossy(window);
                assert!(!message.contains(&*window), "{message} repeats {window}");
                assert!(!debug.contains(&*window), "{debug} repeats {window}");
            }
        }
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }
}
