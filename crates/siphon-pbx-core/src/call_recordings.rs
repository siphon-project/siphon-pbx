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
//! **Audio is measured, never claimed.** Every part's duration comes from the file itself: the samples
//! [`crate::wav::normalise`] counts in a WAV, or the last granule position less the pre-skip that
//! [`crate::ogg_opus::inspect`] reads from an Ogg Opus file. A header with nothing behind it is what a
//! media gate refusing every packet produces, and it reads as a complete file; storing one as a recording
//! of some length is how a call comes to look recorded when nothing was captured. A part with no audio in
//! it is refused here and is not stored.
//!
//! **A recording is also a thing of its own,** with an id, beside the call it belongs to: [`list`] reads an
//! organisation's recordings across calls, newest first, a page at a time, and [`get()`] and [`file()`] read one
//! by its id. That is what a program that takes recordings off the PBX lists and downloads, and what the
//! console's Recordings page shows. Each part of a call is one recording there, because each is its own file
//! with its own length and encoding.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};

use crate::access::{Viewer, call_content_visible};
use crate::db::Database;
use crate::error::{Error, Result};
use crate::{TenantId, is_uuid, ogg_opus, time, wav};

/// How long a recording is kept unless the deployment configures otherwise.
///
/// Thirty days rather than the seven captured SIP gets, because the two are kept for different reasons: a
/// capture is read while diagnosing something that is happening now, and a recording is read when a
/// dispute, a complaint or a review comes up, which is weeks later. Seven days would make the feature
/// useless for the thing people record calls for.
pub const DEFAULT_RETENTION_DAYS: u16 = 30;

/// The longest retention a deployment may configure.
///
/// The same ceiling captured traffic has, and for a related reason: audio in Postgres is roughly 240 KB a
/// minute of call (960 KB for an older WAV), so a busy line held for years belongs in an archive with a
/// lifecycle policy rather than in the database the PBX answers calls out of. A year is already several
/// tens of gigabytes for an organisation that records everything.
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
    /// How its audio is encoded, so a player and a download know what they are given.
    pub format: Format,
    /// How many channels it holds: two for a call the media engine recorded in both directions.
    pub channels: i16,
}

/// One part on its way in: the audio the engine wrote, and when it started.
#[derive(Debug, Clone)]
pub struct NewPart<'a> {
    pub position: i32,
    pub started_at: jiff::Timestamp,
    /// The engine's own file name for this part, which is also what makes storing it idempotent.
    pub key: &'a str,
    /// What the bytes are: they are measured as that format, and a file that is not one is refused.
    pub format: Format,
    /// How the audio reached the PBX: a call it recorded itself, or a session another PBX sent it.
    pub source: Source,
    pub audio: &'a [u8],
}

/// How the audio of a recording reached the PBX.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// A call through this PBX, recorded because its flow had a Record step in it.
    Own,
    /// A session another PBX sent this one to record (SIPREC, RFC 7866), kept as a call of its own.
    Siprec,
}

impl Source {
    fn as_str(self) -> &'static str {
        match self {
            Self::Own => "own",
            Self::Siprec => "siprec",
        }
    }

    fn parse(text: &str) -> Result<Self> {
        match text {
            "own" => Ok(Self::Own),
            "siprec" => Ok(Self::Siprec),
            other => Err(Error::Corrupt {
                what: "recording",
                reason: format!("{other} is not a recording source this release knows"),
            }),
        }
    }
}

/// How a recording's bytes are encoded, which decides the content type they are served with.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Format {
    /// 16-bit PCM in a WAV file, which is what a Record step made before the media engine could record a
    /// call a bot had taken over. Those recordings are kept and served as they are.
    Wav,
    /// Opus in an Ogg file: what a Record step makes now, caller on the left and the other side on the right.
    OggOpus,
}

