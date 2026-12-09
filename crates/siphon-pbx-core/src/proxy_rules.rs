//! The deployment's own address rules, enforced by the TLS proxy: which addresses may reach any site at all,
//! and which may reach the operator console.
//!
//! **These are the operator's, and they apply to everybody.** They are rendered into the Caddyfile siphon-pbx
//! writes for the proxy ([`crate::caddy`]): on the HTTPS site a refused address is answered `403` before its
//! request reaches siphon-pbx, and on the SIP over TLS port a refused connection is closed before its TLS
//! handshake. An organisation's own rules are a different thing ([`crate::access_rules`]): they are decided
//! inside siphon-pbx and can only refuse that organisation's own traffic, so they are never rendered here.
//!
//! Three lists, decided by [`decide`], and a rate limit ([`RateLimit`]):
//! - `deny`: an address one of them holds is refused everywhere, whatever the allow lists say;
//! - `allow`: when it is not empty, only an address one of them holds may reach the deployment at all;
//! - `console_allow`: when it is not empty, only an address one of them holds may reach the operator
//!   console, on top of the two above. Organisations' hostnames and SIP are not affected by it;
//! - `rate_limit`: when set, at most so many requests from one address in a window, on every HTTPS site; one
//!   past it is answered `429` with `Retry-After`. SIP over TLS is not affected by it.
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
//!
//! **The proxy has one configuration.** The deployment's wildcard certificate
//! ([`crate::wildcard_certificate`]) is rendered into the same file, so a load of either restates the other
//! as stored, and both are written under the one lock (`lock`) and through the one load-then-commit
//! (`load_then_commit`). A reset removes the rules and keeps the wildcard: it is not an access rule, and
//! nothing about it can shut an operator out of the console (a base the console sits under is refused).

use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::access_rules::{self, Decision, RuleAction};
use crate::audit::{self, Actor};
use crate::caddy::{
    self, CertificateIssuer, CertificateStorage, ProxyDirectory, ProxyError, Written,
};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::hostnames::Hostname;
use crate::seal::MasterKey;
use crate::trunks::SourceNetwork;
use crate::wildcard_certificate::{self, Wildcard};

/// The most networks one list may hold. Every one of them is written into the proxy's configuration.
pub const MAX_ENTRIES: usize = 500;

/// The SQLSTATE Postgres reports for a table that does not exist.
const UNDEFINED_TABLE: &str = "42P01";

/// The fewest requests a rate limit may allow from one address in its window. A load of the console costs
/// about thirty requests from one address (its page, script, style, fonts and icons, then the calls its view
/// makes as it opens: the System view alone makes nine at once, and again every thirty seconds), so a limit
/// below this one could refuse an operator the console that would change it, and an office of people sharing
/// one address their organisation's pages.
pub const MIN_EVENTS: u32 = 100;

/// The most requests a limit may allow in its window: past this the limit refuses nothing a person sends.
pub const MAX_EVENTS: u32 = 100_000;

/// The fewest requests a limit may allow from one address a minute, whatever its window: a long window with
/// [`MIN_EVENTS`] in it would starve a console left open, which polls. The same floor as [`MIN_EVENTS`],
/// spread over a minute.
pub const MIN_EVENTS_PER_MINUTE: u32 = 100;

/// The shortest window, in seconds.
pub const MIN_WINDOW_SECONDS: u32 = 1;

/// The longest window, in seconds: an hour. A longer one remembers every request an address made for longer
/// than a limit on abuse needs to.
pub const MAX_WINDOW_SECONDS: u32 = 3600;

/// The deployment's rate limit: at most `events` requests from one address in any `window_seconds`. An IPv6
/// address counts with the rest of its /64, which is what one subscriber is given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateLimit {
    pub events: u32,
    pub window_seconds: u32,
}

