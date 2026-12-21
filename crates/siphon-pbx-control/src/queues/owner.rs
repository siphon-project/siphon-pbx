//! One node owns each queue: how a caller reaches the owner's engine, and how the owner reaches the caller.
//!
//! **The call stays where it is.** A caller who arrives on a node that does not own the queue keeps their
//! call, their hold music and the dialling of the agents' phones on that node: the call's actor is the only
//! thing that may issue a control verb for its call, and a phone registered on either node is reachable from
//! either. What moves is the *line*: the engine that decides who is at the front and which agent is free runs
//! on one node only, the one holding the lease ([`siphon_pbx_core::queue_leases`]), so FIFO order and the
//! position a caller is told hold across the cluster.
//!
//! **Every caller has an attendant**, a small task between the call's actor and the engine that has them. It
//! passes the engine's instructions on to the actor and the actor's reports on to the engine, wherever the
//! engine is: in this process, or on another node over the signed request
//! ([`siphon_pbx_core::queue_hop`]). Because it sits in between, it is also the one thing that notices the
//! engine has gone and does something about it.
//!
//! **When the owner goes, the attendant re-joins its caller to the next owner**, with the time the caller had
//! already waited, so they keep their place in the line and what is left of their maximum wait; the engine
//! does not start their hold music again, so it does not gap; and an offer that was ringing is withdrawn first,
//! because the new owner knows nothing of it and will offer the caller afresh. The owner is noticed gone three
//! ways: its engine stops answering, the lease is no longer its (read once a second for a caller on another
//! node), or the engine let go of the caller without the caller having been connected or sent on.
//!
//! **A caller who is connected to an agent is out of the line and is not re-joined.** Their attendant stays for
//! one more report, the agent's call ending, which starts the agent's wrap-up wherever the queue is owned by
//! then ([`Attendant::wrap_up_elsewhere`]).
//!
//! **A queue is run this way only while every live member of the cluster takes part**
//! ([`siphon_pbx_core::queue_leases::QueueLeases::every_member_takes_part`]). Until then each node runs its own
//! engine and the agent claims keep two of them from ringing one agent, which is what a release without leases
//! does, so a rolling upgrade never has two kinds of node disagreeing about who owns a line.

use std::collections::HashMap;
use std::sync::Mutex;

use siphon_pbx_core::instances::NodeId;
use siphon_pbx_core::queue_hop::{
    CallerPush, HopError, HopFuture, JoinGranted, OwnerRequest, Place, QueueEndpoint,
    QueueTransport, WireInput,
};
use siphon_pbx_flow::queue::FailoverReason;

use super::*;

/// How long a lease lasts without being renewed, and so how long a queue whose owner was killed is without
/// an owner before another node takes it.
pub(super) const LEASE_TTL: Duration = Duration::from_secs(6);

/// How often the owner renews. A third of the term, so two renewals can fail before the lease is lost.
pub(super) const LEASE_RENEW_EVERY: Duration = Duration::from_secs(2);

/// How often a caller on another node checks that the lease is still its owner's.
const WATCH_EVERY: Duration = Duration::from_secs(1);

/// How long to keep trying to find an owner and join its engine before giving the caller up.
const BIND_DEADLINE: Duration = Duration::from_secs(12);

/// How long to wait between two tries.
const BIND_RETRY_EVERY: Duration = Duration::from_millis(500);

/// How many instructions may wait for an attendant, and how many for a caller's pump.
const ATTENDANT_DEPTH: usize = 64;
const PUMP_DEPTH: usize = 256;

/// How many times the owner tries to tell a caller's node something before it takes the caller out of the
/// line: the node is gone, or the caller is no longer there.
const PUSH_ATTEMPTS: u8 = 2;

/// What a node needs to take part in one node owning each queue.
pub struct OwnershipConfig {
    /// Who owns what.
    pub leases: Arc<dyn QueueLeases>,
    /// How the other nodes are reached.
    pub transport: Arc<dyn QueueTransport>,
}

/// What a task keeps its lease with.
#[derive(Clone)]
pub(super) struct LeaseKeeper {
    leases: Arc<dyn QueueLeases>,
}

/// A caller of a queue owned elsewhere, as the owner's pushes find them.
struct Attended {
    inbox: mpsc::Sender<CallInput>,
    tenant: TenantId,
    queue: QueueId,
    /// Whose engine the caller is in, and in which term: a push from anyone else is not for this caller.
    owner: NodeId,
    epoch: u64,
}

/// This node's part in one node owning each queue.
pub(super) struct Ownership {
    leases: Arc<dyn QueueLeases>,
    transport: Arc<dyn QueueTransport>,
    /// The callers on this node whose engine is on another, by the key this node gave them.
    attended: Mutex<HashMap<u64, Attended>>,
}