impl Format {
    /// The name the database stores it under.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::OggOpus => "ogg_opus",
        }
    }

    pub(crate) fn parse(text: &str) -> Result<Self> {
        match text {
            "wav" => Ok(Self::Wav),
            "ogg_opus" => Ok(Self::OggOpus),
            other => Err(Error::Corrupt {
                what: "recording",
                reason: format!("{other} is not a recording format this release knows"),
            }),
        }
    }

    /// The media type the bytes are served as.
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Wav => "audio/wav",
            // RFC 7845 section 9: Opus in Ogg is audio/ogg, and the codecs parameter says which.
            Self::OggOpus => "audio/ogg; codecs=opus",
        }
    }
}

/// Which way a recorded call went, from who started it.
///
/// Worked out from what the call's record already holds rather than stored: a call placed through the API
/// or by one of the organisation's own phones that left through a carrier went **out**; one of the
/// organisation's phones calling something that stayed inside the PBX (another extension, a menu, a
/// mailbox) is **internal**; every other call came **in**.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Inbound,
    Outbound,
    Internal,
}

impl Direction {
    fn parse(text: &str) -> Result<Self> {
        match text {
            "inbound" => Ok(Self::Inbound),
            "outbound" => Ok(Self::Outbound),
            "internal" => Ok(Self::Internal),
            other => Err(Error::Corrupt {
                what: "recording",
                reason: format!("{other} is not a direction"),
            }),
        }
    }
}

/// The SQL that works out a call's [`Direction`] from its row in `calls`. A leg dialled to a URI as written
/// rather than to a registered address-of-record is a carrier's or another system's, which is what makes a
/// call from one of our phones go out.
const DIRECTION: &str = "CASE
         WHEN calls.siprec IS NOT NULL THEN NULL
         WHEN calls.api_token_name IS NOT NULL THEN 'outbound'
         WHEN calls.caller_extension IS NULL THEN 'inbound'
         WHEN EXISTS (SELECT 1 FROM call_legs
                      WHERE call_legs.call_id = calls.id AND call_legs.aor IS NULL) THEN 'outbound'
         ELSE 'internal' END";

/// What a recording is of: the call it belongs to, as the call log names it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RecordedCall {
    /// The call's own id, the one `/calls/{id}/recording` takes.
    pub id: String,
    /// The SIP Call-ID it arrived or was placed with, which the call log finds it by.
    pub sip_call_id: String,
    pub caller_number: String,
    pub caller_name: String,
    /// The number the call was for.
    pub called_number: String,
    /// Null for a recording session another PBX sent (SIPREC): its metadata says who took part, not which way
    /// the call went, and this is not guessed.
    pub direction: Option<Direction>,
    /// For a recording session another PBX sent (SIPREC): the recording client's address. Null for every other
    /// call, and for a session recorded before this was kept.
    pub siprec_source: Option<String>,
    /// For a recording session sent to the PBX's address: the participant number that selected the organisation.
    pub siprec_selected_by: Option<String>,
    pub started_at: jiff::Timestamp,
    pub ended_at: jiff::Timestamp,
    pub duration_ms: i64,
}

/// One recording as the list across calls and a read by id answer it. The audio is fetched separately.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Recording {
    pub id: String,
    /// Which part of its call this is, counting from one.
    pub position: i32,
    pub source: Source,
    pub format: Format,
    pub channels: i16,
    pub started_at: jiff::Timestamp,
    pub duration_ms: i64,
    /// How much storage it takes.
    pub bytes: i64,
    pub call: RecordedCall,
}

/// Which recordings a list is limited to. Every bound is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    /// Recordings that started at or after this.
    pub from: Option<jiff::Timestamp>,
    /// Recordings that started before this.
    pub to: Option<jiff::Timestamp>,
    pub source: Option<Source>,
}

/// Where a page of the list carries on from: the last recording the previous page held. Opaque to a
/// client, which passes back the `next` it was given.
///
/// A position in the order rather than an offset, so a recording stored while somebody pages through the
/// list (which is newest first, so lands before the first page) does not shift every later page by one
/// and repeat a recording, and one swept by retention does not make the next page skip one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    started_at: jiff::Timestamp,
    id: String,
}

