//! The addresses a trunk whose host is a DNS name is reached at, learned out of the call path.
//!
//! A trunk is recognised as a configured peer by the address its SIP is already sent to or by a source
//! network an operator declared for it ([`crate::trunks::peer_at`]). A host that is a name names
//! neither, so a carrier configured that way used to be recognised as nothing at all — and since a call
//! from a source nothing recognises is now abandoned without a response, a number such a carrier offers
//! that no flow claims got silence where it needed a `404`.
//!
//! **Why resolving is right here, when it is refused for the rendered configuration.**
//! [`crate::trunks::peer_networks`] deliberately resolves nothing: what it feeds is siphon-sip's
//! `trusted_cidrs`, bytes written into a file that outlives the lookup, so an address that was a
//! carrier's when the file was written would stay exempt from the abuse controls after it was reassigned
//! to somebody else. **This decision is not written anywhere.** It is made in this process, at the moment
//! a call arrives, from an answer that is refreshed and that expires: a cached answer that is refreshed
//! is honest, a resolved address frozen into a rendered config is not. That asymmetry is the whole
//! argument for doing it on one side and not the other, and it is why the `trusted_cidrs` gap is left
//! alone here.
//!
//! **Nothing resolves in a call's path.** The calls that reach this decision *are* the sweep — hundreds
//! of unroutable INVITEs in twenty minutes from one source is what was measured — so a lookup per
//! unroutable call would be a denial of service we inflict on ourselves and an amplifier a stranger
//! triggers at will. Every lookup happens on [`keep_resolved`]'s schedule or when an operator changes a
//! trunk; a call only reads the answer already in memory.
//!
//! **It fails open, and that is the property to keep.** When a name's addresses are not currently known —
//! no sweep has finished yet, the last one could not resolve every host, or what it says is too old — no
//! source can be ruled a stranger, so nothing is dropped and an unroutable call gets its `404` as before.
//! The asymmetry is what makes that the only sound default: wrongly refusing a scanner costs one
//! response, while wrongly silencing a carrier costs inbound calling, because a carrier that gets silence
//! retries and then marks us down.
//!
//! **What a host is resolved to follows how siphon-sip dials it (RFC 3263).** A trunk with a port is
//! reached at the A and AAAA records of its host, and those are all this looks up for it. A trunk with no
//! port is found by SRV first, by its transport (`_sip._udp`, `_sip._tcp`, `_sips._tcp`): every target a
//! record names has its A and AAAA records looked up, and the host's own go in with them. Every address
//! found counts as that trunk's, because a carrier published through SRV sends from its targets and not from
//! the name an operator typed. A host is *unresolved* only when SRV and the address records both come back
//! empty or failed, so an SRV-only carrier no longer switches the stranger-drop off for the whole box.
//! The SRV query goes through one resolver built once from the machine's own configuration; the address
//! lookups stay with the system (`/etc/hosts` and all), as they were. A machine whose resolver
//! configuration cannot be read logs an error and asks no SRV question: a portless host is then looked up
//! by its address records alone, and fails open when it has none.
//!
//! What this still does not cover is a carrier whose inbound SIP leaves an address no record names (a pool
//! that sends from somewhere it does not publish); that carrier needs its source networks declared, and
//! failing open is what it gets until they are.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::fmt;
use std::future::Future;
use std::net::IpAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use hickory_resolver::TokioResolver;
use jiff::{SignedDuration, Timestamp};
use tokio::sync::Notify;

use crate::db::Database;
use crate::error::Result;
use crate::trunks::Transport;
use crate::{TenantId, TrunkId, trunks};

/// How often every DNS-named trunk host is resolved again.
///
/// Five minutes. A carrier's A record commonly carries a TTL of a minute to five, so this bounds how
/// long a carrier that moved goes unrecognised at about one record's lifetime; it costs twelve lookups an
/// hour per host, which is nothing; and it is the interval the deployment's other poller already runs on,
/// so the box keeps one rhythm. An operator's own change does not wait for it — see [`TrunkHosts::resolve_soon`].
pub const RESOLVE_EVERY: Duration = Duration::from_secs(300);

/// How old the last complete sweep may be and still license a drop: three times [`RESOLVE_EVERY`].
///
/// **Which direction staleness matters in.** A stale answer can only be read one way here: it is never
/// used to drop a call it did not name, only to refuse one. What expires is the *completeness* claim —
/// "every name is known, so an address in none of them belongs to nobody" — because that is the claim a
/// drop rests on. Three intervals rather than one so a single failed or slow sweep does not switch the
/// drop off and hand an enumeration sweep its answer back; past that, a resolver we have not heard from
/// in a quarter of an hour means we no longer know who our carriers are, and then everybody gets an
/// answer.
pub const STALE_AFTER: SignedDuration = SignedDuration::from_secs(900);

/// How long one host's lookup may take before it counts as unresolved. A resolver that hangs must not
/// hold the sweep past its own interval.
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(5);

/// The port the lookup names. A port plays no part in resolving a name to its A and AAAA records; it is
/// here only because a socket address needs one.
const LOOKUP_PORT: u16 = trunks::DEFAULT_PORT;

/// What one sweep learned.
#[derive(Debug, Clone)]
pub struct Resolved {
    /// When the sweep started. Dated at its start rather than its end, so a slow sweep expires sooner
    /// rather than later.
    at: Timestamp,
    /// Every trunk each address belongs to, in the order trunks are listed: two organisations that buy
    /// from one carrier are both at its address, and neither may stand for the other. Ordered so the same
    /// answer is always the same value, which is what lets a sweep that changed nothing say so.
    addresses: BTreeMap<IpAddr, Vec<(TenantId, TrunkId)>>,
    /// How many DNS-named hosts the sweep could not resolve. Any at all and no source can be ruled out,
    /// because one of them could be at it.
    unresolved: usize,
}