impl Ownership {
    pub(super) fn new(config: OwnershipConfig) -> Self {
        Self {
            leases: config.leases,
            transport: config.transport,
            attended: Mutex::new(HashMap::new()),
        }
    }

    pub(super) fn lease(&self) -> LeaseKeeper {
        LeaseKeeper {
            leases: Arc::clone(&self.leases),
        }
    }

    fn attended(&self) -> std::sync::MutexGuard<'_, HashMap<u64, Attended>> {
        self.attended
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Queues {
    /// How many callers this node carries whose queue another node owns. For the leak test: once every
    /// call has ended it is back to nothing.
    pub fn callers_of_other_nodes(&self) -> usize {
        self.ownership
            .as_ref()
            .map_or(0, |ownership| ownership.attended().len())
    }
}

/// What a call's actor reports, on its way to its attendant.
#[derive(Debug)]
pub(super) enum Command {
    Report(Report),
}

/// Where a caller's engine is.
#[derive(Debug, Clone)]
enum Bound {
    /// In a task of this process.
    Local {
        messages: mpsc::Sender<Message>,
        call: CallKey,
        epoch: u64,
    },
    /// On the node that owns the queue.
    Remote {
        node: NodeId,
        call: CallKey,
        epoch: u64,
    },
}

impl Bound {
    fn place(&self) -> Place {
        match self {
            Self::Local { call, epoch, .. } | Self::Remote { call, epoch, .. } => Place {
                epoch: *epoch,
                call: call.0,
            },
        }
    }
}

/// What it takes to put a caller in the owner's engine.
struct Attach<'a> {
    origin: CallKey,
    tenant: &'a TenantId,
    queue: &'a QueueId,
    /// What the engine reaches the caller by.
    engine_sender: mpsc::Sender<CallInput>,
    waited_ms: Option<u64>,
    rejoin_of: Option<Place>,
}

/// Why an attempt to put a caller in the owner's engine did not work.
enum Attempt {
    /// Not now: the owner is changing or cannot be reached. Try again.
    Retry(String),
    /// Not at all: the queue is not there. Say so.
    Refused(siphon_pbx_core::Error),
}

impl Queues {
    /// The ownership this process takes part in, when it is in force: a node with no lease table, or a cluster
    /// with a member that does not take part, runs its queues itself.
    pub(super) async fn ownership_in_use(&self) -> Option<Arc<Ownership>> {
        let ownership = self.ownership.as_ref()?;
        match ownership.leases.every_member_takes_part().await {
            Ok(true) => Some(Arc::clone(ownership)),
            Ok(false) => None,
            Err(error) => {
                tracing::error!(
                    %error,
                    "whether every node takes part in queue ownership could not be read; the queue runs \
                     on this node alone"
                );
                None
            }
        }
    }

    /// Put a caller in the engine of the node that owns `queue`, and give them an attendant.
    pub(super) async fn join_attended(
        &self,
        ownership: &Arc<Ownership>,
        tenant: &TenantId,
        queue: &QueueId,
        inputs: mpsc::Sender<CallInput>,
        held: Option<&Waiting>,
    ) -> Result<Waiting, siphon_pbx_core::Error> {
        let origin = CallKey(NEXT_CALL_KEY.fetch_add(1, Ordering::Relaxed));
        // A caller already in this queue (a bot agent's, transferred back) is known to its engine by the place
        // it holds there, which is how the engine recognises it.
        let rejoin_of = held
            .filter(|held| held.queue == *queue)
            .and_then(Waiting::place);
        let (engine_sender, engine) = mpsc::channel(ATTENDANT_DEPTH);
        let attach = Attach {
            origin,
            tenant,
            queue,
            engine_sender,
            waited_ms: None,
            rejoin_of,
        };
        let bound = match self.attach(ownership, &attach).await {
            Ok(bound) => bound,
            Err(error) => {
                ownership.attended().remove(&origin.0);
                return Err(error);
            }
        };
        let place = Arc::new(Mutex::new(bound.place()));
        let (commands, command_inbox) = mpsc::channel(ATTENDANT_DEPTH);
        let attendant = Attendant {
            queues: self.clone(),
            ownership: Arc::clone(ownership),
            tenant: tenant.clone(),
            queue: queue.clone(),
            origin,
            inputs,
            place: Arc::clone(&place),
            bound,
            joined: Instant::now(),
            connected: false,
            over: false,
            offered: None,
        };
        tokio::spawn(attendant.run(command_inbox, engine));
        Ok(Waiting {
            call: origin,
            queue: queue.clone(),
            route: Route::Attended { commands, place },
        })
    }

