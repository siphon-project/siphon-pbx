//! Where the adapter tells the live call and queue events: the sink a call's actor hands each one to, and the
//! writer that appends them to `call_events` ([`siphon_pbx_core::call_events`]).
//!
//! **A call is never slowed by its events.** The sink's `record` does not wait: the live one puts the event
//! on a bounded channel, and when the channel is full the event is dropped with an error that names the call,
//! rather than holding the call's actor behind a database that is behind. One writer task per node takes
//! what is on the channel in batches, one transaction per batch.
//!
//! The flow engine does not know any of this: events are told from the adapter, where a call's state
//! transitions happen, and never from `siphon-pbx-flow`.

use std::sync::Arc;
use std::time::Duration;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::call_events::{self, CallEvent, CallEventKind, LeftReason, PendingEvent};
use siphon_pbx_core::db::Database;
use siphon_pbx_flow::executor::{QueueExit, Step, TraceEntry};
use siphon_pbx_flow::queue::FailoverReason;
use tokio::sync::mpsc;

use crate::clock::Clock;

/// How many events may wait for the writer before new ones are dropped. A node's busiest second is a few
/// hundred events, so this is minutes of a database that has stopped answering.
pub const CAPACITY: usize = 8192;

/// The most events one transaction appends.
const BATCH: usize = 256;

/// How many times a batch is tried before its events are given up on, and how long between the tries.
const ATTEMPTS: u32 = 3;
const RETRY_AFTER: Duration = Duration::from_millis(250);

/// Takes the events of every call this process carries.
pub trait CallEvents: Send + Sync + 'static {
    /// Hand an event over. Never waits and never fails the call: what cannot be kept is logged.
    fn record(&self, event: PendingEvent);
}

/// The sink of a process that writes events: the sending half of the channel the [`Writer`] reads.
#[derive(Debug, Clone)]
pub struct LiveCallEvents {
    sender: mpsc::Sender<PendingEvent>,
}

/// The receiving half: appends what the sink was given.
#[derive(Debug)]
pub struct Writer {
    receiver: mpsc::Receiver<PendingEvent>,
}

impl LiveCallEvents {
    /// A sink and the writer that drains it, holding at most `capacity` events between them.
    pub fn new(capacity: usize) -> (Self, Writer) {
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        (Self { sender }, Writer { receiver })
    }
}

impl CallEvents for LiveCallEvents {
    fn record(&self, event: PendingEvent) {
        let kind = event.event.kind.name();
        if let Err(error) = self.sender.try_send(event) {
            let (reason, event) = match error {
                mpsc::error::TrySendError::Full(event) => ("the writer is behind", event),
                mpsc::error::TrySendError::Closed(event) => ("the writer has stopped", event),
            };
            tracing::error!(
                sip_call_id = event.event.sip_call_id,
                call_id = ?event.event.call_id,
                organisation = %event.tenant,
                kind,
                reason,
                "a call event was dropped and will never reach the stream"
            );
        }
    }
}

impl Writer {
    /// Append events until every sink is gone, then what is left. One transaction per batch, in the order the
    /// events were told. Run it as a task of its own.
    pub async fn run(mut self, database: Database) {
        let mut batch = Vec::with_capacity(BATCH);
        while self.receiver.recv_many(&mut batch, BATCH).await > 0 {
            append(&database, &batch).await;
            batch.clear();
        }
    }
}

/// Append `batch`, trying again a little later when the database refuses, and saying so when it gave up.
async fn append(database: &Database, batch: &[PendingEvent]) {
    for attempt in 1..=ATTEMPTS {
        match call_events::append_batch(database, batch).await {
            Ok(_) => return,
            Err(error) if attempt < ATTEMPTS => {
                tracing::warn!(%error, attempt, events = batch.len(), "call events could not be appended; trying again");
                tokio::time::sleep(RETRY_AFTER).await;
            }
            Err(error) => {
                let first = batch.first();
                tracing::error!(
                    %error,
                    events = batch.len(),
                    sip_call_id = first.map(|pending| pending.event.sip_call_id.as_str()),
                    organisation = ?first.map(|pending| pending.tenant.to_string()),
                    "call events could not be appended and are lost"
                );
            }
        }
    }
}

/// Tells the events of one call: stamps each with the call's identity and the time, and hands it to the sink.
#[derive(Clone)]
pub struct Emitter {
    sink: Arc<dyn CallEvents>,
    clock: Arc<dyn Clock>,
    tenant: TenantId,
    sip_call_id: String,
    call_id: Option<String>,
    external_ref: Option<String>,
}

