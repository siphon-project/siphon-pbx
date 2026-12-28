//! A queue with callers on several nodes is one line: one node owns it, and the others drive its engine.
//!
//! Two or three nodes of one cluster in one process, each with its own queue host, sharing what the
//! database shares (the leases, the agent claims) and reaching each other through a transport that hands a
//! message straight to the other node's host, the way the signed request does between processes. Time is the
//! test's own (paused), so a lease that lapses and a wait that runs out take no real time.
//!
//! The lease statement itself is raced against a real Postgres in the core crate's tests; the wire the
//! messages cross is proved in the cluster e2e.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use siphon_pbx_control::actor::CallInput;
use siphon_pbx_control::clock::Clock;
use siphon_pbx_control::queues::{
    AnswerFuture, DirectoryFuture, OwnershipConfig, QueueDirectory, Queues, Waiting,
};
use siphon_pbx_core::TenantId;
use siphon_pbx_core::cluster_busy::{Busy, BusyFuture, ClusterBusy, ClusterBusyReport};
use siphon_pbx_core::instances::NodeId;
use siphon_pbx_core::offer_claims::{ClaimFuture, ClaimKind, Hold, OfferClaims};
use siphon_pbx_core::queue_hop::{
    CallerPush, HopError, HopFuture, JoinGranted, OwnerRequest, Place, QueueEndpoint,
    QueueTransport, WireInput,
};
use siphon_pbx_core::queue_leases::{Lease, LeaseFuture, QueueLeases};
use siphon_pbx_core::queue_lines::QueueLines;
use siphon_pbx_flow::directory::{ExtensionState, StaticDirectory};
use siphon_pbx_flow::ids::{ExtensionId, PromptId, QueueId};
use siphon_pbx_flow::queue::{
    FailoverReason, QueueAgent, QueueAnnouncements, QueueMember, QueueSettings, QueueStrategy,
};
use tokio::sync::mpsc;
use tokio::time::Instant;

const TENANT: &str = "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";

fn tenant() -> TenantId {
    TenantId::new(TENANT)
}

fn sales() -> QueueId {
    QueueId::from("sales")
}

fn node(name: &str) -> NodeId {
    NodeId::parse(name).expect("a node id")
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ── what the database shares ───────────────────────────────────────────────────────────────────

/// The lease table, as Postgres' statement behaves: a lease is taken when it is free, lapsed or held by a
/// node that is gone, the term goes up on every change of owner, and only the owner's own term renews.
struct SharedLeases {
    rows: Mutex<HashMap<String, (String, u64, Instant)>>,
    dead: Mutex<HashSet<String>>,
    /// Nodes that cannot reach the database to renew, whose heartbeat has not yet run out.
    silent: Mutex<HashSet<String>>,
    everybody_takes_part: Mutex<bool>,
}

impl SharedLeases {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            rows: Mutex::new(HashMap::new()),
            dead: Mutex::new(HashSet::new()),
            silent: Mutex::new(HashSet::new()),
            everybody_takes_part: Mutex::new(true),
        })
    }

    /// The node stops beating: its lease is anyone's to take, and it can renew nothing.
    fn kill(&self, node: &str) {
        locked(&self.dead).insert(node.to_owned());
    }

    fn take_part(&self, everybody: bool) {
        *locked(&self.everybody_takes_part) = everybody;
    }

    /// The lease on `queue` as a reader sees it: who and which term, while it holds.
    fn held(&self, queue: &str) -> Option<(String, u64)> {
        let now = Instant::now();
        locked(&self.rows)
            .get(queue)
            .filter(|(owner, _, until)| *until > now && !locked(&self.dead).contains(owner))
            .map(|(owner, epoch, _)| (owner.clone(), *epoch))
    }
}

struct NodeLeases {
    node: &'static str,
    shared: Arc<SharedLeases>,
}