    /// Find the owner of the queue and put the caller in its engine, for as long as it takes within
    /// [`BIND_DEADLINE`]: an owner that has just died is found out of its lease within the lease's term.
    async fn attach(
        &self,
        ownership: &Ownership,
        attach: &Attach<'_>,
    ) -> Result<Bound, siphon_pbx_core::Error> {
        let started = Instant::now();
        loop {
            match self.try_attach(ownership, attach).await {
                Ok(bound) => return Ok(bound),
                Err(Attempt::Refused(error)) => return Err(error),
                Err(Attempt::Retry(reason)) => {
                    if started.elapsed() >= BIND_DEADLINE {
                        tracing::error!(
                            organisation = %attach.tenant,
                            queue = attach.queue.as_str(),
                            call = attach.origin.0,
                            %reason,
                            "no owner of the queue could be found and joined in time"
                        );
                        return Err(siphon_pbx_core::Error::Invalid(format!(
                            "queue {} has no owner that could be reached: {reason}",
                            attach.queue
                        )));
                    }
                    tracing::debug!(
                        organisation = %attach.tenant,
                        queue = attach.queue.as_str(),
                        call = attach.origin.0,
                        %reason,
                        "the queue's owner could not be joined yet; trying again"
                    );
                    tokio::time::sleep(BIND_RETRY_EVERY).await;
                }
            }
        }
    }

    async fn try_attach(
        &self,
        ownership: &Ownership,
        attach: &Attach<'_>,
    ) -> Result<Bound, Attempt> {
        let lease = match ownership
            .leases
            .acquire(attach.tenant, attach.queue, LEASE_TTL)
            .await
        {
            Ok(Some(lease)) => lease,
            Ok(None) => {
                return Err(Attempt::Retry(
                    "the lease changed hands as it was read".to_owned(),
                ));
            }
            Err(error) => {
                return Err(Attempt::Retry(format!(
                    "the lease could not be read: {error}"
                )));
            }
        };
        if lease.mine {
            self.attach_here(ownership, attach, lease.epoch).await
        } else {
            self.attach_there(ownership, attach, lease.owner, lease.epoch)
                .await
        }
    }

    /// The queue is this node's: the caller joins the task here, which is started if it is not running.
    async fn attach_here(
        &self,
        ownership: &Ownership,
        attach: &Attach<'_>,
        epoch: u64,
    ) -> Result<Bound, Attempt> {
        let task = self
            .task_for(attach.tenant, attach.queue, Some(epoch))
            .await
            .map_err(Attempt::Refused)?;
        // A place of this very term is honoured as the engine's own key for the caller; any other is a key from
        // an engine that is gone, which would mean someone else's here.
        let call = match attach.rejoin_of {
            Some(place) if place.epoch == epoch => CallKey(place.call),
            _ => attach.origin,
        };
        // No push from another node is for this caller now.
        ownership.attended().remove(&attach.origin.0);
        task.messages
            .send(Message::Join {
                call,
                inputs: attach.engine_sender.clone(),
                waited_ms: attach.waited_ms,
            })
            .await
            .map_err(|_| Attempt::Retry("the queue's task was retiring".to_owned()))?;
        Ok(Bound::Local {
            messages: task.messages,
            call,
            epoch,
        })
    }

    /// The queue is another node's: the caller joins its engine over the signed request.
    async fn attach_there(
        &self,
        ownership: &Ownership,
        attach: &Attach<'_>,
        owner: NodeId,
        epoch: u64,
    ) -> Result<Bound, Attempt> {
        // Known before the owner is asked, because the owner's first instruction (the hold music) may arrive
        // before the answer to the join does.
        ownership.attended().insert(
            attach.origin.0,
            Attended {
                inbox: attach.engine_sender.clone(),
                tenant: attach.tenant.clone(),
                queue: attach.queue.clone(),
                owner: owner.clone(),
                epoch,
            },
        );
        let request = OwnerRequest::Join {
            origin_call: attach.origin.0,
            rejoin_of: attach.rejoin_of,
            waited_ms: attach.waited_ms,
        };
        match ownership
            .transport
            .ask_owner(&owner, attach.tenant, attach.queue, request)
            .await
        {
            Ok(Some(JoinGranted { place })) if place.epoch == epoch => Ok(Bound::Remote {
                node: owner,
                call: CallKey(place.call),
                epoch,
            }),
            Ok(Some(JoinGranted { place })) => {
                // The owner changed between the lease being read and the join: leave the engine that took
                // the caller and look again.
                let _ = ownership
                    .transport
                    .ask_owner(
                        &owner,
                        attach.tenant,
                        attach.queue,
                        OwnerRequest::Left { place },
                    )
                    .await;
                Err(Attempt::Retry(
                    "the owner changed as the caller joined".to_owned(),
                ))
            }
            Ok(None) => Err(Attempt::Retry(
                "the owner did not say where the caller is".to_owned(),
            )),
            Err(HopError::NotOwner) => Err(Attempt::Retry(format!(
                "node {owner} is not the owner of the queue now"
            ))),
            Err(HopError::Unreachable(reason)) => Err(Attempt::Retry(reason)),
        }
    }
}

