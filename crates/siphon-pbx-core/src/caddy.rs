//! The TLS proxy's configuration, rendered by siphon-pbx, and loading it into a running Caddy.
//!
//! Caddy terminates HTTPS for the web interface and SIP over TLS for phones (`deploy/docker-compose.tls.yml`).
//! Its Caddyfile used to be a static file in the repository. It is rendered here instead, so that what a
//! deployment configures in siphon-pbx can reach the proxy: `siphon-pbx init-proxy` writes the render onto
//! a volume before Caddy starts, and [`apply`] (`siphon-pbx proxy apply`) loads a fresh render into the
//! running Caddy and then writes it there too, so a restarted Caddy starts on the same configuration.
//!
//! What a deployment configures is its address rules ([`crate::proxy_rules`]): with none, the render is the
//! same for every deployment, and the file `deploy/caddy/Caddyfile` in the repository is that render, held
//! equal to it by a test. Rules add matchers to the HTTPS site (a refused address is answered `403` there)
//! and to the SIP over TLS route (a refused connection is closed before its handshake), and nothing else. A
//! rate limit puts the site's handling in a `route`, with the limit between the refusals and the proxy to
//! siphon-pbx (an address over it is answered `429` with `Retry-After`); SIP over TLS is not limited.
//!
//! Loading goes through Caddy's admin API, `POST /load` with the Caddyfile as `text/caddyfile`. The API
//! listens on a unix socket on the same volume and on no network ([`ADMIN_SOCKET_FILE`]). Caddy adapts and
//! validates a posted file before it touches the running configuration, so a refused load leaves the proxy
//! serving exactly what it served before; [`apply`] then writes nothing and reports Caddy's reason. A load
//! replaces the whole configuration, the admin option included, which is why the render always restates
//! where the API listens: a file without it would bring the API back up on `localhost:2019`.
//!
//! The volume is shared by two containers running as two different users: Caddy as root, without
//! `CAP_DAC_OVERRIDE`, and siphon-pbx as uid 10001. Neither can read the other's files by being root or by
//! owning them, so access goes through one group, [`PROXY_GROUP`], which both containers are given
//! (`group_add`). init-proxy makes the directory that group's with the setgid bit, so the socket Caddy
//! creates and the files siphon-pbx writes inherit it, and the socket's mode ([`ADMIN_SOCKET_MODE`]) and the
//! file's ([`CONFIG_FILE_MODE`]) open them to the group alone. Nothing is world-readable or world-writable,
//! which matters once the render carries a DNS provider's credentials.

use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::Deserialize;

use crate::hostnames::Hostname;
use crate::https::{self, Limits, Request};
use crate::proxy_rules::{AddressRules, RateLimit};
use crate::trunks::SourceNetwork;
use crate::wildcard_certificate::{DnsProvider, Wildcard};

/// The rendered file, inside the proxy directory. Caddy is started with it (`--config`).
pub const CONFIG_FILE: &str = "Caddyfile";

/// The admin API's socket, inside the proxy directory.
pub const ADMIN_SOCKET_FILE: &str = "admin.sock";

/// The group the proxy directory, its socket and its files belong to, which Caddy and siphon-pbx are both
/// given in `deploy/docker-compose.tls.yml`. Numeric, because no image names it; 10001 is siphon-pbx's own
/// uid, which no other account in either image uses as a group.
pub const PROXY_GROUP: u32 = 10001;

/// The proxy directory: the owner (root, Caddy) and the group, with the setgid bit so what is created in it
/// takes the group.
pub const DIRECTORY_MODE: u32 = 0o2770;

/// The rendered file: written by its owner, read by the group.
pub const CONFIG_FILE_MODE: u32 = 0o640;

/// The admin socket, as the render asks Caddy to set it: the owner and the group may connect, which for a
/// unix socket needs write permission.
pub const ADMIN_SOCKET_MODE: u32 = 0o660;

/// The URL a load is sent to: `/load`, Caddy's route for replacing its whole configuration. The host is never connected to: the request goes down the socket, and Caddy
/// skips its Host check on one. It names what answers, for the `Host` header and nothing else.
const LOAD_URL: &str = "http://caddy-admin/load";

/// How long Caddy has to adapt, validate and switch to a render. It is local and the file is small; a load
/// that takes longer than this is something wrong with Caddy, not a reason to wait.
const LOAD_DEADLINE: Duration = Duration::from_secs(30);

/// The largest answer read. Caddy answers a load with nothing, or with one error.
const MAX_ANSWER_BYTES: usize = 64 * 1024;

/// The most of Caddy's reason kept in an error, so a page-long answer does not become a page-long log line.
const MAX_REASON_CHARS: usize = 2000;

/// What went wrong rendering, writing or loading the proxy's configuration.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProxyError {
    /// The proxy directory is not one the render can name.
    #[error("{0}")]
    Directory(String),
    /// Caddy answered the load, and refused it. It is still on the configuration it had.
    #[error("Caddy refused the configuration ({status}) and kept the one it had: {reason}")]
    Refused { status: u16, reason: String },
    /// Nothing answered on the admin socket, or the exchange failed.
    #[error("Caddy's admin API could not be reached: {0}")]
    Unreachable(String),
    /// The rendered file could not be written.
    #[error("{0}")]
    Write(String),
}

/// The directory the proxy's configuration and admin socket live in: the volume siphon-pbx and Caddy share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyDirectory {
    path: PathBuf,
}

impl ProxyDirectory {
    /// `path`, once it is known to be something the render can write into a Caddyfile: an absolute path
    /// of letters, digits and `/._-`, so it is one Caddyfile token and needs no quoting.
    pub fn new(path: impl Into<PathBuf>) -> Result<Self, ProxyError> {
        let path = path.into();
        let text = path.to_str().ok_or_else(|| {
            ProxyError::Directory(format!(
                "the proxy directory {} is not UTF-8",
                path.display()
            ))
        })?;
        let plain = text.chars().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, '/' | '.' | '_' | '-')
        });
        if !path.is_absolute() || !plain || text.split('/').any(|part| part == "..") {
            return Err(ProxyError::Directory(format!(
                "the proxy directory must be an absolute path of letters, digits and /._- only, not {text:?}"
            )));
        }
        Ok(Self { path })
    }

    /// The directory itself.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The rendered Caddyfile.
    pub fn config_file(&self) -> PathBuf {
        self.path.join(CONFIG_FILE)
    }

    /// The admin API's socket.
    pub fn admin_socket(&self) -> PathBuf {
        self.path.join(ADMIN_SOCKET_FILE)
    }
}

/// Where Caddy keeps its certificates, their keys, its ACME account and the locks around issuing them.
///
/// The render only says which storage, never how to reach it: the Postgres connection string, which holds
/// a password, is in Caddy's own environment as [`STORAGE_DSN_VARIABLE`] and the render names it by an
/// `{env.*}` placeholder, which Caddy resolves when the storage starts. So siphon-pbx, init-proxy and the
/// rendered file never hold the password, and neither does the `autosave.json` Caddy writes from the file
/// (a `{$*}` placeholder would be substituted at adapt time and land there).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CertificateStorage {
    /// Caddy's own data volume (Caddy's `file_system` storage), which one node alone uses. The default,
    /// and what a render without a `storage` option means.
    #[default]
    FileSystem,
    /// Postgres, through caddy-siphon's `caddy.storage.postgresql` module, which every node serving the
    /// same names shares: a certificate is issued once and served by all, and an ACME challenge is
    /// answered by whichever node the authority reaches.
    Postgresql,
}

impl CertificateStorage {
    /// `text` as a storage: Caddy's own name for it. Blank is the default. Anything else is refused, and the
    /// refusal does not repeat it, since a connection string put here by mistake carries a password.
    pub fn parse(text: &str) -> Result<Self, String> {
        match text.trim() {
            "" | "file_system" => Ok(Self::FileSystem),
            "postgresql" => Ok(Self::Postgresql),
            _ => Err(format!(
                "it must be file_system or postgresql (the value is not repeated here, in case it is a \
                 connection string: the connection string goes in Caddy's own environment, as \
                 {STORAGE_DSN_VARIABLE})"
            )),
        }
    }
}

/// The variable in Caddy's environment that holds the Postgres connection string for
/// [`CertificateStorage::Postgresql`].
pub const STORAGE_DSN_VARIABLE: &str = "CADDY_STORAGE_DSN";

/// Which kind of authority the proxy issues certificates from, as far as the render has to know it:
/// `SIPHON_PBX_CERTIFICATE_ISSUER`, which Caddy itself reads as its `cert_issuer`, said in the one way that
/// changes what is rendered. The wildcard certificate's site names its own issuer, so it has to restate the
/// deployment's: an ACME authority with the DNS provider for its challenge, or Caddy's own authority, which
/// needs no challenge and takes no DNS provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CertificateIssuer {
    /// An ACME authority: `acme` (Let's Encrypt), the default, or `acme` with another directory, such as a
    /// staging one. The wildcard is issued by a DNS-01 challenge through the configured provider.
    #[default]
    Acme,
    /// Caddy's own authority (`internal`), for a closed network. The wildcard is issued by it, and the DNS
    /// provider is not used.
    Internal,
}

impl CertificateIssuer {
    /// The issuer the value of `SIPHON_PBX_CERTIFICATE_ISSUER` names: `internal` is Caddy's own authority,
    /// and anything else (blank, `acme` or `acme <directory>`) an ACME one, which is what Caddy makes of it.
    pub fn classify(text: &str) -> Self {
        match text.split_whitespace().next() {
            Some("internal") => Self::Internal,
            _ => Self::Acme,
        }
    }
}

/// The port siphon-sip's Arnacon app listener serves plain HTTP on, which this proxy carries the Arnacon
/// domain's HTTPS to. Never published: the proxy is its one client.
pub const ARNACON_UPSTREAM_PORT: u16 = 9443;

/// What this node's sites serve beyond what every node's do: `turns:` on organisation hosts, and the Arnacon
/// app listener's domain. The default is neither, which renders exactly what a node without them always had.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NodeSites<'a> {
    /// Serve `turns:` on every organisation's own host (`SIPHON_PBX_TURN_TLS`). See [`render_serving_turns`].
    pub turns: bool,
    /// The Arnacon app listener's domain, when this deployment is an Arnacon endpoint: every request for it
    /// goes to siphon-sip's app listener on [`ARNACON_UPSTREAM_PORT`], and nothing else does.
    pub arnacon: Option<&'a Hostname>,
}

/// The proxy's Caddyfile, for the proxy directory `directory`, enforcing `rules`, serving `wildcard` when
/// the deployment has one, with the console served at `console` (which only the console-only list is
/// rendered against), keeping certificates in `storage`, issuing them from `issuer`.
pub fn render(
    directory: &ProxyDirectory,
    rules: &AddressRules,
    wildcard: Option<&Wildcard>,
    console: &Hostname,
    storage: CertificateStorage,
    issuer: CertificateIssuer,
) -> String {
    render_serving_turns(
        directory,
        rules,
        wildcard,
        console,
        storage,
        issuer,
        NodeSites::default(),
    )
}

/// [`render`] for a node whose sites serve more ([`NodeSites`]). With `turns` set, a layer4 server owns 443
/// (`SIPHON_PBX_TURN_TLS`): it terminates the TLS with the host's own certificate, hands a TURN stream to
/// siphon-rtp, and sends everything else, with the client's address in a PROXY header, to the HTTPS site, which
/// is then a plain HTTP one on loopback. With `arnacon` set, the site sends the Arnacon domain to siphon-sip's
/// app listener. Without either the render is exactly what it was.
pub fn render_serving_turns(
    directory: &ProxyDirectory,
    rules: &AddressRules,
    wildcard: Option<&Wildcard>,
    console: &Hostname,
    storage: CertificateStorage,
    issuer: CertificateIssuer,
    node: NodeSites<'_>,
) -> String {
    let turns = node.turns;
    let carries_credentials = wildcard.is_some() && issuer == CertificateIssuer::Acme;
    let mut out = String::new();
    out.push_str(HEADER);
    out.push_str("{\n");
    out.push_str(CERTIFICATES);
    if turns {
        out.push_str(TURNS_GLOBALS);
    }
    out.push_str(storage_option(storage));
    if carries_credentials {
        out.push_str(NO_AUTOSAVE);
    }
    out.push_str(ADMIN_COMMENT);
    out.push_str(&admin_line(directory));
    out.push_str(SIP_TLS_OPEN);
    out.push_str(&sip_tls_refusals(rules));
    out.push_str(SIP_TLS_ROUTE);
    if turns {
        out.push_str(&turns_server(rules));
    }
    out.push_str(LAYER4_CLOSE);
    out.push_str("}\n\n");
    if turns {
        out.push_str(&turns_sites(rules, wildcard, console, issuer, node.arnacon));
        return out;
    }
    out.push_str(SITE_OPEN);
    out.push_str(&site_body(rules, console, node.arnacon));
    if let Some(wildcard) = wildcard {
        out.push('\n');
        out.push_str(&wildcard_site(wildcard, issuer));
        out.push_str(&site_body(rules, console, node.arnacon));
    }
    out
}