impl Emitter {
    pub fn new(
        sink: Arc<dyn CallEvents>,
        clock: Arc<dyn Clock>,
        tenant: TenantId,
        sip_call_id: impl Into<String>,
        call_id: Option<String>,
        external_ref: Option<String>,
    ) -> Self {
        Self {
            sink,
            clock,
            tenant,
            sip_call_id: sip_call_id.into(),
            call_id,
            external_ref,
        }
    }

    /// Tell `kind` as having just happened to this call.
    pub fn emit(&self, kind: CallEventKind) {
        self.emit_with_row(kind, None);
    }

    /// Tell `kind` with the id the call's row was written under as the fallback: the call's own id is the
    /// row's when it was given one as it began, and the row's is the only name left when it could not be.
    pub fn emit_with_row(&self, kind: CallEventKind, row: Option<&str>) {
        self.sink.record(PendingEvent {
            tenant: self.tenant.clone(),
            event: CallEvent {
                at: self.clock.now(),
                call_id: self.call_id.clone().or_else(|| row.map(str::to_owned)),
                sip_call_id: self.sip_call_id.clone(),
                external_ref: self.external_ref.clone(),
                kind,
            },
        });
    }

    /// The call this tells events for, as the id it was given.
    pub fn call_id(&self) -> Option<&str> {
        self.call_id.as_deref()
    }
}

/// Why a caller left the queue by its failover route, as the stream tells it: the queue's longest wait running
/// out is a `timeout`, and nobody to offer the caller to (or the loop a bot agent's caller would go round) is
/// a `failover`.
pub(crate) fn left_by_failover(reason: FailoverReason) -> LeftReason {
    match reason {
        FailoverReason::MaxWait => LeftReason::Timeout,
        FailoverReason::Empty | FailoverReason::Looped => LeftReason::Failover,
    }
}

/// What the stream tells of how a caller's wait ended, from how the flow's executor recorded it, or `None` for
/// a wait that ended with an agent taking the caller (`queue.answered` is that, not a `queue.left`).
///
/// **`Ended` is told as `abandoned`.** It is the executor's word for a caller who was in the line when the
/// call ended some way other than their own hang-up (a flow that failed, an administrator ending the call
/// from the console, a line that could not be kept): the caller is gone from the line with no agent, which
/// is what a program counting waiting callers has to see, and none of the four reasons says it better. A
/// failover the executor recorded is told as `failover` here only as the total fallback: the failover is told
/// as it happens, with its own reason ([`left_by_failover`]), and this is never reached for it.
pub(crate) fn left_by_exit(exit: QueueExit) -> Option<LeftReason> {
    match exit {
        QueueExit::Answered => None,
        QueueExit::Abandoned | QueueExit::Ended => Some(LeftReason::Abandoned),
        QueueExit::FailedOver => Some(LeftReason::Failover),
        QueueExit::BrokeOut => Some(LeftReason::Breakout),
    }
}

/// How the caller's wait in the line ended, as the flow's executor recorded it: the last line of the trace that
/// speaks of a queue. A caller who joined and has no exit recorded yet left with the call, which the executor
/// calls `Ended`. `None` when the call never joined a queue.
pub(crate) fn how_the_wait_ended(trace: &[TraceEntry]) -> Option<QueueExit> {
    trace.iter().rev().find_map(|entry| match &entry.step {
        Step::LeftQueue { result, .. } => Some(*result),
        Step::JoinedQueue { .. } => Some(QueueExit::Ended),
        _ => None,
    })
}

/// A sink that keeps what it is given, for the tests of whatever tells events.
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct RecordedEvents {
    events: std::sync::Mutex<Vec<PendingEvent>>,
}

