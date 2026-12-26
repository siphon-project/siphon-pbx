//! The live call and queue events, and the log they are kept in until a program has read them.
//!
//! Every moment a program cares about (a call starts, a phone rings, someone answers, a caller joins a queue)
//! happens in one call's actor on one node. Each node appends what it sees to `call_events`, and every node
//! reads that one table, so the stream is in the same order whichever node a program is connected to, and a
//! program that lost its connection carries on from the cursor of the last event it had.
//!
//! **The invariant a reader depends on: `seq` order is commit order**, which [`append_batch`] keeps the way
//! [`crate::cdr::insert`] does, with a transaction-scoped advisory lock taken before the rows are inserted.
//!
//! Events are kept [`RETAINED`] and swept by the leader ([`sweep_older_than`]); a cursor older than that has
//! lost events, which [`is_expired`] says, and the program has to start over from the calls that are up now.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_postgres::GenericClient;

use crate::TenantId;
use crate::cdr::Cursor;
use crate::db::Database;
use crate::error::{Error, Result};
use crate::instances::Registration;
use crate::time;

/// How long an event is kept. A program that has been away longer than this cannot resume.
pub const RETAINED: Duration = Duration::from_secs(24 * 60 * 60);

/// How many events one sweep batch deletes. A row is small.
const SWEEP_BATCH: i64 = 5000;

/// The most events a read returns.
pub const MAX_PAGE: i64 = 1000;

/// The key of the advisory lock every append takes ([`append_batch`]). The ASCII of `cevt`, shifted into a key
/// nothing else uses.
pub const APPEND_LOCK_KEY: i64 = 0x0000_6365_7674_0001;

/// The queue an event is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueRef {
    pub id: String,
    pub name: String,
}

/// Who took or was offered a queued caller: a phone's extension, or a voice bot that works the queue.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Agent {
    #[serde(rename = "extension")]
    Extension(String),
    #[serde(rename = "voice_bot")]
    VoiceBot(String),
}

/// Why a caller left a queue without an agent taking the call off it in the usual way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftReason {
    /// The caller hung up while waiting.
    Abandoned,
    /// The queue's longest wait ran out.
    Timeout,
    /// The queue had no agent to offer the caller to, or offered it to all of them in turn, and sent the
    /// caller on to its failover.
    Failover,
    /// The caller pressed the key that leaves the queue for another destination.
    Breakout,
}

/// What happened. The wire shape is `type` plus the fields of the variant, flat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum CallEventKind {
    #[serde(rename = "call.started")]
    CallStarted,
    #[serde(rename = "call.ringing")]
    CallRinging { extension: String },
    /// Someone answered the call: `extension` is the phone that did. Absent when the answer was not a phone of
    /// the organisation's, which is a carrier answering a call that went out, or a voice bot taking a queued
    /// caller.
    #[serde(rename = "call.answered")]
    CallAnswered {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extension: Option<String>,
    },
    #[serde(rename = "call.ended")]
    CallEnded,
    #[serde(rename = "queue.entered")]
    QueueEntered { queue: QueueRef },
    #[serde(rename = "queue.offered")]
    QueueOffered { queue: QueueRef, agent: Agent },
    #[serde(rename = "queue.answered")]
    QueueAnswered { queue: QueueRef, agent: Agent },
    #[serde(rename = "queue.left")]
    QueueLeft { queue: QueueRef, reason: LeftReason },
}

impl CallEventKind {
    /// The event's `type`, which is also what the table's `kind` column holds.
    pub fn name(&self) -> &'static str {
        match self {
            Self::CallStarted => "call.started",
            Self::CallRinging { .. } => "call.ringing",
            Self::CallAnswered { .. } => "call.answered",
            Self::CallEnded => "call.ended",
            Self::QueueEntered { .. } => "queue.entered",
            Self::QueueOffered { .. } => "queue.offered",
            Self::QueueAnswered { .. } => "queue.answered",
            Self::QueueLeft { .. } => "queue.left",
        }
    }
}

/// One thing that happened to a call, as it is told: who it was about and what it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallEvent {
    pub at: jiff::Timestamp,
    /// The call's id in the call history and its detail record, the same one the record is written under.
    /// Absent for a moment that has no id yet.
    pub call_id: Option<String>,
    /// The SIP Call-ID of the caller's leg.
    pub sip_call_id: String,
    /// The reference a program gave when it placed the call, if it did.
    pub external_ref: Option<String>,
    pub kind: CallEventKind,
}