/// What every HTTPS site does with a request once its certificate is settled, through to the site's closing
/// brace: the refusals, the rate limit and the proxy to siphon-pbx. The on-demand site and the wildcard's
/// share it, so a name served by either is refused, limited and proxied the same way.
fn site_body(rules: &AddressRules, console: &Hostname, arnacon: Option<&Hostname>) -> String {
    let mut out = String::new();
    let arnacon = arnacon.map(arnacon_site).unwrap_or_default();
    match rules.rate_limit {
        None => {
            out.push_str(SITE_INTERNAL_REFUSAL);
            out.push_str(&site_refusals(rules, console));
            out.push_str(&arnacon);
            out.push_str(SITE_WEBSOCKET);
            out.push_str(SITE_PROXY);
        }
        // The rate limit's own place in Caddy's order of directives is ahead of `respond`, so outside a route
        // it would count, and answer, an address the rules refuse. In a route the written order holds: the
        // refusals, then the limit, then the proxy.
        Some(limit) => {
            out.push_str(SITE_ROUTE_COMMENT);
            out.push_str("\troute {\n");
            out.push_str(&indented(SITE_INTERNAL_REFUSAL));
            out.push_str(&indented(&site_refusals(rules, console)));
            out.push_str(&indented(&rate_limit_block(limit)));
            out.push_str(&indented(&arnacon));
            out.push_str(&indented(SITE_WEBSOCKET));
            out.push_str(&indented(SITE_PROXY));
            out.push_str("\t}\n");
        }
    }
    out.push_str(SITE_CLOSE);
    out
}

/// The Arnacon domain's handler: every request for `domain` goes to siphon-sip's app listener, so none
/// reaches the WebSocket's or siphon-pbx's handler. A `route`, written ahead of the WebSocket's own: Caddy runs
/// `route`s in the order written but ahead of a bare `reverse_proxy`, so this is the first handler either
/// way. After the refusals and the limit, which apply to an app as to anyone.
fn arnacon_site(domain: &Hostname) -> String {
    format!(
        "\t# The Arnacon app listener's domain (SIPHON_PBX_ARNACON_DOMAIN): every request for it is siphon-sip's\n\t# app listener's, in plain HTTP on the stack's network, and nothing else goes there.\n\t@arnacon host {domain}\n\troute @arnacon {{\n\t\treverse_proxy siphon-pbx:{ARNACON_UPSTREAM_PORT}\n\t}}\n",
        domain = domain.as_str()
    )
}

/// The wildcard certificate's site, up to where it handles a request: its address, `*.<base>`, and its
/// `tls`, which names the deployment's issuer. With an ACME issuer the DNS provider and its credentials go
/// in the issuer's `dns` option; with Caddy's own authority there is no challenge and they are not rendered.
fn wildcard_site(wildcard: &Wildcard, issuer: CertificateIssuer) -> String {
    let mut out = String::new();
    out.push_str(WILDCARD_COMMENT);
    out.push_str(&format!("{} {{\n\ttls {{\n", wildcard.site()));
    match issuer {
        CertificateIssuer::Internal => {
            out.push_str(WILDCARD_INTERNAL_COMMENT);
            out.push_str("\t\tissuer internal\n");
        }
        CertificateIssuer::Acme => {
            out.push_str("\t\tissuer {$SIPHON_PBX_CERTIFICATE_ISSUER:acme} {\n");
            out.push_str(&dns_option(&wildcard.provider));
            out.push_str("\t\t}\n");
        }
    }
    out.push_str("\t}\n");
    out
}

/// The ACME issuer's `dns` option for `provider`. Every value was checked to be one plain Caddyfile token
/// of the provider's own form before it was stored ([`crate::wildcard_certificate`]), so none needs quoting
/// and none can be read as a placeholder or another directive.
fn dns_option(provider: &DnsProvider) -> String {
    let mut lines = Vec::new();
    let name = match provider {
        DnsProvider::Route53 {
            region,
            access_key_id,
            secret_access_key,
            hosted_zone_id,
        } => {
            lines.push(format!("region {region}"));
            lines.push(format!("access_key_id {access_key_id}"));
            lines.push(format!("secret_access_key {}", secret_access_key.expose()));
            if let Some(zone) = hosted_zone_id {
                lines.push(format!("hosted_zone_id {zone}"));
            }
            "route53"
        }
        DnsProvider::Cloudflare {
            api_token,
            zone_token,
        } => {
            lines.push(format!("api_token {}", api_token.expose()));
            if let Some(zone) = zone_token {
                lines.push(format!("zone_token {}", zone.expose()));
            }
            "cloudflare"
        }
    };
    let mut out = format!("\t\t\tdns {name} {{\n");
    for line in lines {
        out.push_str(&format!("\t\t\t\t{line}\n"));
    }
    out.push_str("\t\t\t}\n");
    out
}

/// The name of the rate limit's zone. Caddy keeps a zone's counts across loads by its name, so a limit
/// changed in the console keeps counting what each address already sent.
pub const RATE_LIMIT_ZONE: &str = "per_address";

/// The prefix an IPv6 address is counted under: one subscriber is given a /64, and could otherwise send from
/// a new address for every request.
pub const RATE_LIMIT_IPV6_PREFIX: u8 = 64;

/// The site's `rate_limit` handler for `limit`, keyed by the address that connected (`{remote_host}`: Caddy
/// trusts no proxy in front of it, so that is the client's own).
fn rate_limit_block(limit: RateLimit) -> String {
    format!(
        "{RATE_LIMIT_COMMENT}\trate_limit {{\n\t\tzone {RATE_LIMIT_ZONE} {{\n\t\t\tkey {{remote_host}}\n\t\t\tevents {}\n\t\t\twindow {}s\n\t\t\tipv6_prefix {RATE_LIMIT_IPV6_PREFIX}\n\t\t}}\n\t}}\n",
        limit.events, limit.window_seconds
    )
}

/// `text` one tab further in, line by line.
fn indented(text: &str) -> String {
    text.lines()
        .map(|line| {
            if line.is_empty() {
                "\n".to_owned()
            } else {
                format!("\t{line}\n")
            }
        })
        .collect()
}

/// What a refused request is answered with on the HTTPS site, after its `403`. Plain text from the proxy:
/// a page of siphon-pbx's would have to come from siphon-pbx, which a refused address must not reach. No
/// braces, which the Caddyfile would read as a placeholder.
pub const REFUSED_BODY: &str =
    "This service is not available from the address you are connecting from.";

/// `networks` as matcher arguments: each in CIDR form, which is one Caddyfile token.
fn ranges(networks: &[SourceNetwork]) -> String {
    networks
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" ")
}

/// The matchers and the route that close a connection the deployment's rules refuse on 5061, ahead of the
/// route that serves it. Nothing for rules that name no deployment-wide network: the console-only list is
/// the web console's, and SIP never reaches it.
fn sip_tls_refusals(rules: &AddressRules) -> String {
    let mut out = String::new();
    let mut matchers = Vec::new();
    if !rules.deny.is_empty() {
        out.push_str(&format!(
            "\t\t\t@address_denied remote_ip {}\n",
            ranges(&rules.deny)
        ));
        matchers.push("@address_denied");
    }
    if !rules.allow.is_empty() {
        out.push_str(&format!(
            "\t\t\t@address_not_allowed not remote_ip {}\n",
            ranges(&rules.allow)
        ));
        matchers.push("@address_not_allowed");
    }
    if matchers.is_empty() {
        return String::new();
    }
    format!(
        "{SIP_TLS_REFUSALS_COMMENT}{out}\t\t\troute {} {{\n\t\t\t\tclose\n\t\t\t}}\n",
        matchers.join(" ")
    )
}

/// The host matcher's argument for the console: a bracketed IPv6 address is matched without its brackets,
/// since that is how Caddy compares a request's host.
fn console_host(console: &Hostname) -> &str {
    let host = console.as_str();
    host.strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(host)
}

/// The matchers that answer a request the rules refuse with `403` on the HTTPS site, ahead of the proxy to
/// siphon-pbx. Nothing for no rules, so the default render is unchanged.
fn site_refusals(rules: &AddressRules, console: &Hostname) -> String {
    if !rules.refuses_addresses() {
        return String::new();
    }
    let respond = |matcher: &str| format!("\trespond @{matcher} \"{REFUSED_BODY}\" 403\n");
    let mut out = SITE_REFUSALS_COMMENT.to_owned();
    if !rules.deny.is_empty() {
        out.push_str(&format!(
            "\t@address_denied remote_ip {}\n",
            ranges(&rules.deny)
        ));
        out.push_str(&respond("address_denied"));
    }
    if !rules.allow.is_empty() {
        out.push_str(&format!(
            "\t@address_not_allowed not remote_ip {}\n",
            ranges(&rules.allow)
        ));
        out.push_str(&respond("address_not_allowed"));
    }
    if !rules.console_allow.is_empty() {
        out.push_str(&format!(
            "\t@console_address_not_allowed {{\n\t\thost {}\n\t\tnot remote_ip {}\n\t}}\n",
            console_host(console),
            ranges(&rules.console_allow)
        ));
        out.push_str(&respond("console_address_not_allowed"));
    }
    out
}

/// Where the plain HTTP site listens when 443 is layer4's: loopback only, and never published.
pub const TURNS_HTTP_PORT: u16 = 8480;

/// The port of the anchors that hold the certificate policies, which nothing connects to.
const TURNS_ANCHOR_PORT: u16 = 8444;

/// Where the anchors listen: loopback, so nothing outside the machine reaches them.
///
/// It must be a TCP address. Caddy copies a site's `bind` into its ACME issuer as the address the HTTP-01 and
/// TLS-ALPN-01 solvers listen on, and certmagic only falls back to the server already holding a port when its
/// own listen fails with "address already in use". On 127.0.0.1 it does (port 80's site and layer4's 443 hold
/// both ports on every interface), so those servers answer the challenges. A unix socket here, which this once
/// was, made the listen a host lookup that fails: every challenge failed and no new name got a certificate.
const TURNS_ANCHOR_BIND: &str = "127.0.0.1";

/// The global options for a node that serves `turns:`: the plain site takes the PROXY header layer4 writes (and
/// from loopback only), speaks HTTP/1.1 and h2c, and Caddy's own redirect from 80 is replaced by the explicit one in
/// [`turns_sites`], because the automatic one would send a browser to the port of the anchor.
const TURNS_GLOBALS: &str = r#"	auto_https disable_redirects
	servers 127.0.0.1:8480 {
		protocols h1 h2c
		listener_wrappers {
			proxy_protocol {
				allow 127.0.0.0/8
			}
		}
	}
"#;

/// The layer4 server on 443 of a node that serves `turns:`, with the deployment's refusals for the TURN stream.
///
/// Why this shape. A TURN client opens TLS to the organisation's own host, the same host and port its WebSocket
/// uses, and the first thing it says inside the TLS is a STUN message: a browser on a network that lets out only
/// 443 can reach the relay with no other name and no other certificate. Only after the TLS is terminated can
/// that be told from HTTP, so layer4 owns 443 and terminates it with the host's own certificate (issued on
/// demand through the same gate as before; ALPN offers h2 and http/1.1). The first eight bytes tell a STUN
/// message from anything else: type and length (the first byte is 0 or 1), then the magic cookie 0x2112A442
/// (RFC 8489), whose third byte is not valid UTF-8, hence the `.`. No `{n}` quantifier: Caddy reads
/// `{...}` in a pattern as a placeholder and empties it. A TURN client's first message is always STUN (an
/// Allocate), so the connection is decided by it; ChannelData only comes after.
///
/// STUN goes to siphon-rtp's TURN TCP listener, in the clear, behind a PROXY v2 header naming the browser: siphon-rtp
/// 0.30.3 reads it from the proxy's address only (`--turn-proxy-protocol-from`, which the compose layers set to the
/// proxy's one address), so the allocation, its nonce binding, its limits and its logs are the browser's own and not
/// every browser's as this proxy. Everything else goes to the plain site, with a PROXY v2 header naming the client
/// as well, so the rules' addresses, the rate limit and the logs see who connected.
fn turns_server(rules: &AddressRules) -> String {
    let stun = r"regexp `(?s)^[\x00\x01]...\x21\x12.\x42` 8";
    let mut matchers = String::new();
    let mut routes = String::new();
    // A refusal is scoped to the STUN stream: the site answers a refused address its own `403`.
    if !rules.deny.is_empty() {
        matchers.push_str(&format!(
            "\t\t\t\t\t@stun_address_denied {{\n\t\t\t\t\t\t{stun}\n\t\t\t\t\t\tremote_ip {}\n\t\t\t\t\t}}\n",
            ranges(&rules.deny)
        ));
        routes.push_str("\t\t\t\t\troute @stun_address_denied {\n\t\t\t\t\t\tclose\n\t\t\t\t\t}\n");
    }
    if !rules.allow.is_empty() {
        matchers.push_str(&format!(
            "\t\t\t\t\t@stun_address_not_allowed {{\n\t\t\t\t\t\t{stun}\n\t\t\t\t\t\tnot remote_ip {}\n\t\t\t\t\t}}\n",
            ranges(&rules.allow)
        ));
        routes.push_str(
            "\t\t\t\t\troute @stun_address_not_allowed {\n\t\t\t\t\t\tclose\n\t\t\t\t\t}\n",
        );
    }
    format!(
        "{TURNS_COMMENT}\t\t:443 {{\n\t\t\troute {{\n\t\t\t\ttls {{\n\t\t\t\t\tconnection_policy {{\n\t\t\t\t\t\talpn h2 http/1.1\n\t\t\t\t\t}}\n\t\t\t\t}}\n\t\t\t\tsubroute {{\n{matchers}\t\t\t\t\t@stun {stun}\n{routes}\t\t\t\t\troute @stun {{\n\t\t\t\t\t\tproxy {{\n\t\t\t\t\t\t\tproxy_protocol v2\n\t\t\t\t\t\t\tupstream {{$SIPHON_PBX_TURN_TLS_UPSTREAM:siphon-pbx:3478}}\n\t\t\t\t\t\t}}\n\t\t\t\t\t}}\n\t\t\t\t\troute {{\n\t\t\t\t\t\tproxy {{\n\t\t\t\t\t\t\tproxy_protocol v2\n\t\t\t\t\t\t\tupstream 127.0.0.1:{TURNS_HTTP_PORT}\n\t\t\t\t\t\t}}\n\t\t\t\t\t}}\n\t\t\t\t}}\n\t\t\t}}\n\t\t}}\n"
    )
}

