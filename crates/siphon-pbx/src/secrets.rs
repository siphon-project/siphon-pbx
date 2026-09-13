//! `siphon-pbx init-secrets <dir>`: the compose stack's one-shot init step.
//!
//! Creates each secret the stack needs as a file in `<dir>` (a named volume), unless it exists:
//! running it again never changes a secret the database was initialised with. Secrets are random
//! and never pass through a command line or an environment variable.

use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;

use siphon_pbx_core::password::random_hex;

/// Secrets the stack reads, by file name: the database password, and the token siphon-pbx presents
/// to siphon-sip's control plane (siphon-sip is configured with the same token).
const SECRETS: [&str; 2] = ["postgres_password", "control_token"];

/// Create the missing secrets; returns the names of the files created.
pub fn init(directory: &Path) -> Result<Vec<&'static str>, String> {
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
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_are_created_once_and_then_left_alone() {
        let directory =
            std::env::temp_dir().join(format!("siphon-pbx-secrets-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        assert_eq!(
            init(&directory).expect("init"),
            vec!["postgres_password", "control_token"]
        );
        let first_password =
            std::fs::read_to_string(directory.join("postgres_password")).expect("read");
        let first_token = std::fs::read_to_string(directory.join("control_token")).expect("read");
        for secret in [&first_password, &first_token] {
            assert_eq!(secret.len(), 48);
            assert!(secret.bytes().all(|byte| byte.is_ascii_hexdigit()));
        }
        assert_ne!(first_password, first_token);
        assert!(init(&directory).expect("init again").is_empty());
        let second_password =
            std::fs::read_to_string(directory.join("postgres_password")).expect("read");
        let second_token = std::fs::read_to_string(directory.join("control_token")).expect("read");
        assert_eq!(first_password, second_password);
        assert_eq!(first_token, second_token);
        std::fs::remove_dir_all(&directory).expect("cleanup");
    }
}