impl QueueTask {
    /// Renew the lease. `false` when it is no longer this task's, which is the end of this engine: someone
    /// else owns the queue, and every caller in it is the new owner's to take.
    ///
    /// **A renewal that cannot be made is not a lost lease until the lease would have run out**: a database
    /// that is busy for a moment must not cost the queue its owner, and one that is down for a whole term has
    /// lost the queue whether it says so or not.
    pub(super) async fn keep_the_lease(&mut self) -> bool {
        let Some(keeper) = &self.lease else {
            self.next_renewal = None;
            return true;
        };
        let standing = match keeper
            .leases
            .renew(&self.tenant, &self.queue, self.epoch, LEASE_TTL)
            .await
        {
            Ok(true) => {
                self.lease_renewed = Instant::now();
                true
            }
            Ok(false) => false,
            Err(error) => {
                if self.lease_renewed.elapsed() >= LEASE_TTL {
                    tracing::error!(
                        organisation = %self.tenant,
                        queue = self.queue.as_str(),
                        epoch = self.epoch,
                        %error,
                        "a queue's lease could not be renewed for a whole term"
                    );
                    false
                } else {
                    tracing::warn!(
                        organisation = %self.tenant,
                        queue = self.queue.as_str(),
                        epoch = self.epoch,
                        %error,
                        "a queue's lease could not be renewed; trying again"
                    );
                    true
                }
            }
        };
        self.next_renewal = Some(Instant::now() + LEASE_RENEW_EVERY);
        standing
    }

    /// The queue is empty and retiring: let the lease go, so the next caller anywhere takes it at once.
    pub(super) async fn give_up_the_lease(&self) {
        let Some(keeper) = &self.lease else {
            return;
        };
        if let Err(error) = keeper
            .leases
            .release(&self.tenant, &self.queue, self.epoch)
            .await
        {
            // The lease lapses by itself within its term, so this costs the next owner a short wait.
            tracing::error!(
                organisation = %self.tenant,
                queue = self.queue.as_str(),
                epoch = self.epoch,
                %error,
                "a retiring queue's lease could not be released; it lapses on its own"
            );
        }
    }
}

/// What the actor's reports are carried to the engine as.
async fn deliver(
    ownership: &Ownership,
    tenant: &TenantId,
    queue: &QueueId,
    bound: &Bound,
    report: &Report,
) -> Result<(), ()> {
    match bound {
        Bound::Local {
            messages,
            call,
            epoch: _,
        } => {
            let call = *call;
            let message = match report.clone() {
                Report::OfferAnswered { generation, agent } => Message::OfferAnswered {
                    call,
                    generation,
                    agent,
                },
                Report::OfferFailed { generation } => Message::OfferFailed { call, generation },
                Report::AgentCallEnded { agent } => Message::AgentCallEnded { call, agent },
                Report::Left => Message::Left { call },
            };
            messages.send(message).await.map_err(|_| ())
        }
        Bound::Remote { node, call, epoch } => {
            let place = Place {
                epoch: *epoch,
                call: call.0,
            };
            let request = match report.clone() {
                Report::OfferAnswered { generation, agent } => OwnerRequest::OfferAnswered {
                    place,
                    generation,
                    agent,
                },
                Report::OfferFailed { generation } => {
                    OwnerRequest::OfferFailed { place, generation }
                }
                Report::AgentCallEnded { agent } => OwnerRequest::AgentCallEnded { place, agent },
                Report::Left => OwnerRequest::Left { place },
            };
            ownership
                .transport
                .ask_owner(node, tenant, queue, request)
                .await
                .map(|_| ())
                .map_err(|error| {
                    tracing::debug!(
                        queue = queue.as_str(),
                        %node,
                        %error,
                        "the owner of a queue could not be told what a caller reported"
                    );
                })
        }
    }
}

