//! `siphon-pbx init-telephony <secrets dir> <config dir>`: write siphon-sip's configuration for the
//! telephony compose stack (`deploy/docker-compose.telephony.yml`).
//!
//! siphon-sip, siphon-rtp and siphon-pbx share one network namespace there, held by a pause
//! container, and reach each other on loopback. That is forced rather than chosen: siphon-sip reads the media engine's
//! address and the HEP endpoint as an IP and a port only, siphon-rtp reads its HEP collector the same
//! way, and no real address may be written into a committed file. The addresses below are that
//! topology; the compose file sets the matching ones on the other side (the control URL, the engine's
//! listeners), and `deploy/e2e/telephony.sh` checks that the two agree.
//!
//! siphon-sip takes secrets only literally or from its environment, so the control token and the
//! engine secret are written into the file itself. It is created readable by its owner alone, on a
//! volume only siphon-sip mounts. The file is replaced when what it would say has changed, and left
//! untouched otherwise.
//!
//! One setting is not a constant and not an operator's to know: which networks the TLS proxy reaches
//! siphon-sip from, which is what siphon-sip exempts from its abuse controls (every phone's SIP arrives
//! through that one address). In the compose stack it is the project's own bridge network, whose subnet
//! Docker picks, so this reads it off the container's own routing table rather than asking for it.
//! `SIPHON_PBX_SIP_TLS_PROXY_CIDR` overrides it where the shape is known instead — on the host network
//! namespace the proxy reaches siphon-sip over loopback, and an operator who has pinned the proxy's
//! address can name that one host.
//!
//! One more is an operator's alone: the APIBAN key, read from `SIPHON_PBX_APIBAN_KEY`. It is optional and
//! most deployments have none, so unset renders no `security.apiban` block and leaves the abuse controls
//! as they are. See [`apiban_api_key`].
//!
//! Another is the operator's choice to have siphon-sip drop the sources it bans in the kernel too, read
//! from `SIPHON_PBX_SIP_KERNEL_FIREWALL`. Off is the default and renders no `security.firewall` block; any
//! value but `on` or `off` stops the start. See [`kernel_firewall`].
//!
//! And one is the deployment's brand: what siphon-sip calls itself in its `Server` and `User-Agent`
//! headers, read from the database like the trunk networks. siphon-sip reads it at start only, so a brand
//! saved in the console reaches the wire on the next render and restart, which every deploy is. See
//! [`sip_product`].

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;

use siphon_pbx_core::arnacon_config::ArnaconConfig;
use siphon_pbx_core::branding::{DEFAULT_SIP_PRODUCT, check_sip_product};
use siphon_pbx_core::config::{DEFAULT_CONTROL_APP, RedisConfig, TeamsConfig, WhatsAppConfig};
use siphon_pbx_core::instances::NodeId;
use siphon_pbx_core::logging::{LOG_FORMAT_VARIABLE, LogFormat};
use siphon_pbx_core::siphon_sip::{
    ArnaconListener, CdrCollector, CdrSettings, DIGEST_ALGORITHMS_VARIABLE, InboundCeiling,
    REDIS_CA_FILE_PREFIX, RegistrarStore, TEAMS_CERTIFICATE_FILE, TEAMS_PRIVATE_KEY_FILE, TeamsSbc,
    Telephony, WhatsAppGateway, parse_digest_algorithms, redis_ca_file_name, render,
};

/// Where siphon-sip takes SIP, and serves the metrics the stack's Prometheus scrapes: every interface of
/// the namespace it runs in.
const SIP_BIND: &str = "0.0.0.0";
/// What names one interface instead of every one, for a deployment that cannot have every one.
///
/// On the shared namespace of the compose stack there is nothing else in it to collide with, so the
/// default is right and this stays unset. On the host's own network namespace there is: that namespace is
/// the machine, and a second stack on it takes the same real ports as the first. Naming an address is
/// what lets two of them run at once — `127.0.0.0/8` is entirely local, so a run gets an address out of
/// it of its own, and `deploy/e2e/telephony.sh` derives every bind of a host-namespace run from one.
///
/// It also covers the metrics listener, because that is where that listener already binds. Whether the
/// scrape face belongs with the internal address instead is a fair question and not this variable's to
/// settle: Prometheus reaches it from inside the namespace, so `0.0.0.0` is wider than it needs to be.
/// Changing that default is a behaviour change on a running deployment, so it is left exactly as it was.
const SIP_BIND_VARIABLE: &str = "SIPHON_PBX_SIP_BIND";
/// The address the containers of one namespace reach each other at: siphon-sip's control plane and its
/// admin API bind it, and siphon-sip reaches siphon-rtp's control listener, siphon-pbx's HEP collector
/// and siphon-pbx's internal routes there. Loopback, because the three share a network namespace and
/// siphon-pbx is the only client of any of them.
const TELEPHONY_ADDRESS: &str = "127.0.0.1";
/// What moves it, for the reason [`SIP_BIND_VARIABLE`] gives: on the host's own namespace loopback is the
/// machine's loopback, which a second stack is on too.
const TELEPHONY_ADDRESS_VARIABLE: &str = "SIPHON_PBX_TELEPHONY_ADDRESS";

/// siphon-sip's SIP port, on [`SIP_BIND`], over UDP and TCP.
const SIP_PORT: u16 = 5060;
/// siphon-sip's Prometheus port, for the stack's Prometheus (the compose file publishes it nowhere).
const METRICS_PORT: u16 = 8888;
/// siphon-sip's control plane: siphon-pbx is its one client.
const CONTROL_PORT: u16 = 9092;
/// siphon-rtp's control listener.
const ENGINE_PORT: u16 = 8081;
/// siphon-pbx's HEP collector.
const HEP_PORT: u16 = 9060;
/// siphon-sip's admin HTTP API, on [`TELEPHONY_ADDRESS`] like the control plane above and for the same
/// reason: siphon-pbx is its one client and the two share a network namespace. It is what the operator
/// console's System view reads siphon-sip's own state through, and it carries a bearer token, so it is
/// bound where only the containers of that namespace can reach it and published nowhere.
///
/// The port is free of every other listener in the shared namespace: SIP 5060, the TLS hop 5061,
/// siphon-pbx 8080, the engine's control 8081, the register script's route 8090, siphon-sip's metrics
/// 8888, HEP 9060, the engine's metrics 9091, siphon-sip's control 9092, siphon-pbx's metrics 9109, and
/// the media window from 30000 up. siphon-sip's own documentation suggests 9091 for this, which is the
/// engine's metrics port here, so it is deliberately not that.
const ADMIN_PORT: u16 = 9093;
/// siphon-pbx's internal listener (`SIPHON_PBX_METRICS_LISTEN`), which siphon-sip polls the carriers and the
/// registering trunks from and its script asks its questions of. Not the main listener on 8080: that one is
/// forwarded by the TLS proxy and published on the host, and siphon-pbx no longer serves `/internal` there.
const INTERNAL_PORT: u16 = 9109;
/// Where siphon-sip takes the proxy's re-encrypted SIP/TLS when nothing says otherwise: every
/// interface of the compose network, on the same port a phone dials, which is how the proxy reaches it
/// from its own container.
///
/// Sharing the phone's port is deliberate here and is why it stays. siphon-sip writes the port it
/// **bound** into the Contact and Record-Route it hands a phone unless the listener's `advertise` names
/// another, so a hop on a port of its own, advertising none, tells a phone to send in-dialog requests
/// somewhere the proxy does not listen. On the compose network the proxy and this hop are in different
/// namespaces, so the same number is free on both and the phone is told a port that is actually served.
/// A stack on the host's own namespace has no such luxury — there the proxy holds that port — so it
/// overrides the variable below, and accepts that a phone can only reach this hop by reusing the
/// connection its ring arrived on. siphon-sip 1.15.0 takes a port in `advertise` (upstream P23), which is
/// what would let that compromise go; this hop does not render one yet.
const TLS_LISTEN: &str = "0.0.0.0:5061";
/// What overrides it.
const TLS_LISTEN_VARIABLE: &str = "SIPHON_PBX_SIP_TLS_LISTEN";
/// Where siphon-sip serves SIP over WebSocket to the proxy, which carries a browser's `wss://` on 443 to
/// it. Every interface of the compose network, where the proxy reaches it across the bridge and nothing
/// publishes it. Unlike the TLS hop it has a port of its own on both shapes: the proxy listens on none of
/// it, so the host's own namespace has no clash to avoid, and only the bind address moves there.
const WS_LISTEN: &str = "0.0.0.0:5080";
/// What overrides it. The proxy's `SIPHON_PBX_SIP_WS_UPSTREAM_PORT` moves with it.
const WS_LISTEN_VARIABLE: &str = "SIPHON_PBX_SIP_WS_LISTEN";
/// What sets the longest registration interval siphon-sip grants a phone, in seconds. Unset or blank is
/// `DEFAULT_MAX_EXPIRES_SECS`: short enough that a phone siphon-sip lost comes back within minutes.
const REGISTRATION_MAX_EXPIRES_VARIABLE: &str = "SIPHON_PBX_REGISTRATION_MAX_EXPIRES";
/// What sets the deployment-wide ceiling on calls up at once through siphon-sip. Unset or blank is none.
/// See `siphon_pbx_core::siphon_sip::InboundCeiling`.
const INBOUND_MAX_CONCURRENT_CALLS_VARIABLE: &str = "SIPHON_PBX_INBOUND_MAX_CONCURRENT_CALLS";
/// What sets the deployment-wide ceiling on new calls in per second. Unset or blank is none.
const INBOUND_MAX_CALLS_PER_SECOND_VARIABLE: &str = "SIPHON_PBX_INBOUND_MAX_CALLS_PER_SECOND";
/// Where the compose file mounts the minimal REGISTER script, which also hands every INVITE over and challenges one
/// on a connection no phone registered on.
const SCRIPT_PATH: &str = "/etc/siphon/scripts/pbx_register.py";
/// The login role siphon-sip's credential backend connects as: a member of `siphon_sip_auth`, which can
/// read only the `siphon_pbx.sip_credentials` view. Its password is generated into the `sip_auth_password` secret.
const CREDENTIALS_ROLE: &str = siphon_pbx_core::database_roles::Roles::SHIPPED.login;
/// Where siphon-sip reaches Postgres: the compose service, on the shared default network.
const CREDENTIALS_DATABASE: &str = "postgres:5432/siphon_pbx";
/// What overrides it, as `host:port/database`: a node can point its siphon-sip at a read replica, or at a
/// database server that is not the compose service, without anything else in the URL changing.
const CREDENTIALS_DATABASE_VARIABLE: &str = "SIPHON_PBX_SIP_CREDENTIALS_DATABASE";
/// The route siphon-sip polls for the carriers a call may go out through.
const GATEWAY_PATH: &str = "/internal/gateways";
/// Where siphon-sip's Arnacon app listener binds: every interface of the compose network, where the TLS
/// proxy carries the app's HTTPS to it across the bridge and nothing publishes it. The proxy's upstream
/// (`siphon_pbx_core::caddy::ARNACON_UPSTREAM_PORT`) is this port.
const ARNACON_LISTEN: &str = "0.0.0.0:9443";
/// What overrides it: the host's own namespace moves the bind address, as it does the WebSocket hop's.
const ARNACON_LISTEN_VARIABLE: &str = "SIPHON_PBX_ARNACON_LISTEN";
/// siphon-pbx's routes the listener asks, under the internal URL.
const ARNACON_AUTH_PATH: &str = "/internal/arnacon/auth";
const ARNACON_WAKE_PATH: &str = "/internal/arnacon/wake";
/// The shared token those routes take, where siphon-sip's own container mounts the secrets volume.
const SIPHON_SIP_REGISTRATION_TOKEN_FILE: &str = "/secrets/registration_token";
/// The route siphon-sip polls for the trunks it registers to.
const REGISTRANT_PATH: &str = "/internal/registrants";

/// Where `node`'s siphon-sip polls for the trunks it registers to, on the siphon-pbx at `internal_url`.
///
/// It names the node, so a siphon-sip that reached another node's siphon-pbx is refused there rather than
/// served that node's trunks (`internal::registrants` in the API). **Except the default node**, whose URL
/// names none: a single-node deployment renders exactly the file it always did, so the upgrade does not
/// restart its siphon-sip, which would drop every phone's binding until the phone registers again.
fn registrant_url(internal_url: &str, node: &NodeId) -> String {
    if node.as_str() == NodeId::DEFAULT {
        format!("{internal_url}{REGISTRANT_PATH}")
    } else {
        format!("{internal_url}{REGISTRANT_PATH}?node={node}")
    }
}
/// The route siphon-sip reads one trunk from by its address-of-record. It is under [`REGISTRANT_PATH`].
const REGISTRANT_LOOKUP_PATH: &str = "/internal/registrants/lookup";

/// The template siphon-sip's `registrant.http.lookup_url` takes, on the siphon-pbx at `internal_url`:
/// `{aor}` is left for siphon-sip to replace with the address-of-record, percent-encoded as a query
/// component. It never carries `?node=`: the lookup answers for every trunk whatever node lists it.
fn registrant_lookup_url(internal_url: &str) -> String {
    format!("{internal_url}{REGISTRANT_LOOKUP_PATH}?aor={{aor}}")
}

/// Where an operator (or a compose layer that knows the shape) names the TLS proxy's own address, as
/// comma-separated single-host CIDRs (`/32`, `/128`). Never a subnet: see [`sip_tls_proxy_cidrs`].
const PROXY_CIDR_VARIABLE: &str = "SIPHON_PBX_SIP_TLS_PROXY_CIDR";
/// The name the TLS proxy is reached at on the stack's network (the compose service name), which is
/// resolved to the proxy's own address. Set by the TLS layer; unset means this deployment has no proxy.
const PROXY_HOST_VARIABLE: &str = "SIPHON_PBX_SIP_TLS_PROXY_HOST";
/// The TLS layer's proxy service, which names the proxy when the layer is in the stack and no name is given.
const TLS_LAYER_PROXY_SERVICE: &str = "caddy";
/// How many seconds the proxy's name is waited for. Nothing orders this one-shot after the proxy (the proxy
/// cannot wait on the stack this renders), so on a first `compose up` the two start side by side.
const PROXY_RESOLVE_ATTEMPTS: u32 = 120;
/// The routing table this reads the container's own networks from. Linux only, which the container is.
const ROUTE_TABLE: &str = "/proc/net/route";
/// Where an operator puts the APIBAN key, when the deployment has one. See [`apiban_api_key`].
const APIBAN_KEY_VARIABLE: &str = "SIPHON_PBX_APIBAN_KEY";
/// Where an operator opts in to the kernel firewall. See [`kernel_firewall`].
const KERNEL_FIREWALL_VARIABLE: &str = "SIPHON_PBX_SIP_KERNEL_FIREWALL";

/// The directory siphon-sip writes call detail records in, as siphon-sip sees it. The compose layer
/// `docker-compose.cdr.yml` mounts the host's directory at this same path, so the path given is the path
/// written. Unset, the deployment keeps no records and no `cdr` block is rendered.
const CDR_DIRECTORY_VARIABLE: &str = "SIPHON_PBX_CDR_DIR";
/// The size at which siphon-sip rotates the record file, in MB. Unset is siphon-sip's own default.
const CDR_ROTATE_VARIABLE: &str = "SIPHON_PBX_CDR_ROTATE_SIZE_MB";
/// A collector the records are also POSTed to.
const CDR_HTTP_URL_VARIABLE: &str = "SIPHON_PBX_CDR_HTTP_URL";
/// The file holding the collector's bearer token.
const CDR_HTTP_TOKEN_FILE_VARIABLE: &str = "SIPHON_PBX_CDR_HTTP_TOKEN_FILE";
/// siphon-sip's own default for `cdr.backends[].rotate_size_mb` (v1.17.0, `default_cdr_rotate_size`).
const CDR_DEFAULT_ROTATE_SIZE_MB: u64 = 100;

/// What this deployment ships to a log collector: how siphon-sip writes its log, and whether and where it
/// writes call detail records. Both are deployment-wide and neither is an organisation's to set.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LogShipping {
    /// `SIPHON_PBX_LOG_FORMAT`, the same variable siphon-pbx's own log follows.
    pub log_format: LogFormat,
    /// Call detail records, when [`CDR_DIRECTORY_VARIABLE`] names a directory.
    pub cdr: Option<CdrSettings>,
}

impl LogShipping {
    /// From the process environment, reading the collector's token file from disk.
    pub fn from_environment() -> Result<Self, String> {
        Self::read(
            |name| std::env::var(name).ok(),
            |path| std::fs::read_to_string(path).map_err(|error| error.to_string()),
        )
    }

