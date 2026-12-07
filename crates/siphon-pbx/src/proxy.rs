//! `siphon-pbx init-proxy`, `siphon-pbx proxy apply` and `siphon-pbx proxy reset`: the TLS proxy's
//! configuration, rendered by siphon-pbx-core's `caddy` module from the deployment's address rules and its
//! wildcard certificate, written onto the proxy volume and loaded into the running Caddy.

use std::os::unix::fs::PermissionsExt as _;
use std::path::Path;

use siphon_pbx_core::audit::Actor;
use siphon_pbx_core::caddy::{self, ProxyDirectory, ProxyError, Written};
use siphon_pbx_core::config::Config;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::proxy_rules::{self, Proxy, ProxyConfiguration};

use crate::one_shot;

/// How long init-proxy keeps trying to reach Postgres. The compose stack starts it once Postgres reports
/// healthy, so this covers a slow first connection, not a missing database.
const DATABASE_ATTEMPTS: u32 = 30;

/// The proxy for `directory`, with the console, the certificate storage, the issuer and the master key where
/// the server's configuration puts them.
fn proxy_at(directory: &Path, config: &Config) -> Result<Proxy, String> {
    let directory = ProxyDirectory::new(directory).map_err(|error| error.to_string())?;
    let console = config
        .public_address()
        .map_err(|error| error.to_string())?
        .host()
        .clone();
    let master_key = config
        .master_key()
        .map_err(|error| format!("cannot read the master key: {error}"))?
        .map(std::sync::Arc::new);
    Ok(Proxy {
        directory,
        console,
        storage: config.caddy_storage,
        issuer: config.certificate_issuer,
        master_key,
        turns_on_organisation_hosts: config.turn.tls,
        arnacon_domain: config.arnacon.hostname(),
    })
}

/// The configuration a proxy starting now must run, read before siphon-pbx has started: no rules and no
/// wildcard on a database whose migrations have not made their tables yet, and an error for anything else,
/// which keeps the proxy from starting at all rather than starting without rules that exist, or without the
/// wildcard every name under its base is served by.
async fn configuration_to_start_on(
    config: &Config,
    proxy: &Proxy,
) -> Result<ProxyConfiguration, String> {
    let database = Database::new(&config.database).map_err(|error| error.to_string())?;
    database
        .wait_until_reachable(DATABASE_ATTEMPTS)
        .await
        .map_err(|error| {
            format!(
                "cannot reach the database to read the deployment's address rules, so the proxy is not \
                 started without them: {error}"
            )
        })?;
    proxy_rules::configuration_for_rendering(&database, proxy.master_key())
        .await
        .map_err(|error| {
            format!(
                "cannot read the deployment's address rules and wildcard certificate, so the proxy is not \
                 started without them: {error}"
            )
        })
}

/// What init-proxy did with the render.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    /// A Caddy was running on the admin socket and took the render; the file now holds it too.
    Loaded(Written),
    /// No Caddy answered, so the render was only written: Caddy reads it when it starts.
    FileOnly(Written),
}

/// Put `configuration`'s render where the proxy runs it: into a Caddy answering on the admin socket, and in
/// the file a Caddy starting later reads.
///
/// An upgrade recreates init-proxy and leaves Caddy running on the render it had, so writing the file alone
/// would leave the new render unused until someone ran `proxy apply`. This is that same load
/// (`Proxy::apply`). No socket, or one nothing answers on, is a Caddy that is not up yet (a first start): the
/// file is written and the start goes on. A Caddy that answers and refuses is an error, never a success: it
/// keeps the configuration it had, and the deploy must stop rather than report the new one as running.
async fn install(proxy: &Proxy, configuration: &ProxyConfiguration) -> Result<Installed, String> {
    let write_only = || {
        caddy::write(&proxy.directory, &proxy.render(configuration))
            .map(Installed::FileOnly)
            .map_err(|error| error.to_string())
    };
    if !proxy.directory.admin_socket().exists() {
        return write_only();
    }
    match proxy.apply(configuration).await {
        Ok(written) => Ok(Installed::Loaded(written)),
        Err(ProxyError::Unreachable(_)) => write_only(),
        Err(error) => Err(format!(
            "Caddy is running and did not take the new render, so it keeps the configuration it had: {error}"
        )),
    }
}

