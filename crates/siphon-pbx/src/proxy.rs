//! `siphon-pbx init-proxy` and `siphon-pbx proxy apply`: the TLS proxy's configuration, rendered by
//! siphon-pbx-core's `caddy` module, written onto the proxy volume and loaded into the running Caddy.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use siphon_pbx_core::caddy::{self, ProxyDirectory, Written};

/// Make `directory` the proxy volume's: root's and the proxy group's, with the setgid bit, and write the
/// default render into it.
///
/// Run as root, before Caddy starts. Root owns the directory because Caddy runs as root and creates the
/// admin socket in it; the group is the one Caddy and siphon-pbx are both given, and the setgid bit is what
/// passes it to the socket and to every file written there, so the two share them through that group alone.
pub fn init(directory: &Path) -> Result<Written, String> {
    let directory = ProxyDirectory::new(directory).map_err(|error| error.to_string())?;
    let path = directory.path();
    std::fs::create_dir_all(path)
        .map_err(|error| format!("cannot create {}: {error}", path.display()))?;
    std::os::unix::fs::chown(path, Some(0), Some(caddy::PROXY_GROUP)).map_err(|error| {
        format!(
            "cannot give {} to root and group {}: {error}",
            path.display(),
            caddy::PROXY_GROUP
        )
    })?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(caddy::DIRECTORY_MODE))
        .map_err(|error| format!("cannot set the mode of {}: {error}", path.display()))?;
    caddy::write(&directory, &caddy::render(&directory)).map_err(|error| error.to_string())
}

/// Render, load the render into the Caddy listening on the directory's admin socket, and write it there.
pub async fn apply(directory: &Path) -> Result<Vec<String>, String> {
    let directory = ProxyDirectory::new(directory).map_err(|error| error.to_string())?;
    let file = directory.config_file().display().to_string();
    match caddy::apply(&directory).await {
        Ok(Written::Unchanged) => Ok(vec![format!(
            "Caddy took the rendered configuration; {file} already held it"
        )]),
        Ok(Written::Created | Written::Replaced) => Ok(vec![format!(
            "Caddy took the rendered configuration, and {file} now holds it for its next start"
        )]),
        Err(error) => Err(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_directory_the_render_cannot_name_is_refused_before_anything_is_touched() {
        let refused = init(Path::new("relative/proxy"));
        assert!(
            matches!(&refused, Err(message) if message.contains("absolute path")),
            "{refused:?}"
        );
        assert!(!Path::new("relative").exists());
    }
}
