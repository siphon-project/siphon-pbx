//! The announcement library: prompts uploaded as WAV files.
//!
//! An upload is converted by [`crate::wav::normalise`] from whichever encoding it arrived in (PCM,
//! floating point, A-law or µ-law) and stored as 16-bit PCM at its own sample rate and channel count,
//! so the prompts page can play every prompt back in the browser, which does not play G.711 WAV. The
//! length measured on the way is what flows and the simulator use.
//!
//! A prompt's audio can be replaced by another upload, converted the same way. The prompt keeps its id
//! and name, so every flow, queue and mailbox that names it plays the new audio without being changed.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::PromptId;
use siphon_pbx_flow::model::Reference;
use tokio_postgres::GenericClient;

use crate::audit::{self, Actor, Author};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate, is_foreign_key_violation};
use crate::references::ensure_unused;
use crate::{TenantId, clean_name, is_uuid, password, time, wav};

/// The largest prompt accepted, both as uploaded and as stored in 16-bit PCM: ten minutes of 16-bit
/// stereo at 8 kHz, or about a minute at 48 kHz.
pub const MAX_PROMPT_BYTES: usize = 20 * 1024 * 1024;

/// A prompt, without its audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Prompt {
    pub id: PromptId,
    pub name: String,
    pub duration_ms: u64,
    pub sample_rate: u32,
    pub channels: u16,
    pub size_bytes: u64,
    pub created_at: jiff::Timestamp,
}

/// The changeable part of a prompt.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PromptUpdate {
    pub name: String,
}

pub(crate) fn check_id(id: &PromptId) -> Result<()> {
    if is_uuid(id.as_str()) {
        Ok(())
    } else {
        Err(Error::NotFound("prompt"))
    }
}

fn from_row(row: &tokio_postgres::Row) -> Result<Prompt> {
    let duration: i64 = row.get(2);
    let sample_rate: i32 = row.get(3);
    let channels: i16 = row.get(4);
    let size: i32 = row.get(5);
    let corrupt = |field: &str| Error::Corrupt {
        what: "prompt",
        reason: format!("{field} out of range"),
    };
    Ok(Prompt {
        id: PromptId::from(row.get::<_, String>(0)),
        name: row.get(1),
        duration_ms: u64::try_from(duration).map_err(|_| corrupt("duration"))?,
        sample_rate: u32::try_from(sample_rate).map_err(|_| corrupt("sample rate"))?,
        channels: u16::try_from(channels).map_err(|_| corrupt("channels"))?,
        size_bytes: u64::try_from(size).map_err(|_| corrupt("size"))?,
        created_at: time::timestamp(row.get::<_, SystemTime>(6))?,
    })
}

const COLUMNS: &str =
    "id::text, name, duration_ms, sample_rate, channels, octet_length(audio), created_at";

/// All prompts, by name.
pub async fn list(database: &Database, tenant: &TenantId) -> Result<Vec<Prompt>> {
    let connection = database.get().await?;
    let rows = connection
        .query(
            &format!(
                "SELECT {COLUMNS} FROM prompts WHERE tenant_id = $1::text::uuid ORDER BY name"
            ),
            &[&tenant.as_str()],
        )
        .await?;
    rows.iter().map(from_row).collect()
}

/// An upload converted for storage: the 16-bit PCM WAV file, and what it measured as the columns hold
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StoredAudio {
    pub(crate) audio: Vec<u8>,
    pub(crate) duration_ms: i64,
    pub(crate) sample_rate: i32,
    pub(crate) channels: i16,
}

/// Where a prompt's audio came from, which decides only whether a WAV file it refuses is diagnosed in
/// the log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Origin {
    /// A WAV file somebody uploaded. What it holds is the administrator's own, so the error message
    /// they are shown is the whole of what is written about it.
    Uploaded,
    /// Audio a configured voice spoke from text. These are bytes an endpoint we asked answered with,
    /// so a file that will not parse is a fault in the endpoint's output or in the parser, and neither
    /// can be found from "the WAV file is cut short" alone.
    Generated,
}

