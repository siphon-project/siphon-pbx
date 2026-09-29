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

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::net::Ipv4Addr;
use std::path::Path;

use siphon_pbx_core::config::DEFAULT_CONTROL_APP;
use siphon_pbx_core::siphon_sip::{RegistrantEntry, Telephony, render};

/// siphon-sip takes SIP on every interface of the shared namespace.
const SIP_LISTEN: &str = "0.0.0.0:5060";
/// siphon-sip's control plane, on loopback only: siphon-pbx is its one client.
const CONTROL_LISTEN: &str = "127.0.0.1:9092";
/// siphon-rtp's control listener.
const ENGINE_ADDRESS: &str = "127.0.0.1:8081";
/// siphon-pbx's HEP collector.
const HEP_ENDPOINT: &str = "127.0.0.1:9060";
/// siphon-sip's Prometheus listener, for the stack's Prometheus (the compose file publishes it nowhere).
const METRICS_LISTEN: &str = "0.0.0.0:8888";
/// siphon-sip's admin HTTP API, on loopback only, like the control plane above and for the same reason:
/// siphon-pbx is its one client and the two share a network namespace. It is what the operator console's
/// System view reads siphon-sip's own state through, and it carries a bearer token, so it is bound where
/// only the three containers of that namespace can reach it and published nowhere.
///
/// The port is free of every other listener in the shared namespace: SIP 5060, the TLS hop 5061,
/// siphon-pbx 8080, the engine's control 8081, the register script's route 8090, siphon-sip's metrics
/// 8888, HEP 9060, the engine's metrics 9091, siphon-sip's control 9092, siphon-pbx's metrics 9109, and
/// the media window from 30000 up. siphon-sip's own documentation suggests 9091 for this, which is the
/// engine's metrics port here, so it is deliberately not that.
const ADMIN_LISTEN: &str = "127.0.0.1:9093";
/// Where siphon-sip takes the proxy's re-encrypted SIP/TLS when nothing says otherwise: every
/// interface of the compose network, on the same port a phone dials, which is how the proxy reaches it
/// from its own container.
///
/// Sharing the phone's port is deliberate here and is why it stays. siphon-sip writes the port it
/// **bound** into the Contact and Record-Route it hands a phone (`advertise` sets the host only), so a
/// hop on a port of its own tells a phone to send in-dialog requests somewhere the proxy does not
/// listen. On the compose network the proxy and this hop are in different namespaces, so the same
/// number is free on both and the phone is told a port that is actually served. A stack on the host's
/// own namespace has no such luxury — there the proxy holds that port — so it overrides the variable
/// below, and accepts that a phone can only reach this hop by reusing the connection its ring arrived
/// on (upstream P23 asks for an advertised port so that compromise can go away).
const TLS_LISTEN: &str = "0.0.0.0:5061";
/// What overrides it.
const TLS_LISTEN_VARIABLE: &str = "SIPHON_PBX_SIP_TLS_LISTEN";
/// Where the compose file mounts the minimal REGISTER script. Calls need no script (`control.inbound`).
const SCRIPT_PATH: &str = "/etc/siphon/scripts/pbx_register.py";
/// The login role siphon-sip's credential backend connects as: a member of `siphon_sip_auth`, which can
/// read only the `sip_credentials` view. Its password is generated into the `sip_auth_password` secret.
const CREDENTIALS_ROLE: &str = "siphon_sip";
/// Where siphon-sip reaches Postgres: the compose service, on the shared default network.
const CREDENTIALS_DATABASE: &str = "postgres:5432/siphon_pbx";
/// Where siphon-sip reaches siphon-pbx: the two share a network namespace in the telephony stack.
const INTERNAL_URL: &str = "http://127.0.0.1:8080";
/// The route siphon-sip polls for the carriers a call may go out through.
const GATEWAY_PATH: &str = "/internal/gateways";
/// Where an operator (or a compose layer that knows the shape) names the networks the TLS proxy reaches
/// siphon-sip's TLS listener from, comma-separated CIDRs. Unset means: read them off this container's own
/// routing table.
const PROXY_CIDR_VARIABLE: &str = "SIPHON_PBX_SIP_TLS_PROXY_CIDR";
/// The routing table this reads the container's own networks from. Linux only, which the container is.
const ROUTE_TABLE: &str = "/proc/net/route";
/// Where an operator puts the APIBAN key, when the deployment has one. See [`apiban_api_key`].
const APIBAN_KEY_VARIABLE: &str = "SIPHON_PBX_APIBAN_KEY";

/// The file siphon-sip is started with, inside the configuration directory.
pub const CONFIG_FILE: &str = "siphon.yaml";

/// What became of siphon-sip's configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Created,
    /// A running siphon-sip keeps what it read at start until it is restarted.
    Replaced,
    Unchanged,
}

