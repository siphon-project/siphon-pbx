//! The deployment's own address rules, enforced by the TLS proxy: which addresses may reach any site at all,
//! and which may reach the operator console.
//!
//! **These are the operator's, and they apply to everybody.** They are rendered into the Caddyfile siphon-pbx
//! writes for the proxy ([`crate::caddy`]): on the HTTPS site a refused address is answered `403` before its
//! request reaches siphon-pbx, and on the SIP over TLS port a refused connection is closed before its TLS
//! handshake. An organisation's own rules are a different thing ([`crate::access_rules`]): they are decided
//! inside siphon-pbx and can only refuse that organisation's own traffic, so they are never rendered here.
//!
//! Three lists, decided by [`decide`]:
//! - `deny`: an address one of them holds is refused everywhere, whatever the allow lists say;
//! - `allow`: when it is not empty, only an address one of them holds may reach the deployment at all;
//! - `console_allow`: when it is not empty, only an address one of them holds may reach the operator
//!   console, on top of the two above. Organisations' hostnames and SIP are not affected by it.
//!
//! The proxy sees the address that connected to it (Caddy's `remote_ip`), which is the client's own: nothing
//! is in front of it. That is also the address siphon-pbx reads for a request through it
//! (`X-Forwarded-For`, believed from the proxy alone), which is how a write is checked against the address
//! making it.
//!
//! **A write is the proxy's configuration as well as rows.** [`set`] writes the rows in a transaction, loads
//! the render of the new rules into the running proxy and writes it as the file the proxy restarts on, and
//! commits only once the proxy took it. A render the proxy refuses, or a proxy that cannot be reached, rolls
//! the rows back and leaves the proxy on what it ran, so the database never says one thing while the proxy
//! does another. The transaction holds a lock on the table across the load, so two writes are loaded in the
//! order they commit.
//!
//! **A write may not shut out the address making it.** [`set`] refuses rules that would refuse the
//! requester at the console. The way back for an operator locked out some other way (a new address, a
//! provider change) is `siphon-pbx proxy reset`, which is [`remove_all`] followed by a load.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::access_rules::{self, Decision, RuleAction};
use crate::audit::{self, Actor};
use crate::caddy::{self, CertificateStorage, ProxyDirectory, ProxyError, Written};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::hostnames::Hostname;
use crate::trunks::SourceNetwork;

/// The most networks one list may hold. Every one of them is written into the proxy's configuration.
pub const MAX_ENTRIES: usize = 500;

/// The SQLSTATE Postgres reports for a table that does not exist.
const UNDEFINED_TABLE: &str = "42P01";

/// The deployment's address rules.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AddressRules {
    /// With any entry, the only networks that may reach the deployment.
    pub allow: Vec<SourceNetwork>,
    /// Networks that may not reach the deployment, whatever an allow list says.
    pub deny: Vec<SourceNetwork>,
    /// With any entry, the only networks that may reach the operator console.
    pub console_allow: Vec<SourceNetwork>,
}

impl AddressRules {
    /// Whether there are no rules at all, which is what a deployment that configured none runs.
    pub fn is_empty(&self) -> bool {
        self.allow.is_empty() && self.deny.is_empty() && self.console_allow.is_empty()
    }
}

/// The rules as an operator writes them: each list a set of networks in CIDR form, or single addresses.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WrittenRules {
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
    #[serde(default)]
    pub console_allow: Vec<String>,
}

impl WrittenRules {
    /// The rules these name, or why they are not rules. A network that holds every address (`/0`) is
    /// refused, as is one written with bits after its prefix, an entry named twice in one list, and a
    /// network that is both allowed and denied (the deny would win, so it means nothing in the allow list).
    pub fn parse(self) -> Result<AddressRules> {
        let mut rules = AddressRules {
            allow: networks(&self.allow, "allow")?,
            deny: networks(&self.deny, "deny")?,
            console_allow: networks(&self.console_allow, "console allow")?,
        };
        if let Some(both) = rules
            .allow
            .iter()
            .chain(&rules.console_allow)
            .find(|network| rules.deny.contains(network))
        {
            return Err(Error::Invalid(format!(
                "{both} is both allowed and denied; a deny would win, so name it in one list"
            )));
        }
        sort(&mut rules);
        Ok(rules)
    }
}

