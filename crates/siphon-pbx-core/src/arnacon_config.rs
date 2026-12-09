//! The `arnacon:` section of the process configuration, and the variables that set it.

use std::fmt;

use serde::Deserialize;

use crate::arnacon_signature::Address;
use crate::config::ConfigError;
use crate::hostnames::Hostname;

/// The Arnacon app listener's SIP domain; set, the deployment is an Arnacon endpoint. See
/// `ArnaconConfig::domain`.
pub const ARNACON_DOMAIN: &str = "SIPHON_PBX_ARNACON_DOMAIN";

/// The Polygon JSON-RPC endpoint an app's identity is checked against. See `ArnaconConfig::rpc_url`.
pub const ARNACON_RPC_URL: &str = "SIPHON_PBX_ARNACON_RPC_URL";

/// The Arnacon NameWrapper contract on Polygon. See `ArnaconConfig::name_wrapper`.
pub const ARNACON_NAME_WRAPPER: &str = "SIPHON_PBX_ARNACON_NAME_WRAPPER";

/// The Arnacon notifier contract a woken app's push plan is read from. See `ArnaconConfig::notifier`.
pub const ARNACON_NOTIFIER: &str = "SIPHON_PBX_ARNACON_NOTIFIER";

/// The ENS registry the wallet a push is addressed to is resolved through. See `ArnaconConfig::ens_registry`.
pub const ARNACON_ENS_REGISTRY: &str = "SIPHON_PBX_ARNACON_ENS_REGISTRY";

/// Arnacon's default notifier on Polygon: the contract Arnacon's own server reads every push plan from
/// (`NOTIFICATION_PROVIDER_APPLY_ALL`, on by default there).
pub const POLYGON_NOTIFIER: &str = "0xf648a26677aa51e62fFEaE40B2c7C8E26e0f464d";

/// The ENS registry on Polygon, as Arnacon's own server is configured with it.
pub const POLYGON_ENS_REGISTRY: &str = "0x6e0A65396233B8A29d76cA2DDd87bc5F19A82c36";

/// The Arnacon NameWrapper on Polygon (chain 137), as Arnacon's own server is configured with it: the
/// contract whose `ownerOf` says which wallet owns an Arnacon name.
pub const POLYGON_NAME_WRAPPER: &str = "0xCAb1585C37118d066Bc3AD79919B4CAE5cd42BC2";

/// The deployment as an Arnacon app endpoint: the domain siphon-sip's app listener routes
/// `sip:<identity>@<domain>` by, once calls are wired in, and the chain an app's signature is checked against.
///
/// **Enabled exactly when [`ArnaconConfig::domain`] is set**, as Teams is by its SBC FQDN. Enabled, it needs
/// [`ArnaconConfig::rpc_url`] too, or the process refuses to start: an endpoint that cannot check a signature
/// would refuse every app anyway, and saying so at start is better than a log line per request.
#[derive(Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArnaconConfig {
    /// The SIP host of the app listener: a name or an address, as siphon-sip is told to serve it.
    #[serde(default)]
    pub domain: Option<String>,
    /// The Polygon JSON-RPC endpoint (`https://`, or `http://` to a loopback address) the owner of an Arnacon
    /// name is read from. A provider's URL often carries its API key in the path, so it is never logged.
    #[serde(default)]
    pub rpc_url: Option<String>,
    /// The NameWrapper contract's address; unset is [`POLYGON_NAME_WRAPPER`].
    #[serde(default)]
    pub name_wrapper: Option<String>,
    /// The notifier contract's address; unset is [`POLYGON_NOTIFIER`].
    #[serde(default)]
    pub notifier: Option<String>,
    /// The ENS registry's address; unset is [`POLYGON_ENS_REGISTRY`].
    #[serde(default)]
    pub ens_registry: Option<String>,
}

