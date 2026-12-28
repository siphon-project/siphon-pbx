//! The live host for the queue engine: one task per queue, driving the calls waiting in it.
//!
//! **A queue is the one thing in a flow that is not one call's state.** Several callers wait in it and
//! several agents staff it, and what happens to one caller depends on the others: who is at the front,
//! which agent is resting, whether anybody is free at all. So it cannot live inside a call's actor, and
//! it must not be a lock several actors take either — `siphon_pbx_flow::queue::QueueEngine` is a state
//! machine whose inputs are ordered, and ordered inputs are what a task with a mailbox gives you.
//!
//! So: **one task per (organisation, queue)**, owning that queue's engine, created when the first caller
//! joins and retired when the line has been empty for a while. Exactly the shape a call's actor has, one
//! level up.
//!
//! **The host drives no call.** It never sends a control verb, holds no
//! [`crate::control::CallControl`] and knows nothing about SIP. The engine answers with
//! [`QueueAction`]s, and the host turns each into a message to the mailbox of the call it names; that
//! call's own actor is the single owner of its state and is what issues the verb. The actor then reports
//! back what became of it — an offer answered, an offer that failed — so the engine's view of its agents
//! follows what really happened on the wire.
//!
//! **The clock is injected and the timers are real.** The engine has no clock: every input takes the
//! moment it happened, and every wait it asks for arrives as `QueueAction::StartTimer {after_ms}`, which
//! this host turns into a deadline on its own task. That is what makes one engine deterministic in the
//! simulator, on a logical clock, and correct here on a real one.
//!
//! **The generation counter is the guard against a misconnected caller**, and it is carried over from the
//! simulator's `apply_queue` rather than invented: the counter is bumped on both `Offer` and
//! `CancelOffer`, so an answer arriving from an offer that has since been withdrawn is recognised as
//! stale and dropped instead of being read as a caller who has left the line being connected. The other
//! half of that guard is in the call's actor, which will not report an answer for an offer it no longer
//! holds. The two are deliberately both there: the host's guard protects the queue's own bookkeeping and
//! the actor's protects the caller, and neither covers the other's window.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::cluster_busy::{Busy, ClusterBusy};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::offer_claims::OfferClaims;
use siphon_pbx_core::queue_leases::QueueLeases;
use siphon_pbx_core::queue_lines::{LineFuture, QueueLine, QueueLines};
use siphon_pbx_flow::directory::{Directory, StaticDirectory};
use siphon_pbx_flow::ids::{ExtensionId, QueueId, VoiceBotId};
use siphon_pbx_flow::queue::{
    CallKey, QueueAction, QueueAgent, QueueEngine, QueueStrategy, QueueTimerId,
};
use tokio::sync::{Mutex, mpsc};
use tokio::time::Instant;

#[cfg(test)]
use crate::queue_idle::Notice;
use crate::queue_idle::{self, Idle, Skip};

use crate::actor::{CallInput, sleep_until};
use crate::clock::Clock;

mod owner;

pub use owner::OwnershipConfig;

/// How many messages may wait for one queue's task before the sender has to wait too.
///
/// Larger than a call's own mailbox because a queue's is shared: every caller waiting in it and every
/// agent whose call ends reports here.
const MAILBOX_DEPTH: usize = 256;

/// How often a queue with callers in it looks at its agents again.
///
/// The engine wakes itself when an agent it already knows about stops resting, but it cannot know about
/// an agent who **registers** while somebody waits: nothing on the control plane says so, and the
/// directory it reads is a snapshot. Without this tick a caller who arrived while the office was
/// unstaffed would wait out the whole maximum even though somebody came back thirty seconds later.
const LOOK_AGAIN_EVERY: Duration = Duration::from_secs(2);

/// How long a snapshot of the directory is good for.
///
/// Reloaded rather than taken once, because who is free is the question the engine asks of it most and
/// the answer changes while a caller waits. A second is short enough that an agent who hangs up is
/// offered the next caller promptly, and long enough that a burst of engine inputs costs one query.
const SNAPSHOT_GOOD_FOR: Duration = Duration::from_secs(1);

/// How long an offer claim outlasts the ring it was taken for, so a claim does not lapse while the phone is
/// still ringing. The claim is let go as soon as the offer ends; this only bounds how long one outlives a
/// node that died holding it.
const CLAIM_MARGIN: Duration = Duration::from_secs(10);

/// How long a queue with nobody in it is kept before its task retires.
///
/// Not zero, and not for tidiness: the engine remembers which agents are wrapping up and which are
/// resting after an offer they did not take, and throwing that away the moment the line empties would
/// offer the next caller to an agent who is still writing up the last one. Bounded, so an idle
/// deployment holds nothing.
const IDLE_GRACE: Duration = Duration::from_secs(120);

/// Names one waiting call, process-wide.
///
/// Process-wide rather than per queue so a key is never ambiguous in a log line, and so one caller in
/// two queues could never look like two callers in one.
static NEXT_CALL_KEY: AtomicU64 = AtomicU64::new(1);

/// Which organisation's queue a task is for.
type Key = (TenantId, QueueId);

/// One queue's running task: how to reach it, and the term of the lease it runs under (`0` for a queue this
/// process runs for itself, as every queue was before one node owned each).
#[derive(Debug, Clone)]
struct Task {
    messages: mpsc::Sender<Message>,
    epoch: u64,
}

/// The queues running in this process, by organisation and queue.
type Registry = Arc<Mutex<HashMap<Key, Task>>>;

/// A directory read, once it arrives.
pub type DirectoryFuture<'a> = std::pin::Pin<
    Box<
        dyn std::future::Future<Output = Result<StaticDirectory, siphon_pbx_core::Error>>
            + Send
            + 'a,
    >,
>;

/// Reads the directory a queue's engine judges its agents by.
///
/// A trait so the host can be tested without a database, and because this is the only I/O a queue does:
/// everything else it knows comes from the calls reporting to it.
pub trait QueueDirectory: Send + Sync + 'static {
    fn load<'a>(&'a self, tenant: &'a TenantId, now: jiff::Timestamp) -> DirectoryFuture<'a>;

    /// One of `queue`'s calls was answered at `at`: `credits` (what the engine says the answer is worth to each
    /// agent) go onto the day's counts a queue that offers by percentage judges the agents' shares by. The snapshot [`QueueDirectory::load`] hands out carries
    /// it from then on ([`siphon_pbx_flow::directory::Directory::queue_answered_today`]).
    fn record_answer<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        credits: &'a [(QueueAgent, u64)],
        at: jiff::Timestamp,
    ) -> AnswerFuture<'a>;
}

/// A count written, once it is.
pub type AnswerFuture<'a> = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<(), siphon_pbx_core::Error>> + Send + 'a>,
>;

/// Reads it from Postgres, which is where an extension's registration and a queue's settings live.
#[derive(Clone)]
pub struct DatabaseDirectory {
    database: Database,
}

impl DatabaseDirectory {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl QueueDirectory for DatabaseDirectory {
    fn load<'a>(&'a self, tenant: &'a TenantId, now: jiff::Timestamp) -> DirectoryFuture<'a> {
        Box::pin(async move { siphon_pbx_core::directory::load(&self.database, tenant, now).await })
    }

    fn record_answer<'a>(
        &'a self,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        credits: &'a [(QueueAgent, u64)],
        at: jiff::Timestamp,
    ) -> AnswerFuture<'a> {
        Box::pin(async move {
            siphon_pbx_core::queue_counts::record_answer(&self.database, tenant, queue, credits, at)
                .await
        })
    }
}

/// Something that happened to a queue, delivered to its task.
#[derive(Debug)]
enum Message {
    /// A caller arrives, with the mailbox the queue reaches them on. `waited_ms` is set for a caller taken
    /// over from an owner that is gone: they keep their place and what is left of their wait.
    Join {
        call: CallKey,
        inputs: mpsc::Sender<CallInput>,
        waited_ms: Option<u64>,
        /// Told the moment the task has the caller, and dropped unspoken with the message if the task
        /// stops without reading it ([`send_join`]).
        accepted: Accepted,
    },
    /// A caller is out of the line: they hung up, pressed the breakout key, or were connected.
    Left { call: CallKey },
    /// One of the offered agents answered. `generation` is which offer, so an answer from one already
    /// withdrawn is recognised rather than read as a caller being connected.
    OfferAnswered {
        call: CallKey,
        generation: u64,
        agent: QueueAgent,
    },
    /// Nobody took the offer: every phone was busy, unreachable, or rang out.
    OfferFailed { call: CallKey, generation: u64 },
    /// An agent's queue call ended, so their wrap-up starts.
    AgentCallEnded { call: CallKey, agent: QueueAgent },
    /// Somebody asks how long the line is. Read-only: the engine's behaviour is not touched.
    Line {
        reply: tokio::sync::oneshot::Sender<QueueLine>,
    },
}

/// The task's word to a joining caller that it has them.
#[derive(Debug)]
struct Accepted(Option<tokio::sync::oneshot::Sender<()>>);

impl Accepted {
    fn accept(&mut self) {
        if let Some(sender) = self.0.take() {
            let _ = sender.send(());
        }
    }
}

/// Put a caller in a queue's task and wait until the task has them.
///
/// **A send that succeeds says only that the task's mailbox was open**, and a task that is retiring (its
/// line empty for the grace) or fenced (its lease lost) still has one for a moment after it has stopped
/// reading, so a caller sent into it would wait on hold music with no engine behind them. The task says
/// it has the caller by reading the message; one that stops without reading drops it, and that is
/// `Err` here, which every caller treats as a refused send: look again for the task that runs the queue.
async fn send_join(
    messages: &mpsc::Sender<Message>,
    call: CallKey,
    inputs: mpsc::Sender<CallInput>,
    waited_ms: Option<u64>,
) -> Result<(), ()> {
    let (accepted, taken) = tokio::sync::oneshot::channel();
    messages
        .send(Message::Join {
            call,
            inputs,
            waited_ms,
            accepted: Accepted(Some(accepted)),
        })
        .await
        .map_err(|_| ())?;
    taken.await.map_err(|_| ())
}

/// Every live queue in this process.
#[derive(Clone)]
pub struct Queues {
    live: Registry,
    source: Arc<dyn QueueDirectory>,
    clock: Arc<dyn Clock>,
    cluster: Cluster,
    /// How this process takes part in one node owning each queue. `None` for a process that is not
    /// clustered, which runs every queue itself as before.
    ownership: Option<Arc<owner::Ownership>>,
    /// Pauses a task between deciding to retire and closing its mailbox, so a test can put a join exactly
    /// there.
    #[cfg(test)]
    retire_hook: Option<Arc<RetireHook>>,
    /// Where a test reads what the tasks said of the callers nobody was rung for.
    #[cfg(test)]
    said: Option<Said>,
}

/// What the queues' tasks said, in the order they said it.
#[cfg(test)]
type Said = Arc<std::sync::Mutex<Vec<Notice>>>;

/// A test's hold on the moment a queue task has decided to retire.
#[cfg(test)]
#[derive(Default)]
struct RetireHook {
    /// Notified by the task when it has stopped, about to retire.
    reached: tokio::sync::Notify,
    /// Waited on by the task before it goes on.
    proceed: tokio::sync::Notify,
}

/// What a queue asks of the rest of the cluster before it rings an agent: whether the agent is busy
/// anywhere, and the claim that keeps two nodes from ringing the agent at once.
#[derive(Clone)]
struct Cluster {
    busy: Arc<dyn ClusterBusy>,
    claims: Arc<dyn OfferClaims>,
}

impl Cluster {
    /// A process that is not coordinating with any other: nobody is busy elsewhere and every claim is
    /// granted. What [`Queues::new`] starts from, and what a test of one queue's own behaviour wants; the
    /// server always replaces it ([`Queues::with_cluster`]).
    fn alone() -> Self {
        Self {
            busy: Arc::new(siphon_pbx_core::cluster_busy::ClusterBusySlot::default()),
            claims: Arc::new(Unclaimed),
        }
    }
}

/// Grants every claim and remembers none.
struct Unclaimed;

impl OfferClaims for Unclaimed {
    fn claim<'a>(
        &'a self,
        _: &'a TenantId,
        _: &'a str,
        _: Duration,
    ) -> siphon_pbx_core::offer_claims::ClaimFuture<'a, bool> {
        Box::pin(async { Ok(true) })
    }

    fn release<'a>(
        &'a self,
        _: &'a TenantId,
        _: &'a str,
    ) -> siphon_pbx_core::offer_claims::ClaimFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn hold<'a>(
        &'a self,
        _: &'a TenantId,
        _: &'a str,
        _: Duration,
    ) -> siphon_pbx_core::offer_claims::ClaimFuture<'a, ()> {
        Box::pin(async { Ok(()) })
    }

    fn holds<'a>(
        &'a self,
        _: &'a TenantId,
        _: &'a [String],
    ) -> siphon_pbx_core::offer_claims::ClaimFuture<'a, Vec<siphon_pbx_core::offer_claims::Hold>>
    {
        Box::pin(async { Ok(Vec::new()) })
    }
}

impl std::fmt::Debug for Queues {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.debug_struct("Queues").finish_non_exhaustive()
    }
}