/// Write siphon-sip's configuration into `config_directory`, taking the secrets from `secrets`.
/// `advertised_address` is the address phones and trunks reach this machine at, and
/// `sip_tls_proxy_cidrs` the networks the TLS proxy opens the re-encrypted SIP hop from (see
/// [`sip_tls_proxy_cidrs`]). `trunk_networks` are the networks the configured trunks are reached at or
/// send from, which the abuse controls exempt because a carrier cannot clear its own ban score.
/// `apiban_api_key` is the community blocklist's key if the deployment has one (see
/// [`apiban_api_key`]); `None` renders no such block.
pub fn init(
    secrets: &Path,
    config_directory: &Path,
    advertised_address: &str,
    registrants: Vec<RegistrantEntry>,
    sip_tls_proxy_cidrs: Vec<String>,
    trunk_networks: Vec<String>,
    apiban_api_key: Option<String>,
) -> Result<Written, String> {
    // Best effort: an installation without the token simply serves no carriers.
    let gateway_token = secret(secrets, "registration_token").ok();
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
        "postgresql://{CREDENTIALS_ROLE}:{}@{CREDENTIALS_DATABASE}",
        secret(secrets, "sip_auth_password")?
    );
    let telephony = Telephony {
        advertised_address: advertised_address.to_owned(),
        // domain.local bootstraps with the advertised address; the REGISTER script authenticates each
        // organisation's phones against their own SIP domain as realm, whatever host they reach.
        local_domains: vec![advertised_address.to_owned()],
        sip_listen: SIP_LISTEN.to_owned(),
        script_path: SCRIPT_PATH.to_owned(),
        credentials_url,
        control_listen: CONTROL_LISTEN.to_owned(),
        control_app: DEFAULT_CONTROL_APP.to_owned(),
        control_token: secret(secrets, "control_token")?,
        engine_address: ENGINE_ADDRESS.to_owned(),
        engine_secret: secret(secrets, "media_engine_secret")?,
        hep_endpoint: HEP_ENDPOINT.to_owned(),
        metrics_listen: METRICS_LISTEN.to_owned(),
        admin_listen: ADMIN_LISTEN.to_owned(),
        // Not best-effort, unlike the gateway token above: without it siphon-sip would leave every
        // registration, live call and ban readable by anything in the namespace and refuse to serve the
        // log tail at all, so a missing secret file stops the render rather than degrading it.
        admin_token: secret(secrets, "admin_token")?,
        tls_listen: std::env::var(TLS_LISTEN_VARIABLE)
            .ok()
            .map(|listen| listen.trim().to_owned())
            .filter(|listen| !listen.is_empty())
            .unwrap_or_else(|| TLS_LISTEN.to_owned()),
        // siphon-sip reads the carriers from siphon-pbx over loopback, with the same shared token the
        // REGISTER script pushes registration state with. Without the token there is no way to serve
        // them safely, so no gateway block is rendered and no call can be placed out.
        gateway_url: gateway_token
            .is_some()
            .then(|| format!("{INTERNAL_URL}{GATEWAY_PATH}")),
        gateway_auth_header: gateway_token
            .map(|token| format!("Bearer {token}"))
            .unwrap_or_default(),
        registrants,
        sip_tls_proxy_cidrs,
        trunk_networks,
        // Blank is dropped by the renderer, so an unset variable and no variable are one thing.
        apiban_api_key,
    };
    let document = render(&telephony).map_err(|error| error.to_string())?;

    std::fs::create_dir_all(config_directory)
        .map_err(|error| format!("cannot create {}: {error}", config_directory.display()))?;
    let path = config_directory.join(CONFIG_FILE);
    let written = match std::fs::read_to_string(&path) {
        Ok(existing) if existing == document => return Ok(Written::Unchanged),
        Ok(_) => Written::Replaced,
        Err(error) if error.kind() == ErrorKind::NotFound => Written::Created,
        Err(error) => return Err(format!("cannot read {}: {error}", path.display())),
    };

    // Written beside it and renamed over it, so siphon-sip never starts on half a file.
    let partial = config_directory.join(format!("{CONFIG_FILE}.partial"));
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
        // It holds the control token and the engine secret in the clear.
        options.mode(0o600);
    }
    let mut file = options
        .open(&partial)
        .map_err(|error| format!("cannot create {}: {error}", partial.display()))?;
    file.write_all(document.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(|error| format!("cannot write {}: {error}", partial.display()))?;
    std::fs::rename(&partial, &path)
        .map_err(|error| format!("cannot move {} into place: {error}", path.display()))?;
    Ok(written)
}

