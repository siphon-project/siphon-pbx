//! `siphon-pbx init-secrets [--key-owner <uid>] <dir>`: the compose stack's one-shot init step.
//!
//! Creates each secret the stack needs as a file in `<dir>` (a named volume), unless it exists:
//! running it again never changes a secret the database was initialised with. Secrets are random
//! and never pass through a command line or an environment variable.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::Path;

use siphon_pbx_core::password::random_hex;
use siphon_pbx_core::seal::KEY_LEN;

/// Secrets the stack reads, by file name: the database password, the token siphon-pbx presents to
/// siphon-sip's control plane, the secret siphon-sip presents to siphon-rtp (siphon-sip is configured
/// with the same token and secret; see `telephony.rs`), the password of the login role siphon-sip's
/// credential backend connects as (siphon-pbx sets it on the role at start), the token siphon-sip's
/// script and provisioning polls present on siphon-pbx's internal routes, and the token siphon-pbx
/// presents to siphon-sip's admin API.
///
/// The admin token is not optional the way an unused secret would be: siphon-sip's `auth.protect_reads`
/// gates every read on it, and its log tail refuses to start without a token at all, so the token is
/// what turns those capabilities on rather than merely what protects them.
///
/// The voice runtime's token is created here although the runtime itself is an opt-in overlay. A secret
/// is a file, and creating one costs nothing; what turns running bots on is the overlay setting
/// `SIPHON_PBX_VOICE_RUNTIME_URL` and pointing both sides at this file. Making the overlay create it
/// instead would mean a stack that deployed the overlay after `init-secrets` had a volume missing one
/// secret, and the whole point of this step is that there is one place they come from.
///
/// The TURN secret is the same kind of file: siphon-rtp reads it with `--turn-secret-file` and siphon-pbx
/// with `SIPHON_PBX_TURN_SECRET_FILE`, both trimming it the same way, and only the TURN overlay points
/// either at it.
///
/// The Valkey password is what the telephony stack's own Valkey requires (`requirepass`) and what
/// init-telephony splices into siphon-sip's registrar URL, so the registrar store answers only siphon-sip.
const SECRETS: [&str; 9] = [
    "postgres_password",
    "control_token",
    "media_engine_secret",
    "sip_auth_password",
    "registration_token",
    "admin_token",
    "voice_runtime_token",
    "turn_secret",
    "valkey_password",
];

/// The file holding the master key, which siphon-pbx seals the secrets it keeps in the database
/// under, as 64 hexadecimal characters.
pub const MASTER_KEY: &str = "master_key";

/// The environment variable the TLS layer (`docker-compose.tls.yml`) sets on the `init-secrets` one-shot, and
/// the file that one-shot keeps in the secrets volume to match it.
///
/// **Why a marker.** `init-telephony` must trust the TLS proxy's own address, and so must know whether the
/// stack has a proxy at all: the layer cannot say so on `init-telephony` itself without breaking a stack that
/// uses it with no telephony layer, and DNS cannot say so, since a proxy that is not yet running resolves no
/// better than one that does not exist. This one-shot is the service every layer combination has and
/// `init-telephony` already waits for, so the layer's one line of configuration lands here and the answer is
/// in the volume `init-telephony` already mounts. It is written or removed on every run, so removing the layer
/// removes the marker, and a stack without the layer never waits for a proxy.
pub const TLS_PROXY_LAYER_VARIABLE: &str = "SIPHON_PBX_TLS_PROXY_LAYER";
/// The marker's file name in the secrets volume. See [`TLS_PROXY_LAYER_VARIABLE`].
pub const TLS_PROXY_LAYER_MARKER: &str = "tls_proxy_layer";

/// Keep the marker in step with whether the TLS layer is in the stack: written when `present`, removed when
/// not.
pub fn mark_tls_proxy_layer(directory: &Path, present: bool) -> Result<(), String> {
    let path = directory.join(TLS_PROXY_LAYER_MARKER);
    if present {
        return std::fs::write(&path, b"1")
            .map_err(|error| format!("cannot write {}: {error}", path.display()));
    }
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
    }
}

/// The uid the siphon-pbx image runs as (the `useradd` in the Dockerfile), which the master key is
/// given to unless `--key-owner` names another.
pub const DEFAULT_KEY_OWNER: u32 = 10001;

/// Create the missing secrets, giving the master key to `key_owner`; returns the names of the files
/// created.
pub fn init(directory: &Path, key_owner: u32) -> Result<Vec<&'static str>, String> {
    std::fs::create_dir_all(directory)
        .map_err(|error| format!("cannot create {}: {error}", directory.display()))?;
    let mut created = Vec::new();
    for name in SECRETS {
        let path = directory.join(name);
        let secret = random_hex(24).map_err(|error| error.to_string())?;
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            // Readable by the other containers of the stack (Postgres runs as its own user), and
            // by nothing else: only those containers mount the volume.
            options.mode(0o644);
        }
        match options.open(&path) {
            Ok(mut file) => {
                file.write_all(secret.as_bytes())
                    .map_err(|error| format!("cannot write {}: {error}", path.display()))?;
                created.push(name);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(format!("cannot create {}: {error}", path.display())),
        }
    }
    if create_master_key(&directory.join(MASTER_KEY), key_owner)? {
        created.push(MASTER_KEY);
    }
    Ok(created)
}

