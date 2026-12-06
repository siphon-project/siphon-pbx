//! Freezing the call detail records: the worker that turns the queue `cdr::enqueue` fills into
//! stored, immutable records.
//!
//! **One row, one transaction.** The worker takes the earliest due row with `FOR UPDATE SKIP LOCKED`, reads the
//! call, its legs, its recordings and its organisation, builds the record ([`crate::cdr::build`]), stores it
//! (`ON CONFLICT (call_id) DO NOTHING`, so a second freeze of one call changes nothing) and deletes the row,
//! all in one transaction. Every node runs it: a row another node holds is skipped, and a node that dies
//! mid-freeze leaves the row to be taken up again.
//!
//! **A failure is kept and tried again.** A row that cannot be frozen (the database failed, a stored value
//! cannot be read) is logged as an error with its call and put back with a longer wait; it never blocks the
//! rows behind it, and it is never silently dropped, because a call without its record is a call that is not
//! billed. The one exception is a call that is no longer there: its record cannot be made, so the row is
//! dropped with an error naming the call and counted ([`counters`]).

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::cdr::{self, Organisation};
use crate::cdr_webhook;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::{TenantId, calls, outbox};

/// How often the worker looks at the queue: a row is due a few seconds after its call, so this is what a
/// record waits beyond the settle window.
const POLL_EVERY: Duration = Duration::from_secs(5);
/// The most rows one pass takes.
const PASS_LIMIT: usize = 200;
/// The wait after a first failed attempt; it doubles up to [`LONGEST_WAIT`].
const FIRST_RETRY: Duration = Duration::from_secs(30);
const LONGEST_WAIT: Duration = Duration::from_secs(3600);
/// The longest error kept on a row, in characters.
const MAX_ERROR: usize = 1000;

static FROZEN: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);

/// What this process has done since it started, for `/metrics`: records frozen, rows dropped because their
/// call was gone, and attempts that failed and were put back.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub frozen: u64,
    pub dropped: u64,
    pub failed: u64,
}

pub fn counters() -> Counters {
    Counters {
        frozen: FROZEN.load(Ordering::Relaxed),
        dropped: DROPPED.load(Ordering::Relaxed),
        failed: FAILED.load(Ordering::Relaxed),
    }
}

/// What the queue holds, for `/metrics`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Depth {
    /// Calls waiting to be frozen, due or not.
    pub queued: i64,
    /// Of those, the ones whose time has come: above zero for long means the worker is behind or failing.
    pub due: i64,
}

pub async fn depth(database: &Database) -> Result<Depth> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "SELECT count(*), count(*) FILTER (WHERE due_at <= now()) FROM cdr_outbox",
            &[],
        )
        .await?;
    Ok(Depth {
        queued: row.get(0),
        due: row.get(1),
    })
}

/// What one pass did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pass {
    pub frozen: usize,
    pub dropped: usize,
    pub failed: usize,
}

/// What became of one row.
enum Next {
    /// Nothing is due.
    Idle,
    Frozen,
    Dropped,
    Failed,
}

/// The worker.
#[derive(Clone)]
pub struct Worker {
    database: Database,
    /// Wakes the delivery worker when a freeze queued a record for a receiver.
    delivery_wake: Option<outbox::Wake>,
}

impl Worker {
    pub fn new(database: Database) -> Self {
        Self {
            database,
            delivery_wake: None,
        }
    }

    /// Wake `wake` (the CDR delivery worker's) after a freeze that queued a delivery, so the record goes now
    /// rather than at that worker's next poll.
    pub fn waking(mut self, wake: outbox::Wake) -> Self {
        self.delivery_wake = Some(wake);
        self
    }

    /// Work the queue until the process ends: a pass now, then one every few seconds.
    pub async fn run(self) {
        loop {
            if let Err(error) = self.freeze_due().await {
                tracing::warn!(%error, "the CDR freeze queue could not be worked; trying again shortly");
            }
            tokio::time::sleep(POLL_EVERY).await;
        }
    }

    /// Freeze every record that is due, at most 200 of them.
    pub async fn freeze_due(&self) -> Result<Pass> {
        let mut pass = Pass::default();
        for _ in 0..PASS_LIMIT {
            match self.freeze_next().await? {
                Next::Idle => break,
                Next::Frozen => pass.frozen += 1,
                Next::Dropped => pass.dropped += 1,
                Next::Failed => pass.failed += 1,
            }
        }
        Ok(pass)
    }