impl Resolved {
    /// A sweep's outcome, as [`resolve`] builds it and as a test states one directly — the decision this
    /// feeds is worth testing without a resolver or a database in the way.
    pub fn new(
        at: Timestamp,
        addresses: impl IntoIterator<Item = (IpAddr, TenantId, TrunkId)>,
        unresolved: usize,
    ) -> Self {
        let mut by_address: BTreeMap<IpAddr, Vec<(TenantId, TrunkId)>> = BTreeMap::new();
        for (address, tenant, trunk) in addresses {
            add_trunk(&mut by_address, address, &tenant, &trunk);
        }
        Self {
            at,
            addresses: by_address,
            unresolved,
        }
    }

    /// Whether this says the same as `other` about who is where, its age aside.
    fn same_as(&self, other: &Self) -> bool {
        self.unresolved == other.unresolved && self.addresses == other.addresses
    }
}

/// Put a trunk at an address, once.
fn add_trunk(
    addresses: &mut BTreeMap<IpAddr, Vec<(TenantId, TrunkId)>>,
    address: IpAddr,
    tenant: &TenantId,
    trunk: &TrunkId,
) {
    let at = addresses.entry(address).or_default();
    if !at
        .iter()
        .any(|(held_tenant, held_trunk)| held_tenant == tenant && held_trunk == trunk)
    {
        at.push((tenant.clone(), trunk.clone()));
    }
}

/// What the resolved hosts can say about a source address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostPeer {
    /// A trunk whose host (or proxy) is a name that resolves to this address: the first of them, which is
    /// enough to tell a configured peer from a stranger. Who the call belongs to is
    /// [`TrunkHosts::trunks_at`]'s question, which answers with all of them.
    Trunk { tenant: TenantId, trunk: TrunkId },
    /// Every DNS-named host is currently known and this address is in none of them.
    NoTrunk,
    /// Nothing can be concluded, so the caller must fail open.
    Unsettled(Unsettled),
}

/// Why the DNS-named trunk hosts cannot rule a source out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsettled {
    /// No sweep has finished yet: the window right after this process started, and what a poisoned lock
    /// reads as.
    NotResolvedYet,
    /// The last sweep left this many hosts unresolved, so one of them could be at the address.
    HostsUnresolved(usize),
    /// The last sweep is further from now than [`STALE_AFTER`], so what it says is no longer current.
    /// A clock that stepped backwards reads as this too: a sweep dated in the future is not evidence.
    Stale,
}

impl fmt::Display for Unsettled {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotResolvedYet => write!(formatter, "the trunk hosts have not been resolved yet"),
            Self::HostsUnresolved(hosts) => {
                write!(formatter, "{hosts} trunk hosts could not be resolved")
            }
            Self::Stale => write!(
                formatter,
                "the trunk hosts were last resolved too long ago to go by"
            ),
        }
    }
}

/// The addresses every DNS-named trunk host was last at, shared between the sweep that learns them and
/// the calls that read them.
#[derive(Debug, Default)]
pub struct TrunkHosts {
    /// `None` until the first sweep finishes. A read is a few lines long and never awaits, so a
    /// `std` lock is what this wants.
    resolved: RwLock<Option<Resolved>>,
    /// Raised when a trunk changed, so the sweep runs without waiting out its interval.
    wanted: Notify,
}

impl TrunkHosts {
    /// The trunk whose named host is at `address`, or why nothing can be said about it.
    ///
    /// In memory and never awaits: this is read on a call's path, which is exactly why nothing resolves
    /// here.
    pub fn peer_at(&self, address: IpAddr, now: Timestamp) -> HostPeer {
        let Ok(resolved) = self.resolved.read() else {
            // A poisoned lock means a panic while the snapshot was held, and it is only ever held over a
            // few lines that cannot panic. Nothing is known, which is the answer that fails open.
            return HostPeer::Unsettled(Unsettled::NotResolvedYet);
        };
        let Some(resolved) = resolved.as_ref() else {
            return HostPeer::Unsettled(Unsettled::NotResolvedYet);
        };
        if let Some((tenant, trunk)) = resolved.addresses.get(&address).and_then(|at| at.first()) {
            // Read however old it is. A positive answer can only make a call more likely to be answered,
            // which is the direction that costs nothing to get wrong.
            return HostPeer::Trunk {
                tenant: tenant.clone(),
                trunk: trunk.clone(),
            };
        }
        if resolved.unresolved > 0 {
            return HostPeer::Unsettled(Unsettled::HostsUnresolved(resolved.unresolved));
        }
        // The age has to be inside the bound in both directions: a clock that stepped backwards would
        // otherwise make an old sweep look like it happened moments ago.
        if !(SignedDuration::ZERO..=STALE_AFTER).contains(&now.duration_since(resolved.at)) {
            return HostPeer::Unsettled(Unsettled::Stale);
        }
        HostPeer::NoTrunk
    }

    /// Every trunk whose named host (or proxy) resolved to `address`, of every organisation, in the order
    /// trunks are listed. Read however old the sweep is, as [`TrunkHosts::peer_at`]'s positive answer is.
    /// Empty when nothing is known, which says nothing about whether anyone else could be there: that is
    /// [`TrunkHosts::peer_at`]'s `Unsettled`.
    pub fn trunks_at(&self, address: IpAddr) -> Vec<(TenantId, TrunkId)> {
        let Ok(resolved) = self.resolved.read() else {
            return Vec::new();
        };
        resolved
            .as_ref()
            .and_then(|resolved| resolved.addresses.get(&address).cloned())
            .unwrap_or_default()
    }

