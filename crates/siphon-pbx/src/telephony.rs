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
use siphon_pbx_core::siphon_sip::{Telephony, render};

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
/// Where the compose file mounts the temporary handover script.
const SCRIPT_PATH: &str = "/etc/siphon/handover/pbx_handover.py";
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
) -> Result<Written, String> {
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
    let telephony = Telephony {
        advertised_address: advertised_address.to_owned(),
        sip_listen: SIP_LISTEN.to_owned(),
        script_path: SCRIPT_PATH.to_owned(),
        control_listen: CONTROL_LISTEN.to_owned(),
        control_app: DEFAULT_CONTROL_APP.to_owned(),
        control_token: secret(secrets, "control_token")?,
        engine_address: ENGINE_ADDRESS.to_owned(),
        engine_secret: secret(secrets, "media_engine_secret")?,
        hep_endpoint: HEP_ENDPOINT.to_owned(),
        metrics_listen: METRICS_LISTEN.to_owned(),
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
            init(&scratch.secrets(), &scratch.config(), " 192.0.2.10 "),
            Ok(Written::Created)
        );
        let expected = render(&Telephony {
            advertised_address: "192.0.2.10".to_owned(),
            sip_listen: "0.0.0.0:5060".to_owned(),
            script_path: "/etc/siphon/handover/pbx_handover.py".to_owned(),
            control_listen: "127.0.0.1:9092".to_owned(),
            control_app: "pbx".to_owned(),
            control_token: "3f9a0c5e7b1d".to_owned(),
            engine_address: "127.0.0.1:8081".to_owned(),
            engine_secret: "a1b2c3d4e5f6".to_owned(),
            hep_endpoint: "127.0.0.1:9060".to_owned(),
            metrics_listen: "0.0.0.0:8888".to_owned(),
        })
        .expect("render");
        assert_eq!(scratch.written(), expected);
    }

    #[cfg(unix)]
    #[test]
    fn only_its_owner_can_read_the_file() {
        use std::os::unix::fs::PermissionsExt;
        let scratch = Scratch::new("private").with_secrets();
        init(&scratch.secrets(), &scratch.config(), "192.0.2.10").expect("init");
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
            init(&scratch.secrets(), &scratch.config(), "192.0.2.10"),
            Ok(Written::Created)
        );
        assert_eq!(
            init(&scratch.secrets(), &scratch.config(), "192.0.2.10"),
            Ok(Written::Unchanged)
        );
        assert_eq!(
            init(&scratch.secrets(), &scratch.config(), "198.51.100.7"),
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
        let error =
            init(&scratch.secrets(), &scratch.config(), "192.0.2.10").expect_err("no secrets yet");
        assert!(error.contains("control_token"), "{error}");
        assert!(!scratch.config().join(CONFIG_FILE).exists());
    }

    #[test]
    fn an_address_siphon_sip_could_not_use_is_refused() {
        let scratch = Scratch::new("address").with_secrets();
        for address in ["", "   ", "192.0.2.10 198.51.100.7", "${HOSTNAME}"] {
            assert!(
                init(&scratch.secrets(), &scratch.config(), address).is_err(),
                "{address:?}"
            );
        }
        assert!(!scratch.config().join(CONFIG_FILE).exists());
    }
}
