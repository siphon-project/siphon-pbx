//! What a voice bot may name for a call's media connection by address: the instance network, and the one
//! check of a `connect` host against it and the bot's [`InstanceDomain`].

use std::net::IpAddr;

use crate::error::{Error, Result};
use crate::trunks::SourceNetwork;
use crate::voice_bots::{InstanceDomain, PrivateNetworks, written_out_address};

/// The most networks a bot's instance network may list.
pub const MAX_INSTANCE_NETWORK: usize = 8;

/// The networks within which a voice bot may name, by IP address written out, the instance that takes a
/// call's media connection: what a bot behind an internal load balancer has instead of a DNS name to put
/// under its [`InstanceDomain`].
///
/// One to [`MAX_INSTANCE_NETWORK`] networks, IPv4 or IPv6, **each lying wholly inside a private network the
/// deployment names** ([`crate::voice_bots::PRIVATE_NETWORKS_VARIABLE`]). Not "any address in those networks": they are the
/// deployment's, shared by every bot, and a bot that holds nothing but its own secret must not be able to
/// steer a call's media to another bot's host, or to anything else the operator runs there. The networks a
/// bot may name are the ones somebody who can write its settings stated, narrowed to what it owns.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InstanceNetwork(Vec<SourceNetwork>);

impl InstanceNetwork {
    /// The networks `entries` write, or why one is refused: at least one and at most
    /// [`MAX_INSTANCE_NETWORK`], each a network in CIDR form with no bits set after its prefix, and each
    /// wholly inside one of `private_networks`. An empty list is not parsed here: clearing the setting is
    /// the caller's own case.
    pub fn parse<S: AsRef<str>>(entries: &[S], private_networks: &PrivateNetworks) -> Result<Self> {
        if entries.is_empty() || entries.len() > MAX_INSTANCE_NETWORK {
            return Err(Error::Invalid(format!(
                "an instance network lists 1 to {MAX_INSTANCE_NETWORK} networks, not {}",
                entries.len()
            )));
        }
        let mut networks = Vec::with_capacity(entries.len());
        for entry in entries {
            let network = SourceNetwork::parse_deployment_network(entry.as_ref())?;
            if private_networks.is_empty() {
                return Err(Error::Invalid(format!(
                    "{network} cannot be an instance network: this deployment allows no private network, and an instance network must lie inside one"
                )));
            }
            if !private_networks.covers(&network) {
                return Err(Error::Invalid(format!(
                    "{network} is not inside a private network this deployment allows: an instance network must lie wholly inside one"
                )));
            }
            networks.push(network);
        }
        Ok(Self(networks))
    }

    /// The networks as stored. Not checked against the deployment's private networks again: those are
    /// configuration and may have changed since the write, which is a reason to refuse the next save and not
    /// to fail every call the bot is already serving. A network that no longer reads back is corrupt.
    pub(crate) fn from_stored(stored: &[String]) -> Result<Self> {
        stored
            .iter()
            .map(|network| SourceNetwork::parse_deployment_network(network))
            .collect::<Result<Vec<_>>>()
            .map(Self)
            .map_err(|error| Error::Corrupt {
                what: "voice bot",
                reason: format!("its instance network does not read back: {error}"),
            })
    }

    /// The networks written out, as they are stored and shown.
    pub fn to_strings(&self) -> Vec<String> {
        self.0.iter().map(ToString::to_string).collect()
    }

    /// Whether nothing is listed.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Whether `address` is inside one of the networks.
    pub fn contains(&self, address: IpAddr) -> bool {
        self.0.iter().any(|network| network.contains(address))
    }
}

/// Why a `connect` host is not one the bot may name, for the route that answers `422 {"reason"}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceRefusal {
    /// The bot has neither an instance domain nor an instance network.
    NoInstanceSetting,
    /// An IP address, and the bot has no instance network.
    AddressWithoutNetwork,
    /// An IP address outside the bot's instance network.
    AddressOutsideNetwork,
    /// A name, and the bot has no instance domain.
    NameWithoutDomain,
    /// A name outside the bot's instance domain.
    NameOutsideDomain,
}