/// The networks the TLS proxy reaches siphon-sip from, which are the ones its abuse controls exempt.
///
/// `SIPHON_PBX_SIP_TLS_PROXY_CIDR` wins when it is set: a compose layer that knows the topology says it
/// outright (loopback, on the host network namespace), and so does an operator who pinned the proxy's
/// address. Otherwise it is the networks this container is attached to, which in the compose stack is the
/// project's own bridge — the proxy's network, and the only one from which anything reaches siphon-sip's
/// TLS listener, since nothing publishes it.
///
/// Discovering it beats naming an address family it is probably in: Docker picks the subnet, and the
/// alternative was exempting all of `10.0.0.0/8`, `172.16.0.0/12` and `192.168.0.0/16` to be sure of
/// covering one container. It also re-derives itself, because this runs on every `compose up` and the
/// file is rewritten when what it says has changed.
pub fn sip_tls_proxy_cidrs() -> Result<Vec<String>, String> {
    if let Some(configured) = std::env::var(PROXY_CIDR_VARIABLE).ok().and_then(|value| {
        let cidrs: Vec<String> = value
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect();
        (!cidrs.is_empty()).then_some(cidrs)
    }) {
        return Ok(configured);
    }
    let table = std::fs::read_to_string(ROUTE_TABLE)
        .map_err(|error| format!("cannot read {ROUTE_TABLE}: {error}"))?;
    let networks = attached_networks(&table);
    if networks.is_empty() {
        return Err(format!(
            "cannot tell which network the TLS proxy reaches siphon-sip from: {ROUTE_TABLE} names no \
             attached network. Set {PROXY_CIDR_VARIABLE} to the proxy's CIDR"
        ));
    }
    Ok(networks)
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

#[cfg(test)]
mod tests {
    use super::*;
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
                " 192.0.2.10 ",
                Vec::new(),
                proxy_cidrs(),
                Vec::new(),
                None,
            ),
            Ok(Written::Created)
        );
        let expected = render(&rendered_telephony()).expect("render");
        assert_eq!(scratch.written(), expected);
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
            admin_listen: ADMIN_LISTEN.to_owned(),
            admin_token: "5c4b3a2f1e0d".to_owned(),
            tls_listen: TLS_LISTEN.to_owned(),
            // This scratch writes no registration token, so no carriers are served and no gateway
            // block is rendered.
            gateway_url: None,
            gateway_auth_header: String::new(),
            registrants: Vec::new(),
            sip_tls_proxy_cidrs: proxy_cidrs(),
            trunk_networks: Vec::new(),
            apiban_api_key: None,
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_its_owner_can_read_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("private").with_secrets();
        init(
            &scratch.secrets(),
            &scratch.config(),
            "192.0.2.10",
            Vec::new(),
            proxy_cidrs(),
            Vec::new(),
            None,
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
            "192.0.2.10",
            Vec::new(),
            proxy_cidrs(),
            carriers.clone(),
            None,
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
            "192.0.2.10",
            Vec::new(),
            proxy_cidrs(),
            Vec::new(),
            Some(FAKE_APIBAN_KEY.to_owned()),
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
                "192.0.2.10",
                Vec::new(),
                proxy_cidrs(),
                Vec::new(),
                key.clone(),
            )
            .expect("init");
            let written = scratch.written();
            assert!(!written.contains("apiban"), "{key:?} rendered:\n{written}");
            assert_eq!(written, render(&rendered_telephony()).expect("render"));
        }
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
    fn the_file_is_left_alone_until_what_it_says_changes() {
        let scratch = Scratch::new("unchanged").with_secrets();
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                "192.0.2.10",
                Vec::new(),
                proxy_cidrs(),
                Vec::new(),
                None,
            ),
            Ok(Written::Created)
        );
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                "192.0.2.10",
                Vec::new(),
                proxy_cidrs(),
                Vec::new(),
                None,
            ),
            Ok(Written::Unchanged)
        );
        // A network Docker moved the stack onto is a change like any other, so the file follows it and
        // siphon-sip is restarted onto it rather than refusing the proxy's connections.
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                "192.0.2.10",
                Vec::new(),
                vec!["198.51.100.0/24".to_owned()],
                Vec::new(),
                None,
            ),
            Ok(Written::Replaced)
        );
        assert!(scratch.written().contains("198.51.100.0/24"));
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                "198.51.100.7",
                Vec::new(),
                proxy_cidrs(),
                Vec::new(),
                None,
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
            "192.0.2.10",
            Vec::new(),
            proxy_cidrs(),
            Vec::new(),
            None,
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
                    address,
                    Vec::new(),
                    proxy_cidrs(),
                    Vec::new(),
                    None,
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
            "192.0.2.10",
            Vec::new(),
            vec!["192.0.2.7".to_owned()],
            Vec::new(),
            None,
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
}