fn networks(written: &[String], list: &str) -> Result<Vec<SourceNetwork>> {
    if written.len() > MAX_ENTRIES {
        return Err(Error::Invalid(format!(
            "the {list} list may have at most {MAX_ENTRIES} networks"
        )));
    }
    let mut parsed = Vec::with_capacity(written.len());
    for entry in written {
        // Said in this list's own words: the parser's refusal of a /0 is written for a trunk's networks.
        if entry.trim().ends_with("/0") {
            return Err(Error::Invalid(format!(
                "the {list} list: {} holds every address, so it would refuse or admit everybody; name narrower networks",
                entry.trim()
            )));
        }
        let network = SourceNetwork::parse_deployment_network(entry)
            .map_err(|error| Error::Invalid(format!("the {list} list: {error}")))?;
        if parsed.contains(&network) {
            return Err(Error::Invalid(format!(
                "the {list} list names {network} twice"
            )));
        }
        parsed.push(network);
    }
    Ok(parsed)
}

fn sort(rules: &mut AddressRules) {
    for list in [&mut rules.allow, &mut rules.deny, &mut rules.console_allow] {
        list.sort_by_key(ToString::to_string);
    }
}

/// What `rules` make of `address`: on an organisation's site or SIP when `at_console` is false, at the
/// operator console when it is true. The same meaning the proxy's rendered configuration has, which is what
/// a write is checked against.
pub fn decide(rules: &AddressRules, address: IpAddr, at_console: bool) -> Decision {
    let deployment = rules
        .deny
        .iter()
        .map(|network| (RuleAction::Deny, network))
        .chain(
            rules
                .allow
                .iter()
                .map(|network| (RuleAction::Allow, network)),
        );
    if access_rules::decide(deployment, address) == Decision::Refused {
        return Decision::Refused;
    }
    if at_console {
        let console = rules
            .console_allow
            .iter()
            .map(|network| (RuleAction::Allow, network));
        return access_rules::decide(console, address);
    }
    Decision::Allowed
}

/// Where this siphon-pbx's proxy is: the directory its configuration and admin socket are on, the host the
/// console is served at, which the console-only list is rendered against, and where the proxy keeps its
/// certificates, which every render restates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proxy {
    pub directory: ProxyDirectory,
    pub console: Hostname,
    pub storage: CertificateStorage,
}

impl Proxy {
    /// Load the render of `rules` into the proxy and write it as the file it restarts on.
    async fn apply(&self, rules: &AddressRules) -> std::result::Result<Written, ProxyError> {
        caddy::apply(&self.directory, rules, &self.console, self.storage).await
    }

    /// Put the proxy back on `rules` after a write that did not commit. Logged, not returned: the caller
    /// is already failing with the reason that mattered.
    async fn restore(&self, rules: &AddressRules) {
        if let Err(error) = self.apply(rules).await {
            tracing::error!(%error, "the TLS proxy could not be put back on the stored address rules; run `siphon-pbx proxy apply` or reload the proxy from the console");
        }
    }
}

/// The rules as stored.
async fn stored(client: &impl GenericClient) -> Result<AddressRules> {
    let rows = client
        .query(
            "SELECT list, network::text FROM proxy_address_rules ORDER BY list, network",
            &[],
        )
        .await?;
    let mut rules = AddressRules::default();
    for row in rows {
        let list: &str = row.get(0);
        let network: &str = row.get(1);
        let corrupt = |reason: String| Error::Corrupt {
            what: "proxy address rule",
            reason,
        };
        let network = SourceNetwork::parse_deployment_network(network)
            .map_err(|error| corrupt(error.to_string()))?;
        match list {
            "allow" => rules.allow.push(network),
            "deny" => rules.deny.push(network),
            "console_allow" => rules.console_allow.push(network),
            other => return Err(corrupt(format!("{other} is not one of the lists"))),
        }
    }
    sort(&mut rules);
    Ok(rules)
}