/// What the 443 server is, in the file.
const TURNS_COMMENT: &str = r#"	# HTTPS and TURN over TLS (`turns:`) on 443 (docker-compose.turns.yml). This server owns 443: it terminates
	# the TLS with the name's own certificate, tells a TURN stream from HTTP by its first bytes, and sends the
	# rest to the plain site below, on loopback, with a PROXY v2 header naming the client. See siphon-pbx's
	# caddy module for why, and for the PROXY v2 header on the hop to siphon-rtp.
"#;

/// The sites of a node that serves `turns:`: the plain one every request is handled by, the anchors that carry
/// the TLS policies layer4 terminates with (nothing connects to them), and the redirect from 80.
fn turns_sites(
    rules: &AddressRules,
    wildcard: Option<&Wildcard>,
    console: &Hostname,
    issuer: CertificateIssuer,
    arnacon: Option<&Hostname>,
) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "# The site every HTTP request on 443 is handled by: plain HTTP on loopback, reached through the layer4\n# server above, which writes the PROXY header that gives it the client's address.\nhttp://:{TURNS_HTTP_PORT} {{\n\tbind 127.0.0.1\n"
    ));
    out.push_str(&site_body(rules, console, arnacon));
    out.push_str(&format!(
        "\n# What layer4's certificates are issued by: a policy for any name, on demand, behind the same ask as ever.\n# Nothing connects to this site; it exists so the policy does.\nhttps://:{TURNS_ANCHOR_PORT} {{\n\tbind {TURNS_ANCHOR_BIND}\n\ttls {{\n\t\ton_demand\n\t}}\n\trespond 421\n}}\n"
    ));
    if let Some(wildcard) = wildcard {
        out.push('\n');
        out.push_str(&wildcard_anchor(wildcard, issuer));
    }
    out.push_str(
        "\n# Port 80 sends a browser to HTTPS, as Caddy's own redirect does when it serves 443 itself; the\n# ACME HTTP challenge is answered here too.\nhttp:// {\n\tredir https://{host}{uri} 308\n}\n",
    );
    out
}

/// The wildcard certificate's anchor: the site that makes Caddy obtain and keep it, and nothing more.
fn wildcard_anchor(wildcard: &Wildcard, issuer: CertificateIssuer) -> String {
    let site = wildcard_site(wildcard, issuer);
    // wildcard_site opens the site at its address; the anchor keeps it off 443 and on loopback.
    let anchored = site.replacen(
        &format!("{} {{\n", wildcard.site()),
        &format!(
            "https://{}:{TURNS_ANCHOR_PORT} {{\n\tbind {TURNS_ANCHOR_BIND}\n",
            wildcard.site()
        ),
        1,
    );
    format!("{anchored}\trespond 421\n}}\n")
}

/// The global `storage` option for `storage`: nothing for Caddy's own data volume, so the default render
/// is unchanged.
fn storage_option(storage: CertificateStorage) -> &'static str {
    match storage {
        CertificateStorage::FileSystem => "",
        CertificateStorage::Postgresql => POSTGRESQL_STORAGE,
    }
}

/// The global `admin` option: the API on the directory's socket, at [`ADMIN_SOCKET_MODE`].
fn admin_line(directory: &ProxyDirectory) -> String {
    format!(
        "\tadmin unix/{}|{ADMIN_SOCKET_MODE:04o}\n",
        directory.admin_socket().display()
    )
}

/// What became of the rendered file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Created,
    Replaced,
    Unchanged,
}

/// Write `rendered` as the directory's Caddyfile, unless it already says exactly that.
///
/// Written beside it and renamed over it, so a Caddy starting at that moment never reads half a file. The
/// new file is [`CONFIG_FILE_MODE`]; its group is the directory's, by the setgid bit init-proxy set.
pub fn write(directory: &ProxyDirectory, rendered: &str) -> Result<Written, ProxyError> {
    let path = directory.config_file();
    let written = match std::fs::read_to_string(&path) {
        Ok(existing) if existing == rendered => return Ok(Written::Unchanged),
        Ok(_) => Written::Replaced,
        Err(error) if error.kind() == ErrorKind::NotFound => Written::Created,
        Err(error) => {
            return Err(ProxyError::Write(format!(
                "cannot read {}: {error}",
                path.display()
            )));
        }
    };
    let partial = directory.path().join(format!("{CONFIG_FILE}.partial"));
    match std::fs::remove_file(&partial) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => {
            return Err(ProxyError::Write(format!(
                "cannot remove {}: {error}",
                partial.display()
            )));
        }
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(CONFIG_FILE_MODE);
    }
    let mut file = options.open(&partial).map_err(|error| {
        ProxyError::Write(format!("cannot create {}: {error}", partial.display()))
    })?;
    file.write_all(rendered.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| {
            ProxyError::Write(format!("cannot write {}: {error}", partial.display()))
        })?;
    std::fs::rename(&partial, &path).map_err(|error| {
        ProxyError::Write(format!(
            "cannot move {} into place: {error}",
            path.display()
        ))
    })?;
    Ok(written)
}

/// What a refusal says in place of a secret it repeated.
pub const REDACTED: &str = "[a credential, not repeated here]";

/// `error` with every one of `secrets` taken out of it. Caddy's answer to a load quotes what it refused, and a
/// DNS provider plugin may quote a credential in it (Cloudflare's does, for a token it finds malformed), so
/// the reason is cleaned before it is logged or answered to anyone.
pub fn redact(error: ProxyError, secrets: &[&str]) -> ProxyError {
    let clean = |text: String| cleaned(text, secrets);
    match error {
        ProxyError::Refused { status, reason } => ProxyError::Refused {
            status,
            reason: clean(reason),
        },
        ProxyError::Unreachable(reason) => ProxyError::Unreachable(clean(reason)),
        ProxyError::Directory(reason) => ProxyError::Directory(clean(reason)),
        ProxyError::Write(reason) => ProxyError::Write(clean(reason)),
    }
}

/// `text` with every one of `secrets` replaced by [`REDACTED`].
fn cleaned(mut text: String, secrets: &[&str]) -> String {
    for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
        text = text.replace(secret, REDACTED);
    }
    text
}

/// Post `caddyfile` to the Caddy listening on `socket`, as its whole new configuration.
///
/// `Ok` is Caddy's `200`: it adapted the file, validated it and is running it (or was already running
/// exactly that). Anything else is an error carrying Caddy's own reason, and Caddy is still on what it had.
/// The reason is Caddy's own words: a render that carries credentials is loaded with [`load_carrying`].
pub async fn load(socket: &Path, caddyfile: &str) -> Result<(), ProxyError> {
    load_carrying(socket, caddyfile, &[]).await
}

/// [`load`] for a render that carries `secrets`: Caddy's reason is cleaned of them before it is cut to
/// length, so a credential the cut falls inside is not left half there.
pub async fn load_carrying(
    socket: &Path,
    caddyfile: &str,
    secrets: &[&str],
) -> Result<(), ProxyError> {
    let request = Request::post(LOAD_URL, "text/caddyfile", caddyfile.as_bytes().to_vec())
        .map_err(|error| ProxyError::Unreachable(error.to_string()))?;
    let response = https::send_over_unix(
        socket,
        request,
        Limits {
            deadline: LOAD_DEADLINE,
            max_response_bytes: MAX_ANSWER_BYTES,
        },
    )
    .await
    .map_err(|error| ProxyError::Unreachable(error.to_string()))?;
    if response.status == 200 {
        Ok(())
    } else {
        Err(ProxyError::Refused {
            status: response.status,
            reason: reason_in(&response.body, secrets),
        })
    }
}

/// Caddy's `error`, from an answer that is not a success; the text itself when it is not Caddy's JSON.
fn reason_in(body: &[u8], secrets: &[&str]) -> String {
    #[derive(Deserialize)]
    struct Problem {
        error: String,
    }
    let reason = match serde_json::from_slice::<Problem>(body) {
        Ok(problem) => problem.error,
        Err(_) => String::from_utf8_lossy(body).trim().to_owned(),
    };
    let reason = cleaned(reason, secrets);
    if reason.is_empty() {
        return "it gave no reason".to_owned();
    }
    match reason.char_indices().nth(MAX_REASON_CHARS) {
        Some((cut, _)) => format!("{}...", &reason[..cut]),
        None => reason,
    }
}

/// Render the proxy's configuration for `rules`, `wildcard`, `storage` and `issuer`, load it into the
/// running Caddy, and write it to the directory.
///
/// Loaded first and written only once Caddy has taken it: a render Caddy refuses must not be left as the
/// file a restarted Caddy would start on, or the refusal would become an outage at the next restart. A
/// refusal or an unreachable Caddy is logged here with `error!` as well as returned, because the caller of
/// this is not always a person watching a terminal. Either way it is cleaned of the wildcard's credentials
/// first ([`redact`]), and nothing here ever logs the render itself, which carries them.
pub async fn apply(
    directory: &ProxyDirectory,
    rules: &AddressRules,
    wildcard: Option<&Wildcard>,
    console: &Hostname,
    storage: CertificateStorage,
    issuer: CertificateIssuer,
) -> Result<Written, ProxyError> {
    apply_serving_turns(
        directory,
        rules,
        wildcard,
        console,
        storage,
        issuer,
        NodeSites::default(),
    )
    .await
}

/// [`apply`] for a node whose sites serve more ([`render_serving_turns`]).
pub async fn apply_serving_turns(
    directory: &ProxyDirectory,
    rules: &AddressRules,
    wildcard: Option<&Wildcard>,
    console: &Hostname,
    storage: CertificateStorage,
    issuer: CertificateIssuer,
    node: NodeSites<'_>,
) -> Result<Written, ProxyError> {
    let rendered = render_serving_turns(directory, rules, wildcard, console, storage, issuer, node);
    let secrets = wildcard.map(Wildcard::secrets).unwrap_or_default();
    let socket = directory.admin_socket();
    if let Err(error) = load_carrying(&socket, &rendered, &secrets).await {
        let error = redact(error, &secrets);
        tracing::error!(socket = %socket.display(), %error, "the TLS proxy did not take its configuration");
        return Err(error);
    }
    write(directory, &rendered).map_err(|error| {
        let error = redact(error, &secrets);
        tracing::error!(
            file = %directory.config_file().display(),
            %error,
            "the TLS proxy is running a configuration that could not be written for its next start"
        );
        error
    })
}

/// The file's opening comment, which says what the file is and where it comes from.
const HEADER: &str = r#"# The TLS proxy in front of siphon-pbx (docker-compose.tls.yml).
#
# siphon-pbx renders this file and Caddy runs the rendered copy: init-proxy writes it onto the proxy
# volume before Caddy starts, and `siphon-pbx proxy apply` writes it again and loads it into the running
# Caddy over the admin socket, with no restart. An edit by hand is replaced at the next render.
# deploy/caddy/Caddyfile in the repository is the render for a deployment that configures nothing.
#
# Certificates are issued on demand, the first time a browser opens a name, and only for a name
# siphon-pbx serves: the operator address or one of an organisation's hostnames. Caddy asks
# siphon-pbx's internal listener before every issuance, so a hostname given to an organisation in the
# console is served over HTTPS on its first visit, and a name someone else points at this machine gets
# no certificate.
#
# SIPHON_PBX_CERTIFICATE_ISSUER says where certificates come from: acme, the default, is Let's Encrypt,
# which checks a name over port 80 or 443; internal is Caddy's own certificate authority, for a closed
# network, whose root is caddy/pki/authorities/local/root.crt in the caddy-data volume.
"#;

/// The global options for certificates and protocols: issuance on demand, behind siphon-pbx's own gate.
const CERTIFICATES: &str = r#"	cert_issuer {$SIPHON_PBX_CERTIFICATE_ISSUER:acme}
	on_demand_tls {
		ask http://siphon-pbx:9109/tls/allowed
	}
	# HTTP/1.1 and HTTP/2 only, so there is no UDP port to publish for HTTP/3.
	servers {
		protocols h1 h2
	}
"#;

/// The global option that keeps Caddy's certificate state in Postgres. The connection string is named by
/// `{env.CADDY_STORAGE_DSN}` and never written here (see [`CertificateStorage`]).
const POSTGRESQL_STORAGE: &str = r#"	# Certificates, their keys, the ACME account and the locks around issuing them are kept in Postgres
	# rather than on this proxy's data volume, so every node serving these names shares one ACME state: a
	# certificate is issued once and served by all of them, and whichever node the authority reaches
	# answers its challenge. The connection string is in Caddy's own environment. `{env.*}` is read when
	# the storage starts, so the password is never in this file or in the autosave.json Caddy writes.
	storage postgresql {
		dsn "{env.CADDY_STORAGE_DSN}"
	}
"#;

/// Why the admin API is where it is. The line itself is [`admin_line`].
const ADMIN_COMMENT: &str = r#"	# The admin API, on a unix socket on the volume only siphon-pbx and this proxy mount, and never on a
	# network. Mode 0660 with the directory's group (init-proxy gives the directory group 10001 and the
	# setgid bit, and both containers hold that group) is what lets siphon-pbx, which runs as another user,
	# load a render through it. A configuration posted to /load replaces this whole file, so every render
	# restates this line: without it the API would come back up on localhost:2019.
"#;

