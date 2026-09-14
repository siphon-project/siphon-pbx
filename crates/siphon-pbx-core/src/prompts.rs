//! The announcement library: prompts uploaded as WAV files.
//!
//! An upload is converted by [`crate::wav::normalise`] from whichever encoding it arrived in (PCM,
//! floating point, A-law or µ-law) and stored as 16-bit PCM at its own sample rate and channel count,
//! so the prompts page can play every prompt back in the browser, which does not play G.711 WAV. The
//! length measured on the way is what flows and the simulator use.

use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use siphon_pbx_flow::ids::PromptId;
use siphon_pbx_flow::model::Reference;

use crate::audit::{self, Actor};
use crate::db::Database;
use crate::error::{Error, Result, conflict_on_duplicate, is_foreign_key_violation};
use crate::references::ensure_unused;
use crate::{TenantId, clean_name, is_uuid, time, wav};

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

/// Add a prompt from an uploaded WAV file, stored as 16-bit PCM.
pub async fn create(
    database: &Database,
    by: Actor<'_>,
    tenant: &TenantId,
    name: &str,
    upload: &[u8],
) -> Result<Prompt> {
    let name = clean_name("prompt", name)?;
    let megabytes = |bytes: usize| bytes.div_ceil(1024 * 1024);
    if upload.len() > MAX_PROMPT_BYTES {
        return Err(Error::Invalid(format!(
            "a prompt may be at most {} MB",
            megabytes(MAX_PROMPT_BYTES)
        )));
    }
    let (audio, info) =
        wav::normalise(upload).map_err(|error| Error::Invalid(error.to_string()))?;
    // 8-bit PCM, A-law and µ-law double in size on the way.
    if audio.len() > MAX_PROMPT_BYTES {
        return Err(Error::Invalid(format!(
            "a prompt may be at most {} MB, and this one comes to {} MB once converted to 16-bit PCM",
            megabytes(MAX_PROMPT_BYTES),
            megabytes(audio.len())
        )));
    }
    let duration = i64::try_from(info.duration_ms)
        .map_err(|_| Error::Invalid("the prompt is too long".to_owned()))?;
    let sample_rate = i32::try_from(info.sample_rate)
        .map_err(|_| Error::Invalid("the sample rate is out of range".to_owned()))?;
    let channels = i16::try_from(info.channels)
        .map_err(|_| Error::Invalid("the channel count is out of range".to_owned()))?;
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
                &duration,
                &sample_rate,
                &channels,
                &audio,
            ],
        )
        .await
        .map_err(conflict_on_duplicate(|| {
            format!("a prompt named \u{201c}{name}\u{201d} already exists")
        }))?;
    let prompt = from_row(&row)?;
    audit::record(
        &transaction,
        Some(tenant),
        by,
        "prompt.created",
        &prompt.name,
    )
    .await?;
    transaction.commit().await?;
    Ok(prompt)
}

/// A prompt's WAV file, in 16-bit PCM.
pub async fn audio(database: &Database, tenant: &TenantId, id: &PromptId) -> Result<Vec<u8>> {
    check_id(id)?;
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT audio FROM prompts WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &id.as_str()],
        )
        .await?
        .ok_or(Error::NotFound("prompt"))?;
    Ok(row.get(0))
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

/// Delete a prompt nothing uses.
pub async fn delete(
    database: &Database,
    by: Actor<'_>,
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
    audit::record(&transaction, Some(tenant), by, "prompt.deleted", &name).await?;
    transaction.commit().await?;
    Ok(())
}