impl InstanceRefusal {
    /// The reason a client is given. Stable: a client library copies these into its fixtures.
    pub const fn reason(self) -> &'static str {
        match self {
            Self::NoInstanceSetting => {
                "this bot has no instance domain or instance network, so it may not name an instance"
            }
            Self::AddressWithoutNetwork => {
                "connect is an IP address, and this bot has no instance network"
            }
            Self::AddressOutsideNetwork => "connect is not inside this bot's instance network",
            Self::NameWithoutDomain => "connect is a name, and this bot has no instance domain",
            Self::NameOutsideDomain => "connect is not under this bot's instance domain",
        }
    }
}

/// Whether a bot may name `host` for a call's media connection: an IP address written out inside its
/// `network`, or a name under its `domain`. Which of the two it is decides which setting is asked, so a
/// name is never matched against a network and an address never against a domain, and `10.0.0.5.example.com`
/// is a name. The transport rule (`wss://`, or `ws://` to a private network) is a separate check, made first.
pub fn check_instance(
    domain: Option<&InstanceDomain>,
    network: &InstanceNetwork,
    host: &str,
) -> std::result::Result<(), InstanceRefusal> {
    if domain.is_none() && network.is_empty() {
        return Err(InstanceRefusal::NoInstanceSetting);
    }
    match written_out_address(host) {
        Some(address) if network.contains(address) => Ok(()),
        Some(_) if network.is_empty() => Err(InstanceRefusal::AddressWithoutNetwork),
        Some(_) => Err(InstanceRefusal::AddressOutsideNetwork),
        None => match domain {
            Some(domain) if domain.covers(host) => Ok(()),
            Some(_) => Err(InstanceRefusal::NameOutsideDomain),
            None => Err(InstanceRefusal::NameWithoutDomain),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invalid_message<T: std::fmt::Debug>(result: Result<T>) -> String {
        match result {
            Err(Error::Invalid(message)) => message,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn private() -> PrivateNetworks {
        PrivateNetworks::parse(&["10.0.0.0/8", "fd00::/8"]).expect("private networks")
    }

    fn network(entries: &[&str]) -> InstanceNetwork {
        InstanceNetwork::parse(entries, &private()).expect("an instance network")
    }

    #[test]
    fn an_instance_network_inside_a_private_network_is_accepted_and_read_back() {
        let parsed = network(&["10.1.2.0/24", " fd00:1::/64 ", "10.9.9.9"]);
        assert_eq!(
            parsed.to_strings(),
            ["10.1.2.0/24", "fd00:1::/64", "10.9.9.9/32"]
        );
        assert!(parsed.contains("10.1.2.77".parse().expect("address")));
        assert!(parsed.contains("fd00:1::5".parse().expect("address")));
        assert!(!parsed.contains("10.1.3.1".parse().expect("address")));
        // The control for the refusals below: the whole private network itself is fine.
        assert!(InstanceNetwork::parse(&["10.0.0.0/8"], &private()).is_ok());
    }

    #[test]
    fn an_instance_network_wider_than_or_outside_the_private_networks_is_refused() {
        for entry in [
            "198.51.100.0/24",
            "10.0.0.0/7",
            "0.0.0.0/0",
            "192.0.2.0/24",
            "fd00::/7",
            "2001:db8::/32",
            "10.0.0.5/24",
            "not-a-network",
            "",
        ] {
            let message = invalid_message(InstanceNetwork::parse(&[entry], &private()));
            assert!(!message.is_empty(), "{entry}");
        }
        let message = invalid_message(InstanceNetwork::parse(&["192.0.2.0/24"], &private()));
        assert!(
            message.contains("is not inside a private network this deployment allows"),
            "{message}"
        );
        // Each entry is held to it, not just the first.
        assert!(InstanceNetwork::parse(&["10.1.0.0/16", "192.0.2.0/24"], &private()).is_err());
    }

    #[test]
    fn an_instance_network_needs_a_private_network_to_lie_in_and_one_to_eight_entries() {
        let message = invalid_message(InstanceNetwork::parse(
            &["10.1.0.0/16"],
            &PrivateNetworks::none(),
        ));
        assert!(message.contains("allows no private network"), "{message}");
        let empty: [&str; 0] = [];
        assert!(InstanceNetwork::parse(&empty, &private()).is_err());
        let eight: Vec<String> = (0..8).map(|index| format!("10.{index}.0.0/16")).collect();
        assert!(InstanceNetwork::parse(&eight, &private()).is_ok());
        let nine: Vec<String> = (0..9).map(|index| format!("10.{index}.0.0/16")).collect();
        assert!(InstanceNetwork::parse(&nine, &private()).is_err());
    }

    fn bots_domain() -> InstanceDomain {
        InstanceDomain::parse("bots.example.com").expect("domain")
    }

    #[test]
    fn an_ip_inside_the_instance_network_is_accepted() {
        let network = network(&["10.1.2.0/24", "fd00:1::/64"]);
        assert_eq!(check_instance(None, &network, "10.1.2.9"), Ok(()));
        assert_eq!(check_instance(None, &network, "[fd00:1::9]"), Ok(()));
        // With a domain beside it, the address is still judged by the network.
        assert_eq!(
            check_instance(Some(&bots_domain()), &network, "10.1.2.9"),
            Ok(())
        );
    }

    #[test]
    fn an_ip_outside_the_instance_network_is_refused_with_its_own_reason() {
        let network = network(&["10.1.2.0/24"]);
        assert_eq!(
            check_instance(Some(&bots_domain()), &network, "10.1.3.9"),
            Err(InstanceRefusal::AddressOutsideNetwork)
        );
        assert_eq!(
            check_instance(None, &network, "[fd00:1::9]"),
            Err(InstanceRefusal::AddressOutsideNetwork)
        );
        // A bot with only a domain may name no address, however private.
        assert_eq!(
            check_instance(
                Some(&bots_domain()),
                &InstanceNetwork::default(),
                "10.1.2.9"
            ),
            Err(InstanceRefusal::AddressWithoutNetwork)
        );
    }

    #[test]
    fn a_name_is_judged_by_the_domain_alone() {
        let network = network(&["10.1.2.0/24"]);
        assert_eq!(
            check_instance(Some(&bots_domain()), &network, "a.bots.example.com"),
            Ok(())
        );
        assert_eq!(
            check_instance(Some(&bots_domain()), &network, "evil.example.com"),
            Err(InstanceRefusal::NameOutsideDomain)
        );
        assert_eq!(
            check_instance(None, &network, "a.bots.example.com"),
            Err(InstanceRefusal::NameWithoutDomain)
        );
    }

    #[test]
    fn a_host_that_starts_with_an_address_is_a_name_not_an_address() {
        let network = network(&["10.0.0.0/8"]);
        assert_eq!(
            check_instance(None, &network, "10.0.0.5.evil.example"),
            Err(InstanceRefusal::NameWithoutDomain)
        );
        assert_eq!(
            check_instance(Some(&bots_domain()), &network, "10.0.0.5.evil.example"),
            Err(InstanceRefusal::NameOutsideDomain)
        );
        // The same name under the bot's own domain is a name under it, and is accepted as one.
        assert_eq!(
            check_instance(Some(&bots_domain()), &network, "10.0.0.5.bots.example.com"),
            Ok(())
        );
    }

    #[test]
    fn a_bot_with_neither_setting_may_name_nothing_and_the_reasons_are_stable() {
        let none = InstanceNetwork::default();
        for host in ["10.0.0.5", "bots.example.com", "[fd00::1]"] {
            assert_eq!(
                check_instance(None, &none, host),
                Err(InstanceRefusal::NoInstanceSetting),
                "{host}"
            );
        }
        assert_eq!(
            InstanceRefusal::NoInstanceSetting.reason(),
            "this bot has no instance domain or instance network, so it may not name an instance"
        );
        assert_eq!(
            InstanceRefusal::AddressWithoutNetwork.reason(),
            "connect is an IP address, and this bot has no instance network"
        );
        assert_eq!(
            InstanceRefusal::AddressOutsideNetwork.reason(),
            "connect is not inside this bot's instance network"
        );
        assert_eq!(
            InstanceRefusal::NameWithoutDomain.reason(),
            "connect is a name, and this bot has no instance domain"
        );
        assert_eq!(
            InstanceRefusal::NameOutsideDomain.reason(),
            "connect is not under this bot's instance domain"
        );
    }
}
