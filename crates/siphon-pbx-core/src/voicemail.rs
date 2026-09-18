//! Completed voicemail audio, owned by the mailbox's organisation.

use crate::{Error, TenantId, db::Database, error::Result, is_uuid, wav};
use serde::Serialize;
use siphon_pbx_flow::ids::MailboxId;

#[derive(Debug, Serialize)]
pub struct Message {
    pub id: String,
    pub caller_number: Option<String>,
    pub caller_name: Option<String>,
    pub received_at: String,
    pub duration_ms: i64,
}

pub struct Recording<'a> {
    pub tenant: &'a TenantId,
    pub mailbox: &'a MailboxId,
    pub key: &'a str,
    pub sip_call_id: &'a str,
    pub caller_number: Option<&'a str>,
    pub caller_name: Option<&'a str>,
}

/// Only a completed, non-empty WAV becomes a message. Its actual samples determine the duration.
pub async fn save(database: &Database, recording: &Recording<'_>, bytes: &[u8]) -> Result<u64> {
    let (audio, info) = wav::normalise(bytes).map_err(|error| Error::Invalid(error.to_string()))?;
    if info.duration_ms == 0 {
        return Err(Error::Invalid(
            "the recording contains no message".to_owned(),
        ));
    }
    let duration = i64::try_from(info.duration_ms)
        .map_err(|_| Error::Invalid("recording too long".to_owned()))?;
    let connection = database.get().await?;
    let inserted = connection.execute(
        "INSERT INTO voicemail_messages (tenant_id, mailbox_id, recording_key, sip_call_id, caller_number, caller_name, duration_ms, audio)
         SELECT tenant_id, id, $3, $4, $5, $6, $7, $8 FROM mailboxes
         WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
         ON CONFLICT (recording_key) DO NOTHING",
        &[&recording.tenant.as_str(), &recording.mailbox.as_str(), &recording.key,
          &recording.sip_call_id, &recording.caller_number, &recording.caller_name, &duration, &audio],
    ).await?;
    if inserted == 0 && connection.query_opt(
        "SELECT 1 FROM voicemail_messages WHERE tenant_id = $1::text::uuid AND mailbox_id = $2::text::uuid AND recording_key = $3",
        &[&recording.tenant.as_str(), &recording.mailbox.as_str(), &recording.key],
    ).await?.is_none() {
        return Err(Error::NotFound("mailbox"));
    }
    Ok(info.duration_ms)
}

fn check(mailbox: &MailboxId, message: Option<&str>) -> Result<()> {
    if !is_uuid(mailbox.as_str()) || message.is_some_and(|id| !is_uuid(id)) {
        return Err(Error::NotFound("voicemail message"));
    }
    Ok(())
}

pub async fn list(
    database: &Database,
    tenant: &TenantId,
    mailbox: &MailboxId,
) -> Result<Vec<Message>> {
    check(mailbox, None)?;
    let connection = database.get().await?;
    if connection
        .query_opt(
            "SELECT 1 FROM mailboxes WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &mailbox.as_str()],
        )
        .await?
        .is_none()
    {
        return Err(Error::NotFound("mailbox"));
    }
    let rows = connection
        .query(
            "SELECT id::text, caller_number, caller_name,
         to_char(received_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), duration_ms
         FROM voicemail_messages WHERE tenant_id = $1::text::uuid AND mailbox_id = $2::text::uuid
         ORDER BY received_at DESC, id DESC LIMIT 200",
            &[&tenant.as_str(), &mailbox.as_str()],
        )
        .await?;
    Ok(rows
        .iter()
        .map(|row| Message {
            id: row.get(0),
            caller_number: row.get(1),
            caller_name: row.get(2),
            received_at: row.get(3),
            duration_ms: row.get(4),
        })
        .collect())
}

pub async fn audio(
    database: &Database,
    tenant: &TenantId,
    mailbox: &MailboxId,
    message: &str,
) -> Result<Vec<u8>> {
    check(mailbox, Some(message))?;
    let connection = database.get().await?;
    connection.query_opt("SELECT audio FROM voicemail_messages WHERE tenant_id = $1::text::uuid AND mailbox_id = $2::text::uuid AND id = $3::text::uuid",
        &[&tenant.as_str(), &mailbox.as_str(), &message]).await?
        .map(|row| row.get(0)).ok_or(Error::NotFound("voicemail message"))
}

pub async fn delete(
    database: &Database,
    tenant: &TenantId,
    mailbox: &MailboxId,
    message: &str,
) -> Result<()> {
    check(mailbox, Some(message))?;
    let connection = database.get().await?;
    if connection.execute("DELETE FROM voicemail_messages WHERE tenant_id = $1::text::uuid AND mailbox_id = $2::text::uuid AND id = $3::text::uuid",
        &[&tenant.as_str(), &mailbox.as_str(), &message]).await? == 0 {
        return Err(Error::NotFound("voicemail message"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_message_ids_are_not_database_cast_errors() {
        assert!(check(&MailboxId::from("../../etc/passwd"), None).is_err());
        assert!(
            check(
                &MailboxId::from("11111111-1111-1111-1111-111111111111"),
                Some("bad")
            )
            .is_err()
        );
    }
}