impl Cursor {
    /// The cursor as a client is given it.
    pub fn encode(&self) -> String {
        crate::base64url::encode(
            format!("{}.{}", self.started_at.as_microsecond(), self.id).as_bytes(),
        )
    }

    /// The cursor `text` names, or why it is not one.
    pub fn decode(text: &str) -> Result<Self> {
        let invalid = || Error::Invalid("that is not a cursor this list gave out".to_owned());
        let bytes = crate::base64url::decode(text).ok_or_else(invalid)?;
        let text = String::from_utf8(bytes).map_err(|_| invalid())?;
        let (micros, id) = text.split_once('.').ok_or_else(invalid)?;
        let micros: i64 = micros.parse().map_err(|_| invalid())?;
        let started_at = jiff::Timestamp::from_microsecond(micros).map_err(|_| invalid())?;
        if !is_uuid(id) {
            return Err(invalid());
        }
        Ok(Self {
            started_at,
            id: id.to_owned(),
        })
    }
}

/// One page of the list, and where the next one starts if there is one.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Page {
    pub recordings: Vec<Recording>,
    /// Pass this back as the cursor for the next page; null on the last one.
    pub next: Option<String>,
}

/// The longest page a list may ask for.
pub const MAX_PAGE: i64 = 200;

/// A recording's audio and how it is encoded.
#[derive(Debug, Clone, PartialEq)]
pub struct Audio {
    pub bytes: Vec<u8>,
    pub format: Format,
}

const COLUMNS: &str = "call_recordings.call_id::text, call_recordings.position,
    call_recordings.started_at, call_recordings.duration_ms, length(call_recordings.audio)::bigint,
    call_recordings.format, call_recordings.channels";

fn from_row(row: &tokio_postgres::Row) -> Result<Part> {
    Ok(Part {
        call_id: row.get(0),
        position: row.get(1),
        started_at: time::timestamp(row.get::<_, SystemTime>(2))?,
        duration_ms: row.get(3),
        bytes: row.get(4),
        format: Format::parse(row.get(5))?,
        channels: row.get(6),
    })
}

/// What a part's bytes measure as, and the bytes to keep.
struct Measured {
    audio: Vec<u8>,
    duration_ms: u64,
    channels: u16,
}