    /// From `variable` and `read_file`, which are the environment and the disk in a run and a fixture in
    /// a test.
    ///
    /// **A setting that cannot take effect is refused, not skipped.** A collector URL or token file with
    /// no directory would otherwise be accepted and do nothing: the records go nowhere and nothing says
    /// so. A bad rotation size, an unreadable or empty token file and a value that is no log format stop
    /// the render for the same reason.
    pub fn read(
        variable: impl Fn(&str) -> Option<String>,
        read_file: impl Fn(&str) -> Result<String, String>,
    ) -> Result<Self, String> {
        let set = |name: &str| {
            variable(name)
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty())
        };
        let log_format = LogFormat::parse(variable(LOG_FORMAT_VARIABLE).as_deref())
            .map_err(|error| error.to_string())?;
        let Some(directory) = set(CDR_DIRECTORY_VARIABLE) else {
            for name in [
                CDR_ROTATE_VARIABLE,
                CDR_HTTP_URL_VARIABLE,
                CDR_HTTP_TOKEN_FILE_VARIABLE,
            ] {
                if set(name).is_some() {
                    return Err(format!(
                        "{name} is set but {CDR_DIRECTORY_VARIABLE} is not, so no call detail records are kept and it would do nothing; set the directory or unset {name}"
                    ));
                }
            }
            return Ok(Self {
                log_format,
                cdr: None,
            });
        };
        let rotate_size_mb = match set(CDR_ROTATE_VARIABLE) {
            None => CDR_DEFAULT_ROTATE_SIZE_MB,
            Some(value) => value.parse::<u64>().map_err(|_| {
                format!(
                    "{CDR_ROTATE_VARIABLE} is \"{value}\", which is not a whole number of megabytes (0 turns rotation off)"
                )
            })?,
        };
        let http = match (
            set(CDR_HTTP_URL_VARIABLE),
            set(CDR_HTTP_TOKEN_FILE_VARIABLE),
        ) {
            (None, None) => None,
            (None, Some(_)) => {
                return Err(format!(
                    "{CDR_HTTP_TOKEN_FILE_VARIABLE} is set but {CDR_HTTP_URL_VARIABLE} is not, so there is no collector to present the token to"
                ));
            }
            (Some(url), token_file) => {
                let auth_header = match token_file {
                    None => None,
                    Some(path) => {
                        let token = read_file(&path)
                            .map_err(|error| format!("cannot read {path}: {error}"))?;
                        let token = token.trim();
                        if token.is_empty() {
                            return Err(format!("{path} is empty"));
                        }
                        Some(format!("Bearer {token}"))
                    }
                };
                Some(CdrCollector { url, auth_header })
            }
        };
        Ok(Self {
            log_format,
            cdr: Some(CdrSettings {
                directory,
                rotate_size_mb,
                http,
            }),
        })
    }
}

/// The file siphon-sip is started with, inside the configuration directory.
pub const CONFIG_FILE: &str = "siphon.yaml";
/// Where the compose file mounts the configuration directory in the siphon-sip container: the path a
/// file written beside [`CONFIG_FILE`] has for siphon-sip.
const SIPHON_SIP_CONFIG_DIRECTORY: &str = "/etc/siphon/pbx";
/// What every PEM certificate starts with.
const PEM_CERTIFICATE: &[u8] = b"-----BEGIN CERTIFICATE-----";

/// The registrar store `redis` names, its passwords read from their files and its CA copied into
/// `config_directory` under a name of its content (`siphon_sip::redis_ca_file_name`); `None` when no URL is
/// set, which keeps the registrar in siphon-sip's memory.
///
/// Not best-effort, unlike the trunk networks: a store that is named and cannot be rendered is a
/// deployment that asked for durable registrations, and quietly rendering the in-memory store instead
/// would lose every binding at the next restart while the configuration said otherwise.
fn registrar_store(
    redis: &RedisConfig,
    config_directory: &Path,
) -> Result<Option<RegistrarStore>, String> {
    let Some(url) = &redis.url else {
        return Ok(None);
    };
    // Both read before anything is written, so a missing one leaves the directory as it was.
    let password = redis.password().map_err(|error| error.to_string())?;
    let sentinel_password = redis
        .sentinel_password()
        .map_err(|error| error.to_string())?;
    let ca_file = match &redis.ca_file {
        None => None,
        Some(path) => {
            let pem = std::fs::read(path).map_err(|error| {
                format!("cannot read the Redis CA file {}: {error}", path.display())
            })?;
            if !pem
                .windows(PEM_CERTIFICATE.len())
                .any(|window| window == PEM_CERTIFICATE)
            {
                return Err(format!(
                    "{} holds no PEM certificate, so siphon-sip could not verify the Redis server",
                    path.display()
                ));
            }
            let name = redis_ca_file_name(&pem);
            // Readable by all: a CA certificate is public, and siphon-sip may not run as this user.
            write_if_changed(&config_directory.join(&name), &pem, 0o644)?;
            Some(format!("{SIPHON_SIP_CONFIG_DIRECTORY}/{name}"))
        }
    };
    Ok(Some(RegistrarStore {
        url: url.clone(),
        password,
        sentinel_password,
        ca_file,
    }))
}

