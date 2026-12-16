//! Which node registers each registering trunk, when more than one siphon-pbx node runs on one database.
//!
//! Every node has a siphon-sip of its own, and siphon-sip registers to whatever trunks siphon-pbx serves
//! it (`/internal/registrants`). Served every trunk on every node, the carrier would hold one contact per
//! node for the same account and fork calls between them or flap. So each registering trunk is **owned**
//! by one node at a time, and a node serves its siphon-sip only the trunks it owns.
//!
//! # The lease
//!
//! Ownership is a lease on the trunk's row: `owner_node`, held until `owner_expires_at` by the database's
//! clock (never a node's own), renewed by every [`beat`] of that node. A node that stops beating loses its
//! trunks either when its lease runs out or when it stops counting as a member
//! ([`crate::instances::live`]), whichever is first; a node that stops cleanly deregisters, so its trunks
//! move at the next beat of another node.
//!
//! Only nodes that serve a siphon-sip take part (`instances.registers_trunks`): a process without one is a
//! member and registers nothing, so counting it would leave its share of the trunks unregistered.
//!
//! # One beat, under one lock
//!
//! A [`beat`] is one transaction holding a transaction-level advisory lock, so no two beats on the database
//! ever interleave: two nodes cannot both claim one trunk, whatever their timing. In order, it
//!
//! 1. finishes the handoffs whose new node has registered, and gives up those that took too long or whose
//!    new node is gone;
//! 2. renews this node's leases;
//! 3. claims the free trunks pinned to this node (`preferred_node`), then free trunks in id order up to an
//!    even share, `ceil(trunks / nodes)`;
//! 4. starts at most one handoff toward this node: a trunk pinned here that another node holds, or, when
//!    this node holds fewer than `floor(trunks / nodes)` and nothing is free, one of the busiest node's.
//!
//! The decision is [`plan`], which reads a snapshot and does no I/O, so its arithmetic is tested without a
//! database; [`beat`] reads the snapshot and writes the plan.
//!
//! # Make before break
//!
//! A trunk moves by handoff, never by being dropped and claimed. Both nodes serve it from the moment the
//! handoff starts, so the new node's siphon-sip registers while the old one is still registered, and
//! ownership changes only once the new node's own report says `registered`. The old node then stops serving
//! it, and its siphon-sip de-registers its own contact. For that one round trip the carrier holds two
//! contacts, which is the price of never holding none.
//!
//! # Telling siphon-sip
//!
//! [`keep_owned`] beats on the heartbeat and whenever a trunk is saved, and asks this node's own siphon-sip
//! to re-read what it is served whenever what this node serves, or any trunk, changed
//! ([`crate::system::refresh`]). A node never asks another node's siphon-sip anything. A trunk saved on one
//! node is announced to every other live node, which then beats early and asks its own siphon-sip; a node
//! that missed the announcement learns of the change at its own next beat.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use tokio::sync::Notify;

use crate::TrunkId;
use crate::db::Database;
use crate::error::Result;
use crate::instances::{self, HEARTBEAT_EVERY, NodeId};
use crate::system::refresh::ProvisioningRefresh;
use crate::trunks::REGISTERING;

/// How long a node owns a trunk after its last beat: three heartbeats, so one or two missed beats (a slow
/// database, a long pause) are absorbed rather than moving the trunk and re-registering it.
pub const LEASE: Duration = Duration::from_secs(30);

// A lease shorter than a heartbeat would lapse between two on-time renewals, and every trunk would flap.
const _: () = assert!(LEASE.as_secs() > HEARTBEAT_EVERY.as_secs());

/// How long a handoff may wait for the new node's report that it registered, as a multiple of the lease.
/// Past it the handoff is given up and the trunk stays where it was: a carrier refusing the new node must
/// not leave the trunk served twice for ever.
const HANDOFF_LEASES: u32 = 2;

/// How long a handoff may take with the lease [`beat`] is run with in production: past it any node's beat
/// gives the handoff up, so the node taking the trunk is no longer served it.
pub const HANDOFF_WINDOW: Duration = LEASE.saturating_mul(HANDOFF_LEASES);

/// Taken off the time a node's siphon-sip may keep registering a trunk it can no longer read, as `hold_secs`
/// ([`hold_secs`]). siphon-sip cannot recall a REGISTER already handed to its transport, and its own last
/// read is older than the lease's last renewal by up to a poll, so a hold served as the whole of what is
/// left would let one last refresh leave after another node has taken the trunk, which at a carrier that
/// keeps one binding per account steals it back. Five seconds covers the transport queue and a connect in
/// progress that siphon-sip documents as the window that stays open; it is a margin, not a tuning knob,
/// and it costs nothing when the controller is healthy, because then every poll is a successful read.
pub const HOLD_MARGIN: Duration = Duration::from_secs(5);