/// The deployment's rules.
pub async fn rules(database: &Database) -> Result<AddressRules> {
    let connection = database.get().await?;
    stored(&*connection).await
}

/// The rules to render the proxy's configuration with before siphon-pbx has started: none on a database
/// whose migrations have not made the table yet, since then none can have been written. Anything else that
/// goes wrong is an error, because a proxy started without rules that exist would let in what they refuse.
pub async fn rules_for_rendering(database: &Database) -> Result<AddressRules> {
    match rules(database).await {
        Err(Error::Database(error))
            if error
                .code()
                .is_some_and(|code| code.code() == UNDEFINED_TABLE) =>
        {
            Ok(AddressRules::default())
        }
        other => other,
    }
}

/// Replace every row with `rules` in `transaction`, recording it against `by`.
async fn replace(
    transaction: &impl GenericClient,
    by: Actor<'_>,
    rules: &AddressRules,
    action: &str,
) -> Result<()> {
    transaction
        .execute("DELETE FROM proxy_address_rules", &[])
        .await?;
    let entries = rules
        .allow
        .iter()
        .map(|network| ("allow", network))
        .chain(rules.deny.iter().map(|network| ("deny", network)))
        .chain(
            rules
                .console_allow
                .iter()
                .map(|network| ("console_allow", network)),
        );
    for (list, network) in entries {
        transaction
            .execute(
                "INSERT INTO proxy_address_rules (list, network) VALUES ($1, $2::text::cidr)",
                &[&list, &network.to_string()],
            )
            .await?;
    }
    audit::record(transaction, None, by, action, &summary(rules)).await
}

/// Make `rules` the deployment's, in the database and in the proxy, unless they would refuse `requester`,
/// the address the change is made from, at the console.
///
/// The proxy is loaded before the rows commit, and the rows roll back if it refuses the render or cannot be
/// reached ([`Error::Proxy`], carrying the proxy's own reason). Should the commit itself fail after the
/// proxy took the render, the proxy is put back on the rules that were stored.
pub async fn set(
    database: &Database,
    by: Actor<'_>,
    proxy: &Proxy,
    rules: AddressRules,
    requester: IpAddr,
) -> Result<AddressRules> {
    if decide(&rules, requester, true) == Decision::Refused {
        return Err(Error::WouldRefuseTheRequester(requester.to_canonical()));
    }
    write(database, by, proxy, rules, "proxy-address-rules.set").await
}

/// Remove every rule, in the database and in the proxy, through the same load-then-commit as [`set`]. No
/// address is checked: rules that are gone refuse nobody.
pub async fn clear(database: &Database, by: Actor<'_>, proxy: &Proxy) -> Result<()> {
    write(
        database,
        by,
        proxy,
        AddressRules::default(),
        "proxy-address-rules.cleared",
    )
    .await
    .map(|_| ())
}

async fn write(
    database: &Database,
    by: Actor<'_>,
    proxy: &Proxy,
    rules: AddressRules,
    action: &str,
) -> Result<AddressRules> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Two writes are loaded and committed one after the other, so the proxy ends on the one that committed
    // last.
    transaction
        .execute("LOCK TABLE proxy_address_rules IN EXCLUSIVE MODE", &[])
        .await?;
    let before = stored(&transaction).await?;
    replace(&transaction, by, &rules, action).await?;
    match proxy.apply(&rules).await {
        Ok(_) => {}
        // Caddy took the render, but the file it would restart on could not be written: put it back on the
        // stored rules, so a restart does not quietly undo or redo this.
        Err(error @ (ProxyError::Write(_) | ProxyError::Directory(_))) => {
            proxy.restore(&before).await;
            return Err(error.into());
        }
        // Nothing was loaded: dropping the transaction rolls the rows back.
        Err(error) => return Err(error.into()),
    }
    if let Err(error) = transaction.commit().await {
        tracing::error!(%error, "the address rules were loaded into the TLS proxy and could not be committed; putting the proxy back on the stored rules");
        proxy.restore(&before).await;
        return Err(error.into());
    }
    Ok(rules)
}