impl QueueLeases for NodeLeases {
    fn acquire<'a>(
        &'a self,
        _: &'a TenantId,
        queue: &'a QueueId,
        ttl: Duration,
    ) -> LeaseFuture<'a, Option<Lease>> {
        Box::pin(async move {
            if locked(&self.shared.silent).contains(self.node) {
                return Err(siphon_pbx_core::Error::Invalid(
                    "the database cannot be reached".to_owned(),
                ));
            }
            let now = Instant::now();
            let mut rows = locked(&self.shared.rows);
            let key = queue.as_str().to_owned();
            let take = match rows.get(&key) {
                Some((owner, epoch, until)) if owner == self.node && *until > now => {
                    Some((*epoch, false))
                }
                Some((owner, epoch, until))
                    if *until > now && !locked(&self.shared.dead).contains(owner) =>
                {
                    return Ok(Some(Lease {
                        owner: node(owner),
                        epoch: *epoch,
                        mine: false,
                    }));
                }
                Some((_, epoch, _)) => Some((*epoch + 1, true)),
                None => Some((1, true)),
            };
            let (epoch, _) = take.expect("always a decision");
            rows.insert(key, (self.node.to_owned(), epoch, now + ttl));
            Ok(Some(Lease {
                owner: node(self.node),
                epoch,
                mine: true,
            }))
        })
    }

    fn renew<'a>(
        &'a self,
        _: &'a TenantId,
        queue: &'a QueueId,
        epoch: u64,
        ttl: Duration,
    ) -> LeaseFuture<'a, bool> {
        Box::pin(async move {
            if locked(&self.shared.dead).contains(self.node)
                || locked(&self.shared.silent).contains(self.node)
            {
                return Ok(false);
            }
            let mut rows = locked(&self.shared.rows);
            match rows.get_mut(queue.as_str()) {
                Some((owner, held, until)) if owner == self.node && *held == epoch => {
                    *until = Instant::now() + ttl;
                    Ok(true)
                }
                _ => Ok(false),
            }
        })
    }

    fn release<'a>(
        &'a self,
        _: &'a TenantId,
        queue: &'a QueueId,
        epoch: u64,
    ) -> LeaseFuture<'a, ()> {
        Box::pin(async move {
            if let Some((owner, held, until)) = locked(&self.shared.rows).get_mut(queue.as_str())
                && owner == self.node
                && *held == epoch
            {
                *until = Instant::now();
            }
            Ok(())
        })
    }

    fn current<'a>(
        &'a self,
        _: &'a TenantId,
        queue: &'a QueueId,
    ) -> LeaseFuture<'a, Option<Lease>> {
        Box::pin(async move {
            Ok(self
                .shared
                .held(queue.as_str())
                .map(|(owner, epoch)| Lease {
                    mine: owner == self.node,
                    owner: node(&owner),
                    epoch,
                }))
        })
    }

    fn every_member_takes_part(&self) -> LeaseFuture<'_, bool> {
        Box::pin(async move { Ok(*locked(&self.shared.everybody_takes_part)) })
    }
}

/// The agents' claims, as the table behind them behaves.
#[derive(Default)]
struct SharedClaims {
    rows: Mutex<HashMap<String, (String, Instant, ClaimKind)>>,
}

struct NodeClaims {
    node: &'static str,
    shared: Arc<SharedClaims>,
}

impl OfferClaims for NodeClaims {
    fn claim<'a>(
        &'a self,
        _: &'a TenantId,
        extension: &'a str,
        ttl: Duration,
    ) -> ClaimFuture<'a, bool> {
        Box::pin(async move {
            let now = Instant::now();
            let mut rows = locked(&self.shared.rows);
            if let Some((holder, until, _)) = rows.get(extension)
                && *until > now
                && holder != self.node
            {
                return Ok(false);
            }
            rows.insert(
                extension.to_owned(),
                (self.node.to_owned(), now + ttl, ClaimKind::Offered),
            );
            Ok(true)
        })
    }

    fn release<'a>(&'a self, _: &'a TenantId, extension: &'a str) -> ClaimFuture<'a, ()> {
        Box::pin(async move {
            let mut rows = locked(&self.shared.rows);
            if rows
                .get(extension)
                .is_some_and(|(holder, _, _)| holder == self.node)
            {
                rows.remove(extension);
            }
            Ok(())
        })
    }

    fn hold<'a>(
        &'a self,
        _: &'a TenantId,
        extension: &'a str,
        duration: Duration,
    ) -> ClaimFuture<'a, ()> {
        Box::pin(async move {
            let until = Instant::now() + duration;
            let mut rows = locked(&self.shared.rows);
            let (until, kind) = match rows.get(extension) {
                Some((_, existing, kind)) if *existing > until => (*existing, *kind),
                _ => (until, ClaimKind::WrapUp),
            };
            rows.insert(extension.to_owned(), (self.node.to_owned(), until, kind));
            Ok(())
        })
    }

    fn holds<'a>(
        &'a self,
        _: &'a TenantId,
        extensions: &'a [String],
    ) -> ClaimFuture<'a, Vec<Hold>> {
        Box::pin(async move {
            // Only the length of what is left matters to a queue: how much of it, and when.
            let now = Instant::now();
            let base: jiff::Timestamp = "2026-10-06T09:00:00Z".parse().expect("a time");
            let rows = locked(&self.shared.rows);
            Ok(extensions
                .iter()
                .filter_map(|extension| {
                    let (_, until, kind) = rows.get(extension)?;
                    let left = until.checked_duration_since(now)?;
                    base.checked_add(jiff::SignedDuration::try_from(left).ok()?)
                        .ok()
                        .map(|until| Hold {
                            extension: extension.clone(),
                            kind: *kind,
                            until,
                        })
                })
                .collect())
        })
    }
}

/// What the rest of the cluster says is on a call, which a test sets.
#[derive(Default)]
struct ScriptedBusy {
    busy: Mutex<Vec<String>>,
}