#[cfg(test)]
impl RecordedEvents {
    pub(crate) fn all(&self) -> Vec<PendingEvent> {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

#[cfg(test)]
impl CallEvents for RecordedEvents {
    fn record(&self, event: PendingEvent) {
        self.events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::SystemClock;

    fn pending(sip_call_id: &str) -> PendingEvent {
        PendingEvent {
            tenant: TenantId::new("00000000-0000-4000-8000-000000000001"),
            event: CallEvent {
                at: jiff::Timestamp::now(),
                call_id: None,
                sip_call_id: sip_call_id.to_owned(),
                external_ref: None,
                kind: CallEventKind::CallStarted,
            },
        }
    }

    #[test]
    fn a_full_channel_drops_the_event_and_never_waits() {
        let (sink, mut writer) = LiveCallEvents::new(2);
        for index in 0..5 {
            // Returns at once however many are told: nothing here is async, so a wait would hang the test.
            sink.record(pending(&format!("call-{index}@example.invalid")));
        }
        let mut kept = Vec::new();
        while let Ok(event) = writer.receiver.try_recv() {
            kept.push(event.event.sip_call_id);
        }
        // The control beside the drop: what fitted is kept, in order, and what did not is the later ones.
        assert_eq!(kept, ["call-0@example.invalid", "call-1@example.invalid"]);
    }

    #[test]
    fn each_way_a_wait_ends_is_told_as_one_of_the_four_reasons_or_as_an_answer() {
        assert_eq!(left_by_exit(QueueExit::Answered), None);
        assert_eq!(
            left_by_exit(QueueExit::Abandoned),
            Some(LeftReason::Abandoned)
        );
        assert_eq!(left_by_exit(QueueExit::Ended), Some(LeftReason::Abandoned));
        assert_eq!(
            left_by_exit(QueueExit::FailedOver),
            Some(LeftReason::Failover)
        );
        assert_eq!(
            left_by_exit(QueueExit::BrokeOut),
            Some(LeftReason::Breakout)
        );
        assert_eq!(
            left_by_failover(FailoverReason::MaxWait),
            LeftReason::Timeout
        );
        assert_eq!(
            left_by_failover(FailoverReason::Empty),
            LeftReason::Failover
        );
        assert_eq!(
            left_by_failover(FailoverReason::Looped),
            LeftReason::Failover
        );
    }

    #[test]
    fn the_wait_ends_the_way_the_last_queue_line_of_the_trace_says() {
        let at = jiff::Timestamp::UNIX_EPOCH;
        let queue = siphon_pbx_flow::ids::QueueId::from("support");
        let line = |step| TraceEntry {
            at,
            node: None,
            step,
        };
        let joined = || {
            line(Step::JoinedQueue {
                queue: queue.clone(),
                name: Some("Support".to_owned()),
            })
        };
        let left = |result| {
            line(Step::LeftQueue {
                queue: queue.clone(),
                result,
            })
        };
        // A call that never joined a queue has no wait to end.
        assert_eq!(how_the_wait_ended(&[]), None);
        // Joined and not yet out: the call ended with the caller in the line.
        assert_eq!(how_the_wait_ended(&[joined()]), Some(QueueExit::Ended));
        assert_eq!(
            how_the_wait_ended(&[joined(), left(QueueExit::BrokeOut)]),
            Some(QueueExit::BrokeOut)
        );
        // The last wait counts: a caller who was answered by a bot and put in the line again.
        assert_eq!(
            how_the_wait_ended(&[
                joined(),
                left(QueueExit::Answered),
                joined(),
                left(QueueExit::Abandoned),
            ]),
            Some(QueueExit::Abandoned)
        );
    }

    #[test]
    fn the_emitter_stamps_each_event_with_the_calls_identity() {
        let events = Arc::new(RecordedEvents::default());
        let emitter = Emitter::new(
            Arc::clone(&events) as Arc<dyn CallEvents>,
            Arc::new(SystemClock),
            TenantId::new("00000000-0000-4000-8000-000000000001"),
            "call-1@example.invalid",
            Some("11111111-1111-4111-8111-111111111111".to_owned()),
            Some("ref-1".to_owned()),
        );
        emitter.emit(CallEventKind::CallStarted);
        emitter.emit_with_row(CallEventKind::CallEnded, Some("row"));
        let told = events.all();
        assert_eq!(told.len(), 2);
        assert_eq!(told[0].event.sip_call_id, "call-1@example.invalid");
        assert_eq!(
            told[0].event.call_id.as_deref(),
            Some("11111111-1111-4111-8111-111111111111")
        );
        assert_eq!(told[0].event.external_ref.as_deref(), Some("ref-1"));
        // The id it was given wins over the row's: they are one id when it was given.
        assert_eq!(
            told[1].event.call_id.as_deref(),
            Some("11111111-1111-4111-8111-111111111111")
        );
        // With none given, the row's names the call.
        let unnamed = Emitter::new(
            Arc::clone(&events) as Arc<dyn CallEvents>,
            Arc::new(SystemClock),
            TenantId::new("00000000-0000-4000-8000-000000000001"),
            "call-2@example.invalid",
            None,
            None,
        );
        unnamed.emit(CallEventKind::CallStarted);
        unnamed.emit_with_row(CallEventKind::CallEnded, Some("row"));
        let told = events.all();
        assert_eq!(told[2].event.call_id, None);
        assert_eq!(told[3].event.call_id.as_deref(), Some("row"));
    }
}