    /// Take a sweep's answer as the current one. `true` when it says something different from the last.
    pub fn install(&self, resolved: Resolved) -> bool {
        let Ok(mut held) = self.resolved.write() else {
            return false;
        };
        let changed = held.as_ref().is_none_or(|last| !last.same_as(&resolved));
        *held = Some(resolved);
        changed
    }

    /// Resolve again now rather than at the end of the interval, because a trunk was created, changed or
    /// deleted. A new DNS-named trunk is unrecognised until its addresses are known, and the remedy an
    /// operator reaches for first is editing the trunk, so waiting five minutes to act on it is the one
    /// delay they would notice.
    pub fn resolve_soon(&self) {
        // A nudge with nobody waiting is kept, so one raised while a sweep is running is not lost.
        self.wanted.notify_one();
    }

    /// Wait out the interval, or until a trunk changed.
    async fn wait_to_resolve_again(&self, interval: Duration) {
        let _ = tokio::time::timeout(interval, self.wanted.notified()).await;
    }
}

/// What a sweep asks DNS. A seam: the system answers it in service, and a test supplies the answers.
pub trait Dns {
    /// The targets the SRV records of `name` (a full query name such as `_sip._udp.carrier.test`) name.
    fn srv_targets(&self, name: &str) -> impl Future<Output = std::io::Result<Vec<String>>> + Send;

    /// Every address a name is at, A and AAAA alike.
    fn addresses(&self, host: &str) -> impl Future<Output = std::io::Result<Vec<IpAddr>>> + Send;
}

/// DNS as the machine has it: SRV through one resolver read from the system configuration, addresses
/// through the system's own lookup.
pub struct SystemDns {
    /// `None` when the machine's resolver configuration could not be read, which leaves SRV unasked.
    srv: Option<TokioResolver>,
}

impl SystemDns {
    /// Build the resolver once; every sweep reuses it.
    pub fn new() -> Self {
        let srv = match TokioResolver::builder_tokio().and_then(|builder| builder.build()) {
            Ok(resolver) => Some(resolver),
            Err(error) => {
                tracing::error!(
                    %error,
                    "the system resolver configuration could not be read, so SRV records are not looked up and a trunk with no port is resolved by its address records alone"
                );
                None
            }
        };
        Self { srv }
    }
}

impl Default for SystemDns {
    fn default() -> Self {
        Self::new()
    }
}

impl Dns for SystemDns {
    async fn srv_targets(&self, name: &str) -> std::io::Result<Vec<String>> {
        let Some(resolver) = &self.srv else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "no resolver could be built from the system configuration",
            ));
        };
        // A full name, so the machine's search domains are not tried after it.
        let lookup = resolver
            .srv_lookup(format!("{name}."))
            .await
            .map_err(std::io::Error::other)?;
        Ok(lookup
            .answers()
            .iter()
            .filter_map(|record| match &record.data {
                hickory_resolver::proto::rr::RData::SRV(srv) => Some(srv.target.to_utf8()),
                _ => None,
            })
            .collect())
    }

    async fn addresses(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        let found = tokio::net::lookup_host((host, LOOKUP_PORT)).await?;
        Ok(found.map(|socket| socket.ip()).collect())
    }
}

/// One trunk, as far as a sweep cares.
#[derive(Debug, Clone)]
struct NamedHost {
    tenant: TenantId,
    trunk: TrunkId,
    /// `<organisation name>/<trunk name>`, for the warning an unresolved host earns.
    label: String,
    host: String,
    port: Option<u16>,
    transport: Transport,
    /// The host of the trunk's outbound proxy, when it has one: every request of the trunk goes there, so
    /// the carrier's requests come from there, and that is the name looked up instead of `host`.
    proxy: Option<String>,
}

/// Resolve every trunk host that is a name and say what came back.
///
/// Sequentially, with a timeout each: there are a handful of trunks on a system, and a sweep that took
/// every timeout would still finish inside [`RESOLVE_EVERY`]. Nothing here is on a call's path.
pub async fn resolve(database: &Database, dns: &impl Dns, now: Timestamp) -> Result<Resolved> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT trunks.tenant_id::text, trunks.id::text, trunks.host, trunks.port, trunks.transport,
                    tenants.name, trunks.name, trunks.proxy
             FROM trunks JOIN tenants ON tenants.id = trunks.tenant_id
             ORDER BY trunks.tenant_id, trunks.name",
            &[],
        )
        .await?;
    let mut hosts = Vec::with_capacity(rows.len());
    for row in &rows {
        let port: Option<i32> = row.get(3);
        hosts.push(NamedHost {
            tenant: TenantId::new(row.get::<_, &str>(0)),
            trunk: TrunkId::new(row.get::<_, &str>(1)),
            label: format!("{}/{}", row.get::<_, &str>(5), row.get::<_, &str>(6)),
            host: row.get::<_, &str>(2).to_owned(),
            port: port.and_then(|port| u16::try_from(port).ok()),
            transport: Transport::from_stored(row.get(4))?,
            proxy: row
                .get::<_, Option<&str>>(7)
                .and_then(crate::outbound_proxy::host),
        });
    }
    Ok(sweep(dns, &hosts, now).await)
}

/// How the warning names an unresolved host's trunk: `<organisation name>/<trunk name> (<host>)`, or
/// `(proxy <host>)` for a trunk known by its proxy.
fn describe_unresolved(named_host: &NamedHost) -> String {
    match &named_host.proxy {
        Some(proxy) => format!("{} (proxy {proxy})", named_host.label),
        None => format!("{} ({})", named_host.label, named_host.host),
    }
}

