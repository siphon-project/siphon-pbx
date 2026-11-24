//! The sweep that enforces [`crate::retention`]: what is deleted, for whom, and how.
//!
//! **Leader only**, like every deployment-wide sweep: each batch is its own short transaction inside
//! [`crate::leader::hold`], so a node that loses the lease stops at the next batch and none holds the lease
//! row locked for the length of a sweep. A batch is small (audio is large) and a full one is followed by a
//! short pause, so a backlog is worked off without starving the calls the same database is answering.
//!
//! **Per organisation**, because the window is one: each organisation's rows are deleted by its own window,
//! and an organisation under legal hold is not visited at all. A call under hold keeps its recording whatever
//! the window says. The kinds this release sweeps are recorded audio, finished recording uploads and SIP
//! traces; [`crate::retention::Kind::is_swept`] is the list, and each step answers [`Swept`] so the sweep can
//! say what it did.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::TenantId;
use crate::capture::{self, TracePolicy};
use crate::db::Database;
use crate::error::Result;
use crate::instances::Registration;
use crate::recording_upload::DELIVERED_KEPT_DAYS;
use crate::retention::{self, Fallbacks, Kind, Policy, Retention};
use crate::time;

/// How many recording parts one batch deletes. Audio rows are large, so this is the small one.
const RECORDING_BATCH: i64 = 50;
/// How many finished uploads one batch deletes.
const OUTBOX_BATCH: i64 = 500;
/// The pause after a batch that was full, so what is left does not starve the calls the database answers.
const PAUSE: Duration = Duration::from_millis(100);

/// What one step of a sweep removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Swept {
    pub kind: Kind,
    pub rows: u64,
    pub bytes: u64,
}

pub(crate) struct Organisation {
    pub(crate) id: TenantId,
    pub(crate) held: bool,
}

pub(crate) async fn organisations(database: &Database) -> Result<Vec<Organisation>> {
    let connection = database.get().await?;
    Ok(connection
        .query(
            "SELECT id::text, legal_hold_at IS NOT NULL FROM tenants ORDER BY created_at, id",
            &[],
        )
        .await?
        .iter()
        .map(|row| Organisation {
            id: TenantId::new(row.get::<_, String>(0)),
            held: row.get(1),
        })
        .collect())
}

/// Whether `registration`'s process holds the leader lease right now.
pub(crate) async fn leads(database: &Database, registration: &Registration) -> Result<bool> {
    let mut connection = database.get().await?;
    Ok(crate::leader::hold(&mut connection, registration)
        .await?
        .is_some())
}

/// Delete batches of `statement` until one comes back short, each in its own leader transaction.
/// `statement` answers the rows and bytes it removed. `None` when the lease was lost before the first batch;
/// whatever was removed before it was lost is answered.
async fn in_batches(
    database: &Database,
    registration: &Registration,
    statement: &str,
    parameters: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    batch: i64,
) -> Result<Option<(u64, u64)>> {
    let (mut rows, mut bytes) = (0u64, 0u64);
    let mut first = true;
    loop {
        let mut connection = database.get().await?;
        let Some(transaction) = crate::leader::hold(&mut connection, registration).await? else {
            return Ok(if first { None } else { Some((rows, bytes)) });
        };
        let removed = transaction.query_one(statement, parameters).await?;
        transaction.commit().await?;
        first = false;
        let count = u64::try_from(removed.get::<_, i64>(0)).unwrap_or(0);
        rows += count;
        bytes += u64::try_from(removed.get::<_, i64>(1)).unwrap_or(0);
        if count < u64::try_from(batch).unwrap_or(0) {
            return Ok(Some((rows, bytes)));
        }
        tokio::time::sleep(PAUSE).await;
    }
}

/// Delete `tenant`'s recorded audio created before `cutoff`, except what a hold keeps: a call held, or the
/// organisation. Answers rows and bytes, `None` when this process does not lead.
pub async fn recordings(
    database: &Database,
    registration: &Registration,
    tenant: &TenantId,
    cutoff: jiff::Timestamp,
) -> Result<Option<(u64, u64)>> {
    in_batches(
        database,
        registration,
        "WITH doomed AS (
             SELECT call_id, position FROM call_recordings
             WHERE tenant_id = $1::text::uuid AND created_at < $2
               AND NOT EXISTS (SELECT 1 FROM calls
                               WHERE calls.id = call_recordings.call_id AND calls.legal_hold_at IS NOT NULL)
               AND NOT EXISTS (SELECT 1 FROM tenants
                               WHERE tenants.id = call_recordings.tenant_id AND tenants.legal_hold_at IS NOT NULL)
             ORDER BY created_at
             LIMIT $3
         ), gone AS (
             DELETE FROM call_recordings USING doomed
             WHERE call_recordings.call_id = doomed.call_id AND call_recordings.position = doomed.position
             RETURNING length(call_recordings.audio) AS bytes
         )
         SELECT count(*)::bigint, coalesce(sum(bytes), 0)::bigint FROM gone",
        &[&tenant.as_str(), &time::system_time(cutoff), &RECORDING_BATCH],
        RECORDING_BATCH,
    )
    .await
}