/// The task between one call's actor and the engine that has the call in its line.
struct Attendant {
    queues: Queues,
    ownership: Arc<Ownership>,
    tenant: TenantId,
    queue: QueueId,
    /// The key this node gave the caller, which the owner's pushes name them by.
    origin: CallKey,
    /// The call's actor.
    inputs: mpsc::Sender<CallInput>,
    /// Where the caller is in the engine, for the call's own handle to read.
    place: Arc<Mutex<Place>>,
    bound: Bound,
    /// When the caller joined the line, which is what a new owner is told they have already waited.
    joined: Instant,
    /// The caller has been connected to an agent, so they are out of the line and are not re-joined.
    connected: bool,
    /// The engine sent the caller on by the failover route, or the caller could not be re-joined.
    over: bool,
    /// The generation of the offer the actor is ringing for, if any.
    offered: Option<u64>,
}

impl Attendant {
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<Command>,
        engine: mpsc::Receiver<CallInput>,
    ) {
        let mut engine = Some(engine);
        let mut watch = tokio::time::interval(WATCH_EVERY);
        watch.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let from_engine = async {
                match engine.as_mut() {
                    Some(engine) => engine.recv().await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                command = commands.recv() => match command {
                    // Every handle was dropped without the caller leaving, which is a call that ended
                    // without saying so. Its engine finds the caller's mailbox closed and takes them out.
                    None => break,
                    Some(Command::Report(Report::Left)) => {
                        let _ = self.deliver(&Report::Left).await;
                        break;
                    }
                    Some(Command::Report(report)) => self.report(report, &mut engine).await,
                },
                input = from_engine => match input {
                    Some(input) => {
                        if !self.relay(input).await {
                            break;
                        }
                    }
                    None => {
                        engine = None;
                        // The engine let go of a caller who is still in the line: it has stopped, or it
                        // dropped the caller. A caller who was connected or sent on is let go of on purpose.
                        if !self.connected && !self.over {
                            self.rebind(&mut engine).await;
                        }
                    }
                },
                _ = watch.tick(), if self.watching() => {
                    self.check_the_owner(&mut engine).await;
                }
            }
        }
        self.ownership.attended().remove(&self.origin.0);
    }

    /// Whether the lease is to be watched: a caller whose engine is on another node, who is still in the line.
    fn watching(&self) -> bool {
        matches!(self.bound, Bound::Remote { .. }) && !self.connected && !self.over
    }

    async fn deliver(&self, report: &Report) -> Result<(), ()> {
        deliver(
            &self.ownership,
            &self.tenant,
            &self.queue,
            &self.bound,
            report,
        )
        .await
    }

    /// One instruction from the engine, passed on to the actor. `false` when the actor has gone.
    async fn relay(&mut self, input: CallInput) -> bool {
        match &input {
            CallInput::QueueOffer { generation, .. } => self.offered = Some(*generation),
            CallInput::QueueCancelOffer { .. } => self.offered = None,
            CallInput::QueueFailover { .. } => self.over = true,
            _ => {}
        }
        if self.inputs.send(input).await.is_err() {
            tracing::warn!(
                organisation = %self.tenant,
                queue = self.queue.as_str(),
                call = self.origin.0,
                "a queued call's actor has gone without leaving the queue; taking the caller out of the \
                 line so the callers behind them are not held up"
            );
            let _ = self.deliver(&Report::Left).await;
            return false;
        }
        true
    }

    /// One report from the actor, passed on to the engine.
    async fn report(&mut self, report: Report, engine: &mut Option<mpsc::Receiver<CallInput>>) {
        match &report {
            Report::OfferAnswered { .. } => {
                self.connected = true;
                self.offered = None;
            }
            Report::OfferFailed { .. } => self.offered = None,
            Report::AgentCallEnded { .. } | Report::Left => {}
        }
        if self.deliver(&report).await.is_ok() {
            return;
        }
        match report {
            // The caller is on the phone with the agent already, so there is nothing to re-join. The engine
            // that missed this finds the caller gone from the line when it next looks, and the agent's claim
            // lapses on its own.
            Report::OfferAnswered { generation, agent } => tracing::error!(
                organisation = %self.tenant,
                queue = self.queue.as_str(),
                call = self.origin.0,
                generation,
                agent = agent.as_str(),
                "the owner of a queue could not be told an offer was answered; the caller is connected"
            ),
            // The caller is still waiting and the owner cannot hear it: the next owner offers afresh.
            Report::OfferFailed { generation } => {
                tracing::warn!(
                    organisation = %self.tenant,
                    queue = self.queue.as_str(),
                    call = self.origin.0,
                    generation,
                    "the owner of a queue could not be told an offer failed; re-joining its next owner"
                );
                self.rebind(engine).await;
            }
            Report::AgentCallEnded { agent } => self.wrap_up_elsewhere(agent).await,
            Report::Left => {}
        }
    }

    /// The agent's call ended and the engine that had the caller cannot be told, so the wrap-up is told to
    /// whoever owns the queue now, or kept for the other nodes to see where nobody does.
    async fn wrap_up_elsewhere(&self, agent: QueueAgent) {
        let report = Report::AgentCallEnded {
            agent: agent.clone(),
        };
        let current = self
            .ownership
            .leases
            .current(&self.tenant, &self.queue)
            .await;
        let bound = match current {
            Ok(Some(lease)) if lease.mine => self
                .queues
                .live
                .lock()
                .await
                .get(&(self.tenant.clone(), self.queue.clone()))
                .filter(|task| task.epoch == lease.epoch)
                .map(|task| Bound::Local {
                    messages: task.messages.clone(),
                    call: self.origin,
                    epoch: lease.epoch,
                }),
            Ok(Some(lease)) => Some(Bound::Remote {
                node: lease.owner,
                call: self.origin,
                epoch: lease.epoch,
            }),
            Ok(None) => None,
            Err(error) => {
                tracing::error!(
                    organisation = %self.tenant,
                    queue = self.queue.as_str(),
                    %error,
                    "who owns a queue could not be read to tell it an agent's call ended"
                );
                None
            }
        };
        if let Some(bound) = bound
            && deliver(&self.ownership, &self.tenant, &self.queue, &bound, &report)
                .await
                .is_ok()
        {
            return;
        }
        self.hold_for_wrap_up_directly(&agent).await;
    }

    /// Nobody owns the queue to tell: hold the agent for the queue's wrap-up where every node can see it,
    /// which is the one part of the wrap-up that does not need the engine.
    async fn hold_for_wrap_up_directly(&self, agent: &QueueAgent) {
        let QueueAgent::Extension(extension) = agent else {
            return;
        };
        let snapshot = match self
            .queues
            .source
            .load(&self.tenant, self.queues.clock.now())
            .await
        {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::error!(
                    organisation = %self.tenant,
                    queue = self.queue.as_str(),
                    agent = extension.as_str(),
                    %error,
                    "an agent's wrap-up could not be held: the queue could not be read"
                );
                return;
            }
        };
        let Some(settings) = snapshot.queue(&self.queue) else {
            return;
        };
        let wrap_up = Duration::from_secs(u64::from(settings.wrap_up_secs));
        if wrap_up.is_zero() {
            return;
        }
        if let Err(error) = self
            .queues
            .cluster
            .claims
            .hold(&self.tenant, extension.as_str(), wrap_up)
            .await
        {
            tracing::error!(
                organisation = %self.tenant,
                queue = self.queue.as_str(),
                agent = extension.as_str(),
                %error,
                "an agent's wrap-up could not be recorded for the other nodes"
            );
        }
    }

    /// Whether the lease is still the owner this caller is in the engine of; if not, re-join.
    async fn check_the_owner(&mut self, engine: &mut Option<mpsc::Receiver<CallInput>>) {
        let Bound::Remote { node, epoch, .. } = &self.bound else {
            return;
        };
        match self
            .ownership
            .leases
            .current(&self.tenant, &self.queue)
            .await
        {
            Ok(Some(lease)) if lease.owner == *node && lease.epoch == *epoch => {}
            Ok(owner) => {
                tracing::warn!(
                    organisation = %self.tenant,
                    queue = self.queue.as_str(),
                    call = self.origin.0,
                    was = %node,
                    now = ?owner.map(|lease| lease.owner),
                    "the owner of a queue is not the owner now; re-joining its next owner"
                );
                self.rebind(engine).await;
            }
            // Not knowing is not a reason to move a caller: the next look may know.
            Err(error) => tracing::warn!(
                organisation = %self.tenant,
                queue = self.queue.as_str(),
                %error,
                "who owns a queue could not be read; keeping the caller where they are"
            ),
        }
    }

    /// The caller's engine is gone: join the owner there is now, as the caller they were.
    async fn rebind(&mut self, engine: &mut Option<mpsc::Receiver<CallInput>>) {
        // What was ringing for the caller is ringing for an engine that has forgotten it, which would
        // offer the caller again beside it. Withdraw it first.
        if let Some(generation) = self.offered.take() {
            let _ = self
                .inputs
                .send(CallInput::QueueCancelOffer { generation })
                .await;
        }
        let (engine_sender, receiver) = mpsc::channel(ATTENDANT_DEPTH);
        *engine = Some(receiver);
        let waited_ms = u64::try_from(self.joined.elapsed().as_millis()).unwrap_or(u64::MAX);
        let attach = Attach {
            origin: self.origin,
            tenant: &self.tenant,
            queue: &self.queue,
            engine_sender,
            waited_ms: Some(waited_ms),
            rejoin_of: None,
        };
        match self.queues.attach(&self.ownership, &attach).await {
            Ok(bound) => {
                tracing::info!(
                    organisation = %self.tenant,
                    queue = self.queue.as_str(),
                    call = self.origin.0,
                    waited_ms,
                    epoch = bound.place().epoch,
                    "a queued caller was re-joined to the queue's owner with the time they had waited"
                );
                *self
                    .place
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = bound.place();
                self.bound = bound;
            }
            Err(error) => {
                // A caller nothing is driving would wait for ever: send them down the failover route.
                tracing::error!(
                    organisation = %self.tenant,
                    queue = self.queue.as_str(),
                    call = self.origin.0,
                    %error,
                    "a queued caller could not be re-joined to any owner; sending them to the queue's \
                     failover route"
                );
                *engine = None;
                self.over = true;
                let _ = self
                    .inputs
                    .send(CallInput::QueueFailover {
                        reason: FailoverReason::Empty,
                    })
                    .await;
            }
        }
    }
}