impl ClusterBusy for ScriptedBusy {
    fn busy<'a>(&'a self, _: &'a TenantId, extensions: &'a [String]) -> BusyFuture<'a> {
        let busy = locked(&self.busy).clone();
        Box::pin(async move {
            ClusterBusyReport {
                busy: extensions
                    .iter()
                    .filter(|extension| busy.contains(extension))
                    .map(|extension| (extension.clone(), Busy::on_call("call", "node-b")))
                    .collect(),
                unreachable: Vec::new(),
            }
        })
    }
}

// ── the wire ───────────────────────────────────────────────────────────────────────────────────

/// Every node's host, by node id, and which nodes cannot be reached.
#[derive(Default)]
struct Network {
    endpoints: Mutex<HashMap<String, Arc<dyn QueueEndpoint>>>,
    down: Mutex<HashSet<String>>,
}

struct NodeTransport {
    from: NodeId,
    network: Arc<Network>,
}

impl NodeTransport {
    fn reach(&self, node: &NodeId) -> Result<Arc<dyn QueueEndpoint>, HopError> {
        let down = locked(&self.network.down);
        if down.contains(node.as_str()) || down.contains(self.from.as_str()) {
            return Err(HopError::Unreachable("the node is down".to_owned()));
        }
        locked(&self.network.endpoints)
            .get(node.as_str())
            .cloned()
            .ok_or_else(|| HopError::Unreachable("no such node".to_owned()))
    }
}

impl QueueTransport for NodeTransport {
    fn ask_owner<'a>(
        &'a self,
        node: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        request: OwnerRequest,
    ) -> HopFuture<'a, Option<JoinGranted>> {
        Box::pin(async move {
            self.reach(node)?
                .owner_request(&self.from, tenant, queue, request)
                .await
        })
    }

    fn push_to_caller<'a>(
        &'a self,
        node: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        push: CallerPush,
    ) -> HopFuture<'a, ()> {
        Box::pin(async move {
            self.reach(node)?
                .caller_push(&self.from, tenant, queue, push)
                .await
        })
    }
}

// ── one node's directory and clock ─────────────────────────────────────────────────────────────

struct FixedDirectory(StaticDirectory);

impl QueueDirectory for FixedDirectory {
    fn load<'a>(&'a self, _: &'a TenantId, _: jiff::Timestamp) -> DirectoryFuture<'a> {
        let directory = self.0.clone();
        Box::pin(async move { Ok(directory) })
    }

    fn record_answer<'a>(
        &'a self,
        _: &'a TenantId,
        _: &'a QueueId,
        _: &'a [(QueueAgent, u64)],
        _: jiff::Timestamp,
    ) -> AnswerFuture<'a> {
        Box::pin(async { Ok(()) })
    }
}

/// A clock that moves with the test's own: the engine's rests and wrap-ups are timestamps compared against it.
struct TickingClock {
    base: jiff::Timestamp,
    origin: Instant,
}

impl Clock for TickingClock {
    fn now(&self) -> jiff::Timestamp {
        let elapsed = i64::try_from(self.origin.elapsed().as_millis()).unwrap_or(i64::MAX);
        self.base
            .checked_add(jiff::SignedDuration::from_millis(elapsed))
            .unwrap_or(self.base)
    }
}

fn settings(members: &[&str]) -> QueueSettings {
    QueueSettings {
        name: "Sales".to_owned(),
        strategy: QueueStrategy::Linear,
        max_wait_secs: 120,
        join_when_empty: true,
        leave_when_empty: false,
        hold_music: Some(PromptId::from("hold")),
        announcements: None,
        agent_ring_secs: 20,
        agent_retry_secs: 5,
        wrap_up_secs: 15,
        members: members
            .iter()
            .map(|extension| QueueMember::extension(ExtensionId::from(*extension), 1))
            .collect(),
    }
}

/// Two or three nodes of one cluster, with one queue called `sales`.
struct Cluster {
    leases: Arc<SharedLeases>,
    claims: Arc<SharedClaims>,
    busy: Arc<ScriptedBusy>,
    network: Arc<Network>,
    directory: StaticDirectory,
}

impl Cluster {
    /// A queue whose members are registered, except those named in `away`.
    fn new(settings: QueueSettings, away: &[&str]) -> Self {
        let mut directory = StaticDirectory::new().with_queue("sales", settings.clone());
        for member in &settings.members {
            let Some(extension) = member.agent.extension() else {
                continue;
            };
            let state = if away.contains(&extension.as_str()) {
                ExtensionState::Unavailable
            } else {
                ExtensionState::Available
            };
            directory = directory.with_extension_state(extension.clone(), state);
        }
        Self {
            leases: SharedLeases::new(),
            claims: Arc::new(SharedClaims::default()),
            busy: Arc::new(ScriptedBusy::default()),
            network: Arc::new(Network::default()),
            directory,
        }
    }