impl Queues {
    pub fn new(source: Arc<dyn QueueDirectory>, clock: Arc<dyn Clock>) -> Self {
        Self {
            live: Arc::new(Mutex::new(HashMap::new())),
            source,
            clock,
            cluster: Cluster::alone(),
            ownership: None,
            #[cfg(test)]
            retire_hook: None,
            #[cfg(test)]
            said: None,
        }
    }

    /// Take part in one node owning each queue: this process asks `leases` who owns a queue, runs the engine
    /// of the queues it owns, and drives the owner's through `transport` for the callers it carries of the
    /// others. A queue is run this way only while every live member of the cluster takes part
    /// ([`QueueLeases::every_member_takes_part`]); otherwise it runs here as it did before, guarded by the
    /// agent claims.
    #[must_use]
    pub fn with_ownership(mut self, config: OwnershipConfig) -> Self {
        self.ownership = Some(Arc::new(owner::Ownership::new(config)));
        self
    }

    /// Coordinate with the other nodes of the cluster: `busy` says whether an agent is on a call or
    /// wrapping up anywhere, and `claims` is the one-statement claim two nodes race for before ringing the
    /// same agent. Without this a queue judges its agents by what this process alone knows, which is right
    /// for one node and wrong for several.
    #[must_use]
    pub fn with_cluster(
        mut self,
        busy: Arc<dyn ClusterBusy>,
        claims: Arc<dyn OfferClaims>,
    ) -> Self {
        self.cluster = Cluster { busy, claims };
        self
    }

    /// How many queues are running. For the leak test: a deployment whose lines are all empty holds
    /// nothing after the idle grace.
    pub async fn running(&self) -> usize {
        self.live.lock().await.len()
    }

    /// Put a call in `queue`, reaching it on `inputs`.
    ///
    /// Answers with the handle the call's actor speaks to that queue through. The queue's own actions —
    /// hold music, the first offer, the maximum-wait timer — arrive on `inputs` rather than here: this
    /// returns as soon as the task has the caller.
    ///
    /// Fails when the queue is not one of the organisation's, or when the directory cannot be read.
    /// Both end the call as a flow error at the queue block, which is right: a caller put in no line at
    /// all would wait for ever with nothing driving them.
    pub async fn join(
        &self,
        tenant: &TenantId,
        queue: &QueueId,
        inputs: mpsc::Sender<CallInput>,
    ) -> Result<Waiting, siphon_pbx_core::Error> {
        self.enter(tenant, queue, inputs, None).await
    }

    /// A call that already holds a place in a queue joins another, known to it by the same key.
    ///
    /// **The key is what lets a queue recognise a caller it already has**: a voice bot agent that transfers
    /// its caller into the queue the bot is an agent of is the same call, and a queue that took it for a
    /// stranger could not refuse it ([`siphon_pbx_flow::queue::QueueEngine::would_loop`]). A different queue
    /// has never seen the key, so for it the join is an ordinary one.
    pub async fn rejoin(
        &self,
        tenant: &TenantId,
        queue: &QueueId,
        inputs: mpsc::Sender<CallInput>,
        held: &Waiting,
    ) -> Result<Waiting, siphon_pbx_core::Error> {
        self.enter(tenant, queue, inputs, Some(held)).await
    }

    /// Where a caller goes in: the owner's engine when the queue has one owner, this process's own otherwise.
    async fn enter(
        &self,
        tenant: &TenantId,
        queue: &QueueId,
        inputs: mpsc::Sender<CallInput>,
        held: Option<&Waiting>,
    ) -> Result<Waiting, siphon_pbx_core::Error> {
        if let Some(ownership) = self.ownership_in_use().await {
            return self
                .join_attended(&ownership, tenant, queue, inputs, held)
                .await;
        }
        let call = held.map_or_else(
            || CallKey(NEXT_CALL_KEY.fetch_add(1, Ordering::Relaxed)),
            |held| held.call,
        );
        self.join_as(tenant, queue, inputs, call).await
    }

    async fn join_as(
        &self,
        tenant: &TenantId,
        queue: &QueueId,
        inputs: mpsc::Sender<CallInput>,
        call: CallKey,
    ) -> Result<Waiting, siphon_pbx_core::Error> {
        // Twice, because a task that is retiring takes itself out of the registry only after it has
        // stopped reading its mailbox: a sender that was in the map a moment ago can refuse. The second
        // attempt is against a task this join started itself, so it cannot refuse the same way.
        for attempt in 0..2u8 {
            let messages = self.task_for(tenant, queue, None).await?.messages;
            if send_join(&messages, call, inputs.clone(), None)
                .await
                .is_ok()
            {
                return Ok(Waiting {
                    call,
                    queue: queue.clone(),
                    route: Route::Direct(messages),
                });
            }
            tracing::debug!(
                organisation = %tenant,
                queue = queue.as_str(),
                attempt,
                "the queue's task was retiring as a caller joined it; starting it again"
            );
            // Only the task that refused: another join may already have put a running one there.
            let mut live = self.live.lock().await;
            let key = (tenant.clone(), queue.clone());
            if live
                .get(&key)
                .is_some_and(|task| task.messages.same_channel(&messages))
            {
                live.remove(&key);
            }
        }
        Err(siphon_pbx_core::Error::Invalid(format!(
            "queue {queue} could not be reached"
        )))
    }

    /// Whether a caller could join `queue` now, read from the organisation's directory as it is at this moment
    /// and not as the call saw it when it started: `Ok(None)` for a queue that does not exist, and otherwise
    /// whether it lets a caller in ([`siphon_pbx_flow::queue::admits`]).
    ///
    /// For the one who must know before taking a caller off whatever has them (a voice bot's transfer), so a
    /// queue that would turn them away is refused with the caller still where they were. A join that follows
    /// can still lose a race (the last agent leaves), and the queue answers that with its own failover.
    pub async fn admission(
        &self,
        tenant: &TenantId,
        queue: &QueueId,
    ) -> Result<Option<bool>, siphon_pbx_core::Error> {
        let snapshot = self.source.load(tenant, self.clock.now()).await?;
        Ok(snapshot
            .queue(queue)
            .map(|settings| siphon_pbx_flow::queue::admits(queue, settings, &snapshot)))
    }

    /// The task for one queue, started if it is not running.
    ///
    /// `epoch` is the term of the lease the task is to run under: `None` for a queue this process runs for
    /// itself. A task already running under another term is not the one asked for and is replaced, so a caller
    /// is never put in an engine whose lease is not the owner's now.
    async fn task_for(
        &self,
        tenant: &TenantId,
        queue: &QueueId,
        epoch: Option<u64>,
    ) -> Result<Task, siphon_pbx_core::Error> {
        let key = (tenant.clone(), queue.clone());
        // Read before the lock is taken, so nothing is awaited while it is held.
        let now = self.clock.now();
        let snapshot = self.source.load(tenant, now).await?;
        let Some(settings) = snapshot.queue(queue).cloned() else {
            return Err(siphon_pbx_core::Error::NotFound("queue"));
        };
        let mut live = self.live.lock().await;
        if let Some(task) = live.get(&key)
            && epoch.is_none_or(|epoch| task.epoch == epoch)
        {
            return Ok(task.clone());
        }
        let (messages, mailbox) = mpsc::channel(MAILBOX_DEPTH);
        let handle = Task {
            messages: messages.clone(),
            epoch: epoch.unwrap_or(0),
        };
        live.insert(key, handle.clone());
        // The settings are taken once, as the task starts, and the callers already waiting keep them: a
        // line somebody joined under one maximum wait is not re-timed under another halfway through. A
        // change an administrator makes is picked up the next time the queue's task starts.
        let task = QueueTask {
            engine: QueueEngine::new(queue.clone(), settings),
            tenant: tenant.clone(),
            queue: queue.clone(),
            callers: BTreeMap::new(),
            joined: BTreeMap::new(),
            timers: BTreeMap::new(),
            // A generation names an offer and nothing else may be mistaken for it, so a term's offers are
            // numbered from the term: an answer to an offer a previous owner made is never this owner's.
            offer: epoch.unwrap_or(0) << 32,
            epoch: epoch.unwrap_or(0),
            lease: epoch.and_then(|_| self.ownership.as_ref().map(|ownership| ownership.lease())),
            next_renewal: epoch.map(|_| Instant::now() + owner::LEASE_RENEW_EVERY),
            lease_renewed: Instant::now(),
            source: Arc::clone(&self.source),
            clock: Arc::clone(&self.clock),
            cluster: self.cluster.clone(),
            held: BTreeMap::new(),
            snapshot: Arc::new(snapshot),
            snapshot_at: Instant::now(),
            snapshot_stale: false,
            look_again_at: None,
            idle_since: Some(Instant::now()),
            idle: Idle::default(),
            #[cfg(test)]
            retire_hook: self.retire_hook.clone(),
            #[cfg(test)]
            said: self.said.clone(),
        };
        tokio::spawn(run(task, mailbox, messages, Arc::clone(&self.live)));
        Ok(handle)
    }
}

/// How long a task may take to say how long its line is. It answers from memory between two engine inputs,
/// so this is only ever reached by a task that has stopped answering for itself.
const LINE_DEADLINE: Duration = Duration::from_secs(2);

impl QueueLines for Queues {
    /// `queue`'s line on this node: read from the running engine, never changing it. A queue this node is not
    /// running (nobody has joined it lately, or its task retired because the line was empty) has an empty
    /// line, which is the truth. A task that does not answer is said so, and read as empty: this answers a
    /// bot's question and must not hold it up.
    fn line<'a>(&'a self, tenant: &'a TenantId, queue: &'a QueueId) -> LineFuture<'a> {
        Box::pin(async move {
            let Some(messages) = self
                .live
                .lock()
                .await
                .get(&(tenant.clone(), queue.clone()))
                .map(|task| task.messages.clone())
            else {
                return QueueLine::default();
            };
            let (reply, answer) = tokio::sync::oneshot::channel();
            if messages.send(Message::Line { reply }).await.is_err() {
                // The task retired as it was asked, which it does only with nobody in the line.
                return QueueLine::default();
            }
            match tokio::time::timeout(LINE_DEADLINE, answer).await {
                Ok(Ok(line)) => line,
                Ok(Err(_)) => QueueLine::default(),
                Err(_) => {
                    tracing::error!(
                        organisation = %tenant,
                        queue = queue.as_str(),
                        "a queue's task did not say how long its line is in time; reading it as empty"
                    );
                    QueueLine::default()
                }
            }
        })
    }
}

/// One call's place in one queue: what that call's actor speaks to the queue through.
#[derive(Debug, Clone)]
pub struct Waiting {
    call: CallKey,
    queue: QueueId,
    route: Route,
}

/// How a call's reports reach the engine that has it.
#[derive(Debug, Clone)]
enum Route {
    /// To the task of a queue this process runs for itself.
    Direct(mpsc::Sender<Message>),
    /// Through the call's attendant, which keeps it in the owner's engine wherever that is and re-joins it
    /// to the next owner if this one goes ([`owner`]). `place` is where the caller is in that engine now.
    Attended {
        commands: mpsc::Sender<owner::Command>,
        place: Arc<std::sync::Mutex<siphon_pbx_core::queue_hop::Place>>,
    },
}

/// What a call's actor reports about its place in the line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Report {
    OfferAnswered { generation: u64, agent: QueueAgent },
    OfferFailed { generation: u64 },
    AgentCallEnded { agent: QueueAgent },
    Left,
}

impl Waiting {
    /// The key the queue knows this caller by, for a log line.
    pub fn call(&self) -> CallKey {
        self.call
    }

    /// The queue this handle is the caller's place in.
    pub fn queue(&self) -> &QueueId {
        &self.queue
    }

    /// Where the owner's engine has this caller, for a caller whose queue has one owner.
    fn place(&self) -> Option<siphon_pbx_core::queue_hop::Place> {
        match &self.route {
            Route::Direct(_) => None,
            Route::Attended { place, .. } => Some(
                *place
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner),
            ),
        }
    }

    /// One of the offered agents answered, and the caller is being joined to them.
    pub async fn offer_answered(&self, generation: u64, agent: impl Into<QueueAgent>) {
        self.report(Report::OfferAnswered {
            generation,
            agent: agent.into(),
        })
        .await;
    }

    /// Nobody took the offer.
    pub async fn offer_failed(&self, generation: u64) {
        self.report(Report::OfferFailed { generation }).await;
    }

    /// The caller is out of the line.
    pub async fn left(&self) {
        self.report(Report::Left).await;
    }

    /// The call this caller was connected to has ended, so the agent's wrap-up starts.
    pub async fn agent_call_ended(&self, agent: impl Into<QueueAgent>) {
        self.report(Report::AgentCallEnded {
            agent: agent.into(),
        })
        .await;
    }

    /// A queue whose task has retired hears nothing, and that is not the call's problem: a task retires
    /// only once its line is empty and nothing is timed, so there is nothing left for it to act on.
    async fn report(&self, report: Report) {
        let sent = match &self.route {
            Route::Direct(messages) => {
                let call = self.call;
                let message = match report {
                    Report::OfferAnswered { generation, agent } => Message::OfferAnswered {
                        call,
                        generation,
                        agent,
                    },
                    Report::OfferFailed { generation } => Message::OfferFailed { call, generation },
                    Report::AgentCallEnded { agent } => Message::AgentCallEnded { call, agent },
                    Report::Left => Message::Left { call },
                };
                messages.send(message).await.is_ok()
            }
            Route::Attended { commands, .. } => {
                commands.send(owner::Command::Report(report)).await.is_ok()
            }
        };
        if !sent {
            tracing::debug!(
                queue = self.queue.as_str(),
                call = self.call.0,
                "the queue's task has retired; there is nothing left for it to be told"
            );
        }
    }
}