impl RateLimit {
    /// The limit, or why it is not one the proxy should enforce: outside the bounds above, or so low that the
    /// console itself could not be used under it.
    pub fn check(self) -> Result<Self> {
        if !(MIN_WINDOW_SECONDS..=MAX_WINDOW_SECONDS).contains(&self.window_seconds) {
            return Err(Error::Invalid(format!(
                "the rate limit's window must be {MIN_WINDOW_SECONDS} to {MAX_WINDOW_SECONDS} seconds"
            )));
        }
        if self.events > MAX_EVENTS {
            return Err(Error::Invalid(format!(
                "the rate limit may allow at most {MAX_EVENTS} requests in its window"
            )));
        }
        if self.events < MIN_EVENTS {
            return Err(Error::Invalid(format!(
                "the rate limit must allow at least {MIN_EVENTS} requests in its window: one load of the console costs about thirty, so fewer could refuse you the console that would change it"
            )));
        }
        if u64::from(self.events) * 60
            < u64::from(self.window_seconds) * u64::from(MIN_EVENTS_PER_MINUTE)
        {
            return Err(Error::Invalid(format!(
                "the rate limit must allow at least {MIN_EVENTS_PER_MINUTE} requests a minute, so {} in {} seconds is too few: a console left open polls, and would be refused",
                self.events, self.window_seconds
            )));
        }
        Ok(self)
    }
}

/// The deployment's address rules.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct AddressRules {
    /// With any entry, the only networks that may reach the deployment.
    pub allow: Vec<SourceNetwork>,
    /// Networks that may not reach the deployment, whatever an allow list says.
    pub deny: Vec<SourceNetwork>,
    /// With any entry, the only networks that may reach the operator console.
    pub console_allow: Vec<SourceNetwork>,
    /// When set, the most requests one address may make in a window, on every HTTPS site.
    pub rate_limit: Option<RateLimit>,
}

impl AddressRules {
    /// Whether there are no rules at all, which is what a deployment that configured none runs.
    pub fn is_empty(&self) -> bool {
        !self.refuses_addresses() && self.rate_limit.is_none()
    }

    /// Whether any list names a network: the rules that refuse an address outright.
    pub fn refuses_addresses(&self) -> bool {
        !(self.allow.is_empty() && self.deny.is_empty() && self.console_allow.is_empty())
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
    /// Absent or null, no rate limit.
    #[serde(default)]
    pub rate_limit: Option<RateLimit>,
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
            rate_limit: self.rate_limit.map(RateLimit::check).transpose()?,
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
/// console is served at, which the console-only list is rendered against, where the proxy keeps its
/// certificates, which every render restates, which authority it issues from, which decides how the wildcard
/// certificate's site is rendered, and the master key its DNS credentials are opened with.
#[derive(Debug, Clone)]
pub struct Proxy {
    pub directory: ProxyDirectory,
    pub console: Hostname,
    pub storage: CertificateStorage,
    pub issuer: CertificateIssuer,
    pub master_key: Option<std::sync::Arc<MasterKey>>,
    /// Whether this node serves `turns:` on every organisation's own host on 443 (`SIPHON_PBX_TURN_TLS`): the
    /// render then puts a layer4 server on 443 that tells a TURN stream from HTTP after the TLS is terminated.
    pub turns_on_organisation_hosts: bool,
    /// The Arnacon app listener's domain, when this deployment is an Arnacon endpoint: the proxy carries it to
    /// siphon-sip's app listener (`caddy::NodeSites::arnacon`).
    pub arnacon_domain: Option<Hostname>,
}

impl Proxy {
    /// The master key the wildcard certificate's credentials are sealed under, when one is configured.
    pub fn master_key(&self) -> Option<&MasterKey> {
        self.master_key.as_deref()
    }

    /// The render of `configuration` for this proxy.
    pub fn render(&self, configuration: &ProxyConfiguration) -> String {
        caddy::render_serving_turns(
            &self.directory,
            &configuration.rules,
            configuration.wildcard.as_ref(),
            &self.console,
            self.storage,
            self.issuer,
            self.sites(),
        )
    }

    /// What this node's sites serve beyond every node's.
    fn sites(&self) -> caddy::NodeSites<'_> {
        caddy::NodeSites {
            turns: self.turns_on_organisation_hosts,
            arnacon: self.arnacon_domain.as_ref(),
        }
    }

    /// Load the render of `configuration` into the proxy and write it as the file it restarts on.
    pub async fn apply(
        &self,
        configuration: &ProxyConfiguration,
    ) -> std::result::Result<Written, ProxyError> {
        caddy::apply_serving_turns(
            &self.directory,
            &configuration.rules,
            configuration.wildcard.as_ref(),
            &self.console,
            self.storage,
            self.issuer,
            self.sites(),
        )
        .await
    }

    /// Put the proxy back on `configuration` after a write that did not commit. Logged, not returned: the
    /// caller is already failing with the reason that mattered.
    async fn restore(&self, configuration: &ProxyConfiguration) {
        if let Err(error) = self.apply(configuration).await {
            tracing::error!(%error, "the TLS proxy could not be put back on the stored configuration; run `siphon-pbx proxy apply` or reload the proxy from the console");
        }
    }
}

/// Everything the deployment configures in its proxy: the address rules and the wildcard certificate. A load
/// replaces the proxy's whole configuration, so every write renders both, the one it changes and the other
/// as stored.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyConfiguration {
    pub rules: AddressRules,
    pub wildcard: Option<Wildcard>,
}