    fn node(&self, name: &'static str) -> Arc<Queues> {
        let queues = Arc::new(
            Queues::new(
                Arc::new(FixedDirectory(self.directory.clone())),
                Arc::new(TickingClock {
                    base: "2026-10-06T09:00:00Z".parse().expect("a time"),
                    origin: Instant::now(),
                }),
            )
            .with_cluster(
                Arc::clone(&self.busy) as Arc<dyn ClusterBusy>,
                Arc::new(NodeClaims {
                    node: name,
                    shared: Arc::clone(&self.claims),
                }),
            )
            .with_ownership(OwnershipConfig {
                leases: Arc::new(NodeLeases {
                    node: name,
                    shared: Arc::clone(&self.leases),
                }),
                transport: Arc::new(NodeTransport {
                    from: node(name),
                    network: Arc::clone(&self.network),
                }),
            }),
        );
        locked(&self.network.endpoints).insert(
            name.to_owned(),
            Arc::clone(&queues) as Arc<dyn QueueEndpoint>,
        );
        queues
    }

    /// The node stops: nothing reaches it, it reaches nothing, and its lease is anyone's.
    fn kill(&self, name: &str) {
        locked(&self.network.down).insert(name.to_owned());
        self.leases.kill(name);
    }
}

async fn join(queues: &Queues) -> (Waiting, mpsc::Receiver<CallInput>) {
    let (inputs, mailbox) = mpsc::channel(64);
    let waiting = queues
        .join(&tenant(), &sales(), inputs)
        .await
        .expect("the caller joins");
    (waiting, mailbox)
}

/// Everything a caller was told, up to the moment nothing more arrives.
async fn told(mailbox: &mut mpsc::Receiver<CallInput>) -> Vec<CallInput> {
    let mut seen = Vec::new();
    while let Ok(Some(input)) =
        tokio::time::timeout(Duration::from_millis(50), mailbox.recv()).await
    {
        seen.push(input);
    }
    seen
}

/// What `told` says is the offer, as its generation and the extensions rung.
fn offer_in(told: &[CallInput]) -> Option<(u64, Vec<String>)> {
    told.iter().find_map(|input| match input {
        CallInput::QueueOffer {
            generation, agents, ..
        } => Some((
            *generation,
            agents
                .iter()
                .map(|agent| agent.as_str().to_owned())
                .collect(),
        )),
        _ => None,
    })
}

fn hold_music_count(told: &[CallInput]) -> usize {
    told.iter()
        .filter(|input| matches!(input, CallInput::QueueHoldMusic { .. }))
        .count()
}

/// Let `seconds` of the test's time pass, a second at a time, telling each caller's mailbox as it goes, and
/// return the first offer each was given.
async fn wait_for_offers(
    mailboxes: &mut [&mut mpsc::Receiver<CallInput>],
    seconds: u64,
) -> Vec<Option<(u64, Vec<String>)>> {
    let mut offers = vec![None; mailboxes.len()];
    for _ in 0..seconds {
        tokio::time::advance(Duration::from_secs(1)).await;
        for (index, mailbox) in mailboxes.iter_mut().enumerate() {
            if let Some(offer) = offer_in(&told(mailbox).await)
                && offers[index].is_none()
            {
                offers[index] = Some(offer);
            }
        }
    }
    offers
}

/// The agent answers the caller's offer and later puts the phone down, as the caller's actor reports it.
async fn talk(waiting: &Waiting, generation: u64, agent: &str, seconds: u64) {
    waiting
        .offer_answered(generation, ExtensionId::from(agent))
        .await;
    tokio::time::advance(Duration::from_secs(seconds)).await;
    waiting.agent_call_ended(ExtensionId::from(agent)).await;
    waiting.left().await;
}

// ── the line is one ────────────────────────────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn one_free_agent_with_callers_on_both_nodes_is_offered_to_one_caller_only() {
    let cluster = Cluster::new(settings(&["201"]), &[]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));

    let (_first, mut first_mailbox) = join(&node_a).await;
    let (_second, mut second_mailbox) = join(&node_b).await;
    let at_first = told(&mut first_mailbox).await;
    let at_second = told(&mut second_mailbox).await;

    assert_eq!(
        offer_in(&at_first).map(|(_, agents)| agents),
        Some(vec!["201".to_owned()]),
        "the caller who got there first is offered the agent: {at_first:?}"
    );
    assert_eq!(
        offer_in(&at_second),
        None,
        "the other is not offered the same agent: {at_second:?}"
    );
    assert_eq!(
        hold_music_count(&at_second),
        1,
        "and waits on the node they called, with the hold music: {at_second:?}"
    );
    // One line, kept by the owner: it counts both callers and the other node counts none.
    assert_eq!(node_a.line(&tenant(), &sales()).await.waiting, 2);
    assert_eq!(node_b.line(&tenant(), &sales()).await.waiting, 0);
    // The positive control: the agent is a real one, offered to the first caller as soon as the line formed.
    assert!(offer_in(&at_first).is_some());
}