/// What the owner's engine says to a remote caller, written to the caller's node in order.
///
/// **A caller's node that cannot be told is a caller that is not there**: after a second failed attempt the
/// pump stops, which closes the mailbox the engine holds for the caller, and the engine takes them out of the
/// line so the callers behind are not held up by one nobody can reach. A `409` is the same: the caller's node
/// has the caller somewhere else now.
fn pump(
    transport: Arc<dyn QueueTransport>,
    to: NodeId,
    tenant: TenantId,
    queue: QueueId,
    origin_call: u64,
    epoch: u64,
) -> mpsc::Sender<CallInput> {
    let (sender, mut mailbox) = mpsc::channel::<CallInput>(PUMP_DEPTH);
    tokio::spawn(async move {
        while let Some(input) = mailbox.recv().await {
            let Some(wire) = to_wire(&input) else {
                tracing::error!(
                    organisation = %tenant,
                    queue = queue.as_str(),
                    ?input,
                    "a queue asked for something a caller on another node cannot be told"
                );
                continue;
            };
            let mut told = false;
            for attempt in 1..=PUSH_ATTEMPTS {
                let push = CallerPush {
                    origin_call,
                    epoch,
                    input: wire.clone(),
                };
                match transport.push_to_caller(&to, &tenant, &queue, push).await {
                    Ok(()) => {
                        told = true;
                        break;
                    }
                    Err(HopError::NotOwner) => {
                        tracing::debug!(
                            queue = queue.as_str(),
                            call = origin_call,
                            node = %to,
                            "a caller's node no longer has the caller in this queue"
                        );
                        break;
                    }
                    Err(HopError::Unreachable(reason)) => tracing::warn!(
                        organisation = %tenant,
                        queue = queue.as_str(),
                        call = origin_call,
                        node = %to,
                        attempt,
                        %reason,
                        "a caller's node could not be told what the queue asks of it"
                    ),
                }
            }
            if !told {
                return;
            }
        }
    });
    sender
}