/// One queue, with its engine, its callers and its timers.
struct QueueTask {
    engine: QueueEngine,
    tenant: TenantId,
    queue: QueueId,
    /// The mailbox of each caller waiting in this queue.
    callers: BTreeMap<CallKey, mpsc::Sender<CallInput>>,
    /// When each caller joined, for how long the longest has waited. Kept only for the callers the engine
    /// still has in the line ([`Self::settle`]), so it drains with the line.
    joined: BTreeMap<CallKey, Instant>,
    /// Every timer the engine has asked for and not cancelled, by when it is due.
    timers: BTreeMap<QueueTimerId, Instant>,
    /// Which offer is live. Bumped on every offer **and** every withdrawal, so anything arriving from a
    /// withdrawn offer carries a generation that is no longer this one.
    offer: u64,
    /// The term of the lease this task runs under; `0` for a queue this process runs for itself.
    epoch: u64,
    /// How the lease is kept, for a queue this process owns.
    lease: Option<owner::LeaseKeeper>,
    /// When the lease is next to be renewed.
    next_renewal: Option<Instant>,
    /// When the lease was last renewed: how long a database that will not answer has been tolerated.
    lease_renewed: Instant,
    source: Arc<dyn QueueDirectory>,
    clock: Arc<dyn Clock>,
    cluster: Cluster,
    /// The agents this queue holds an offer claim on, by the caller they were offered to.
    held: BTreeMap<CallKey, Vec<ExtensionId>>,
    snapshot: Arc<StaticDirectory>,
    snapshot_at: Instant,
    /// Whether the snapshot is to be read again before it is used, whatever its age: an answer has just been
    /// counted and the next choice must see it.
    snapshot_stale: bool,
    /// When to look at the agents again, while anybody is waiting.
    look_again_at: Option<Instant>,
    /// Since when the line has been empty with nothing timed.
    idle_since: Option<Instant>,
    /// What has been said of the callers nobody is being rung for.
    idle: Idle,
    #[cfg(test)]
    retire_hook: Option<Arc<RetireHook>>,
    #[cfg(test)]
    said: Option<Said>,
}

impl QueueTask {
    /// The directory, reloaded when the one in hand is stale.
    ///
    /// A read that fails keeps the snapshot it had rather than failing the queue: the alternative is
    /// every waiting caller losing their place because a connection was busy, and a snapshot a second
    /// or two old still says who is registered.
    async fn directory(&mut self) -> Arc<StaticDirectory> {
        if self.snapshot_at.elapsed() < SNAPSHOT_GOOD_FOR && !self.snapshot_stale {
            return Arc::clone(&self.snapshot);
        }
        match self.source.load(&self.tenant, self.clock.now()).await {
            Ok(fresh) => {
                self.snapshot = Arc::new(fresh);
                self.snapshot_at = Instant::now();
                self.snapshot_stale = false;
            }
            Err(error) => tracing::warn!(
                organisation = %self.tenant,
                queue = self.queue.as_str(),
                %error,
                "a queue could not read who is staffing it; judging its agents by the snapshot it has"
            ),
        }
        Arc::clone(&self.snapshot)
    }

    /// Count an agent's answer, if this queue offers by percentage, and have the next choice see it.
    ///
    /// **Counted when the agent answers, for a phone and a bot alike**, which is the one place the live queue
    /// learns of it (`Message::OfferAnswered`): never when the call ends, which a bot with several calls at once
    /// would lag behind its share until, and which a bot with no wrap-up has no moment for. It is done before the
    /// engine is told, so the choice for the caller behind this one is made on counts that include this answer.
    /// A write that fails is logged with the queue and the agent and the call carries on: the caller is already
    /// connected to the agent, and a count that is one short corrects itself over the day's calls.
    async fn count_answer(&mut self, agent: &QueueAgent, directory: &StaticDirectory) {
        if self.engine.settings().strategy != QueueStrategy::Weighted {
            return;
        }
        let credits = self.engine.answer_credits(agent, directory);
        match self
            .source
            .record_answer(&self.tenant, &self.queue, &credits, self.clock.now())
            .await
        {
            Ok(()) => self.snapshot_stale = true,
            Err(error) => tracing::error!(
                organisation = %self.tenant,
                queue = self.queue.as_str(),
                agent = agent.as_str(),
                %error,
                "a queue could not count an agent's answer; its percentages will be one call short"
            ),
        }
    }

    /// Carry out what the engine asked for: tell each caller it names what to do.
    ///
    /// **A caller whose actor has gone is taken out of the line here**, which is why this is a loop over
    /// batches rather than over one. A call's actor always says it is leaving — `leave_the_queue` is the
    /// last thing it does — so the only way a mailbox is closed with the caller still in the line is a
    /// task that was aborted, at shutdown. Leaving them there costs the callers *behind* them: the engine
    /// offers only the front of the line, so a caller nobody can reach holds the line up until their
    /// maximum wait runs out, which may be two hours. Taking them out produces actions of its own — the
    /// next caller's offer — which is what the second pass carries out.
    async fn carry_out(&mut self, actions: Vec<QueueAction>) {
        let mut pending = actions;
        while !pending.is_empty() {
            let batch = std::mem::take(&mut pending);
            let mut gone: Vec<CallKey> = Vec::new();
            let mut unclaimed: Vec<CallKey> = Vec::new();
            self.carry_out_once(batch, &mut gone, &mut unclaimed).await;
            for call in gone {
                self.release_claims(call).await;
                let directory = self.directory().await;
                let now = self.clock.now();
                pending.extend(self.engine.leave(call, now, directory.as_ref()));
            }
            // **An offer no agent could be rung for is an offer that failed**, which is what the engine
            // already knows how to continue from: it rests those agents for the retry pause and offers the
            // next ones per the strategy, so a caller whose first agent is busy elsewhere is not left
            // waiting on one nobody will ring.
            for call in unclaimed {
                let directory = self.directory().await;
                let now = self.clock.now();
                pending.extend(self.engine.offer_failed(call, now, directory.as_ref()));
            }
        }
        self.say_why_nobody_is_offered().await;
        self.settle();
    }

    /// Say, when it is news, why the caller at the front of the line is being rung for by nobody.
    async fn say_why_nobody_is_offered(&mut self) {
        let directory = self.directory().await;
        let now = self.clock.now();
        let Some((call, reasons)) = self.engine.front_unoffered(now, directory.as_ref()) else {
            return;
        };
        let waited = self
            .joined
            .get(&call)
            .map_or(Duration::ZERO, Instant::elapsed);
        let ring_secs = u64::from(self.engine.settings().agent_ring_secs);
        for notice in self.idle.notices(call, &reasons, now, waited, ring_secs) {
            queue_idle::say(&notice, &self.tenant, &self.queue, call, waited);
            #[cfg(test)]
            if let Some(said) = &self.said {
                said.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(notice);
            }
        }
    }

    /// Which of `agents` this queue may ring for `call`, claiming each of them.
    ///
    /// An agent is skipped when they are on a call or wrapping up anywhere in the cluster, or when another
    /// node holds the claim on them. **When the other nodes cannot be asked the agents are offered anyway**
    /// and the nodes are named in a warning: refusing would leave callers waiting on an outage that has
    /// nothing to do with them, and the claim, which every node reaches through the one database, is what
    /// still keeps two nodes from ringing one agent. A claim that cannot be made at all (the database is
    /// down) offers too, with an error: a queue that rang nobody would be the worse failure.
    async fn claim_agents(&mut self, call: CallKey, agents: Vec<ExtensionId>) -> Vec<ExtensionId> {
        let names: Vec<String> = agents
            .iter()
            .map(|agent| agent.as_str().to_owned())
            .collect();
        let report = self.cluster.busy.busy(&self.tenant, &names).await;
        if !report.unreachable.is_empty() {
            tracing::warn!(
                organisation = %self.tenant,
                queue = self.queue.as_str(),
                call = call.0,
                unreachable = ?report.unreachable,
                "nodes of the cluster could not be asked which agents are on a call; offering anyway, \
                 with the offer claim as the guard against ringing an agent twice"
            );
        }
        let ttl =
            Duration::from_secs(u64::from(self.engine.settings().agent_ring_secs)) + CLAIM_MARGIN;
        let mut offerable = Vec::new();
        for agent in agents {
            if let Some(busy) = report.busy.get(agent.as_str()) {
                let skip = match busy {
                    Busy::OnCall { call, node } => Skip::OnCall {
                        call: call.clone(),
                        node: node.clone(),
                    },
                    Busy::Offered(until) | Busy::WrapUp(until) => Skip::Held { until: *until },
                };
                // Said when it is news, not on every retry: see [`Idle::skip`].
                if self.idle.skip(call, agent.as_str(), skip) {
                    tracing::info!(
                        organisation = %self.tenant,
                        queue = self.queue.as_str(),
                        call = call.0,
                        agent = agent.as_str(),
                        ?busy,
                        "an agent is busy elsewhere in the cluster; not offered the caller"
                    );
                }
                continue;
            }
            match self
                .cluster
                .claims
                .claim(&self.tenant, agent.as_str(), ttl)
                .await
            {
                Ok(true) => offerable.push(agent),
                Ok(false) => {
                    if self.idle.skip(call, agent.as_str(), Skip::Claimed) {
                        tracing::info!(
                            organisation = %self.tenant,
                            queue = self.queue.as_str(),
                            call = call.0,
                            agent = agent.as_str(),
                            "another node is already ringing this agent; not offered the caller"
                        );
                    }
                }
                Err(error) => {
                    tracing::error!(
                        organisation = %self.tenant,
                        queue = self.queue.as_str(),
                        call = call.0,
                        agent = agent.as_str(),
                        %error,
                        "the offer claim could not be taken; offering the agent without it"
                    );
                    offerable.push(agent);
                }
            }
        }
        if !offerable.is_empty() {
            self.held.insert(call, offerable.clone());
        }
        offerable
    }

    /// Let go of the claims held for `call`'s offer: it was answered, refused, withdrawn, or the caller left.
    async fn release_claims(&mut self, call: CallKey) {
        let Some(agents) = self.held.remove(&call) else {
            return;
        };
        for agent in agents {
            if let Err(error) = self
                .cluster
                .claims
                .release(&self.tenant, agent.as_str())
                .await
            {
                // The claim lapses by itself at its expiry, so this costs the agent a short wait and no more.
                tracing::error!(
                    organisation = %self.tenant,
                    queue = self.queue.as_str(),
                    agent = agent.as_str(),
                    %error,
                    "an offer claim could not be released; it lapses on its own"
                );
            }
        }
    }

    /// An agent's queue call ended: hold them for the queue's wrap-up where every node can see it, since
    /// only this node's engine knows to leave them alone.
    async fn hold_for_wrap_up(&self, agent: &ExtensionId) {
        let wrap_up = Duration::from_secs(u64::from(self.engine.settings().wrap_up_secs));
        if wrap_up.is_zero() {
            return;
        }
        if let Err(error) = self
            .cluster
            .claims
            .hold(&self.tenant, agent.as_str(), wrap_up)
            .await
        {
            tracing::error!(
                organisation = %self.tenant,
                queue = self.queue.as_str(),
                agent = agent.as_str(),
                %error,
                "an agent's wrap-up could not be recorded for the other nodes"
            );
        }
    }