#[tokio::test(start_paused = true)]
async fn callers_on_both_nodes_are_offered_the_agent_in_the_order_they_joined() {
    let cluster = Cluster::new(settings(&["201"]), &[]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));

    // The order they joined in, alternating between the nodes.
    let (first, mut first_mailbox) = join(&node_b).await;
    let (second, mut second_mailbox) = join(&node_a).await;
    let (third, mut third_mailbox) = join(&node_b).await;

    let (generation, agents) =
        offer_in(&told(&mut first_mailbox).await).expect("the first is offered");
    assert_eq!(agents, vec!["201".to_owned()]);
    assert_eq!(offer_in(&told(&mut second_mailbox).await), None);
    assert_eq!(offer_in(&told(&mut third_mailbox).await), None);
    talk(&first, generation, "201", 5).await;

    // After the wrap-up the agent is the second caller's, and only theirs.
    let offers = wait_for_offers(&mut [&mut second_mailbox, &mut third_mailbox], 25).await;
    let (generation, _) = offers[0]
        .clone()
        .expect("the second is offered the agent next");
    assert_eq!(offers[1], None, "the third waits their turn: {offers:?}");
    talk(&second, generation, "201", 5).await;

    let offers = wait_for_offers(&mut [&mut third_mailbox], 25).await;
    assert!(offers[0].is_some(), "and then the third");
    third.left().await;
}