/// Look up each host that is a name.
///
/// **A trunk with an outbound proxy is known by its proxy, and by its host when that resolves.** Every
/// request of such a trunk is sent to the proxy, so the proxy is where the carrier's requests come from, and
/// only the proxy failing to resolve leaves the trunk unresolved. Its host is the registrar and
/// address-of-record domain, which commonly has no DNS record at all (that is what a proxy is for), so its
/// failing says nothing; but a carrier that sends calls in from a separate SBC can send them from the host's
/// address, so when the host does resolve its addresses are the trunk's too. The proxy is resolved by A/AAAA
/// only, as siphon-sip reaches it; a proxy that is an address is that address with no lookup.
async fn sweep(dns: &impl Dns, hosts: &[NamedHost], now: Timestamp) -> Resolved {
    let mut addresses: BTreeMap<IpAddr, Vec<(TenantId, TrunkId)>> = BTreeMap::new();
    let mut unresolved: Vec<String> = Vec::new();
    let mut unresolved_trunks: Vec<String> = Vec::new();
    let mut named = 0_usize;
    for named_host in hosts {
        if named_host.proxy.is_some() && trunks::host_address(&named_host.host).is_none() {
            match lookup(dns, named_host).await {
                Ok(found) => {
                    for address in found {
                        add_trunk(
                            &mut addresses,
                            address,
                            &named_host.tenant,
                            &named_host.trunk,
                        );
                    }
                }
                Err(error) => tracing::debug!(
                    host = named_host.host,
                    %error,
                    "a proxied trunk's own host would not resolve; it is known by its proxy"
                ),
            }
        }
        let host = named_host
            .proxy
            .as_deref()
            .unwrap_or(named_host.host.as_str());
        if let Some(address) = trunks::host_address(host) {
            // A host stored as an address is matched by the database; a proxy is not stored as a host, so
            // its address is put here.
            if named_host.proxy.is_some() {
                add_trunk(
                    &mut addresses,
                    address,
                    &named_host.tenant,
                    &named_host.trunk,
                );
            }
            continue;
        }
        named += 1;
        let found = match &named_host.proxy {
            Some(proxy) => lookup_addresses(dns, proxy).await,
            None => lookup(dns, named_host).await,
        };
        match found {
            Ok(found) => {
                for address in found {
                    add_trunk(
                        &mut addresses,
                        address,
                        &named_host.tenant,
                        &named_host.trunk,
                    );
                }
            }
            Err(error) => {
                tracing::debug!(host, %error, "a trunk host would not resolve");
                unresolved.push(host.to_owned());
                unresolved_trunks.push(describe_unresolved(named_host));
            }
        }
    }
    if !unresolved.is_empty() {
        tracing::warn!(
            hosts = named,
            unresolved = unresolved.len(),
            names = %unresolved.join(", "),
            trunks = %unresolved_trunks.join(", "),
            "a trunk host named by DNS could not be resolved, so no call can be told to come from a source with no relationship to any organisation; until it resolves, a call nothing can route is refused rather than dropped"
        );
    }
    Resolved {
        at: now,
        addresses,
        unresolved: unresolved.len(),
    }
}

/// The SRV query name for a host reached over a transport (RFC 3263 section 4.1): `sips` over TLS.
fn srv_name(transport: Transport, host: &str) -> String {
    let service = match transport {
        Transport::Udp => "_sip._udp",
        Transport::Tcp => "_sip._tcp",
        Transport::Tls => "_sips._tcp",
    };
    format!("{service}.{}", host.trim_end_matches('.'))
}

/// Every address a name is at by its A and AAAA records alone, with [`LOOKUP_TIMEOUT`]: how a proxy is
/// resolved, since siphon-sip never asks SRV for one.
async fn lookup_addresses(dns: &impl Dns, host: &str) -> std::io::Result<Vec<IpAddr>> {
    let found = tokio::time::timeout(LOOKUP_TIMEOUT, dns.addresses(host))
        .await
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("no answer in {LOOKUP_TIMEOUT:?}"),
            )
        })??;
    if found.is_empty() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the name has no addresses",
        ));
    }
    Ok(found)
}

/// Every address a trunk's host is at: its own A and AAAA records, and with no port written down also the
/// addresses of every SRV target. Empty is treated as a failure to resolve rather than as "this name is at
/// no address", and the whole lookup, targets included, has [`LOOKUP_TIMEOUT`].
async fn lookup(dns: &impl Dns, named_host: &NamedHost) -> std::io::Result<Vec<IpAddr>> {
    let timed_out = || {
        std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            format!("no answer in {LOOKUP_TIMEOUT:?}"),
        )
    };
    let found = tokio::time::timeout(LOOKUP_TIMEOUT, async {
        let mut found: BTreeSet<IpAddr> = BTreeSet::new();
        let mut last_error = None;
        if named_host.port.is_none() {
            let query = srv_name(named_host.transport, &named_host.host);
            match dns.srv_targets(&query).await {
                Ok(targets) => {
                    for target in targets {
                        let target = target.trim_end_matches('.');
                        match dns.addresses(target).await {
                            Ok(addresses) => found.extend(addresses),
                            Err(error) => last_error = Some(error),
                        }
                    }
                }
                Err(error) => {
                    tracing::debug!(query, %error, "a trunk host has no SRV records");
                    last_error = Some(error);
                }
            }
        }
        match dns.addresses(&named_host.host).await {
            Ok(addresses) => found.extend(addresses),
            Err(error) => last_error = Some(error),
        }
        (found, last_error)
    })
    .await
    .map_err(|_| timed_out())?;
    match found {
        (found, _) if !found.is_empty() => Ok(found.into_iter().collect()),
        (_, Some(error)) => Err(error),
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            "the name has no addresses",
        )),
    }
}