/// Delete `tenant`'s finished recording uploads: a delivered one delivered before `delivered_before`, a dead
/// one created before `dead_before`. One still queued is never touched. Not for a held organisation.
pub async fn outboxes(
    database: &Database,
    registration: &Registration,
    tenant: &TenantId,
    delivered_before: jiff::Timestamp,
    dead_before: jiff::Timestamp,
) -> Result<Option<(u64, u64)>> {
    in_batches(
        database,
        registration,
        "WITH doomed AS (
             SELECT call_id FROM recording_upload_outbox
             WHERE tenant_id = $1::text::uuid
               AND ((state = 'delivered' AND delivered_at < $2) OR (state = 'dead' AND created_at < $3))
               AND NOT EXISTS (SELECT 1 FROM tenants
                               WHERE tenants.id = recording_upload_outbox.tenant_id
                                 AND tenants.legal_hold_at IS NOT NULL)
             LIMIT $4
         ), gone AS (
             DELETE FROM recording_upload_outbox USING doomed
             WHERE recording_upload_outbox.call_id = doomed.call_id
             RETURNING 1
         )
         SELECT count(*)::bigint, 0::bigint FROM gone",
        &[
            &tenant.as_str(),
            &time::system_time(delivered_before),
            &time::system_time(dead_before),
            &OUTBOX_BATCH,
        ],
        OUTBOX_BATCH,
    )
    .await
}

fn before(now: jiff::Timestamp, days: i32) -> jiff::Timestamp {
    now - jiff::SignedDuration::from_hours(24 * i64::from(days))
}

/// One sweep of everything this release enforces, as the leader. `None` when this process does not lead
/// (nothing was deleted). Otherwise each step that ran, in order.
///
/// **No policy reproduces what the deployment always did**: recorded audio by its configured window,
/// finished uploads by the fixed rule (delivered after [`DELIVERED_KEPT_DAYS`], dead with the recordings),
/// SIP traces by their configured window.
pub async fn run(
    database: &Database,
    registration: &Registration,
    fallbacks: Fallbacks,
    now: jiff::Timestamp,
) -> Result<Option<Vec<Swept>>> {
    if !leads(database, registration).await? {
        return Ok(None);
    }
    let policy = {
        let connection = database.get().await?;
        retention::load_policy(&*connection).await?
    };
    let mut swept = Vec::new();
    for organisation in organisations(database).await? {
        if organisation.held {
            continue;
        }
        let choices = {
            let connection = database.get().await?;
            retention::load_choices(&*connection, &organisation.id).await?
        };
        let resolved = retention::resolve(&policy, fallbacks, &choices, false);
        if let Retention::Days { days, .. } = resolved[&Kind::Recordings] {
            match recordings(database, registration, &organisation.id, before(now, days)).await? {
                Some((rows, bytes)) => swept.push(Swept {
                    kind: Kind::Recordings,
                    rows,
                    bytes,
                }),
                None => return Ok(Some(swept)),
            }
        }
        let (delivered_before, dead_before) = outbox_cutoffs(&policy, &resolved, fallbacks, now);
        match outboxes(
            database,
            registration,
            &organisation.id,
            delivered_before,
            dead_before,
        )
        .await?
        {
            Some((rows, bytes)) => swept.push(Swept {
                kind: Kind::DeliveryOutboxes,
                rows,
                bytes,
            }),
            None => return Ok(Some(swept)),
        }
    }
    let trace_days =
        match retention::resolve(&policy, fallbacks, &BTreeMap::new(), false)[&Kind::SipTraces] {
            Retention::Days { days, .. } => u16::try_from(days).unwrap_or(u16::MAX),
            _ => fallbacks.capture_days,
        };
    let trace_policy = TracePolicy {
        retention_days: trace_days,
        max_bytes: policy.limits.sip_traces_max_bytes,
    };
    if let Some(pruned) = capture::prune_with(database, registration, trace_policy, now).await? {
        swept.push(Swept {
            kind: Kind::SipTraces,
            rows: pruned.dropped.len() as u64,
            bytes: pruned.freed_bytes,
        });
    }
    Ok(Some(swept))
}

/// When a finished upload is old enough to go: the deployment's fixed rule while it has no policy for them,
/// otherwise the one window for both.
fn outbox_cutoffs(
    policy: &Policy,
    resolved: &BTreeMap<Kind, Retention>,
    fallbacks: Fallbacks,
    now: jiff::Timestamp,
) -> (jiff::Timestamp, jiff::Timestamp) {
    match (
        policy.rules.contains_key(&Kind::DeliveryOutboxes),
        resolved[&Kind::DeliveryOutboxes],
    ) {
        (true, Retention::Days { days, .. }) => (before(now, days), before(now, days)),
        _ => (
            before(now, i32::from(DELIVERED_KEPT_DAYS)),
            before(now, i32::from(fallbacks.recording_days)),
        ),
    }
}