/// How long siphon-sip may keep registering a trunk it can no longer read from this node's controller:
/// the `remaining_secs` this node still has a claim on it, less [`HOLD_MARGIN`], whole seconds rounded
/// down and never negative. **The claim is the owner's lease** for a trunk this node owns. For one being
/// handed to it, it is the time left before the handoff is given up ([`HANDOFF_WINDOW`]), because that is
/// when nobody believes it is this node's any more, **but never more than a lease**: the handoff may
/// complete a moment after this node's siphon-sip last read the list, which does not read it again for that
/// (what it serves has not changed), and the lease the node then holds is a lease from the completion. A
/// hold longer than one would outlast it. A node whose siphon-pbx stopped stops renewing the
/// lease, so the hold runs out at about the moment another node may take the trunk.
pub fn hold_secs(remaining_secs: f64) -> u32 {
    let held = remaining_secs - HOLD_MARGIN.as_secs_f64();
    if held.is_nan() || held <= 0.0 {
        return 0;
    }
    // Saturating: a float above `u32::MAX` converts to `u32::MAX`, which is also the most siphon-sip takes.
    held.floor() as u32
}

/// Serialises every beat on the database. An arbitrary constant; it only has to be the same in every
/// release.
const OWNERSHIP_LOCK: i64 = 0x5349_5048_4f4e_5452;

/// One registering trunk, as a beat reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lease {
    pub trunk: TrunkId,
    /// The node that owns it, if any node ever did.
    pub owner: Option<String>,
    /// Whether the owner's lease is still good by the database's clock.
    pub current: bool,
    /// The node it is being handed to.
    pub handoff: Option<String>,
    /// Whether the node it is being handed to has reported it registered since the handoff began.
    pub handoff_registered: bool,
    /// Whether the handoff began longer ago than it may take.
    pub handoff_stale: bool,
    /// The node it is pinned to.
    pub preferred: Option<String>,
}

/// One change a beat makes to a trunk's ownership.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The node it was being handed to registered it, or its owner is gone: it owns it now.
    Complete { trunk: TrunkId, to: String },
    /// The handoff is given up: its node is gone or it took too long.
    Abandon { trunk: TrunkId },
    /// This node owns it now.
    Claim { trunk: TrunkId },
    /// This node starts taking it over from its owner.
    StartHandoff { trunk: TrunkId },
}

/// What a beat decided: the changes, in the order they apply, and the trunks this node serves after them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub changes: Vec<Change>,
    pub served: Vec<TrunkId>,
}