/// The layer4 server on 5061, up to where the routes start: the address rules' refusals go first.
const SIP_TLS_OPEN: &str = r#"	# SIP over TLS for extensions (docker-compose.tls.yml publishes 5061). The layer4 app terminates the
	# phone's TLS here — a per-SNI certificate issued on demand, through the same automation and the same
	# on_demand_tls gate above, so an organisation's SIP domain gets its certificate on first connection —
	# and re-encrypts the decrypted SIP onto siphon-sip's own TLS listener (on the shared network, on the
	# same port by default — see below). Re-encrypting rather than forwarding plain TCP is what lets a
	# phone here be rung: siphon-sip registers an inbound TLS connection for reuse and sends the INVITE
	# back down it, whereas an inbound plain-TCP connection is not registered, so it has no route back to
	# a phone behind this proxy. The internal certificate is a self-signed pair on a private volume, so
	# its verification is skipped. Media (RTP/SRTP) never passes through here.
	#
	# The upstream port matches the port a phone dials, because siphon-sip writes the port it BOUND into
	# the Contact and Record-Route it hands the phone — a hop on its own port would name one this proxy
	# does not serve. Here the two are in different network namespaces, so the same number is free on
	# both. A stack on the host's own namespace cannot do that (this proxy holds the port there) and
	# overrides both sides together.
	#
	# Each connection to siphon-sip opens with a PROXY protocol v2 header naming the phone this proxy
	# accepted, because otherwise this proxy is the source of every phone's SIP: auto-ban would score the
	# proxy, NAT return-routing would write it into received=/rport=, the media relay would be aimed at it,
	# and the capture and the CDR would record one address for every phone.
	#
	# `before_tls` is load-bearing. It writes the header to the raw connection and runs the handshake
	# afterwards, which is where the PROXY protocol puts it and where siphon-sip reads it. Plain
	# `proxy_protocol v2` completes the upstream handshake first and writes the header inside the TLS
	# session, so siphon-sip sees a ClientHello, logs "first bytes are not a PROXY header" and drops the
	# connection — every phone with it. The header is cleartext and the SIP behind it is not: this hop
	# carries the address in front of its own ClientHello, and no hop carries cleartext SIP.
	#
	# siphon-sip accepts the header only from the networks its listen.tls names in proxy_protocol.from, and
	# refuses a connection that arrives without one, so the two sides of this hop change together.
	layer4 {
		:5061 {
"#;

/// Why a refused connection is closed where it is.
const SIP_TLS_REFUSALS_COMMENT: &str = r#"			# The deployment's address rules (siphon-pbx renders them): a connection they refuse is closed
			# here, before its TLS handshake, so it never reaches siphon-sip.
"#;

/// The route that terminates a phone's SIP over TLS on 5061 and re-encrypts it onto siphon-sip.
const SIP_TLS_ROUTE: &str = r#"			route {
				tls
				proxy {
					proxy_protocol v2 before_tls
					upstream siphon-pbx:{$SIPHON_PBX_SIP_TLS_UPSTREAM_PORT:5061} {
						tls
						tls_insecure_skip_verify
					}
				}
			}
		}
"#;

/// The end of the layer4 app.
const LAYER4_CLOSE: &str = "\t}\n";

/// The HTTPS site, up to where it handles a request: the address rules' refusals go first.
const SITE_OPEN: &str = r#"https:// {
	tls {
		on_demand
	}
"#;

