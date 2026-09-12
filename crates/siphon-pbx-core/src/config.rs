//! Process configuration: where to listen and which database to use.
//!
//! Everything about the PBX itself (extensions, flows, the organisation's time zone) lives in the
//! database and is edited in the UI. This is only what the process needs before it can reach the
//! database. It comes from an optional YAML file, then environment variables, which is how the
//! compose file sets it; a bare binary on a developer machine needs neither.

use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Where siphon-pbx listens when nothing says otherwise: loopback, so a bare binary is not reachable
/// from the network until someone decides it should be.
pub const DEFAULT_LISTEN: SocketAddr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 8080));
/// The database a bare binary connects to when nothing says otherwise.
pub const DEFAULT_DATABASE_URL: &str = "postgresql://siphon_pbx@localhost:5432/siphon_pbx";
/// How many Postgres connections the process keeps at most.
pub const DEFAULT_POOL_SIZE: usize = 16;

/// A configuration problem, reported before anything starts.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("cannot read {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} is not valid configuration: {source}")]
    Parse {
        path: PathBuf,
        source: serde_yaml_ng::Error,
    },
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
    /// A HEP authenticate key senders must carry, when one is configured.
    #[serde(default)]
    pub hep_key: Option<String>,
    /// How long captured packets are kept.
    #[serde(default = "default_retention_days")]
    pub capture_retention_days: u16,
    #[serde(default)]
    pub database: DatabaseConfig,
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
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: default_database_url(),
            password_file: None,
            pool_size: DEFAULT_POOL_SIZE,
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
            hep_key: None,
            capture_retention_days: default_retention_days(),
            database: DatabaseConfig::default(),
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

/// Environment variables that override the file.
pub mod environment {
    pub const LISTEN: &str = "SIPHON_PBX_LISTEN";
    pub const PUBLIC_URL: &str = "SIPHON_PBX_PUBLIC_URL";
    pub const METRICS_LISTEN: &str = "SIPHON_PBX_METRICS_LISTEN";
    pub const HEP_LISTEN: &str = "SIPHON_PBX_HEP_LISTEN";
    pub const HEP_KEY: &str = "SIPHON_PBX_HEP_KEY";
    pub const CAPTURE_RETENTION_DAYS: &str = "SIPHON_PBX_CAPTURE_RETENTION_DAYS";
    pub const DATABASE_URL: &str = "SIPHON_PBX_DATABASE_URL";
    pub const DATABASE_PASSWORD_FILE: &str = "SIPHON_PBX_DATABASE_PASSWORD_FILE";
}

impl Config {
    /// Read the configuration: the YAML file if one is given, then the environment on top.
    /// `lookup` reads an environment variable; the binary passes `std::env::var`.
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
                serde_yaml_ng::from_str(&text).map_err(|source| ConfigError::Parse {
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
        if let Some(url) = lookup(environment::DATABASE_URL) {
            config.database.url = url;
        }
        if let Some(path) = lookup(environment::DATABASE_PASSWORD_FILE) {
            config.database.password_file = Some(PathBuf::from(path));
        }
        config.check()?;
        Ok(config)
    }

    fn check(&self) -> Result<(), ConfigError> {
        if self.capture_retention_days == 0 {
            return Err(ConfigError::Invalid(
                "capture_retention_days must be at least 1; capture is turned off by leaving hep_listen unset".to_owned(),
            ));
        }
        if self.database.pool_size == 0 {
            return Err(ConfigError::Invalid(
                "database.pool_size must be at least 1".to_owned(),
            ));
        }
        if let Some(url) = &self.public_url
            && !(url.starts_with("http://") || url.starts_with("https://"))
        {
            return Err(ConfigError::Invalid(format!(
                "public_url must start with http:// or https://, not {url:?}"
            )));
        }
        Ok(())
    }

    /// Whether the session cookie may only travel over HTTPS.
    pub fn secure_cookies(&self) -> bool {
        self.public_url
            .as_deref()
            .is_some_and(|url| url.starts_with("https://"))
    }

    /// The base address for links written to the log: the public URL, or the listen address.
    pub fn base_url(&self) -> String {
        match &self.public_url {
            Some(url) => url.trim_end_matches('/').to_owned(),
            None => format!("http://{}", self.listen),
        }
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
                (environment::CAPTURE_RETENTION_DAYS, "7"),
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
        assert_eq!(config.capture_retention_days, 7);
        assert!(config.secure_cookies());
        assert_eq!(config.base_url(), "https://pbx.example.com");
        std::fs::remove_dir_all(&directory).expect("cleanup");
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
}