    async fn freeze_next(&self) -> Result<Next> {
        let mut connection = self.database.get().await?;
        let (call_id, tenant, attempts, result) = {
            let transaction = connection.transaction().await?;
            let Some(row) = transaction
                .query_opt(
                    "SELECT call_id::text, tenant_id::text, attempts FROM cdr_outbox
                     WHERE due_at <= now()
                     ORDER BY due_at, call_id
                     LIMIT 1
                     FOR UPDATE SKIP LOCKED",
                    &[],
                )
                .await?
            else {
                return Ok(Next::Idle);
            };
            let call_id: String = row.get(0);
            let tenant = TenantId::new(row.get::<_, String>(1));
            let attempts: i32 = row.get(2);
            let result = freeze(&transaction, &call_id, &tenant).await;
            match &result {
                Ok(_) => {
                    transaction
                        .execute(
                            "DELETE FROM cdr_outbox WHERE call_id = $1::text::uuid",
                            &[&call_id],
                        )
                        .await?;
                    transaction.commit().await?;
                }
                // Rolled back when the transaction drops, which also leaves the row as it was.
                Err(_) => drop(transaction),
            }
            (call_id, tenant, attempts, result)
        };
        match result {
            Ok(Frozen::Stored { queued }) => {
                FROZEN.fetch_add(1, Ordering::Relaxed);
                if let (true, Some(wake)) = (queued > 0, &self.delivery_wake) {
                    wake.wake();
                }
                tracing::debug!(%call_id, tenant = %tenant.as_str(), "a call's record was frozen");
                Ok(Next::Frozen)
            }
            Ok(Frozen::CallGone) => {
                DROPPED.fetch_add(1, Ordering::Relaxed);
                tracing::error!(
                    %call_id,
                    tenant = %tenant.as_str(),
                    "a call's record cannot be made because the call is no longer in the history; the queue entry is dropped"
                );
                Ok(Next::Dropped)
            }
            Err(error) => {
                FAILED.fetch_add(1, Ordering::Relaxed);
                tracing::error!(
                    %call_id,
                    tenant = %tenant.as_str(),
                    attempts = attempts + 1,
                    %error,
                    "a call's record could not be frozen; it is tried again later"
                );
                let wait = outbox::backoff(FIRST_RETRY, LONGEST_WAIT, attempts + 1).as_secs_f64();
                let reason: String = error.to_string().chars().take(MAX_ERROR).collect();
                connection
                    .execute(
                        "UPDATE cdr_outbox
                         SET attempts = attempts + 1, last_error = $2,
                             due_at = now() + make_interval(secs => $3)
                         WHERE call_id = $1::text::uuid",
                        &[&call_id, &reason, &wait],
                    )
                    .await?;
                Ok(Next::Failed)
            }
        }
    }
}

enum Frozen {
    /// The record is in `cdrs`, written now or by an earlier freeze, with `queued` deliveries written for it
    /// by this freeze.
    Stored {
        queued: u64,
    },
    CallGone,
}

/// Build and store the record of `call_id`, inside the caller's transaction.
async fn freeze(
    transaction: &tokio_postgres::Transaction<'_>,
    call_id: &str,
    tenant: &TenantId,
) -> Result<Frozen> {
    let Some((call, node)) = calls::for_cdr(transaction, tenant, call_id).await? else {
        return Ok(Frozen::CallGone);
    };
    let organisation = transaction
        .query_opt(
            "SELECT id::text, external_ref, name FROM tenants WHERE id = $1::text::uuid",
            &[&tenant.as_str()],
        )
        .await?
        .map(|row| Organisation {
            id: row.get(0),
            external_ref: row.get(1),
            name: row.get(2),
        })
        .ok_or(Error::NotFound("organisation"))?;
    let recordings: Vec<String> = transaction
        .query(
            "SELECT id::text FROM call_recordings WHERE call_id = $1::text::uuid ORDER BY position",
            &[&call_id],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    let cdr_id: String = transaction
        .query_one("SELECT gen_random_uuid()::text", &[])
        .await?
        .get(0);
    let record = cdr::build(&cdr_id, &call, &recordings, &organisation, node.as_deref());
    let stored = crate::error::to_stored("call detail record", &record)?;
    let inserted = transaction
        .query_opt(
            "INSERT INTO cdrs (call_id, tenant_id, started_at, ended_at, record)
             VALUES ($1::text::uuid, $2::text::uuid, $3, $4, $5::text::jsonb)
             ON CONFLICT (call_id) DO NOTHING
             RETURNING seq",
            &[
                &call_id,
                &tenant.as_str(),
                &crate::time::system_time(record.started_at),
                &crate::time::system_time(record.ended_at),
                &stored,
            ],
        )
        .await?;
    // Queued in this transaction, so a record is never frozen without the deliveries it is owed. A second
    // freeze of the same call inserted nothing and queues nothing: the first one did.
    let queued = match inserted {
        Some(row) => cdr_webhook::enqueue(transaction, row.get(0), tenant).await?,
        None => 0,
    };
    Ok(Frozen::Stored { queued })
}