/// Remove every CA copy in `config_directory` but the one `store` names: one a rotated CA replaced, or one
/// a store no longer configured left behind. Run after the file naming the new one is in place, so a
/// siphon-sip that starts in between never finds its CA gone.
fn remove_stale_ca_files(
    config_directory: &Path,
    store: Option<&RegistrarStore>,
) -> Result<(), String> {
    let keep = store
        .and_then(|store| store.ca_file.as_deref())
        .and_then(|path| path.rsplit('/').next());
    let entries = std::fs::read_dir(config_directory)
        .map_err(|error| format!("cannot list {}: {error}", config_directory.display()))?;
    for entry in entries {
        let entry = entry
            .map_err(|error| format!("cannot list {}: {error}", config_directory.display()))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(REDIS_CA_FILE_PREFIX) && Some(name) != keep {
            std::fs::remove_file(entry.path())
                .map_err(|error| format!("cannot remove {}: {error}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Write `contents` to `path` with `mode`, unless it already holds exactly that: beside it first and renamed
/// over it, so a reader (siphon-sip starting) never sees half a file.
fn write_if_changed(path: &Path, contents: &[u8], mode: u32) -> Result<Written, String> {
    let written = match std::fs::read(path) {
        Ok(existing) if existing == contents => return Ok(Written::Unchanged),
        Ok(_) => Written::Replaced,
        Err(error) if error.kind() == ErrorKind::NotFound => Written::Created,
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("cannot create {}: {error}", parent.display()))?;
    }
    let mut partial = path.as_os_str().to_owned();
    partial.push(".partial");
    let partial = std::path::PathBuf::from(partial);
    match std::fs::remove_file(&partial) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(format!("cannot remove {}: {error}", partial.display())),
    }
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    let _ = mode;
    let mut file = options
        .open(&partial)
        .map_err(|error| format!("cannot create {}: {error}", partial.display()))?;
    file.write_all(contents)
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("cannot write {}: {error}", partial.display()))?;
    std::fs::rename(&partial, path)
        .map_err(|error| format!("cannot move {} into place: {error}", path.display()))?;
    Ok(written)
}

/// What became of siphon-sip's configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Created,
    /// A running siphon-sip keeps what it read at start until it is restarted.
    Replaced,
    Unchanged,
}

/// Write siphon-sip's configuration into `config_directory`, taking the secrets from `secrets`.
/// `namespace` is where its listeners bind and what they reach (see [`Namespace`]). `advertised_address`
/// is the address phones and trunks reach this machine at, and `sip_tls_proxy_cidrs` the networks the TLS
/// proxy opens the re-encrypted SIP hop from (see [`sip_tls_proxy_cidrs`]). `trunk_networks` are the
/// networks the configured trunks are reached at or send from, which the abuse controls exempt because a
/// carrier cannot clear its own ban score. `apiban_api_key` is the community blocklist's key if the
/// deployment has one (see [`apiban_api_key`]); `None` renders no such block. `kernel_firewall` is whether
/// siphon-sip also drops what it bans in the kernel (see [`kernel_firewall`]). `stored_sip_product` is the
/// brand's SIP product as the database holds it, `None` when it could not be read (see [`sip_product`]).
/// `isc_application_server` is whether an S-CSCF hands this PBX calls on ISC, which keeps the IMS headers
/// on the responses relayed back to it (`Telephony::isc_application_server`). `node_id` is the siphon-pbx
/// node this siphon-sip belongs to, which it claims to the media engine (`Telephony::node_id`). `teams` is
/// the deployment as a Microsoft Teams Direct Routing SBC, which renders nothing unless it names an SBC
/// FQDN (see [`teams_sbc`]). `cluster_address` is where the other siphon-pbx nodes reach this one, when more
/// than one runs; it adds a SIP listener there unless SIP already binds it (see [`cluster_listen`]).
/// `redis` names the Redis or Valkey siphon-sip keeps its registrar in, when not in memory (see
/// [`registrar_store`]). `log_shipping` is how siphon-sip writes its log and whether it keeps call detail
/// records (see [`LogShipping`]). `arnacon` is the deployment as an Arnacon endpoint, which renders nothing
/// unless it names a domain (see [`arnacon_listener`]).
#[allow(clippy::too_many_arguments)]
pub fn init(
    secrets: &Path,
    config_directory: &Path,
    namespace: &Namespace,
    advertised_address: &str,
    sip_tls_proxy_cidrs: Vec<String>,
    trunk_networks: Vec<String>,
    apiban_api_key: Option<String>,
    kernel_firewall: bool,
    stored_sip_product: Option<String>,
    isc_application_server: bool,
    node_id: &NodeId,
    teams: &TeamsConfig,
    whatsapp: &WhatsAppConfig,
    arnacon: &ArnaconConfig,
    cluster_address: Option<IpAddr>,
    redis: &RedisConfig,
    log_shipping: &LogShipping,
) -> Result<Written, String> {
    // Best effort: an installation without the token serves no carriers and registers to no trunk.
    let internal_token = secret(secrets, "registration_token").ok();
    let arnacon = arnacon_listener(
        namespace,
        arnacon,
        internal_token.is_some(),
        std::env::var(ARNACON_LISTEN_VARIABLE).ok(),
    )?;
    let advertised_address = advertised_address.trim();
    if advertised_address.is_empty()
        || advertised_address
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
    {
        return Err(
            "set SIPHON_PBX_SIP_ADDRESS to the address phones and trunks reach this machine at"
                .to_owned(),
        );
    }
    // The password is generated by init-secrets and set on the siphon_sip role by siphon-pbx at start.
    let credentials_url = format!(
        "postgresql://{CREDENTIALS_ROLE}:{}@{}",
        secret(secrets, "sip_auth_password")?,
        credentials_database(std::env::var(CREDENTIALS_DATABASE_VARIABLE).ok())?
    );
    let telephony = Telephony {
        advertised_address: advertised_address.to_owned(),
        // domain.local bootstraps with the advertised address; the REGISTER script authenticates each
        // organisation's phones against their own SIP domain as realm, whatever host they reach.
        local_domains: vec![advertised_address.to_owned()],
        sip_listen: namespace.sip_listen.clone(),
        script_path: SCRIPT_PATH.to_owned(),
        credentials_url,
        control_listen: namespace.control_listen.clone(),
        control_app: DEFAULT_CONTROL_APP.to_owned(),
        control_token: secret(secrets, "control_token")?,
        engine_address: namespace.engine_address.clone(),
        engine_secret: secret(secrets, "media_engine_secret")?,
        hep_endpoint: namespace.hep_endpoint.clone(),
        metrics_listen: namespace.metrics_listen.clone(),
        admin_listen: namespace.admin_listen.clone(),
        // Not best-effort, unlike the gateway token above: without it siphon-sip would leave every
        // registration, live call and ban readable by anything in the namespace and refuse to serve the
        // log tail at all, so a missing secret file stops the render rather than degrading it.
        admin_token: secret(secrets, "admin_token")?,
        tls_listen: std::env::var(TLS_LISTEN_VARIABLE)
            .ok()
            .map(|listen| listen.trim().to_owned())
            .filter(|listen| !listen.is_empty())
            .unwrap_or_else(|| TLS_LISTEN.to_owned()),
        ws_listen: std::env::var(WS_LISTEN_VARIABLE)
            .ok()
            .map(|listen| listen.trim().to_owned())
            .filter(|listen| !listen.is_empty())
            .unwrap_or_else(|| WS_LISTEN.to_owned()),
        registration_max_expires: registration_max_expires(
            std::env::var(REGISTRATION_MAX_EXPIRES_VARIABLE).ok(),
        )?,
        inbound_ceiling: InboundCeiling {
            max_concurrent_calls: ceiling(
                INBOUND_MAX_CONCURRENT_CALLS_VARIABLE,
                std::env::var(INBOUND_MAX_CONCURRENT_CALLS_VARIABLE).ok(),
            )?,
            max_calls_per_second: ceiling(
                INBOUND_MAX_CALLS_PER_SECOND_VARIABLE,
                std::env::var(INBOUND_MAX_CALLS_PER_SECOND_VARIABLE).ok(),
            )?,
        },
        // siphon-sip reads both the carriers and the trunks it registers to from siphon-pbx over
        // loopback, with the same shared token the REGISTER script pushes registration state with.
        // Without the token there is no way to serve either safely, so neither block is rendered: no
        // call can be placed out, and no trunk is registered to.
        gateway_url: internal_token
            .is_some()
            .then(|| format!("{}{GATEWAY_PATH}", namespace.internal_url)),
        registrant_url: internal_token
            .is_some()
            .then(|| registrant_url(&namespace.internal_url, node_id)),
        registrant_lookup_url: internal_token
            .is_some()
            .then(|| registrant_lookup_url(&namespace.internal_url)),
        internal_auth_header: internal_token
            .map(|token| format!("Bearer {token}"))
            .unwrap_or_default(),
        sip_tls_proxy_cidrs,
        trunk_networks,
        // Blank is dropped by the renderer, so an unset variable and no variable are one thing.
        apiban_api_key,
        kernel_firewall,
        sip_product: sip_product(stored_sip_product),
        isc_application_server,
        node_id: node_id.clone(),
        teams: teams_sbc(namespace, teams),
        whatsapp: whatsapp_gateway(whatsapp),
        cluster_listen: cluster_listen(&namespace.sip_bind, cluster_address),
        cluster_hop_profiles: cluster_address.is_some(),
        registrar_store: registrar_store(redis, config_directory)?,
        // The one definition the call-taking half imports from, so siphon-sip records SIPREC sessions
        // where siphon-pbx looks for them.
        recordings_dir: crate::recordings_directory().display().to_string(),
        log_format: log_shipping.log_format,
        cdr: log_shipping.cdr.clone(),
        // Read here and nowhere else: the one place siphon-sip's file is rendered, so a re-render cannot
        // put back an algorithm the operator took out.
        digest_algorithms: parse_digest_algorithms(
            std::env::var(DIGEST_ALGORITHMS_VARIABLE).ok().as_deref(),
        )
        .map_err(|error| error.to_string())?,
        arnacon,
    };
    let document = render(&telephony).map_err(|error| error.to_string())?;
    // Readable by its owner alone: it holds the control token, the engine secret and any Redis password
    // in the clear.
    let written = write_if_changed(
        &config_directory.join(CONFIG_FILE),
        document.as_bytes(),
        0o600,
    )?;
    remove_stale_ca_files(config_directory, telephony.registrar_store.as_ref())?;
    Ok(written)
}

/// Where siphon-sip binds, and what it reaches, for the network namespace this stack runs in.
///
/// Two addresses decide all of it, and they are the two concepts there are: the one SIP and the scrape
/// face, `SIPHON_PBX_SIP_BIND`, and the one the containers of the namespace reach each other at,
/// `SIPHON_PBX_TELEPHONY_ADDRESS`. The ports never move — they are a topology this repository owns, and
/// one listener moved without the peer that talks to it is a configuration that cannot work.
pub struct Namespace {
    /// The address SIP binds, without a port: the Teams listener binds it too, on its own port.
    sip_bind: String,
    sip_listen: String,
    metrics_listen: String,
    control_listen: String,
    admin_listen: String,
    engine_address: String,
    hep_endpoint: String,
    internal_url: String,
}

impl Namespace {
    /// The addresses `sip_bind` and `address` give, with this stack's ports on them.
    fn new(sip_bind: &str, address: &str) -> Self {
        Self {
            sip_bind: sip_bind.to_owned(),
            sip_listen: socket_address(sip_bind, SIP_PORT),
            metrics_listen: socket_address(sip_bind, METRICS_PORT),
            control_listen: socket_address(address, CONTROL_PORT),
            admin_listen: socket_address(address, ADMIN_PORT),
            engine_address: socket_address(address, ENGINE_PORT),
            hep_endpoint: socket_address(address, HEP_PORT),
            internal_url: format!("http://{}", socket_address(address, INTERNAL_PORT)),
        }
    }

    /// What the deployment's environment says, or the defaults — which are the addresses this stack has
    /// always used, so an environment that says nothing renders the file it always rendered.
    ///
    /// Read here rather than inside `init`, so that `init` takes values and can be tested against an
    /// address this process was never started with. The proxy networks and the APIBAN key beside it are
    /// resolved the same way, for the same reason.
    pub fn from_environment() -> Self {
        Self::new(
            &configured_address(SIP_BIND_VARIABLE, SIP_BIND),
            &configured_address(TELEPHONY_ADDRESS_VARIABLE, TELEPHONY_ADDRESS),
        )
    }
}

/// Where another siphon-pbx node's signed hop arrives on this node: SIP over TCP at `cluster_address`, on the
/// SIP port the other nodes send to, when SIP binds a single address that is not already that one.
///
/// A wildcard SIP bind (`0.0.0.0`, or `::` for an IPv6 cluster address) already listens there, and a second
/// bind of an address siphon-sip already holds would end it, so both render nothing extra. `None` for a node
/// with no cluster address, which renders exactly the file it always did.
fn cluster_listen(sip_bind: &str, cluster_address: Option<IpAddr>) -> Option<String> {
    let cluster_address = cluster_address?;
    let bind = sip_bind
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    let covered = match bind.parse::<IpAddr>() {
        Ok(bound) => {
            bound == cluster_address
                || (bound.is_unspecified() && bound.is_ipv4() == cluster_address.is_ipv4())
        }
        // A bind that is not an address (a name) is not known to cover the cluster address.
        Err(_) => false,
    };
    (!covered).then(|| socket_address(&cluster_address.to_string(), SIP_PORT))
}

/// The Teams SBC siphon-sip is rendered as, or `None` when the deployment is not one.
///
/// The listener binds the address SIP binds (`SIPHON_PBX_SIP_BIND`), on the Teams port, because Microsoft
/// reaches it from outside exactly as a carrier reaches 5060; it is published by the Teams compose layer,
/// directly and not through the TLS proxy. The certificate is read from the directory the operator names,
/// under the names certbot writes. The configuration was checked when it was loaded, so an enabled one
/// names its directory; one built without a directory renders nothing rather than a listener siphon-sip
/// would refuse to start with.
pub fn teams_sbc(namespace: &Namespace, teams: &TeamsConfig) -> Option<TeamsSbc> {
    let fqdn = teams.sbc_fqdn()?;
    let directory = teams.certificate_dir.as_ref()?;
    Some(TeamsSbc {
        listen: socket_address(&namespace.sip_bind, teams.port),
        fqdn,
        port: teams.port,
        certificate: directory.join(TEAMS_CERTIFICATE_FILE).display().to_string(),
        private_key: directory.join(TEAMS_PRIVATE_KEY_FILE).display().to_string(),
        signalling_networks: teams
            .signalling_networks()
            .iter()
            .map(ToString::to_string)
            .collect(),
        server_ca: teams
            .server_ca
            .as_ref()
            .map(|bundle| bundle.display().to_string()),
    })
}

/// The WhatsApp gateway siphon-sip is rendered with, or `None` when the deployment does not take WhatsApp
/// calls (no signalling network named). There is no listener or certificate here: Meta connects to the
/// deployment's public SIP TLS listener, which the phones' TLS already goes through. The configuration was
/// checked when it was loaded, so an enabled one names a proxy; one built by hand without one renders
/// nothing rather than a destination siphon-sip would refuse.
pub fn whatsapp_gateway(whatsapp: &WhatsAppConfig) -> Option<WhatsAppGateway> {
    if !whatsapp.is_enabled() {
        return None;
    }
    let proxy = whatsapp.proxy()?;
    Some(WhatsAppGateway {
        proxy: format!("{}:{}", proxy.host, proxy.port),
        signalling_networks: whatsapp
            .signalling_networks()
            .iter()
            .map(ToString::to_string)
            .collect(),
    })
}

/// siphon-sip's Arnacon app listener, when `arnacon` names a domain: `None` otherwise, which renders the file
/// a PBX without it always had.
///
/// The listener asks siphon-pbx's internal routes with the shared token, so a deployment that names a
/// domain but has no token cannot have one, and that is refused rather than rendered without the listener:
/// an Arnacon endpoint whose apps silently could not connect would look configured and serve nothing.
/// `listen` is `SIPHON_PBX_ARNACON_LISTEN`; unset or blank is every interface on port 9443.
pub fn arnacon_listener(
    namespace: &Namespace,
    arnacon: &ArnaconConfig,
    has_internal_token: bool,
    listen: Option<String>,
) -> Result<Option<ArnaconListener>, String> {
    let Some(domain) = arnacon.domain() else {
        return Ok(None);
    };
    if !has_internal_token {
        return Err(
            "SIPHON_PBX_ARNACON_DOMAIN is set, but there is no registration token for siphon-sip's Arnacon listener to ask siphon-pbx with; run init-secrets"
                .to_owned(),
        );
    }
    Ok(Some(ArnaconListener {
        listen: listen
            .map(|listen| listen.trim().to_owned())
            .filter(|listen| !listen.is_empty())
            .unwrap_or_else(|| ARNACON_LISTEN.to_owned()),
        domain,
        auth_url: format!("{}{ARNACON_AUTH_PATH}", namespace.internal_url),
        wake_url: format!("{}{ARNACON_WAKE_PATH}", namespace.internal_url),
        bearer_token_file: SIPHON_SIP_REGISTRATION_TOKEN_FILE.to_owned(),
    }))
}

/// Where siphon-sip's credential backend reaches Postgres: `configured` when it names somewhere, checked,
/// and the compose service otherwise.
///
/// Only `host:port/database`, because that is all a node should be choosing: the role and its password
/// are this stack's own, and a `@` (another user), a `?` (connection options, which siphon-sip's
/// plaintext connection would refuse or ignore) or anything else would let the variable rewrite more of
/// the URL than its name says. A host is a name, an IPv4 address or a bracketed IPv6 one. Blank is unset,
/// as for every variable here.
fn credentials_database(configured: Option<String>) -> Result<String, String> {
    let chosen = chosen_address(configured, CREDENTIALS_DATABASE);
    let refuse = |why: &str| {
        Err(format!(
            "{CREDENTIALS_DATABASE_VARIABLE} is {chosen:?}: {why}; write it as host:port/database, \
             for example {CREDENTIALS_DATABASE}"
        ))
    };
    let Some((authority, database)) = chosen.split_once('/') else {
        return refuse("it names no database");
    };
    if database.is_empty()
        || database.len() > 63
        || !database
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    {
        return refuse("the database is not a plain name of letters, digits, '_', '-' and '.'");
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(bracketed) => match bracketed.split_once("]:") {
            Some((address, port)) if address.parse::<std::net::Ipv6Addr>().is_ok() => {
                (address, port)
            }
            _ => return refuse("a bracketed host must be an IPv6 address followed by :port"),
        },
        None => match authority.split_once(':') {
            Some((host, port)) => (host, port),
            None => return refuse("it names no port"),
        },
    };
    let is_name = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'));
    if !authority.starts_with('[') && !is_name {
        return refuse("the host is not a name or an IPv4 address");
    }
    match port.parse::<u16>() {
        Ok(port) if port > 0 => Ok(chosen),
        _ => refuse("the port is not a number from 1 to 65535"),
    }
}

/// The address `variable` names, or `default` when it names none.
fn configured_address(variable: &str, default: &str) -> String {
    chosen_address(std::env::var(variable).ok(), default)
}

/// `configured` if it names an address, `default` otherwise.
///
/// Trimmed, and blank counts as unset: a compose variable that is not set is passed through as an empty
/// string, so an unset variable and an empty one have to be one thing. That is the rule
/// [`TLS_LISTEN_VARIABLE`] already follows, and the same reasoning as the APIBAN key's. Split from the
/// environment read so the rule is testable: `std::env::set_var` is unsafe from edition 2024 on and this
/// workspace forbids unsafe, so no test here can set a variable.
fn chosen_address(configured: Option<String>, default: &str) -> String {
    configured
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

/// `host` and `port` as the socket address siphon-sip parses, bracketing an IPv6 literal.
///
/// An unbracketed IPv6 address with a port appended is not an address at all, and siphon-sip's failure for
/// one is quiet on three of these listeners: it logs the value and starts nothing. So the brackets are put
/// on here rather than asked for. A host that already carries them, and a name or an IPv4 literal, are
/// left exactly as they are.
fn socket_address(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        return format!("[{host}]:{port}");
    }
    format!("{host}:{port}")
}

/// The TLS proxy's own address, as the single-host CIDR the PROXY-protocol allowlist and the abuse
/// controls' exemption are rendered from.
///
/// **Only the proxy, never a network.** This list says whose PROXY header siphon-sip believes about a
/// phone's source, and the same list is exempt from its rate limit, scanner block and auto-ban. It used
/// to be the bridge subnet this container is attached to, and that contains the bridge's gateway: every
/// connection docker-proxy relays arrives from it (on Docker Desktop that is all traffic, on Linux it is
/// every host-local connection), so that traffic skipped the abuse controls, and a process on the host
/// could open siphon-sip's unpublished internal listener from the gateway and send a PROXY header naming
/// a registered phone's source, becoming that extension.
///
/// **Where it comes from, in order.**
/// 1. `SIPHON_PBX_SIP_TLS_PROXY_CIDR`, which a compose layer that knows the topology sets (the host
///    layer: the internal address, `/32`) or an operator who pinned the proxy's address.
/// 2. The proxy's service name, resolved here: `SIPHON_PBX_SIP_TLS_PROXY_HOST` if set, else `caddy` whenever
///    the TLS layer is in the stack (the layer marks the secrets volume; see
///    [`crate::secrets::TLS_PROXY_LAYER_VARIABLE`]), so adding the layer is enough (waiting for the proxy to be
///    running, since the two start side by side). It is resolved again on every `compose up`, which is
///    what recreates a proxy at a new address; the file is rewritten when what it says changed and
///    applied. The TLS layer gives the proxy a fixed address on a network that never hands it out
///    (`docker-compose.tls.yml`), so a restart or a reboot does not move it; a proxy an operator moved
///    anyway is refused by siphon-sip until the next `compose up`: fail closed, not trusted by subnet.
/// 3. None of these: this deployment has no TLS proxy, and the only thing that may speak PROXY to the internal
///    listener is the shared network namespace's own loopback, which nothing outside the stack reaches.
///
/// **It fails closed.** A name that does not resolve, an answer that is the gateway, an entry that is not
/// a single host: each is an error and the one-shot stops, so the old file stays. The subnet is never a
/// fallback.
pub fn sip_tls_proxy_cidrs(secrets_directory: &Path) -> Result<Vec<String>, String> {
    let table = std::fs::read_to_string(ROUTE_TABLE).unwrap_or_default();
    let gateways = gateway_addresses(&table);
    let host = proxy_host(
        std::env::var(PROXY_HOST_VARIABLE).ok(),
        secrets_directory
            .join(crate::secrets::TLS_PROXY_LAYER_MARKER)
            .exists(),
    );
    trusted_proxy_cidrs(
        std::env::var(PROXY_CIDR_VARIABLE).ok(),
        host.as_deref(),
        &gateways,
        |name| {
            let mut last = String::new();
            for attempt in 0..PROXY_RESOLVE_ATTEMPTS {
                match std::net::ToSocketAddrs::to_socket_addrs(&(name, 0)) {
                    Ok(addresses) => {
                        let found: Vec<IpAddr> = addresses.map(|address| address.ip()).collect();
                        if !found.is_empty() {
                            return Ok(found);
                        }
                        last = "it resolves to no address".to_owned();
                    }
                    Err(error) => last = error.to_string(),
                }
                if attempt + 1 < PROXY_RESOLVE_ATTEMPTS {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
            }
            Err(last)
        },
    )
}

/// The proxy's name: the one `SIPHON_PBX_SIP_TLS_PROXY_HOST` gives, else the TLS layer's own service name
/// when the layer is in the stack (the marker `init-secrets` keeps), else none.
fn proxy_host(configured: Option<String>, layer_present: bool) -> Option<String> {
    configured
        .map(|name| name.trim().to_owned())
        .filter(|name| !name.is_empty())
        .or_else(|| layer_present.then(|| TLS_LAYER_PROXY_SERVICE.to_owned()))
}

/// [`sip_tls_proxy_cidrs`] with its inputs passed in, so every branch is testable.
fn trusted_proxy_cidrs(
    configured: Option<String>,
    host: Option<&str>,
    gateways: &[IpAddr],
    resolve: impl Fn(&str) -> Result<Vec<IpAddr>, String>,
) -> Result<Vec<String>, String> {
    let host_cidr = |address: IpAddr| match address {
        IpAddr::V4(_) => format!("{address}/32"),
        IpAddr::V6(_) => format!("{address}/128"),
    };
    let check = |address: IpAddr, origin: &str| {
        if address.is_unspecified() || address.is_multicast() {
            return Err(format!(
                "the TLS proxy's address from {origin} is {address}, which is not a host"
            ));
        }
        if gateways.contains(&address) {
            return Err(format!(
                "the TLS proxy's address from {origin} is {address}, which is this network's gateway:                  everything docker-proxy relays and everything on the host arrives from it, and it must                  never be trusted to name a phone's source"
            ));
        }
        Ok(())
    };
    let entries: Vec<String> = configured
        .iter()
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_owned)
        .collect();
    if !entries.is_empty() {
        let mut cidrs: Vec<String> = Vec::new();
        for entry in entries {
            let address = match entry.split_once('/') {
                Some((address, prefix)) => {
                    match (address.parse::<IpAddr>(), prefix.parse::<u8>()) {
                        (Ok(address @ IpAddr::V4(_)), Ok(32))
                        | (Ok(address @ IpAddr::V6(_)), Ok(128)) => address,
                        _ => {
                            return Err(format!(
                                "{PROXY_CIDR_VARIABLE} holds {entry:?}, which is not a single host: name the                              proxy's own address as /32 (or /128), never a subnet, which contains the                              gateway and every other container and would let any of them claim to be a                              phone"
                            ));
                        }
                    }
                }
                None => {
                    return Err(format!(
                        "{PROXY_CIDR_VARIABLE} holds {entry:?}, which is not a CIDR: write the proxy's                          own address as /32 (or /128)"
                    ));
                }
            };
            check(address, PROXY_CIDR_VARIABLE)?;
            let cidr = host_cidr(address);
            if !cidrs.contains(&cidr) {
                cidrs.push(cidr);
            }
        }
        return Ok(cidrs);
    }
    let Some(name) = host.map(str::trim).filter(|name| !name.is_empty()) else {
        // No proxy in this deployment. The listener still needs a non-empty allowlist, and the loopback
        // of the namespace it shares with siphon-pbx and the engine is the one source nothing outside the
        // stack can use.
        return Ok(vec!["127.0.0.1/32".to_owned()]);
    };
    let found = resolve(name).map_err(|error| {
        format!(
            "cannot resolve the TLS proxy {name:?} ({PROXY_HOST_VARIABLE}): {error}. Without its address              siphon-sip cannot be told whom to believe about a phone's source, and the bridge's subnet              is never used instead; start the proxy first or set {PROXY_CIDR_VARIABLE} to its /32"
        )
    })?;
    let mut cidrs: Vec<String> = Vec::new();
    for address in found {
        check(address, name)?;
        let cidr = host_cidr(address);
        if !cidrs.contains(&cidr) {
            cidrs.push(cidr);
        }
    }
    if cidrs.is_empty() {
        return Err(format!(
            "the TLS proxy {name:?} resolves to no address, so there is nothing to trust"
        ));
    }
    cidrs.sort();
    Ok(cidrs)
}

/// The addresses of this container's gateways: every default route's, and the first address of every
/// attached network, which is where Docker puts a bridge's gateway.
fn gateway_addresses(table: &str) -> Vec<IpAddr> {
    let mut gateways: Vec<IpAddr> = Vec::new();
    for line in table.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (Some(destination), Some(gateway), Some(mask)) =
            (fields.get(1), fields.get(2), fields.get(7))
        else {
            continue;
        };
        if let (Ok(destination), Ok(gateway), Ok(mask)) = (
            u32::from_str_radix(destination, 16),
            u32::from_str_radix(gateway, 16),
            u32::from_str_radix(mask, 16),
        ) && destination == 0
            && mask == 0
            && gateway != 0
        {
            gateways.push(IpAddr::V4(Ipv4Addr::from(gateway.to_le_bytes())));
        }
    }
    for network in attached_networks(table) {
        if let Some((address, _)) = network.split_once('/')
            && let Ok(address) = address.parse::<Ipv4Addr>()
        {
            let first = IpAddr::V4(Ipv4Addr::from(u32::from(address).saturating_add(1)));
            if !gateways.contains(&first) {
                gateways.push(first);
            }
        }
    }
    gateways
}