    /// One batch of actions, collecting the callers whose mailbox is closed and the callers whose offer no
    /// agent could be rung for.
    async fn carry_out_once(
        &mut self,
        actions: Vec<QueueAction>,
        gone: &mut Vec<CallKey>,
        unclaimed: &mut Vec<CallKey>,
    ) {
        let ring_ms = u64::from(self.engine.settings().agent_ring_secs) * 1000;
        for action in actions {
            match action {
                QueueAction::StartHoldMusic { call, prompt } => {
                    self.tell(call, CallInput::QueueHoldMusic { prompt }, gone)
                        .await;
                }
                QueueAction::Announce {
                    call,
                    position,
                    prompt,
                } => {
                    self.tell(call, CallInput::QueueAnnounce { position, prompt }, gone)
                        .await;
                }
                QueueAction::Offer { call, agents } => {
                    // Phones are claimed so two nodes never ring one. A voice bot is not rung and needs no
                    // claim: the one place its maximum is judged is the shared count of its calls, which
                    // the call's actor takes a place on when it starts the bot's session.
                    let (bots, phones): (Vec<QueueAgent>, Vec<QueueAgent>) = agents
                        .into_iter()
                        .partition(|agent| matches!(agent, QueueAgent::Bot(_)));
                    let phones = phones
                        .into_iter()
                        .filter_map(|agent| match agent {
                            QueueAgent::Extension(extension) => Some(extension),
                            QueueAgent::Bot(_) => None,
                        })
                        .collect();
                    let phones = self.claim_agents(call, phones).await;
                    let bots: Vec<(VoiceBotId, Option<u32>)> = bots
                        .into_iter()
                        .filter_map(|agent| match agent {
                            QueueAgent::Bot(bot) => {
                                let most = self
                                    .engine
                                    .settings()
                                    .members
                                    .iter()
                                    .find(|member| member.agent.bot() == Some(&bot))
                                    .and_then(|member| member.max_concurrent);
                                Some((bot, most))
                            }
                            QueueAgent::Extension(_) => None,
                        })
                        .collect();
                    if phones.is_empty() && bots.is_empty() {
                        unclaimed.push(call);
                        continue;
                    }
                    self.idle.offered(call);
                    self.offer += 1;
                    let generation = self.offer;
                    tracing::info!(
                        organisation = %self.tenant,
                        queue = self.queue.as_str(),
                        call = call.0,
                        generation,
                        agents = phones.len() + bots.len(),
                        "offering the caller at the front of the queue to its free agents"
                    );
                    self.tell(
                        call,
                        CallInput::QueueOffer {
                            generation,
                            agents: phones,
                            bots,
                            ring_ms,
                        },
                        gone,
                    )
                    .await;
                }
                QueueAction::CancelOffer { call } => {
                    self.release_claims(call).await;
                    // The generation being withdrawn is the one that is live; bumping after naming it
                    // is what makes anything still to come from it stale.
                    let generation = self.offer;
                    self.offer += 1;
                    self.tell(call, CallInput::QueueCancelOffer { generation }, gone)
                        .await;
                }
                // **Nothing to send, because the joining has already happened.** The caller's actor rang
                // the agents with `dial {on_answer: "bridge"}`, so the phone that answered was bridged
                // onto the caller by siphon-sip itself the moment it picked up — which is also what told
                // this queue the offer was answered. There is no second act of connecting them, and a
                // verb here would be one the caller does not need. What is left is the bookkeeping.
                QueueAction::Connect { call, agent } => {
                    self.release_claims(call).await;
                    tracing::info!(
                        organisation = %self.tenant,
                        queue = self.queue.as_str(),
                        call = call.0,
                        agent = agent.as_str(),
                        "a queued caller is connected to an agent"
                    );
                    self.callers.remove(&call);
                }
                QueueAction::Failover { call, reason } => {
                    self.release_claims(call).await;
                    tracing::info!(
                        organisation = %self.tenant,
                        queue = self.queue.as_str(),
                        call = call.0,
                        %reason,
                        "a queued caller leaves through the queue block's failover route"
                    );
                    self.tell(call, CallInput::QueueFailover { reason }, gone)
                        .await;
                    self.callers.remove(&call);
                }
                QueueAction::StartTimer { timer, after_ms } => {
                    self.timers
                        .insert(timer, Instant::now() + Duration::from_millis(after_ms));
                }
                QueueAction::CancelTimer { timer } => {
                    self.timers.remove(&timer);
                }
            }
        }
    }

    /// Send one caller something, noting them as gone if their mailbox is closed.
    async fn tell(&mut self, call: CallKey, input: CallInput, gone: &mut Vec<CallKey>) {
        let Some(mailbox) = self.callers.get(&call) else {
            tracing::debug!(
                queue = self.queue.as_str(),
                call = call.0,
                ?input,
                "a queue action names a caller this queue no longer holds"
            );
            return;
        };
        if mailbox.send(input).await.is_err() {
            // The call is over and its actor went without saying so, which is the one way a caller could
            // be left in a line nothing takes them out of. See [`Self::carry_out`].
            tracing::warn!(
                queue = self.queue.as_str(),
                call = call.0,
                "a queued call's actor has gone without leaving the queue; taking the caller out of the \
                 line so the callers behind them are not held up"
            );
            self.callers.remove(&call);
            gone.push(call);
        }
    }

    /// Keep the two things the loop waits on up to date: when to look at the agents again, and since
    /// when there has been nothing at all to do.
    fn settle(&mut self) {
        let waiting = self.engine.waiting();
        self.joined.retain(|call, _| waiting.contains(call));
        self.idle.forget(&waiting);
        if waiting.is_empty() {
            self.look_again_at = None;
            if self.timers.is_empty() {
                let _ = self.idle_since.get_or_insert_with(Instant::now);
            } else {
                self.idle_since = None;
            }
        } else {
            self.idle_since = None;
            let _ = self
                .look_again_at
                .get_or_insert_with(|| Instant::now() + LOOK_AGAIN_EVERY);
        }
    }

    /// How many callers are in the line and how long the first to join has waited.
    fn line(&self) -> QueueLine {
        let waiting = self.engine.waiting();
        let longest = waiting
            .iter()
            .filter_map(|call| self.joined.get(call))
            .map(|joined| joined.elapsed().as_secs())
            .max()
            .unwrap_or(0);
        QueueLine {
            waiting: u32::try_from(waiting.len()).unwrap_or(u32::MAX),
            longest_wait_secs: longest,
        }
    }

    /// The timer that is due first, if any.
    fn next_timer(&self) -> Option<Instant> {
        self.timers.values().min().copied()
    }

    /// The timer due at or before `now`, taken out of the set.
    fn take_due(&mut self, now: Instant) -> Option<QueueTimerId> {
        let due = self
            .timers
            .iter()
            .find(|(_, deadline)| **deadline <= now)
            .map(|(timer, _)| *timer)?;
        self.timers.remove(&due);
        Some(due)
    }
}

