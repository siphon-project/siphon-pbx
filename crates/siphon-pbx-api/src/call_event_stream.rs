//! What a node does to serve `GET /calls/events`: one poller of the `call_events` log, and the streams it feeds.
//!
//! **One poller per node, only while a stream is open.** The first stream to connect starts it, the last to leave
//! stops it, so a node nobody follows reads nothing. It reads the whole log after the last event it has seen
//! every [`POLL_INTERVAL`] and hands each event to every stream over a [`broadcast`] channel; a stream keeps only
//! its own organisation's. Reading Postgres is what puts every node's events in one order, so a program sees the
//! same stream whichever node it is connected to.
//!
//! **Nothing is lost to a slow reader.** A stream that falls more than [`BUFFERED_EVENTS`] behind is told so by
//! the channel (`Lagged`), and reads what it missed from Postgres at its own cursor before it carries on. A
//! stream that resumes after a disconnect starts the same way. A stream only ever hands on an event whose
//! cursor is past the last it handed on, so an event that arrives both ways is sent once.
//!
//! **A cap per organisation.** One organisation may have [`STREAMS_PER_ORGANISATION`] streams open on a node:
//! a stream holds a task and a share of every poll, and a program that opens them in a loop should be told.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::call_events::{self, MAX_PAGE, StoredEvent};
use siphon_pbx_core::cdr::Cursor;
use siphon_pbx_core::db::Database;
use tokio::sync::{broadcast, watch};
use tokio::task::JoinHandle;

/// How often the poller reads the log. A call's moment reaches a client within this and the time a read takes.
pub const POLL_INTERVAL: Duration = Duration::from_millis(200);

/// How many events the channel between the poller and the streams holds for a stream that has not read them.
pub const BUFFERED_EVENTS: usize = 1024;

/// How many streams one organisation may have open on a node.
pub const STREAMS_PER_ORGANISATION: usize = 10;

/// An organisation already has [`STREAMS_PER_ORGANISATION`] streams open here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TooManyStreams;

/// The poller and the streams of one node. Held in `AppState`.
#[derive(Debug)]
pub struct CallEventStreams {
    poll_interval: Duration,
    buffered_events: usize,
    streams_per_organisation: usize,
    inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    /// Running while at least one stream is open.
    poller: Option<Poller>,
    /// How many streams each organisation has open.
    open: HashMap<TenantId, usize>,
}

/// The task that reads the log, and the channel it publishes on. Dropping it stops the task.
#[derive(Debug)]
struct Poller {
    sender: broadcast::Sender<Arc<StoredEvent>>,
    /// `true` once the poller has fixed the point in the log it publishes after.
    started: watch::Receiver<bool>,
    task: JoinHandle<()>,
}