/// An event to append, with the organisation it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingEvent {
    pub tenant: TenantId,
    pub event: CallEvent,
}

/// An event as it is read back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEvent {
    /// The position after this event: what a program passes back to carry on after it.
    pub cursor: Cursor,
    pub tenant: TenantId,
    pub event: CallEvent,
}

/// A page of events, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub events: Vec<StoredEvent>,
    /// Whether the read stopped at its limit with more behind it.
    pub more: bool,
}

/// The kind-specific fields of `kind`, as the `data` column keeps them: the event's JSON without its `type`.
fn data_of(kind: &CallEventKind) -> Result<serde_json::Value> {
    let mut value = serde_json::to_value(kind).map_err(|error| Error::Corrupt {
        what: "call event",
        reason: error.to_string(),
    })?;
    if let Some(fields) = value.as_object_mut() {
        fields.remove("type");
    }
    Ok(value)
}

/// The event `kind` and `data` stand for, the inverse of [`data_of`] with [`CallEventKind::name`].
fn kind_of(kind: &str, data: serde_json::Value) -> Result<CallEventKind> {
    let mut value = data;
    if let Some(fields) = value.as_object_mut() {
        fields.insert("type".to_owned(), serde_json::Value::from(kind));
    }
    serde_json::from_value(value).map_err(|error| Error::Corrupt {
        what: "call event",
        reason: format!("{kind}: {error}"),
    })
}

/// Append `events` in one transaction, the only way a row is ever added to `call_events`. Answers each event's
/// `seq`, in the order given.
///
/// **`seq` order is commit order.** An identity hands out values in the order they are asked for, but rows
/// become visible in the order their transactions commit, so a reader whose cursor passed N+1 would never see
/// an N that committed later. The transaction takes an advisory lock ([`APPEND_LOCK_KEY`]) first and holds it
/// until it commits, so another append takes its `seq` only after this one is visible. Nothing slow may sit
/// between this call and the commit.
pub async fn append_batch(database: &Database, events: &[PendingEvent]) -> Result<Vec<i64>> {
    if events.is_empty() {
        return Ok(Vec::new());
    }
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    transaction
        .execute("SELECT pg_advisory_xact_lock($1)", &[&APPEND_LOCK_KEY])
        .await?;
    let mut sequences = Vec::with_capacity(events.len());
    for pending in events {
        let event = &pending.event;
        let data = data_of(&event.kind)?.to_string();
        let row = transaction
            .query_one(
                "INSERT INTO call_events (tenant_id, at, kind, call_id, sip_call_id, external_ref, data)
                 VALUES ($1::text::uuid, $2, $3, $4, $5, $6, $7::text::jsonb)
                 RETURNING seq",
                &[
                    &pending.tenant.as_str(),
                    &time::system_time(event.at),
                    &event.kind.name(),
                    &event.call_id,
                    &event.sip_call_id,
                    &event.external_ref,
                    &data,
                ],
            )
            .await?;
        sequences.push(row.get(0));
    }
    transaction.commit().await?;
    Ok(sequences)
}

/// `tenant`'s events after `after` (from the oldest kept for `None`), at most `limit`, in `seq` order.
///
/// Nothing is skipped, because [`append_batch`] makes `seq` order commit order: once an event is visible, every
/// event with a lower `seq` is too.
pub async fn read_after(
    client: &impl GenericClient,
    tenant: &TenantId,
    after: Option<&Cursor>,
    limit: i64,
) -> Result<Page> {
    read_page(client, Some(tenant), after, limit).await
}

/// Every organisation's events after `after`, at most `limit`, in `seq` order: what a node's one poller reads
/// and hands to the streams of every organisation connected to it. Skips nothing, for the reason
/// [`read_after`] gives.
pub async fn read_all_after(
    client: &impl GenericClient,
    after: Option<&Cursor>,
    limit: i64,
) -> Result<Page> {
    read_page(client, None, after, limit).await
}