fn to_wire(input: &CallInput) -> Option<WireInput> {
    Some(match input {
        CallInput::QueueHoldMusic { prompt } => WireInput::HoldMusic {
            prompt: prompt.clone(),
        },
        CallInput::QueueAnnounce { position, prompt } => WireInput::Announce {
            position: *position,
            prompt: prompt.clone(),
        },
        CallInput::QueueOffer {
            generation,
            agents,
            bots,
            ring_ms,
        } => WireInput::Offer {
            generation: *generation,
            agents: agents.clone(),
            bots: bots.clone(),
            ring_ms: *ring_ms,
        },
        CallInput::QueueCancelOffer { generation } => WireInput::CancelOffer {
            generation: *generation,
        },
        CallInput::QueueFailover { reason } => WireInput::Failover { reason: *reason },
        _ => return None,
    })
}

fn from_wire(input: WireInput) -> CallInput {
    match input {
        WireInput::HoldMusic { prompt } => CallInput::QueueHoldMusic { prompt },
        WireInput::Announce { position, prompt } => CallInput::QueueAnnounce { position, prompt },
        WireInput::Offer {
            generation,
            agents,
            bots,
            ring_ms,
        } => CallInput::QueueOffer {
            generation,
            agents,
            bots,
            ring_ms,
        },
        WireInput::CancelOffer { generation } => CallInput::QueueCancelOffer { generation },
        WireInput::Failover { reason } => CallInput::QueueFailover { reason },
    }
}