#[tokio::test(start_paused = true)]
async fn every_caller_is_told_the_place_the_one_line_gives_them() {
    let mut staffed = settings(&["201"]);
    staffed.announcements = Some(QueueAnnouncements {
        every_secs: 10,
        position: true,
        prompt: None,
    });
    // Nobody is registered, so nobody leaves the line and the positions hold still.
    let cluster = Cluster::new(staffed, &["201"]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    let (_first, mut first_mailbox) = join(&node_a).await;
    let (_second, mut second_mailbox) = join(&node_b).await;
    let (_third, mut third_mailbox) = join(&node_a).await;

    let (mut at_first, mut at_second, mut at_third) = (Vec::new(), Vec::new(), Vec::new());
    for _ in 0..11 {
        tokio::time::advance(Duration::from_secs(1)).await;
        at_first.extend(told(&mut first_mailbox).await);
        at_second.extend(told(&mut second_mailbox).await);
        at_third.extend(told(&mut third_mailbox).await);
    }
    let positions = |told: &[CallInput]| -> Vec<Option<usize>> {
        told.iter()
            .filter_map(|input| match input {
                CallInput::QueueAnnounce { position, .. } => Some(*position),
                _ => None,
            })
            .collect()
    };
    assert_eq!(positions(&at_first), vec![Some(1)], "{at_first:?}");
    assert_eq!(
        positions(&at_second),
        vec![Some(2)],
        "a caller on the other node is second in the one line, not first in a line of their own"
    );
    assert_eq!(positions(&at_third), vec![Some(3)]);
}

#[tokio::test(start_paused = true)]
async fn an_agent_whose_call_ended_on_the_other_node_is_left_alone_for_the_wrap_up() {
    let cluster = Cluster::new(settings(&["201"]), &[]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    // The first caller makes node A the owner and leaves again.
    let (starter, mut starter_mailbox) = join(&node_a).await;
    let _ = told(&mut starter_mailbox).await;
    starter.left().await;

    let (first, mut first_mailbox) = join(&node_b).await;
    let (generation, _) = offer_in(&told(&mut first_mailbox).await).expect("offered");
    let (_second, mut second_mailbox) = join(&node_b).await;
    first
        .offer_answered(generation, ExtensionId::from("201"))
        .await;
    tokio::time::advance(Duration::from_secs(3)).await;
    first.agent_call_ended(ExtensionId::from("201")).await;
    first.left().await;

    // Fifteen seconds of wrap-up from here, however long the owner takes to look again.
    let early = wait_for_offers(&mut [&mut second_mailbox], 13).await;
    assert_eq!(
        early[0], None,
        "the agent is writing up the last call: {early:?}"
    );
    let later = wait_for_offers(&mut [&mut second_mailbox], 12).await;
    assert!(later[0].is_some(), "and is offered the next caller after");
}

// ── the owner goes ─────────────────────────────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn when_the_owner_is_killed_mid_ring_the_caller_is_rejoined_with_their_wait_and_the_music_is_not_restarted()
 {
    let cluster = Cluster::new(settings(&["201", "202"]), &[]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    // Node A owns the queue; its own caller is on 201 for the whole of this.
    let (on_the_phone, mut phone_mailbox) = join(&node_a).await;
    let (generation, agents) = offer_in(&told(&mut phone_mailbox).await).expect("offered");
    assert_eq!(agents, vec!["201".to_owned()]);
    on_the_phone
        .offer_answered(generation, ExtensionId::from("201"))
        .await;
    cluster.busy.busy.lock().unwrap().push("201".to_owned());

    // A caller on node B is offered 202, which rings.
    let (waiting, mut mailbox) = join(&node_b).await;
    tokio::time::advance(Duration::from_secs(4)).await;
    let before = told(&mut mailbox).await;
    let (ringing, agents) = offer_in(&before).expect("the caller on node B is offered an agent");
    assert_eq!(agents, vec!["202".to_owned()]);
    assert_eq!(hold_music_count(&before), 1);
    assert_eq!(ringing >> 32, 1, "an offer of the first term carries it");

    // Node A is killed with the ring going.
    cluster.kill("node-a");
    let mut after = Vec::new();
    for _ in 0..60 {
        tokio::time::advance(Duration::from_secs(1)).await;
        after.extend(told(&mut mailbox).await);
        if offer_in(&after).is_some() {
            break;
        }
    }

    // The ring the dead owner started is withdrawn first, so the phone does not ring beside the new offer.
    assert_eq!(
        after.iter().position(|input| *input
            == CallInput::QueueCancelOffer {
                generation: ringing
            }),
        Some(0),
        "the old ring is withdrawn: {after:?}"
    );
    let (renewed, agents) = offer_in(&after).expect("the next owner offers the caller afresh");
    assert_eq!(agents, vec!["202".to_owned()]);
    assert_eq!(renewed >> 32, 2, "from the next term: {renewed}");
    assert_eq!(
        hold_music_count(&after),
        0,
        "the music has been playing where the caller is all along and is not started again: {after:?}"
    );
    assert_eq!(
        node_b.line(&tenant(), &sales()).await.waiting,
        1,
        "the caller is in the new owner's line"
    );
    assert!(
        node_b.line(&tenant(), &sales()).await.longest_wait_secs >= 4,
        "with the time they had already waited"
    );
    waiting.left().await;
}

#[tokio::test(start_paused = true)]
async fn the_callers_of_a_dead_owner_keep_the_order_they_joined_in_with_the_next_one() {
    let cluster = Cluster::new(settings(&["201"]), &["201"]);
    let (node_a, node_b, node_c) = (
        cluster.node("node-a"),
        cluster.node("node-b"),
        cluster.node("node-c"),
    );
    // A owns the queue. The callers on B and C joined in this order, and nobody is free yet.
    let (_owners_caller, _owners_mailbox) = join(&node_a).await;
    let (_first, mut first_mailbox) = join(&node_c).await;
    tokio::time::advance(Duration::from_secs(3)).await;
    let (_second, mut second_mailbox) = join(&node_b).await;
    tokio::time::advance(Duration::from_secs(3)).await;
    let (_third, mut third_mailbox) = join(&node_c).await;
    let _ = told(&mut first_mailbox).await;
    let _ = told(&mut second_mailbox).await;
    let _ = told(&mut third_mailbox).await;

    cluster.kill("node-a");
    // The agent comes back, to every node's directory, once the callers have moved to the next owner.
    for _ in 0..15 {
        tokio::time::advance(Duration::from_secs(1)).await;
        let _ = told(&mut first_mailbox).await;
        let _ = told(&mut second_mailbox).await;
        let _ = told(&mut third_mailbox).await;
    }
    let owner = cluster
        .leases
        .held("sales")
        .expect("somebody owns the queue now");
    assert_ne!(owner.0, "node-a", "not the dead one");
    assert_eq!(owner.1, 2, "in the next term");

    // The line is one again, and the callers are in it as they were: the longest wait is the first's.
    let line = if owner.0 == "node-b" {
        node_b.line(&tenant(), &sales()).await
    } else {
        node_c.line(&tenant(), &sales()).await
    };
    assert_eq!(line.waiting, 3, "{line:?}");
    assert!(line.longest_wait_secs >= 21, "{line:?}");
}

#[tokio::test(start_paused = true)]
async fn a_caller_who_joins_while_the_owner_is_dead_waits_for_the_lease_to_lapse_and_then_owns_the_queue()
 {
    let cluster = Cluster::new(settings(&["201"]), &[]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    let (_owners_caller, _owners_mailbox) = join(&node_a).await;
    // The owner dies without a clean stop, and its lease has not run out.
    cluster.network_down("node-a");

    let started = Instant::now();
    let (_waiting, mut mailbox) = join(&node_b).await;
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "the lease still held node A when the caller arrived"
    );
    let told_at_b = told(&mut mailbox).await;
    assert_eq!(
        hold_music_count(&told_at_b),
        1,
        "node B took the queue and holds the caller: {told_at_b:?}"
    );
    assert_eq!(
        node_b.line(&tenant(), &sales()).await.waiting,
        1,
        "in B's own line, as the dead owner's is gone"
    );
    // The agent A was ringing is still claimed, for the length of one ring; then it is B's caller's.
    let offers = wait_for_offers(&mut [&mut mailbox], 25).await;
    assert!(
        offers[0].is_some(),
        "and is offered the agent once the dead owner's ring has run out"
    );
    assert_eq!(
        cluster.leases.held("sales").map(|lease| lease.0),
        Some("node-b".to_owned())
    );
}

impl Cluster {
    /// The node cannot be reached, but its lease has not been taken from it: what the first seconds after a
    /// crash look like.
    fn network_down(&self, name: &str) {
        locked(&self.network.down).insert(name.to_owned());
        locked(&self.leases.silent).insert(name.to_owned());
    }
}

// ── messages that are not for this node ───────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_message_from_a_node_that_is_not_the_owner_or_from_an_older_term_is_refused() {
    let cluster = Cluster::new(settings(&["201"]), &["201"]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    let (_owners_caller, _owners_mailbox) = join(&node_a).await;
    let (waiting, mut mailbox) = join(&node_b).await;
    let _ = told(&mut mailbox).await;
    let origin_call = waiting.call().0;
    let push = |epoch| CallerPush {
        origin_call,
        epoch,
        input: WireInput::Announce {
            position: Some(1),
            prompt: None,
        },
    };

    // The positive control: the owner, in its term, drives the caller.
    assert_eq!(
        node_b
            .caller_push(&node("node-a"), &tenant(), &sales(), push(1))
            .await,
        Ok(())
    );
    assert!(
        told(&mut mailbox)
            .await
            .iter()
            .any(|input| matches!(input, CallInput::QueueAnnounce { .. }))
    );
    // A term that is not the caller's, a node that is not their owner, a caller that is not here: refused.
    for (from, epoch, call) in [
        ("node-a", 2, origin_call),
        ("node-c", 1, origin_call),
        ("node-a", 1, origin_call + 1000),
    ] {
        let attempt = CallerPush {
            origin_call: call,
            ..push(epoch)
        };
        assert_eq!(
            node_b
                .caller_push(&node(from), &tenant(), &sales(), attempt)
                .await,
            Err(HopError::NotOwner),
            "{from} {epoch} {call}"
        );
    }
    assert!(
        told(&mut mailbox).await.is_empty(),
        "none of them reached the call"
    );

    // And the owner's side: a node that is not the owner, and a term that is not the owner's.
    let join_request = OwnerRequest::Join {
        origin_call: 99,
        rejoin_of: None,
        waited_ms: None,
    };
    assert_eq!(
        node_b
            .owner_request(&node("node-a"), &tenant(), &sales(), join_request)
            .await,
        Err(HopError::NotOwner),
        "node B does not own the queue"
    );
    assert_eq!(
        node_a
            .owner_request(
                &node("node-b"),
                &tenant(),
                &sales(),
                OwnerRequest::Left {
                    place: Place { epoch: 7, call: 1 }
                }
            )
            .await,
        Err(HopError::NotOwner),
        "node A owns it in term 1, not 7"
    );
}

#[tokio::test(start_paused = true)]
async fn a_queue_that_does_not_exist_refuses_a_caller_on_either_node() {
    let cluster = Cluster::new(settings(&["201"]), &[]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    for queues in [&node_a, &node_b] {
        let (inputs, _mailbox) = mpsc::channel(8);
        assert!(
            queues
                .join(&tenant(), &QueueId::from("nowhere"), inputs)
                .await
                .is_err()
        );
    }
    // The control: the queue that is there takes a caller on each.
    let (_on_a, _a_mailbox) = join(&node_a).await;
    let (_on_b, _b_mailbox) = join(&node_b).await;
}

// ── a cluster that is not all there ───────────────────────────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn while_a_node_does_not_take_part_each_node_runs_its_own_line_and_the_claims_still_guard_the_agent()
 {
    let cluster = Cluster::new(settings(&["201"]), &[]);
    cluster.leases.take_part(false);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));

    let (_first, mut first_mailbox) = join(&node_a).await;
    let (_second, mut second_mailbox) = join(&node_b).await;
    let at_first = told(&mut first_mailbox).await;
    let at_second = told(&mut second_mailbox).await;

    assert_eq!(
        node_a.line(&tenant(), &sales()).await.waiting,
        1,
        "each node has its own line, as the release before this had"
    );
    assert_eq!(node_b.line(&tenant(), &sales()).await.waiting, 1);
    assert_eq!(node_a.callers_of_other_nodes(), 0);
    assert_eq!(node_b.callers_of_other_nodes(), 0);
    // The guard that release has: one agent, one ring.
    let offers = [&at_first, &at_second]
        .iter()
        .filter(|told| offer_in(told).is_some())
        .count();
    assert_eq!(offers, 1, "{at_first:?} / {at_second:?}");
    assert_eq!(
        cluster.leases.held("sales"),
        None,
        "and nobody holds a lease"
    );
}

#[tokio::test(start_paused = true)]
async fn once_every_node_takes_part_a_new_caller_joins_the_owners_line() {
    let cluster = Cluster::new(settings(&["201"]), &["201"]);
    cluster.leases.take_part(false);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    let (_on_a, _a_mailbox) = join(&node_a).await;
    cluster.leases.take_part(true);
    let (_on_b, _b_mailbox) = join(&node_b).await;
    // The caller that joined by the old way is on node A's own line; the one that joined after is in the
    // owner's, which is node B, as it was first to ask.
    assert_eq!(node_a.line(&tenant(), &sales()).await.waiting, 1);
    assert_eq!(node_b.line(&tenant(), &sales()).await.waiting, 1);
    assert_eq!(
        cluster.leases.held("sales").map(|lease| lease.0),
        Some("node-b".to_owned())
    );
}

// ── what a caller is told is the owner's, and what it owes ────────────────────────────────────

#[tokio::test(start_paused = true)]
async fn a_caller_that_waits_the_maximum_on_the_other_node_takes_the_failover_route_there() {
    let cluster = Cluster::new(settings(&["201"]), &["201"]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    let (_owners_caller, _owners_mailbox) = join(&node_a).await;
    let (waiting, mut mailbox) = join(&node_b).await;
    let _ = told(&mut mailbox).await;
    let mut after = Vec::new();
    for _ in 0..125 {
        tokio::time::advance(Duration::from_secs(1)).await;
        after.extend(told(&mut mailbox).await);
    }
    assert!(
        after.contains(&CallInput::QueueFailover {
            reason: FailoverReason::MaxWait
        }),
        "the maximum is the owner's engine's, and the failover reaches the caller on their node: {after:?}"
    );
    waiting.left().await;
}

#[tokio::test(start_paused = true)]
async fn a_node_holds_nothing_for_callers_of_another_once_they_are_gone_and_the_queue_retires() {
    let cluster = Cluster::new(settings(&["201"]), &[]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    let (first, mut first_mailbox) = join(&node_a).await;
    let (second, mut second_mailbox) = join(&node_b).await;
    assert_eq!(node_b.callers_of_other_nodes(), 1);
    let (generation, _) = offer_in(&told(&mut first_mailbox).await).expect("offered");
    let _ = told(&mut second_mailbox).await;
    talk(&first, generation, "201", 2).await;
    let offers = wait_for_offers(&mut [&mut second_mailbox], 25).await;
    let (generation, _) = offers[0].clone().expect("offered next");
    talk(&second, generation, "201", 2).await;

    // The owner's idle grace passes and it lets the queue and the lease go.
    for _ in 0..130 {
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
    }
    assert_eq!(node_a.running().await, 0, "the owner's task has retired");
    assert_eq!(node_b.running().await, 0);
    assert_eq!(
        node_b.callers_of_other_nodes(),
        0,
        "nothing left for the other node's callers"
    );
    assert_eq!(
        cluster.leases.held("sales"),
        None,
        "and the lease is let go"
    );
}

#[tokio::test(start_paused = true)]
async fn a_caller_who_hangs_up_on_the_other_node_leaves_the_owners_line() {
    let cluster = Cluster::new(settings(&["201"]), &["201"]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    let (_owners_caller, _owners_mailbox) = join(&node_a).await;
    let (waiting, mut mailbox) = join(&node_b).await;
    let _ = told(&mut mailbox).await;
    assert_eq!(node_a.line(&tenant(), &sales()).await.waiting, 2);
    waiting.left().await;
    tokio::time::advance(Duration::from_secs(1)).await;
    assert_eq!(node_a.line(&tenant(), &sales()).await.waiting, 1);
    assert_eq!(node_b.callers_of_other_nodes(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_agent_a_remote_caller_was_offered_is_the_one_the_owner_connected_them_to() {
    // Linear, two agents: the second caller, on the other node, is offered the agent the first is not.
    let cluster = Cluster::new(settings(&["201", "202"]), &[]);
    let (node_a, node_b) = (cluster.node("node-a"), cluster.node("node-b"));
    let (first, mut first_mailbox) = join(&node_a).await;
    let (second, mut second_mailbox) = join(&node_b).await;
    let first_offer = offer_in(&told(&mut first_mailbox).await).expect("offered");
    assert_eq!(first_offer.1, vec!["201".to_owned()]);
    assert_eq!(
        offer_in(&told(&mut second_mailbox).await),
        None,
        "only the front of the line is offered an agent"
    );
    // The first caller is connected to 201, and the owner turns to the caller on the other node.
    first
        .offer_answered(first_offer.0, ExtensionId::from("201"))
        .await;
    let offers = wait_for_offers(&mut [&mut second_mailbox], 3).await;
    let second_offer = offers[0]
        .clone()
        .expect("the caller on the other node is offered next");
    assert_eq!(
        second_offer.1,
        vec!["202".to_owned()],
        "not the agent that is already on the first caller's call"
    );
    second
        .offer_answered(second_offer.0, ExtensionId::from("202"))
        .await;
    let after = wait_for_offers(&mut [&mut second_mailbox], 3).await;
    assert_eq!(
        after[0], None,
        "an answered caller is not offered anything more: {after:?}"
    );
}