/// One page of the log, of `tenant`'s events or, for `None`, of everyone's.
async fn read_page(
    client: &impl GenericClient,
    tenant: Option<&TenantId>,
    after: Option<&Cursor>,
    limit: i64,
) -> Result<Page> {
    let limit = limit.clamp(1, MAX_PAGE);
    let after = after.map(Cursor::seq).unwrap_or(0);
    let tenant_filter = tenant.map(TenantId::as_str);
    let rows = client
        .query(
            "SELECT seq, at, kind, call_id, sip_call_id, external_ref, data::text, tenant_id::text
             FROM call_events
             WHERE ($1::text IS NULL OR tenant_id = $1::text::uuid) AND seq > $2
             ORDER BY seq
             LIMIT $3",
            &[&tenant_filter, &after, &(limit + 1)],
        )
        .await?;
    let more = i64::try_from(rows.len()).is_ok_and(|rows| rows > limit);
    let mut events = Vec::new();
    for row in rows
        .iter()
        .take(usize::try_from(limit).unwrap_or(usize::MAX))
    {
        let kind: String = row.get(2);
        let data: String = row.get(6);
        let owner: String = row.get(7);
        events.push(StoredEvent {
            cursor: Cursor::after(row.get(0)),
            tenant: TenantId::new(owner),
            event: CallEvent {
                at: time::timestamp(row.get(1))?,
                call_id: row.get(3),
                sip_call_id: row.get(4),
                external_ref: row.get(5),
                kind: kind_of(
                    &kind,
                    crate::error::parse_stored::<serde_json::Value>("call event", &data)?,
                )?,
            },
        });
    }
    Ok(Page { events, more })
}

/// The cursor after the newest event any organisation has, which is where a program that asks for "from now on"
/// starts: whatever is appended later has a higher `seq`. `None` when nothing was ever appended.
pub async fn newest_cursor(client: &impl GenericClient) -> Result<Option<Cursor>> {
    let row = client
        .query_one(
            "SELECT pg_sequence_last_value(pg_get_serial_sequence('call_events', 'seq')::regclass)",
            &[],
        )
        .await?;
    Ok(row.get::<_, Option<i64>>(0).map(Cursor::after))
}

/// The cursor after the newest event that is visible now, `None` when the log holds none. Where a stream that
/// asks for "from now on" starts, and where a node's poller starts reading.
///
/// Unlike [`newest_cursor`] this never names an event that is still to commit: an append holds its `seq` for the
/// whole of its transaction, and a reader that started after that `seq` would never see the event. Every
/// event that commits later has a higher `seq` than any visible now, which is the commit-order invariant of
/// [`append_batch`].
pub async fn newest_committed_cursor(client: &impl GenericClient) -> Result<Option<Cursor>> {
    let row = client
        .query_one("SELECT max(seq) FROM call_events", &[])
        .await?;
    Ok(row.get::<_, Option<i64>>(0).map(Cursor::after))
}

/// Whether events after `cursor` have been swept, so a program resuming from it would silently miss some.
///
/// The oldest event still kept (or, with none kept, the number the log has reached) says where the log now
/// begins: a cursor more than one before it has lost the events between. The log's `seq` is shared by every
/// organisation and a rolled-back append leaves a gap, so a cursor two behind a gap is answered expired too:
/// a program told to start over from the calls that are up now loses nothing by it.
pub async fn is_expired(client: &impl GenericClient, cursor: &Cursor) -> Result<bool> {
    let row = client
        .query_one(
            "SELECT coalesce(
                 (SELECT min(seq) FROM call_events),
                 pg_sequence_last_value(pg_get_serial_sequence('call_events', 'seq')::regclass) + 1,
                 1
             )",
            &[],
        )
        .await?;
    let oldest: i64 = row.get(0);
    Ok(cursor.seq() + 1 < oldest)
}