/// Check an upload's size and convert it to 16-bit PCM. A new prompt and a replacement both come
/// through here.
fn stored_audio(upload: &[u8], origin: Origin) -> Result<StoredAudio> {
    check_upload(upload, origin)
}

/// An uploaded WAV file checked and converted exactly as a prompt's is, for audio that is stored somewhere
/// other than the `prompts` table (the operator's recording notice) and copied into it later.
pub(crate) fn checked_upload(upload: &[u8]) -> Result<StoredAudio> {
    check_upload(upload, Origin::Uploaded)
}

fn check_upload(upload: &[u8], origin: Origin) -> Result<StoredAudio> {
    let megabytes = |bytes: usize| bytes.div_ceil(1024 * 1024);
    if upload.len() > MAX_PROMPT_BYTES {
        return Err(Error::Invalid(format!(
            "a prompt may be at most {} MB",
            megabytes(MAX_PROMPT_BYTES)
        )));
    }
    let (audio, info) = wav::normalise(upload).map_err(|error| {
        if origin == Origin::Generated {
            // The header and the chunk table of our own generated audio, which is the one thing that
            // makes a refusal like this diagnosable after the fact. Bounded to the head deliberately:
            // the declared lengths and the format are what a refusal turns on, and the samples say
            // nothing. Not an upload, so there is nobody's content in it.
            tracing::warn!(
                bytes = upload.len(),
                head = %wav::head_as_hex(upload),
                chunks = %wav::chunk_map(upload),
                "audio spoken from text was refused: {error}"
            );
        }
        Error::Invalid(error.to_string())
    })?;
    // 8-bit PCM, A-law and µ-law double in size on the way.
    if audio.len() > MAX_PROMPT_BYTES {
        return Err(Error::Invalid(format!(
            "a prompt may be at most {} MB, and this one comes to {} MB once converted to 16-bit PCM",
            megabytes(MAX_PROMPT_BYTES),
            megabytes(audio.len())
        )));
    }
    Ok(StoredAudio {
        duration_ms: i64::try_from(info.duration_ms)
            .map_err(|_| Error::Invalid("the prompt is too long".to_owned()))?,
        sample_rate: i32::try_from(info.sample_rate)
            .map_err(|_| Error::Invalid("the sample rate is out of range".to_owned()))?,
        channels: i16::try_from(info.channels)
            .map_err(|_| Error::Invalid("the channel count is out of range".to_owned()))?,
        audio,
    })
}

/// Add a prompt from an uploaded WAV file, stored as 16-bit PCM.
pub async fn create(
    database: &Database,
    by: impl Into<Author<'_>>,
    tenant: &TenantId,
    name: &str,
    upload: &[u8],
) -> Result<Prompt> {
    insert(
        database,
        by.into(),
        tenant,
        name,
        upload,
        Origin::Uploaded,
        "prompt.created",
    )
    .await
}

/// Add a prompt whose audio was spoken from text by a configured voice rather than recorded.
///
/// The same storage, the same conversion and the same row as an upload: a generated prompt is an
/// ordinary prompt from here on, which is what keeps the call path untouched. Only the audit entry
/// differs, so the log says where the audio came from.
pub async fn create_generated(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    name: &str,
    audio: &[u8],
) -> Result<Prompt> {
    insert(
        database,
        by.into(),
        tenant,
        name,
        audio,
        Origin::Generated,
        "prompt.generated",
    )
    .await
}

async fn insert(
    database: &Database,
    by: Author<'_>,
    tenant: &TenantId,
    name: &str,
    upload: &[u8],
    origin: Origin,
    action: &'static str,
) -> Result<Prompt> {
    let name = clean_name("prompt", name)?;
    let stored = stored_audio(upload, origin)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_one(
            &format!(
                "INSERT INTO prompts (tenant_id, name, duration_ms, sample_rate, channels, audio)
                 VALUES ($1::text::uuid, $2, $3, $4, $5, $6) RETURNING {COLUMNS}"
            ),
            &[
                &tenant.as_str(),
                &name,
                &stored.duration_ms,
                &stored.sample_rate,
                &stored.channels,
                &stored.audio,
            ],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a prompt named \u{201c}{name}\u{201d} already exists")
        }))?;
    let prompt = from_row(&row)?;
    by.record(&transaction, tenant, action, &prompt.name)
        .await?;
    transaction.commit().await?;
    Ok(prompt)
}

