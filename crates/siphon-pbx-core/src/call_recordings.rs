//! Storing, reading and expiring the audio of a recorded call.
//!
//! A call is recorded only where the flow it ran through had a Record step in it. There is no
//! organisation-wide switch that turns recording on: the step is the decision, and it is the thing an
//! operator can see on the canvas and a regulator can be shown. An organisation that has never drawn the
//! step has no rows here.
//!
//! **A recorded call has parts, not a file.** The media engine attaches a recording to its *session* for a
//! call, and bridging a second party onto an answered caller replaces that session with a fresh one, which
//! closes the recording. Carrying on means asking for another, which is another file with another id. So
//! the audio of one call arrives as a sequence of parts, numbered from one in the order the engine wrote
//! them. See [`crate::migrate`]'s migration 44 for why they are not stitched together.
//!
//! **Audio is measured, never claimed.** Every part's duration comes from [`crate::wav::normalise`]
//! counting the samples that are there. A WAV header with nothing behind it is what a media gate refusing
//! every packet produces, and it reads as a complete file; storing one as a recording of some length is
//! how a call comes to look recorded when nothing was captured. A part with no audio in it is refused
//! here and is not stored.

use std::time::SystemTime;

use serde::Serialize;

use crate::access::{Viewer, call_content_visible};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::{TenantId, is_uuid, time, wav};

/// How long a recording is kept unless the deployment configures otherwise.
///
/// Thirty days rather than the seven captured SIP gets, because the two are kept for different reasons: a
/// capture is read while diagnosing something that is happening now, and a recording is read when a
/// dispute, a complaint or a review comes up, which is weeks later. Seven days would make the feature
/// useless for the thing people record calls for.
pub const DEFAULT_RETENTION_DAYS: u16 = 30;

/// The longest retention a deployment may configure.
///
/// The same ceiling captured traffic has, and for a related reason: audio in Postgres is roughly 960 KB a
/// minute of call, so a busy line held for years belongs in an archive with a lifecycle policy rather than
/// in the database the PBX answers calls out of. A year is already several tens of gigabytes for an
/// organisation that records everything.
pub const MAX_RETENTION_DAYS: u16 = 366;

/// One part of a recorded call, as it is read back. The audio itself is fetched separately.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Part {
    pub call_id: String,
    /// Which part of the call this is, counting from one.
    pub position: i32,
    pub started_at: jiff::Timestamp,
    pub duration_ms: i64,
    /// How much storage this part takes, so an operator can see what recording costs them.
    pub bytes: i64,
}

/// One part on its way in: the audio the engine wrote, and when it started.
#[derive(Debug, Clone)]
pub struct NewPart<'a> {
    pub position: i32,
    pub started_at: jiff::Timestamp,
    /// The engine's own file name for this part, which is also what makes storing it idempotent.
    pub key: &'a str,
    pub audio: &'a [u8],
}

const COLUMNS: &str = "call_recordings.call_id::text, call_recordings.position,
    call_recordings.started_at, call_recordings.duration_ms, length(call_recordings.audio)::bigint";

fn from_row(row: &tokio_postgres::Row) -> Result<Part> {
    Ok(Part {
        call_id: row.get(0),
        position: row.get(1),
        started_at: time::timestamp(row.get::<_, SystemTime>(2))?,
        duration_ms: row.get(3),
        bytes: row.get(4),
    })
}

