//! The sweep that enforces [`crate::retention`]: what is deleted, for whom, and how.
//!
//! **Leader only**, like every deployment-wide sweep: each batch is its own short transaction inside
//! [`crate::leader::hold`], so a node that loses the lease stops at the next batch and none holds the lease
//! row locked for the length of a sweep. A batch is small (audio is large) and a full one is followed by a
//! short pause, so a backlog is worked off without starving the calls the same database is answering.
//!
//! **Per organisation**, because the window is one: each organisation's rows are deleted by its own window,
//! and an organisation under legal hold is not visited at all. A call under hold keeps its recording whatever
//! the window says. The kinds this release sweeps are recorded audio, finished recording uploads, SIP
//! traces, transcripts, voicemail, the call history itself, the call detail records and the audit log; [`crate::retention::Kind::is_swept`] is the list, and each step answers [`Swept`] so the sweep can
//! say what it did.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::TenantId;
use crate::capture::{self, TracePolicy};
use crate::db::Database;
use crate::error::Result;
use crate::instances::Registration;
use crate::message_waiting::{self, Notifier};
use crate::recording_upload::DELIVERED_KEPT_DAYS;
use crate::retention::{self, Fallbacks, Kind, Policy, Retention};
use crate::time;
use crate::voicemail;
use siphon_pbx_flow::ids::MailboxId;

/// How many recording parts one batch deletes. Audio rows are large, so this is the small one.
const RECORDING_BATCH: i64 = 50;
/// How many finished uploads one batch deletes.
const OUTBOX_BATCH: i64 = 500;
/// How many transcripts one batch deletes.
const TRANSCRIPT_BATCH: i64 = 500;
/// How many calls one batch deletes, each with its legs, transcript and finished upload.
const CALL_BATCH: i64 = 500;
/// How many call detail records one batch deletes. A record is small.
const CDR_BATCH: i64 = 1000;
/// How many audit rows one batch deletes. A row is small.
const AUDIT_BATCH: i64 = 5000;
/// How many voicemail messages one batch deletes. Each carries its audio.
const VOICEMAIL_BATCH: i64 = 100;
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
pub(crate) async fn in_batches(
    database: &Database,
    registration: &Registration,
    statement: &str,
    parameters: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    batch: i64,
) -> Result<Option<(u64, u64)>> {
    batches(
        database,
        registration,
        statement,
        parameters,
        batch,
        &mut |_| {},
    )
    .await
}