/// Create the master key unless it exists; whether it was created.
///
/// Unlike the other secrets, only siphon-pbx may read it: it is 0600 and owned by the uid siphon-pbx
/// runs as. Postgres and siphon-rtp mount the same volume for their own secrets and have no business
/// with the key every trunk password is sealed under. The file is given away before the key is
/// written into it, and a file that cannot be given away is removed again, so a second run as root
/// or with the right `--key-owner` creates it properly instead of keeping a key siphon-pbx cannot
/// read.
fn create_master_key(path: &Path, owner: u32) -> Result<bool, String> {
    let key = random_hex(KEY_LEN).map_err(|error| error.to_string())?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(format!("cannot create {}: {error}", path.display())),
    };
    let written = give(&file, owner)
        .map_err(|error| {
            format!(
                "cannot give {} to uid {owner}: {error}; run init-secrets as root, or pass --key-owner with the uid siphon-pbx runs as",
                path.display()
            )
        })
        .and_then(|()| {
            file.write_all(key.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|error| format!("cannot write {}: {error}", path.display()))
        });
    drop(file);
    match written {
        Ok(()) => Ok(true),
        Err(message) => Err(match std::fs::remove_file(path) {
            Ok(()) => message,
            Err(error) => format!("{message}; removing {} failed too: {error}", path.display()),
        }),
    }
}

/// Make `owner` the owner of `file`, keeping its group.
#[cfg(unix)]
fn give(file: &File, owner: u32) -> std::io::Result<()> {
    std::os::unix::fs::fchown(file, Some(owner), None)
}

/// Without Unix ownership the key could not be kept from the other containers, so it is not created.
#[cfg(not(unix))]
fn give(_file: &File, _owner: u32) -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "keeping the master key to one user needs Unix file ownership",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_core::seal::MasterKey;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::path::PathBuf;

    /// A fresh directory for one test.
    fn scratch(name: &str) -> PathBuf {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-secrets-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("scratch directory");
        directory
    }

    /// The uid this test runs as: the owner of a directory it just created.
    fn own_uid(directory: &Path) -> u32 {
        std::fs::metadata(directory).expect("metadata").uid()
    }

    #[test]
    fn secrets_are_created_once_and_then_left_alone() {
        let directory = scratch("once");
        let owner = own_uid(&directory);
        assert_eq!(
            init(&directory, owner).expect("init"),
            vec![
                "postgres_password",
                "control_token",
                "media_engine_secret",
                "sip_auth_password",
                "registration_token",
                "admin_token",
                "voice_runtime_token",
                "turn_secret",
                "valkey_password",
                "master_key"
            ]
        );
        let read = |name: &str| std::fs::read_to_string(directory.join(name)).expect("read");
        let first: Vec<String> = SECRETS.iter().map(|name| read(name)).collect();
        for secret in &first {
            assert_eq!(secret.len(), 48);
            assert!(secret.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
        // Each secret is drawn independently, so no two are equal.
        for (index, secret) in first.iter().enumerate() {
            for other in &first[index + 1..] {
                assert_ne!(secret, other);
            }
        }

        let key = read(MASTER_KEY);
        assert_eq!(key.len(), 64);
        assert!(MasterKey::from_hex(&key).is_some(), "not a master key");
        let metadata = std::fs::metadata(directory.join(MASTER_KEY)).expect("metadata");
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        assert_eq!(metadata.uid(), owner);

        assert!(init(&directory, owner).expect("init again").is_empty());
        let second: Vec<String> = SECRETS.iter().map(|name| read(name)).collect();
        assert_eq!(first, second);
        assert_eq!(read(MASTER_KEY), key, "the master key was replaced");
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn a_master_key_that_cannot_be_given_to_its_owner_is_not_left_behind() {
        let directory = scratch("owner");
        let owner = own_uid(&directory);
        // Root may give a file to anyone, so there is no refusal to observe.
        if owner == 0 {
            std::fs::remove_dir_all(&directory).expect("cleanup");
            return;
        }
        let message = init(&directory, owner + 1).expect_err("given to another user");
        assert!(message.contains(MASTER_KEY), "{message}");
        assert!(message.contains(&(owner + 1).to_string()), "{message}");
        assert!(
            !directory.join(MASTER_KEY).exists(),
            "a key was left behind"
        );
        assert_eq!(init(&directory, owner).expect("init"), vec![MASTER_KEY]);
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn the_tls_layer_marker_follows_the_layer_in_both_directions() {
        let directory = scratch("marker");
        let marker = directory.join(TLS_PROXY_LAYER_MARKER);
        // Removing what is not there is not an error: a stack that never had the layer.
        mark_tls_proxy_layer(&directory, false).expect("nothing to remove");
        assert!(!marker.exists());
        mark_tls_proxy_layer(&directory, true).expect("written");
        assert!(marker.exists(), "the layer is in the stack");
        mark_tls_proxy_layer(&directory, true).expect("written again");
        assert!(marker.exists());
        // The layer taken out of the stack takes its marker with it, so a stale one cannot make a stack
        // without a proxy wait for one.
        mark_tls_proxy_layer(&directory, false).expect("removed");
        assert!(!marker.exists(), "the marker outlived the layer");
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }

    #[test]
    fn the_default_key_owner_is_the_user_the_image_runs_as() {
        let dockerfile = include_str!("../../../Dockerfile");
        assert!(
            dockerfile.contains(&format!(
                "useradd --system --uid {DEFAULT_KEY_OWNER} --home /var/lib/siphon-pbx --create-home siphon-pbx"
            )),
            "the Dockerfile no longer creates siphon-pbx with uid {DEFAULT_KEY_OWNER}"
        );
        assert!(dockerfile.contains("\nUSER siphon-pbx\n"));
    }
}