impl Drop for Poller {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Default for CallEventStreams {
    fn default() -> Self {
        Self::new(POLL_INTERVAL, BUFFERED_EVENTS, STREAMS_PER_ORGANISATION)
    }
}

impl CallEventStreams {
    /// A node's streams that poll every `poll_interval`, buffer `buffered_events` events per stream and let an
    /// organisation open `streams_per_organisation`. Tests make these small, so a stream laps and a cap is
    /// reached without thousands of events.
    pub fn new(
        poll_interval: Duration,
        buffered_events: usize,
        streams_per_organisation: usize,
    ) -> Self {
        Self {
            poll_interval,
            buffered_events: buffered_events.max(1),
            streams_per_organisation,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// Open a stream for `tenant`, starting the poller if it is the first. The returned stream sees every event
    /// the poller reads from now on; what came before it is read from Postgres by whoever opens it.
    ///
    /// Must be called before reading where the stream starts, so no event falls between the two.
    pub fn open(
        self: &Arc<Self>,
        database: &Database,
        tenant: &TenantId,
    ) -> Result<Subscription, TooManyStreams> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let inner = &mut *guard;
        let open = inner.open.get(tenant).copied().unwrap_or(0);
        if open >= self.streams_per_organisation {
            return Err(TooManyStreams);
        }
        let poller = inner
            .poller
            .get_or_insert_with(|| Poller::start(database.clone(), self));
        let receiver = poller.sender.subscribe();
        let started = poller.started.clone();
        inner.open.insert(tenant.clone(), open + 1);
        Ok(Subscription {
            receiver,
            started,
            _open: OpenStream {
                streams: Arc::clone(self),
                tenant: tenant.clone(),
            },
        })
    }

    /// How many streams are open on this node, for the tests that check the count drains.
    pub fn open_streams(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .open
            .values()
            .sum()
    }

    /// Whether the poller is running, for the tests that check it stops with the last stream.
    pub fn polling(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .poller
            .is_some()
    }
}

/// One open stream's side of the channel, and its place in the count. Dropping it frees the place.
#[derive(Debug)]
pub struct Subscription {
    pub receiver: broadcast::Receiver<Arc<StoredEvent>>,
    started: watch::Receiver<bool>,
    _open: OpenStream,
}

/// The poller stopped before it found where the log ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PollerGone;

impl Subscription {
    /// Wait until the poller has fixed the point in the log it publishes after.
    ///
    /// **A stream must not finish reading the log before this.** The poller finds its own starting point when
    /// the first stream of a node starts it, and an event committed before that point but after the stream's
    /// own read would reach neither the channel nor the stream. A stream that first waits for this and then reads
    /// the log from its cursor reads at least up to that point, so the channel carries on exactly where its read
    /// stopped, and what arrives both ways is dropped by its cursor.
    pub async fn until_polling(&mut self) -> Result<(), PollerGone> {
        self.started
            .wait_for(|started| *started)
            .await
            .map(|_| ())
            .map_err(|_| PollerGone)
    }
}

#[derive(Debug)]
struct OpenStream {
    streams: Arc<CallEventStreams>,
    tenant: TenantId,
}

impl Drop for OpenStream {
    fn drop(&mut self) {
        let mut guard = self
            .streams
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let inner = &mut *guard;
        if let Some(open) = inner.open.get_mut(&self.tenant) {
            *open = open.saturating_sub(1);
            if *open == 0 {
                inner.open.remove(&self.tenant);
            }
        }
        if inner.open.is_empty() {
            inner.poller = None;
        }
    }
}

impl Poller {
    fn start(database: Database, streams: &CallEventStreams) -> Self {
        let (sender, _) = broadcast::channel(streams.buffered_events);
        let (started_sender, started) = watch::channel(false);
        let task = tokio::spawn(poll(
            database,
            sender.clone(),
            started_sender,
            streams.poll_interval,
        ));
        Self {
            sender,
            started,
            task,
        }
    }
}

/// Read the log after the newest event visible when this started, for as long as it is not stopped, and publish
/// what is read. A read that fails is logged and tried again at the next interval: a stream that misses nothing
/// is worth more than one that ends at the first hiccup, and every stream catches up from Postgres anyway.
async fn poll(
    database: Database,
    sender: broadcast::Sender<Arc<StoredEvent>>,
    started: watch::Sender<bool>,
    interval: Duration,
) {
    let mut after: Option<Cursor> = loop {
        match newest(&database).await {
            Ok(newest) => {
                // Every stream waits for this before it finishes reading the log: see `Subscription::until_polling`.
                started.send_replace(true);
                break newest;
            }
            Err(error) => {
                tracing::error!(%error, "the call events poller could not find where the log ends; trying again");
                tokio::time::sleep(interval).await;
            }
        }
    };
    loop {
        let more = match read(&database, after.as_ref()).await {
            Ok(page) => {
                for event in page.events {
                    after = Some(event.cursor);
                    // No receiver is not an error: the last stream is leaving and the poller is about to stop.
                    let _ = sender.send(Arc::new(event));
                }
                page.more
            }
            Err(error) => {
                tracing::error!(%error, "the call events poller could not read the log; trying again");
                false
            }
        };
        if !more {
            tokio::time::sleep(interval).await;
        }
    }
}

async fn newest(database: &Database) -> siphon_pbx_core::Result<Option<Cursor>> {
    let connection = database.get().await?;
    call_events::newest_committed_cursor(&*connection).await
}

async fn read(
    database: &Database,
    after: Option<&Cursor>,
) -> siphon_pbx_core::Result<call_events::Page> {
    let connection = database.get().await?;
    call_events::read_all_after(&*connection, after, MAX_PAGE).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_is_counted_per_organisation_and_the_count_drops_when_it_closes() {
        // The count and the cap are the whole of what is checked without a database: opening needs one to
        // start the poller, which the API tests do. This keeps the arithmetic of the drop honest.
        let streams = Arc::new(CallEventStreams::new(Duration::from_millis(10), 4, 2));
        assert_eq!(streams.open_streams(), 0);
        assert!(!streams.polling());
        let (sender, receiver) = broadcast::channel(1);
        drop(sender);
        let tenant = TenantId::new("00000000-0000-4000-8000-000000000001");
        {
            let mut inner = streams.inner.lock().unwrap();
            inner.open.insert(tenant.clone(), 1);
        }
        let (_started_sender, started) = watch::channel(true);
        let subscription = Subscription {
            receiver,
            started,
            _open: OpenStream {
                streams: Arc::clone(&streams),
                tenant: tenant.clone(),
            },
        };
        assert_eq!(streams.open_streams(), 1);
        drop(subscription);
        assert_eq!(streams.open_streams(), 0);
        assert!(!streams.polling());
    }

    fn subscription_waiting_on(started: watch::Receiver<bool>) -> Subscription {
        let streams = Arc::new(CallEventStreams::new(Duration::from_millis(10), 4, 2));
        let (_sender, receiver) = broadcast::channel(1);
        Subscription {
            receiver,
            started,
            _open: OpenStream {
                streams,
                tenant: TenantId::new("00000000-0000-4000-8000-000000000001"),
            },
        }
    }

    #[tokio::test]
    async fn a_stream_waits_until_the_poller_has_fixed_where_it_starts_and_not_longer() {
        let (sender, started) = watch::channel(false);
        let mut subscription = subscription_waiting_on(started);
        // Not before: the poller has not found where the log ends yet.
        assert!(
            tokio::time::timeout(Duration::from_millis(50), subscription.until_polling())
                .await
                .is_err()
        );
        // The control: once it has, the wait ends at once.
        sender.send_replace(true);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), subscription.until_polling()).await,
            Ok(Ok(()))
        );
    }

    #[tokio::test]
    async fn a_poller_gone_before_it_started_is_said_so_rather_than_waited_on() {
        let (sender, started) = watch::channel(false);
        let mut subscription = subscription_waiting_on(started);
        drop(sender);
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), subscription.until_polling()).await,
            Ok(Err(PollerGone))
        );
    }
}