/// The APIBAN key this deployment runs the community blocklist with, or `None` to run without it.
///
/// **Optional, and unset is the normal case.** siphon-sip's `api_key` has no default, so a
/// `security.apiban` block written without one is a file it refuses to load: no key has to mean no block,
/// not an empty field. A blank value is dropped by the renderer, which is what makes an unset compose
/// variable — passed through as an empty string — the same thing as no variable at all.
///
/// **An environment variable rather than a setting or a secret file.** It is one key for the whole
/// machine, an operator gets it from APIBAN themselves, and it must not be an organisation's to set:
/// siphon-sip has a single `security:` block, so a per-organisation control over it would let one tenant
/// aim a box-wide blocklist. It is placed by hand into the deployment's environment, so it is in no file
/// this repository holds — and, like the control token beside it, it does reach the rendered
/// configuration in the clear, which is why that file is written to its owner alone.
pub fn apiban_api_key() -> Option<String> {
    std::env::var(APIBAN_KEY_VARIABLE).ok()
}

/// Whether this deployment has siphon-sip drop the sources it bans in the kernel as well, from
/// `SIPHON_PBX_SIP_KERNEL_FIREWALL`.
///
/// `on` is yes. Unset, blank and `off` are no, which renders no `security.firewall` block and is the file
/// every earlier release wrote. Case and surrounding space do not matter. **Anything else is refused**,
/// naming the variable and the value: an operator who typed `true` or `1` meant to turn it on, and a
/// deployment that quietly stayed off would never show the typo, since the thing it protects against only
/// matters once someone is attacking it.
///
/// One switch for the whole machine and not a setting of an organisation's, for the reason the APIBAN key
/// is: siphon-sip has a single `security:` block, and what the kernel drops is not scoped to a tenant.
/// The capability siphon-sip needs to act on it comes from the `docker-compose.kernel-firewall.yml` layer;
/// without it siphon-sip logs a warning and keeps the userspace bans.
pub fn kernel_firewall() -> Result<bool, String> {
    parse_kernel_firewall(std::env::var(KERNEL_FIREWALL_VARIABLE).ok())
}

fn parse_kernel_firewall(value: Option<String>) -> Result<bool, String> {
    let Some(value) = value else {
        return Ok(false);
    };
    match value.trim().to_ascii_lowercase().as_str() {
        "" | "off" => Ok(false),
        "on" => Ok(true),
        _ => Err(format!(
            "{KERNEL_FIREWALL_VARIABLE} must be `on` or `off`, not {:?}",
            value.trim()
        )),
    }
}

/// The IPv4 networks a `/proc/net/route` table says its host is directly attached to, as CIDRs.
///
/// An attached network is a route with a mask and no gateway: the kernel reaches it over the link
/// itself. The default route (no mask) and the loopback interface are skipped — the former is not a
/// network anyone is on, the latter is not a network a proxy connects over unless the compose layer
/// says so, which it does through [`PROXY_CIDR_VARIABLE`].
///
/// Destination and mask are printed as the little-endian reading of the address bytes, so
/// `000200C0` under `00FFFFFF` is `192.0.2.0` masked by `255.255.255.0`. A mask whose ones are not
/// contiguous is not a prefix and is skipped rather than rounded into one.
fn attached_networks(table: &str) -> Vec<String> {
    let mut networks: Vec<String> = Vec::new();
    for line in table.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (Some(interface), Some(destination), Some(gateway), Some(mask)) =
            (fields.first(), fields.get(1), fields.get(2), fields.get(7))
        else {
            continue;
        };
        if *interface == "lo" {
            continue;
        }
        let (Ok(destination), Ok(gateway), Ok(mask)) = (
            u32::from_str_radix(destination, 16),
            u32::from_str_radix(gateway, 16),
            u32::from_str_radix(mask, 16),
        ) else {
            continue;
        };
        if gateway != 0 {
            continue;
        }
        let mask = u32::from_be_bytes(mask.to_le_bytes());
        let prefix = mask.leading_ones();
        if prefix == 0 || prefix + mask.trailing_zeros() != u32::BITS {
            continue;
        }
        let network = format!("{}/{prefix}", Ipv4Addr::from(destination.to_le_bytes()));
        if !networks.contains(&network) {
            networks.push(network);
        }
    }
    networks
}

/// What siphon-sip calls itself on the wire, given the brand's SIP product as the database holds it.
///
/// `None` — no database, no `branding` table yet (this runs before migrations, so a first start and an
/// older schema both look like this), or no row — is the stock product, which is what an unbranded
/// deployment has always sent. Best-effort like the trunk networks beside it: the brand must never stop
/// siphon-sip from starting.
///
/// A stored value is checked again with the check it was saved through. One that fails it should not exist,
/// so it is said out loud and the stock product is rendered instead of it: the alternative is handing
/// siphon-sip a header that peers running the same scanner list drop every request on, or refusing to
/// render at all and taking every phone with it. Said on stderr rather than through `tracing`, because this
/// one-shot command installs no subscriber and everything else it reports goes there too.
pub fn sip_product(stored: Option<String>) -> String {
    let Some(stored) = stored else {
        return DEFAULT_SIP_PRODUCT.to_owned();
    };
    match check_sip_product(&stored) {
        Ok(product) => product,
        Err(error) => {
            eprintln!(
                "error: the brand's stored SIP product {stored:?} is not one siphon-sip may call \
                 itself ({error}); rendering the stock {DEFAULT_SIP_PRODUCT:?} instead. Save the brand \
                 again in the operator console's Branding page"
            );
            DEFAULT_SIP_PRODUCT.to_owned()
        }
    }
}

fn secret(secrets: &Path, name: &str) -> Result<String, String> {
    let path = secrets.join(name);
    let value = std::fs::read_to_string(&path).map_err(|error| {
        format!(
            "cannot read {} (init-secrets creates it): {error}",
            path.display()
        )
    })?;
    let value = value.trim();
    if value.is_empty() {
        return Err(format!("{} is empty", path.display()));
    }
    Ok(value.to_owned())
}

/// The registration ceiling a deployment asked for, or the default when it asked for none. Whether it is
/// above siphon-sip's floor is the render's check, which names the floor.
fn registration_max_expires(value: Option<String>) -> Result<u32, String> {
    match value.as_deref().map(str::trim) {
        None | Some("") => Ok(siphon_pbx_core::siphon_sip::DEFAULT_MAX_EXPIRES_SECS),
        Some(seconds) => seconds.parse().map_err(|_| {
            format!("{REGISTRATION_MAX_EXPIRES_VARIABLE} must be a whole number of seconds, not {seconds:?}")
        }),
    }
}