/// Make `directory` the proxy volume's: root's and the proxy group's, with the setgid bit, and put the render
/// of the deployment's address rules into it and into a running Caddy ([`install`]).
///
/// Run as root, before Caddy starts. Root owns the directory because Caddy runs as root and creates the
/// admin socket in it; the group is the one Caddy and siphon-pbx are both given, and the setgid bit is what
/// passes it to the socket and to every file written there, so the two share them through that group alone.
pub async fn init(directory: &Path) -> Result<Installed, String> {
    let checked = ProxyDirectory::new(directory).map_err(|error| error.to_string())?;
    let config = one_shot::config()?;
    let proxy = proxy_at(directory, &config)?;
    let configuration = configuration_to_start_on(&config, &proxy).await?;
    let path = checked.path();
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
    install(&proxy, &configuration).await
}

/// [`init`], said in a line.
pub async fn run_init(directory: &Path) -> Result<Vec<String>, String> {
    let path = directory.join(caddy::CONFIG_FILE);
    Ok(vec![installed_line(init(directory).await?, &path)])
}

/// What [`install`] did, in a line.
fn installed_line(installed: Installed, path: &Path) -> String {
    match installed {
        Installed::Loaded(written) => loaded(&path.display().to_string(), written),
        Installed::FileOnly(Written::Created) => format!(
            "created {}; no Caddy is running yet, so it reads it when it starts",
            path.display()
        ),
        Installed::FileOnly(Written::Replaced) => format!(
            "replaced {}; no Caddy answered on its admin socket, so it reads it when it next starts",
            path.display()
        ),
        Installed::FileOnly(Written::Unchanged) => format!(
            "{} is up to date; no Caddy answered on its admin socket",
            path.display()
        ),
    }
}

/// What became of a load, in a line.
fn loaded(file: &str, written: Written) -> String {
    match written {
        Written::Unchanged => {
            format!("Caddy took the rendered configuration; {file} already held it")
        }
        Written::Created | Written::Replaced => {
            format!(
                "Caddy took the rendered configuration, and {file} now holds it for its next start"
            )
        }
    }
}

/// Render the stored address rules, load the render into the Caddy listening on the directory's admin
/// socket, and write it there.
pub async fn apply(directory: &Path) -> Result<Vec<String>, String> {
    let config = one_shot::config()?;
    let proxy = proxy_at(directory, &config)?;
    let database = one_shot::database_for("load the TLS proxy's configuration").await?;
    let file = proxy.directory.config_file().display().to_string();
    match proxy_rules::reapply(&database, &proxy).await {
        Ok(written) => Ok(vec![loaded(&file, written)]),
        Err(error) => Err(error.to_string()),
    }
}

/// What a reset removed, in a line.
fn reset_line(removed: proxy_rules::Removed) -> String {
    let limit = if removed.rate_limit {
        " and the rate limit"
    } else {
        ""
    };
    format!(
        "removed {} address rule entries{limit}: every address may reach this deployment and its console again, as often as it likes",
        removed.entries
    )
}

/// The arguments after `proxy reset`: `--as <operator email>`.
pub fn parse_reset(arguments: &[String]) -> Result<String, String> {
    match arguments {
        [flag, email] if flag == "--as" && !email.starts_with('-') && !email.trim().is_empty() => {
            Ok(email.clone())
        }
        _ => Err(
            "proxy reset takes --as <operator email>, the operator the change is recorded against"
                .to_owned(),
        ),
    }
}