/// Add a prompt to `tenant` in `client`'s transaction from audio already checked and converted, which is how
/// the operator's recording notice becomes an organisation's own prompt at the moment the organisation is
/// created. An ordinary prompt from here on: the same row, the same audit entry as an upload.
pub(crate) async fn insert_checked(
    client: &impl GenericClient,
    by: Actor<'_>,
    tenant: &TenantId,
    name: &str,
    stored: &StoredAudio,
) -> Result<Prompt> {
    let name = clean_name("prompt", name)?;
    let row = client
        .query_one(
            &format!(
                "INSERT INTO prompts (tenant_id, name, duration_ms, sample_rate, channels, audio)
                 VALUES ($1::text::uuid, $2, $3, $4, $5, $6) RETURNING {COLUMNS}"
            ),
            &[
                &tenant.as_str(),
                &name,
                &stored.duration_ms,
                &stored.sample_rate,
                &stored.channels,
                &stored.audio,
            ],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a prompt named \u{201c}{name}\u{201d} already exists")
        }))?;
    let prompt = from_row(&row)?;
    audit::record(client, Some(tenant), by, "prompt.created", &prompt.name).await?;
    Ok(prompt)
}

/// A prompt's WAV file with the digest of exactly those bytes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptAudio {
    /// The SHA-256 of `wav`, in lowercase hex. It names both the HTTP entity tag the audio is served
    /// under and the file the media engine plays it from, which is why it is the digest rather than
    /// the quoted tag: a file name has no quotes in it.
    pub digest: String,
    /// In 16-bit PCM.
    pub wav: Vec<u8>,
}

impl PromptAudio {
    /// A strong HTTP entity tag for these bytes: the digest, quoted (RFC 9110 §8.8.3).
    pub fn entity_tag(&self) -> String {
        quoted(&self.digest)
    }
}

/// A prompt's WAV file, read in one statement with the hash stored beside it, so the digest describes
/// the audio returned with it even when the audio is being replaced.
pub async fn audio(database: &Database, tenant: &TenantId, id: &PromptId) -> Result<PromptAudio> {
    check_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT audio_sha256, audio FROM prompts
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("prompt"))?;
    Ok(PromptAudio {
        digest: password::to_hex(row.get(0)),
        wav: row.get(1),
    })
}

/// The digest of a prompt's audio, from the hash stored with it, without reading the audio.
///
/// One small row rather than up to [`MAX_PROMPT_BYTES`], which is what makes playing a prompt the
/// engine already holds cost nothing: the digest names the file, and the audio is read only when that
/// file has to be written.
pub async fn digest(database: &Database, tenant: &TenantId, id: &PromptId) -> Result<String> {
    check_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT audio_sha256 FROM prompts WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("prompt"))?;
    Ok(password::to_hex(row.get(0)))
}

/// The entity tag of a prompt's audio, without reading the audio.
pub async fn audio_entity_tag(
    database: &Database,
    tenant: &TenantId,
    id: &PromptId,
) -> Result<String> {
    Ok(quoted(&digest(database, tenant, id).await?))
}

/// Every prompt's audio digest, across every organisation: which files a store of prompt audio keyed
/// by digest should still be holding, and so which of its files nothing refers to any more.
pub async fn digests(database: &Database) -> Result<Vec<String>> {
    let connection = database.get().await?;
    let rows = connection
        .query("SELECT DISTINCT audio_sha256 FROM prompts", &[])
        .await?;
    Ok(rows
        .iter()
        .map(|row| password::to_hex(row.get(0)))
        .collect())
}

/// A digest as a strong HTTP entity tag: quoted. Postgres keeps the hash with the audio (migration
/// 16), so it changes exactly when the audio does.
fn quoted(digest: &str) -> String {
    format!("\"{digest}\"")
}