/// Delete the events older than `cutoff`, as the leader. Answers how many went, `None` when this process does
/// not lead (nothing was deleted). Every organisation's, held or not: an event is a live notification and
/// the record of a call is the detail record, which has its own window.
pub async fn sweep_older_than(
    database: &Database,
    registration: &Registration,
    cutoff: jiff::Timestamp,
) -> Result<Option<u64>> {
    Ok(crate::retention_sweep::in_batches(
        database,
        registration,
        "WITH doomed AS (
             SELECT seq FROM call_events WHERE at < $1 ORDER BY seq LIMIT $2
         ), gone AS (
             DELETE FROM call_events USING doomed WHERE call_events.seq = doomed.seq RETURNING 1
         )
         SELECT count(*)::bigint, 0::bigint FROM gone",
        &[&time::system_time(cutoff), &SWEEP_BATCH],
        SWEEP_BATCH,
    )
    .await?
    .map(|(rows, _)| rows))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue() -> QueueRef {
        QueueRef {
            id: "7c9e6679-7425-40de-944b-e07fc1f90ae7".to_owned(),
            name: "Support".to_owned(),
        }
    }

    #[test]
    fn each_event_is_its_type_beside_its_own_fields() {
        let ringing = serde_json::to_value(CallEventKind::CallRinging {
            extension: "201".to_owned(),
        })
        .unwrap();
        assert_eq!(
            ringing,
            serde_json::json!({"type": "call.ringing", "extension": "201"})
        );
        let offered = serde_json::to_value(CallEventKind::QueueOffered {
            queue: queue(),
            agent: Agent::Extension("201".to_owned()),
        })
        .unwrap();
        assert_eq!(
            offered,
            serde_json::json!({
                "type": "queue.offered",
                "queue": {"id": "7c9e6679-7425-40de-944b-e07fc1f90ae7", "name": "Support"},
                "agent": {"extension": "201"},
            })
        );
        let answered = serde_json::to_value(CallEventKind::QueueAnswered {
            queue: queue(),
            agent: Agent::VoiceBot("Reception".to_owned()),
        })
        .unwrap();
        assert_eq!(
            answered["agent"],
            serde_json::json!({"voice_bot": "Reception"})
        );
        assert_eq!(
            serde_json::to_value(CallEventKind::CallEnded).unwrap(),
            serde_json::json!({"type": "call.ended"})
        );
        // Answered by something that is no extension: the field is absent, never null.
        assert_eq!(
            serde_json::to_value(CallEventKind::CallAnswered { extension: None }).unwrap(),
            serde_json::json!({"type": "call.answered"})
        );
        assert_eq!(
            serde_json::to_value(CallEventKind::CallAnswered {
                extension: Some("201".to_owned())
            })
            .unwrap(),
            serde_json::json!({"type": "call.answered", "extension": "201"})
        );
    }

    #[test]
    fn a_queue_left_names_each_reason_in_snake_case() {
        for (reason, text) in [
            (LeftReason::Abandoned, "abandoned"),
            (LeftReason::Timeout, "timeout"),
            (LeftReason::Failover, "failover"),
            (LeftReason::Breakout, "breakout"),
        ] {
            let value = serde_json::to_value(CallEventKind::QueueLeft {
                queue: queue(),
                reason,
            })
            .unwrap();
            assert_eq!(value["type"], "queue.left");
            assert_eq!(value["reason"], text);
        }
    }

    #[test]
    fn the_stored_kind_and_data_read_back_as_the_event_that_was_written() {
        let kinds = [
            CallEventKind::CallStarted,
            CallEventKind::CallRinging {
                extension: "201".to_owned(),
            },
            CallEventKind::CallAnswered {
                extension: Some("201".to_owned()),
            },
            CallEventKind::CallAnswered { extension: None },
            CallEventKind::CallEnded,
            CallEventKind::QueueEntered { queue: queue() },
            CallEventKind::QueueOffered {
                queue: queue(),
                agent: Agent::Extension("201".to_owned()),
            },
            CallEventKind::QueueAnswered {
                queue: queue(),
                agent: Agent::VoiceBot("Reception".to_owned()),
            },
            CallEventKind::QueueLeft {
                queue: queue(),
                reason: LeftReason::Timeout,
            },
        ];
        for kind in kinds {
            let data = data_of(&kind).unwrap();
            assert!(data.get("type").is_none(), "{data}");
            assert_eq!(kind_of(kind.name(), data).unwrap(), kind);
        }
    }

    #[test]
    fn a_stored_row_that_is_not_an_event_is_corrupt_rather_than_dropped() {
        assert!(kind_of("queue.left", serde_json::json!({})).is_err());
        assert!(kind_of("call.unheard_of", serde_json::json!({})).is_err());
    }

    #[test]
    fn the_cursor_is_the_one_the_detail_records_hand_out() {
        // Base64url of the decimal text "73", independent of our encoder.
        assert_eq!(Cursor::after(73).encode(), "NzM");
    }
}