/// Remove every address rule, recorded against `operator`, and load the render without them into the proxy
/// in SIPHON_PBX_PROXY_DIR: the way back for an operator the rules shut out of the console.
///
/// The rules are removed from the database first and whatever the proxy does, since that is what the next
/// start renders. A proxy that cannot be reached still gets the file written, so it starts without them.
///
/// The wildcard certificate stays, and is rendered as stored: it is not an access rule, and it cannot shut an
/// operator out of the console, since a base the console sits under is refused when it is set.
pub async fn run_reset(operator: &str) -> Result<Vec<String>, String> {
    let config = one_shot::config()?;
    let directory = config.proxy_dir.clone().ok_or_else(|| {
        "SIPHON_PBX_PROXY_DIR is not set, so there is no proxy to reset; run this in the siphon-pbx \
         container of a stack with docker-compose.tls.yml"
            .to_owned()
    })?;
    let proxy = proxy_at(&directory, &config)?;
    let database = one_shot::database_for("reset the TLS proxy's address rules").await?;
    let operator = one_shot::operator(&database, operator).await?;
    let removed = proxy_rules::remove_all(&database, Actor::Operator(&operator))
        .await
        .map_err(|error| format!("the address rules were not removed: {error}"))?;
    let cleared = reset_line(removed);
    let file = proxy.directory.config_file().display().to_string();
    let configuration = proxy_rules::configuration(&database, proxy.master_key())
        .await
        .map_err(|error| {
            format!(
                "{cleared}; but the wildcard certificate could not be read to render with them, so nothing \
                 was loaded: {error}"
            )
        })?;
    match proxy.apply(&configuration).await {
        Ok(written) => Ok(vec![cleared, loaded(&file, written)]),
        Err(ProxyError::Unreachable(reason)) => {
            caddy::write(&proxy.directory, &proxy.render(&configuration)).map_err(|error| {
                format!("{cleared}; Caddy could not be reached ({reason}) and {file} could not be written: {error}")
            })?;
            Ok(vec![
                cleared,
                format!(
                    "Caddy could not be reached ({reason}); {file} now holds the render without the rules, so \
                     Caddy starts on it: restart it"
                ),
            ])
        }
        Err(error) => Err(format!(
            "{cleared}; but Caddy did not take the render: {error}"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(list: &[&str]) -> Vec<String> {
        list.iter().map(|argument| (*argument).to_owned()).collect()
    }

    #[test]
    fn a_reset_says_when_it_removed_a_rate_limit() {
        let with = reset_line(proxy_rules::Removed {
            entries: 2,
            rate_limit: true,
        });
        assert!(
            with.starts_with("removed 2 address rule entries and the rate limit:"),
            "{with}"
        );
        let without = reset_line(proxy_rules::Removed {
            entries: 0,
            rate_limit: false,
        });
        assert!(
            without.starts_with("removed 0 address rule entries:"),
            "{without}"
        );
    }

    #[test]
    fn reset_needs_the_operator_it_is_recorded_against() {
        assert_eq!(
            parse_reset(&arguments(&["--as", "operator@example.com"])),
            Ok("operator@example.com".to_owned())
        );
        for refused in [
            &[][..],
            &["--as"],
            &["--as", "--check"],
            &["operator@example.com"],
            &["--as", " "],
            &["/proxy"],
        ] {
            assert!(parse_reset(&arguments(refused)).is_err(), "{refused:?}");
        }
    }

    use siphon_pbx_core::caddy::{CertificateIssuer, CertificateStorage};
    use siphon_pbx_core::hostnames::Hostname;

    fn scratch(name: &str) -> Proxy {
        let directory =
            std::env::temp_dir().join(format!("pbx-init-proxy-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).expect("scratch directory");
        Proxy {
            directory: ProxyDirectory::new(directory).expect("a plain scratch path"),
            console: Hostname::parse("pbx.example.com").expect("a hostname"),
            storage: CertificateStorage::FileSystem,
            issuer: CertificateIssuer::Acme,
            master_key: None,
            turns_on_organisation_hosts: false,
            arnacon_domain: None,
        }
    }

    /// A stand-in for Caddy's admin API on the proxy's admin socket, answering one request with `status` and
    /// `body`, and returning the render it was sent.
    fn caddy_answering(
        proxy: &Proxy,
        status: u16,
        body: &'static str,
    ) -> std::thread::JoinHandle<String> {
        use std::io::{Read as _, Write as _};
        let listener = std::os::unix::net::UnixListener::bind(proxy.directory.admin_socket())
            .expect("bind the socket");
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a connection");
            let mut bytes = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let count = stream.read(&mut buffer).expect("the request");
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
            let seen = text
                .split_once("\r\n\r\n")
                .map(|(_, body)| body.to_owned())
                .unwrap_or_default();
            let answer = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).expect("answer");
            seen
        })
    }

    #[tokio::test]
    async fn with_no_caddy_the_render_is_only_written() {
        let proxy = scratch("none");
        let configuration = ProxyConfiguration::default();
        let installed = install(&proxy, &configuration).await;
        assert_eq!(installed, Ok(Installed::FileOnly(Written::Created)));
        assert_eq!(
            std::fs::read_to_string(proxy.directory.config_file()).expect("the file"),
            proxy.render(&configuration)
        );
        let _ = std::fs::remove_dir_all(proxy.directory.path());
    }

    #[tokio::test]
    async fn a_socket_nothing_answers_on_is_written_to_not_failed() {
        let proxy = scratch("stale");
        // A socket file left behind by a Caddy that is gone: bound, then dropped.
        drop(
            std::os::unix::net::UnixListener::bind(proxy.directory.admin_socket())
                .expect("bind the socket"),
        );
        assert!(proxy.directory.admin_socket().exists());
        let installed = install(&proxy, &ProxyConfiguration::default()).await;
        assert_eq!(installed, Ok(Installed::FileOnly(Written::Created)));
        let _ = std::fs::remove_dir_all(proxy.directory.path());
    }

    #[tokio::test]
    async fn a_running_caddy_is_sent_the_new_render_and_the_file_follows() {
        let proxy = scratch("loaded");
        let configuration = ProxyConfiguration::default();
        std::fs::write(
            proxy.directory.config_file(),
            "the render of the last release\n",
        )
        .expect("the old file");
        let caddy = caddy_answering(&proxy, 200, "");
        let installed = install(&proxy, &configuration).await;
        assert_eq!(installed, Ok(Installed::Loaded(Written::Replaced)));
        let sent = caddy.join().expect("the stand-in");
        assert_eq!(sent, proxy.render(&configuration));
        assert_eq!(
            std::fs::read_to_string(proxy.directory.config_file()).expect("the file"),
            sent
        );
        let _ = std::fs::remove_dir_all(proxy.directory.path());
    }

    #[tokio::test]
    async fn a_caddy_that_refuses_the_render_fails_init_with_its_reason() {
        let proxy = scratch("refused");
        std::fs::write(proxy.directory.config_file(), "what Caddy is running\n")
            .expect("the old file");
        let caddy = caddy_answering(
            &proxy,
            400,
            r#"{"error":"adapting config using caddyfile: unrecognized directive: nonsense"}"#,
        );
        let installed = install(&proxy, &ProxyConfiguration::default()).await;
        caddy.join().expect("the stand-in");
        let message = installed.expect_err("a refusal is not a success");
        assert!(message.contains("unrecognized directive"), "{message}");
        assert!(
            message.contains("keeps the configuration it had"),
            "{message}"
        );
        // Caddy is still on the old render, and so is the file it would restart on.
        assert_eq!(
            std::fs::read_to_string(proxy.directory.config_file()).expect("the file"),
            "what Caddy is running\n"
        );
        let _ = std::fs::remove_dir_all(proxy.directory.path());
    }

    #[test]
    fn each_outcome_is_said_in_its_own_line() {
        let path = Path::new("/proxy/Caddyfile");
        let lines: Vec<String> = [
            Installed::Loaded(Written::Replaced),
            Installed::Loaded(Written::Unchanged),
            Installed::FileOnly(Written::Created),
            Installed::FileOnly(Written::Replaced),
            Installed::FileOnly(Written::Unchanged),
        ]
        .into_iter()
        .map(|installed| installed_line(installed, path))
        .collect();
        assert!(lines[0].starts_with("Caddy took the rendered"), "{lines:?}");
        assert!(lines[1].contains("already held it"), "{lines:?}");
        for other in &lines[2..] {
            assert!(other.contains("no Caddy"), "{other}");
        }
        let distinct: std::collections::BTreeSet<_> = lines.iter().collect();
        assert_eq!(distinct.len(), lines.len());
    }

    #[tokio::test]
    async fn a_directory_the_render_cannot_name_is_refused_before_anything_is_touched() {
        let refused = init(Path::new("relative/proxy")).await;
        assert!(
            matches!(&refused, Err(message) if message.contains("absolute path")),
            "{refused:?}"
        );
        assert!(!Path::new("relative").exists());
    }
}