/// The RPC URL is left out: a provider's key is often in its path.
impl fmt::Debug for ArnaconConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ArnaconConfig")
            .field("domain", &self.domain)
            .field("rpc_url", &self.rpc_url().map(|_| "<set>"))
            .field("name_wrapper", &self.name_wrapper)
            .field("notifier", &self.notifier)
            .field("ens_registry", &self.ens_registry)
            .finish()
    }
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

    /// The RPC URL, trimmed, blank as unset.
    pub fn rpc_url(&self) -> Option<&str> {
        configured(self.rpc_url.as_deref())
    }

    /// The NameWrapper's address: the configured one, or [`POLYGON_NAME_WRAPPER`]. `None` only for a configured
    /// value that is not an address, which the configuration check refuses at load.
    pub fn name_wrapper(&self) -> Option<Address> {
        Address::parse(configured(self.name_wrapper.as_deref()).unwrap_or(POLYGON_NAME_WRAPPER))
    }

    /// The notifier's address: the configured one, or [`POLYGON_NOTIFIER`]. `None` only for a configured value
    /// that is not an address, which the configuration check refuses at load.
    pub fn notifier(&self) -> Option<Address> {
        Address::parse(configured(self.notifier.as_deref()).unwrap_or(POLYGON_NOTIFIER))
    }

    /// The ENS registry's address: the configured one, or [`POLYGON_ENS_REGISTRY`]. `None` only for a configured
    /// value that is not an address, which the configuration check refuses at load.
    pub fn ens_registry(&self) -> Option<Address> {
        Address::parse(configured(self.ens_registry.as_deref()).unwrap_or(POLYGON_ENS_REGISTRY))
    }

    /// The domain as configured, trimmed, blank as unset: an unset compose variable arrives as "".
    fn configured_domain(&self) -> Option<&str> {
        configured(self.domain.as_deref())
    }

    /// Lay the environment over the file's section: a blank variable leaves the file's value.
    pub(crate) fn apply_environment(&mut self, lookup: &impl Fn(&str) -> Option<String>) {
        let set = |variable: &str| lookup(variable).filter(|value| !value.trim().is_empty());
        if let Some(domain) = set(ARNACON_DOMAIN) {
            self.domain = Some(domain);
        }
        if let Some(url) = set(ARNACON_RPC_URL) {
            self.rpc_url = Some(url);
        }
        if let Some(address) = set(ARNACON_NAME_WRAPPER) {
            self.name_wrapper = Some(address);
        }
        if let Some(address) = set(ARNACON_NOTIFIER) {
            self.notifier = Some(address);
        }
        if let Some(address) = set(ARNACON_ENS_REGISTRY) {
            self.ens_registry = Some(address);
        }
    }

    pub(crate) fn check(&self) -> Result<(), ConfigError> {
        for (variable, value) in [
            (ARNACON_NAME_WRAPPER, &self.name_wrapper),
            (ARNACON_NOTIFIER, &self.notifier),
            (ARNACON_ENS_REGISTRY, &self.ens_registry),
        ] {
            if let Some(address) = configured(value.as_deref())
                && Address::parse(address).is_none_or(|address| address == Address::ZERO)
            {
                return Err(ConfigError::Invalid(format!(
                    "{variable} {address:?} is not a contract address: give 40 hex digits"
                )));
            }
        }
        if let Some(url) = self.rpc_url() {
            check_rpc_url(url)?;
        }
        let Some(domain) = self.configured_domain() else {
            return Ok(());
        };
        Hostname::parse(domain).map_err(|error| {
            ConfigError::Invalid(format!(
                "{ARNACON_DOMAIN} {domain:?} is not a SIP host: {error}"
            ))
        })?;
        if self.rpc_url().is_none() {
            return Err(ConfigError::Invalid(format!(
                "{ARNACON_DOMAIN} is set but {ARNACON_RPC_URL} is not: an Arnacon app's signature is checked against the owner of its name on Polygon, so name a Polygon JSON-RPC endpoint"
            )));
        }
        Ok(())
    }
}