/// Decide one beat of `me` among the `live` nodes taking part, over every registering trunk.
///
/// `me` counts as live whether or not `live` names it: it is beating now, and a node that did not count
/// itself would give up its own trunks for the length of a missed heartbeat.
pub fn plan(me: &str, live: &BTreeSet<String>, trunks: &[Lease]) -> Plan {
    let mut live = live.clone();
    live.insert(me.to_owned());
    let mut trunks: Vec<Lease> = trunks.to_vec();
    trunks.sort_by(|left, right| left.trunk.cmp(&right.trunk));
    let mut changes = Vec::new();

    // 1. Handoffs, whoever's beat it is: one whose new node is gone or that took too long is given up; one
    //    the new node has registered, or whose owner is gone, completes.
    for lease in &mut trunks {
        let Some(to) = lease.handoff.clone() else {
            continue;
        };
        let owner_gone = !lease.current
            || lease
                .owner
                .as_ref()
                .is_none_or(|owner| !live.contains(owner));
        if !live.contains(&to) || (lease.handoff_stale && !owner_gone) {
            lease.handoff = None;
            changes.push(Change::Abandon {
                trunk: lease.trunk.clone(),
            });
        } else if lease.handoff_registered || owner_gone {
            lease.owner = Some(to.clone());
            lease.current = true;
            lease.handoff = None;
            changes.push(Change::Complete {
                trunk: lease.trunk.clone(),
                to,
            });
        }
    }

    // 2. This node's own leases are renewed by this beat.
    for lease in &mut trunks {
        if lease.owner.as_deref() == Some(me) {
            lease.current = true;
        }
    }

    let is_free = |lease: &Lease| match &lease.owner {
        None => true,
        Some(owner) => !lease.current || !live.contains(owner),
    };
    let pinned_to_another = |lease: &Lease| {
        lease
            .preferred
            .as_ref()
            .is_some_and(|preferred| preferred != me && live.contains(preferred))
    };
    // Who a trunk is going to end up with: the node it is handed to, otherwise its owner.
    let holder = |lease: &Lease| lease.handoff.clone().or_else(|| lease.owner.clone());

    // 3. Claims: what is pinned here first, whatever the share; then the free trunks in id order, up to an
    //    even share. A trunk pinned to another live node is left to it.
    let claim = |lease: &mut Lease, changes: &mut Vec<Change>| {
        lease.owner = Some(me.to_owned());
        lease.current = true;
        lease.handoff = None;
        changes.push(Change::Claim {
            trunk: lease.trunk.clone(),
        });
    };
    for lease in &mut trunks {
        if lease.preferred.as_deref() == Some(me) && is_free(lease) {
            claim(lease, &mut changes);
        }
    }
    let total = trunks.len();
    let nodes = live.len();
    let target = total.div_ceil(nodes);
    let mut mine = trunks
        .iter()
        .filter(|lease| holder(lease).as_deref() == Some(me))
        .count();
    let mut free_left = false;
    for lease in &mut trunks {
        if !is_free(lease) || pinned_to_another(lease) {
            continue;
        }
        if mine < target {
            claim(lease, &mut changes);
            mine += 1;
        } else {
            free_left = true;
        }
    }

    // 4. At most one handoff toward this node per beat: a trunk pinned here first, then, when this node
    //    holds less than its share and nothing is free, one of the busiest node's.
    let pinned_here = trunks.iter_mut().find(|lease| {
        lease.preferred.as_deref() == Some(me)
            && lease.handoff.is_none()
            && lease.owner.as_deref().is_some_and(|owner| owner != me)
            && !is_free(lease)
    });
    if let Some(lease) = pinned_here {
        lease.handoff = Some(me.to_owned());
        changes.push(Change::StartHandoff {
            trunk: lease.trunk.clone(),
        });
    } else if !free_left && mine < total / nodes {
        let mut load: BTreeMap<String, usize> = BTreeMap::new();
        for lease in &trunks {
            if let Some(holder) = holder(lease) {
                *load.entry(holder).or_default() += 1;
            }
        }
        // The busiest other live node, the first by name among equals so every node picks the same one.
        let busiest = load
            .iter()
            .filter(|(node, _)| node.as_str() != me && live.contains(node.as_str()))
            .max_by(|left, right| left.1.cmp(right.1).then_with(|| right.0.cmp(left.0)))
            .filter(|(_, count)| **count >= mine + 2)
            .map(|(node, _)| node.clone());
        if let Some(busiest) = busiest {
            let movable = trunks.iter_mut().find(|lease| {
                lease.owner.as_deref() == Some(busiest.as_str())
                    && lease.handoff.is_none()
                    && lease
                        .preferred
                        .as_ref()
                        .is_none_or(|preferred| !live.contains(preferred))
            });
            if let Some(lease) = movable {
                lease.handoff = Some(me.to_owned());
                changes.push(Change::StartHandoff {
                    trunk: lease.trunk.clone(),
                });
            }
        }
    }

    let served = trunks
        .iter()
        .filter(|lease| lease.owner.as_deref() == Some(me) || lease.handoff.as_deref() == Some(me))
        .map(|lease| lease.trunk.clone())
        .collect();
    Plan { changes, served }
}

/// What a beat left this node with: the trunks it serves, and what the trunks looked like.
///
/// Compared beat to beat. A difference in [`Self::served`] is a change to what this node's siphon-sip must
/// register; a difference in the rest is a trunk changed somewhere, perhaps on another node, which this
/// node's siphon-sip must read again too, since every node serves every carrier to call out through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owned {
    /// The registering trunks this node serves its siphon-sip, by id: those it owns and those being handed
    /// to it.
    pub served: Vec<TrunkId>,
    /// How many trunks there are, of every kind, so a deleted one is noticed.
    pub trunks: i64,
    /// The latest moment any trunk was changed.
    pub last_change: Option<SystemTime>,
}