/// Remove every rule from the database alone, recorded against `by`: how many there were. For
/// `siphon-pbx proxy reset`, which loads the proxy itself afterwards, and which must clear the rules even
/// when the proxy is not running.
pub async fn remove_all(database: &Database, by: Actor<'_>) -> Result<u64> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute("LOCK TABLE proxy_address_rules IN EXCLUSIVE MODE", &[])
        .await?;
    let removed = transaction
        .execute("DELETE FROM proxy_address_rules", &[])
        .await?;
    audit::record(
        &transaction,
        None,
        by,
        "proxy-address-rules.reset",
        &format!("{removed} entries"),
    )
    .await?;
    transaction.commit().await?;
    Ok(removed)
}

/// Load the render of the stored rules into the proxy and write it as the file it restarts on: what to do
/// after the proxy restarted from a file that went missing, or to check it is running what is stored.
pub async fn reapply(database: &Database, proxy: &Proxy) -> Result<Written> {
    let rules = rules(database).await?;
    Ok(proxy.apply(&rules).await?)
}

/// The rules in one line, for the audit log.
fn summary(rules: &AddressRules) -> String {
    let list = |networks: &[SourceNetwork]| {
        if networks.is_empty() {
            "-".to_owned()
        } else {
            networks
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(",")
        }
    };
    format!(
        "allow {}; deny {}; console allow {}",
        list(&rules.allow),
        list(&rules.deny),
        list(&rules.console_allow)
    )
}