/// Keep the addresses current: resolve at once, then every [`RESOLVE_EVERY`] or as soon as a trunk
/// changes. Runs for as long as the process does.
///
/// A sweep that fails leaves the last answer in place rather than clearing it: clearing would fail open
/// on the first hiccup, while leaving it ages into [`Unsettled::Stale`] on its own if the failures go on.
pub async fn keep_resolved(database: Database, hosts: Arc<TrunkHosts>) {
    let dns = SystemDns::new();
    loop {
        match resolve(&database, &dns, Timestamp::now()).await {
            Ok(resolved) => {
                let addresses = resolved.addresses.len();
                let unresolved = resolved.unresolved;
                // Only when it says something new, so this is one line at startup and one per change
                // rather than one every interval for the life of the process.
                if hosts.install(resolved) {
                    tracing::info!(
                        addresses,
                        unresolved,
                        "resolved the addresses of the trunks named by DNS"
                    );
                }
            }
            // Not fatal and not fail-closed: the calls that read this get their final response while it
            // lasts, which is the safe side of the decision.
            Err(error) => tracing::warn!(
                %error,
                "the trunks named by DNS could not be read, so their addresses were not resolved"
            ),
        }
        hosts.wait_to_resolve_again(RESOLVE_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(1_800_000_000 + seconds).expect("timestamp")
    }

    fn address(text: &str) -> IpAddr {
        text.parse().expect("a test address")
    }

    fn carrier() -> (TenantId, TrunkId) {
        (
            TenantId::new("11111111-1111-4111-8111-111111111111"),
            TrunkId::new("22222222-2222-4222-8222-222222222222"),
        )
    }

    /// A sweep that resolved every host, with the carrier at `192.0.2.50`.
    fn complete(at: Timestamp) -> Resolved {
        let (tenant, trunk) = carrier();
        Resolved::new(at, [(address("192.0.2.50"), tenant, trunk)], 0)
    }

    #[test]
    fn a_source_a_named_host_resolves_to_is_the_trunk_configured_there() {
        let hosts = TrunkHosts::default();
        hosts.install(complete(at(0)));
        let (tenant, trunk) = carrier();
        assert_eq!(
            hosts.peer_at(address("192.0.2.50"), at(1)),
            HostPeer::Trunk { tenant, trunk }
        );
    }

    #[test]
    fn a_stranger_is_ruled_out_once_every_named_host_is_known() {
        // The positive control for every fail-open case below: with the hosts known, an address none of
        // them is at IS settled as nobody's, which is what licenses the drop. Without this beside them,
        // those cases pass just as well with the whole feature removed.
        let hosts = TrunkHosts::default();
        hosts.install(complete(at(0)));
        assert_eq!(
            hosts.peer_at(address("203.0.113.9"), at(1)),
            HostPeer::NoTrunk
        );
    }

    #[test]
    fn nothing_is_settled_before_the_first_sweep_has_finished() {
        // The window right after startup. Wrongly refusing a scanner costs one response; wrongly
        // silencing a carrier costs inbound calling.
        let hosts = TrunkHosts::default();
        assert_eq!(
            hosts.peer_at(address("203.0.113.9"), at(0)),
            HostPeer::Unsettled(Unsettled::NotResolvedYet)
        );
    }

    #[test]
    fn a_host_left_unresolved_rules_nobody_out() {
        let hosts = TrunkHosts::default();
        let (tenant, trunk) = carrier();
        hosts.install(Resolved::new(
            at(0),
            [(address("192.0.2.50"), tenant, trunk)],
            1,
        ));
        assert_eq!(
            hosts.peer_at(address("203.0.113.9"), at(1)),
            HostPeer::Unsettled(Unsettled::HostsUnresolved(1))
        );
        // What did resolve is still read, so a carrier that is known stays known.
        assert!(matches!(
            hosts.peer_at(address("192.0.2.50"), at(1)),
            HostPeer::Trunk { .. }
        ));
    }

    #[test]
    fn a_sweep_older_than_the_bound_rules_nobody_out_but_still_names_who_it_knew() {
        let hosts = TrunkHosts::default();
        hosts.install(complete(at(0)));
        let inside = at(STALE_AFTER.as_secs());
        assert_eq!(
            hosts.peer_at(address("203.0.113.9"), inside),
            HostPeer::NoTrunk
        );
        let past = at(STALE_AFTER.as_secs() + 1);
        assert_eq!(
            hosts.peer_at(address("203.0.113.9"), past),
            HostPeer::Unsettled(Unsettled::Stale)
        );
        // A stale answer is still read the one way it cannot do harm.
        assert!(matches!(
            hosts.peer_at(address("192.0.2.50"), past),
            HostPeer::Trunk { .. }
        ));
    }

    #[test]
    fn a_sweep_dated_in_the_future_is_not_evidence_either() {
        // A clock stepped backwards. Taking it as fresh would be the one way a stale completeness claim
        // could silence a carrier for as long as the step lasted.
        let hosts = TrunkHosts::default();
        hosts.install(complete(at(0)));
        assert_eq!(
            hosts.peer_at(address("203.0.113.9"), at(-1)),
            HostPeer::Unsettled(Unsettled::Stale)
        );
    }

    #[test]
    fn a_system_with_no_named_hosts_at_all_rules_a_stranger_out() {
        // The common deployment: every trunk configured by address. Nothing to resolve means a complete
        // sweep with nothing in it, so the drop works exactly as it did before any of this.
        let hosts = TrunkHosts::default();
        hosts.install(Resolved::new(at(0), [], 0));
        assert_eq!(
            hosts.peer_at(address("203.0.113.9"), at(1)),
            HostPeer::NoTrunk
        );
    }

    #[test]
    fn a_sweep_that_changed_nothing_says_so_and_one_that_did_says_that() {
        let hosts = TrunkHosts::default();
        assert!(
            hosts.install(complete(at(0))),
            "the first answer is a change"
        );
        assert!(
            !hosts.install(complete(at(60))),
            "the same addresses are not a change"
        );
        let (tenant, trunk) = carrier();
        assert!(
            hosts.install(Resolved::new(
                at(120),
                [(address("192.0.2.51"), tenant.clone(), trunk.clone())],
                0
            )),
            "a different address is a change"
        );
        assert!(
            hosts.install(Resolved::new(
                at(180),
                [(address("192.0.2.51"), tenant, trunk)],
                1
            )),
            "a host that stopped resolving is a change"
        );
    }

    #[tokio::test]
    async fn a_nudge_raised_before_the_wait_is_kept() {
        // A trunk changed while a sweep was running: the nudge must not be swallowed, or the change
        // waits out the whole interval.
        let hosts = TrunkHosts::default();
        hosts.resolve_soon();
        tokio::time::timeout(
            Duration::from_secs(5),
            hosts.wait_to_resolve_again(RESOLVE_EVERY),
        )
        .await
        .expect("the nudge was swallowed");
    }

    #[tokio::test]
    async fn a_name_that_resolves_to_nothing_is_a_failure_to_resolve_rather_than_no_addresses() {
        let host = NamedHost {
            tenant: carrier().0,
            trunk: carrier().1,
            label: "Office/Carrier".to_owned(),
            host: "a-trunk-nobody-configured.invalid".to_owned(),
            port: Some(5060),
            transport: Transport::Udp,
            proxy: None,
        };
        assert!(lookup(&SystemDns::new(), &host).await.is_err());
    }

    /// DNS with the answers a test wrote down, remembering what it was asked.
    #[derive(Default)]
    struct FakeDns {
        srv: BTreeMap<String, Vec<String>>,
        addresses: BTreeMap<String, Vec<IpAddr>>,
        asked_srv: std::sync::Mutex<Vec<String>>,
    }

    impl FakeDns {
        fn with_srv(mut self, name: &str, targets: &[&str]) -> Self {
            self.srv.insert(
                name.to_owned(),
                targets.iter().map(|target| format!("{target}.")).collect(),
            );
            self
        }

        fn with_addresses(mut self, host: &str, addresses: &[&str]) -> Self {
            self.addresses.insert(
                host.to_owned(),
                addresses.iter().map(|a| address(a)).collect(),
            );
            self
        }

        fn asked_srv(&self) -> Vec<String> {
            self.asked_srv.lock().expect("lock").clone()
        }
    }

    impl Dns for FakeDns {
        async fn srv_targets(&self, name: &str) -> std::io::Result<Vec<String>> {
            self.asked_srv.lock().expect("lock").push(name.to_owned());
            self.srv
                .get(name)
                .cloned()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        }

        async fn addresses(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
            self.addresses
                .get(host)
                .cloned()
                .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
        }
    }

    fn trunk_at(host: &str, port: Option<u16>, transport: Transport) -> NamedHost {
        let (tenant, trunk) = carrier();
        NamedHost {
            tenant,
            trunk,
            label: "Office/Carrier".to_owned(),
            host: host.to_owned(),
            port,
            transport,
            proxy: None,
        }
    }

    /// An SRV-only carrier: the name has no address record, two targets do.
    fn srv_only_carrier() -> FakeDns {
        FakeDns::default()
            .with_srv(
                "_sip._udp.carrier.test",
                &["sbc1.carrier.test", "sbc2.carrier.test"],
            )
            .with_addresses("sbc1.carrier.test", &["192.0.2.61"])
            .with_addresses("sbc2.carrier.test", &["198.51.100.62"])
    }

    #[test]
    fn an_unresolved_host_is_described_by_organisation_trunk_and_name() {
        let mut host = trunk_at("sip.unresolvable.invalid", None, Transport::Udp);
        host.label = "Example Office/Main carrier".to_owned();
        assert_eq!(
            describe_unresolved(&host),
            "Example Office/Main carrier (sip.unresolvable.invalid)"
        );
    }

    #[tokio::test]
    async fn a_trunk_with_no_port_is_recognised_by_the_addresses_of_its_srv_targets() {
        let dns = srv_only_carrier();
        let resolved = sweep(
            &dns,
            &[trunk_at("carrier.test", None, Transport::Udp)],
            at(0),
        )
        .await;
        let hosts = TrunkHosts::default();
        hosts.install(resolved);
        let (tenant, trunk) = carrier();
        for target in ["192.0.2.61", "198.51.100.62"] {
            assert_eq!(
                hosts.peer_at(address(target), at(1)),
                HostPeer::Trunk {
                    tenant: tenant.clone(),
                    trunk: trunk.clone()
                },
                "{target}"
            );
        }
        // Positive control for the two above: the sweep is complete, so a stranger is ruled out. The host
        // counts as resolved, which is what keeps the drop on for the box.
        assert_eq!(
            hosts.peer_at(address("203.0.113.9"), at(1)),
            HostPeer::NoTrunk
        );
        assert_eq!(dns.asked_srv(), ["_sip._udp.carrier.test"]);
    }

    #[tokio::test]
    async fn a_trunk_with_a_port_does_not_pick_up_the_srv_targets_of_the_same_records() {
        let dns = srv_only_carrier();
        let resolved = sweep(
            &dns,
            &[trunk_at("carrier.test", Some(5060), Transport::Udp)],
            at(0),
        )
        .await;
        // The name has no address record, so with SRV off it is unresolved ...
        assert_eq!(resolved.unresolved, 1);
        assert!(resolved.addresses.is_empty());
        // ... and no SRV question was asked at all.
        assert!(dns.asked_srv().is_empty());
        // Positive control: the same records, no port, are found.
        let control = sweep(
            &dns,
            &[trunk_at("carrier.test", None, Transport::Udp)],
            at(0),
        )
        .await;
        assert_eq!(control.unresolved, 0);
        assert_eq!(control.addresses.len(), 2);
    }

    #[tokio::test]
    async fn a_trunk_with_a_port_is_recognised_by_its_hosts_own_addresses_alone() {
        let dns = srv_only_carrier().with_addresses("carrier.test", &["192.0.2.50"]);
        let resolved = sweep(
            &dns,
            &[trunk_at("carrier.test", Some(5060), Transport::Udp)],
            at(0),
        )
        .await;
        assert_eq!(resolved.unresolved, 0);
        assert_eq!(
            resolved.addresses.keys().copied().collect::<Vec<_>>(),
            [address("192.0.2.50")]
        );
    }

    #[tokio::test]
    async fn a_trunk_with_no_port_counts_its_hosts_own_addresses_beside_its_targets() {
        let dns = srv_only_carrier().with_addresses("carrier.test", &["192.0.2.50"]);
        let resolved = sweep(
            &dns,
            &[trunk_at("carrier.test", None, Transport::Udp)],
            at(0),
        )
        .await;
        assert_eq!(resolved.unresolved, 0);
        assert_eq!(resolved.addresses.len(), 3);
    }

    #[tokio::test]
    async fn a_host_with_neither_srv_records_nor_addresses_is_unresolved() {
        let dns = FakeDns::default();
        let resolved = sweep(
            &dns,
            &[trunk_at("nothing.test", None, Transport::Udp)],
            at(0),
        )
        .await;
        assert_eq!(resolved.unresolved, 1);
        assert!(resolved.addresses.is_empty());
        // Positive control: the same host with an address is resolved.
        let dns = FakeDns::default().with_addresses("nothing.test", &["192.0.2.50"]);
        let resolved = sweep(
            &dns,
            &[trunk_at("nothing.test", None, Transport::Udp)],
            at(0),
        )
        .await;
        assert_eq!(resolved.unresolved, 0);
    }

    #[tokio::test]
    async fn srv_targets_that_have_no_addresses_leave_the_host_unresolved() {
        let dns = FakeDns::default().with_srv("_sip._udp.carrier.test", &["sbc1.carrier.test"]);
        let resolved = sweep(
            &dns,
            &[trunk_at("carrier.test", None, Transport::Udp)],
            at(0),
        )
        .await;
        assert_eq!(resolved.unresolved, 1);
    }

    #[test]
    fn the_transport_selects_the_srv_name() {
        assert_eq!(
            srv_name(Transport::Udp, "carrier.test"),
            "_sip._udp.carrier.test"
        );
        assert_eq!(
            srv_name(Transport::Tcp, "carrier.test"),
            "_sip._tcp.carrier.test"
        );
        assert_eq!(
            srv_name(Transport::Tls, "carrier.test."),
            "_sips._tcp.carrier.test"
        );
    }

    #[tokio::test]
    async fn only_the_records_of_the_trunks_transport_are_used() {
        // Records exist for udp alone.
        let dns = srv_only_carrier();
        let tcp = sweep(
            &dns,
            &[trunk_at("carrier.test", None, Transport::Tcp)],
            at(0),
        )
        .await;
        assert_eq!(tcp.unresolved, 1);
        assert_eq!(dns.asked_srv(), ["_sip._tcp.carrier.test"]);
        let tls = sweep(
            &dns,
            &[trunk_at("carrier.test", None, Transport::Tls)],
            at(0),
        )
        .await;
        assert_eq!(tls.unresolved, 1);
        // Positive control: udp finds them.
        let udp = sweep(
            &dns,
            &[trunk_at("carrier.test", None, Transport::Udp)],
            at(0),
        )
        .await;
        assert_eq!(udp.unresolved, 0);
        assert_eq!(udp.addresses.len(), 2);
    }

    #[tokio::test]
    async fn a_host_that_is_already_an_address_is_never_looked_up() {
        let dns = FakeDns::default();
        let resolved = sweep(&dns, &[trunk_at("192.0.2.7", None, Transport::Udp)], at(0)).await;
        assert_eq!(resolved.unresolved, 0);
        assert!(resolved.addresses.is_empty());
        assert!(dns.asked_srv().is_empty());
    }

    #[tokio::test]
    async fn a_resolver_that_cannot_be_built_still_resolves_a_portless_host_by_its_addresses() {
        /// SRV unavailable, as `SystemDns` is when the system configuration cannot be read.
        struct NoSrv;
        impl Dns for NoSrv {
            async fn srv_targets(&self, _: &str) -> std::io::Result<Vec<String>> {
                Err(std::io::ErrorKind::Unsupported.into())
            }
            async fn addresses(&self, _: &str) -> std::io::Result<Vec<IpAddr>> {
                Ok(vec![address("192.0.2.50")])
            }
        }
        let resolved = sweep(
            &NoSrv,
            &[trunk_at("carrier.test", None, Transport::Udp)],
            at(0),
        )
        .await;
        assert_eq!(resolved.unresolved, 0);
        assert_eq!(resolved.addresses.len(), 1);
    }

    fn proxied(host: &str, proxy: &str) -> NamedHost {
        NamedHost {
            proxy: Some(proxy.to_owned()),
            ..trunk_at(host, Some(5060), Transport::Udp)
        }
    }

    fn other_organisation() -> (TenantId, TrunkId) {
        (
            TenantId::new("33333333-3333-4333-8333-333333333333"),
            TrunkId::new("44444444-4444-4444-8444-444444444444"),
        )
    }

    #[tokio::test]
    async fn a_proxied_trunk_is_known_by_its_proxy_and_a_registrar_with_no_record_is_not_unresolved()
     {
        // The registrar domain has no record at all; the proxy has one.
        let dns = FakeDns::default().with_addresses("sbc.carrier.test", &["192.0.2.70"]);
        let resolved = sweep(
            &dns,
            &[proxied("registrar.carrier.test", "sbc.carrier.test")],
            at(0),
        )
        .await;
        assert_eq!(resolved.unresolved, 0);
        assert!(dns.asked_srv().is_empty(), "a proxy is never an SRV name");
        let hosts = TrunkHosts::default();
        hosts.install(resolved);
        let (tenant, trunk) = carrier();
        assert_eq!(
            hosts.peer_at(address("192.0.2.70"), at(1)),
            HostPeer::Trunk { tenant, trunk }
        );
        // Positive control: the same trunk without its proxy is unresolved, which is the warning this
        // replaces.
        let control = sweep(
            &dns,
            &[trunk_at(
                "registrar.carrier.test",
                Some(5060),
                Transport::Udp,
            )],
            at(0),
        )
        .await;
        assert_eq!(control.unresolved, 1);
    }

    #[tokio::test]
    async fn a_carrier_sending_calls_from_its_host_and_taking_them_at_its_proxy_is_known_at_both() {
        // Separate SBCs: calls out go to the proxy, calls in come from the host's address.
        let dns = FakeDns::default()
            .with_addresses("sbc-out.carrier.test", &["192.0.2.80"])
            .with_addresses("sbc-in.carrier.test", &["192.0.2.81"]);
        let resolved = sweep(
            &dns,
            &[proxied("sbc-in.carrier.test", "sbc-out.carrier.test")],
            at(0),
        )
        .await;
        assert_eq!(resolved.unresolved, 0);
        let hosts = TrunkHosts::default();
        hosts.install(resolved);
        let (tenant, trunk) = carrier();
        for source in ["192.0.2.80", "192.0.2.81"] {
            assert_eq!(
                hosts.peer_at(address(source), at(1)),
                HostPeer::Trunk {
                    tenant: tenant.clone(),
                    trunk: trunk.clone()
                },
                "{source}"
            );
        }
        // Positive control: an address neither name is at is no trunk's.
        assert_eq!(
            hosts.peer_at(address("192.0.2.82"), at(1)),
            HostPeer::NoTrunk
        );
    }

    #[tokio::test]
    async fn a_proxy_that_is_an_address_is_that_address_with_no_lookup() {
        let dns = FakeDns::default();
        let resolved = sweep(
            &dns,
            &[proxied("registrar.carrier.test", "192.0.2.71")],
            at(0),
        )
        .await;
        assert_eq!(resolved.unresolved, 0);
        assert_eq!(
            resolved.addresses.keys().copied().collect::<Vec<_>>(),
            [address("192.0.2.71")]
        );
    }

    #[tokio::test]
    async fn a_proxy_that_does_not_resolve_is_unresolved_and_named_as_the_proxy() {
        let dns = FakeDns::default().with_addresses("registrar.carrier.test", &["192.0.2.72"]);
        let host = proxied("registrar.carrier.test", "sbc.unresolvable.invalid");
        let resolved = sweep(&dns, std::slice::from_ref(&host), at(0)).await;
        // The registrar resolving does not stand in for the proxy: the proxy is where calls come from, so the
        // trunk is still unresolved, though the registrar's own address is the trunk's.
        assert_eq!(resolved.unresolved, 1);
        assert_eq!(
            resolved.addresses.keys().copied().collect::<Vec<_>>(),
            [address("192.0.2.72")]
        );
        assert_eq!(
            describe_unresolved(&host),
            "Office/Carrier (proxy sbc.unresolvable.invalid)"
        );
    }

    #[tokio::test]
    async fn two_organisations_whose_trunks_resolve_to_one_address_are_both_kept() {
        let dns = FakeDns::default().with_addresses("sbc.carrier.test", &["192.0.2.70"]);
        let (other_tenant, other_trunk) = other_organisation();
        let mut second = proxied("registrar.carrier.test", "sbc.carrier.test");
        second.tenant = other_tenant.clone();
        second.trunk = other_trunk.clone();
        let resolved = sweep(
            &dns,
            &[
                proxied("registrar.carrier.test", "sbc.carrier.test"),
                second,
            ],
            at(0),
        )
        .await;
        let hosts = TrunkHosts::default();
        hosts.install(resolved);
        let (tenant, trunk) = carrier();
        assert_eq!(
            hosts.trunks_at(address("192.0.2.70")),
            [(tenant.clone(), trunk.clone()), (other_tenant, other_trunk)]
        );
        // Positive control: one trunk at the address is one.
        let alone = sweep(
            &dns,
            &[proxied("registrar.carrier.test", "sbc.carrier.test")],
            at(0),
        )
        .await;
        let hosts = TrunkHosts::default();
        hosts.install(alone);
        assert_eq!(hosts.trunks_at(address("192.0.2.70")), [(tenant, trunk)]);
    }

    #[test]
    fn the_same_trunk_found_twice_at_one_address_is_kept_once() {
        let (tenant, trunk) = carrier();
        let resolved = Resolved::new(
            at(0),
            [
                (address("192.0.2.50"), tenant.clone(), trunk.clone()),
                (address("192.0.2.50"), tenant.clone(), trunk.clone()),
            ],
            0,
        );
        assert_eq!(
            resolved.addresses[&address("192.0.2.50")],
            [(tenant, trunk)]
        );
    }
}