/// Rename a prompt.
pub async fn update(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &PromptId,
    update: &PromptUpdate,
) -> Result<Prompt> {
    check_id(id)?;
    let name = clean_name("prompt", &update.name)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE prompts SET name = $3 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
                 RETURNING {COLUMNS}"
            ),
            &[&tenant.as_str(), &id.as_str(), &name],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a prompt named \u{201c}{name}\u{201d} already exists")
        }))?
        .ok_or(Error::NotFound("prompt"))?;
    let prompt = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "prompt.updated",
        &prompt.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(prompt)
}

/// Replace a prompt's audio with an uploaded WAV file, stored as 16-bit PCM. The prompt keeps its id
/// and name, so whatever plays it plays the new audio; an upload that is refused changes nothing.
pub async fn replace_audio(
    database: &Database,
    by: impl Into<Author<'_>>,
    tenant: &TenantId,
    id: &PromptId,
    upload: &[u8],
) -> Result<Prompt> {
    replace(
        database,
        by.into(),
        tenant,
        id,
        upload,
        Origin::Uploaded,
        "prompt.audio_replaced",
    )
    .await
}

/// Replace a prompt's audio with audio spoken from text, keeping its id and name. As with a new
/// generated prompt, only the audit entry tells it from a replacement by upload.
pub async fn replace_audio_generated(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    id: &PromptId,
    audio: &[u8],
) -> Result<Prompt> {
    replace(
        database,
        by.into(),
        tenant,
        id,
        audio,
        Origin::Generated,
        "prompt.audio_generated",
    )
    .await
}

async fn replace(
    database: &Database,
    by: Author<'_>,
    tenant: &TenantId,
    id: &PromptId,
    upload: &[u8],
    origin: Origin,
    action: &'static str,
) -> Result<Prompt> {
    check_id(id)?;
    let stored = stored_audio(upload, origin)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    let row = transaction
        .query_opt(
            &format!(
                "UPDATE prompts SET duration_ms = $3, sample_rate = $4, channels = $5, audio = $6
                 WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid RETURNING {COLUMNS}"
            ),
            &[
                &tenant.as_str(),
                &id.as_str(),
                &stored.duration_ms,
                &stored.sample_rate,
                &stored.channels,
                &stored.audio,
            ],
        )
        .await?
        .ok_or(Error::NotFound("prompt"))?;
    let prompt = from_row(&row)?;
    by.record(&transaction, tenant, action, &prompt.name)
        .await?;
    transaction.commit().await?;
    Ok(prompt)
}

/// Delete a prompt nothing uses.
pub async fn delete(
    database: &Database,
    by: impl Into<Author<'_>>,
    tenant: &TenantId,
    id: &PromptId,
) -> Result<()> {
    check_id(id)?;
    let mut connection = database.get().await?;
    let transaction = connection.transaction().await?;
    ensure_unused(&transaction, tenant, Reference::Prompt(id), "prompt").await?;
    let name: String = transaction
        .query_opt(
            "DELETE FROM prompts WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             RETURNING name",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await
        .map_err(|error| {
            // A mailbox took the prompt as its greeting between the check above and the delete.
            if is_foreign_key_violation(&error) {
                Error::Conflict("the prompt is still used by a mailbox".to_owned())
            } else {
                Error::Database(error)
            }
        })?
        .ok_or(Error::NotFound("prompt"))?
        .get(0);
    by.into()
        .record(&transaction, tenant, "prompt.deleted", &name)
        .await?;
    transaction.commit().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    // FIPS 180-2, appendix B.1: the SHA-256 of "abc".
    const SHA_256_OF_ABC: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn the_entity_tag_is_the_stored_sha_256_in_lowercase_hex_quoted() {
        let digest = password::from_hex(SHA_256_OF_ABC).expect("hex");
        assert_eq!(
            quoted(&password::to_hex(&digest)),
            format!("\"{SHA_256_OF_ABC}\"")
        );
    }

    #[test]
    fn an_audio_digest_names_a_file_and_quotes_into_its_entity_tag() {
        let audio = PromptAudio {
            digest: SHA_256_OF_ABC.to_owned(),
            wav: b"abc".to_vec(),
        };
        // The file name has to be usable as one: no quotes, no path separators, nothing to escape.
        assert!(
            audio
                .digest
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        );
        assert_eq!(audio.entity_tag(), format!("\"{SHA_256_OF_ABC}\""));
    }
}