/// Take the proxy's configuration for writing, to the end of `transaction`: one lock for the address rules
/// and the wildcard certificate, so two writes of either are loaded in the order they commit.
pub(crate) async fn lock(transaction: &impl GenericClient) -> Result<()> {
    transaction
        .execute("LOCK TABLE proxy_address_rules IN EXCLUSIVE MODE", &[])
        .await?;
    Ok(())
}

/// The configuration as stored, the wildcard's credentials opened under `key`.
pub(crate) async fn stored_configuration(
    client: &impl GenericClient,
    key: Option<&MasterKey>,
) -> Result<ProxyConfiguration> {
    Ok(ProxyConfiguration {
        rules: stored(client).await?,
        wildcard: wildcard_certificate::stored(client, key).await?,
    })
}

/// The address rules as stored, for a write of the wildcard certificate that cannot read them with it.
pub(crate) async fn stored_rules(client: &impl GenericClient) -> Result<AddressRules> {
    stored(client).await
}

/// The deployment's whole proxy configuration, the wildcard's credentials opened under `key`.
pub async fn configuration(
    database: &Database,
    key: Option<&MasterKey>,
) -> Result<ProxyConfiguration> {
    let connection = database.get().await?;
    stored_configuration(&*connection, key).await
}

/// Load `after` into the proxy, then commit `transaction`, which has written it. Nothing loaded rolls the rows
/// back; a load whose file could not be written, or a commit that fails after the proxy took it, puts the
/// proxy back on `before`.
pub(crate) async fn load_then_commit(
    transaction: tokio_postgres::Transaction<'_>,
    proxy: &Proxy,
    before: &ProxyConfiguration,
    after: &ProxyConfiguration,
) -> Result<()> {
    match proxy.apply(after).await {
        Ok(_) => {}
        // Caddy took the render, but the file it would restart on could not be written: put it back on the
        // stored configuration, so a restart does not quietly undo or redo this.
        Err(error @ (ProxyError::Write(_) | ProxyError::Directory(_))) => {
            proxy.restore(before).await;
            return Err(error.into());
        }
        // Nothing was loaded: dropping the transaction rolls the rows back.
        Err(error) => return Err(error.into()),
    }
    if let Err(error) = transaction.commit().await {
        tracing::error!(%error, "a change was loaded into the TLS proxy and could not be committed; putting the proxy back on the stored configuration");
        proxy.restore(before).await;
        return Err(error.into());
    }
    Ok(())
}