/// Store one part of the organisation's call `call_id`.
///
/// The duration is measured from the samples rather than taken from the engine's own count, so a part that
/// reads as a complete file with no audio behind it cannot be stored as a recording of some length. Such a
/// part is [`Error::Invalid`], which the caller reports and keeps the engine's file for.
///
/// Storing the same engine file twice is a no-op rather than a second row: the event that says a recording
/// has finished can arrive beside the caller's own hang-up, so the import can legitimately be attempted
/// twice for one file.
pub async fn store(
    database: &Database,
    tenant: &TenantId,
    call_id: &str,
    part: &NewPart<'_>,
) -> Result<u64> {
    let (audio, info) =
        wav::normalise(part.audio).map_err(|error| Error::Invalid(error.to_string()))?;
    if info.duration_ms == 0 {
        return Err(Error::Invalid(
            "the media engine recorded no audio at all".to_owned(),
        ));
    }
    let duration = i64::try_from(info.duration_ms)
        .map_err(|_| Error::Invalid("recording too long".to_owned()))?;
    let connection = database.get().await?;
    // The call is named by its row id and the organisation by its own, and both are checked by the
    // statement rather than before it: a part may only be attached to a call this organisation owns.
    let stored = connection
        .execute(
            "INSERT INTO call_recordings
                 (call_id, position, tenant_id, recording_key, started_at, duration_ms, audio)
             SELECT calls.id, $3, calls.tenant_id, $4, $5, $6, $7 FROM calls
             WHERE calls.id = $2::text::uuid AND calls.tenant_id = $1::text::uuid
             ON CONFLICT (recording_key) DO NOTHING",
            &[
                &tenant.as_str(),
                &call_id,
                &part.position,
                &part.key,
                &time::system_time(part.started_at),
                &duration,
                &audio,
            ],
        )
        .await?;
    if stored == 0 {
        // Either the call is not this organisation's, or this engine file has already been imported.
        // Both are "nothing to do" rather than a failure, and the distinction is not worth a second
        // round trip: the caller logs the part it stored and the duration it measured.
        tracing::debug!(
            call_id,
            position = part.position,
            key = part.key,
            "a call recording part was already stored, or its call is not this organisation's"
        );
    }
    Ok(info.duration_ms)
}

/// Which parts the call `call_id` was recorded in, when `viewer` may read what was said on it.
///
/// An administrator reads every call's. A member reads the recording of a call they placed, one their own
/// phone answered, or one that ended in a mailbox they may see — not that of a call their phone only rang
/// while a colleague took it. Such a call reads as having no parts, exactly as an unrecorded one does, so
/// the answer says nothing about what was said to somebody else.
pub async fn parts(database: &Database, viewer: &Viewer, call_id: &str) -> Result<Vec<Part>> {
    // A malformed id is "not found" rather than a database error, as every id in a URL is here.
    if !is_uuid(call_id) {
        return Err(Error::NotFound("recording"));
    }
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM call_recordings
                 JOIN calls ON calls.id = call_recordings.call_id
                 WHERE {} AND call_recordings.call_id = $3::text::uuid
                 ORDER BY call_recordings.position",
                call_content_visible(1, 2)
            ),
            &[&viewer.tenant().as_str(), &viewer.member(), &call_id],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// The audio of one part, when `viewer` may read what was said on the call.
pub async fn audio(
    database: &Database,
    viewer: &Viewer,
    call_id: &str,
    position: i32,
) -> Result<Vec<u8>> {
    if !is_uuid(call_id) {
        return Err(Error::NotFound("recording"));
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT call_recordings.audio FROM call_recordings
                 JOIN calls ON calls.id = call_recordings.call_id
                 WHERE {} AND call_recordings.call_id = $3::text::uuid
                   AND call_recordings.position = $4",
                call_content_visible(1, 2)
            ),
            &[
                &viewer.tenant().as_str(),
                &viewer.member(),
                &call_id,
                &position,
            ],
        )
        .await?
        .ok_or(Error::NotFound("recording"))?;
    Ok(row.get(0))
}

/// Delete every part of a call's recording. Deleting one part of a call and leaving the rest is not
/// offered: the parts are one recording split by how the media engine works, not separate things an
/// operator chose to keep.
pub async fn delete(database: &Database, viewer: &Viewer, call_id: &str) -> Result<()> {
    if !is_uuid(call_id) {
        return Err(Error::NotFound("recording"));
    }
    let connection = database.get().await?;
    let removed = connection
        .execute(
            &format!(
                "DELETE FROM call_recordings
                 WHERE call_recordings.call_id IN (
                     SELECT calls.id FROM calls
                     WHERE {} AND calls.id = $3::text::uuid)",
                call_content_visible(1, 2)
            ),
            &[&viewer.tenant().as_str(), &viewer.member(), &call_id],
        )
        .await?;
    if removed == 0 {
        return Err(Error::NotFound("recording"));
    }
    Ok(())
}

