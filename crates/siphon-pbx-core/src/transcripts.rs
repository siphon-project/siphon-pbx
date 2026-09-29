//! Storing and reading a call's transcript.
//!
//! The transcript of a call arrives after the call is over, from the transcription service the media
//! engine streamed a copy of the audio to. It is stored against the call, scoped to the organisation, and
//! read back by the call log.
//!
//! **Only a call whose flow had a Transcribe step in it ever gets a row.** Nothing here can be reached
//! without one: a write names a call by its SIP Call-ID and that call's flow is what decided whether a
//! transcription was started at all. An organisation that has never drawn the step has no rows.
//!
//! A transcript is checked and bounded before it is stored ([`crate::ai::transcript::checked`]), because it
//! came from a third party by way of a service, which makes it untrusted input however trusted the service
//! is.

use std::time::SystemTime;

use serde::Serialize;

use crate::access::{Viewer, call_content_visible};
use crate::ai::transcript::{Segment, Transcript};
use crate::db::Database;
use crate::error::{Error, Result, parse_stored, to_stored};
use crate::{TenantId, is_uuid, time};

/// A call's transcript as it is read back, with when it was stored.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StoredTranscript {
    pub call_id: String,
    pub segments: Vec<Segment>,
    pub language: Option<String>,
    pub summary: Option<String>,
    pub truncated: bool,
    pub created_at: jiff::Timestamp,
}

impl StoredTranscript {
    /// The transcript as a person reads it, one labelled line per segment.
    pub fn as_text(&self) -> String {
        Transcript {
            segments: self.segments.clone(),
            language: self.language.clone(),
            summary: self.summary.clone(),
            truncated: self.truncated,
        }
        .as_text()
    }
}

const COLUMNS: &str = "call_transcripts.call_id::text, call_transcripts.segments::text,
    call_transcripts.language, call_transcripts.summary, call_transcripts.truncated,
    call_transcripts.created_at";

fn from_row(row: &tokio_postgres::Row) -> Result<StoredTranscript> {
    Ok(StoredTranscript {
        call_id: row.get(0),
        segments: parse_stored("call transcript", row.get(1))?,
        language: row.get(2),
        summary: row.get(3),
        truncated: row.get(4),
        created_at: time::timestamp(row.get::<_, SystemTime>(5))?,
    })
}

/// Store the transcript of the organisation's call with SIP Call-ID `sip_call_id`.
///
/// The call is named by its Call-ID rather than by the row id, because that is the identifier the
/// transcription service has: it is what the media engine correlates on and what the call record already
/// carries. The newest call with that id wins, which matters only in the case of a Call-ID reused across
/// two calls — a transcript belongs to the one that just ended.
///
/// Replaces an existing transcript for the same call rather than adding a second one: a call has one
/// transcript, and a service that retried a post must not double it.
pub async fn store(
    database: &Database,
    tenant: &TenantId,
    sip_call_id: &str,
    transcript: Transcript,
) -> Result<StoredTranscript> {
    let transcript = crate::ai::transcript::checked(transcript)?;
    let segments = to_stored("call transcript", &transcript.segments)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    // Scoped to the organisation in the lookup, so a Call-ID belonging to another one is simply not found.
    let call_id: String = transaction
        .query_opt(
            "SELECT id::text FROM calls
             WHERE tenant_id = $1::text::uuid AND sip_call_id = $2
             ORDER BY started_at DESC LIMIT 1",
            &[&tenant.as_str(), &sip_call_id],
        )
        .await?
        .ok_or(Error::NotFound("call"))?
        .get(0);
    transaction
        .execute(
            "INSERT INTO call_transcripts
                 (call_id, tenant_id, segments, language, summary, truncated)
             VALUES ($1::text::uuid, $2::text::uuid, $3::text::jsonb, $4, $5, $6)
             ON CONFLICT (call_id) DO UPDATE SET
                 segments = excluded.segments,
                 language = excluded.language,
                 summary = excluded.summary,
                 truncated = excluded.truncated,
                 created_at = now()",
            &[
                &call_id,
                &tenant.as_str(),
                &segments,
                &transcript.language,
                &transcript.summary,
                &transcript.truncated,
            ],
        )
        .await?;
    let stored = fetch(&transaction, tenant, &call_id).await?;
    transaction.commit().await?;
    tracing::info!(
        sip_call_id,
        segments = stored.segments.len(),
        summarised = stored.summary.is_some(),
        truncated = stored.truncated,
        "a call's transcript was stored"
    );
    Ok(stored)
}

async fn fetch(
    client: &impl tokio_postgres::GenericClient,
    tenant: &TenantId,
    call_id: &str,
) -> Result<StoredTranscript> {
    let row = client
        .query_opt(
            &format!(
                "SELECT {COLUMNS} FROM call_transcripts
                 WHERE tenant_id = $1::text::uuid AND call_id = $2::text::uuid"
            ),
            &[&tenant.as_str(), &call_id],
        )
        .await?
        .ok_or(Error::NotFound("transcript"))?;
    from_row(&row)
}

/// The transcript of the call `call_id`, when `viewer` may read what was said on it, or not found.
///
/// An administrator reads every call's. A member reads the transcript of a call they placed, one their own
/// phone answered, or one that ended in a mailbox they may see ([`crate::access`]) — not that of a call
/// their phone only rang while a colleague took it. Such a call is not found, exactly as one with no
/// transcript is, so the answer says nothing about what was said to somebody else.
pub async fn get(database: &Database, viewer: &Viewer, call_id: &str) -> Result<StoredTranscript> {
    // A malformed id is "not found" rather than a database error, as every id in a URL is here.
    if !is_uuid(call_id) {
        return Err(Error::NotFound("transcript"));
    }
    let connection = database.get().await?;
    let visible = connection
        .query_opt(
            &format!(
                "SELECT 1 FROM calls WHERE {} AND calls.id = $3::text::uuid",
                call_content_visible(1, 2)
            ),
            &[&viewer.tenant().as_str(), &viewer.member(), &call_id],
        )
        .await?
        .is_some();
    if !visible {
        return Err(Error::NotFound("transcript"));
    }
    fetch(&*connection, viewer.tenant(), call_id).await
}

/// Which of `call_ids` have a transcript, so the call log can say so without reading every one of them.
///
/// The list page shows a mark per call and the transcript itself only when one is opened. Reading every
/// transcript to draw a list of a hundred calls would be tens of megabytes for a column nobody looked at.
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
            "SELECT call_id::text FROM call_transcripts
             WHERE tenant_id = $1::text::uuid
               AND call_id = ANY ($2::text[]::uuid[])",
            &[&tenant.as_str(), &wanted],
        )
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}