/// Drive one queue until its line has been empty long enough to retire it.
async fn run(
    mut task: QueueTask,
    mut mailbox: mpsc::Receiver<Message>,
    own: mpsc::Sender<Message>,
    registry: Registry,
) {
    let key = (task.tenant.clone(), task.queue.clone());
    tracing::debug!(
        organisation = %task.tenant,
        queue = task.queue.as_str(),
        epoch = task.epoch,
        "a queue is running"
    );
    let mut fenced = false;
    loop {
        let retire_at = task.idle_since.map(|since| since + IDLE_GRACE);
        tokio::select! {
            message = mailbox.recv() => {
                let Some(message) = message else { break };
                let mut message = message;
                // The caller is told they are in before anything slow is done on their behalf.
                if let Message::Join { accepted, .. } = &mut message {
                    accepted.accept();
                }
                // A question about the line is answered from what the task holds, without reading the
                // directory or touching the engine.
                if let Message::Line { reply } = message {
                    let _ = reply.send(task.line());
                    continue;
                }
                let directory = task.directory().await;
                let now = task.clock.now();
                let actions = match message {
                    Message::Join { call, inputs, waited_ms, .. } => {
                        task.callers.insert(call, inputs);
                        // A caller taken over from an owner that is gone has been waiting since before this
                        // task heard of them.
                        let joined = waited_ms
                            .and_then(|waited| Instant::now().checked_sub(Duration::from_millis(waited)))
                            .unwrap_or_else(Instant::now);
                        task.joined.insert(call, joined);
                        task.idle_since = None;
                        let actions = match waited_ms {
                            Some(waited) => {
                                task.engine.join_resumed(call, now, directory.as_ref(), waited)
                            }
                            None => task.engine.join(call, now, directory.as_ref()),
                        };
                        tracing::info!(
                            organisation = %task.tenant,
                            queue = task.queue.as_str(),
                            call = call.0,
                            waiting = task.engine.waiting().len(),
                            "a caller joined the queue"
                        );
                        actions
                    }
                    Message::Left { call } => {
                        task.callers.remove(&call);
                        task.release_claims(call).await;
                        task.engine.leave(call, now, directory.as_ref())
                    }
                    Message::OfferAnswered { call, generation, agent } => {
                        if generation != task.offer {
                            // The whole point of the counter. The offer this answer belongs to was
                            // withdrawn — the caller's wait ran out, or they pressed the breakout key —
                            // so the engine must not be told that a caller it no longer has is talking
                            // to an agent, and the next caller in the line must not be held up by it.
                            tracing::warn!(
                                organisation = %task.tenant,
                                queue = task.queue.as_str(),
                                call = call.0,
                                agent = agent.as_str(),
                                generation,
                                live = task.offer,
                                "an agent answered an offer this queue had already withdrawn; it is \
                                 not recorded as the queued caller being connected"
                            );
                            continue;
                        }
                        task.release_claims(call).await;
                        task.count_answer(&agent, directory.as_ref()).await;
                        // Read again if the count just went up, so the next caller's choice sees it.
                        let directory = task.directory().await;
                        task.engine.offer_answered(call, agent, now, directory.as_ref())
                    }
                    Message::OfferFailed { call, generation } => {
                        if generation != task.offer {
                            tracing::debug!(
                                queue = task.queue.as_str(),
                                call = call.0,
                                generation,
                                live = task.offer,
                                "an offer this queue had already withdrawn reports that it failed"
                            );
                            continue;
                        }
                        task.release_claims(call).await;
                        task.engine.offer_failed(call, now, directory.as_ref())
                    }
                    Message::AgentCallEnded { call, agent } => {
                        // Only a phone wraps up, and only a phone is held for the other nodes to see.
                        if let QueueAgent::Extension(extension) = &agent {
                            task.hold_for_wrap_up(extension).await;
                        }
                        task.engine
                            .agent_call_ended(&agent, call, now, directory.as_ref())
                    }
                    // Answered above, before the directory was read.
                    Message::Line { .. } => continue,
                };
                task.carry_out(actions).await;
            }
            () = sleep_until(task.next_timer()) => {
                let Some(timer) = task.take_due(Instant::now()) else { continue };
                let directory = task.directory().await;
                let now = task.clock.now();
                let actions = task.engine.timer_fired(timer, now, directory.as_ref());
                task.carry_out(actions).await;
            }
            // Somebody may have registered since the line formed, which nothing on the control plane
            // says. See [`LOOK_AGAIN_EVERY`].
            () = sleep_until(task.look_again_at) => {
                task.look_again_at = Some(Instant::now() + LOOK_AGAIN_EVERY);
                let directory = task.directory().await;
                let now = task.clock.now();
                let actions = task.engine.agents_changed(now, directory.as_ref());
                task.carry_out(actions).await;
            }
            () = sleep_until(task.next_renewal) => {
                if !task.keep_the_lease().await {
                    fenced = true;
                    break;
                }
            }
            () = sleep_until(retire_at) => break,
        }
    }
    #[cfg(test)]
    if let Some(hook) = task.retire_hook.clone() {
        hook.reached.notify_one();
        hook.proceed.notified().await;
    }
    // Shut the door before looking behind it: from here every send is refused, so what is in the mailbox
    // now is all there will ever be.
    mailbox.close();
    while let Ok(message) = mailbox.try_recv() {
        match message {
            // Dropped with the message, which is what tells the joiner to look for another task. Not
            // served here: the handle they would hold names this mailbox, which is closed.
            Message::Join { call, .. } => {
                if fenced {
                    tracing::error!(
                        organisation = %task.tenant,
                        queue = task.queue.as_str(),
                        epoch = task.epoch,
                        call = call.0,
                        "a caller joined a queue as it lost its lease; they are sent to the current owner"
                    );
                } else {
                    tracing::debug!(
                        organisation = %task.tenant,
                        queue = task.queue.as_str(),
                        call = call.0,
                        "a caller joined a queue as its task retired; they are put in a new one"
                    );
                }
            }
            // Nobody is in the line, so there is nothing for these to act on; a question is read as empty.
            other => tracing::debug!(
                organisation = %task.tenant,
                queue = task.queue.as_str(),
                message = ?other,
                "a retiring queue dropped a message for a line that is empty"
            ),
        }
    }
    // Let go of the lease first and leave the registry after, so a caller arriving in between finds the lease
    // free and a task of its own to start, rather than this one that is going.
    if fenced {
        tracing::error!(
            organisation = %task.tenant,
            queue = task.queue.as_str(),
            epoch = task.epoch,
            waiting = task.engine.waiting().len(),
            "a queue lost its lease and stops; the callers in it are re-joined to the new owner"
        );
    } else {
        task.give_up_the_lease().await;
    }
    // Out of the registry only if the sender there is still this task's: a join that raced the retire
    // may already have put a newer task's sender in its place, and removing that would leave the
    // callers of a running queue unreachable.
    let mut live = registry.lock().await;
    if live
        .get(&key)
        .is_some_and(|task| task.messages.same_channel(&own))
    {
        live.remove(&key);
    }
    drop(live);
    drop(mailbox);
    tracing::debug!(
        organisation = %task.tenant,
        queue = task.queue.as_str(),
        "a queue with nobody in it has retired"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_pbx_flow::directory::ExtensionState;
    use siphon_pbx_flow::ids::PromptId;
    use siphon_pbx_flow::queue::{
        FailoverReason, QueueAnnouncements, QueueMember, QueueSettings, QueueStrategy,
    };

    const TENANT: &str = "0b6c3f5e-2a4d-4e0f-9a4b-1c2d3e4f5a6b";

    /// Hands out a directory a test can change while a queue is running, which is what lets an agent
    /// turn up mid-wait: nothing on the control plane says one has, so the only way a queue can find
    /// out is by reading again.
    struct FakeDirectory {
        directory: std::sync::Mutex<StaticDirectory>,
        reads: AtomicU64,
        /// Every answer the queue counted, in order.
        answers: std::sync::Mutex<Vec<(QueueId, QueueAgent)>>,
    }

    impl FakeDirectory {
        fn new(directory: StaticDirectory) -> Self {
            Self {
                directory: std::sync::Mutex::new(directory),
                reads: AtomicU64::new(0),
                answers: std::sync::Mutex::new(Vec::new()),
            }
        }

        /// Change what the next read answers.
        fn change(&self, change: impl FnOnce(StaticDirectory) -> StaticDirectory) {
            let mut held = self
                .directory
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *held = change(held.clone());
        }
    }

    impl QueueDirectory for FakeDirectory {
        fn load<'a>(&'a self, _tenant: &'a TenantId, _now: jiff::Timestamp) -> DirectoryFuture<'a> {
            self.reads.fetch_add(1, Ordering::Relaxed);
            let directory = self
                .directory
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            Box::pin(async move { Ok(directory) })
        }

        /// What the database does: one more answer for the agent today, seen by every read after it.
        fn record_answer<'a>(
            &'a self,
            _tenant: &'a TenantId,
            queue: &'a QueueId,
            credits: &'a [(QueueAgent, u64)],
            _at: jiff::Timestamp,
        ) -> AnswerFuture<'a> {
            for (agent, added) in credits {
                self.answers
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((queue.clone(), agent.clone()));
                let (queue, agent, added) = (queue.clone(), agent.clone(), *added);
                self.change(move |directory| {
                    let answered = directory.queue_answered_today(&queue, &agent);
                    directory.with_queue_answered_today(queue, agent, answered + added)
                });
            }
            Box::pin(async { Ok(()) })
        }
    }

    /// A clock that moves with the test's own, which is what the engine needs rather than a convenience.
    ///
    /// **A frozen clock makes a queue stand still and it does not look like it.** Every rest the engine
    /// keeps is a timestamp — an agent rested until `now + the retry pause`, an agent wrapping up until
    /// `now + the wrap-up` — and it compares them against the `now` it is handed. Fed the same instant
    /// for ever, an agent who was rested a second ago is still resting, so the recheck the engine asks
    /// for finds nobody free, asks for another, and the caller waits out the maximum while a free phone
    /// sits there. Written down because it cost a test: the stale-answer case below needs a second offer
    /// to the same agent, and with a fixed clock there never was one.
    struct TickingClock {
        base: jiff::Timestamp,
        origin: Instant,
    }

    impl TickingClock {
        /// Built inside the runtime, so `Instant::now()` is the test's paused clock.
        fn new() -> Self {
            Self {
                base: "2026-10-06T09:00:00Z"
                    .parse()
                    .unwrap_or(jiff::Timestamp::UNIX_EPOCH),
                origin: Instant::now(),
            }
        }
    }

    impl Clock for TickingClock {
        fn now(&self) -> jiff::Timestamp {
            let elapsed = i64::try_from(self.origin.elapsed().as_millis()).unwrap_or(i64::MAX);
            self.base
                .checked_add(jiff::SignedDuration::from_millis(elapsed))
                .unwrap_or(self.base)
        }
    }

    fn settings(strategy: QueueStrategy, members: &[&str]) -> QueueSettings {
        QueueSettings {
            name: "Sales".to_owned(),
            strategy,
            max_wait_secs: 60,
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

    /// A deployment with one queue, whose members are registered unless `away` names them.
    fn a_queue(settings: QueueSettings, away: &[&str]) -> (Arc<Queues>, Arc<FakeDirectory>) {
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
        let source = Arc::new(FakeDirectory::new(directory));
        let queues = Arc::new(Queues::new(
            Arc::clone(&source) as Arc<dyn QueueDirectory>,
            Arc::new(TickingClock::new()),
        ));
        (queues, source)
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

    fn tenant() -> TenantId {
        TenantId::new(TENANT)
    }

    /// The generation of the offer in `told`, if there is one.
    fn offered(told: &[CallInput]) -> Option<(u64, Vec<String>)> {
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

    #[tokio::test(start_paused = true)]
    async fn a_caller_joining_is_told_to_play_hold_music_and_to_ring_the_free_agents() {
        let (queues, _) = a_queue(settings(QueueStrategy::RingAll, &["201", "202"]), &[]);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let told = told(&mut mailbox).await;
        assert!(
            told.contains(&CallInput::QueueHoldMusic {
                prompt: PromptId::from("hold")
            }),
            "{told:?}"
        );
        let (generation, agents) = offered(&told).expect("an offer");
        assert_eq!(generation, 1);
        assert_eq!(agents, vec!["201".to_owned(), "202".to_owned()]);
        // The ring is the queue's own, so a caller is not rung at an agent for longer than the queue
        // says. Carried per offer because that is the only place the actor can read it.
        assert!(
            told.iter().any(|input| matches!(
                input,
                CallInput::QueueOffer {
                    ring_ms: 20_000,
                    ..
                }
            )),
            "{told:?}"
        );
        waiting.left().await;
    }

    /// The line a queue reports is its own callers and how long the first of them has waited, read from the
    /// running engine and changing as callers come and go; a queue nobody is in reports an empty line. Counts and
    /// durations only.
    #[tokio::test(start_paused = true)]
    async fn a_queue_reports_how_many_wait_in_it_and_how_long_the_first_has() {
        use siphon_pbx_core::queue_lines::{QueueLine, QueueLines};
        // Nobody registered, so nobody is offered a caller and every caller stays in the line.
        let (queues, _) = a_queue(settings(QueueStrategy::Linear, &["201"]), &["201"]);
        let sales = QueueId::from("sales");
        assert_eq!(
            queues.line(&tenant(), &sales).await,
            QueueLine::default(),
            "a queue nobody has joined has an empty line"
        );
        let (first_inputs, mut first_mailbox) = mpsc::channel(32);
        let first = queues
            .join(&tenant(), &sales, first_inputs)
            .await
            .expect("the first joins");
        let _ = told(&mut first_mailbox).await;
        tokio::time::advance(Duration::from_secs(10)).await;
        let (second_inputs, mut second_mailbox) = mpsc::channel(32);
        let second = queues
            .join(&tenant(), &sales, second_inputs)
            .await
            .expect("the second joins");
        let _ = told(&mut second_mailbox).await;
        tokio::time::advance(Duration::from_secs(5)).await;
        let line = queues.line(&tenant(), &sales).await;
        assert_eq!(line.waiting, 2);
        assert!(
            (15..=16).contains(&line.longest_wait_secs),
            "the first has waited 15 s and the line says {}",
            line.longest_wait_secs
        );
        // The first leaves: the second, who has waited 5 s, is now the longest.
        first.left().await;
        let line = queues.line(&tenant(), &sales).await;
        assert_eq!(line.waiting, 1);
        assert!(
            (5..=6).contains(&line.longest_wait_secs),
            "{}",
            line.longest_wait_secs
        );
        // Another organisation's queue of the same id is not this one's line.
        assert_eq!(
            queues
                .line(
                    &TenantId::new("22222222-2222-2222-2222-222222222222"),
                    &sales
                )
                .await,
            QueueLine::default()
        );
        second.left().await;
        assert_eq!(queues.line(&tenant(), &sales).await, QueueLine::default());
    }

    #[tokio::test(start_paused = true)]
    async fn nobody_registered_leaves_the_caller_waiting_and_rings_nobody() {
        // `join_when_empty` is true, so the caller is admitted — and must not be offered to an agent
        // whose phone is not registered, because a dial at one reaches nothing.
        let (queues, _) = a_queue(settings(QueueStrategy::Linear, &["201"]), &["201"]);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let told = told(&mut mailbox).await;
        assert_eq!(offered(&told), None, "{told:?}");
        assert!(
            told.contains(&CallInput::QueueHoldMusic {
                prompt: PromptId::from("hold")
            }),
            "the caller still waits with hold music: {told:?}"
        );
        waiting.left().await;
    }

    /// The caller's wait runs out while an agent's phone is ringing: the offer is withdrawn first and
    /// the failover follows, in that order, on the one mailbox.
    ///
    /// **The order is the whole assertion.** The actor stops the phones when it is told to withdraw the
    /// offer, and it may only take the failover port once that has been settled; a failover delivered
    /// first would be a caller leaving the line with the agents still ringing, which is the fault this
    /// feature exists to not have.
    #[tokio::test(start_paused = true)]
    async fn a_wait_that_runs_out_withdraws_the_offer_before_the_failover() {
        let mut settings = settings(QueueStrategy::Linear, &["201"]);
        settings.max_wait_secs = 30;
        // Longer than the wait, so the ring is still under way when the maximum passes. That is the
        // race, and a ring shorter than the wait would never produce it.
        settings.agent_ring_secs = 120;
        let (queues, _) = a_queue(settings, &[]);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let _waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let joined = told(&mut mailbox).await;
        let (generation, _) = offered(&joined).expect("an offer");

        tokio::time::advance(Duration::from_secs(31)).await;
        let after = told(&mut mailbox).await;
        let order: Vec<&CallInput> = after
            .iter()
            .filter(|input| {
                matches!(
                    input,
                    CallInput::QueueCancelOffer { .. } | CallInput::QueueFailover { .. }
                )
            })
            .collect();
        assert_eq!(
            order,
            vec![
                &CallInput::QueueCancelOffer { generation },
                &CallInput::QueueFailover {
                    reason: FailoverReason::MaxWait
                },
            ],
            "the offer is withdrawn before the caller leaves: {after:?}"
        );
    }

    /// An agent answering an offer the queue has already withdrawn is not recorded as the caller being
    /// connected — and the proof is that the same report **is** acted on when it carries the live
    /// generation.
    ///
    /// **The shape is the whole of why the counter exists, and the obvious shape does not need it.** When
    /// the caller leaves the line the engine has already taken the waiter out, so `offer_answered` finds
    /// nothing and the engine drops a late answer by itself — a test of that passes with this guard
    /// deleted, which is how a decorative guard gets written. What the engine cannot tell apart is **two
    /// offers for the same caller to the same agent**: a ring that times out, the agent rested and then
    /// offered again. The engine checks the waiter's current offer and that agent is in it, so a late
    /// answer from the first ring is accepted against the second — and the caller is recorded as
    /// connected to an agent whose phone was CANCELled and is sitting idle. Only the generation
    /// distinguishes them, which is measured here by deleting the check and watching this fail.
    ///
    /// The caller is still in the line afterwards, and the maximum wait is what proves it: a caller the
    /// queue had recorded as connected is out of the line and never hears from it again.
    #[tokio::test(start_paused = true)]
    async fn an_answer_from_a_withdrawn_offer_is_dropped_while_a_live_one_connects() {
        let mut twice_offered = settings(QueueStrategy::Linear, &["201"]);
        twice_offered.max_wait_secs = 60;
        twice_offered.agent_ring_secs = 20;
        twice_offered.agent_retry_secs = 1;
        let (queues, _) = a_queue(twice_offered, &[]);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let (first_offer, _) = offered(&told(&mut mailbox).await).expect("the first offer");

        // The ring times out and the offer is withdrawn. Two advances rather than one, because the rest
        // the engine asks for is timed from the moment the host carries it out: a single jump past both
        // would set the recheck a second after the jump, not during it.
        tokio::time::advance(Duration::from_secs(21)).await;
        let withdrawn = told(&mut mailbox).await;
        assert!(
            withdrawn.contains(&CallInput::QueueCancelOffer {
                generation: first_offer
            }),
            "the ring timed out, so the offer is withdrawn: {withdrawn:?}"
        );

        // The agent's second of rest passes and the same caller is offered to the same agent again.
        tokio::time::advance(Duration::from_secs(2)).await;
        let (second_offer, agents) = offered(&told(&mut mailbox).await).expect("the second offer");
        assert_eq!(agents, vec!["201".to_owned()]);
        assert_ne!(first_offer, second_offer);

        // The phone of the FIRST ring answers, late. Nothing but the generation says which ring it
        // belongs to: the agent is the second ring's agent too.
        waiting
            .offer_answered(first_offer, ExtensionId::from("201"))
            .await;
        let _ = told(&mut mailbox).await;
        tokio::time::advance(Duration::from_secs(60)).await;
        let after = told(&mut mailbox).await;
        assert!(
            after.contains(&CallInput::QueueFailover {
                reason: FailoverReason::MaxWait
            }),
            "the caller was still in the line, so the stale answer was not taken for a connection: \
             {after:?}"
        );

        // The control: the same report, carrying the generation of the offer that is live, really does
        // connect. A second caller joining afterwards is offered 202 and not 201, because 201 is on a
        // call — which is only true if the answer was acted on.
        let (queues, _) = a_queue(settings(QueueStrategy::Linear, &["201", "202"]), &[]);
        let (first, mut first_mailbox) = mpsc::channel(32);
        let answering = queues
            .join(&tenant(), &QueueId::from("sales"), first)
            .await
            .expect("the caller joins");
        let (live, agents) = offered(&told(&mut first_mailbox).await).expect("an offer");
        assert_eq!(agents, vec!["201".to_owned()]);
        answering
            .offer_answered(live, ExtensionId::from("201"))
            .await;
        let (second, mut second_mailbox) = mpsc::channel(32);
        let next = queues
            .join(&tenant(), &QueueId::from("sales"), second)
            .await
            .expect("the caller joins");
        assert_eq!(
            offered(&told(&mut second_mailbox).await).map(|(_, agents)| agents),
            Some(vec!["202".to_owned()]),
            "201 is talking to the first caller, so the next caller gets 202"
        );
        next.left().await;
    }

    /// An offer nobody takes rests that agent and the next one is tried, with no caller left waiting on
    /// a phone that has stopped ringing.
    #[tokio::test(start_paused = true)]
    async fn an_offer_that_fails_moves_on_to_the_next_agent() {
        let (queues, _) = a_queue(settings(QueueStrategy::Linear, &["201", "202"]), &[]);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let (generation, agents) = offered(&told(&mut mailbox).await).expect("an offer");
        assert_eq!(agents, vec!["201".to_owned()]);
        waiting.offer_failed(generation).await;
        assert_eq!(
            offered(&told(&mut mailbox).await).map(|(_, agents)| agents),
            Some(vec!["202".to_owned()])
        );
        waiting.left().await;
    }

    #[tokio::test(start_paused = true)]
    async fn admission_says_whether_a_caller_could_join_a_queue_and_none_for_one_that_is_not_there()
    {
        let mut closed = settings(QueueStrategy::Linear, &["201"]);
        closed.join_when_empty = false;
        // Nobody staffs it: refused. The positive control is the same queue with its member registered.
        let (queues, _) = a_queue(closed.clone(), &["201"]);
        assert_eq!(
            queues
                .admission(&tenant(), &QueueId::from("sales"))
                .await
                .expect("read"),
            Some(false)
        );
        let (queues, _) = a_queue(closed, &[]);
        assert_eq!(
            queues
                .admission(&tenant(), &QueueId::from("sales"))
                .await
                .expect("read"),
            Some(true)
        );
        // A queue that lets callers wait with nobody there admits them whoever is away.
        let (queues, _) = a_queue(settings(QueueStrategy::Linear, &["201"]), &["201"]);
        assert_eq!(
            queues
                .admission(&tenant(), &QueueId::from("sales"))
                .await
                .expect("read"),
            Some(true)
        );
        assert_eq!(
            queues
                .admission(&tenant(), &QueueId::from("other"))
                .await
                .expect("read"),
            None
        );
    }

    /// A caller the queue admits with nobody staffing it is sent straight to the failover route when the
    /// queue says so, rather than waiting out the maximum.
    #[tokio::test(start_paused = true)]
    async fn a_queue_nobody_staffs_turns_the_caller_away_at_once_when_configured_to() {
        let mut closed = settings(QueueStrategy::Linear, &["201"]);
        closed.join_when_empty = false;
        let (queues, _) = a_queue(closed, &["201"]);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let _waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        assert_eq!(
            told(&mut mailbox).await,
            vec![CallInput::QueueFailover {
                reason: FailoverReason::Empty
            }]
        );
    }

    /// An announcement reaches the caller with the place it could not speak carried beside the prompt,
    /// so the call's own log can record it.
    #[tokio::test(start_paused = true)]
    async fn an_announcement_carries_its_prompt_and_the_callers_place() {
        let mut announcing = settings(QueueStrategy::Linear, &["201"]);
        announcing.announcements = Some(QueueAnnouncements {
            every_secs: 10,
            position: true,
            prompt: Some(PromptId::from("thanks")),
        });
        // Nobody free, so the caller stays at the front long enough to be announced to.
        let (queues, _) = a_queue(announcing, &["201"]);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let _waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let _ = told(&mut mailbox).await;
        tokio::time::advance(Duration::from_secs(11)).await;
        assert!(
            told(&mut mailbox)
                .await
                .contains(&CallInput::QueueAnnounce {
                    position: Some(1),
                    prompt: Some(PromptId::from("thanks")),
                })
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_queue_that_does_not_exist_refuses_the_join() {
        let (queues, _) = a_queue(settings(QueueStrategy::Linear, &["201"]), &[]);
        let (inputs, _mailbox) = mpsc::channel(32);
        let error = queues
            .join(&tenant(), &QueueId::from("support"), inputs)
            .await
            .expect_err("no such queue");
        assert!(
            matches!(error, siphon_pbx_core::Error::NotFound(_)),
            "{error}"
        );
    }

    /// A queue nobody is waiting in retires, and the process holds nothing for it afterwards.
    ///
    /// The steady-state leak test this crate asks of every per-call store, one level up.
    #[tokio::test(start_paused = true)]
    async fn an_empty_queue_retires_and_the_process_holds_nothing() {
        let (queues, _) = a_queue(settings(QueueStrategy::Linear, &["201"]), &[]);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let _ = told(&mut mailbox).await;
        assert_eq!(queues.running().await, 1);
        waiting.left().await;
        // Drained first, so the task has really taken the caller out of the line before time moves: the
        // idle grace is counted from the moment the line emptied, and advancing before that is processed
        // would start it after the advance rather than before it.
        let _ = told(&mut mailbox).await;
        // Past the idle grace, with nothing timed: the task goes and takes its registry entry with it.
        tokio::time::advance(IDLE_GRACE + Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            queues.running().await,
            0,
            "a deployment with every line empty holds no queue"
        );
    }

    /// **A voice bot agent is offered the caller as a bot, not as a phone**: the offer names the bot and its
    /// maximum, rings nobody, claims no extension, and the bot's call ending leaves the engine holding nothing,
    /// with no wrap-up rest afterwards. The control is a phone member of the same queue, offered as ever.
    #[tokio::test(start_paused = true)]
    async fn a_voice_bot_agent_is_offered_the_caller_as_a_bot_and_the_queue_drains() {
        let bot = siphon_pbx_flow::ids::VoiceBotId::from("front-desk");
        let mut with_a_bot = settings(QueueStrategy::Linear, &[]);
        with_a_bot.members = vec![QueueMember::bot(bot.clone(), 1, Some(2))];
        let (queues, source) = a_queue(with_a_bot, &[]);
        source.change(|directory| directory.with_voice_bot(bot.clone()));
        let (inputs, mut mailbox) = mpsc::channel(32);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let told_first = told(&mut mailbox).await;
        let Some((generation, bots)) = told_first.iter().find_map(|input| match input {
            CallInput::QueueOffer {
                generation,
                agents,
                bots,
                ..
            } => {
                assert!(
                    agents.is_empty(),
                    "a bot is not a phone to ring: {agents:?}"
                );
                Some((*generation, bots.clone()))
            }
            _ => None,
        }) else {
            panic!("expected an offer: {told_first:?}");
        };
        assert_eq!(bots, vec![(bot.clone(), Some(2))]);

        waiting.offer_answered(generation, bot.clone()).await;
        let _ = told(&mut mailbox).await;
        waiting.agent_call_ended(bot.clone()).await;
        // A bot has no wrap-up, so the next caller is offered it at once.
        let (second, mut second_mailbox) = mpsc::channel(32);
        let next = queues
            .join(&tenant(), &QueueId::from("sales"), second)
            .await
            .expect("the caller joins");
        let told_second = told(&mut second_mailbox).await;
        assert!(
            told_second.iter().any(|input| matches!(
                input,
                CallInput::QueueOffer { bots, .. } if bots.len() == 1
            )),
            "the bot is free again with no rest: {told_second:?}"
        );
        next.left().await;
        waiting.left().await;
        let _ = told(&mut mailbox).await;
        let _ = told(&mut second_mailbox).await;
        tokio::time::advance(IDLE_GRACE + Duration::from_secs(5)).await;
        tokio::task::yield_now().await;
        assert_eq!(queues.running().await, 0, "the host holds nothing");
    }

    /// The agents a caller was offered, as text, or none.
    fn offered_to(told: &[CallInput]) -> Vec<String> {
        offered(told).map(|(_, agents)| agents).unwrap_or_default()
    }

    /// The bots a caller was offered.
    fn offered_bots(told: &[CallInput]) -> Vec<String> {
        told.iter()
            .find_map(|input| match input {
                CallInput::QueueOffer { bots, .. } => Some(
                    bots.iter()
                        .map(|(bot, _)| bot.as_str().to_owned())
                        .collect(),
                ),
                _ => None,
            })
            .unwrap_or_default()
    }

    /// A queue that offers by percentage counts each answer where the choice reads it, so the next caller goes
    /// to whoever is now furthest below their share, and a queue that does not offer that way counts nothing.
    ///
    /// Two voice bots, which have no wrap-up: the second caller joins the instant the first call ends, inside
    /// the second the snapshot is good for, so it is the count's invalidation of the snapshot that makes the
    /// second caller see the first one's answer. The control is the same two bots in a queue that offers in
    /// order: it records no answer and offers the first bot again.
    #[tokio::test(start_paused = true)]
    async fn a_weighted_queue_counts_each_answer_and_the_next_caller_sees_it_at_once() {
        let first = siphon_pbx_flow::ids::VoiceBotId::from("bot-first");
        let second = siphon_pbx_flow::ids::VoiceBotId::from("bot-second");
        let two_bots = |strategy: QueueStrategy| {
            let mut queue = settings(strategy, &[]);
            queue.members = vec![
                QueueMember::bot(first.clone(), 1, None).with_weight(50),
                QueueMember::bot(second.clone(), 1, None).with_weight(50),
            ];
            queue
        };

        let (queues, source) = a_queue(two_bots(QueueStrategy::Weighted), &[]);
        source.change(|directory| {
            directory
                .with_voice_bot(first.clone())
                .with_voice_bot(second.clone())
        });
        let (inputs, mut mailbox) = mpsc::channel(32);
        let one = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let told_one = told(&mut mailbox).await;
        assert_eq!(offered_bots(&told_one), vec!["bot-first".to_owned()]);
        let (generation, _) = offered(&told_one).expect("an offer");
        one.offer_answered(generation, first.clone()).await;
        let _ = told(&mut mailbox).await;
        one.agent_call_ended(first.clone()).await;
        let (inputs, mut mailbox) = mpsc::channel(32);
        let two = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let told_two = told(&mut mailbox).await;
        assert_eq!(
            offered_bots(&told_two),
            vec!["bot-second".to_owned()],
            "the first bot has answered one and the second none, so the second is next: {told_two:?}"
        );
        assert_eq!(
            source
                .answers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            vec![(QueueId::from("sales"), QueueAgent::Bot(first.clone()))]
        );
        two.left().await;

        // The control: offered in order, the same two bots, the same calls, and nothing is counted.
        let (queues, source) = a_queue(two_bots(QueueStrategy::Linear), &[]);
        source.change(|directory| {
            directory
                .with_voice_bot(first.clone())
                .with_voice_bot(second.clone())
        });
        let (inputs, mut mailbox) = mpsc::channel(32);
        let one = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let told_one = told(&mut mailbox).await;
        let (generation, _) = offered(&told_one).expect("an offer");
        one.offer_answered(generation, first.clone()).await;
        let _ = told(&mut mailbox).await;
        one.agent_call_ended(first.clone()).await;
        let (inputs, mut mailbox) = mpsc::channel(32);
        let two = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        assert_eq!(
            offered_bots(&told(&mut mailbox).await),
            vec!["bot-first".to_owned()]
        );
        assert!(
            source
                .answers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .is_empty(),
            "a queue that does not offer by percentage counts nothing"
        );
        two.left().await;
    }

    /// The same for a phone, which is counted when it answers and not when its call ends (the wrap-up that
    /// follows is only the engine's own rest), and a caller whose offer was withdrawn is not counted at all.
    #[tokio::test(start_paused = true)]
    async fn a_weighted_queue_counts_a_phones_answer_and_not_an_offer_that_was_withdrawn() {
        let (queues, source) = a_queue(settings(QueueStrategy::Weighted, &["201", "202"]), &[]);
        let answers = || {
            source
                .answers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        };
        let (inputs, mut mailbox) = mpsc::channel(32);
        let one = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let told_one = told(&mut mailbox).await;
        assert_eq!(offered_to(&told_one), vec!["201".to_owned()]);
        let (generation, _) = offered(&told_one).expect("an offer");
        // An answer to an offer that is not the live one is counted for nobody.
        one.offer_answered(generation + 5, ExtensionId::from("202"))
            .await;
        let _ = told(&mut mailbox).await;
        assert!(answers().is_empty(), "a stale answer counts nothing");
        // The live answer is counted, once, under the phone.
        one.offer_answered(generation, ExtensionId::from("201"))
            .await;
        let _ = told(&mut mailbox).await;
        assert_eq!(
            answers(),
            vec![(
                QueueId::from("sales"),
                QueueAgent::Extension(ExtensionId::from("201"))
            )]
        );
        // The call ends, the wrap-up passes, and the next caller is offered the phone with no answers.
        one.agent_call_ended(ExtensionId::from("201")).await;
        tokio::time::advance(Duration::from_secs(20)).await;
        let (inputs, mut mailbox) = mpsc::channel(32);
        let two = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        assert_eq!(
            offered_to(&told(&mut mailbox).await),
            vec!["202".to_owned()]
        );
        assert_eq!(answers().len(), 1, "the call ending counted nothing more");
        two.left().await;
    }

    /// A caller whose actor has gone is taken out of the line, so the caller behind them is offered an
    /// agent instead of waiting out a maximum behind somebody nothing can reach.
    ///
    /// The only way this happens is a call task that was aborted — every ordinary ending leaves the queue
    /// — but the cost is borne by the *other* callers, which is what makes it worth handling rather than
    /// leaving to the maximum wait.
    #[tokio::test(start_paused = true)]
    async fn a_caller_whose_call_has_gone_stops_holding_the_line_up() {
        // One agent, so only the front of the line can be offered anybody: the second caller being
        // offered is possible only once the first is out of the way. The maximum wait is two hours,
        // which is what the caller behind would otherwise be waiting.
        let mut long_wait = settings(QueueStrategy::Linear, &["201"]);
        long_wait.max_wait_secs = 7200;
        long_wait.agent_ring_secs = 5;
        long_wait.agent_retry_secs = 1;
        let (queues, _) = a_queue(long_wait, &[]);
        let (first, mut first_mailbox) = mpsc::channel(32);
        let _abandoned = queues
            .join(&tenant(), &QueueId::from("sales"), first)
            .await
            .expect("the first caller joins");
        assert!(
            offered(&told(&mut first_mailbox).await).is_some(),
            "the first caller is at the front and is offered the agent"
        );
        let (second, mut second_mailbox) = mpsc::channel(32);
        let behind = queues
            .join(&tenant(), &QueueId::from("sales"), second)
            .await
            .expect("the second caller joins");
        assert_eq!(
            offered(&told(&mut second_mailbox).await),
            None,
            "the second caller waits behind the first"
        );

        // The first caller's actor goes without saying so, which is what an aborted task looks like.
        drop(first_mailbox);
        // A closed mailbox is noticed when something is sent to it, and the ring timing out is the next
        // thing the queue sends that caller. Two advances with a drain between them, because the rest
        // the agent takes is timed from the moment the host carries it out: jumping past both at once
        // would put the recheck after the jump rather than inside it.
        tokio::time::advance(Duration::from_secs(6)).await;
        let _ = told(&mut second_mailbox).await;
        tokio::time::advance(Duration::from_secs(2)).await;
        assert_eq!(
            offered(&told(&mut second_mailbox).await).map(|(_, agents)| agents),
            Some(vec!["201".to_owned()]),
            "the caller behind is offered the agent once the abandoned caller is out of the line"
        );
        behind.left().await;
    }

    /// A caller joining a queue whose task has just retired gets a new one rather than an error.
    #[tokio::test(start_paused = true)]
    async fn a_queue_whose_task_retired_is_started_again_by_the_next_caller() {
        let (queues, _) = a_queue(settings(QueueStrategy::Linear, &["201"]), &[]);
        let (first, mut first_mailbox) = mpsc::channel(32);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), first)
            .await
            .expect("the caller joins");
        let _ = told(&mut first_mailbox).await;
        waiting.left().await;
        let _ = told(&mut first_mailbox).await;
        tokio::time::advance(IDLE_GRACE + Duration::from_secs(5)).await;
        tokio::task::yield_now().await;

        let (second, mut second_mailbox) = mpsc::channel(32);
        let again = queues
            .join(&tenant(), &QueueId::from("sales"), second)
            .await
            .expect("the next caller joins a queue that had retired");
        assert!(offered(&told(&mut second_mailbox).await).is_some());
        again.left().await;
    }

    /// A lease table of one node that is the owner of every queue.
    struct ThisNodeOwnsEverything;

    impl ThisNodeOwnsEverything {
        fn lease() -> siphon_pbx_core::queue_leases::Lease {
            siphon_pbx_core::queue_leases::Lease {
                owner: siphon_pbx_core::instances::NodeId::parse("node-a").expect("a node id"),
                epoch: 1,
                mine: true,
            }
        }
    }

    impl QueueLeases for ThisNodeOwnsEverything {
        fn acquire<'a>(
            &'a self,
            _: &'a TenantId,
            _: &'a QueueId,
            _: Duration,
        ) -> siphon_pbx_core::queue_leases::LeaseFuture<
            'a,
            Option<siphon_pbx_core::queue_leases::Lease>,
        > {
            Box::pin(async { Ok(Some(Self::lease())) })
        }

        fn renew<'a>(
            &'a self,
            _: &'a TenantId,
            _: &'a QueueId,
            _: u64,
            _: Duration,
        ) -> siphon_pbx_core::queue_leases::LeaseFuture<'a, bool> {
            Box::pin(async { Ok(true) })
        }

        fn release<'a>(
            &'a self,
            _: &'a TenantId,
            _: &'a QueueId,
            _: u64,
        ) -> siphon_pbx_core::queue_leases::LeaseFuture<'a, ()> {
            Box::pin(async { Ok(()) })
        }

        fn current<'a>(
            &'a self,
            _: &'a TenantId,
            _: &'a QueueId,
        ) -> siphon_pbx_core::queue_leases::LeaseFuture<
            'a,
            Option<siphon_pbx_core::queue_leases::Lease>,
        > {
            Box::pin(async { Ok(Some(Self::lease())) })
        }

        fn every_member_takes_part(&self) -> siphon_pbx_core::queue_leases::LeaseFuture<'_, bool> {
            Box::pin(async { Ok(true) })
        }
    }

    /// A cluster of one: nothing is ever sent to another node.
    struct NoOtherNode;

    impl siphon_pbx_core::queue_hop::QueueTransport for NoOtherNode {
        fn ask_owner<'a>(
            &'a self,
            _: &'a siphon_pbx_core::instances::NodeId,
            _: &'a TenantId,
            _: &'a QueueId,
            _: siphon_pbx_core::queue_hop::OwnerRequest,
        ) -> siphon_pbx_core::queue_hop::HopFuture<
            'a,
            Option<siphon_pbx_core::queue_hop::JoinGranted>,
        > {
            Box::pin(async { Err(siphon_pbx_core::queue_hop::HopError::NotOwner) })
        }

        fn push_to_caller<'a>(
            &'a self,
            _: &'a siphon_pbx_core::instances::NodeId,
            _: &'a TenantId,
            _: &'a QueueId,
            _: siphon_pbx_core::queue_hop::CallerPush,
        ) -> siphon_pbx_core::queue_hop::HopFuture<'a, ()> {
            Box::pin(async { Err(siphon_pbx_core::queue_hop::HopError::NotOwner) })
        }
    }

    /// A queue whose line has emptied, parked at the moment its task has decided to retire.
    async fn a_queue_about_to_retire(owned: bool) -> (Arc<Queues>, Arc<RetireHook>) {
        let (queues, _) = a_queue(settings(QueueStrategy::Linear, &["201"]), &[]);
        let hook = Arc::new(RetireHook::default());
        let mut queues = Arc::into_inner(queues).expect("nobody else holds the queues yet");
        queues.retire_hook = Some(Arc::clone(&hook));
        if owned {
            queues = queues.with_ownership(OwnershipConfig {
                leases: Arc::new(ThisNodeOwnsEverything),
                transport: Arc::new(NoOtherNode),
            });
        }
        let queues = Arc::new(queues);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        let _ = told(&mut mailbox).await;
        waiting.left().await;
        let _ = told(&mut mailbox).await;
        tokio::time::advance(IDLE_GRACE + Duration::from_secs(5)).await;
        hook.reached.notified().await;
        (queues, hook)
    }

    /// **A caller who joins in the instant a queue's task has decided to retire is served**, not left on hold
    /// music with an engine nobody is running. The send into the task's mailbox succeeds because the task has
    /// not yet dropped it, and the message was then dropped with it unread.
    #[tokio::test(start_paused = true)]
    async fn a_caller_joining_as_the_task_retires_is_still_served() {
        a_caller_racing_the_retire_is_served(false).await;
    }

    /// The same, for a queue this node owns: the caller's attendant joins the task through the lease, and
    /// is turned back to find the task that runs the queue now.
    #[tokio::test(start_paused = true)]
    async fn a_caller_joining_an_owned_queue_as_its_task_retires_is_still_served() {
        a_caller_racing_the_retire_is_served(true).await;
    }

    async fn a_caller_racing_the_retire_is_served(owned: bool) {
        let (queues, hook) = a_queue_about_to_retire(owned).await;
        let (inputs, mut mailbox) = mpsc::channel(32);
        let joiner = {
            let queues = Arc::clone(&queues);
            tokio::spawn(async move {
                queues
                    .join(&tenant(), &QueueId::from("sales"), inputs)
                    .await
            })
        };
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        hook.proceed.notify_one();
        let waiting = joiner
            .await
            .expect("the join task ran")
            .expect("the caller joins");
        assert!(
            offered(&told(&mut mailbox).await).is_some(),
            "the caller who raced the retire is offered an agent"
        );
        waiting.left().await;
        let _ = told(&mut mailbox).await;
        tokio::time::advance(IDLE_GRACE + Duration::from_secs(5)).await;
        // The second task retires too, so it is let through its own pause.
        hook.reached.notified().await;
        hook.proceed.notify_one();
        tokio::task::yield_now().await;
        assert_eq!(
            queues.running().await,
            0,
            "and the process holds nothing after"
        );
    }

    /// The control for the one above: with nobody joining in that instant the task retires as ever and
    /// leaves nothing in the registry.
    #[tokio::test(start_paused = true)]
    async fn a_task_retiring_with_nothing_buffered_still_retires() {
        for owned in [false, true] {
            let (queues, hook) = a_queue_about_to_retire(owned).await;
            hook.proceed.notify_one();
            for _ in 0..16 {
                tokio::task::yield_now().await;
            }
            assert_eq!(queues.running().await, 0, "the registry holds nothing");
        }
    }

    /// An agent who registers while somebody waits is offered that caller, rather than the caller
    /// waiting out the whole maximum.
    ///
    /// **This is the one thing the engine cannot do for itself**, and the reason the host looks again on
    /// a tick: the engine wakes itself only for an agent it already knows is resting, and nothing on the
    /// control plane says a phone has registered. With the tick removed the first assertion still holds
    /// and the second fails, which is what was watched.
    #[tokio::test(start_paused = true)]
    async fn an_agent_who_turns_up_while_somebody_waits_is_offered_the_caller() {
        let mut only_201 = settings(QueueStrategy::Linear, &["201"]);
        only_201.max_wait_secs = 600;
        let (queues, source) = a_queue(only_201, &["201"]);
        let (inputs, mut mailbox) = mpsc::channel(32);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        assert_eq!(
            offered(&told(&mut mailbox).await),
            None,
            "201's phone is not registered, so there is nobody to ring"
        );

        source.change(|directory| directory.with_extension_state("201", ExtensionState::Available));
        tokio::time::advance(LOOK_AGAIN_EVERY + SNAPSHOT_GOOD_FOR + Duration::from_secs(1)).await;
        assert_eq!(
            offered(&told(&mut mailbox).await).map(|(_, agents)| agents),
            Some(vec!["201".to_owned()]),
            "the queue looked again and found 201"
        );
        waiting.left().await;
    }

    // ── two nodes ───────────────────────────────────────────────────────────────────────────────────

    use siphon_pbx_core::cluster_busy::{Busy, ClusterBusyReport};
    use siphon_pbx_core::offer_claims::ClaimFuture;
    use std::collections::HashMap as Map;

    /// The claims table two nodes share, as each node sees it. Expiry runs on the test's paused clock,
    /// where Postgres' own is `now()`; the statement itself is raced against a real database in the core
    /// crate's tests.
    #[derive(Default)]
    struct SharedClaims {
        rows: std::sync::Mutex<Map<String, (String, Instant)>>,
        ttls: std::sync::Mutex<Vec<Duration>>,
    }

    impl SharedClaims {
        fn rows(&self) -> std::sync::MutexGuard<'_, Map<String, (String, Instant)>> {
            self.rows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        }

        /// A claim somebody else wrote, as a node that has since died left it.
        fn leave(&self, extension: &str, holder: &str, lasting: Duration) {
            self.rows().insert(
                extension.to_owned(),
                (holder.to_owned(), Instant::now() + lasting),
            );
        }

        fn held(&self) -> Vec<String> {
            let now = Instant::now();
            let mut held: Vec<String> = self
                .rows()
                .iter()
                .filter(|(_, (_, until))| *until > now)
                .map(|(extension, _)| extension.clone())
                .collect();
            held.sort();
            held
        }
    }

    /// One node's view of the shared claims.
    struct NodeClaims {
        node: &'static str,
        shared: Arc<SharedClaims>,
        /// Make every claim fail with a database error, to see what the queue does without its guard.
        broken: bool,
    }

    impl OfferClaims for NodeClaims {
        fn claim<'a>(
            &'a self,
            _: &'a TenantId,
            extension: &'a str,
            ttl: Duration,
        ) -> ClaimFuture<'a, bool> {
            Box::pin(async move {
                if self.broken {
                    return Err(siphon_pbx_core::Error::Invalid("database down".to_owned()));
                }
                self.shared
                    .ttls
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(ttl);
                let now = Instant::now();
                let mut rows = self.shared.rows();
                if let Some((holder, until)) = rows.get(extension)
                    && *until > now
                    && holder != self.node
                {
                    return Ok(false);
                }
                rows.insert(extension.to_owned(), (self.node.to_owned(), now + ttl));
                Ok(true)
            })
        }

        fn release<'a>(&'a self, _: &'a TenantId, extension: &'a str) -> ClaimFuture<'a, ()> {
            Box::pin(async move {
                let mut rows = self.shared.rows();
                if rows
                    .get(extension)
                    .is_some_and(|(holder, _)| holder == self.node)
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
                let mut rows = self.shared.rows();
                let until = rows
                    .get(extension)
                    .map_or(until, |(_, existing)| (*existing).max(until));
                rows.insert(extension.to_owned(), (self.node.to_owned(), until));
                Ok(())
            })
        }

        fn holds<'a>(
            &'a self,
            _: &'a TenantId,
            _: &'a [String],
        ) -> ClaimFuture<'a, Vec<siphon_pbx_core::offer_claims::Hold>> {
            Box::pin(async { Ok(Vec::new()) })
        }
    }

    /// What the rest of the cluster says is busy, which a test sets.
    #[derive(Default)]
    struct ScriptedBusy {
        report: std::sync::Mutex<ClusterBusyReport>,
    }

    impl ScriptedBusy {
        fn set(&self, busy: &[&str], unreachable: &[&str]) {
            *self
                .report
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = ClusterBusyReport {
                busy: busy
                    .iter()
                    .map(|extension| ((*extension).to_owned(), Busy::on_call("call", "node-b")))
                    .collect(),
                unreachable: unreachable.iter().map(|node| (*node).to_owned()).collect(),
            };
        }
    }

    impl ClusterBusy for ScriptedBusy {
        fn busy<'a>(
            &'a self,
            _: &'a TenantId,
            extensions: &'a [String],
        ) -> siphon_pbx_core::cluster_busy::BusyFuture<'a> {
            let mut report = self
                .report
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            report
                .busy
                .retain(|extension, _| extensions.contains(extension));
            Box::pin(async move { report })
        }
    }

    /// One node of a cluster: its own queues and directory, the claims and the busy view all share.
    fn a_node(
        settings: QueueSettings,
        node: &'static str,
        shared: &Arc<SharedClaims>,
        busy: &Arc<ScriptedBusy>,
        broken: bool,
    ) -> Arc<Queues> {
        let (queues, _) = a_queue(settings, &[]);
        let queues = Arc::try_unwrap(queues)
            .expect("nothing else holds the queues yet")
            .with_cluster(
                Arc::clone(busy) as Arc<dyn ClusterBusy>,
                Arc::new(NodeClaims {
                    node,
                    shared: Arc::clone(shared),
                    broken,
                }),
            );
        Arc::new(queues)
    }

    async fn join(queues: &Queues) -> (Waiting, mpsc::Receiver<CallInput>) {
        let (inputs, mailbox) = mpsc::channel(64);
        let waiting = queues
            .join(&tenant(), &QueueId::from("sales"), inputs)
            .await
            .expect("the caller joins");
        (waiting, mailbox)
    }

    /// How many offers a caller has been sent, over the next `seconds` of the test's clock, drained as it
    /// goes so a ring that is withdrawn and tried again is counted each time.
    async fn offers_over(mailbox: &mut mpsc::Receiver<CallInput>, seconds: u64) -> usize {
        let mut count = 0;
        for _ in 0..seconds {
            tokio::time::advance(Duration::from_secs(1)).await;
            count += told(mailbox)
                .await
                .iter()
                .filter(|input| matches!(input, CallInput::QueueOffer { .. }))
                .count();
        }
        count
    }

    #[tokio::test(start_paused = true)]
    async fn one_free_agent_with_callers_on_both_nodes_is_offered_to_one_caller_only() {
        let shared = Arc::new(SharedClaims::default());
        let busy = Arc::new(ScriptedBusy::default());
        let one_agent = settings(QueueStrategy::Linear, &["201"]);
        let node_a = a_node(one_agent.clone(), "node-a", &shared, &busy, false);
        let node_b = a_node(one_agent, "node-b", &shared, &busy, false);

        let (first, mut first_mailbox) = join(&node_a).await;
        let (second, mut second_mailbox) = join(&node_b).await;
        let at_first = told(&mut first_mailbox).await;
        let at_second = told(&mut second_mailbox).await;
        let offers = [&at_first, &at_second]
            .iter()
            .filter(|told| offered(told).is_some())
            .count();
        assert_eq!(
            offers, 1,
            "one agent is rung for one caller, not for both: {at_first:?} / {at_second:?}"
        );
        assert!(
            offered(&at_first).is_some(),
            "the caller who got there first holds the agent"
        );
        assert!(
            at_second.contains(&CallInput::QueueHoldMusic {
                prompt: PromptId::from("hold")
            }),
            "the other still waits, with hold music: {at_second:?}"
        );
        // The control: the refusal was the claim and nothing else. Once the first caller is out of the
        // line the claim is let go and the second caller is offered the same agent.
        first.left().await;
        let _ = told(&mut first_mailbox).await;
        assert_eq!(
            offers_over(&mut second_mailbox, 8).await,
            1,
            "with the claim released the other node's caller is offered the agent"
        );
        second.left().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_caller_whose_agents_are_all_on_calls_elsewhere_is_said_to_be_offered_to_nobody_and_why()
     {
        let shared = Arc::new(SharedClaims::default());
        let busy = Arc::new(ScriptedBusy::default());
        let node = a_node(
            settings(QueueStrategy::RingAll, &["201", "202"]),
            "node-a",
            &shared,
            &busy,
            false,
        );
        let mut node = Arc::into_inner(node).expect("nobody else holds the queues yet");
        let said = Said::default();
        node.said = Some(Arc::clone(&said));
        let node = Arc::new(node);
        let heard = || {
            said.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone()
        };

        busy.set(&["201", "202"], &[]);
        let (_waiting, mut mailbox) = join(&node).await;
        assert_eq!(offers_over(&mut mailbox, 30).await, 0);
        // Said once although the queue tried every few seconds for half a minute, and warned of once the
        // caller had waited longer than an agent is rung for.
        let members = "201=on_call(call@node-b) 202=on_call(call@node-b)".to_owned();
        assert_eq!(
            heard(),
            vec![
                Notice::Nobody {
                    members: members.clone()
                },
                Notice::Stuck { members },
            ]
        );

        // The control: the calls end, the caller is offered, and there is nothing more to say.
        busy.set(&[], &[]);
        assert!(offers_over(&mut mailbox, 10).await >= 1);
        assert_eq!(heard().len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn an_agent_on_a_call_on_the_other_node_is_not_offered_until_it_ends_and_wrap_up_passes()
    {
        let shared = Arc::new(SharedClaims::default());
        let busy = Arc::new(ScriptedBusy::default());
        let node_a = a_node(
            settings(QueueStrategy::Linear, &["201"]),
            "node-a",
            &shared,
            &busy,
            false,
        );
        busy.set(&["201"], &[]);
        let (waiting, mut mailbox) = join(&node_a).await;
        assert_eq!(
            offers_over(&mut mailbox, 20).await,
            0,
            "201 is on a call the other node carries, so it is not rung"
        );

        // The call ends there. The node that carried it holds the agent for the wrap-up, which the
        // queue's own is 15 seconds.
        busy.set(&[], &[]);
        shared.leave("201", "node-b", Duration::from_secs(15));
        assert_eq!(
            offers_over(&mut mailbox, 10).await,
            0,
            "the call is over but the agent is still wrapping up"
        );
        assert_eq!(
            offers_over(&mut mailbox, 10).await,
            1,
            "the control: once the call has ended and the wrap-up has passed the agent is offered"
        );
        waiting.left().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_agents_call_ending_holds_the_agent_from_the_other_node_for_the_wrap_up() {
        let shared = Arc::new(SharedClaims::default());
        let busy = Arc::new(ScriptedBusy::default());
        let two = settings(QueueStrategy::Linear, &["201"]);
        let node_a = a_node(two.clone(), "node-a", &shared, &busy, false);
        let node_b = a_node(two, "node-b", &shared, &busy, false);

        let (talking, mut talking_mailbox) = join(&node_a).await;
        let (generation, _) = offered(&told(&mut talking_mailbox).await).expect("an offer");
        talking
            .offer_answered(generation, ExtensionId::from("201"))
            .await;
        tokio::time::advance(Duration::from_millis(100)).await;
        assert_eq!(
            shared.held(),
            Vec::<String>::new(),
            "answered: the claim is let go"
        );

        // 201 is on that call, which the other node sees through the busy view.
        busy.set(&["201"], &[]);
        let (waiting, mut mailbox) = join(&node_b).await;
        assert_eq!(offers_over(&mut mailbox, 5).await, 0, "201 is on a call");

        // The call ends on node A, which tells its queue; the agent is no longer on a call anywhere.
        busy.set(&[], &[]);
        talking.agent_call_ended(ExtensionId::from("201")).await;
        // Not `told`: the answered caller's mailbox is closed, so that returns without letting the queue run.
        tokio::time::advance(Duration::from_millis(100)).await;
        assert_eq!(
            shared.held(),
            vec!["201".to_owned()],
            "the wrap-up is written where the other node can see it"
        );
        assert_eq!(
            offers_over(&mut mailbox, 10).await,
            0,
            "node B leaves the agent alone while it wraps up"
        );
        assert_eq!(
            offers_over(&mut mailbox, 10).await,
            1,
            "the control: after the wrap-up it is offered"
        );
        waiting.left().await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_claim_whose_holder_died_frees_the_agent_once_it_expires_and_a_live_one_blocks() {
        let shared = Arc::new(SharedClaims::default());
        let busy = Arc::new(ScriptedBusy::default());
        let node = a_node(
            settings(QueueStrategy::Linear, &["201"]),
            "node-a",
            &shared,
            &busy,
            false,
        );
        shared.leave("201", "node-dead", Duration::from_secs(30));
        let (waiting, mut mailbox) = join(&node).await;
        assert_eq!(
            offers_over(&mut mailbox, 25).await,
            0,
            "the holder's claim has not expired, so it blocks"
        );
        assert_eq!(
            offers_over(&mut mailbox, 15).await,
            1,
            "the control: once the dead holder's claim has expired the agent is taken over"
        );
        waiting.left().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_unreachable_node_does_not_stop_an_offer_and_the_claim_still_refuses_a_second_one() {
        let shared = Arc::new(SharedClaims::default());
        let busy = Arc::new(ScriptedBusy::default());
        busy.set(&[], &["node-c"]);
        let one_agent = settings(QueueStrategy::Linear, &["201"]);
        let node_a = a_node(one_agent.clone(), "node-a", &shared, &busy, false);
        let node_b = a_node(one_agent, "node-b", &shared, &busy, false);

        let (first, mut first_mailbox) = join(&node_a).await;
        assert!(
            offered(&told(&mut first_mailbox).await).is_some(),
            "a node that cannot be asked is not a reason to leave the agent unrung"
        );
        let (second, mut second_mailbox) = join(&node_b).await;
        assert_eq!(
            offered(&told(&mut second_mailbox).await),
            None,
            "the claim, which both nodes share, still refuses a second offer"
        );
        first.left().await;
        second.left().await;
    }

    #[tokio::test(start_paused = true)]
    async fn without_its_database_a_queue_still_offers_rather_than_leaving_the_caller_unanswered() {
        let shared = Arc::new(SharedClaims::default());
        let busy = Arc::new(ScriptedBusy::default());
        let node = a_node(
            settings(QueueStrategy::Linear, &["201"]),
            "node-a",
            &shared,
            &busy,
            true,
        );
        let (waiting, mut mailbox) = join(&node).await;
        assert!(offered(&told(&mut mailbox).await).is_some());
        waiting.left().await;
    }

    #[tokio::test(start_paused = true)]
    async fn the_claim_is_taken_for_the_ring_and_let_go_on_answer_refusal_timeout_and_leaving() {
        let shared = Arc::new(SharedClaims::default());
        let busy = Arc::new(ScriptedBusy::default());
        let node = a_node(
            settings(QueueStrategy::Linear, &["201", "202", "203", "204"]),
            "node-a",
            &shared,
            &busy,
            false,
        );

        // Answered: 201 is claimed while it rings, and free of the claim once somebody has picked up.
        let (answered, mut answered_mailbox) = join(&node).await;
        let (generation, agents) = offered(&told(&mut answered_mailbox).await).expect("an offer");
        assert_eq!(agents, vec!["201".to_owned()]);
        assert_eq!(
            shared.held(),
            vec!["201".to_owned()],
            "claimed while it rings"
        );
        assert_eq!(
            shared.ttls.lock().unwrap().last().copied(),
            Some(Duration::from_secs(20) + CLAIM_MARGIN),
            "the claim outlasts the ring by a margin"
        );
        answered
            .offer_answered(generation, ExtensionId::from("201"))
            .await;
        let _ = told(&mut answered_mailbox).await;
        assert_eq!(shared.held(), Vec::<String>::new(), "answered");

        // Refused: 202 rings, nobody takes it, and the claim goes with the offer.
        let (refused, mut refused_mailbox) = join(&node).await;
        let (generation, agents) = offered(&told(&mut refused_mailbox).await).expect("an offer");
        assert_eq!(agents, vec!["202".to_owned()]);
        assert_eq!(shared.held(), vec!["202".to_owned()]);
        refused.offer_failed(generation).await;
        // The next agent is tried at once, so the claim now is 203's and 202's has gone.
        let _ = told(&mut refused_mailbox).await;
        assert_eq!(shared.held(), vec!["203".to_owned()], "refused");

        // Timed out: the ring runs out, the offer is withdrawn and 203's claim goes.
        tokio::time::advance(Duration::from_secs(21)).await;
        let _ = told(&mut refused_mailbox).await;
        assert!(
            !shared.held().contains(&"203".to_owned()),
            "timed out: {:?}",
            shared.held()
        );

        // The caller leaving: whatever is claimed for them is let go.
        let (leaving, mut leaving_mailbox) = join(&node).await;
        let _ = told(&mut leaving_mailbox).await;
        assert!(!shared.held().is_empty(), "claimed for the leaving caller");
        leaving.left().await;
        let _ = told(&mut leaving_mailbox).await;
        refused.left().await;
        let _ = told(&mut refused_mailbox).await;
        assert_eq!(shared.held(), Vec::<String>::new(), "left");
    }
}