/// Measure the audio of a part as the format it claims to be, refusing a file that is not one.
fn measure(part: &NewPart<'_>) -> Result<Measured> {
    match part.format {
        Format::Wav => {
            let (audio, info) =
                wav::normalise(part.audio).map_err(|error| Error::Invalid(error.to_string()))?;
            Ok(Measured {
                audio,
                duration_ms: info.duration_ms,
                channels: info.channels,
            })
        }
        Format::OggOpus => {
            let info =
                ogg_opus::inspect(part.audio).map_err(|error| Error::Invalid(error.to_string()))?;
            Ok(Measured {
                audio: part.audio.to_vec(),
                duration_ms: info.duration_ms,
                channels: u16::from(info.channels),
            })
        }
    }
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
    let measured = measure(part)?;
    if measured.duration_ms == 0 {
        return Err(Error::Invalid(
            "the media engine recorded no audio at all".to_owned(),
        ));
    }
    let duration = i64::try_from(measured.duration_ms)
        .map_err(|_| Error::Invalid("recording too long".to_owned()))?;
    // Counted from the file, like the duration: the file says how many channels it holds.
    let channels = i16::try_from(measured.channels)
        .map_err(|_| Error::Invalid("too many channels".to_owned()))?;
    let audio = measured.audio;
    let connection = database.get().await?;
    // The call is named by its row id and the organisation by its own, and both are checked by the
    // statement rather than before it: a part may only be attached to a call this organisation owns.
    let stored = connection
        .execute(
            "INSERT INTO call_recordings
                 (call_id, position, tenant_id, recording_key, started_at, duration_ms, audio,
                  source, format, channels)
             SELECT calls.id, $3, calls.tenant_id, $4, $5, $6, $7, $10, $8, $9 FROM calls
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
                &part.format.as_str(),
                &channels,
                &part.source.as_str(),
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
    Ok(measured.duration_ms)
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
) -> Result<Audio> {
    if !is_uuid(call_id) {
        return Err(Error::NotFound("recording"));
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT call_recordings.audio, call_recordings.format FROM call_recordings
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
    audio_from_row(&row)
}

fn audio_from_row(row: &tokio_postgres::Row) -> Result<Audio> {
    Ok(Audio {
        bytes: row.get(0),
        format: Format::parse(row.get(1))?,
    })
}

/// What [`recording_from_row`] reads: the recording, then its call.
fn recording_columns() -> String {
    format!(
        "call_recordings.id::text, call_recordings.position, call_recordings.source,
         call_recordings.format, call_recordings.channels, call_recordings.started_at,
         call_recordings.duration_ms, length(call_recordings.audio)::bigint,
         calls.id::text, calls.sip_call_id, calls.caller_number, calls.caller_name,
         calls.dialled_number, {DIRECTION}, calls.started_at, calls.ended_at, host(calls.siprec_source),
         calls.siprec_selected_by"
    )
}

fn recording_from_row(row: &tokio_postgres::Row) -> Result<Recording> {
    let call_started = time::timestamp(row.get::<_, SystemTime>(14))?;
    let call_ended = time::timestamp(row.get::<_, SystemTime>(15))?;
    Ok(Recording {
        id: row.get(0),
        position: row.get(1),
        source: Source::parse(row.get(2))?,
        format: Format::parse(row.get(3))?,
        channels: row.get(4),
        started_at: time::timestamp(row.get::<_, SystemTime>(5))?,
        duration_ms: row.get(6),
        bytes: row.get(7),
        call: RecordedCall {
            id: row.get(8),
            sip_call_id: row.get(9),
            caller_number: row.get(10),
            caller_name: row.get(11),
            called_number: row.get(12),
            direction: row
                .get::<_, Option<&str>>(13)
                .map(Direction::parse)
                .transpose()?,
            siprec_source: row.get(16),
            siprec_selected_by: row.get(17),
            started_at: call_started,
            ended_at: call_ended,
            duration_ms: call_ended
                .duration_since(call_started)
                .as_millis()
                .try_into()
                .unwrap_or(i64::MAX)
                .max(0),
        },
    })
}

/// A page of the recordings `viewer` may read, newest first, at most `limit` of them, after `cursor` when
/// one is given.
///
/// The same rule as a call's own parts decides which: an administrator, an operator acting as the
/// organisation and an organisation's token read every recording; a member reads those of the calls whose
/// content is theirs. A member's list is therefore not shorter by the recordings they may not hear in any
/// way that says those exist.
///
/// The order is `(started_at, id)`, both descending, which is total: two parts that started in the same
/// microsecond still have one order, so a page boundary between them neither repeats nor skips either.
pub async fn list(
    database: &Database,
    viewer: &Viewer,
    filter: &Filter,
    cursor: Option<&Cursor>,
    limit: i64,
) -> Result<Page> {
    if !(1..=MAX_PAGE).contains(&limit) {
        return Err(Error::Invalid(format!(
            "a page holds from 1 to {MAX_PAGE} recordings"
        )));
    }
    if let (Some(from), Some(to)) = (filter.from, filter.to)
        && from >= to
    {
        return Err(Error::Invalid("from must be before to".to_owned()));
    }
    let connection = database.get().await?;
    let from = filter.from.map(time::system_time);
    let to = filter.to.map(time::system_time);
    let source = filter.source.map(Source::as_str);
    let after_time = cursor.map(|cursor| time::system_time(cursor.started_at));
    let after_id = cursor.map(|cursor| cursor.id.as_str());
    // One more than the page, to know whether there is a next one without a second query.
    let fetch = limit + 1;
    let rows = connection
        .query(
            &format!(
                "SELECT {} FROM call_recordings
                 JOIN calls ON calls.id = call_recordings.call_id
                 WHERE call_recordings.tenant_id = $1::text::uuid AND {}
                   AND ($3::timestamptz IS NULL OR call_recordings.started_at >= $3)
                   AND ($4::timestamptz IS NULL OR call_recordings.started_at < $4)
                   AND ($5::text IS NULL OR call_recordings.source = $5)
                   AND ($6::timestamptz IS NULL
                        OR (call_recordings.started_at, call_recordings.id)
                           < ($6::timestamptz, $7::text::uuid))
                 ORDER BY call_recordings.started_at DESC, call_recordings.id DESC
                 LIMIT $8",
                recording_columns(),
                call_content_visible(1, 2)
            ),
            &[
                &viewer.tenant().as_str(),
                &viewer.member(),
                &from,
                &to,
                &source,
                &after_time,
                &after_id,
                &fetch,
            ],
        )
        .await?;
    let mut recordings = rows
        .iter()
        .map(recording_from_row)
        .collect::<Result<Vec<_>>>()?;
    let more = recordings.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    recordings.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
    let next = more.then(|| recordings.last()).flatten().map(|last| {
        Cursor {
            started_at: last.started_at,
            id: last.id.clone(),
        }
        .encode()
    });
    Ok(Page { recordings, next })
}

/// The recording `id`, when `viewer` may read it, with its call.
pub async fn get(database: &Database, viewer: &Viewer, id: &str) -> Result<Recording> {
    if !is_uuid(id) {
        return Err(Error::NotFound("recording"));
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT {} FROM call_recordings
                 JOIN calls ON calls.id = call_recordings.call_id
                 WHERE call_recordings.tenant_id = $1::text::uuid AND {}
                   AND call_recordings.id = $3::text::uuid",
                recording_columns(),
                call_content_visible(1, 2)
            ),
            &[&viewer.tenant().as_str(), &viewer.member(), &id],
        )
        .await?
        .ok_or(Error::NotFound("recording"))?;
    recording_from_row(&row)
}

/// The audio of the recording `id`, when `viewer` may hear it.
pub async fn file(database: &Database, viewer: &Viewer, id: &str) -> Result<Audio> {
    if !is_uuid(id) {
        return Err(Error::NotFound("recording"));
    }
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "SELECT call_recordings.audio, call_recordings.format FROM call_recordings
                 JOIN calls ON calls.id = call_recordings.call_id
                 WHERE call_recordings.tenant_id = $1::text::uuid AND {}
                   AND call_recordings.id = $3::text::uuid",
                call_content_visible(1, 2)
            ),
            &[&viewer.tenant().as_str(), &viewer.member(), &id],
        )
        .await?
        .ok_or(Error::NotFound("recording"))?;
    audio_from_row(&row)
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