/// The networks of every list, once each, for a test that compares what was rendered with what was set.
#[cfg(test)]
fn every_network(rules: &AddressRules) -> std::collections::BTreeSet<String> {
    rules
        .allow
        .iter()
        .chain(&rules.deny)
        .chain(&rules.console_allow)
        .map(ToString::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn written(allow: &[&str], deny: &[&str], console_allow: &[&str]) -> WrittenRules {
        let owned = |list: &[&str]| list.iter().map(|entry| (*entry).to_owned()).collect();
        WrittenRules {
            allow: owned(allow),
            deny: owned(deny),
            console_allow: owned(console_allow),
        }
    }

    fn address(text: &str) -> IpAddr {
        text.parse().expect("address")
    }

    #[test]
    fn a_deny_refuses_its_network_everywhere_and_its_neighbour_is_served() {
        let rules = written(&[], &["203.0.113.0/24"], &[])
            .parse()
            .expect("rules");
        for at_console in [false, true] {
            assert_eq!(
                decide(&rules, address("203.0.113.9"), at_console),
                Decision::Refused
            );
            assert_eq!(
                decide(&rules, address("198.51.100.7"), at_console),
                Decision::Allowed
            );
            // An IPv4 address written as IPv6 is the address it is.
            assert_eq!(
                decide(&rules, address("::ffff:203.0.113.9"), at_console),
                Decision::Refused
            );
        }
    }

    #[test]
    fn a_deny_wins_over_an_allow_that_holds_the_same_address() {
        let rules = written(&["203.0.113.0/24"], &["203.0.113.9"], &[])
            .parse()
            .expect("rules");
        assert_eq!(
            decide(&rules, address("203.0.113.9"), false),
            Decision::Refused
        );
        assert_eq!(
            decide(&rules, address("203.0.113.10"), false),
            Decision::Allowed
        );
    }

    #[test]
    fn an_allow_list_admits_only_what_it_holds() {
        let rules = written(&["192.0.2.0/24"], &[], &[]).parse().expect("rules");
        assert_eq!(
            decide(&rules, address("192.0.2.10"), false),
            Decision::Allowed
        );
        assert_eq!(
            decide(&rules, address("198.51.100.7"), false),
            Decision::Refused
        );
    }

    #[test]
    fn the_console_list_refuses_only_at_the_console() {
        let rules = written(&[], &[], &["192.0.2.10"]).parse().expect("rules");
        // The organisations' sites and SIP are not the console list's.
        assert_eq!(
            decide(&rules, address("198.51.100.7"), false),
            Decision::Allowed
        );
        assert_eq!(
            decide(&rules, address("198.51.100.7"), true),
            Decision::Refused
        );
        assert_eq!(
            decide(&rules, address("192.0.2.10"), true),
            Decision::Allowed
        );
    }

    #[test]
    fn the_console_list_does_not_admit_what_the_deployment_denies() {
        let rules = written(&[], &["192.0.2.0/25"], &["192.0.2.0/24"]).parse();
        // A deny inside a wider console allow is not the same network, so the write takes both, and at the
        // console the deny is still what decides the addresses it holds.
        let rules = rules.expect("rules");
        assert_eq!(
            decide(&rules, address("192.0.2.10"), true),
            Decision::Refused
        );
        // The control: the console list's address the deny does not hold is served there.
        assert_eq!(
            decide(&rules, address("192.0.2.200"), true),
            Decision::Allowed
        );
    }

    #[test]
    fn no_rules_refuse_nobody() {
        let rules = AddressRules::default();
        assert!(rules.is_empty());
        for at_console in [false, true] {
            assert_eq!(
                decide(&rules, address("203.0.113.9"), at_console),
                Decision::Allowed
            );
        }
    }

    #[test]
    fn a_network_that_holds_everything_or_is_not_one_is_refused() {
        for refused in [
            written(&["0.0.0.0/0"], &[], &[]),
            written(&[], &["::/0"], &[]),
            written(&[], &[], &["192.0.2.1/24"]),
            written(&["pbx.example.com"], &[], &[]),
            written(&["192.0.2.0/24", "192.0.2.0/24"], &[], &[]),
            written(&["192.0.2.0/24"], &["192.0.2.0/24"], &[]),
            written(&[], &["192.0.2.0/24"], &["192.0.2.0/24"]),
            written(&["::ffff:192.0.2.1"], &[], &[]),
        ] {
            assert!(
                matches!(refused.clone().parse(), Err(Error::Invalid(_))),
                "{refused:?}"
            );
        }
        // The control: the same lists written once each are rules.
        let taken = written(
            &["192.0.2.0/24", "2001:db8::/32"],
            &["203.0.113.0/24"],
            &["192.0.2.10"],
        )
        .parse()
        .expect("rules");
        assert_eq!(
            every_network(&taken),
            BTreeSet::from([
                "192.0.2.0/24".to_owned(),
                "2001:db8::/32".to_owned(),
                "203.0.113.0/24".to_owned(),
                "192.0.2.10/32".to_owned(),
            ])
        );
    }

    #[test]
    fn a_list_longer_than_the_limit_is_refused() {
        let many: Vec<String> = (0..=MAX_ENTRIES)
            .map(|index| format!("10.{}.{}.0/24", index / 256, index % 256))
            .collect();
        let rules = WrittenRules {
            deny: many.clone(),
            ..WrittenRules::default()
        };
        assert!(matches!(rules.parse(), Err(Error::Invalid(_))));
        let rules = WrittenRules {
            deny: many[..MAX_ENTRIES].to_vec(),
            ..WrittenRules::default()
        };
        assert!(rules.parse().is_ok());
    }

    #[test]
    fn the_summary_names_every_list() {
        let rules = written(&["192.0.2.0/24"], &[], &["192.0.2.10"])
            .parse()
            .expect("rules");
        assert_eq!(
            summary(&rules),
            "allow 192.0.2.0/24; deny -; console allow 192.0.2.10/32"
        );
    }
}