/// One of the deployment's inbound ceilings: unset or blank is none, and anything else must be a whole number
/// from 1. A `0` is refused rather than passed on, because siphon-sip reads it as unlimited, the opposite of
/// what someone writing it to refuse every call would mean.
fn ceiling(variable: &str, value: Option<String>) -> Result<Option<std::num::NonZeroU32>, String> {
    match value.as_deref().map(str::trim) {
        None | Some("") => Ok(None),
        Some(text) => match text.parse::<u32>() {
            Ok(number) => std::num::NonZeroU32::new(number).map(Some).ok_or_else(|| {
                format!("{variable} must be at least 1; leave it unset for no ceiling")
            }),
            Err(_) => Err(format!("{variable} must be a whole number, not {text:?}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::siphon_sip::DIGEST_ALGORITHMS;
    use std::path::PathBuf;

    /// A directory of its own per test, removed when the test ends.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "siphon-pbx-telephony-{}-{name}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(path.join("secrets")).expect("scratch directory");
            Self(path)
        }

        fn with_secrets(self) -> Self {
            // The trailing newline is what an operator's editor leaves; it is not part of the secret.
            std::fs::write(self.secrets().join("control_token"), "3f9a0c5e7b1d\n").expect("token");
            std::fs::write(self.secrets().join("media_engine_secret"), "a1b2c3d4e5f6")
                .expect("engine secret");
            std::fs::write(self.secrets().join("sip_auth_password"), "9e8d7c6b5a4f\n")
                .expect("sip auth password");
            std::fs::write(self.secrets().join("admin_token"), "5c4b3a2f1e0d\n")
                .expect("admin token");
            self
        }

        /// The token that makes the two internal routes worth rendering, so a test can see the address
        /// siphon-sip polls siphon-pbx at. Without it both blocks are left out on purpose.
        fn with_internal_token(self) -> Self {
            std::fs::write(self.secrets().join("registration_token"), "7a6b5c4d3e2f\n")
                .expect("registration token");
            self
        }

        fn secrets(&self) -> PathBuf {
            self.0.join("secrets")
        }

        fn config(&self) -> PathBuf {
            self.0.join("siphon-sip")
        }

        fn written(&self) -> String {
            std::fs::read_to_string(self.config().join(CONFIG_FILE)).expect("siphon.yaml")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The proxy networks a test renders with, so what `init` writes does not depend on the machine's
    /// own routing table.
    fn proxy_cidrs() -> Vec<String> {
        vec!["192.0.2.7/32".to_owned()]
    }

    #[test]
    fn siphon_sip_is_configured_for_the_shared_namespace_with_the_stacks_secrets() {
        let scratch = Scratch::new("configured").with_secrets();
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                &Namespace::from_environment(),
                " 192.0.2.10 ",
                proxy_cidrs(),
                Vec::new(),
                None,
                false,
                None,
                false,
                &NodeId::default(),
                &TeamsConfig::default(),
                &WhatsAppConfig::default(),
                &ArnaconConfig::default(),
                None,
                &RedisConfig::default(),
                &LogShipping::default(),
            ),
            Ok(Written::Created)
        );
        let expected = render(&rendered_telephony()).expect("render");
        assert_eq!(scratch.written(), expected);
    }

    /// A PEM bundle as `init` sees one: it checks only that a certificate is there, and siphon-sip parses it.
    fn pem(body: &str) -> String {
        format!("-----BEGIN CERTIFICATE-----\n{body}\n-----END CERTIFICATE-----\n")
    }

    /// `init` for node `node-a`, with the registrar store `redis`.
    fn init_with_store(scratch: &Scratch, redis: &RedisConfig) -> Result<Written, String> {
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::parse("node-a").expect("valid"),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            redis,
            &LogShipping::default(),
        )
    }

    /// The names of the CA copies in the configuration directory.
    fn ca_copies(scratch: &Scratch) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(scratch.config())
            .expect("config directory")
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| name.starts_with(REDIS_CA_FILE_PREFIX))
            .collect();
        names.sort();
        names
    }

    /// The managed-Valkey shape, the whole way through `init`: TLS, a password from a file and a private CA.
    #[test]
    fn a_valkey_over_tls_reaches_siphon_sip_with_its_password_and_a_copy_of_its_ca() {
        let scratch = Scratch::new("valkey-tls").with_secrets();
        std::fs::write(scratch.0.join("redis-password"), "p@ss word\n").expect("password");
        let ca = pem("Zmlyc3Q=");
        std::fs::write(scratch.0.join("redis-ca.pem"), &ca).expect("ca");
        let redis = RedisConfig {
            url: Some("rediss://198.51.100.20:6380/0".to_owned()),
            password_file: Some(scratch.0.join("redis-password")),
            sentinel_password_file: None,
            ca_file: Some(scratch.0.join("redis-ca.pem")),
        };
        assert_eq!(init_with_store(&scratch, &redis), Ok(Written::Created));

        let name = redis_ca_file_name(ca.as_bytes());
        assert_eq!(ca_copies(&scratch), vec![name.clone()]);
        assert_eq!(
            std::fs::read_to_string(scratch.config().join(&name)).expect("copy"),
            ca
        );
        let expected = render(&Telephony {
            node_id: NodeId::parse("node-a").expect("valid"),
            registrar_store: Some(RegistrarStore {
                url: "rediss://198.51.100.20:6380/0".to_owned(),
                password: Some("p@ss word".to_owned()),
                sentinel_password: None,
                ca_file: Some(format!("/etc/siphon/pbx/{name}")),
            }),
            ..rendered_telephony()
        })
        .expect("render");
        assert_eq!(scratch.written(), expected);
        assert!(
            scratch
                .written()
                .contains("url: rediss://:p%40ss%20word@198.51.100.20:6380/0"),
            "{}",
            scratch.written()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: PathBuf| {
                std::fs::metadata(path)
                    .expect("metadata")
                    .permissions()
                    .mode()
                    & 0o777
            };
            // The file now holds a password too, so it stays its owner's alone; the CA is public.
            assert_eq!(mode(scratch.config().join(CONFIG_FILE)), 0o600);
            assert_eq!(mode(scratch.config().join(&name)), 0o644);
        }
        // Rendered again with nothing changed, nothing is rewritten.
        assert_eq!(init_with_store(&scratch, &redis), Ok(Written::Unchanged));
    }

    /// A rotated CA is a new path in the file, so the file changes and siphon-sip is restarted onto it, and
    /// the old copy goes once nothing names it. Unsetting the store removes the last one.
    #[test]
    fn a_rotated_ca_changes_the_rendered_file_and_replaces_the_old_copy() {
        let scratch = Scratch::new("valkey-rotate").with_secrets();
        let source = scratch.0.join("redis-ca.pem");
        let redis = RedisConfig {
            url: Some("rediss://198.51.100.20:6380".to_owned()),
            password_file: None,
            sentinel_password_file: None,
            ca_file: Some(source.clone()),
        };
        std::fs::write(&source, pem("Zmlyc3Q=")).expect("ca");
        init_with_store(&scratch, &redis).expect("first");
        let first = ca_copies(&scratch);
        assert_eq!(first.len(), 1);

        std::fs::write(&source, pem("c2Vjb25k")).expect("ca");
        assert_eq!(init_with_store(&scratch, &redis), Ok(Written::Replaced));
        let second = ca_copies(&scratch);
        assert_eq!(second.len(), 1);
        assert_ne!(first, second);
        assert!(scratch.written().contains(&second[0]));

        assert_eq!(
            init_with_store(&scratch, &RedisConfig::default()),
            Ok(Written::Replaced)
        );
        assert_eq!(ca_copies(&scratch), Vec::<String>::new());
        assert!(scratch.written().contains("backend: memory"));
    }

    /// A store that is named but cannot be rendered stops the render: no file is written that keeps the
    /// registrar in memory while the configuration says it is durable. The valid CA beside each refusal
    /// renders, so what is refused is the file and not the store.
    #[test]
    fn a_store_whose_files_cannot_be_used_stops_the_render() {
        let scratch = Scratch::new("valkey-refused").with_secrets();
        std::fs::write(scratch.0.join("not-a-ca.pem"), "hello\n").expect("file");
        std::fs::write(scratch.0.join("redis-ca.pem"), pem("Zmlyc3Q=")).expect("ca");
        let with_ca = |name: &str| RedisConfig {
            url: Some("rediss://198.51.100.20:6380".to_owned()),
            password_file: None,
            sentinel_password_file: None,
            ca_file: Some(scratch.0.join(name)),
        };
        let error = init_with_store(&scratch, &with_ca("not-a-ca.pem")).expect_err("refused");
        assert!(error.contains("holds no PEM certificate"), "{error}");
        let error = init_with_store(&scratch, &with_ca("missing.pem")).expect_err("refused");
        assert!(error.contains("missing.pem"), "{error}");
        let error = init_with_store(
            &scratch,
            &RedisConfig {
                password_file: Some(scratch.0.join("missing-password")),
                ..with_ca("redis-ca.pem")
            },
        )
        .expect_err("refused");
        assert!(error.contains("missing-password"), "{error}");
        assert!(!scratch.config().join(CONFIG_FILE).exists());
        assert!(!scratch.config().exists() || ca_copies(&scratch).is_empty());

        assert_eq!(
            init_with_store(&scratch, &with_ca("redis-ca.pem")),
            Ok(Written::Created)
        );
    }

    #[test]
    fn a_named_node_polls_for_its_own_trunks_and_the_default_node_renders_what_it_always_did() {
        let named = NodeId::parse("pbx-node-2").expect("valid");
        assert_eq!(
            registrant_url("http://127.0.0.1:9109", &named),
            "http://127.0.0.1:9109/internal/registrants?node=pbx-node-2"
        );
        assert_eq!(
            registrant_url("http://127.0.0.1:9109", &NodeId::default()),
            "http://127.0.0.1:9109/internal/registrants"
        );
    }

    #[test]
    fn the_lookup_template_keeps_the_aor_placeholder_and_never_names_a_node() {
        assert_eq!(
            registrant_lookup_url("http://127.0.0.1:9109"),
            "http://127.0.0.1:9109/internal/registrants/lookup?aor={aor}"
        );
    }

    #[test]
    fn the_node_this_process_runs_as_is_the_identity_siphon_sip_is_rendered_with() {
        // The whole way, rather than at the renderer alone: the node id `init-telephony` is given is the
        // one in the file siphon-sip reads, which is what stops a second node claiming the first's calls.
        let scratch = Scratch::new("node-id").with_secrets();
        let node = NodeId::parse("pbx-node-2").expect("valid");
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &node,
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        assert!(
            scratch.written().contains("instance_id: pbx-node-2"),
            "the node id never reached the file"
        );
        let expected = render(&Telephony {
            node_id: node,
            ..rendered_telephony()
        })
        .expect("render");
        assert_eq!(scratch.written(), expected);
    }

    #[test]
    fn a_node_listens_for_the_others_on_its_cluster_address_unless_sip_already_binds_it() {
        let cluster: IpAddr = "198.51.100.7".parse().expect("address");
        assert_eq!(
            cluster_listen("203.0.113.1", Some(cluster)).as_deref(),
            Some("198.51.100.7:5060")
        );
        // Already covered: a wildcard of the same family, or SIP bound to the cluster address itself.
        assert_eq!(cluster_listen("0.0.0.0", Some(cluster)), None);
        assert_eq!(cluster_listen("198.51.100.7", Some(cluster)), None);
        // A wildcard of the other family does not cover it.
        assert_eq!(
            cluster_listen("::", Some(cluster)).as_deref(),
            Some("198.51.100.7:5060")
        );
        let v6: IpAddr = "2001:db8::7".parse().expect("address");
        assert_eq!(cluster_listen("::", Some(v6)), None);
        assert_eq!(
            cluster_listen("203.0.113.1", Some(v6)).as_deref(),
            Some("[2001:db8::7]:5060")
        );
        // No cluster address, no listener, whatever SIP binds.
        assert_eq!(cluster_listen("203.0.113.1", None), None);
    }

    /// The cluster address reaches the rendered file through `init`, on a SIP bind that does not cover it,
    /// and a node without one renders exactly what it rendered before.
    #[test]
    fn a_cluster_address_reaches_the_rendered_file_only_when_one_is_configured() {
        let render_with = |cluster: Option<IpAddr>| {
            let scratch = Scratch::new("cluster").with_secrets();
            init(
                &scratch.secrets(),
                &scratch.config(),
                &Namespace::new("203.0.113.1", "127.0.0.1"),
                "192.0.2.10",
                proxy_cidrs(),
                Vec::new(),
                None,
                false,
                None,
                false,
                &NodeId::default(),
                &TeamsConfig::default(),
                &WhatsAppConfig::default(),
                &ArnaconConfig::default(),
                cluster,
                &RedisConfig::default(),
                &LogShipping::default(),
            )
            .expect("init");
            scratch.written()
        };
        let without = render_with(None);
        let with = render_with(Some("198.51.100.7".parse().expect("address")));
        assert_eq!(
            without,
            render(&Telephony {
                sip_listen: "203.0.113.1:5060".to_owned(),
                metrics_listen: "203.0.113.1:8888".to_owned(),
                ..rendered_telephony()
            })
            .expect("render")
        );
        assert_eq!(
            with,
            render(&Telephony {
                sip_listen: "203.0.113.1:5060".to_owned(),
                metrics_listen: "203.0.113.1:8888".to_owned(),
                cluster_listen: Some("198.51.100.7:5060".to_owned()),
                cluster_hop_profiles: true,
                ..rendered_telephony()
            })
            .expect("render")
        );
        assert_ne!(with, without);
    }

    fn arnacon_domain() -> ArnaconConfig {
        ArnaconConfig {
            domain: Some("apps.example.com".to_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn an_arnacon_domain_renders_the_app_listener_asking_this_nodes_internal_routes() {
        let namespace = Namespace::new("0.0.0.0", "127.0.0.1");
        let listener = arnacon_listener(&namespace, &arnacon_domain(), true, None)
            .expect("listener")
            .expect("an Arnacon endpoint");
        assert_eq!(
            listener,
            ArnaconListener {
                listen: "0.0.0.0:9443".to_owned(),
                domain: "apps.example.com".to_owned(),
                auth_url: "http://127.0.0.1:9109/internal/arnacon/auth".to_owned(),
                wake_url: "http://127.0.0.1:9109/internal/arnacon/wake".to_owned(),
                bearer_token_file: "/secrets/registration_token".to_owned(),
            }
        );
        // The proxy's upstream is the port the listener binds.
        assert!(listener.listen.ends_with(&format!(
            ":{}",
            siphon_pbx_core::caddy::ARNACON_UPSTREAM_PORT
        )));
        // The host's own namespace moves the bind address; blank is unset.
        let moved = arnacon_listener(
            &namespace,
            &arnacon_domain(),
            true,
            Some(" 127.0.0.1:9443 ".to_owned()),
        )
        .expect("listener")
        .expect("an Arnacon endpoint");
        assert_eq!(moved.listen, "127.0.0.1:9443");
        let blank = arnacon_listener(&namespace, &arnacon_domain(), true, Some(" ".to_owned()))
            .expect("listener")
            .expect("an Arnacon endpoint");
        assert_eq!(blank.listen, "0.0.0.0:9443");
        // No domain, no listener, token or not.
        assert_eq!(
            arnacon_listener(&namespace, &ArnaconConfig::default(), true, None),
            Ok(None)
        );
        assert_eq!(
            arnacon_listener(&namespace, &ArnaconConfig::default(), false, None),
            Ok(None)
        );
        // A domain with no token to ask with is refused, not rendered without its listener.
        let refused =
            arnacon_listener(&namespace, &arnacon_domain(), false, None).expect_err("no token");
        assert!(refused.contains("init-secrets"), "{refused}");
    }

    /// Through `init`: a deployment without a domain writes exactly the file it always did, and one with a
    /// domain writes that file plus the listener.
    #[test]
    fn an_arnacon_domain_reaches_the_rendered_file_only_when_one_is_configured() {
        let render_with = |arnacon: &ArnaconConfig| {
            let scratch = Scratch::new("arnacon").with_secrets().with_internal_token();
            init(
                &scratch.secrets(),
                &scratch.config(),
                &Namespace::new("0.0.0.0", "127.0.0.1"),
                "192.0.2.10",
                proxy_cidrs(),
                Vec::new(),
                None,
                false,
                None,
                false,
                &NodeId::default(),
                &TeamsConfig::default(),
                &WhatsAppConfig::default(),
                arnacon,
                None,
                &RedisConfig::default(),
                &LogShipping::default(),
            )
            .map(|_| scratch.written())
        };
        let without = render_with(&ArnaconConfig::default()).expect("init");
        assert!(!without.contains("app_clients"), "{without}");
        let with = render_with(&arnacon_domain()).expect("init");
        assert!(with.contains("app_clients"), "{with}");
        assert!(
            with.contains("http://127.0.0.1:9109/internal/arnacon/wake"),
            "{with}"
        );
        // Only the listener differs: drop its top-level block and the two files are one.
        let mut in_block = false;
        let stripped: Vec<&str> = with
            .lines()
            .filter(|line| {
                if line.starts_with("app_clients:") {
                    in_block = true;
                } else if !line.starts_with(' ') && !line.starts_with('-') {
                    in_block = false;
                }
                !in_block
            })
            .collect();
        assert_eq!(stripped, without.lines().collect::<Vec<_>>());
    }

    /// What a scratch with secrets and no registration token renders to, so a test that changes one
    /// setting can say only that.
    fn rendered_telephony() -> Telephony {
        Telephony {
            advertised_address: "192.0.2.10".to_owned(),
            local_domains: vec!["192.0.2.10".to_owned()],
            sip_listen: "0.0.0.0:5060".to_owned(),
            script_path: "/etc/siphon/scripts/pbx_register.py".to_owned(),
            credentials_url: "postgresql://siphon_sip:9e8d7c6b5a4f@postgres:5432/siphon_pbx"
                .to_owned(),
            control_listen: "127.0.0.1:9092".to_owned(),
            control_app: "pbx".to_owned(),
            control_token: "3f9a0c5e7b1d".to_owned(),
            engine_address: "127.0.0.1:8081".to_owned(),
            engine_secret: "a1b2c3d4e5f6".to_owned(),
            hep_endpoint: "127.0.0.1:9060".to_owned(),
            metrics_listen: "0.0.0.0:8888".to_owned(),
            // Written out rather than taken from the constants, on purpose: these literals are what the
            // deployed stack renders today, so a change to an address that should not have moved fails
            // here instead of reaching a box. See
            // `an_environment_that_names_no_address_renders_what_this_stack_always_rendered`.
            admin_listen: "127.0.0.1:9093".to_owned(),
            admin_token: "5c4b3a2f1e0d".to_owned(),
            tls_listen: "0.0.0.0:5061".to_owned(),
            ws_listen: "0.0.0.0:5080".to_owned(),
            registration_max_expires: siphon_pbx_core::siphon_sip::DEFAULT_MAX_EXPIRES_SECS,
            inbound_ceiling: InboundCeiling::default(),
            // This scratch writes no registration token, so neither the carriers nor the trunks to
            // register to are served, and neither block is rendered.
            gateway_url: None,
            registrant_url: None,
            registrant_lookup_url: None,
            internal_auth_header: String::new(),
            sip_tls_proxy_cidrs: proxy_cidrs(),
            trunk_networks: Vec::new(),
            apiban_api_key: None,
            kernel_firewall: false,
            sip_product: "SIPhon PBX".to_owned(),
            isc_application_server: false,
            node_id: NodeId::default(),
            teams: None,
            whatsapp: None,
            cluster_listen: None,
            cluster_hop_profiles: false,
            registrar_store: None,
            recordings_dir: "/recordings".to_owned(),
            log_format: siphon_pbx_core::logging::LogFormat::Pretty,
            cdr: None,
            digest_algorithms: DIGEST_ALGORITHMS.to_vec(),
            arnacon: None,
        }
    }

    /// A deployment that is a Teams SBC, as the process configuration would load it.
    fn teams_config() -> TeamsConfig {
        TeamsConfig {
            sbc_fqdn: Some("sbc.example.com".to_owned()),
            certificate_dir: Some(std::path::PathBuf::from("/etc/siphon/teams")),
            ..TeamsConfig::default()
        }
    }

    #[test]
    fn whatsapp_reaches_the_rendered_file_as_a_barred_group_and_exempt_networks() {
        let whatsapp = WhatsAppConfig {
            signalling_networks: vec!["192.0.2.0/24".to_owned(), "2001:db8::/32".to_owned()],
            proxy: "wa.meta.vc:5061".to_owned(),
        };
        let scratch = Scratch::new("whatsapp").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &whatsapp,
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let expected = render(&Telephony {
            whatsapp: whatsapp_gateway(&whatsapp),
            ..rendered_telephony()
        })
        .expect("render");
        assert_eq!(scratch.written(), expected);
        let written = scratch.written();
        assert!(
            written.contains("session_modification: barred"),
            "{written}"
        );
        assert!(
            written.contains("sip:wa.meta.vc:5061;transport=tls"),
            "{written}"
        );
        // The positive control: the same settings with WhatsApp off render neither.
        assert_eq!(whatsapp_gateway(&WhatsAppConfig::default()), None);
        let off = render(&rendered_telephony()).expect("render");
        assert!(!off.contains("session_modification"), "{off}");
    }

    #[test]
    fn a_teams_sbc_reaches_the_rendered_file_on_the_sip_bind_address_and_the_teams_port() {
        // The listener cannot appear unless the configuration travelled the whole way from the caller to
        // the file siphon-sip reads; what it says is asserted where the document is built, in `siphon_sip`.
        let scratch = Scratch::new("teams").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::new("192.0.2.30", "127.0.0.1"),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &teams_config(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let written = scratch.written();
        assert!(
            written.contains("advertise: sbc.example.com:5068"),
            "{written}"
        );
        let expected = render(&Telephony {
            sip_listen: "192.0.2.30:5060".to_owned(),
            metrics_listen: "192.0.2.30:8888".to_owned(),
            teams: Some(TeamsSbc {
                listen: "192.0.2.30:5068".to_owned(),
                fqdn: "sbc.example.com".to_owned(),
                port: 5068,
                certificate: "/etc/siphon/teams/fullchain.pem".to_owned(),
                private_key: "/etc/siphon/teams/privkey.pem".to_owned(),
                signalling_networks: vec![
                    "52.112.0.0/14".to_owned(),
                    "52.120.0.0/14".to_owned(),
                    "2603:1063:400::/40".to_owned(),
                ],
                server_ca: None,
            }),
            ..rendered_telephony()
        })
        .expect("render");
        assert_eq!(written, expected);
    }

    /// The address the gateway source tells siphon-sip to probe Microsoft from is the one the rendered file
    /// binds the Teams listener at: both come from `teams_sbc`, whatever the SIP bind address is.
    #[test]
    fn the_teams_listener_served_as_the_probe_listener_is_the_one_rendered() {
        let scratch = Scratch::new("teams-probe").with_secrets();
        let namespace = Namespace::new("192.0.2.30", "127.0.0.1");
        init(
            &scratch.secrets(),
            &scratch.config(),
            &namespace,
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &teams_config(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let listener = teams_sbc(&namespace, &teams_config())
            .map(|sbc| sbc.listen)
            .expect("a Teams SBC");
        assert_eq!(listener, "192.0.2.30:5068");
        let written = scratch.written();
        assert!(
            written.contains(&format!("address: {listener}")),
            "{written}"
        );
    }

    /// One TLS listener as the rendered file writes it.
    #[derive(Debug)]
    struct RenderedTlsListener {
        address: String,
        advertise: Option<String>,
    }

    /// The `listen.tls` listeners of a rendered file, in file order. The rendered YAML is read line by line
    /// because this crate has no YAML parser; the shape it relies on (a `tls:` key whose first item is
    /// `- address:`, which no other `tls:` key in the file has) is itself asserted by the callers finding
    /// listeners at all.
    fn rendered_tls_listeners(text: &str) -> Vec<RenderedTlsListener> {
        let lines: Vec<&str> = text.lines().collect();
        let indent = |line: &str| line.len() - line.trim_start().len();
        let value = |line: &str, key: &str| {
            line.trim_start()
                .trim_start_matches("- ")
                .strip_prefix(key)
                .map(|rest| rest.trim().trim_matches('"').trim_matches('\'').to_owned())
        };
        let mut listeners = Vec::new();
        for (position, line) in lines.iter().enumerate() {
            let opens_the_listener_list = line.trim() == "tls:"
                && lines
                    .get(position + 1)
                    .is_some_and(|next| next.trim_start().starts_with("- address:"));
            if !opens_the_listener_list {
                continue;
            }
            let depth = indent(line);
            for entry in &lines[position + 1..] {
                // Items sit at the key's own indent (`  tls:` then `  - address:`), so the list ends at
                // the first line at that indent or less that is not another item.
                let ends_the_list = indent(entry) < depth
                    || (indent(entry) == depth && !entry.trim_start().starts_with("- "));
                if !entry.trim().is_empty() && ends_the_list {
                    break;
                }
                if let Some(address) = value(entry, "address:") {
                    listeners.push(RenderedTlsListener {
                        address,
                        advertise: None,
                    });
                } else if let Some(advertise) = value(entry, "advertise:")
                    && let Some(last) = listeners.last_mut()
                {
                    last.advertise = Some(advertise);
                }
            }
        }
        listeners
    }

    /// A listener shape the render supports: where SIP binds, where the phones' re-encrypted hop binds, the
    /// address phones reach the machine at, and the Teams port.
    struct ListenerShape {
        name: &'static str,
        sip_bind: &'static str,
        hop: &'static str,
        advertised_address: &'static str,
        teams_port: u16,
        /// What the phones' hop advertises: `None` when it binds the public TLS port.
        hop_advertise: Option<&'static str>,
        /// The Teams listener's bound address, which is what the gateway rows must name.
        teams_listen: &'static str,
    }

    fn listener_shapes() -> Vec<ListenerShape> {
        vec![
            ListenerShape {
                name: "compose network, default bind",
                sip_bind: "0.0.0.0",
                hop: "0.0.0.0:5061",
                advertised_address: "192.0.2.10",
                teams_port: 5068,
                hop_advertise: None,
                teams_listen: "0.0.0.0:5068",
            },
            ListenerShape {
                name: "compose network, non-default Teams port",
                sip_bind: "0.0.0.0",
                hop: "0.0.0.0:5061",
                advertised_address: "192.0.2.10",
                teams_port: 5071,
                hop_advertise: None,
                teams_listen: "0.0.0.0:5071",
            },
            ListenerShape {
                name: "host namespace, hop on loopback, SIP bound to one address",
                sip_bind: "192.0.2.30",
                hop: "127.0.0.1:5062",
                advertised_address: "192.0.2.10",
                teams_port: 5068,
                hop_advertise: Some("192.0.2.10:5061"),
                teams_listen: "192.0.2.30:5068",
            },
            ListenerShape {
                name: "host namespace, hop on the telephony address",
                sip_bind: "198.51.100.5",
                hop: "198.51.100.5:5062",
                advertised_address: "198.51.100.5",
                teams_port: 5068,
                hop_advertise: Some("198.51.100.5:5061"),
                teams_listen: "198.51.100.5:5068",
            },
            ListenerShape {
                name: "host namespace, default SIP bind, non-default Teams port",
                sip_bind: "0.0.0.0",
                hop: "127.0.0.1:5062",
                advertised_address: "192.0.2.10",
                teams_port: 5070,
                hop_advertise: Some("192.0.2.10:5061"),
                teams_listen: "0.0.0.0:5070",
            },
            ListenerShape {
                name: "host namespace, IPv6 hop and advertised address",
                sip_bind: "2001:db8::30",
                hop: "[::1]:5062",
                advertised_address: "2001:db8::10",
                teams_port: 5068,
                hop_advertise: Some("[2001:db8::10]:5061"),
                teams_listen: "[2001:db8::30]:5068",
            },
            ListenerShape {
                name: "host namespace, hostname as the advertised address",
                sip_bind: "192.0.2.30",
                hop: "127.0.0.1:5062",
                advertised_address: "pbx.example.com",
                teams_port: 5068,
                hop_advertise: Some("pbx.example.com:5061"),
                teams_listen: "192.0.2.30:5068",
            },
        ]
    }

    /// The file a shape renders, with the Teams SBC `teams_sbc` builds for it (the very value `main`
    /// serves as the probe listener), or without Teams.
    fn render_shape(shape: &ListenerShape, as_teams_sbc: bool) -> (String, Option<TeamsSbc>) {
        let namespace = Namespace::new(shape.sip_bind, "127.0.0.1");
        let sbc = as_teams_sbc.then(|| {
            teams_sbc(
                &namespace,
                &TeamsConfig {
                    port: shape.teams_port,
                    ..teams_config()
                },
            )
            .expect("a Teams SBC")
        });
        let text = render(&Telephony {
            advertised_address: shape.advertised_address.to_owned(),
            local_domains: vec![shape.advertised_address.to_owned()],
            sip_listen: namespace.sip_listen.clone(),
            metrics_listen: namespace.metrics_listen.clone(),
            tls_listen: shape.hop.to_owned(),
            teams: sbc.clone(),
            ..rendered_telephony()
        })
        .unwrap_or_else(|error| panic!("{}: render: {error}", shape.name));
        (text, sbc)
    }

    /// For every listener shape the render supports, the address the gateway source serves as the probe
    /// listener (`teams_sbc(..).listen`, which `main` hands the API) is the address of the listener the
    /// written file advertises the SBC FQDN on, and no other listener.
    #[test]
    fn the_served_probe_listener_is_the_address_of_the_rendered_listener_that_advertises_the_sbc() {
        for shape in listener_shapes() {
            let (text, sbc) = render_shape(&shape, true);
            let served = sbc.expect("a Teams SBC").listen;
            assert_eq!(served, shape.teams_listen, "{}", shape.name);
            let advertised = format!("sbc.example.com:{}", shape.teams_port);
            let listeners = rendered_tls_listeners(&text);
            let teams: Vec<_> = listeners
                .iter()
                .filter(|listener| listener.advertise.as_deref() == Some(advertised.as_str()))
                .collect();
            assert_eq!(teams.len(), 1, "{}: {listeners:?}\n{text}", shape.name);
            assert_eq!(teams[0].address, served, "{}: {listeners:?}", shape.name);
            // Positive control: the hop is a different listener with a different address, so the
            // comparison above distinguishes the two.
            assert_ne!(
                listeners[0].address, served,
                "{}: {listeners:?}",
                shape.name
            );
        }
    }

    /// The PBX's half of the Teams identity: whatever the hop looks like (first in the file, with or
    /// without an advertise), the Teams listener advertises `<fqdn>:<port>`, the served probe listener names
    /// exactly it and never the hop, and it is a bound `ip:port` that is a TLS listener, not a hostname.
    /// Which listener siphon-sip takes as its default TLS identity is upstream behaviour and is not asserted
    /// here; only what the PBX controls is.
    #[test]
    fn the_teams_listener_advertises_the_sbc_and_the_probe_listener_names_it_whatever_the_hop_is() {
        for shape in listener_shapes() {
            let (text, sbc) = render_shape(&shape, true);
            let served = sbc.expect("a Teams SBC").listen;
            let listeners = rendered_tls_listeners(&text);
            assert_eq!(listeners.len(), 2, "{}: {listeners:?}", shape.name);
            // The phones' hop is first and is bound where the shape says, advertising what it should.
            assert_eq!(listeners[0].address, shape.hop, "{}", shape.name);
            assert_eq!(
                listeners[0].advertise.as_deref(),
                shape.hop_advertise,
                "{}",
                shape.name
            );
            assert_ne!(served, listeners[0].address, "{}", shape.name);
            // The Teams listener is the one the probe listener names, and it advertises the SBC.
            assert_eq!(listeners[1].address, served, "{}", shape.name);
            assert_eq!(
                listeners[1].advertise,
                Some(format!("sbc.example.com:{}", shape.teams_port)),
                "{}",
                shape.name
            );
            // A bound address siphon-sip accepts as a listener: a socket address, not a name.
            let bound: std::net::SocketAddr = served
                .parse()
                .unwrap_or_else(|error| panic!("{}: {served:?}: {error}", shape.name));
            assert_eq!(bound.port(), shape.teams_port, "{}", shape.name);
            // Positive control for "a socket address, not a name": a hostname is refused by the same parse.
            assert!(
                "sbc.example.com:5068"
                    .parse::<std::net::SocketAddr>()
                    .is_err()
            );
        }
    }

    /// A TLS trunk row carries no probe listener (see the API's `a_tls_trunk_row_carries_no_probe_listener`),
    /// so a call out over TLS, and a trunk's TLS probe, take siphon-sip's default TLS identity: the first TLS
    /// listener with an `advertise`. This pins what that is in the render, so a change to the hop that moves
    /// it fails here and not on a carrier: on the host namespace it is the hop, advertising the advertised
    /// address on the public TLS port, with or without Teams; on the compose network the hop advertises
    /// nothing and nothing before the Teams listener does, so there is no explicit identity to take.
    #[test]
    fn a_tls_trunk_takes_the_hop_as_its_identity_on_the_host_namespace_and_none_on_the_compose_network()
     {
        for shape in listener_shapes() {
            for as_teams_sbc in [false, true] {
                let (text, _) = render_shape(&shape, as_teams_sbc);
                let listeners = rendered_tls_listeners(&text);
                let first_with_advertise = listeners
                    .iter()
                    .find(|listener| listener.advertise.is_some());
                let context = format!("{} (teams: {as_teams_sbc}): {listeners:?}", shape.name);
                match shape.hop_advertise {
                    Some(advertised) => {
                        let identity = first_with_advertise.unwrap_or_else(|| panic!("{context}"));
                        assert_eq!(identity.address, shape.hop, "{context}");
                        assert_eq!(identity.advertise.as_deref(), Some(advertised), "{context}");
                    }
                    None => {
                        // Positive control: without Teams there is no advertise anywhere; with it the first
                        // one is the Teams listener's, which is after the hop, so the hop is no identity.
                        match (as_teams_sbc, first_with_advertise) {
                            (false, found) => assert!(found.is_none(), "{context}"),
                            (true, Some(found)) => {
                                assert_eq!(
                                    found.advertise,
                                    Some(format!("sbc.example.com:{}", shape.teams_port)),
                                    "{context}"
                                );
                                assert_eq!(found.address, shape.teams_listen, "{context}");
                                assert_eq!(listeners[0].advertise, None, "{context}");
                            }
                            (true, None) => panic!("{context}"),
                        }
                    }
                }
            }
        }
    }

    /// The authority Microsoft's certificates chain to reaches the rendered SBC as the path given, and an SBC
    /// that names none renders none.
    #[test]
    fn the_authority_microsofts_certificates_chain_to_is_rendered_as_named() {
        let namespace = Namespace::from_environment();
        let verifying = TeamsConfig {
            server_ca: Some(std::path::PathBuf::from("/etc/siphon/teams/microsoft.pem")),
            ..teams_config()
        };
        assert_eq!(
            teams_sbc(&namespace, &verifying).and_then(|sbc| sbc.server_ca),
            Some("/etc/siphon/teams/microsoft.pem".to_owned())
        );
        assert_eq!(
            teams_sbc(&namespace, &teams_config()).map(|sbc| sbc.server_ca),
            Some(None)
        );
    }

    #[test]
    fn a_deployment_that_names_no_sbc_renders_no_teams_listener() {
        // Every other Teams setting on, the FQDN off: still nothing, because the FQDN is what enables it.
        let scratch = Scratch::new("teams-none").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig {
                sbc_fqdn: None,
                ..teams_config()
            },
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let written = scratch.written();
        assert!(!written.contains("advertise:"), "{written}");
        assert!(!written.contains("teams"), "{written}");
        assert_eq!(written, render(&rendered_telephony()).expect("render"));
    }

    #[cfg(unix)]
    #[test]
    fn only_its_owner_can_read_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("private").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let mode = std::fs::metadata(scratch.config().join(CONFIG_FILE))
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_configured_carriers_network_reaches_the_rendered_file() {
        // The whole point of reading the trunks here: a carrier cannot clear its own ban score, so it
        // has to be exempt before the abuse controls ever score it. What the exemption then means in the
        // file — in `security.trusted_cidrs` and pointedly not in the PROXY allowlist — is asserted
        // where the document is built, in `siphon_sip`'s own tests.
        let scratch = Scratch::new("carrier-exempt").with_secrets();
        let carriers = vec!["198.51.100.0/24".to_owned()];
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            carriers.clone(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        assert!(
            scratch.written().contains("198.51.100.0/24"),
            "the carrier's network never reached the file"
        );
        // And it got there as the renderer would write it, rather than by some path of its own.
        let expected = render(&Telephony {
            trunk_networks: carriers,
            ..rendered_telephony()
        })
        .expect("render");
        assert_eq!(scratch.written(), expected);
    }

    /// An obvious fake. The real key is placed by hand into the deployment's environment and is in no
    /// file this repository holds.
    const FAKE_APIBAN_KEY: &str = "not-a-real-apiban-key";

    #[test]
    fn the_apiban_key_this_deployment_was_given_reaches_the_rendered_file() {
        // The block cannot appear unless the key travelled the whole way — the deployment's environment,
        // this function, the renderer, the file siphon-sip reads — so this is what says the variable is
        // wired rather than merely accepted.
        let scratch = Scratch::new("apiban").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            Some(FAKE_APIBAN_KEY.to_owned()),
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let written = scratch.written();
        assert!(written.contains("apiban:"), "no apiban block:\n{written}");
        assert!(
            written.contains(FAKE_APIBAN_KEY),
            "the key never reached the file"
        );
        // And it got there as the renderer would write it, rather than by some path of its own.
        let expected = render(&Telephony {
            apiban_api_key: Some(FAKE_APIBAN_KEY.to_owned()),
            ..rendered_telephony()
        })
        .expect("render");
        assert_eq!(written, expected);
    }

    #[test]
    fn a_deployment_without_an_apiban_key_renders_no_such_block() {
        // Unset is the normal case, and an unset compose variable arrives here as an empty string. Either
        // way the file must be the one this stack has always written: siphon-sip's `api_key` has no
        // default, so an empty one is a file it refuses to load rather than a poller that is off.
        for key in [None, Some(String::new()), Some("   ".to_owned())] {
            let scratch = Scratch::new("apiban-none").with_secrets();
            init(
                &scratch.secrets(),
                &scratch.config(),
                &Namespace::from_environment(),
                "192.0.2.10",
                proxy_cidrs(),
                Vec::new(),
                key.clone(),
                false,
                None,
                false,
                &NodeId::default(),
                &TeamsConfig::default(),
                &WhatsAppConfig::default(),
                &ArnaconConfig::default(),
                None,
                &RedisConfig::default(),
                &LogShipping::default(),
            )
            .expect("init");
            let written = scratch.written();
            assert!(!written.contains("apiban"), "{key:?} rendered:\n{written}");
            assert_eq!(written, render(&rendered_telephony()).expect("render"));
        }
    }

    /// `LogShipping::read` over a fixed environment and a fixed set of files.
    fn shipping(
        environment: &[(&str, &str)],
        files: &[(&str, &str)],
    ) -> Result<LogShipping, String> {
        LogShipping::read(
            |name| {
                environment
                    .iter()
                    .find(|(variable, _)| *variable == name)
                    .map(|(_, value)| (*value).to_owned())
            },
            |path| {
                files
                    .iter()
                    .find(|(candidate, _)| *candidate == path)
                    .map(|(_, contents)| (*contents).to_owned())
                    .ok_or_else(|| "no such file".to_owned())
            },
        )
    }

    #[test]
    fn an_environment_that_names_nothing_ships_nothing_and_logs_as_every_release_did() {
        assert_eq!(shipping(&[], &[]), Ok(LogShipping::default()));
        // An unset compose variable arrives as an empty string.
        assert_eq!(
            shipping(
                &[
                    ("SIPHON_PBX_LOG_FORMAT", ""),
                    ("SIPHON_PBX_CDR_DIR", ""),
                    ("SIPHON_PBX_CDR_HTTP_TOKEN_FILE", "")
                ],
                &[]
            ),
            Ok(LogShipping::default())
        );
    }

    #[test]
    fn a_log_format_that_is_no_format_is_refused_and_json_is_read() {
        let error = shipping(&[("SIPHON_PBX_LOG_FORMAT", "jsn")], &[]).expect_err("refused");
        assert!(
            error.contains("SIPHON_PBX_LOG_FORMAT") && error.contains("jsn"),
            "{error}"
        );
        // The positive control: the spelling it should have been is taken.
        assert_eq!(
            shipping(&[("SIPHON_PBX_LOG_FORMAT", "json")], &[]).map(|read| read.log_format),
            Ok(LogFormat::Json)
        );
    }

    #[test]
    fn a_cdr_directory_alone_keeps_records_in_a_file_rotated_at_siphon_sips_own_default() {
        let read = shipping(&[("SIPHON_PBX_CDR_DIR", "/srv/cdr")], &[]).expect("read");
        assert_eq!(
            read.cdr,
            Some(CdrSettings {
                directory: "/srv/cdr".to_owned(),
                rotate_size_mb: 100,
                http: None,
            })
        );
    }

    #[test]
    fn a_collector_and_its_token_file_become_a_bearer_header_with_the_files_whitespace_trimmed() {
        let read = shipping(
            &[
                ("SIPHON_PBX_CDR_DIR", "/srv/cdr"),
                ("SIPHON_PBX_CDR_ROTATE_SIZE_MB", "0"),
                (
                    "SIPHON_PBX_CDR_HTTP_URL",
                    "https://collector.example.com/cdr",
                ),
                ("SIPHON_PBX_CDR_HTTP_TOKEN_FILE", "/run/cdr_http_token"),
            ],
            &[("/run/cdr_http_token", "fake-collector-token\n")],
        )
        .expect("read");
        let cdr = read.cdr.expect("cdr");
        assert_eq!(cdr.rotate_size_mb, 0);
        assert_eq!(
            cdr.http,
            Some(CdrCollector {
                url: "https://collector.example.com/cdr".to_owned(),
                auth_header: Some("Bearer fake-collector-token".to_owned()),
            })
        );
    }

    #[test]
    fn a_cdr_setting_that_could_do_nothing_or_cannot_be_read_stops_the_render_and_names_itself() {
        let directory = ("SIPHON_PBX_CDR_DIR", "/srv/cdr");
        let url = (
            "SIPHON_PBX_CDR_HTTP_URL",
            "https://collector.example.com/cdr",
        );
        let token = ("SIPHON_PBX_CDR_HTTP_TOKEN_FILE", "/run/cdr_http_token");
        // Each of these settings, with no directory, would be accepted and do nothing.
        for (name, value) in [("SIPHON_PBX_CDR_ROTATE_SIZE_MB", "50"), url, token] {
            let error = shipping(&[(name, value)], &[]).expect_err(name);
            assert!(
                error.contains(name) && error.contains("SIPHON_PBX_CDR_DIR"),
                "{error}"
            );
        }
        type Case<'a> = (Vec<(&'a str, &'a str)>, Vec<(&'a str, &'a str)>, &'a str);
        let cases: [Case; 5] = [
            (
                vec![directory, ("SIPHON_PBX_CDR_ROTATE_SIZE_MB", "lots")],
                vec![],
                "lots",
            ),
            (
                vec![directory, ("SIPHON_PBX_CDR_ROTATE_SIZE_MB", "-1")],
                vec![],
                "-1",
            ),
            (vec![directory, token], vec![], "SIPHON_PBX_CDR_HTTP_URL"),
            (
                vec![directory, url, token],
                vec![],
                "cannot read /run/cdr_http_token",
            ),
            (
                vec![directory, url, token],
                vec![("/run/cdr_http_token", " \n")],
                "is empty",
            ),
        ];
        for (environment, files, expected) in cases {
            let error = shipping(&environment, &files).expect_err(expected);
            assert!(error.contains(expected), "{expected}: {error}");
        }
        // The positive control: the same settings, complete, are read.
        assert!(
            shipping(
                &[directory, url, token],
                &[("/run/cdr_http_token", "fake-collector-token")]
            )
            .is_ok()
        );
    }

    /// `init` with `log_shipping`, and what it wrote.
    fn written_shipping(name: &str, log_shipping: &LogShipping) -> String {
        let scratch = Scratch::new(name).with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            log_shipping,
        )
        .expect("init");
        scratch.written()
    }

    #[test]
    fn the_log_format_and_the_cdr_settings_reach_the_file_siphon_sip_reads() {
        // Wired end to end: the settings travel the whole way (this function, the renderer, the file), so
        // this is what says they are applied and not merely accepted.
        let log_shipping = LogShipping {
            log_format: LogFormat::Json,
            cdr: Some(CdrSettings {
                directory: "/srv/cdr".to_owned(),
                rotate_size_mb: 100,
                http: Some(CdrCollector {
                    url: "https://collector.example.com/cdr".to_owned(),
                    auth_header: Some("Bearer fake-collector-token".to_owned()),
                }),
            }),
        };
        let written = written_shipping("shipping", &log_shipping);
        assert!(written.contains("\nlog:\n  format: json\n"), "{written}");
        assert!(
            written.contains("\ncdr:\n  enabled: true\n  auto_emit: true\n"),
            "{written}"
        );
        assert!(written.contains("path: /srv/cdr/cdr.jsonl"), "{written}");
        assert!(
            written.contains("auth_header: Bearer fake-collector-token"),
            "{written}"
        );
        assert_eq!(
            written,
            render(&Telephony {
                log_format: LogFormat::Json,
                cdr: log_shipping.cdr.clone(),
                ..rendered_telephony()
            })
            .expect("render")
        );
    }

    #[test]
    fn a_deployment_that_ships_nothing_renders_the_file_this_stack_always_rendered() {
        let written = written_shipping("shipping-none", &LogShipping::default());
        assert!(
            !written.contains("\nlog:") && !written.contains("\ncdr:"),
            "{written}"
        );
        assert_eq!(written, render(&rendered_telephony()).expect("render"));
    }

    #[test]
    fn the_compose_stack_passes_every_variable_the_log_and_cdr_settings_are_read_from() {
        // A variable spelled one way here and another in a compose file is a setting an operator sets and
        // nothing ever reads. Each reader gets the log format; the CDR layer feeds init-telephony.
        let deploy = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy");
        let read = |name: &str| std::fs::read_to_string(deploy.join(name)).expect(name);
        let log_format = format!("{LOG_FORMAT_VARIABLE}: ${{{LOG_FORMAT_VARIABLE}:-}}");
        for file in ["docker-compose.yml", "docker-compose.telephony.yml"] {
            assert!(
                read(file).contains(&log_format),
                "{LOG_FORMAT_VARIABLE} is not passed in {file}"
            );
        }
        let layer = read("docker-compose.cdr.yml");
        for variable in [
            CDR_DIRECTORY_VARIABLE,
            CDR_ROTATE_VARIABLE,
            CDR_HTTP_URL_VARIABLE,
            CDR_HTTP_TOKEN_FILE_VARIABLE,
        ] {
            assert!(
                layer.contains(&format!("{variable}: ${{{variable}")),
                "{variable} is not passed by the layer"
            );
        }
    }

    #[test]
    fn an_isc_application_server_keeps_the_ims_headers_on_responses_in_the_rendered_file() {
        // The policy cannot appear unless the flag travelled the whole way from the caller to the file
        // siphon-sip reads; what it says is asserted where the document is built, in `siphon_sip`.
        let scratch = Scratch::new("isc").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            true,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let written = scratch.written();
        assert!(
            written.contains("default_header_policy: ims-application-server@1"),
            "{written}"
        );
        let expected = render(&Telephony {
            isc_application_server: true,
            ..rendered_telephony()
        })
        .expect("render");
        assert_eq!(written, expected);
    }

    #[test]
    fn a_deployment_with_no_s_cscf_renders_no_policy_of_its_own() {
        let scratch = Scratch::new("isc-none").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let written = scratch.written();
        assert!(!written.contains("header_policies"), "{written}");
        assert_eq!(written, render(&rendered_telephony()).expect("render"));
    }

    /// A brand's SIP product, as the database would hand it over.
    const BRANDED: &str = "Example-Voice/7.3 (office)";

    /// What `init` writes for a stored SIP product, everything else as [`rendered_telephony`].
    fn written_with_stored_product(name: &str, stored: Option<String>) -> String {
        let scratch = Scratch::new(name).with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            stored,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        scratch.written()
    }

    #[test]
    fn the_brands_sip_product_reaches_the_file_siphon_sip_reads() {
        // The whole wiring in one process: a stored product comes out the other side as both headers, and
        // by the renderer's own path rather than one of its own.
        let written = written_with_stored_product("brand", Some(BRANDED.to_owned()));
        assert!(
            written.contains(&format!("server_header: {BRANDED}")),
            "{written}"
        );
        assert!(
            written.contains(&format!("user_agent_header: {BRANDED}")),
            "{written}"
        );
        let expected = render(&Telephony {
            sip_product: BRANDED.to_owned(),
            ..rendered_telephony()
        })
        .expect("render");
        assert_eq!(written, expected);
    }

    #[test]
    fn a_brand_that_cannot_be_read_renders_the_file_this_stack_always_rendered() {
        // A first start and an older schema both have no branding table when this runs, so None is the
        // common case, and it must not move a byte.
        let written = written_with_stored_product("brand-unread", None);
        assert_eq!(written, render(&rendered_telephony()).expect("render"));
        assert!(written.contains("server_header: SIPhon PBX"), "{written}");
    }

    #[test]
    fn a_stored_sip_product_siphon_sip_must_not_send_renders_the_stock_one_instead() {
        // A value the save would have refused: a scanner signature, which peers drop every request on, and
        // two that are not a product list at all. Each renders the stock product rather than stopping the
        // render, which would take every phone with it.
        for stored in ["Office/1 (friendly-scanner)", "Example:PBX", "   "] {
            let written = written_with_stored_product("brand-invalid", Some(stored.to_owned()));
            assert_eq!(
                written,
                render(&rendered_telephony()).expect("render"),
                "{stored:?}"
            );
            // Not the whole file: the scanner list itself names that signature, which is the point.
            assert!(written.contains("server_header: SIPhon PBX\n"), "{written}");
        }
        // The positive control: the same path with a product the save accepts renders that product, so
        // the stock product above is the fallback and not simply all this path ever writes.
        assert_eq!(sip_product(Some(BRANDED.to_owned())), BRANDED);
        assert_eq!(sip_product(Some(format!("  {BRANDED} "))), BRANDED);
        assert_eq!(sip_product(None), "SIPhon PBX");
        assert_eq!(
            sip_product(Some("Office/1 (friendly-scanner)".to_owned())),
            "SIPhon PBX"
        );
    }

    /// The claim the live deployment rests on: neither address variable set renders exactly the addresses
    /// this stack has always used. Written as literals rather than against the constants, so moving a
    /// constant cannot move the expectation with it.
    #[test]
    fn an_environment_that_names_no_address_renders_what_this_stack_always_rendered() {
        let namespace = Namespace::from_environment();
        assert_eq!(namespace.sip_listen, "0.0.0.0:5060");
        assert_eq!(namespace.metrics_listen, "0.0.0.0:8888");
        assert_eq!(namespace.control_listen, "127.0.0.1:9092");
        assert_eq!(namespace.admin_listen, "127.0.0.1:9093");
        assert_eq!(namespace.engine_address, "127.0.0.1:8081");
        assert_eq!(namespace.hep_endpoint, "127.0.0.1:9060");
        assert_eq!(namespace.internal_url, "http://127.0.0.1:9109");
    }

    #[test]
    fn a_named_address_moves_every_listener_and_every_peer_on_it() {
        // One address for both, which is the host-namespace end-to-end run's shape: the whole stack sits
        // on one loopback address of its own, so a second run on another one collides with none of it.
        // Every field is asserted, because a listener left behind on 127.0.0.1 is exactly the collision
        // this exists to remove, and it would collide silently.
        let namespace = Namespace::new("127.0.0.9", "127.0.0.9");
        assert_eq!(namespace.sip_listen, "127.0.0.9:5060");
        assert_eq!(namespace.metrics_listen, "127.0.0.9:8888");
        assert_eq!(namespace.control_listen, "127.0.0.9:9092");
        assert_eq!(namespace.admin_listen, "127.0.0.9:9093");
        assert_eq!(namespace.engine_address, "127.0.0.9:8081");
        assert_eq!(namespace.hep_endpoint, "127.0.0.9:9060");
        assert_eq!(namespace.internal_url, "http://127.0.0.9:9109");
    }

    #[test]
    fn the_sip_face_and_the_namespace_address_move_apart() {
        // The positive control for the test above: with one address named and not the other, only the
        // listeners that belong to it move. Without this, a single variable driving everything would pass
        // that test identically and the two concepts would not be distinguishable.
        let namespace = Namespace::new("198.51.100.7", TELEPHONY_ADDRESS);
        assert_eq!(namespace.sip_listen, "198.51.100.7:5060");
        assert_eq!(namespace.metrics_listen, "198.51.100.7:8888");
        assert_eq!(namespace.control_listen, "127.0.0.1:9092");
        assert_eq!(namespace.internal_url, "http://127.0.0.1:9109");
    }

    #[test]
    fn a_named_address_reaches_the_file_siphon_sip_reads() {
        // The end of the wiring, in one process: an address that is not this stack's default comes out the
        // other side in the document siphon-sip loads. Without this, everything above could pass while the
        // Namespace was built and then dropped on the floor — which is exactly the shape of a stub.
        let scratch = Scratch::new("named-address")
            .with_secrets()
            .with_internal_token();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::new("127.0.77.1", "127.0.77.1"),
            "127.0.77.1",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let written = scratch.written();
        for expected in [
            "127.0.77.1:5060",
            "127.0.77.1:8888",
            "127.0.77.1:9092",
            "127.0.77.1:9093",
            "127.0.77.1:8081",
            "127.0.77.1:9060",
            "http://127.0.77.1:9109/internal/gateways",
        ] {
            assert!(
                written.contains(expected),
                "{expected} never reached the file:\n{written}"
            );
        }
        // And none of them was left behind on the address it would have used by default. This half is what
        // makes the test discriminating: a renderer that wrote both would satisfy the loop above, and one
        // listener left on 127.0.0.1 is exactly the collision a per-run address exists to remove.
        for stale in [
            "0.0.0.0:5060",
            "0.0.0.0:8888",
            "127.0.0.1:9092",
            "127.0.0.1:9093",
            "127.0.0.1:8081",
            "127.0.0.1:9060",
            "http://127.0.0.1:9109",
        ] {
            assert!(
                !written.contains(stale),
                "{stale} did not move with the namespace:\n{written}"
            );
        }
        // The internal TLS hop is deliberately NOT in either list: it has a variable of its own
        // (SIPHON_PBX_SIP_TLS_LISTEN, which the host-namespace layer sets), because the proxy reaches it
        // from another container in one shape and over loopback in the other. So it is still on every
        // interface here, and that is correct.
        assert!(written.contains("0.0.0.0:5061"), "{written}");
    }

    #[test]
    fn a_variable_set_to_nothing_is_a_variable_that_was_not_set() {
        // An unset compose variable arrives as an empty string, so the two have to mean one thing, or a
        // stack composed without the host-namespace layer would render ":5060" and bind nothing.
        for configured in [None, Some(String::new()), Some("   ".to_owned())] {
            assert_eq!(chosen_address(configured.clone(), SIP_BIND), "0.0.0.0");
        }
        assert_eq!(
            chosen_address(Some("  127.0.0.9  ".to_owned()), SIP_BIND),
            "127.0.0.9"
        );
    }

    /// Written against the literal the deployed stack renders, so moving the constant cannot move the
    /// expectation with it: an unset variable must render the file this stack always rendered.
    #[test]
    fn an_unnamed_credentials_database_is_the_compose_stacks_own_postgres() {
        for configured in [None, Some(String::new()), Some("  ".to_owned())] {
            assert_eq!(
                credentials_database(configured.clone()).as_deref(),
                Ok("postgres:5432/siphon_pbx"),
                "{configured:?}"
            );
        }
        let scratch = Scratch::new("credentials-default").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        assert!(
            scratch
                .written()
                .contains("url: postgresql://siphon_sip:9e8d7c6b5a4f@postgres:5432/siphon_pbx\n"),
            "{}",
            scratch.written()
        );
    }

    #[test]
    fn a_named_credentials_database_is_taken_only_as_host_port_and_database() {
        for accepted in [
            "replica.example.com:5432/siphon_pbx",
            "192.0.2.20:6432/siphon_pbx",
            "[2001:db8::20]:5432/siphon-pbx.v2",
            " postgres:5433/siphon_pbx ",
        ] {
            assert_eq!(
                credentials_database(Some(accepted.to_owned())),
                Ok(accepted.trim().to_owned()),
                "{accepted}"
            );
        }
        // Each refusal beside the accepted form above it: anything that would rewrite more of the URL than
        // a place (another user, connection options, a path) or that names no port or database.
        for refused in [
            "postgres/siphon_pbx",
            "postgres:5432",
            "postgres:5432/",
            "postgres:0/siphon_pbx",
            "postgres:65536/siphon_pbx",
            "postgres:port/siphon_pbx",
            "other@postgres:5432/siphon_pbx",
            "postgres:5432/siphon_pbx?sslmode=require",
            "postgres:5432/siphon_pbx/extra",
            "[postgres]:5432/siphon_pbx",
            "2001:db8::20:5432/siphon_pbx",
            "post gres:5432/siphon_pbx",
        ] {
            let error = credentials_database(Some(refused.to_owned())).expect_err(refused);
            assert!(
                error.contains(CREDENTIALS_DATABASE_VARIABLE),
                "{refused}: {error}"
            );
        }
    }

    #[test]
    fn the_compose_stack_passes_the_variable_the_credentials_database_is_read_from() {
        let compose = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../deploy/docker-compose.telephony.yml"),
        )
        .expect("the telephony compose file");
        assert!(
            compose.contains(&format!(
                "{CREDENTIALS_DATABASE_VARIABLE}: ${{{CREDENTIALS_DATABASE_VARIABLE}:-}}"
            )),
            "{CREDENTIALS_DATABASE_VARIABLE} is not passed into init-telephony"
        );
    }

    #[test]
    fn an_ipv6_address_keeps_its_port_separable_from_it() {
        // Three of these listeners fail quietly on an address siphon-sip cannot parse — it logs the value
        // and starts nothing — so the brackets go on here rather than being asked for.
        assert_eq!(socket_address("::1", SIP_PORT), "[::1]:5060");
        assert_eq!(socket_address("[::1]", SIP_PORT), "[::1]:5060");
        assert_eq!(socket_address("127.0.0.9", SIP_PORT), "127.0.0.9:5060");
    }

    #[test]
    fn the_host_namespace_layer_passes_the_variables_the_addresses_are_read_from() {
        // The one wiring mistake a unit test can catch and a running stack would hide: a variable spelled
        // one way here and another in the compose file is an address an operator sets and nothing reads.
        // The host-namespace layer is the one that has to name them, since it is the shape where loopback
        // is shared with everything else on the machine.
        let compose = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../deploy/docker-compose.host.yml"),
        )
        .expect("the host-namespace compose file");
        for variable in [SIP_BIND_VARIABLE, TELEPHONY_ADDRESS_VARIABLE] {
            assert!(
                compose.contains(&format!("{variable}: ${{{variable}:-")),
                "{variable} is not passed into init-telephony"
            );
        }
    }

    #[test]
    fn the_compose_stack_passes_the_variable_the_digest_algorithms_are_read_from_with_the_default_spelled_out()
     {
        // Spelled out, not `:-`: an empty value is refused, so an unset variable passed through blank
        // would stop init-telephony for every deployment that never set it.
        let compose = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../deploy/docker-compose.telephony.yml"),
        )
        .expect("the telephony compose file");
        assert!(
            compose.contains(&format!(
                "{DIGEST_ALGORITHMS_VARIABLE}: ${{{DIGEST_ALGORITHMS_VARIABLE}:-{}}}",
                DIGEST_ALGORITHMS.join(",")
            )),
            "{DIGEST_ALGORITHMS_VARIABLE} is not passed into init-telephony"
        );
    }

    #[test]
    fn the_compose_stack_passes_the_variable_the_key_is_read_from() {
        // The one wiring mistake a unit test can catch and a live stack would hide: a variable spelled
        // one way here and another in the compose file is a key an operator sets and nothing ever reads.
        let compose = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../deploy/docker-compose.telephony.yml"),
        )
        .expect("the telephony compose file");
        assert!(
            compose.contains(&format!(
                "{APIBAN_KEY_VARIABLE}: ${{{APIBAN_KEY_VARIABLE}:-}}"
            )),
            "{APIBAN_KEY_VARIABLE} is not passed into init-telephony"
        );
    }

    #[test]
    fn only_on_turns_the_kernel_firewall_on_and_unset_blank_and_off_leave_it_off() {
        for on in ["on", "ON", " On\n"] {
            assert_eq!(
                parse_kernel_firewall(Some(on.to_owned())),
                Ok(true),
                "{on:?}"
            );
        }
        // Unset is the normal case, and an unset compose variable arrives as an empty string.
        for off in [
            None,
            Some(String::new()),
            Some("  ".to_owned()),
            Some("off".to_owned()),
            Some("OFF".to_owned()),
        ] {
            assert_eq!(parse_kernel_firewall(off.clone()), Ok(false), "{off:?}");
        }
    }

    #[test]
    fn any_other_kernel_firewall_value_is_refused_naming_the_variable_and_the_value() {
        // A typo must not read as a quiet "off": `true` and `1` are what someone turning it on would type.
        for wrong in ["true", "1", "yes", "enabled", "onn", "0"] {
            let error = parse_kernel_firewall(Some(wrong.to_owned()))
                .expect_err("a value that is neither on nor off must be refused");
            assert!(error.contains(KERNEL_FIREWALL_VARIABLE), "{error}");
            assert!(error.contains(wrong), "{error}");
        }
    }

    #[test]
    fn opting_in_to_the_kernel_firewall_reaches_the_rendered_file_and_off_leaves_it_alone() {
        // The block cannot appear unless the choice travelled the whole way: the argument, this function,
        // the renderer and the file siphon-sip reads.
        let scratch = Scratch::new("firewall").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            true,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        let written = scratch.written();
        assert!(
            written.contains("firewall: {}"),
            "no firewall block:\n{written}"
        );
        let expected = render(&Telephony {
            kernel_firewall: true,
            ..rendered_telephony()
        })
        .expect("render");
        assert_eq!(written, expected);
        // The positive control for the absence below: the same call with the choice off differs by exactly
        // that block.
        let off = Scratch::new("firewall-off").with_secrets();
        init(
            &off.secrets(),
            &off.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect("init");
        assert!(!off.written().contains("firewall"), "{}", off.written());
        assert_eq!(
            off.written(),
            render(&rendered_telephony()).expect("render")
        );
    }

    #[test]
    fn the_compose_stack_passes_the_kernel_firewall_variable_defaulting_to_off() {
        let compose = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../deploy/docker-compose.telephony.yml"),
        )
        .expect("the telephony compose file");
        assert!(
            compose.contains(&format!(
                "{KERNEL_FIREWALL_VARIABLE}: ${{{KERNEL_FIREWALL_VARIABLE}:-off}}"
            )),
            "{KERNEL_FIREWALL_VARIABLE} is not passed into init-telephony"
        );
    }

    #[test]
    fn the_kernel_firewall_layer_turns_it_on_and_grants_siphon_sip_the_capability_it_needs() {
        let layer = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../deploy/docker-compose.kernel-firewall.yml"),
        )
        .expect("the kernel firewall compose layer");
        assert!(
            layer.contains(&format!(
                "{KERNEL_FIREWALL_VARIABLE}: ${{{KERNEL_FIREWALL_VARIABLE}:-on}}"
            )),
            "the layer does not turn the firewall on for init-telephony"
        );
        assert!(layer.contains("cap_add:"), "the layer grants no capability");
        assert!(
            layer.contains("- NET_ADMIN"),
            "the layer does not grant NET_ADMIN"
        );
    }

    #[test]
    fn the_file_is_left_alone_until_what_it_says_changes() {
        let scratch = Scratch::new("unchanged").with_secrets();
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                &Namespace::from_environment(),
                "192.0.2.10",
                proxy_cidrs(),
                Vec::new(),
                None,
                false,
                None,
                false,
                &NodeId::default(),
                &TeamsConfig::default(),
                &WhatsAppConfig::default(),
                &ArnaconConfig::default(),
                None,
                &RedisConfig::default(),
                &LogShipping::default(),
            ),
            Ok(Written::Created)
        );
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                &Namespace::from_environment(),
                "192.0.2.10",
                proxy_cidrs(),
                Vec::new(),
                None,
                false,
                None,
                false,
                &NodeId::default(),
                &TeamsConfig::default(),
                &WhatsAppConfig::default(),
                &ArnaconConfig::default(),
                None,
                &RedisConfig::default(),
                &LogShipping::default(),
            ),
            Ok(Written::Unchanged)
        );
        // A proxy recreated at another address is a change like any other, so the file follows it and
        // siphon-sip is restarted onto it rather than refusing the proxy's connections.
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                &Namespace::from_environment(),
                "192.0.2.10",
                vec!["198.51.100.9/32".to_owned()],
                Vec::new(),
                None,
                false,
                None,
                false,
                &NodeId::default(),
                &TeamsConfig::default(),
                &WhatsAppConfig::default(),
                &ArnaconConfig::default(),
                None,
                &RedisConfig::default(),
                &LogShipping::default(),
            ),
            Ok(Written::Replaced)
        );
        assert!(scratch.written().contains("198.51.100.9/32"));
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                &Namespace::from_environment(),
                "198.51.100.7",
                proxy_cidrs(),
                Vec::new(),
                None,
                false,
                None,
                false,
                &NodeId::default(),
                &TeamsConfig::default(),
                &WhatsAppConfig::default(),
                &ArnaconConfig::default(),
                None,
                &RedisConfig::default(),
                &LogShipping::default(),
            ),
            Ok(Written::Replaced)
        );
        assert!(scratch.written().contains("198.51.100.7"));
        assert!(!scratch.written().contains("192.0.2.10"));
        assert!(
            !scratch
                .config()
                .join(format!("{CONFIG_FILE}.partial"))
                .exists()
        );
    }

    #[test]
    fn a_missing_secret_stops_it_and_names_the_file() {
        let scratch = Scratch::new("missing");
        let error = init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            proxy_cidrs(),
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect_err("no secrets yet");
        assert!(error.contains("sip_auth_password"), "{error}");
        assert!(!scratch.config().join(CONFIG_FILE).exists());
    }

    #[test]
    fn an_address_siphon_sip_could_not_use_is_refused() {
        let scratch = Scratch::new("address").with_secrets();
        for address in ["", "   ", "192.0.2.10 198.51.100.7", "${HOSTNAME}"] {
            assert!(
                init(
                    &scratch.secrets(),
                    &scratch.config(),
                    &Namespace::from_environment(),
                    address,
                    proxy_cidrs(),
                    Vec::new(),
                    None,
                    false,
                    None,
                    false,
                    &NodeId::default(),
                    &TeamsConfig::default(),
                    &WhatsAppConfig::default(),
                    &ArnaconConfig::default(),
                    None,
                    &RedisConfig::default(),
                    &LogShipping::default(),
                )
                .is_err(),
                "{address:?}"
            );
        }
        assert!(!scratch.config().join(CONFIG_FILE).exists());
    }

    #[test]
    fn a_proxy_network_siphon_sip_would_refuse_stops_the_render() {
        let scratch = Scratch::new("proxy-network").with_secrets();
        let error = init(
            &scratch.secrets(),
            &scratch.config(),
            &Namespace::from_environment(),
            "192.0.2.10",
            vec!["192.0.2.7".to_owned()],
            Vec::new(),
            None,
            false,
            None,
            false,
            &NodeId::default(),
            &TeamsConfig::default(),
            &WhatsAppConfig::default(),
            &ArnaconConfig::default(),
            None,
            &RedisConfig::default(),
            &LogShipping::default(),
        )
        .expect_err("a bare address is not a CIDR");
        assert!(error.contains("192.0.2.7"), "{error}");
        assert!(!scratch.config().join(CONFIG_FILE).exists());
    }

    /// The header line the kernel writes, so a fixture is the file's real shape.
    const ROUTE_HEADER: &str =
        "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n";

    #[test]
    fn the_stacks_own_network_is_read_off_the_routing_table() {
        // A container on one bridge: the default route through the gateway, then the bridge itself.
        // Only the second is a network anything reaches this container over. Both columns are the
        // little-endian reading of the address bytes, which is how the kernel writes them.
        let table = format!(
            "{ROUTE_HEADER}\
             eth0\t00000000\t010200C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
             eth0\t000200C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n"
        );
        assert_eq!(attached_networks(&table), vec!["192.0.2.0/24"]);
    }

    #[test]
    fn loopback_and_gatewayed_routes_are_not_networks_a_proxy_reaches_over() {
        let table = format!(
            "{ROUTE_HEADER}\
             lo\t0000007F\t00000000\t0001\t0\t0\t0\t000000FF\t0\t0\t0\n\
             eth0\t00000000\t010200C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
             eth0\t006433C6\t020200C0\t0003\t0\t0\t0\t00FFFFFF\t0\t0\t0\n"
        );
        assert!(attached_networks(&table).is_empty());
    }

    #[test]
    fn every_network_the_stack_is_attached_to_is_named_once() {
        let table = format!(
            "{ROUTE_HEADER}\
             eth0\t000200C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n\
             eth1\t006433C6\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n\
             eth0\t000200C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n"
        );
        assert_eq!(
            attached_networks(&table),
            vec!["192.0.2.0/24", "198.51.100.0/24"]
        );
    }

    fn address(text: &str) -> IpAddr {
        text.parse().expect("an address")
    }

    fn never_resolves(_: &str) -> Result<Vec<IpAddr>, String> {
        Err("no such host".to_owned())
    }

    /// The bridge fixture: gateway 192.0.2.1 on 192.0.2.0/24, the proxy at 192.0.2.7.
    fn bridge_gateways() -> Vec<IpAddr> {
        let table = format!(
            "{ROUTE_HEADER}\
             eth0\t00000000\t010200C0\t0003\t0\t0\t0\t00000000\t0\t0\t0\n\
             eth0\t000200C0\t00000000\t0001\t0\t0\t0\t00FFFFFF\t0\t0\t0\n"
        );
        gateway_addresses(&table)
    }

    #[test]
    fn the_gateway_is_the_default_route_and_the_first_address_of_each_attached_network() {
        assert_eq!(bridge_gateways(), vec![address("192.0.2.1")]);
    }

    #[test]
    fn the_proxy_is_trusted_as_its_own_address_and_the_gateway_beside_it_is_not() {
        let gateways = bridge_gateways();
        let resolved = trusted_proxy_cidrs(None, Some("caddy"), &gateways, |name| {
            assert_eq!(name, "caddy");
            Ok(vec![address("192.0.2.7")])
        });
        assert_eq!(resolved, Ok(vec!["192.0.2.7/32".to_owned()]));
        // The subnet and the gateway are in no answer: the list is the proxy and only the proxy.
        let list = resolved.unwrap_or_default();
        assert!(!list.iter().any(|cidr| cidr.contains("192.0.2.1/")));
        assert!(!list.iter().any(|cidr| cidr.ends_with("/24")));
    }

    #[test]
    fn a_proxy_that_resolves_to_the_gateway_is_refused() {
        let error = trusted_proxy_cidrs(None, Some("caddy"), &bridge_gateways(), |_| {
            Ok(vec![address("192.0.2.1")])
        })
        .expect_err("the gateway is not the proxy");
        assert!(error.contains("gateway"), "{error}");
        let error = trusted_proxy_cidrs(
            Some("192.0.2.1/32".to_owned()),
            None,
            &bridge_gateways(),
            never_resolves,
        )
        .expect_err("a pinned gateway is not the proxy either");
        assert!(error.contains("gateway"), "{error}");
    }

    #[test]
    fn a_proxy_name_that_does_not_resolve_stops_the_render_and_never_falls_back_to_the_subnet() {
        let error = trusted_proxy_cidrs(None, Some("caddy"), &bridge_gateways(), never_resolves)
            .expect_err("an unresolvable proxy");
        assert!(
            error.contains("caddy") && error.contains("never used instead"),
            "{error}"
        );
        let error =
            trusted_proxy_cidrs(None, Some("caddy"), &bridge_gateways(), |_| Ok(Vec::new()))
                .expect_err("a name with no address");
        assert!(error.contains("no address"), "{error}");
    }

    #[test]
    fn a_pinned_list_holds_single_hosts_and_nothing_wider() {
        let pinned = |value: &str| {
            trusted_proxy_cidrs(
                Some(value.to_owned()),
                Some("caddy"),
                &bridge_gateways(),
                never_resolves,
            )
        };
        // The positive control: single hosts, both families, pass through (and win over the name).
        assert_eq!(
            pinned("192.0.2.7/32, 2001:db8::7/128"),
            Ok(vec![
                "192.0.2.7/32".to_owned(),
                "2001:db8::7/128".to_owned()
            ])
        );
        for subnet in [
            "192.0.2.0/24",
            "10.0.0.0/8",
            "0.0.0.0/0",
            "2001:db8::/64",
            "192.0.2.7/31",
        ] {
            let error = pinned(subnet).expect_err("a subnet is not the proxy");
            assert!(error.contains("not a single host"), "{subnet}: {error}");
        }
        let error = pinned("192.0.2.7").expect_err("a bare address");
        assert!(error.contains("not a CIDR"), "{error}");
        let error = pinned("0.0.0.0/32").expect_err("the unspecified address");
        assert!(error.contains("not a host"), "{error}");
    }

    #[test]
    fn the_tls_layer_alone_names_the_proxy_and_an_explicit_name_overrides_it() {
        assert_eq!(proxy_host(None, true), Some("caddy".to_owned()));
        assert_eq!(
            proxy_host(Some(" ".to_owned()), true),
            Some("caddy".to_owned())
        );
        assert_eq!(
            proxy_host(Some("edge".to_owned()), true),
            Some("edge".to_owned())
        );
        // Without the layer and without a name there is no proxy to wait for, and so no wait.
        assert_eq!(proxy_host(None, false), None);
        assert_eq!(proxy_host(Some(String::new()), false), None);
        assert_eq!(
            proxy_host(Some("edge".to_owned()), false),
            Some("edge".to_owned())
        );
    }

    #[test]
    fn a_deployment_without_a_proxy_trusts_only_its_own_loopback() {
        assert_eq!(
            trusted_proxy_cidrs(None, None, &bridge_gateways(), never_resolves),
            Ok(vec!["127.0.0.1/32".to_owned()])
        );
        // Blank is unset, as for every variable here.
        assert_eq!(
            trusted_proxy_cidrs(Some("  ".to_owned()), Some(" "), &[], never_resolves),
            Ok(vec!["127.0.0.1/32".to_owned()])
        );
    }

    #[test]
    fn a_proxy_with_two_addresses_is_trusted_at_each_and_a_repeat_once() {
        let resolved = trusted_proxy_cidrs(None, Some("caddy"), &[], |_| {
            Ok(vec![
                address("192.0.2.9"),
                address("192.0.2.7"),
                address("192.0.2.7"),
            ])
        });
        assert_eq!(
            resolved,
            Ok(vec!["192.0.2.7/32".to_owned(), "192.0.2.9/32".to_owned()])
        );
    }

    #[test]
    fn a_mask_that_is_not_a_prefix_is_not_turned_into_one() {
        // 255.0.255.0: the kernel does not write this, and rounding it to /8 or /24 would either refuse
        // the proxy or trust more than was asked for. Neither is a guess worth making.
        let table = format!(
            "{ROUTE_HEADER}\
             eth0\t000200C0\t00000000\t0001\t0\t0\t0\t00FF00FF\t0\t0\t0\n"
        );
        assert!(attached_networks(&table).is_empty());
    }

    #[test]
    fn the_registration_ceiling_is_the_default_unless_a_deployment_sets_one() {
        assert_eq!(registration_max_expires(None), Ok(300));
        assert_eq!(registration_max_expires(Some("  ".to_owned())), Ok(300));
        assert_eq!(registration_max_expires(Some("3600".to_owned())), Ok(3600));
        let refused = registration_max_expires(Some("1h".to_owned())).expect_err("not seconds");
        assert!(
            refused.contains("SIPHON_PBX_REGISTRATION_MAX_EXPIRES"),
            "{refused}"
        );
    }

    #[test]
    fn an_inbound_ceiling_is_a_whole_number_from_one_and_unset_or_blank_is_none() {
        let variable = INBOUND_MAX_CONCURRENT_CALLS_VARIABLE;
        assert_eq!(ceiling(variable, None), Ok(None));
        assert_eq!(ceiling(variable, Some("  ".to_owned())), Ok(None));
        assert_eq!(
            ceiling(variable, Some(" 250 ".to_owned())),
            Ok(std::num::NonZeroU32::new(250))
        );
        // A zero would render siphon-sip's unlimited, so it is refused with the variable named.
        let zero = ceiling(variable, Some("0".to_owned())).expect_err("zero");
        assert!(
            zero.contains(variable) && zero.contains("at least 1"),
            "{zero}"
        );
        for refused in ["-1", "ten", "2.5", "4294967296"] {
            let error = ceiling(variable, Some(refused.to_owned())).expect_err(refused);
            assert!(
                error.contains(variable) && error.contains("whole number"),
                "{error}"
            );
        }
    }
}