/// Delete every recording older than `retention_days`, and say how many parts went; `None` when
/// `leader`'s process does not hold the leader lease, in which case nothing is deleted.
///
/// One window for every organisation: what the deployment does with no retention policy. A call under
/// hold keeps its audio, and an organisation under hold is not visited. Deleting is by row rather than by
/// dropping a partition — the shape captured traffic uses — because a recording is addressed by its call
/// for its whole life and partitioning by day would put a call's parts in different tables as a call
/// crossing midnight gains one. The batches and the leader's lease are [`crate::retention_sweep`]'s.
pub async fn prune(
    database: &Database,
    leader: &crate::instances::Registration,
    retention_days: u16,
    now: jiff::Timestamp,
) -> Result<Option<u64>> {
    if !crate::retention_sweep::leads(database, leader).await? {
        return Ok(None);
    }
    let cutoff = now - jiff::SignedDuration::from_hours(24 * i64::from(retention_days));
    let mut swept = 0;
    for organisation in crate::retention_sweep::organisations(database).await? {
        if organisation.held {
            continue;
        }
        let Some((rows, _)) =
            crate::retention_sweep::recordings(database, leader, &organisation.id, cutoff).await?
        else {
            break;
        };
        swept += rows;
    }
    Ok(Some(swept))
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
