//! One leader among the siphon-pbx processes sharing a database, for the work only one may do.
//!
//! A deployment-wide sweep — expiring recorded audio, dropping captured traffic past its window — must
//! run somewhere, and must not run in two places at once. The lease is one row, `cluster_leader`, naming
//! the process (its `instances` row) that holds it and when it runs out. Every process tries to claim or
//! renew it on each heartbeat with [`claim`], one statement that succeeds only when the lease has run out
//! or is already the caller's. Expiry is the database's `now()` and never a node's clock, so two nodes
//! whose clocks disagree cannot both believe they lead.
//!
//! **Leader-only work runs inside [`hold`]**, a transaction that has re-read the lease as the caller's
//! and locked its row. That is what makes a node that lost the lease stop at once rather than at its next
//! beat — it cannot start the work — and what keeps the work from overlapping a takeover: another node's
//! claim waits on the row lock until the work commits or the connection dies with its holder.
//!
//! The lease replaces the session-level advisory locks the sweeps took before. Those were held per
//! connection, so a reconnect dropped one silently, and they said nothing about which node should sweep.

use std::time::Duration;

use tokio_postgres::Transaction;

use crate::db::{Connection, Database};
use crate::error::{Error, Result};
use crate::instances::{HEARTBEAT_EVERY, Registration};
use crate::migrate::INSTANCE_LIVENESS;

/// How long a claimed lease lasts before another process may take it.
///
/// Two heartbeats: a leader that renews on time never lapses, and one missed beat (a slow database, a
/// long pause) is absorbed rather than handing the lease over. A leader that stops renewing is replaced
/// at the first beat of another node after the lease runs out — within two heartbeats of its first
/// missed renewal.
pub const LEASE: Duration = Duration::from_secs(20);

// A lease shorter than a heartbeat would lapse between two on-time renewals, and leadership would flap.
const _: () = assert!(LEASE.as_secs() > HEARTBEAT_EVERY.as_secs());
// A takeover is due by the time the old leader stops counting as live, so the System view never shows a
// live leader the membership has already dropped.
const _: () = assert!(LEASE.as_secs() + HEARTBEAT_EVERY.as_secs() <= INSTANCE_LIVENESS.as_secs());

/// How long a claim waits for the lease row when leader-only work holds it.
///
/// Bounded so a long sweep never stalls the heartbeat it shares a loop with: the instance row is refreshed
/// before the claim, and the next beat follows a claim that gave up.
const CLAIM_LOCK_TIMEOUT: &str = "2s";

/// What a claim found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lease {
    /// The caller holds the lease, claimed now or renewed.
    Held,
    /// Another process holds an unexpired lease.
    HeldElsewhere,
    /// Leader-only work holds the lease row right now, so the claim could not read it in time. The leader
    /// is whoever was leading; the next beat asks again.
    Busy,
}

/// Claim the lease for `registration`'s process, or renew it, for `lease` from the database's `now()`.
///
/// One statement: an insert when there is no lease row, otherwise an update that only applies when the
/// lease has run out or is already the caller's. Its `RETURNING` row is the answer, so no second read can
/// disagree with it. The heartbeat passes [`LEASE`]; a test passes something short.
pub async fn claim(
    database: &Database,
    registration: &Registration,
    lease: Duration,
) -> Result<Lease> {
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .batch_execute(&format!("SET LOCAL lock_timeout = '{CLAIM_LOCK_TIMEOUT}'"))
        .await?;
    let lease_seconds = lease.as_secs_f64();
    let claimed = transaction
        .query_opt(
            "INSERT INTO cluster_leader (instance_id, expires_at)
             VALUES ($1::text::uuid, now() + make_interval(secs => $2))
             ON CONFLICT (singleton) DO UPDATE
               SET instance_id = excluded.instance_id, expires_at = excluded.expires_at
               WHERE cluster_leader.expires_at <= now()
                  OR cluster_leader.instance_id = excluded.instance_id
             RETURNING instance_id::text",
            &[&registration.id, &lease_seconds],
        )
        .await;
    let claimed = match claimed {
        Ok(row) => row,
        Err(error) if is_lock_timeout(&error) => return Ok(Lease::Busy),
        Err(error) => return Err(Error::Database(error)),
    };
    transaction.commit().await?;
    Ok(match claimed {
        Some(_) => Lease::Held,
        None => Lease::HeldElsewhere,
    })
}

/// Start leader-only work: a transaction in which `registration`'s process holds the lease, unexpired by
/// the database's clock, with the lease row locked against a takeover until it commits. `None` when the
/// caller does not hold the lease, in which case the work must not run.
///
/// The work runs in the transaction this returns and commits it; dropping it rolls back and releases the
/// row. Keep it short — while it is open, every claim, the leader's own renewal included, waits on it for
/// up to two seconds and then tries again a beat later.
pub async fn hold<'a>(
    connection: &'a mut Connection,
    registration: &Registration,
) -> Result<Option<Transaction<'a>>> {
    let transaction = connection.transaction().await?;
    let held = transaction
        .query_opt(
            "SELECT 1 FROM cluster_leader
             WHERE instance_id = $1::text::uuid AND expires_at > now()
             FOR SHARE",
            &[&registration.id],
        )
        .await?
        .is_some();
    if !held {
        return Ok(None);
    }
    Ok(Some(transaction))
}

/// What one turn of a leader-only sweep came to, which decides when it is tried again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Turn {
    /// It ran, as the leader.
    Ran,
    /// This process does not lead, so it did not run.
    NotLeader,
    /// It was tried as the leader and failed.
    Failed,
}

/// How long to wait before the next turn of a sweep that runs every `every` as the leader.
///
/// A process that does not lead asks again at the next heartbeat rather than a whole period later, so the
/// node that takes over — or a single node whose predecessor's lease had not yet run out when it started —
/// sweeps within a beat of leading instead of hours later.
pub fn wait_after(turn: Turn, every: Duration) -> Duration {
    match turn {
        Turn::Ran | Turn::Failed => every,
        Turn::NotLeader => HEARTBEAT_EVERY.min(every),
    }
}

/// Whether `error` is Postgres giving up on a lock after `lock_timeout`.
fn is_lock_timeout(error: &tokio_postgres::Error) -> bool {
    error.code() == Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sweep_that_ran_or_failed_waits_its_whole_period() {
        let every = Duration::from_secs(6 * 60 * 60);
        assert_eq!(wait_after(Turn::Ran, every), every);
        assert_eq!(wait_after(Turn::Failed, every), every);
    }

    #[test]
    fn a_process_that_does_not_lead_asks_again_at_the_next_beat() {
        let every = Duration::from_secs(6 * 60 * 60);
        assert_eq!(wait_after(Turn::NotLeader, every), HEARTBEAT_EVERY);
        // Never later than the sweep's own period, however short that is.
        let short = Duration::from_secs(1);
        assert_eq!(wait_after(Turn::NotLeader, short), short);
    }
}
