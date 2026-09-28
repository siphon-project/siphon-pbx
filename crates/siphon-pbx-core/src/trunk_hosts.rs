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
//! **A records and AAAA records, not SRV.** A host can legitimately have several addresses and all of
//! them count. What this does not cover is a carrier whose inbound SIP leaves an address its A record
//! does not name (a name that is an SRV alias, or a pool that sends from somewhere it does not publish);
//! that carrier still needs its source networks declared, and failing open is what it gets until they
//! are.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use jiff::{SignedDuration, Timestamp};
use tokio::sync::Notify;

use crate::db::Database;
use crate::error::Result;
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
    /// Which trunk each address belongs to. Ordered so the same answer is always the same value, which
    /// is what lets a sweep that changed nothing say so.
    addresses: BTreeMap<IpAddr, (TenantId, TrunkId)>,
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
        Self {
            at,
            addresses: addresses
                .into_iter()
                .map(|(address, tenant, trunk)| (address, (tenant, trunk)))
                .collect(),
            unresolved,
        }
    }

    /// Whether this says the same as `other` about who is where, its age aside.
    fn same_as(&self, other: &Self) -> bool {
        self.unresolved == other.unresolved && self.addresses == other.addresses
    }
}

/// What the resolved hosts can say about a source address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostPeer {
    /// A trunk whose host is a name that resolves to this address.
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
        if let Some((tenant, trunk)) = resolved.addresses.get(&address) {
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

/// Resolve every trunk host that is a name and say what came back.
///
/// Sequentially, with a timeout each: there are a handful of trunks on a system, and a sweep that took
/// every timeout would still finish inside [`RESOLVE_EVERY`]. Nothing here is on a call's path.
pub async fn resolve(database: &Database, now: Timestamp) -> Result<Resolved> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT tenant_id::text, id::text, host FROM trunks ORDER BY tenant_id, name",
            &[],
        )
        .await?;
    let mut addresses: BTreeMap<IpAddr, (TenantId, TrunkId)> = BTreeMap::new();
    let mut unresolved: Vec<String> = Vec::new();
    let mut named = 0_usize;
    for row in &rows {
        let host: &str = row.get(2);
        // A host that is already an address is matched from the database itself, so looking it up would
        // ask a resolver a question we can answer.
        if trunks::host_address(host).is_some() {
            continue;
        }
        named += 1;
        let tenant = TenantId::new(row.get::<_, &str>(0));
        let trunk = TrunkId::new(row.get::<_, &str>(1));
        match lookup(host).await {
            Ok(found) if found.is_empty() => unresolved.push(host.to_owned()),
            Ok(found) => {
                for address in found {
                    // The first trunk listed keeps an address two of them share: the answer is only ever
                    // read as "a configured peer", so which of the two it names decides nothing.
                    addresses
                        .entry(address)
                        .or_insert_with(|| (tenant.clone(), trunk.clone()));
                }
            }
            Err(error) => {
                tracing::debug!(host, %error, "a trunk host would not resolve");
                unresolved.push(host.to_owned());
            }
        }
    }
    if !unresolved.is_empty() {
        tracing::warn!(
            hosts = named,
            unresolved = unresolved.len(),
            names = %unresolved.join(", "),
            "a trunk host named by DNS could not be resolved, so no call can be told to come from a source with no relationship to any organisation; until it resolves, a call nothing can route is refused rather than dropped"
        );
    }
    Ok(Resolved {
        at: now,
        addresses,
        unresolved: unresolved.len(),
    })
}

/// Every address a name is at, A and AAAA alike. Empty is impossible from a resolver that answered, and
/// is treated as a failure to resolve rather than as "this name is at no address".
async fn lookup(host: &str) -> std::io::Result<Vec<IpAddr>> {
    let found = tokio::time::timeout(LOOKUP_TIMEOUT, tokio::net::lookup_host((host, LOOKUP_PORT)))
        .await
        .map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("no answer in {LOOKUP_TIMEOUT:?}"),
            )
        })??;
    Ok(found.map(|socket| socket.ip()).collect())
}

/// Keep the addresses current: resolve at once, then every [`RESOLVE_EVERY`] or as soon as a trunk
/// changes. Runs for as long as the process does.
///
/// A sweep that fails leaves the last answer in place rather than clearing it: clearing would fail open
/// on the first hiccup, while leaving it ages into [`Unsettled::Stale`] on its own if the failures go on.
pub async fn keep_resolved(database: Database, hosts: Arc<TrunkHosts>) {
    loop {
        match resolve(&database, Timestamp::now()).await {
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
        // `.invalid` never resolves (RFC 2606), so this is the unresolvable-host path without a network.
        assert!(lookup("a-trunk-nobody-configured.invalid").await.is_err());
    }
}