/// Run one beat for `node`: take, keep, hand over and let go of trunks as [`plan`] decides, with leases of
/// `lease`, and answer what this node serves now.
pub async fn beat(database: &Database, node: &NodeId, lease: Duration) -> Result<Owned> {
    let me = node.as_str();
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&OWNERSHIP_LOCK])
        .await?;
    // A trunk that stopped registering is nobody's.
    transaction
        .execute(
            &format!(
                "UPDATE trunks SET owner_node = NULL, owner_expires_at = NULL,
                                   handoff_node = NULL, handoff_started_at = NULL
                 WHERE NOT ({REGISTERING}) AND (owner_node IS NOT NULL OR handoff_node IS NOT NULL)"
            ),
            &[],
        )
        .await?;
    let live: BTreeSet<String> = transaction
        .query(&instances::live_trunk_nodes(), &[])
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    let handoff_limit = lease.saturating_mul(HANDOFF_LEASES).as_secs_f64();
    let leases: Vec<Lease> = transaction
        .query(
            &format!(
                "SELECT trunks.id::text, trunks.owner_node,
                        coalesce(trunks.owner_expires_at > now(), false),
                        trunks.handoff_node,
                        EXISTS (SELECT 1 FROM trunk_registrations AS reported
                                WHERE reported.tenant_id = trunks.tenant_id
                                  AND reported.trunk_id = trunks.id
                                  AND reported.node_id = trunks.handoff_node
                                  AND reported.state = 'registered'
                                  AND reported.updated_at >= trunks.handoff_started_at),
                        coalesce(trunks.handoff_started_at < now() - make_interval(secs => $1), false),
                        trunks.preferred_node
                 FROM trunks WHERE {REGISTERING}
                 ORDER BY trunks.id
                 FOR UPDATE"
            ),
            &[&handoff_limit],
        )
        .await?
        .iter()
        .map(|row| Lease {
            trunk: TrunkId::new(row.get::<_, String>(0)),
            owner: row.get(1),
            current: row.get(2),
            handoff: row.get(3),
            handoff_registered: row.get(4),
            handoff_stale: row.get(5),
            preferred: row.get(6),
        })
        .collect();
    let decided = plan(me, &live, &leases);
    let lease_secs = lease.as_secs_f64();
    for change in &decided.changes {
        match change {
            Change::Complete { trunk, to } => {
                transaction
                    .execute(
                        "UPDATE trunks SET owner_node = $2,
                                owner_expires_at = now() + make_interval(secs => $3),
                                handoff_node = NULL, handoff_started_at = NULL
                         WHERE id = $1::text::uuid",
                        &[&trunk.as_str(), to, &lease_secs],
                    )
                    .await?;
                tracing::info!(trunk = %trunk, node = %to, "a trunk moved to the node that registered it");
            }
            Change::Abandon { trunk } => {
                transaction
                    .execute(
                        "UPDATE trunks SET handoff_node = NULL, handoff_started_at = NULL
                         WHERE id = $1::text::uuid",
                        &[&trunk.as_str()],
                    )
                    .await?;
                tracing::warn!(
                    trunk = %trunk,
                    "a trunk's handoff was given up: the node taking it did not register it in time, or is gone"
                );
            }
            Change::Claim { trunk } => {
                transaction
                    .execute(
                        "UPDATE trunks SET owner_node = $2,
                                owner_expires_at = now() + make_interval(secs => $3),
                                handoff_node = NULL, handoff_started_at = NULL
                         WHERE id = $1::text::uuid",
                        &[&trunk.as_str(), &me, &lease_secs],
                    )
                    .await?;
                tracing::info!(trunk = %trunk, node = me, "this node took a trunk to register");
            }
            Change::StartHandoff { trunk } => {
                transaction
                    .execute(
                        "UPDATE trunks SET handoff_node = $2, handoff_started_at = now()
                         WHERE id = $1::text::uuid",
                        &[&trunk.as_str(), &me],
                    )
                    .await?;
                tracing::info!(
                    trunk = %trunk,
                    node = me,
                    "this node is taking a trunk over; its owner keeps it until this node has registered it"
                );
            }
        }
    }
    transaction
        .execute(
            &format!(
                "UPDATE trunks SET owner_expires_at = now() + make_interval(secs => $2)
                 WHERE owner_node = $1 AND {REGISTERING}"
            ),
            &[&me, &lease_secs],
        )
        .await?;
    // What a node that neither owns a trunk nor is taking it reported for it last is history once it is no
    // longer registered there: the de-registration that followed a handoff, or a failure before one.
    transaction
        .execute(
            "DELETE FROM trunk_registrations AS reported USING trunks
             WHERE reported.tenant_id = trunks.tenant_id AND reported.trunk_id = trunks.id
               AND reported.state <> 'registered'
               AND reported.node_id IS DISTINCT FROM trunks.owner_node
               AND reported.node_id IS DISTINCT FROM trunks.handoff_node",
            &[],
        )
        .await?;
    let summary = transaction
        .query_one("SELECT count(*), max(updated_at) FROM trunks", &[])
        .await?;
    transaction.commit().await?;
    Ok(Owned {
        served: decided.served,
        trunks: summary.get(0),
        last_change: summary.get(1),
    })
}

/// Whether this node has finished a beat yet, and a way to ask for one now.
///
/// Until the first beat has run, this node does not know which trunks are its own, and
/// `/internal/registrants` answers `503` rather than an empty list: siphon-sip reconciles an empty answer by
/// de-registering every trunk it holds, which on an upgrade would be every trunk the deployment has.
#[derive(Debug, Default)]
pub struct Ownership {
    ran: AtomicBool,
    wanted: Notify,
    /// How many early beats have been asked for. Kept because the effect is otherwise invisible from
    /// outside: it is what lets a test say that saving a trunk asked for one.
    asked: AtomicU64,
}

impl Ownership {
    /// Whether a beat has finished since this process started.
    pub fn has_run(&self) -> bool {
        self.ran.load(Ordering::Acquire)
    }

