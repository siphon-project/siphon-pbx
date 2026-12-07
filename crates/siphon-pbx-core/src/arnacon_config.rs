//! The `arnacon:` section of the process configuration, and the variable that sets it.

use serde::Deserialize;

use crate::config::ConfigError;
use crate::hostnames::Hostname;

/// The Arnacon app listener's SIP domain; set, the deployment is an Arnacon endpoint. See
/// `ArnaconConfig::domain`.
pub const ARNACON_DOMAIN: &str = "SIPHON_PBX_ARNACON_DOMAIN";

/// The deployment as an Arnacon app endpoint: the domain siphon-sip's app listener routes
/// `sip:<identity>@<domain>` by, once calls are wired in.
///
/// **Enabled exactly when [`ArnaconConfig::domain`] is set**, as Teams is by its SBC FQDN. Today this only
/// switches the line bindings (`arnacon::bind`) on and tells the console which domain an identity lives
/// under; no call is routed by it yet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArnaconConfig {
    /// The SIP host of the app listener: a name or an address, as siphon-sip is told to serve it.
    #[serde(default)]
    pub domain: Option<String>,
}

impl ArnaconConfig {
    /// The domain when Arnacon is enabled, in the canonical form `hostnames::Hostname` writes. `None` is a
    /// deployment without Arnacon: unset, blank, or (refused at load) not a host.
    pub fn domain(&self) -> Option<String> {
        self.hostname().map(|hostname| hostname.as_str().to_owned())
    }

    /// [`ArnaconConfig::domain`] as the host it is: what the TLS proxy serves for the app listener.
    pub fn hostname(&self) -> Option<Hostname> {
        self.configured_domain()
            .and_then(|domain| Hostname::parse(domain).ok())
    }

    /// Whether Arnacon is enabled at all: a domain is configured.
    pub fn is_enabled(&self) -> bool {
        self.domain().is_some()
    }

    /// The domain as configured, trimmed, blank as unset: an unset compose variable arrives as "".
    fn configured_domain(&self) -> Option<&str> {
        self.domain
            .as_deref()
            .map(str::trim)
            .filter(|domain| !domain.is_empty())
    }

    /// Lay the environment over the file's section: a blank variable leaves the file's value.
    pub(crate) fn apply_environment(&mut self, lookup: &impl Fn(&str) -> Option<String>) {
        if let Some(domain) = lookup(ARNACON_DOMAIN).filter(|domain| !domain.trim().is_empty()) {
            self.domain = Some(domain);
        }
    }

    pub(crate) fn check(&self) -> Result<(), ConfigError> {
        let Some(domain) = self.configured_domain() else {
            return Ok(());
        };
        Hostname::parse(domain).map_err(|error| {
            ConfigError::Invalid(format!(
                "{ARNACON_DOMAIN} {domain:?} is not a SIP host: {error}"
            ))
        })?;
        Ok(())
    }
}