/// [`in_batches`], handing each batch's statement answer to `each` as well, for a statement that answers more
/// than the two counts (the voicemail steps answer which mailboxes lost messages).
async fn batches(
    database: &Database,
    registration: &Registration,
    statement: &str,
    parameters: &[&(dyn tokio_postgres::types::ToSql + Sync)],
    batch: i64,
    each: &mut (dyn FnMut(&tokio_postgres::Row) + Send),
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
        each(&removed);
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

/// Delete `tenant`'s finished CDR deliveries by the same rule as [`outboxes`]. One still queued is never
/// touched. Not for a held organisation.
pub async fn cdr_outboxes(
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
             SELECT id FROM cdr_delivery_outbox
             WHERE tenant_id = $1::text::uuid
               AND ((state = 'delivered' AND delivered_at < $2) OR (state = 'dead' AND created_at < $3))
               AND NOT EXISTS (SELECT 1 FROM tenants
                               WHERE tenants.id = cdr_delivery_outbox.tenant_id
                                 AND tenants.legal_hold_at IS NOT NULL)
             LIMIT $4
         ), gone AS (
             DELETE FROM cdr_delivery_outbox USING doomed
             WHERE cdr_delivery_outbox.id = doomed.id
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

/// Delete `tenant`'s transcripts created before `cutoff`, except what a hold keeps: a call held, or the
/// organisation. The call's own record stays; that is the call history's.
pub async fn transcripts(
    database: &Database,
    registration: &Registration,
    tenant: &TenantId,
    cutoff: jiff::Timestamp,
) -> Result<Option<(u64, u64)>> {
    in_batches(
        database,
        registration,
        "WITH doomed AS (
             SELECT call_id FROM call_transcripts
             WHERE tenant_id = $1::text::uuid AND created_at < $2
               AND NOT EXISTS (SELECT 1 FROM calls
                               WHERE calls.id = call_transcripts.call_id AND calls.legal_hold_at IS NOT NULL)
               AND NOT EXISTS (SELECT 1 FROM tenants
                               WHERE tenants.id = call_transcripts.tenant_id AND tenants.legal_hold_at IS NOT NULL)
             ORDER BY created_at
             LIMIT $3
         ), gone AS (
             DELETE FROM call_transcripts USING doomed
             WHERE call_transcripts.call_id = doomed.call_id
             RETURNING pg_column_size(call_transcripts.segments) AS bytes
         )
         SELECT count(*)::bigint, coalesce(sum(bytes), 0)::bigint FROM gone",
        &[&tenant.as_str(), &time::system_time(cutoff), &TRANSCRIPT_BATCH],
        TRANSCRIPT_BATCH,
    )
    .await
}

/// Delete `tenant`'s calls that ended before `cutoff`, with their legs, transcript and finished upload (the
/// foreign keys cascade). Not a call held, nor any of a held organisation's.
///
/// **A call that still has recorded audio is skipped**, and so is one whose upload is not settled: the audio
/// is the recordings step's to delete by its own window, which runs first, and a batch limit can leave a part
/// behind. Taking the call with it would drop audio that step has not accounted for, and a queued upload that
/// has not been sent. The next sweep takes the call once nothing hangs on it.
///
/// **A call whose CDR is still queued is skipped as well**: the record is made from the call, and a call deleted
/// first would leave it nothing to be made from. A frozen CDR needs no call, which is the point of it
/// ([`cdrs`] has its own window).
pub async fn call_history(
    database: &Database,
    registration: &Registration,
    tenant: &TenantId,
    cutoff: jiff::Timestamp,
) -> Result<Option<(u64, u64)>> {
    in_batches(
        database,
        registration,
        "WITH doomed AS (
             SELECT id FROM calls
             WHERE tenant_id = $1::text::uuid AND ended_at < $2 AND legal_hold_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM tenants
                               WHERE tenants.id = calls.tenant_id AND tenants.legal_hold_at IS NOT NULL)
               AND NOT EXISTS (SELECT 1 FROM call_recordings WHERE call_recordings.call_id = calls.id)
               AND NOT EXISTS (SELECT 1 FROM recording_upload_outbox
                               WHERE recording_upload_outbox.call_id = calls.id
                                 AND recording_upload_outbox.state IN ('awaiting_recordings', 'due'))
               AND NOT EXISTS (SELECT 1 FROM cdr_outbox WHERE cdr_outbox.call_id = calls.id)
             ORDER BY ended_at
             LIMIT $3
         ), gone AS (
             DELETE FROM calls USING doomed WHERE calls.id = doomed.id RETURNING 1
         )
         SELECT count(*)::bigint, 0::bigint FROM gone",
        &[&tenant.as_str(), &time::system_time(cutoff), &CALL_BATCH],
        CALL_BATCH,
    )
    .await
}

/// Delete `tenant`'s call detail records that ended before `cutoff`. Not one of a call held, nor any of a held
/// organisation's. The call history does not need them and they do not need it: a record stands alone.
pub async fn cdrs(
    database: &Database,
    registration: &Registration,
    tenant: &TenantId,
    cutoff: jiff::Timestamp,
) -> Result<Option<(u64, u64)>> {
    in_batches(
        database,
        registration,
        "WITH doomed AS (
             SELECT seq FROM cdrs
             WHERE tenant_id = $1::text::uuid AND ended_at < $2
               AND NOT EXISTS (SELECT 1 FROM tenants
                               WHERE tenants.id = cdrs.tenant_id AND tenants.legal_hold_at IS NOT NULL)
               AND NOT EXISTS (SELECT 1 FROM calls
                               WHERE calls.id = cdrs.call_id AND calls.legal_hold_at IS NOT NULL)
             ORDER BY ended_at
             LIMIT $3
         ), gone AS (
             DELETE FROM cdrs USING doomed WHERE cdrs.seq = doomed.seq RETURNING pg_column_size(cdrs.record) AS bytes
         )
         SELECT count(*)::bigint, coalesce(sum(bytes), 0)::bigint FROM gone",
        &[&tenant.as_str(), &time::system_time(cutoff), &CDR_BATCH],
        CDR_BATCH,
    )
    .await
}