/// The rate limit as stored.
async fn stored_rate_limit(client: &impl GenericClient) -> Result<Option<RateLimit>> {
    let row = client
        .query_opt("SELECT events, window_seconds FROM proxy_rate_limit", &[])
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let corrupt = |reason: String| Error::Corrupt {
        what: "proxy rate limit",
        reason,
    };
    let events: i32 = row.get(0);
    let window_seconds: i32 = row.get(1);
    let limit = RateLimit {
        events: u32::try_from(events).map_err(|error| corrupt(error.to_string()))?,
        window_seconds: u32::try_from(window_seconds)
            .map_err(|error| corrupt(error.to_string()))?,
    };
    limit
        .check()
        .map(Some)
        .map_err(|error| corrupt(error.to_string()))
}

/// The rules as stored.
async fn stored(client: &impl GenericClient) -> Result<AddressRules> {
    let mut rules = stored_lists(client).await?;
    rules.rate_limit = stored_rate_limit(client).await?;
    Ok(rules)
}

/// The lists as stored, without the rate limit.
async fn stored_lists(client: &impl GenericClient) -> Result<AddressRules> {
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

/// Whether `error` is Postgres saying a table does not exist.
fn undefined_table(error: &Error) -> bool {
    matches!(error, Error::Database(error) if error.code().is_some_and(|code| code.code() == UNDEFINED_TABLE))
}

/// The rules to render the proxy's configuration with before siphon-pbx has started: no lists on a database
/// whose migrations have not made their table yet, and no rate limit on one that has not made the rate
/// limit's, since then none can have been written. The two are read apart, so a database between the two
/// migrations still renders the lists it holds. Anything else that goes wrong is an error, because a proxy
/// started without rules that exist would let in what they refuse.
pub async fn rules_for_rendering(database: &Database) -> Result<AddressRules> {
    let connection = database.get().await?;
    let mut rules = match stored_lists(&*connection).await {
        Err(error) if undefined_table(&error) => AddressRules::default(),
        other => other?,
    };
    rules.rate_limit = match stored_rate_limit(&*connection).await {
        Err(error) if undefined_table(&error) => None,
        other => other?,
    };
    Ok(rules)
}

/// The whole configuration to render the proxy's with before siphon-pbx has started: [`rules_for_rendering`],
/// and the wildcard certificate opened under `key`, or none on a database whose migrations have not made its
/// table yet. A wildcard that is stored and cannot be opened is an error, because a proxy started without it
/// would serve no name under its base.
pub async fn configuration_for_rendering(
    database: &Database,
    key: Option<&MasterKey>,
) -> Result<ProxyConfiguration> {
    let rules = rules_for_rendering(database).await?;
    let connection = database.get().await?;
    Ok(ProxyConfiguration {
        rules,
        wildcard: wildcard_certificate::stored_for_rendering(&*connection, key).await?,
    })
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
    transaction
        .execute("DELETE FROM proxy_rate_limit", &[])
        .await?;
    if let Some(limit) = rules.rate_limit {
        transaction
            .execute(
                "INSERT INTO proxy_rate_limit (events, window_seconds) VALUES ($1, $2)",
                &[
                    &i32::try_from(limit.events)
                        .map_err(|error| Error::Invalid(error.to_string()))?,
                    &i32::try_from(limit.window_seconds)
                        .map_err(|error| Error::Invalid(error.to_string()))?,
                ],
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
    lock(&transaction).await?;
    let before = stored_configuration(&transaction, proxy.master_key()).await?;
    replace(&transaction, by, &rules, action).await?;
    // The wildcard certificate goes with every render: a load replaces the whole configuration.
    let after = ProxyConfiguration {
        rules,
        wildcard: before.wildcard.clone(),
    };
    load_then_commit(transaction, proxy, &before, &after).await?;
    Ok(after.rules)
}

/// Remove every rule, the rate limit with them, from the database alone, recorded against `by`: how many list
/// entries there were, and whether there was a rate limit. For
/// `siphon-pbx proxy reset`, which loads the proxy itself afterwards, and which must clear the rules even
/// when the proxy is not running.
pub async fn remove_all(database: &Database, by: Actor<'_>) -> Result<Removed> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    lock(&transaction).await?;
    let entries = transaction
        .execute("DELETE FROM proxy_address_rules", &[])
        .await?;
    let rate_limit = transaction
        .execute("DELETE FROM proxy_rate_limit", &[])
        .await?
        > 0;
    audit::record(
        &transaction,
        None,
        by,
        "proxy-address-rules.reset",
        &format!(
            "{entries} entries; {}",
            if rate_limit {
                "a rate limit"
            } else {
                "no rate limit"
            }
        ),
    )
    .await?;
    transaction.commit().await?;
    Ok(Removed {
        entries,
        rate_limit,
    })
}

/// What [`remove_all`] removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Removed {
    /// How many list entries.
    pub entries: u64,
    /// Whether a rate limit was set.
    pub rate_limit: bool,
}

/// Load the render of the stored configuration, the address rules and the wildcard certificate, into the
/// proxy and write it as the file it restarts on: what to do after the proxy restarted from a file that went
/// missing, or to check it is running what is stored.
pub async fn reapply(database: &Database, proxy: &Proxy) -> Result<Written> {
    let configuration = configuration(database, proxy.master_key()).await?;
    Ok(proxy.apply(&configuration).await?)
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
    let rate_limit = rules.rate_limit.map_or_else(
        || "-".to_owned(),
        |limit| format!("{} per {}s", limit.events, limit.window_seconds),
    );
    format!(
        "allow {}; deny {}; console allow {}; rate limit {rate_limit}",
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
            rate_limit: None,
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
            "allow 192.0.2.0/24; deny -; console allow 192.0.2.10/32; rate limit -"
        );
        let limited = limit(300, 60).parse().expect("rules");
        assert_eq!(
            summary(&limited),
            "allow -; deny -; console allow -; rate limit 300 per 60s"
        );
    }

    fn limit(events: u32, window_seconds: u32) -> WrittenRules {
        WrittenRules {
            rate_limit: Some(RateLimit {
                events,
                window_seconds,
            }),
            ..WrittenRules::default()
        }
    }

    #[test]
    fn a_rate_limit_too_low_for_the_console_is_refused_and_the_floor_itself_is_taken() {
        for (events, window_seconds) in [
            // Fewer requests than a few loads of the console.
            (MIN_EVENTS - 1, 1),
            (1, 60),
            // Enough in the window, but the window so long a console left open would be starved.
            (MIN_EVENTS, 61),
            (1000, 3600),
        ] {
            let refused = limit(events, window_seconds).parse();
            assert!(
                matches!(&refused, Err(Error::Invalid(message)) if message.contains("at least")),
                "{events} per {window_seconds}s: {refused:?}"
            );
        }
        // The positive control: the floor itself, and the floor's rate over the longest window, are taken.
        for (events, window_seconds) in [(MIN_EVENTS, 60), (MIN_EVENTS, 1), (6000, 3600)] {
            let taken = limit(events, window_seconds).parse().expect("taken");
            assert_eq!(
                taken.rate_limit,
                Some(RateLimit {
                    events,
                    window_seconds
                })
            );
            assert!(!taken.is_empty() && !taken.refuses_addresses());
        }
    }

    #[test]
    fn a_rate_limit_outside_its_bounds_is_refused() {
        for (events, window_seconds) in [(1000, 0), (100_000, 3601), (MAX_EVENTS + 1, 60)] {
            assert!(
                matches!(
                    limit(events, window_seconds).parse(),
                    Err(Error::Invalid(_))
                ),
                "{events} per {window_seconds}s"
            );
        }
        assert!(limit(MAX_EVENTS, MAX_WINDOW_SECONDS).parse().is_ok());
    }

    #[test]
    fn a_rate_limit_refuses_no_address_outright() {
        let rules = limit(MIN_EVENTS, 60).parse().expect("rules");
        for at_console in [false, true] {
            assert_eq!(
                decide(&rules, address("203.0.113.9"), at_console),
                Decision::Allowed
            );
        }
    }
}