/// Which of `call_ids` were recorded, so the call log can say so without reading the audio.
///
/// Reading every recording to draw a list of a hundred calls would be hundreds of megabytes for a column
/// nobody looked at. The list shows a mark; the audio is fetched when one is opened.
pub async fn which_have_one(
    database: &Database,
    tenant: &TenantId,
    call_ids: &[String],
) -> Result<Vec<String>> {
    let wanted: Vec<&str> = call_ids
        .iter()
        .map(String::as_str)
        .filter(|id| is_uuid(id))
        .collect();
    if wanted.is_empty() {
        return Ok(Vec::new());
    }
    let connection = database.get().await?;
    let rows = connection
        .query(
            "SELECT DISTINCT call_id::text FROM call_recordings
             WHERE tenant_id = $1::text::uuid
               AND call_id = ANY ($2::text[]::uuid[])",
            &[&tenant.as_str(), &wanted],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// The lock the retention sweep takes, so two instances do not both delete.
///
/// Its own number rather than the capture sweep's: the two sweeps are independent and one waiting on the
/// other would mean a slow recording sweep delaying the partition housekeeping that keeps capture writable.
const SWEEP_LOCK: i64 = 0x5349_5048_5245_4344;

/// Delete every recording older than `retention_days`, and say how many parts went.
///
/// Returns zero without waiting when another instance holds the sweep lock. Deleting is by row rather than
/// by dropping a partition — the shape captured traffic uses — because a recording is addressed by its call
/// for its whole life and partitioning by day would put a call's parts in different tables as a call
/// crossing midnight gains one.
pub async fn prune(database: &Database, retention_days: u16, now: jiff::Timestamp) -> Result<u64> {
    let cutoff = now - jiff::SignedDuration::from_hours(24 * i64::from(retention_days));
    let connection = database.get().await?;
    let taken: bool = connection
        .query_one("SELECT pg_try_advisory_lock($1)", &[&SWEEP_LOCK])
        .await?
        .get(0);
    if !taken {
        return Ok(0);
    }
    let swept = connection
        .execute(
            "DELETE FROM call_recordings WHERE created_at < $1",
            &[&time::system_time(cutoff)],
        )
        .await;
    // Released whatever the delete did: a lock left held would stop every later sweep on every instance.
    if let Err(error) = connection
        .execute("SELECT pg_advisory_unlock($1)", &[&SWEEP_LOCK])
        .await
    {
        tracing::warn!(%error, "the call-recording sweep lock could not be released");
    }
    Ok(swept?)
}

/// How much recorded audio the deployment is holding, in bytes, so the sweep can say so.
///
/// One number for the whole deployment rather than per organisation: it exists to tell whoever runs the box
/// what recording is costing them on a disk they have to size, and that is not a per-tenant question.
pub async fn stored_bytes(database: &Database) -> Result<i64> {
    let connection = database.get().await?;
    let row = connection
        .query_one(
            "SELECT coalesce(sum(length(audio)), 0)::bigint FROM call_recordings",
            &[],
        )
        .await?;
    Ok(row.get(0))
}

/// The default window has to be a window the deployment may actually configure.
const _: () = assert!(DEFAULT_RETENTION_DAYS >= 1 && DEFAULT_RETENTION_DAYS <= MAX_RETENTION_DAYS);

/// A recording is kept far longer than a capture, deliberately: the two are read for different reasons —
/// a capture while something is going wrong now, a recording when a dispute comes up weeks later.
/// Asserted at compile time rather than left as a comment, so making them equal is a decision somebody
/// has to take and not something a tidy-up can do by accident.
const _: () = assert!(DEFAULT_RETENTION_DAYS > crate::capture::DEFAULT_RETENTION_DAYS);