impl QueueEndpoint for Queues {
    fn owner_request<'a>(
        &'a self,
        from: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        request: OwnerRequest,
    ) -> HopFuture<'a, Option<JoinGranted>> {
        Box::pin(async move {
            let Some(ownership) = &self.ownership else {
                return Err(HopError::NotOwner);
            };
            match request {
                OwnerRequest::Join {
                    origin_call,
                    rejoin_of,
                    waited_ms,
                } => {
                    let lease = ownership
                        .leases
                        .acquire(tenant, queue, LEASE_TTL)
                        .await
                        .map_err(|error| {
                            tracing::error!(
                                organisation = %tenant,
                                queue = queue.as_str(),
                                %error,
                                "the lease could not be read to take another node's caller"
                            );
                            HopError::Unreachable(error.to_string())
                        })?;
                    let Some(lease) = lease.filter(|lease| lease.mine) else {
                        return Err(HopError::NotOwner);
                    };
                    let task = self
                        .task_for(tenant, queue, Some(lease.epoch))
                        .await
                        .map_err(|error| {
                            tracing::error!(
                                organisation = %tenant,
                                queue = queue.as_str(),
                                %error,
                                "another node's caller could not be put in the queue"
                            );
                            HopError::Unreachable(error.to_string())
                        })?;
                    let call = match rejoin_of {
                        Some(place) if place.epoch == lease.epoch => CallKey(place.call),
                        _ => CallKey(NEXT_CALL_KEY.fetch_add(1, Ordering::Relaxed)),
                    };
                    let inputs = pump(
                        Arc::clone(&ownership.transport),
                        from.clone(),
                        tenant.clone(),
                        queue.clone(),
                        origin_call,
                        lease.epoch,
                    );
                    task.messages
                        .send(Message::Join {
                            call,
                            inputs,
                            waited_ms,
                        })
                        .await
                        .map_err(|_| HopError::NotOwner)?;
                    Ok(Some(JoinGranted {
                        place: Place {
                            epoch: lease.epoch,
                            call: call.0,
                        },
                    }))
                }
                OwnerRequest::Left { place } => {
                    self.tell_task(tenant, queue, place, |call| Message::Left { call })
                        .await
                }
                OwnerRequest::OfferAnswered {
                    place,
                    generation,
                    agent,
                } => {
                    self.tell_task(tenant, queue, place, |call| Message::OfferAnswered {
                        call,
                        generation,
                        agent,
                    })
                    .await
                }
                OwnerRequest::OfferFailed { place, generation } => {
                    self.tell_task(tenant, queue, place, |call| Message::OfferFailed {
                        call,
                        generation,
                    })
                    .await
                }
                OwnerRequest::AgentCallEnded { place, agent } => {
                    self.tell_task(tenant, queue, place, |call| Message::AgentCallEnded {
                        call,
                        agent,
                    })
                    .await
                }
            }
        })
    }

    fn caller_push<'a>(
        &'a self,
        from: &'a NodeId,
        tenant: &'a TenantId,
        queue: &'a QueueId,
        push: CallerPush,
    ) -> HopFuture<'a, ()> {
        Box::pin(async move {
            let Some(ownership) = &self.ownership else {
                return Err(HopError::NotOwner);
            };
            // Only the owner the caller is in the engine of, in the term they joined it, may drive them: a
            // push from a node that owned the queue before, or from one that does not, is not for this call.
            let inbox = {
                let attended = ownership.attended();
                let Some(entry) = attended.get(&push.origin_call) else {
                    return Err(HopError::NotOwner);
                };
                if entry.owner != *from
                    || entry.epoch != push.epoch
                    || entry.tenant != *tenant
                    || entry.queue != *queue
                {
                    return Err(HopError::NotOwner);
                }
                entry.inbox.clone()
            };
            inbox
                .send(from_wire(push.input))
                .await
                .map_err(|_| HopError::NotOwner)
        })
    }
}

impl Queues {
    /// Hand a report about one of another node's callers to the task that has them, if this node owns the
    /// queue in the term the report is for.
    async fn tell_task(
        &self,
        tenant: &TenantId,
        queue: &QueueId,
        place: Place,
        message: impl FnOnce(CallKey) -> Message,
    ) -> Result<Option<JoinGranted>, HopError> {
        let messages = {
            let live = self.live.lock().await;
            let Some(task) = live.get(&(tenant.clone(), queue.clone())) else {
                return Err(HopError::NotOwner);
            };
            if task.epoch != place.epoch {
                return Err(HopError::NotOwner);
            }
            task.messages.clone()
        };
        messages
            .send(message(CallKey(place.call)))
            .await
            .map_err(|_| HopError::NotOwner)?;
        Ok(None)
    }
}