    /// Ask for a beat now rather than at the next heartbeat: a trunk was saved. Never blocks.
    pub fn beat_soon(&self) {
        self.asked.fetch_add(1, Ordering::Relaxed);
        // A permit with nobody waiting is kept, so one asked for mid-beat is not lost.
        self.wanted.notify_one();
    }

    /// How many early beats have been asked for since this started.
    pub fn asked(&self) -> u64 {
        self.asked.load(Ordering::Relaxed)
    }
}

/// Run one beat for `node` and record on `ownership` that one has run.
pub async fn beat_once(
    database: &Database,
    node: &NodeId,
    lease: Duration,
    ownership: &Ownership,
) -> Result<Owned> {
    let owned = beat(database, node, lease).await?;
    ownership.ran.store(true, Ordering::Release);
    Ok(owned)
}

/// One turn of [`keep_owned`]: a beat, and a refresh of this node's siphon-sip when it changed anything this
/// node serves. Answers what to compare the next beat with; a failed beat keeps `last`, so the next one that
/// succeeds is compared with what siphon-sip was last told about.
pub async fn turn(
    database: &Database,
    node: &NodeId,
    ownership: &Ownership,
    refresh: &ProvisioningRefresh,
    last: Option<Owned>,
) -> Option<Owned> {
    match beat_once(database, node, LEASE, ownership).await {
        Ok(owned) => {
            if last.as_ref() != Some(&owned) {
                let before: BTreeSet<&TrunkId> = last
                    .as_ref()
                    .map(|last| last.served.iter().collect())
                    .unwrap_or_default();
                let now: BTreeSet<&TrunkId> = owned.served.iter().collect();
                if before != now {
                    tracing::info!(
                        node = %node,
                        trunks = owned.served.len(),
                        added = ?now.difference(&before).collect::<Vec<_>>(),
                        removed = ?before.difference(&now).collect::<Vec<_>>(),
                        "this node's siphon-sip registers a different set of trunks now"
                    );
                }
                refresh.refresh_soon();
            }
            Some(owned)
        }
        Err(error) => {
            tracing::warn!(%error, node = %node, "could not decide which trunks this node registers");
            last
        }
    }
}

/// Beat on the heartbeat, and as soon as a trunk is saved, for as long as this runs. `last` is what the
/// beat run at start-up found, if one did.
pub async fn keep_owned(
    database: Database,
    node: NodeId,
    ownership: Arc<Ownership>,
    refresh: Arc<ProvisioningRefresh>,
    mut last: Option<Owned>,
) {
    loop {
        // Woken early by a saved trunk, otherwise on the heartbeat.
        let _ = tokio::time::timeout(HEARTBEAT_EVERY, ownership.wanted.notified()).await;
        last = turn(&database, &node, &ownership, &refresh, last).await;
    }
}

/// Where a call out through one trunk has to leave from, as the node placing it sees it.
///
/// Only a trunk set to send its calls out from its owner (`trunks.outbound_via_owner`) can be anything but
/// [`Self::Here`]: for a carrier that accepts a call only from the address that registered the account, a
/// leg placed from any other node is a leg the carrier refuses, so it is better sent to the owner, or not
/// sent at all, than sent from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallOutFrom {
    /// From this node: the trunk is not set to leave from its owner, or this node owns it.
    Here,
    /// From `node`, which owns the trunk now and is reached at `cluster_address`.
    Owner {
        node: String,
        cluster_address: String,
    },
    /// From nowhere that would be accepted, for this reason: no node owns the trunk now, or the one that
    /// does is no longer a member or records no address the others reach it at. The leg is skipped and a
    /// call out hunts on to its next trunk.
    Nowhere { reason: &'static str },
}

/// What [`call_out_from`] reads about one trunk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerFacts<'a> {
    /// Whether the trunk is set to send its calls out from its owner.
    pub outbound_via_owner: bool,
    /// The node that owns it, while its lease is good by the database's clock.
    pub owner: Option<&'a str>,
    /// Whether that node is a member now.
    pub owner_live: bool,
    /// The address the others reach that node at, as its live registration records it.
    pub cluster_address: Option<&'a str>,
}

/// Decide where a call out through a trunk leaves from, for node `me`, from what is known about the trunk's
/// owner. No I/O, so every case is tested without a database.
pub fn decide_call_out(me: &NodeId, facts: &OwnerFacts<'_>) -> CallOutFrom {
    if !facts.outbound_via_owner {
        return CallOutFrom::Here;
    }
    let Some(owner) = facts.owner else {
        return CallOutFrom::Nowhere {
            reason: "no node owns the trunk now, so no node registered it",
        };
    };
    if owner == me.as_str() {
        return CallOutFrom::Here;
    }
    if !facts.owner_live {
        return CallOutFrom::Nowhere {
            reason: "the node that owns the trunk is no longer a member",
        };
    }
    match facts.cluster_address {
        Some(address) if !address.is_empty() => CallOutFrom::Owner {
            node: owner.to_owned(),
            cluster_address: address.to_owned(),
        },
        _ => CallOutFrom::Nowhere {
            reason: "the node that owns the trunk records no cluster address (SIPHON_PBX_CLUSTER_ADDRESS)",
        },
    }
}