/// Delete audit rows of `tenant` (or, for `None`, of no organisation: changes to the system itself) older than
/// `cutoff`. An organisation under hold is not visited by the sweep, and this refuses it as well.
pub async fn audit_log(
    database: &Database,
    registration: &Registration,
    tenant: Option<&TenantId>,
    cutoff: jiff::Timestamp,
) -> Result<Option<(u64, u64)>> {
    let tenant = tenant.map(|tenant| tenant.as_str().to_owned());
    in_batches(
        database,
        registration,
        "WITH doomed AS (
             SELECT id FROM audit_log
             WHERE tenant_id IS NOT DISTINCT FROM $1::text::uuid AND at < $2
               AND NOT EXISTS (SELECT 1 FROM tenants
                               WHERE tenants.id = audit_log.tenant_id AND tenants.legal_hold_at IS NOT NULL)
             ORDER BY at
             LIMIT $3
         ), gone AS (
             DELETE FROM audit_log USING doomed WHERE audit_log.id = doomed.id RETURNING 1
         )
         SELECT count(*)::bigint, 0::bigint FROM gone",
        &[&tenant, &time::system_time(cutoff), &AUDIT_BATCH],
        AUDIT_BATCH,
    )
    .await
}

/// What one organisation's voicemail sweep removed, and what it told the phones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VoicemailSwept {
    /// Heard messages deleted: past their window, and over a mailbox's cap.
    pub heard: (u64, u64),
    /// Unheard messages deleted: past their window.
    pub unheard: (u64, u64),
}

/// Where a voicemail step's statement answers the mailboxes it removed messages from, as its third column.
fn collect_mailboxes(into: &mut BTreeSet<String>) -> impl FnMut(&tokio_postgres::Row) + Send + '_ {
    move |row| {
        if let Ok(mailboxes) = row.try_get::<_, Vec<String>>(2) {
            into.extend(mailboxes);
        }
    }
}