fn configured(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

/// `https://`, or `http://` to a loopback address: the path may carry a provider's key. The URL itself is
/// never put in the message.
fn check_rpc_url(url: &str) -> Result<(), ConfigError> {
    let refused = |why: &str| ConfigError::Invalid(format!("{ARNACON_RPC_URL} {why}"));
    let uri: hyper::Uri = url.parse().map_err(|_| refused("is not a URL"))?;
    let Some(host) = uri.host() else {
        return Err(refused("names no host"));
    };
    match uri.scheme_str() {
        Some("https") => Ok(()),
        Some("http") if is_loopback(host) => Ok(()),
        Some("http") => Err(refused(
            "is plain HTTP to a host that is not loopback: give an https:// address",
        )),
        _ => Err(refused("is neither https:// nor http://")),
    }
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(variables: &[(&str, &str)]) -> Result<ArnaconConfig, ConfigError> {
        let mut config = ArnaconConfig::default();
        config.apply_environment(&|name: &str| {
            variables
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| (*value).to_owned())
        });
        config.check().map(|()| config)
    }

    fn message(result: Result<ArnaconConfig, ConfigError>) -> String {
        match result {
            Err(error) => error.to_string(),
            Ok(config) => panic!("accepted: {config:?}"),
        }
    }

    const DOMAIN: (&str, &str) = (ARNACON_DOMAIN, "apps.example.com");
    const RPC: (&str, &str) = (ARNACON_RPC_URL, "https://rpc.example.com/v1/secret-key");

    #[test]
    fn a_domain_needs_an_rpc_url_naming_both_variables() {
        let refused = message(loaded(&[DOMAIN]));
        assert!(refused.contains(ARNACON_DOMAIN), "{refused}");
        assert!(refused.contains(ARNACON_RPC_URL), "{refused}");
        let blank = message(loaded(&[DOMAIN, (ARNACON_RPC_URL, "  ")]));
        assert!(blank.contains(ARNACON_RPC_URL), "{blank}");
        // The positive control: the same domain with an RPC URL loads.
        let config = loaded(&[DOMAIN, RPC]).expect("loads");
        assert!(config.is_enabled());
        assert_eq!(config.rpc_url(), Some(RPC.1));
    }

    #[test]
    fn the_rpc_url_is_https_or_loopback_http_and_is_never_echoed() {
        for refused in [
            "http://rpc.example.com/v1/secret-key",
            "ftp://rpc.example.com/secret-key",
            "secret-key",
        ] {
            let text = message(loaded(&[DOMAIN, (ARNACON_RPC_URL, refused)]));
            assert!(text.contains(ARNACON_RPC_URL), "{text}");
            assert!(!text.contains("secret-key"), "{text}");
        }
        for accepted in [
            "http://127.0.0.1:8545",
            "http://localhost:8545",
            "http://[::1]:8545",
        ] {
            assert!(
                loaded(&[DOMAIN, (ARNACON_RPC_URL, accepted)]).is_ok(),
                "{accepted}"
            );
        }
    }

    #[test]
    fn the_name_wrapper_defaults_to_polygons_and_a_bad_one_is_refused() {
        let config = loaded(&[DOMAIN, RPC]).expect("loads");
        assert_eq!(config.name_wrapper(), Address::parse(POLYGON_NAME_WRAPPER));
        let other = "0x00000000000000000000000000000000000000aa";
        let config = loaded(&[DOMAIN, RPC, (ARNACON_NAME_WRAPPER, other)]).expect("loads");
        assert_eq!(config.name_wrapper(), Address::parse(other));
        for refused in [
            "0x12",
            "not an address",
            "0x0000000000000000000000000000000000000000",
        ] {
            let text = message(loaded(&[DOMAIN, RPC, (ARNACON_NAME_WRAPPER, refused)]));
            assert!(text.contains(ARNACON_NAME_WRAPPER), "{text}");
        }
    }

    #[test]
    fn the_notifier_and_registry_default_to_polygons_and_a_bad_one_is_refused() {
        let config = loaded(&[DOMAIN, RPC]).expect("loads");
        assert_eq!(config.notifier(), Address::parse(POLYGON_NOTIFIER));
        assert_eq!(config.ens_registry(), Address::parse(POLYGON_ENS_REGISTRY));
        let other = "0x00000000000000000000000000000000000000bb";
        let config = loaded(&[
            DOMAIN,
            RPC,
            (ARNACON_NOTIFIER, other),
            (ARNACON_ENS_REGISTRY, other),
        ])
        .expect("loads");
        assert_eq!(config.notifier(), Address::parse(other));
        assert_eq!(config.ens_registry(), Address::parse(other));
        for variable in [ARNACON_NOTIFIER, ARNACON_ENS_REGISTRY] {
            for refused in ["0x12", "0x0000000000000000000000000000000000000000"] {
                let text = message(loaded(&[DOMAIN, RPC, (variable, refused)]));
                assert!(text.contains(variable), "{text}");
            }
        }
    }

    #[test]
    fn debug_leaves_the_rpc_url_out() {
        let config = loaded(&[DOMAIN, RPC]).expect("loads");
        let printed = format!("{config:?}");
        assert!(!printed.contains("secret-key"), "{printed}");
        assert!(printed.contains("<set>"), "{printed}");
    }
}