/// siphon-pbx's `/internal` routes, refused on every public site before anything else is asked.
///
/// They are siphon-sip's: its provisioning polls and its script's questions, which it sends straight to
/// siphon-pbx on the telephony address and never through this proxy. Behind a static shared token they
/// answered on 443 to anyone who found the path, so a leaked or guessed token was all it took. A `404`
/// rather than a `403`, so the site does not say there is anything there. Always rendered, whatever the
/// address rules: no deployment has a reason to serve these publicly.
const SITE_INTERNAL_REFUSAL: &str = r#"	# siphon-pbx's /internal routes are siphon-sip's, reached on the telephony address and never through here.
	@internal path /internal /internal/*
	respond @internal 404
"#;

/// Why a refused request is answered where it is.
const SITE_REFUSALS_COMMENT: &str = r#"	# The deployment's address rules (siphon-pbx renders them), by the address that connected: a deny wins,
	# an allow list admits only what it names, and the console's own list applies at the operator address.
"#;

/// SIP over WebSocket (RFC 7118) for a browser: a WebSocket upgrade on `/sip`, on every name the gate
/// allows, goes to siphon-sip's `listen.ws` instead of siphon-pbx. It sits after the refusals and the rate
/// limit, so an address they refuse never reaches it, and ahead of [`SITE_PROXY`], which takes everything
/// else. Both are `reverse_proxy` handlers that end the request, so the first to match answers it, and
/// this one matches only an upgrade on that path: a plain `GET /sip` is siphon-pbx's, and so is any other
/// path.
///
/// `proxy_protocol v2` is the http transport's own option, stock in Caddy. It writes the header ahead of the
/// upgrade request, naming the address the browser connected from, which is what siphon-sip's
/// `listen.ws[].proxy_protocol` reads: without it every browser's SIP would arrive from this proxy. The
/// upgrade is a connection of its own to siphon-sip, never returned to the transport's pool, so one
/// browser's header cannot be reused for another.
///
/// **The origin gate.** A browser's upgrade carries an Origin, and `forward_auth` asks siphon-pbx's internal
/// listener (`/ws/allowed`, the listener `on_demand_tls` asks too) whether the organisation the Host names
/// lists it: 2xx lets the upgrade through, anything else is the browser's answer (403). It is matched on an
/// Origin being present, so a client with none (every one that is not a browser) never makes the
/// subrequest and does not depend on it. It is in a `route` with the proxy so that it runs first, and on the
/// `/sip` upgrade only: a plain request is siphon-pbx's own, and the STUN of the TURNS render is layer4, which
/// never reaches this site. Not cached: a removed origin is refused from the next upgrade on.
///
/// `stream_close_delay`: Caddy closes a WebSocket when it loads a configuration, and siphon-pbx loads one
/// for every address rule saved, which would drop every connected browser each time. With the delay the
/// connection outlives the reload by up to five minutes, the time siphon-sip itself closes an idle one
/// after, and no longer: an address a new rule refuses keeps the connection it already has for at most
/// that long, and the browser reconnects through the new configuration.
const SITE_WEBSOCKET: &str = r#"	# SIP over WebSocket for browsers (RFC 7118): an upgrade on /sip is siphon-sip's, any other request is
	# siphon-pbx's. The PROXY header names the browser's own address, which siphon-sip's listen.ws reads from
	# this proxy alone, and stream_close_delay keeps a connection open through a configuration reload (one per
	# saved address rule) for up to five minutes, the time siphon-sip closes an idle one after.
	@sip_websocket {
		path /sip
		header Connection *Upgrade*
		header Upgrade websocket
	}
	# A browser sends an Origin and is asked about it first: siphon-pbx's internal listener answers 200 or 403
	# from the organisation's list of origins (empty means no enforcement), and the 403 goes to the browser.
	# An upgrade with no Origin is not a browser and is not asked about, so it needs nothing of siphon-pbx.
	@sip_websocket_with_origin {
		path /sip
		header Connection *Upgrade*
		header Upgrade websocket
		header Origin *
	}
	route @sip_websocket {
		forward_auth @sip_websocket_with_origin siphon-pbx:9109 {
			uri /ws/allowed
		}
		reverse_proxy siphon-pbx:{$SIPHON_PBX_SIP_WS_UPSTREAM_PORT:5080} {
			transport http {
				proxy_protocol v2
			}
			stream_close_delay 5m
		}
	}
"#;

/// The HTTPS site's handler: every name the gate allows, proxied to siphon-pbx with its Host header
/// unchanged.
const SITE_PROXY: &str = r#"	# The Host header goes through unchanged: it is how siphon-pbx tells its sites apart.
	reverse_proxy siphon-pbx:8080
"#;

/// Why the wildcard's site is where it is.
const WILDCARD_COMMENT: &str = r#"# The deployment's wildcard certificate (siphon-pbx renders it from the console's Security section): every
# name one label under the base is served this one certificate, issued once by a DNS-01 challenge, and never
# a certificate of its own, so no organisation's hostname under the base is published in the certificate
# transparency logs. A name with a certificate of its own already in this proxy's cache keeps it until the
# proxy restarts. This site is not issued on demand: until the wildcard is issued, a name under the base is
# not served. The base itself is not under `*.`, and is issued on demand like any other name.
"#;

/// Why the wildcard's site names Caddy's own authority.
const WILDCARD_INTERNAL_COMMENT: &str = r#"		# This deployment issues from Caddy's own authority (SIPHON_PBX_CERTIFICATE_ISSUER=internal), which
		# needs no challenge: the DNS provider is not used, and its credentials are not written here.
"#;

/// The global option that keeps Caddy from saving its running configuration, which would copy the wildcard's
/// DNS credentials out of this file onto another volume.
const NO_AUTOSAVE: &str = r#"	# Caddy saves the configuration it runs as autosave.json on its own config volume, unless told not to.
	# This file carries the wildcard certificate's DNS credentials, so it is the one copy: the proxy starts
	# from this file, never from the saved one.
	persist_config off
"#;

/// The end of the HTTPS site.
const SITE_CLOSE: &str = r#"	# The proxy does not name itself on a page: what a deployment is called is its brand's to say.
	header -Server
}
"#;

/// Why a rate limit puts the site's handling in a route.
const SITE_ROUTE_COMMENT: &str = r#"	# In a route, so the written order holds: the rate limit's own place among Caddy's directives is
	# ahead of the refusals, which would have it count an address they refuse.
"#;

/// What the rate limit does.
const RATE_LIMIT_COMMENT: &str = r#"	# The deployment's rate limit (siphon-pbx renders it), per address that connected and per IPv6 /64: a
	# request past it is answered 429 with Retry-After and never reaches siphon-pbx.
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::os::unix::fs::PermissionsExt as _;

    /// The directory the compose stack mounts the proxy volume at.
    fn stack_directory() -> ProxyDirectory {
        ProxyDirectory::new("/proxy").expect("the stack's directory")
    }

    /// The operator address the stack's tests serve the console at.
    fn console() -> Hostname {
        Hostname::parse("pbx.example.com").expect("a hostname")
    }

    fn rules(allow: &[&str], deny: &[&str], console_allow: &[&str]) -> AddressRules {
        let owned = |list: &[&str]| list.iter().map(|entry| (*entry).to_owned()).collect();
        crate::proxy_rules::WrittenRules {
            allow: owned(allow),
            deny: owned(deny),
            console_allow: owned(console_allow),
            rate_limit: None,
        }
        .parse()
        .expect("rules")
    }

    /// `rules` with a rate limit of `events` in `window_seconds`.
    fn limited(mut rules: AddressRules, events: u32, window_seconds: u32) -> AddressRules {
        rules.rate_limit = Some(
            RateLimit {
                events,
                window_seconds,
            }
            .check()
            .expect("a limit"),
        );
        rules
    }

    /// The two lines of [`SITE_INTERNAL_REFUSAL`] that are not its comment, at any indentation. Every site
    /// renders them, so the helpers below leave them out and the tests that pin them do so on their own.
    fn is_internal_refusal(line: &str) -> bool {
        matches!(
            line.trim_start(),
            "@internal path /internal /internal/*" | "respond @internal 404"
        )
    }

    /// The site's lines, from its `tls` block's end to its own, comments and the `/internal` refusal left out.
    fn site_lines(rendered: &str) -> Vec<&str> {
        let site = &rendered[rendered.find("\nhttps:// {\n").expect("the HTTPS site")..];
        between(site, "\t}", "}")
            .into_iter()
            .filter(|line| !line.trim_start().starts_with('#') && !is_internal_refusal(line))
            .collect()
    }

    /// The lines of `rendered` between the line `from` and the next line `to`, both exclusive.
    fn between<'a>(rendered: &'a str, from: &str, to: &str) -> Vec<&'a str> {
        let lines: Vec<&str> = rendered.lines().collect();
        let start = lines
            .iter()
            .position(|line| *line == from)
            .unwrap_or_else(|| panic!("no line {from:?} in {rendered}"));
        let end = lines[start + 1..]
            .iter()
            .position(|line| *line == to)
            .unwrap_or_else(|| panic!("no line {to:?} after {from:?} in {rendered}"));
        lines[start + 1..start + 1 + end].to_vec()
    }

    /// The site's lines between its `tls` block and the proxy to siphon-pbx: where refusals go.
    fn site_refusal_lines(rendered: &str) -> Vec<&str> {
        let site = &rendered[rendered.find("\nhttps:// {\n").expect("the HTTPS site")..];
        between(
            site,
            "\t}",
            "\t# SIP over WebSocket for browsers (RFC 7118): an upgrade on /sip is siphon-sip's, any other request is",
        )
        .into_iter()
        .filter(|line| !line.trim_start().starts_with('#') && !is_internal_refusal(line))
        .collect()
    }

    /// The 5061 server's lines before its serving route: where refusals go.
    fn sip_tls_refusal_lines(rendered: &str) -> Vec<&str> {
        between(rendered, "\t\t:5061 {", "\t\t\troute {")
            .into_iter()
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect()
    }

    fn render_turns(rules: &AddressRules, wildcard: Option<&Wildcard>, turns: bool) -> String {
        render_serving_turns(
            &stack_directory(),
            rules,
            wildcard,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
            NodeSites {
                turns,
                arnacon: None,
            },
        )
    }

    fn code_lines(rendered: &str) -> String {
        rendered
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn render_arnacon(rules: &AddressRules, turns: bool, arnacon: Option<&Hostname>) -> String {
        render_serving_turns(
            &stack_directory(),
            rules,
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
            NodeSites { turns, arnacon },
        )
    }

    #[test]
    fn the_arnacon_domain_goes_to_the_app_listener_ahead_of_everything_else_and_only_when_set() {
        let domain = Hostname::parse("apps.example.com").expect("a host");
        let handler = "route @arnacon {\n\t\treverse_proxy siphon-pbx:9443";
        // Not an endpoint: exactly the default render, with no trace of the app listener.
        let off = render_arnacon(&AddressRules::default(), false, None);
        assert_eq!(
            off,
            render(
                &stack_directory(),
                &AddressRules::default(),
                None,
                &console(),
                CertificateStorage::FileSystem,
                CertificateIssuer::Acme,
            )
        );
        assert!(!off.contains("@arnacon"), "{off}");
        for (rules, turns) in [
            (AddressRules::default(), false),
            (limited(AddressRules::default(), 100, 60), false),
            (AddressRules::default(), true),
        ] {
            let on = render_arnacon(&rules, turns, Some(&domain));
            let text = code_lines(&on);
            assert!(text.contains("@arnacon host apps.example.com"), "{on}");
            let at = text
                .find("route @arnacon {")
                .expect("the app listener's handler");
            assert!(
                on.contains(handler)
                    || on.contains("route @arnacon {\n\t\t\treverse_proxy siphon-pbx:9443"),
                "{on}"
            );
            // Ahead of the WebSocket's and siphon-pbx's own handlers, which would otherwise answer first...
            assert!(at < text.find("route @sip_websocket").expect("ws"), "{on}");
            assert!(
                at < text.find("reverse_proxy siphon-pbx:8080").expect("site"),
                "{on}"
            );
            // ...and behind the rate limit, which applies to an app as to anyone.
            if let Some(limit) = text.find("rate_limit") {
                assert!(limit < at, "{on}");
            }
        }
    }

    #[test]
    fn without_the_switch_the_render_is_the_default_and_has_no_trace_of_the_relay() {
        let default = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let off = render_turns(&AddressRules::default(), None, false);
        assert_eq!(off, default);
        let text = code_lines(&off);
        assert!(!text.contains(":443 {"), "{off}");
        assert!(!text.contains("regexp"), "{off}");
        assert!(text.contains("https:// {"), "{off}");
    }

    #[test]
    fn with_the_switch_layer4_owns_443_and_the_site_is_plain_http_on_loopback() {
        let rendered = render_turns(&AddressRules::default(), None, true);
        let text = code_lines(&rendered);
        // layer4 on 443: terminate, offer h2, STUN to siphon-rtp, the rest to the plain site with PROXY v2.
        assert!(text.contains(":443 {"), "{rendered}");
        assert!(text.contains("alpn h2 http/1.1"), "{rendered}");
        assert!(
            text.contains(r"@stun regexp `(?s)^[\x00\x01]...\x21\x12.\x42` 8"),
            "{rendered}"
        );
        assert!(
            text.contains("upstream {$SIPHON_PBX_TURN_TLS_UPSTREAM:siphon-pbx:3478}"),
            "{rendered}"
        );
        assert!(text.contains("upstream 127.0.0.1:8480"), "{rendered}");
        // No `{n}` quantifier in the pattern: Caddy would read it as a placeholder.
        let pattern = text
            .lines()
            .find(|line| line.contains("@stun regexp"))
            .expect("pattern");
        assert!(!pattern.contains("}"), "{pattern}");
        // Both hops carry a PROXY v2 header naming the client: the STUN hop (siphon-rtp 0.30.3 reads it from the
        // proxy's address only) and the HTTP hop.
        let stun_route = &text[text.find("route @stun {").expect("route")..];
        let stun_route = &stun_route[..stun_route.find("\n\t\t\t\t\troute {").expect("end")];
        assert!(
            stun_route.contains(
                "proxy {\n\t\t\t\t\t\t\tproxy_protocol v2\n\t\t\t\t\t\t\tupstream {$SIPHON_PBX_TURN_TLS_UPSTREAM:siphon-pbx:3478}"
            ),
            "{rendered}"
        );
        assert!(
            text.contains("proxy_protocol v2\n\t\t\t\t\t\t\tupstream 127.0.0.1:8480"),
            "{rendered}"
        );
        // The site: plain, loopback, takes the PROXY header from loopback only, h1 and h2c.
        assert!(
            text.contains("http://:8480 {\n\tbind 127.0.0.1"),
            "{rendered}"
        );
        assert!(text.contains("servers 127.0.0.1:8480 {"), "{rendered}");
        assert!(text.contains("protocols h1 h2c"), "{rendered}");
        assert!(text.contains("allow 127.0.0.0/8"), "{rendered}");
        // The on-demand policy lives on an anchor nothing connects to, and 80 redirects with 308.
        assert!(
            text.contains("https://:8444 {\n\tbind 127.0.0.1\n\ttls {\n\t\ton_demand"),
            "{rendered}"
        );
        assert!(text.contains("redir https://{host}{uri} 308"), "{rendered}");
        // What the site does is what it did: the WebSocket split and the proxy to siphon-pbx.
        assert!(text.contains("reverse_proxy siphon-pbx:8080"), "{rendered}");
        assert!(text.contains("@sip_websocket {"), "{rendered}");
        // The old site bound 443 itself: nothing but layer4 does now.
        assert!(!text.contains("https:// {"), "{rendered}");
        // 5061 is unchanged.
        assert!(text.contains(":5061 {"), "{rendered}");
    }

    /// Caddy copies a site's first `bind` into its ACME issuer as the address the HTTP-01 and TLS-ALPN-01
    /// solvers listen on (`challenges.bind_host`). certmagic then listens on `<bind>:80` and `<bind>:443`, and
    /// only "address already in use" lets it fall back to the server that already holds the port. A unix socket
    /// there is a lookup failure instead, so every challenge failed and no new name got a certificate while
    /// `turns:` was on. Every site of the render is checked, so a future anchor cannot bring it back.
    #[test]
    fn with_the_switch_no_site_binds_a_unix_socket_so_acme_challenges_can_be_answered() {
        for wildcard in [None, Some(cloudflare_wildcard())] {
            let rendered = render_turns(&AddressRules::default(), wildcard.as_ref(), true);
            let binds: Vec<&str> = rendered
                .lines()
                .filter_map(|line| line.strip_prefix("\tbind "))
                .collect();
            assert!(
                binds.iter().all(|bind| !bind.starts_with("unix/")),
                "{binds:?}\n{rendered}"
            );
            // Positive control: the on-demand anchor is still there, on loopback, and holds the policy.
            assert!(
                code_lines(&rendered)
                    .contains("https://:8444 {\n\tbind 127.0.0.1\n\ttls {\n\t\ton_demand"),
                "{rendered}"
            );
        }
    }

    #[test]
    fn with_the_switch_a_refusing_rule_closes_the_stun_stream_and_the_site_still_answers_403() {
        let rules = rules(&["198.51.100.0/24"], &["203.0.113.0/24"], &[]);
        let rendered = render_turns(&rules, None, true);
        let text = code_lines(&rendered);
        assert!(text.contains("@stun_address_denied {"), "{rendered}");
        assert!(text.contains("remote_ip 203.0.113.0/24"), "{rendered}");
        assert!(text.contains("not remote_ip 198.51.100.0/24"), "{rendered}");
        // Positive control: the site's own refusals are still a 403 for HTTP, which is not closed.
        assert!(text.contains("respond @address_denied"), "{rendered}");
        let without = render_turns(&rules, None, false);
        assert!(!code_lines(&without).contains("@stun_address"), "{without}");
    }

    /// Every top-level block of `rendered` that proxies to siphon-pbx, as its lines with comments left out.
    fn proxying_sites(rendered: &str) -> Vec<Vec<&str>> {
        let mut sites: Vec<Vec<&str>> = Vec::new();
        for line in rendered.lines() {
            if !line.starts_with(['\t', ' ', '#']) && line.ends_with('{') {
                sites.push(Vec::new());
            }
            if let Some(site) = sites.last_mut()
                && !line.trim_start().starts_with('#')
            {
                site.push(line);
            }
        }
        sites
            .into_iter()
            .filter(|site| {
                site.iter()
                    .any(|line| line.trim_start() == "reverse_proxy siphon-pbx:8080")
            })
            .collect()
    }

    /// Asserts each site that proxies to siphon-pbx refuses `/internal` with a 404 before it refuses, limits,
    /// upgrades or proxies anything, and returns how many such sites there were.
    fn assert_internal_refused_first(rendered: &str) -> usize {
        let sites = proxying_sites(rendered);
        for site in &sites {
            let position = |wanted: &str| {
                site.iter()
                    .position(|line| line.trim_start().starts_with(wanted))
            };
            let matcher = position("@internal path /internal /internal/*").unwrap_or_else(|| {
                panic!("a site proxies to siphon-pbx with no /internal refusal: {rendered}")
            });
            let respond = position("respond @internal 404").expect("the matcher's 404");
            assert_eq!(respond, matcher + 1, "{rendered}");
            for later in [
                "@address_",
                "@console_address",
                "rate_limit",
                "@sip_websocket",
                "reverse_proxy",
            ] {
                if let Some(at) = position(later) {
                    assert!(
                        respond < at,
                        "{later} comes before the /internal refusal: {rendered}"
                    );
                }
            }
        }
        sites.len()
    }

    #[test]
    fn every_site_refuses_internal_with_a_404_before_anything_else() {
        let deny = rules(&["198.51.100.0/24"], &["203.0.113.0/24"], &["192.0.2.0/24"]);
        let renders = [
            (
                "default",
                render(
                    &stack_directory(),
                    &AddressRules::default(),
                    None,
                    &console(),
                    CertificateStorage::FileSystem,
                    CertificateIssuer::Acme,
                ),
            ),
            (
                "address rules",
                render(
                    &stack_directory(),
                    &deny,
                    None,
                    &console(),
                    CertificateStorage::FileSystem,
                    CertificateIssuer::Acme,
                ),
            ),
            (
                "rate limit",
                render(
                    &stack_directory(),
                    &limited(deny.clone(), 300, 60),
                    None,
                    &console(),
                    CertificateStorage::FileSystem,
                    CertificateIssuer::Acme,
                ),
            ),
            (
                "wildcard",
                with_wildcard(
                    &AddressRules::default(),
                    &cloudflare_wildcard(),
                    CertificateIssuer::Acme,
                ),
            ),
            (
                "turns",
                render_turns(&limited(deny.clone(), 300, 60), None, true),
            ),
            (
                "turns with a wildcard",
                render_turns(&AddressRules::default(), Some(&cloudflare_wildcard()), true),
            ),
        ];
        for (name, rendered) in &renders {
            // The positive control: a render with no proxying site would pass the loop vacuously.
            let sites = assert_internal_refused_first(rendered);
            assert!(
                sites >= 1,
                "the {name} render has no site that proxies to siphon-pbx: {rendered}"
            );
        }
        // And the wildcard renders proxy from two sites, the on-demand one and the wildcard's, both refused.
        assert_eq!(assert_internal_refused_first(&renders[3].1), 2);
    }

    #[test]
    fn no_rules_render_no_matcher_anywhere() {
        let rendered = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert!(site_refusal_lines(&rendered).is_empty(), "{rendered}");
        assert!(sip_tls_refusal_lines(&rendered).is_empty(), "{rendered}");
        assert!(!rendered.contains("remote_ip"), "{rendered}");
    }

    #[test]
    fn a_deny_list_is_answered_403_on_the_site_and_closed_on_5061() {
        let rendered = render(
            &stack_directory(),
            &rules(&[], &["203.0.113.0/24", "2001:db8::/32"], &[]),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert_eq!(
            site_refusal_lines(&rendered),
            vec![
                "\t@address_denied remote_ip 2001:db8::/32 203.0.113.0/24",
                "\trespond @address_denied \"This service is not available from the address you are connecting from.\" 403",
            ]
        );
        assert_eq!(
            sip_tls_refusal_lines(&rendered),
            vec![
                "\t\t\t@address_denied remote_ip 2001:db8::/32 203.0.113.0/24",
                "\t\t\troute @address_denied {",
                "\t\t\t\tclose",
                "\t\t\t}",
            ]
        );
    }

    #[test]
    fn an_allow_list_refuses_everything_it_does_not_name_on_the_site_and_on_5061() {
        let rendered = render(
            &stack_directory(),
            &rules(&["192.0.2.0/24"], &["198.51.100.7"], &[]),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert_eq!(
            site_refusal_lines(&rendered),
            vec![
                "\t@address_denied remote_ip 198.51.100.7/32",
                "\trespond @address_denied \"This service is not available from the address you are connecting from.\" 403",
                "\t@address_not_allowed not remote_ip 192.0.2.0/24",
                "\trespond @address_not_allowed \"This service is not available from the address you are connecting from.\" 403",
            ]
        );
        assert_eq!(
            sip_tls_refusal_lines(&rendered),
            vec![
                "\t\t\t@address_denied remote_ip 198.51.100.7/32",
                "\t\t\t@address_not_allowed not remote_ip 192.0.2.0/24",
                "\t\t\troute @address_denied @address_not_allowed {",
                "\t\t\t\tclose",
                "\t\t\t}",
            ]
        );
    }

    #[test]
    fn the_console_list_is_matched_on_the_operator_host_alone_and_never_on_5061() {
        let rendered = render(
            &stack_directory(),
            &rules(&[], &[], &["192.0.2.10"]),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert_eq!(
            site_refusal_lines(&rendered),
            vec![
                "\t@console_address_not_allowed {",
                "\t\thost pbx.example.com",
                "\t\tnot remote_ip 192.0.2.10/32",
                "\t}",
                "\trespond @console_address_not_allowed \"This service is not available from the address you are connecting from.\" 403",
            ]
        );
        // SIP is not the console's, so the 5061 route is exactly the default's.
        assert!(sip_tls_refusal_lines(&rendered).is_empty(), "{rendered}");
        // And nothing but the console's matcher names the operator host.
        assert_eq!(rendered.matches("host pbx.example.com").count(), 1);
    }

    #[test]
    fn an_ipv6_console_is_matched_without_its_brackets() {
        let rendered = render(
            &stack_directory(),
            &rules(&[], &[], &["2001:db8::1"]),
            None,
            &Hostname::parse("[2001:db8::10]").expect("a hostname"),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert!(rendered.contains("\n\t\thost 2001:db8::10\n"), "{rendered}");
    }

    #[test]
    fn rules_change_nothing_but_the_two_places_refusals_go() {
        // Everything outside the refusals is the default render, byte for byte: the admin option above all,
        // which a load must always restate.
        let default = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let every = rules(&["192.0.2.0/24"], &["203.0.113.0/24"], &["192.0.2.10"]);
        let ruled = render(
            &stack_directory(),
            &every,
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let site = site_refusals(&every, &console());
        let sip = sip_tls_refusals(&every);
        assert!(!site.is_empty() && !sip.is_empty());
        assert_eq!(ruled.matches(site.as_str()).count(), 1);
        assert_eq!(ruled.matches(sip.as_str()).count(), 1);
        assert_eq!(ruled.replacen(&site, "", 1).replacen(&sip, "", 1), default);
    }

    #[test]
    fn shared_storage_adds_the_postgresql_option_to_the_global_options_and_nothing_else() {
        let default = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let shared = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::Postgresql,
            CertificateIssuer::Acme,
        );
        let option: Vec<&str> = shared
            .lines()
            .filter(|line| !line.trim_start().starts_with('#'))
            .skip_while(|line| *line != "\tstorage postgresql {")
            .take(3)
            .collect();
        assert_eq!(
            option,
            vec![
                "\tstorage postgresql {",
                "\t\tdsn \"{env.CADDY_STORAGE_DSN}\"",
                "\t}",
            ],
            "{shared}"
        );
        // In the global options block, which opens before it and closes before the site opens.
        let global_opens = shared.find("\n{\n").expect("a global options block");
        let storage_at = shared
            .find("\tstorage postgresql {")
            .expect("the storage option");
        let site_opens = shared.find("\nhttps:// {").expect("the HTTPS site");
        assert!(
            global_opens < storage_at && storage_at < site_opens,
            "{shared}"
        );
        // Everything else is the default render, byte for byte.
        assert_eq!(shared.matches(POSTGRESQL_STORAGE).count(), 1);
        assert_eq!(shared.replacen(POSTGRESQL_STORAGE, "", 1), default);
        // And the default render has no storage option at all: Caddy's own data volume.
        assert!(!default.contains("storage"), "{default}");
    }

    #[test]
    fn the_connection_string_is_named_by_a_placeholder_caddy_resolves_at_start_never_at_adapt() {
        // `{env.*}` is resolved when the storage is provisioned; `{$*}` is substituted when the file is
        // adapted, which writes the password into the JSON Caddy autosaves. So the render names the variable
        // in the first form only, and carries no connection string of its own.
        let shared = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::Postgresql,
            CertificateIssuer::Acme,
        );
        assert!(
            shared.contains(&format!("dsn \"{{env.{STORAGE_DSN_VARIABLE}}}\"")),
            "{shared}"
        );
        assert!(
            !shared.contains(&format!("{{${STORAGE_DSN_VARIABLE}")),
            "{shared}"
        );
        for scheme in ["postgres://", "postgresql://", "password="] {
            assert!(!shared.contains(scheme), "{scheme} in {shared}");
        }
    }

    #[test]
    fn a_storage_is_caddys_own_name_for_it_and_a_refusal_does_not_repeat_the_value() {
        assert_eq!(
            CertificateStorage::parse(""),
            Ok(CertificateStorage::FileSystem)
        );
        assert_eq!(
            CertificateStorage::parse(" "),
            Ok(CertificateStorage::FileSystem)
        );
        assert_eq!(
            CertificateStorage::parse("file_system"),
            Ok(CertificateStorage::FileSystem)
        );
        assert_eq!(
            CertificateStorage::parse("postgresql"),
            Ok(CertificateStorage::Postgresql)
        );
        // The likely mistake: the connection string itself, password and all, in the renderer's setting.
        let refused = CertificateStorage::parse(
            "postgres://caddy:not-a-real-password@db.example.com/caddy?sslmode=verify-full",
        )
        .expect_err("a connection string is not a storage");
        assert!(!refused.contains("not-a-real-password"), "{refused}");
        assert!(refused.contains(STORAGE_DSN_VARIABLE), "{refused}");
        for refused in ["postgres", "file", "PostgreSQL", "redis"] {
            assert!(CertificateStorage::parse(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn no_rate_limit_renders_no_route_and_no_limit() {
        let rendered = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert!(!rendered.contains("rate_limit"), "{rendered}");
        assert!(!rendered.contains("route {\n\t\t@"), "{rendered}");
        assert_eq!(
            site_lines(&rendered),
            vec![
                "\t@sip_websocket {",
                "\t\tpath /sip",
                "\t\theader Connection *Upgrade*",
                "\t\theader Upgrade websocket",
                "\t}",
                "\t@sip_websocket_with_origin {",
                "\t\tpath /sip",
                "\t\theader Connection *Upgrade*",
                "\t\theader Upgrade websocket",
                "\t\theader Origin *",
                "\t}",
                "\troute @sip_websocket {",
                "\t\tforward_auth @sip_websocket_with_origin siphon-pbx:9109 {",
                "\t\t\turi /ws/allowed",
                "\t\t}",
                "\t\treverse_proxy siphon-pbx:{$SIPHON_PBX_SIP_WS_UPSTREAM_PORT:5080} {",
                "\t\t\ttransport http {",
                "\t\t\t\tproxy_protocol v2",
                "\t\t\t}",
                "\t\t\tstream_close_delay 5m",
                "\t\t}",
                "\t}",
                "\treverse_proxy siphon-pbx:8080",
                "\theader -Server"
            ]
        );
    }

    #[test]
    fn a_websocket_upgrade_on_sip_goes_to_siphon_sips_ws_listener_and_nothing_else_does() {
        let rendered = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let lines = site_lines(&rendered);
        // The positive control: the upgrade on /sip is matched, and goes to the WS listener with the
        // PROXY header written ahead of it.
        let matcher = lines
            .iter()
            .position(|line| *line == "\t@sip_websocket {")
            .expect("the websocket matcher");
        assert_eq!(
            &lines[matcher..matcher + 5],
            [
                "\t@sip_websocket {",
                "\t\tpath /sip",
                "\t\theader Connection *Upgrade*",
                "\t\theader Upgrade websocket",
                "\t}",
            ]
        );
        // The same matcher with an Origin required: the one the origin gate is asked on, so an upgrade with no
        // Origin (a client that is not a browser) is never asked about.
        assert_eq!(
            &lines[matcher + 5..matcher + 11],
            [
                "\t@sip_websocket_with_origin {",
                "\t\tpath /sip",
                "\t\theader Connection *Upgrade*",
                "\t\theader Upgrade websocket",
                "\t\theader Origin *",
                "\t}",
            ]
        );
        assert_eq!(
            &lines[matcher + 11..matcher + 15],
            [
                "\troute @sip_websocket {",
                "\t\tforward_auth @sip_websocket_with_origin siphon-pbx:9109 {",
                "\t\t\turi /ws/allowed",
                "\t\t}",
            ]
        );
        assert_eq!(
            lines[matcher + 15],
            "\t\treverse_proxy siphon-pbx:{$SIPHON_PBX_SIP_WS_UPSTREAM_PORT:5080} {"
        );
        assert!(lines.contains(&"\t\t\t\tproxy_protocol v2"), "{rendered}");
        assert!(lines.contains(&"\t\t\tstream_close_delay 5m"), "{rendered}");
        // The negative: every other request, whatever its path, is siphon-pbx's, with no PROXY header and
        // no matcher, and it comes after the upgrade's so the upgrade is not taken by it.
        let plain = lines
            .iter()
            .position(|line| *line == "\treverse_proxy siphon-pbx:8080")
            .expect("the plain proxy");
        assert!(plain > matcher + 15, "{rendered}");
        assert_eq!(
            lines.iter().filter(|line| line.contains("path ")).count(),
            2
        );
        let directives: Vec<&str> = rendered
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with('#'))
            .collect();
        assert_eq!(
            directives
                .iter()
                .filter(|line| **line == "proxy_protocol v2")
                .count(),
            1
        );
        assert_eq!(
            directives
                .iter()
                .filter(|line| line.starts_with("path "))
                .count(),
            2
        );
    }

    #[test]
    fn the_websocket_route_comes_after_the_refusals_and_the_rate_limit_on_every_site() {
        let every = limited(
            rules(&["192.0.2.0/24"], &["203.0.113.0/24"], &["192.0.2.10"]),
            300,
            60,
        );
        let rendered = with_wildcard(&every, &cloudflare_wildcard(), CertificateIssuer::Acme);
        // Both sites: the on-demand one and the wildcard's.
        assert_eq!(
            rendered.matches("route @sip_websocket {").count(),
            2,
            "{rendered}"
        );
        for site in rendered
            .split("\n\n")
            .filter(|part| part.contains("route @sip_websocket {"))
        {
            let at = |needle: &str| {
                site.find(needle)
                    .unwrap_or_else(|| panic!("{needle} in {site}"))
            };
            assert!(at("respond @address_denied") < at("rate_limit {"), "{site}");
            assert!(at("rate_limit {") < at("route @sip_websocket {"), "{site}");
            // The origin gate is asked before the upgrade is proxied, and both come before siphon-pbx's own proxy.
            assert!(
                at("route @sip_websocket {") < at("forward_auth @sip_websocket_with_origin"),
                "{site}"
            );
            assert!(
                at("forward_auth @sip_websocket_with_origin") < at("transport http {"),
                "{site}"
            );
            assert!(
                at("transport http {") < at("reverse_proxy siphon-pbx:8080"),
                "{site}"
            );
        }
    }

    #[test]
    fn the_websocket_route_is_on_the_site_alone_and_never_on_5061() {
        let rendered = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let before_site = &rendered[..rendered.find("\nhttps:// {\n").expect("site")];
        assert!(!before_site.contains("sip_websocket"), "{before_site}");
        assert!(before_site.contains("proxy_protocol v2 before_tls"));
    }

    #[test]
    fn the_origin_gate_is_asked_only_of_an_upgrade_with_an_origin_and_in_every_render_that_serves_the_upgrade()
     {
        let default = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let turns = render_turns(&AddressRules::default(), None, true);
        let limited_wildcard = with_wildcard(
            &limited(rules(&[], &["203.0.113.0/24"], &[]), 300, 60),
            &cloudflare_wildcard(),
            CertificateIssuer::Acme,
        );
        for (name, rendered, sites) in [
            ("default", &default, 1),
            ("turns", &turns, 1),
            ("rate limited, with a wildcard", &limited_wildcard, 2),
        ] {
            assert_eq!(
                rendered.matches("forward_auth ").count(),
                sites,
                "{name}: {rendered}"
            );
            // Asked on the matcher that requires an Origin and never on the plain upgrade matcher, which a
            // client with no Origin matches: that one would make every such client depend on this call.
            assert_eq!(
                rendered
                    .matches("forward_auth @sip_websocket_with_origin siphon-pbx:9109 {")
                    .count(),
                sites,
                "{name}: {rendered}"
            );
            assert!(!rendered.contains("forward_auth @sip_websocket "), "{name}");
            assert_eq!(rendered.matches("uri /ws/allowed").count(), sites, "{name}");
            // The gate is only ever on the HTTPS site, never in the layer4 app that carries SIPS and STUN.
            let site = rendered
                .find("\nhttps:// {\n")
                .or_else(|| rendered.find("\nhttp://:"))
                .expect("site");
            assert!(
                !rendered[..site].contains("forward_auth"),
                "{name}: {}",
                &rendered[..site]
            );
        }
    }

    #[test]
    fn a_rate_limit_sits_after_the_refusals_and_before_the_proxy_in_one_route() {
        let rendered = render(
            &stack_directory(),
            &limited(rules(&[], &["203.0.113.0/24"], &[]), 120, 60),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert_eq!(
            site_lines(&rendered),
            vec![
                "\troute {",
                "\t\t@address_denied remote_ip 203.0.113.0/24",
                "\t\trespond @address_denied \"This service is not available from the address you are connecting from.\" 403",
                "\t\trate_limit {",
                "\t\t\tzone per_address {",
                "\t\t\t\tkey {remote_host}",
                "\t\t\t\tevents 120",
                "\t\t\t\twindow 60s",
                "\t\t\t\tipv6_prefix 64",
                "\t\t\t}",
                "\t\t}",
                "\t\t@sip_websocket {",
                "\t\t\tpath /sip",
                "\t\t\theader Connection *Upgrade*",
                "\t\t\theader Upgrade websocket",
                "\t\t}",
                "\t\t@sip_websocket_with_origin {",
                "\t\t\tpath /sip",
                "\t\t\theader Connection *Upgrade*",
                "\t\t\theader Upgrade websocket",
                "\t\t\theader Origin *",
                "\t\t}",
                "\t\troute @sip_websocket {",
                "\t\t\tforward_auth @sip_websocket_with_origin siphon-pbx:9109 {",
                "\t\t\t\turi /ws/allowed",
                "\t\t\t}",
                "\t\t\treverse_proxy siphon-pbx:{$SIPHON_PBX_SIP_WS_UPSTREAM_PORT:5080} {",
                "\t\t\t\ttransport http {",
                "\t\t\t\t\tproxy_protocol v2",
                "\t\t\t\t}",
                "\t\t\t\tstream_close_delay 5m",
                "\t\t\t}",
                "\t\t}",
                "\t\treverse_proxy siphon-pbx:8080",
                "\t}",
                "\theader -Server",
            ]
        );
        // SIP over TLS is not limited: its route is the one the deny alone renders.
        let unlimited = render(
            &stack_directory(),
            &rules(&[], &["203.0.113.0/24"], &[]),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert_eq!(
            sip_tls_refusal_lines(&rendered),
            sip_tls_refusal_lines(&unlimited)
        );
        assert_eq!(rendered.matches("rate_limit").count(), 1, "{rendered}");
    }

    #[test]
    fn a_rate_limit_alone_renders_the_limit_and_no_refusal() {
        let rendered = render(
            &stack_directory(),
            &limited(AddressRules::default(), 100, 1),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert_eq!(
            site_lines(&rendered),
            vec![
                "\troute {",
                "\t\trate_limit {",
                "\t\t\tzone per_address {",
                "\t\t\t\tkey {remote_host}",
                "\t\t\t\tevents 100",
                "\t\t\t\twindow 1s",
                "\t\t\t\tipv6_prefix 64",
                "\t\t\t}",
                "\t\t}",
                "\t\t@sip_websocket {",
                "\t\t\tpath /sip",
                "\t\t\theader Connection *Upgrade*",
                "\t\t\theader Upgrade websocket",
                "\t\t}",
                "\t\t@sip_websocket_with_origin {",
                "\t\t\tpath /sip",
                "\t\t\theader Connection *Upgrade*",
                "\t\t\theader Upgrade websocket",
                "\t\t\theader Origin *",
                "\t\t}",
                "\t\troute @sip_websocket {",
                "\t\t\tforward_auth @sip_websocket_with_origin siphon-pbx:9109 {",
                "\t\t\t\turi /ws/allowed",
                "\t\t\t}",
                "\t\t\treverse_proxy siphon-pbx:{$SIPHON_PBX_SIP_WS_UPSTREAM_PORT:5080} {",
                "\t\t\t\ttransport http {",
                "\t\t\t\t\tproxy_protocol v2",
                "\t\t\t\t}",
                "\t\t\t\tstream_close_delay 5m",
                "\t\t\t}",
                "\t\t}",
                "\t\treverse_proxy siphon-pbx:8080",
                "\t}",
                "\theader -Server",
            ]
        );
        assert!(!rendered.contains("remote_ip"), "{rendered}");
        assert!(sip_tls_refusal_lines(&rendered).is_empty(), "{rendered}");
    }

    #[test]
    fn a_rate_limit_changes_the_site_and_nothing_else() {
        // Outside the HTTPS site, a limited render is the same render without the limit, byte for byte.
        let every = rules(&["192.0.2.0/24"], &["203.0.113.0/24"], &["192.0.2.10"]);
        let without = render(
            &stack_directory(),
            &every,
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let with = render(
            &stack_directory(),
            &limited(every, 500, 10),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let before_site =
            |rendered: &str| rendered[..rendered.find("\nhttps:// {\n").expect("site")].to_owned();
        assert_eq!(before_site(&with), before_site(&without));
        assert_ne!(with, without);
    }

    const FAKE_TOKEN: &str = "cfut_FAKEtokenFORtestsONLYnotREAL0123456789";
    const FAKE_ZONE_TOKEN: &str = "cfut_FAKEzoneTOKENforTESTSonlyNOTreal987654";
    const FAKE_SECRET_KEY: &str = "FAKEsecretFORtestsONLYnotREAL0000000000+/";

    fn cloudflare_wildcard() -> Wildcard {
        Wildcard {
            base: Hostname::parse("tenants.example.com").expect("a base"),
            provider: DnsProvider::Cloudflare {
                api_token: crate::wildcard_certificate::Credential::new(FAKE_TOKEN),
                zone_token: Some(crate::wildcard_certificate::Credential::new(
                    FAKE_ZONE_TOKEN,
                )),
            },
        }
    }

    fn route53_wildcard() -> Wildcard {
        Wildcard {
            base: Hostname::parse("tenants.example.com").expect("a base"),
            provider: DnsProvider::Route53 {
                region: "eu-central-1".to_owned(),
                access_key_id: "AKIAFAKEFORTESTS0000".to_owned(),
                secret_access_key: crate::wildcard_certificate::Credential::new(FAKE_SECRET_KEY),
                hosted_zone_id: Some("Z0FAKE0000".to_owned()),
            },
        }
    }

    fn with_wildcard(
        rules: &AddressRules,
        wildcard: &Wildcard,
        issuer: CertificateIssuer,
    ) -> String {
        render(
            &stack_directory(),
            rules,
            Some(wildcard),
            &console(),
            CertificateStorage::FileSystem,
            issuer,
        )
    }

    /// The wildcard site's lines, from its address to its closing brace, both included.
    fn wildcard_site_lines(rendered: &str) -> Vec<&str> {
        let lines: Vec<&str> = rendered.lines().collect();
        let start = lines
            .iter()
            .position(|line| line.starts_with("*.") && line.ends_with(" {"))
            .unwrap_or_else(|| panic!("no wildcard site in {rendered}"));
        let end = lines[start..]
            .iter()
            .position(|line| *line == "}")
            .expect("the site's end");
        lines[start..=start + end].to_vec()
    }

    /// A site's handling: its lines after its `tls` block, comments left out.
    fn handling(site: &[&str]) -> Vec<String> {
        let after_tls = site
            .iter()
            .position(|line| *line == "\t}")
            .expect("the tls block's end");
        site[after_tls + 1..]
            .iter()
            .filter(|line| !line.trim_start().starts_with('#'))
            .map(|line| (*line).to_owned())
            .collect()
    }

    #[test]
    fn a_cloudflare_wildcard_is_its_own_site_under_the_deployments_acme_issuer() {
        let rendered = with_wildcard(
            &AddressRules::default(),
            &cloudflare_wildcard(),
            CertificateIssuer::Acme,
        );
        let site: Vec<&str> = wildcard_site_lines(&rendered)
            .into_iter()
            .filter(|line| !line.trim_start().starts_with('#'))
            .collect();
        assert_eq!(
            site,
            vec![
                "*.tenants.example.com {",
                "\ttls {",
                "\t\tissuer {$SIPHON_PBX_CERTIFICATE_ISSUER:acme} {",
                "\t\t\tdns cloudflare {",
                &format!("\t\t\t\tapi_token {FAKE_TOKEN}"),
                &format!("\t\t\t\tzone_token {FAKE_ZONE_TOKEN}"),
                "\t\t\t}",
                "\t\t}",
                "\t}",
                "\t@internal path /internal /internal/*",
                "\trespond @internal 404",
                "\t@sip_websocket {",
                "\t\tpath /sip",
                "\t\theader Connection *Upgrade*",
                "\t\theader Upgrade websocket",
                "\t}",
                "\t@sip_websocket_with_origin {",
                "\t\tpath /sip",
                "\t\theader Connection *Upgrade*",
                "\t\theader Upgrade websocket",
                "\t\theader Origin *",
                "\t}",
                "\troute @sip_websocket {",
                "\t\tforward_auth @sip_websocket_with_origin siphon-pbx:9109 {",
                "\t\t\turi /ws/allowed",
                "\t\t}",
                "\t\treverse_proxy siphon-pbx:{$SIPHON_PBX_SIP_WS_UPSTREAM_PORT:5080} {",
                "\t\t\ttransport http {",
                "\t\t\t\tproxy_protocol v2",
                "\t\t\t}",
                "\t\t\tstream_close_delay 5m",
                "\t\t}",
                "\t}",
                "\treverse_proxy siphon-pbx:8080",
                "\theader -Server",
                "}",
            ]
        );
        // The on-demand site is still there, for every name outside the base.
        assert_eq!(
            rendered
                .matches("\nhttps:// {\n\ttls {\n\t\ton_demand\n")
                .count(),
            1
        );
    }

    #[test]
    fn a_route53_wildcard_names_its_region_key_and_zone() {
        let rendered = with_wildcard(
            &AddressRules::default(),
            &route53_wildcard(),
            CertificateIssuer::Acme,
        );
        let dns: Vec<&str> = wildcard_site_lines(&rendered)
            .into_iter()
            .skip_while(|line| !line.contains("dns route53 {"))
            .take(6)
            .collect();
        assert_eq!(
            dns,
            vec![
                "\t\t\tdns route53 {",
                "\t\t\t\tregion eu-central-1",
                "\t\t\t\taccess_key_id AKIAFAKEFORTESTS0000",
                &format!("\t\t\t\tsecret_access_key {FAKE_SECRET_KEY}"),
                "\t\t\t\thosted_zone_id Z0FAKE0000",
                "\t\t\t}",
            ]
        );
    }

    #[test]
    fn the_wildcard_site_handles_a_request_exactly_as_the_on_demand_site_does() {
        // Refusals, rate limit and proxy: one body, shared, so a name under the base is refused and limited
        // as every other name is.
        let every = limited(
            rules(&["192.0.2.0/24"], &["203.0.113.0/24"], &["192.0.2.10"]),
            300,
            60,
        );
        for wildcard in [cloudflare_wildcard(), route53_wildcard()] {
            let rendered = with_wildcard(&every, &wildcard, CertificateIssuer::Acme);
            let on_demand = &rendered[rendered.find("\nhttps:// {\n").expect("the site") + 1..];
            let on_demand: Vec<&str> = on_demand.lines().collect();
            let on_demand_end = on_demand.iter().position(|line| *line == "}").expect("end");
            let wildcard_site = wildcard_site_lines(&rendered);
            assert_eq!(
                handling(&wildcard_site),
                handling(&on_demand[..=on_demand_end])
            );
            assert!(
                handling(&wildcard_site)
                    .iter()
                    .any(|line| line.contains("rate_limit {")),
                "{rendered}"
            );
        }
    }

    #[test]
    fn a_wildcard_changes_nothing_else_but_keeps_caddy_from_saving_a_copy_of_its_credentials() {
        let every = rules(&["192.0.2.0/24"], &["203.0.113.0/24"], &["192.0.2.10"]);
        let without = render(
            &stack_directory(),
            &every,
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let with = with_wildcard(&every, &cloudflare_wildcard(), CertificateIssuer::Acme);
        // Everything before the wildcard's site is the render without one, but for the autosave option.
        let site = with
            .find("\n# The deployment's wildcard certificate")
            .expect("the site");
        assert_eq!(with[..site].replacen(NO_AUTOSAVE, "", 1), without, "{with}");
        assert_eq!(with.matches("persist_config off").count(), 1);
        // Without a wildcard nothing is said about saving: the default render is unchanged.
        assert!(!without.contains("persist_config"), "{without}");
    }

    #[test]
    fn under_caddys_own_authority_the_wildcard_is_issued_internally_and_no_credential_is_written() {
        let rendered = with_wildcard(
            &AddressRules::default(),
            &cloudflare_wildcard(),
            CertificateIssuer::Internal,
        );
        let tls: Vec<&str> = wildcard_site_lines(&rendered)
            .into_iter()
            .filter(|line| !line.trim_start().starts_with('#'))
            .take(4)
            .collect();
        assert_eq!(
            tls,
            vec![
                "*.tenants.example.com {",
                "\ttls {",
                "\t\tissuer internal",
                "\t}"
            ]
        );
        for secret in [FAKE_TOKEN, FAKE_ZONE_TOKEN] {
            assert!(!rendered.contains(secret), "{rendered}");
        }
        assert!(!rendered.contains("persist_config"), "{rendered}");
    }

    #[test]
    fn an_issuer_is_caddys_own_authority_only_when_it_says_internal() {
        assert_eq!(
            CertificateIssuer::classify("internal"),
            CertificateIssuer::Internal
        );
        for acme in ["", "acme", "acme https://acme.example.com/directory"] {
            assert_eq!(
                CertificateIssuer::classify(acme),
                CertificateIssuer::Acme,
                "{acme:?}"
            );
        }
    }

    #[test]
    fn a_credential_the_length_cut_falls_inside_is_not_left_half_there() {
        // The token starts just before the cut, so cutting first would leave its first part behind.
        let padding = "x".repeat(MAX_REASON_CHARS - 10);
        let body = format!(r#"{{"error":"{padding}{FAKE_TOKEN} and more"}}"#);
        let reason = reason_in(body.as_bytes(), &[FAKE_TOKEN]);
        assert!(!reason.contains(&FAKE_TOKEN[..10]), "{reason}");
        // The control: cleaned of nothing, the cut does leave the token's start behind.
        assert!(reason_in(body.as_bytes(), &[]).contains(&FAKE_TOKEN[..10]));
    }

    #[test]
    fn a_reason_is_cleaned_of_every_credential_and_keeps_the_rest() {
        let refused = ProxyError::Refused {
            status: 400,
            reason: format!("API token '{FAKE_TOKEN}' appears invalid; zone {FAKE_ZONE_TOKEN}"),
        };
        let cleaned = redact(refused, &cloudflare_wildcard().secrets()).to_string();
        assert!(!cleaned.contains(FAKE_TOKEN), "{cleaned}");
        assert!(!cleaned.contains(FAKE_ZONE_TOKEN), "{cleaned}");
        assert!(cleaned.contains("appears invalid"), "{cleaned}");
        assert_eq!(cleaned.matches(REDACTED).count(), 2, "{cleaned}");
    }

    /// A fresh directory of its own under the system's temporary directory. Kept short: a unix socket's
    /// path has to fit in 108 bytes.
    fn scratch(name: &str) -> ProxyDirectory {
        let directory =
            std::env::temp_dir().join(format!("pbx-caddy-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("scratch directory");
        ProxyDirectory::new(directory).expect("a plain scratch path")
    }

    #[test]
    fn the_default_render_is_the_caddyfile_in_the_repository() {
        // What a deployment that configures nothing runs. If this fails, the render changed what every
        // such deployment serves, and deploy/caddy/Caddyfile has to say so too.
        let shipped = include_str!("../../../deploy/caddy/Caddyfile");
        assert_eq!(
            render(
                &stack_directory(),
                &AddressRules::default(),
                None,
                &console(),
                CertificateStorage::FileSystem,
                CertificateIssuer::Acme
            ),
            shipped
        );
    }

    #[test]
    fn the_render_that_serves_turns_is_the_turns_caddyfile_in_the_repository() {
        // What a deployment with SIPHON_PBX_TURN_TLS and no rules runs, held beside the default one: deploy/e2e/tls.sh
        // compares the file Caddy runs with it when it is run with TURNS=1.
        let shipped = include_str!("../../../deploy/caddy/Caddyfile.turns");
        assert_eq!(render_turns(&AddressRules::default(), None, true), shipped);
    }

    #[test]
    fn the_admin_api_is_on_the_directorys_socket_inside_the_global_options() {
        let rendered = render(
            &stack_directory(),
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        let admin: Vec<&str> = rendered
            .lines()
            .filter(|line| line.trim_start().starts_with("admin "))
            .collect();
        assert_eq!(admin, vec!["\tadmin unix//proxy/admin.sock|0660"]);
        // In the global options block, which is the first block and closes before the site's opens.
        let global_opens = rendered.find("\n{\n").expect("a global options block");
        let site_opens = rendered.find("\nhttps:// {").expect("the HTTPS site");
        let admin_at = rendered.find("\tadmin unix/").expect("the admin option");
        assert!(
            global_opens < admin_at && admin_at < site_opens,
            "{rendered}"
        );
    }

    #[test]
    fn every_render_restates_where_the_admin_api_listens_for_its_own_directory() {
        // A load replaces the whole configuration, so a render naming no socket, or another directory's,
        // would move the API. The control beside it is the stack's own directory, above.
        let elsewhere = ProxyDirectory::new("/run/siphon-proxy").expect("a plain path");
        let rendered = render(
            &elsewhere,
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert!(
            rendered.contains("\n\tadmin unix//run/siphon-proxy/admin.sock|0660\n"),
            "{rendered}"
        );
        assert!(!rendered.contains("unix//proxy/"), "{rendered}");
    }

    #[test]
    fn a_directory_the_render_cannot_name_as_one_token_is_refused() {
        for refused in [
            "proxy",
            "./proxy",
            "/proxy dir",
            "/proxy|0666",
            "/pro\"xy",
            "/proxy/../etc",
            "/proxy\n",
        ] {
            assert!(ProxyDirectory::new(refused).is_err(), "{refused:?}");
        }
        for allowed in ["/proxy", "/run/caddy-admin", "/var/lib/siphon_pbx.proxy"] {
            assert!(ProxyDirectory::new(allowed).is_ok(), "{allowed:?}");
        }
    }

    #[test]
    fn writing_creates_then_leaves_alone_then_replaces_the_file_readable_by_its_group_alone() {
        let directory = scratch("write");
        assert_eq!(write(&directory, "one\n"), Ok(Written::Created));
        let mode = std::fs::metadata(directory.config_file())
            .expect("the file")
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(mode, CONFIG_FILE_MODE, "{mode:o}");
        assert_eq!(write(&directory, "one\n"), Ok(Written::Unchanged));
        assert_eq!(write(&directory, "two\n"), Ok(Written::Replaced));
        assert_eq!(
            std::fs::read_to_string(directory.config_file()).expect("the file"),
            "two\n"
        );
        assert!(!directory.path().join("Caddyfile.partial").exists());
        let _ = std::fs::remove_dir_all(directory.path());
    }

    /// What a stand-in for Caddy's admin API saw of the one request it was sent.
    #[derive(Debug, Default)]
    struct Seen {
        head: String,
        body: String,
    }

    /// A stand-in for Caddy's admin API on a unix socket in `directory`, answering one request with
    /// `status` and `body`.
    fn caddy_answering(
        directory: &ProxyDirectory,
        status: u16,
        body: &'static str,
    ) -> tokio::task::JoinHandle<Seen> {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let listener =
            tokio::net::UnixListener::bind(directory.admin_socket()).expect("bind the socket");
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("a connection");
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let count = stream.read(&mut buffer).await.expect("the request");
                if count == 0 {
                    break;
                }
                bytes.extend_from_slice(&buffer[..count]);
                let text = String::from_utf8_lossy(&bytes).into_owned();
                if let Some(end) = text.find("\r\n\r\n") {
                    let length: usize = text[..end]
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse().ok())?
                        })
                        .unwrap_or(0);
                    if bytes.len() >= end + 4 + length {
                        break;
                    }
                }
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let (head, body_seen) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
            let answer = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.expect("answer");
            stream.flush().await.expect("flush");
            Seen {
                head: head.to_owned(),
                body: body_seen.to_owned(),
            }
        })
    }

    #[tokio::test]
    async fn a_load_posts_the_render_to_load_as_a_caddyfile_down_the_socket() {
        let directory = scratch("load");
        let caddy = caddy_answering(&directory, 200, "");
        let rendered = render(
            &directory,
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        );
        assert_eq!(load(&directory.admin_socket(), &rendered).await, Ok(()));
        let seen = caddy.await.expect("the stand-in");
        let head = seen.head.to_ascii_lowercase();
        assert!(
            seen.head.starts_with("POST /load HTTP/1.1\r\n"),
            "{}",
            seen.head
        );
        assert!(
            head.contains("\r\ncontent-type: text/caddyfile"),
            "{}",
            seen.head
        );
        assert!(
            head.contains(&format!("\r\ncontent-length: {}", rendered.len())),
            "{}",
            seen.head
        );
        assert_eq!(seen.body, rendered);
        let _ = std::fs::remove_dir_all(directory.path());
    }

    #[tokio::test]
    async fn applying_loads_first_and_then_writes_what_caddy_took() {
        let directory = scratch("apply");
        let caddy = caddy_answering(&directory, 200, "");
        assert_eq!(
            apply(
                &directory,
                &AddressRules::default(),
                None,
                &console(),
                CertificateStorage::FileSystem,
                CertificateIssuer::Acme
            )
            .await,
            Ok(Written::Created)
        );
        let seen = caddy.await.expect("the stand-in");
        let written = std::fs::read_to_string(directory.config_file()).expect("the file");
        assert_eq!(written, seen.body);
        assert_eq!(
            written,
            render(
                &directory,
                &AddressRules::default(),
                None,
                &console(),
                CertificateStorage::FileSystem,
                CertificateIssuer::Acme
            )
        );
        let _ = std::fs::remove_dir_all(directory.path());
    }

    #[tokio::test]
    async fn a_refused_load_surfaces_caddys_reason_and_writes_nothing() {
        let directory = scratch("refused");
        std::fs::write(directory.config_file(), "what Caddy is running\n").expect("the old file");
        let caddy = caddy_answering(
            &directory,
            400,
            r#"{"error":"loading new config: adapting config using caddyfile: Caddyfile:3: unrecognized directive: nonsense"}"#,
        );
        let answer = apply(
            &directory,
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        )
        .await;
        assert_eq!(
            answer,
            Err(ProxyError::Refused {
                status: 400,
                reason: "loading new config: adapting config using caddyfile: Caddyfile:3: unrecognized directive: nonsense".to_owned()
            })
        );
        let message = answer.expect_err("refused").to_string();
        assert!(message.contains("kept the one it had"), "{message}");
        assert!(message.contains("unrecognized directive"), "{message}");
        caddy.await.expect("the stand-in");
        // The file a restarted Caddy would start on is still the one it is running.
        assert_eq!(
            std::fs::read_to_string(directory.config_file()).expect("the file"),
            "what Caddy is running\n"
        );
        let _ = std::fs::remove_dir_all(directory.path());
    }

    /// What Cloudflare's plugin answers a token it finds malformed, quoting it.
    const QUOTING_REFUSAL: &str = r#"{"error":"loading new config: provision dns.providers.cloudflare: API token 'cfut_FAKEtokenFORtestsONLYnotREAL0123456789' appears invalid"}"#;

    #[tokio::test]
    async fn a_refusal_that_quotes_a_credential_is_logged_and_returned_without_it() {
        let directory = scratch("quoting");
        let caddy = caddy_answering(&directory, 400, QUOTING_REFUSAL);
        let answer = apply(
            &directory,
            &AddressRules::default(),
            Some(&cloudflare_wildcard()),
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        )
        .await;
        let seen = caddy.await.expect("the stand-in");
        // The positive control: the load carried the token, and the stand-in quoted it back.
        assert!(seen.body.contains(FAKE_TOKEN));
        assert!(QUOTING_REFUSAL.contains(FAKE_TOKEN));
        let message = answer.expect_err("refused").to_string();
        assert!(!message.contains(FAKE_TOKEN), "{message}");
        assert!(message.contains("appears invalid"), "{message}");
        assert!(!directory.config_file().exists());
        let _ = std::fs::remove_dir_all(directory.path());
    }

    #[tokio::test]
    async fn an_answer_that_is_not_caddys_json_is_still_the_reason() {
        let directory = scratch("text");
        let caddy = caddy_answering(&directory, 500, "internal trouble");
        assert_eq!(
            load(&directory.admin_socket(), "x").await,
            Err(ProxyError::Refused {
                status: 500,
                reason: "internal trouble".to_owned()
            })
        );
        caddy.await.expect("the stand-in");
        let _ = std::fs::remove_dir_all(directory.path());
    }

    #[tokio::test]
    async fn no_caddy_on_the_socket_is_unreachable_and_writes_nothing() {
        let directory = scratch("absent");
        let answer = apply(
            &directory,
            &AddressRules::default(),
            None,
            &console(),
            CertificateStorage::FileSystem,
            CertificateIssuer::Acme,
        )
        .await;
        assert!(
            matches!(answer, Err(ProxyError::Unreachable(_))),
            "{answer:?}"
        );
        assert!(!directory.config_file().exists());
        let _ = std::fs::remove_dir_all(directory.path());
    }

    /// The compose services, by file, as far as this module cares about them.
    #[derive(Deserialize)]
    struct ComposeFile {
        #[serde(default)]
        services: std::collections::BTreeMap<String, Service>,
    }

    #[derive(Deserialize, Default)]
    struct Service {
        #[serde(default)]
        volumes: Vec<String>,
        #[serde(default)]
        group_add: Vec<String>,
        #[serde(default)]
        command: Vec<String>,
        #[serde(default)]
        environment: std::collections::BTreeMap<String, String>,
    }

    fn tls_layer() -> ComposeFile {
        serde_saphyr::from_str(include_str!("../../../deploy/docker-compose.tls.yml"))
            .expect("docker-compose.tls.yml")
    }

    #[test]
    fn the_tls_layer_runs_caddy_on_the_render_with_the_group_both_containers_share() {
        let layer = tls_layer();
        let group = PROXY_GROUP.to_string();
        let mount = format!("proxy:{}", stack_directory().path().display());
        for name in ["caddy", "siphon-pbx", "init-proxy"] {
            let service = layer
                .services
                .get(name)
                .unwrap_or_else(|| panic!("no {name}"));
            assert!(
                service.volumes.contains(&mount),
                "{name}: {:?}",
                service.volumes
            );
        }
        for name in ["caddy", "siphon-pbx"] {
            assert_eq!(
                layer.services[name].group_add,
                vec![group.clone()],
                "{name}"
            );
        }
        let config = stack_directory().config_file().display().to_string();
        assert_eq!(
            layer.services["caddy"].command,
            vec![
                "caddy",
                "run",
                "--config",
                config.as_str(),
                "--adapter",
                "caddyfile"
            ]
        );
        assert_eq!(
            layer.services["init-proxy"].command,
            vec!["init-proxy", "/proxy"]
        );
        // The static file is no longer what Caddy runs.
        assert!(
            !layer.services["caddy"]
                .volumes
                .iter()
                .any(|volume| volume.contains("Caddyfile")),
            "{:?}",
            layer.services["caddy"].volumes
        );
    }

    #[test]
    fn caddy_alone_holds_the_storage_connection_string_and_the_renderers_see_only_which_storage() {
        // One setting for the operator, SIPHON_PBX_CADDY_STORAGE_DSN. Caddy gets the connection string;
        // init-proxy and siphon-pbx, which render, get only `postgresql` when it is set and nothing when it
        // is not, so the two can never disagree and the renderers never hold the password.
        let layer = tls_layer();
        assert_eq!(
            layer.services["caddy"]
                .environment
                .get(STORAGE_DSN_VARIABLE)
                .map(String::as_str),
            Some("${SIPHON_PBX_CADDY_STORAGE_DSN:-}")
        );
        for name in ["init-proxy", "siphon-pbx"] {
            let environment = &layer.services[name].environment;
            assert_eq!(
                environment
                    .get("SIPHON_PBX_CADDY_STORAGE")
                    .map(String::as_str),
                Some("${SIPHON_PBX_CADDY_STORAGE_DSN:+postgresql}"),
                "{name}"
            );
            assert!(
                !environment.contains_key(STORAGE_DSN_VARIABLE),
                "{name}: {environment:?}"
            );
            for (variable, value) in environment {
                assert!(
                    !value.contains("${SIPHON_PBX_CADDY_STORAGE_DSN:-")
                        && !value.contains("${SIPHON_PBX_CADDY_STORAGE_DSN}"),
                    "{name} is given the connection string itself as {variable}: {value}"
                );
            }
        }
    }

    #[test]
    fn no_other_service_in_any_layer_mounts_the_proxy_volume() {
        let layers = [
            include_str!("../../../deploy/docker-compose.yml"),
            include_str!("../../../deploy/docker-compose.telephony.yml"),
            include_str!("../../../deploy/docker-compose.tls.yml"),
            include_str!("../../../deploy/docker-compose.tls-host.yml"),
            include_str!("../../../deploy/docker-compose.host.yml"),
        ];
        let mut mounting = BTreeSet::new();
        for layer in layers {
            let file: ComposeFile = serde_saphyr::from_str(layer).expect("a compose file");
            for (name, service) in file.services {
                if service
                    .volumes
                    .iter()
                    .any(|volume| volume.starts_with("proxy:"))
                {
                    mounting.insert(name);
                }
            }
        }
        assert_eq!(
            mounting,
            BTreeSet::from([
                "caddy".to_owned(),
                "init-proxy".to_owned(),
                "siphon-pbx".to_owned()
            ])
        );
    }
}