/// Delete `tenant`'s voicemail, then tell the phones of the mailboxes that lost messages.
///
/// In this order, each its own run of batches: heard messages whose hearing (or, for one heard before the
/// column existed, arrival) is before `heard_before`; unheard ones that arrived before `unheard_before`; and,
/// when `max_messages` is set, the oldest **heard** messages of every mailbox holding more than that many.
/// The cap never deletes an unheard message: a mailbox of nothing but unheard ones stays over it. A message
/// that came in on a call under legal hold is never deleted, and the cap leaves it counted.
///
/// A message's audio is the row's own column and its pending email follows the row (`ON DELETE CASCADE`), so
/// nothing is left behind. Each mailbox that lost a message is then told once through
/// [`message_waiting::mailbox_changed`], so the light on its extension's phone follows. `None` when this
/// process did not lead for the first batch.
pub async fn voicemail(
    database: &Database,
    registration: &Registration,
    notifier: Option<&Notifier>,
    tenant: &TenantId,
    heard_before: Option<jiff::Timestamp>,
    unheard_before: Option<jiff::Timestamp>,
    max_messages: Option<i32>,
) -> Result<Option<VoicemailSwept>> {
    let mut changed = BTreeSet::new();
    let mut swept = VoicemailSwept::default();
    let mut ran = false;
    let held = voicemail::HELD;
    let by_age = |heard: bool| {
        format!(
            "WITH doomed AS (
                 SELECT id FROM voicemail_messages
                 WHERE tenant_id = $1::text::uuid AND heard = {heard}
                   AND COALESCE({when}) < $2
                   AND NOT {held}
                   AND NOT EXISTS (SELECT 1 FROM tenants
                                   WHERE tenants.id = voicemail_messages.tenant_id
                                     AND tenants.legal_hold_at IS NOT NULL)
                 ORDER BY received_at
                 LIMIT $3
             ), gone AS (
                 DELETE FROM voicemail_messages USING doomed WHERE voicemail_messages.id = doomed.id
                 RETURNING voicemail_messages.mailbox_id, length(voicemail_messages.audio) AS bytes
             )
             SELECT count(*)::bigint, coalesce(sum(bytes), 0)::bigint,
                    coalesce(array_agg(DISTINCT mailbox_id::text), '{{}}')
             FROM gone",
            when = if heard {
                "heard_at, received_at"
            } else {
                "received_at"
            },
        )
    };
    let mut lost = false;
    for (heard, before) in [(true, heard_before), (false, unheard_before)] {
        let Some(before) = before else { continue };
        let result = batches(
            database,
            registration,
            &by_age(heard),
            &[
                &tenant.as_str(),
                &time::system_time(before),
                &VOICEMAIL_BATCH,
            ],
            VOICEMAIL_BATCH,
            &mut collect_mailboxes(&mut changed),
        )
        .await?;
        match result {
            Some(counts) => {
                ran = true;
                if heard {
                    swept.heard = counts;
                } else {
                    swept.unheard = counts;
                }
            }
            None => {
                lost = true;
                break;
            }
        }
    }
    if let (false, Some(cap)) = (lost, max_messages) {
        // `excess` is how many messages a mailbox holds beyond the cap; the oldest heard ones, by arrival, are
        // taken up to that many. Recomputed every batch, so a mailbox that reaches the cap stops losing.
        let statement = format!(
            "WITH excess AS (
                 SELECT mailbox_id, count(*) - $2::bigint AS surplus FROM voicemail_messages
                 WHERE tenant_id = $1::text::uuid
                 GROUP BY mailbox_id HAVING count(*) > $2::bigint
             ), ranked AS (
                 SELECT voicemail_messages.id, voicemail_messages.mailbox_id, excess.surplus,
                        row_number() OVER (PARTITION BY voicemail_messages.mailbox_id
                                           ORDER BY voicemail_messages.received_at, voicemail_messages.id) AS place
                 FROM voicemail_messages JOIN excess ON excess.mailbox_id = voicemail_messages.mailbox_id
                 WHERE voicemail_messages.tenant_id = $1::text::uuid AND voicemail_messages.heard
                   AND NOT {held}
                   AND NOT EXISTS (SELECT 1 FROM tenants
                                   WHERE tenants.id = voicemail_messages.tenant_id
                                     AND tenants.legal_hold_at IS NOT NULL)
             ), doomed AS (
                 SELECT id FROM ranked WHERE place <= surplus ORDER BY mailbox_id, place LIMIT $3
             ), gone AS (
                 DELETE FROM voicemail_messages USING doomed WHERE voicemail_messages.id = doomed.id
                 RETURNING voicemail_messages.mailbox_id, length(voicemail_messages.audio) AS bytes
             )
             SELECT count(*)::bigint, coalesce(sum(bytes), 0)::bigint,
                    coalesce(array_agg(DISTINCT mailbox_id::text), '{{}}')
             FROM gone"
        );
        if let Some((rows, bytes)) = batches(
            database,
            registration,
            &statement,
            &[&tenant.as_str(), &i64::from(cap), &VOICEMAIL_BATCH],
            VOICEMAIL_BATCH,
            &mut collect_mailboxes(&mut changed),
        )
        .await?
        {
            ran = true;
            swept.heard.0 += rows;
            swept.heard.1 += bytes;
        }
    }
    // After the deletes are committed, so what a phone is told is what the mailbox holds.
    for mailbox in &changed {
        message_waiting::mailbox_changed(
            database,
            notifier,
            tenant,
            &MailboxId::from(mailbox.as_str()),
        )
        .await;
    }
    Ok(ran.then_some(swept))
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
    notifier: Option<&Notifier>,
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
        if let Retention::Days { days, .. } = resolved[&Kind::Transcripts] {
            match transcripts(database, registration, &organisation.id, before(now, days)).await? {
                Some((rows, bytes)) => swept.push(Swept {
                    kind: Kind::Transcripts,
                    rows,
                    bytes,
                }),
                None => return Ok(Some(swept)),
            }
        }
        let heard_before = match resolved[&Kind::VoicemailHeard] {
            Retention::Days { days, .. } => Some(before(now, days)),
            _ => None,
        };
        let unheard_before = match resolved[&Kind::VoicemailUnheard] {
            Retention::Days { days, .. } => Some(before(now, days)),
            _ => None,
        };
        if heard_before.is_some()
            || unheard_before.is_some()
            || policy.limits.voicemail_max_messages.is_some()
        {
            match voicemail(
                database,
                registration,
                notifier,
                &organisation.id,
                heard_before,
                unheard_before,
                policy.limits.voicemail_max_messages,
            )
            .await?
            {
                Some(removed) => {
                    swept.push(Swept {
                        kind: Kind::VoicemailHeard,
                        rows: removed.heard.0,
                        bytes: removed.heard.1,
                    });
                    swept.push(Swept {
                        kind: Kind::VoicemailUnheard,
                        rows: removed.unheard.0,
                        bytes: removed.unheard.1,
                    });
                }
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
        // The CDR deliveries are outboxes too, under the same window.
        match cdr_outboxes(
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
        if let Retention::Days { days, .. } = resolved[&Kind::Cdrs] {
            match cdrs(database, registration, &organisation.id, before(now, days)).await? {
                Some((rows, bytes)) => swept.push(Swept {
                    kind: Kind::Cdrs,
                    rows,
                    bytes,
                }),
                None => return Ok(Some(swept)),
            }
        }
        // After everything that hangs on a call, so what the call history finds is what is left of it.
        if let Retention::Days { days, .. } = resolved[&Kind::CallHistory] {
            match call_history(database, registration, &organisation.id, before(now, days)).await? {
                Some((rows, bytes)) => swept.push(Swept {
                    kind: Kind::CallHistory,
                    rows,
                    bytes,
                }),
                None => return Ok(Some(swept)),
            }
        }
        if let Retention::Days { days, .. } = resolved[&Kind::AuditLog] {
            match audit_log(
                database,
                registration,
                Some(&organisation.id),
                before(now, days),
            )
            .await?
            {
                Some((rows, bytes)) => swept.push(Swept {
                    kind: Kind::AuditLog,
                    rows,
                    bytes,
                }),
                None => return Ok(Some(swept)),
            }
        }
    }
    // Changes to the system itself belong to no organisation, so no organisation's window or hold applies:
    // the deployment's default does.
    let deployment = retention::resolve(&policy, fallbacks, &BTreeMap::new(), false);
    if let Retention::Days { days, .. } = deployment[&Kind::AuditLog] {
        match audit_log(database, registration, None, before(now, days)).await? {
            Some((rows, bytes)) => swept.push(Swept {
                kind: Kind::AuditLog,
                rows,
                bytes,
            }),
            None => return Ok(Some(swept)),
        }
    }
    // The live event log has one fixed window, for every organisation: it is a notification a program reads
    // within seconds, not a record, so no retention rule or hold applies and it has no kind to report.
    if let Some(rows) = crate::call_events::sweep_older_than(
        database,
        registration,
        now - jiff::SignedDuration::from_secs(crate::call_events::RETAINED.as_secs() as i64),
    )
    .await?
        && rows > 0
    {
        tracing::info!(rows, "deleted call events past their day");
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
