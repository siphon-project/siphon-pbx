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

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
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
/// `advertised_address` is the address phones and trunks reach this machine at.
pub fn init(
    secrets: &Path,
    config_directory: &Path,
    advertised_address: &str,
    registrants: Vec<RegistrantEntry>,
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

    #[test]
    fn siphon_sip_is_configured_for_the_shared_namespace_with_the_stacks_secrets() {
        let scratch = Scratch::new("configured").with_secrets();
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                " 192.0.2.10 ",
                Vec::new()
            ),
            Ok(Written::Created)
        );
        let expected = render(&Telephony {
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
            tls_listen: TLS_LISTEN.to_owned(),
            // This scratch writes no registration token, so no carriers are served and no gateway
            // block is rendered.
            gateway_url: None,
            gateway_auth_header: String::new(),
            registrants: Vec::new(),
        })
        .expect("render");
        assert_eq!(scratch.written(), expected);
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
        )
        .expect("init");
        let mode = std::fs::metadata(scratch.config().join(CONFIG_FILE))
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn the_file_is_left_alone_until_what_it_says_changes() {
        let scratch = Scratch::new("unchanged").with_secrets();
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                "192.0.2.10",
                Vec::new()
            ),
            Ok(Written::Created)
        );
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                "192.0.2.10",
                Vec::new()
            ),
            Ok(Written::Unchanged)
        );
        assert_eq!(
            init(
                &scratch.secrets(),
                &scratch.config(),
                "198.51.100.7",
                Vec::new()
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
                init(&scratch.secrets(), &scratch.config(), address, Vec::new()).is_err(),
                "{address:?}"
            );
        }
        assert!(!scratch.config().join(CONFIG_FILE).exists());
    }
}