/// Where a call out through `trunk` of `tenant` leaves from, for node `me`. `None` when the organisation
/// has no such trunk.
pub async fn call_out_from(
    database: &Database,
    tenant: &crate::TenantId,
    trunk: &TrunkId,
    me: &NodeId,
) -> Result<Option<CallOutFrom>> {
    if !crate::is_uuid(trunk.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let Some(row) = connection
        .query_opt(
            &format!(
                "SELECT trunks.outbound_via_owner,
                        CASE WHEN trunks.owner_expires_at > now() THEN trunks.owner_node END,
                        EXISTS (SELECT 1 FROM instances AS member
                                WHERE member.node_id = trunks.owner_node AND {live}),
                        (SELECT member.cluster_address FROM instances AS member
                          WHERE member.node_id = trunks.owner_node AND {live}
                            AND member.cluster_address IS NOT NULL
                          ORDER BY member.last_seen DESC LIMIT 1)
                 FROM trunks
                 WHERE trunks.tenant_id = $1::text::uuid AND trunks.id = $2::text::uuid",
                live = instances::is_live("member")
            ),
            &[&tenant.as_str(), &trunk.as_str()],
        )
        .await?
    else {
        return Ok(None);
    };
    let owner: Option<String> = row.get(1);
    let cluster_address: Option<String> = row.get(3);
    Ok(Some(decide_call_out(
        me,
        &OwnerFacts {
            outbound_via_owner: row.get(0),
            owner: owner.as_deref(),
            owner_live: row.get(2),
            cluster_address: cluster_address.as_deref(),
        },
    )))
}

/// Whether node `me` owns `trunk` of `tenant` now, by its lease and the database's clock: what a node
/// receiving another node's signed hop for a call out through that trunk checks before placing it. `None`
/// when the organisation has no such trunk, which a hop is refused for as well.
pub async fn owns(
    database: &Database,
    tenant: &crate::TenantId,
    trunk: &TrunkId,
    me: &NodeId,
) -> Result<Option<bool>> {
    if !crate::is_uuid(trunk.as_str()) || !crate::is_uuid(tenant.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT trunks.owner_node IS NOT DISTINCT FROM $3 AND trunks.owner_expires_at > now()
             FROM trunks
             WHERE trunks.tenant_id = $1::text::uuid AND trunks.id = $2::text::uuid",
            &[&tenant.as_str(), &trunk.as_str(), &me.as_str()],
        )
        .await?;
    Ok(row.map(|row| row.get::<_, Option<bool>>(0).unwrap_or(false)))
}

/// How many trunks each node owns now: a lease still running by the database's clock, so a trunk whose
/// owner stopped renewing it is nobody's here until another node takes it. Keyed by node id; a node owning
/// none has no entry. What the System view shows as each node's trunks.
pub async fn owned_counts(database: &Database) -> Result<std::collections::BTreeMap<String, i64>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT owner_node, count(*) FROM trunks
             WHERE owner_node IS NOT NULL AND owner_expires_at > now()
             GROUP BY owner_node",
            &[],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| (row.get::<_, String>(0), row.get::<_, i64>(1)))
        .collect())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_hold_is_the_time_left_less_the_margin_in_whole_seconds() {
        assert_eq!(hold_secs(30.0), 25);
        assert_eq!(hold_secs(29.9), 24);
        assert_eq!(hold_secs(5.9), 0);
        assert_eq!(hold_secs(6.0), 1);
    }

    #[test]
    fn a_hold_is_never_negative_and_never_beyond_what_siphon_sip_takes() {
        assert_eq!(hold_secs(5.0), 0);
        assert_eq!(hold_secs(0.0), 0);
        assert_eq!(hold_secs(-12.5), 0);
        assert_eq!(hold_secs(f64::NAN), 0);
        assert_eq!(hold_secs(1.0e12), u32::MAX);
    }

    use super::*;

    fn nodes(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn free(id: &str) -> Lease {
        Lease {
            trunk: TrunkId::new(id),
            owner: None,
            current: false,
            handoff: None,
            handoff_registered: false,
            handoff_stale: false,
            preferred: None,
        }
    }

    fn owned(id: &str, owner: &str) -> Lease {
        Lease {
            owner: Some(owner.to_owned()),
            current: true,
            ..free(id)
        }
    }

    fn ids(served: &[TrunkId]) -> Vec<&str> {
        served.iter().map(TrunkId::as_str).collect()
    }

    #[test]
    fn a_node_alone_takes_every_trunk_in_one_beat() {
        let trunks = [free("a"), free("b"), free("c")];
        let decided = plan("one", &nodes(&["one"]), &trunks);
        assert_eq!(ids(&decided.served), ["a", "b", "c"]);
        assert_eq!(decided.changes.len(), 3);
    }

    #[test]
    fn two_nodes_split_three_trunks_two_and_one() {
        let trunks = [free("a"), free("b"), free("c")];
        let live = nodes(&["one", "two"]);
        let first = plan("one", &live, &trunks);
        // The first to beat takes its even share, ceil(3 / 2), and leaves the rest.
        assert_eq!(ids(&first.served), ["a", "b"]);
        let after: Vec<Lease> = trunks
            .iter()
            .map(|lease| {
                if first.served.contains(&lease.trunk) {
                    owned(lease.trunk.as_str(), "one")
                } else {
                    lease.clone()
                }
            })
            .collect();
        let second = plan("two", &live, &after);
        assert_eq!(ids(&second.served), ["c"]);
        // And a second beat of the first changes nothing: the split is stable.
        let mut settled = after.clone();
        settled[2] = owned("c", "two");
        assert!(plan("one", &live, &settled).changes.is_empty());
        assert!(plan("two", &live, &settled).changes.is_empty());
    }

    #[test]
    fn a_lapsed_or_departed_owners_trunk_is_free_and_a_current_ones_is_not() {
        let live = nodes(&["one", "two"]);
        let lapsed = Lease {
            current: false,
            ..owned("a", "two")
        };
        let departed = owned("b", "gone");
        let held = owned("c", "two");
        let decided = plan("one", &live, &[lapsed, departed, held]);
        assert_eq!(ids(&decided.served), ["a", "b"]);
        // The positive control: the trunk whose owner is live and current stays where it is.
        assert!(!decided.served.contains(&TrunkId::new("c")));
    }

    #[test]
    fn a_joining_node_starts_one_handoff_per_beat_and_only_when_nothing_is_free() {
        let trunks: Vec<Lease> = ["a", "b", "c", "d", "e", "f"]
            .iter()
            .map(|id| owned(id, "one"))
            .collect();
        let live = nodes(&["one", "two"]);
        let decided = plan("two", &live, &trunks);
        assert_eq!(
            decided.changes,
            [Change::StartHandoff {
                trunk: TrunkId::new("a")
            }]
        );
        // It serves the trunk it is taking at once, which is the make half of make-before-break.
        assert_eq!(ids(&decided.served), ["a"]);
        // And the owner still serves it too.
        let mut handing = trunks.clone();
        handing[0].handoff = Some("two".to_owned());
        let owner = plan("one", &live, &handing);
        assert!(owner.served.contains(&TrunkId::new("a")));
        // The next beat starts one more, not the rest.
        let next = plan("two", &live, &handing);
        assert_eq!(
            next.changes,
            [Change::StartHandoff {
                trunk: TrunkId::new("b")
            }]
        );
    }

    #[test]
    fn a_node_with_its_share_does_not_pull_from_a_busier_one() {
        // 2/1 is as even as three trunks get between two nodes: nothing moves, or they would ping-pong.
        let live = nodes(&["one", "two"]);
        let trunks = [owned("a", "one"), owned("b", "one"), owned("c", "two")];
        assert!(plan("two", &live, &trunks).changes.is_empty());
        // The control: with none of its own, the same node does pull one.
        let trunks = [owned("a", "one"), owned("b", "one"), owned("c", "one")];
        assert_eq!(plan("two", &live, &trunks).changes.len(), 1);
    }

    #[test]
    fn a_handoff_completes_only_once_the_new_node_registered_and_is_given_up_when_stale() {
        let live = nodes(&["one", "two"]);
        let handing = Lease {
            handoff: Some("two".to_owned()),
            ..owned("a", "one")
        };
        let waiting = plan("one", &live, std::slice::from_ref(&handing));
        assert!(waiting.changes.is_empty(), "{:?}", waiting.changes);
        let registered = Lease {
            handoff_registered: true,
            ..handing.clone()
        };
        assert_eq!(
            plan("one", &live, &[registered]).changes,
            [Change::Complete {
                trunk: TrunkId::new("a"),
                to: "two".to_owned()
            }]
        );
        let stale = Lease {
            handoff_stale: true,
            ..handing.clone()
        };
        let given_up = plan("one", &live, &[stale]);
        assert_eq!(
            given_up.changes,
            [Change::Abandon {
                trunk: TrunkId::new("a")
            }]
        );
        assert_eq!(ids(&given_up.served), ["a"], "the owner keeps it");
    }

    #[test]
    fn a_pin_pulls_the_trunk_to_its_node_and_a_pin_to_a_dead_node_does_not_strand_it() {
        let live = nodes(&["one", "two"]);
        let pinned_to_two = Lease {
            preferred: Some("two".to_owned()),
            ..owned("a", "one")
        };
        assert_eq!(
            plan("two", &live, std::slice::from_ref(&pinned_to_two)).changes,
            [Change::StartHandoff {
                trunk: TrunkId::new("a")
            }]
        );
        // A free trunk pinned to a live node is left to it, even by a node short of its share.
        let free_pinned = Lease {
            preferred: Some("two".to_owned()),
            ..free("b")
        };
        assert!(
            plan("one", &live, std::slice::from_ref(&free_pinned))
                .served
                .is_empty()
        );
        assert_eq!(
            ids(&plan("two", &live, &[free_pinned]).served),
            ["b"],
            "the control: its own node takes it"
        );
        // Pinned to a node that is not running, it is registered from one that is.
        let pinned_to_dead = Lease {
            preferred: Some("three".to_owned()),
            ..free("c")
        };
        assert_eq!(ids(&plan("one", &live, &[pinned_to_dead]).served), ["c"]);
    }

    #[test]
    fn a_handoff_to_a_node_that_left_is_given_up_and_one_whose_owner_left_completes() {
        let live = nodes(&["one"]);
        let to_gone = Lease {
            handoff: Some("two".to_owned()),
            ..owned("a", "one")
        };
        assert_eq!(
            plan("one", &live, &[to_gone]).changes,
            [Change::Abandon {
                trunk: TrunkId::new("a")
            }]
        );
        let live = nodes(&["one", "two"]);
        let owner_gone = Lease {
            handoff: Some("two".to_owned()),
            ..owned("b", "three")
        };
        assert_eq!(
            plan("one", &live, &[owner_gone]).changes,
            [Change::Complete {
                trunk: TrunkId::new("b"),
                to: "two".to_owned()
            }]
        );
    }

    #[test]
    fn the_lease_outlasts_more_than_one_missed_heartbeat() {
        assert!(LEASE >= HEARTBEAT_EVERY * 2);
    }

    fn me() -> NodeId {
        NodeId::parse("node-b").expect("a node id")
    }

    fn owned_by(owner: Option<&'static str>) -> OwnerFacts<'static> {
        OwnerFacts {
            outbound_via_owner: true,
            owner,
            owner_live: true,
            cluster_address: Some("192.0.2.10"),
        }
    }

    #[test]
    fn a_call_out_through_a_trunk_not_set_to_leave_from_its_owner_leaves_from_here() {
        // Owned elsewhere and reachable, so the flag alone is what keeps the leg here.
        let facts = OwnerFacts {
            outbound_via_owner: false,
            ..owned_by(Some("node-a"))
        };
        assert_eq!(decide_call_out(&me(), &facts), CallOutFrom::Here);
        // The positive control: the same trunk with the flag set goes to its owner.
        assert_eq!(
            decide_call_out(&me(), &owned_by(Some("node-a"))),
            CallOutFrom::Owner {
                node: "node-a".to_owned(),
                cluster_address: "192.0.2.10".to_owned(),
            }
        );
    }

    #[test]
    fn a_call_out_through_a_trunk_this_node_owns_leaves_from_here() {
        assert_eq!(
            decide_call_out(&me(), &owned_by(Some("node-b"))),
            CallOutFrom::Here
        );
    }

    #[test]
    fn a_call_out_through_a_trunk_this_node_owns_leaves_from_here_whatever_the_cluster_looks_like()
    {
        // A single node: no other member, no cluster address recorded, and still the owner's own call out.
        for (owner_live, cluster_address) in [(true, None), (false, None), (false, Some(""))] {
            let facts = OwnerFacts {
                owner_live,
                cluster_address,
                ..owned_by(Some("node-b"))
            };
            assert_eq!(decide_call_out(&me(), &facts), CallOutFrom::Here);
        }
        // The control: the same facts for a node that is not the owner do not leave from here.
        let addressless = OwnerFacts {
            cluster_address: None,
            ..owned_by(Some("node-a"))
        };
        assert!(matches!(
            decide_call_out(&me(), &addressless),
            CallOutFrom::Nowhere { .. }
        ));
    }

    #[test]
    fn a_call_out_through_a_trunk_no_reachable_node_owns_is_skipped() {
        assert!(matches!(
            decide_call_out(&me(), &owned_by(None)),
            CallOutFrom::Nowhere { .. }
        ));
        let gone = OwnerFacts {
            owner_live: false,
            ..owned_by(Some("node-a"))
        };
        assert!(matches!(
            decide_call_out(&me(), &gone),
            CallOutFrom::Nowhere { .. }
        ));
        for address in [None, Some("")] {
            let addressless = OwnerFacts {
                cluster_address: address,
                ..owned_by(Some("node-a"))
            };
            assert!(matches!(
                decide_call_out(&me(), &addressless),
                CallOutFrom::Nowhere { .. }
            ));
        }
    }
}
