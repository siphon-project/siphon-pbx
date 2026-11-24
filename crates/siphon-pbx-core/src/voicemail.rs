//! Completed voicemail audio, owned by the mailbox's organisation.

use crate::access::{Viewer, visible_mailbox};
use crate::message_waiting::{self, Notifier};
use crate::retention;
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
    /// Whether the message has been played back. An unheard message is what keeps the mailbox's
    /// extension's message-waiting light on (RFC 3842, [`crate::message_waiting`]).
    pub heard: bool,
    /// When retention will delete the message, as a UTC timestamp, or `None` when nothing will: the
    /// deployment keeps voicemail for ever, the organisation or the call it came in on is under legal hold.
    /// A heard message counts from when it was heard, an unheard one from its arrival.
    pub expires_at: Option<String>,
}

/// SQL true when a message came in on a call under legal hold: the call recorded under the Call-ID the message
/// was left on. `voicemail_messages` is the table in scope. Shared by the expiry shown and the sweep.
pub(crate) const HELD: &str = "EXISTS (SELECT 1 FROM calls
                                    WHERE calls.tenant_id = voicemail_messages.tenant_id
                                      AND calls.sip_call_id = voicemail_messages.sip_call_id
                                      AND calls.legal_hold_at IS NOT NULL)";

pub struct Recording<'a> {
    pub tenant: &'a TenantId,
    pub mailbox: &'a MailboxId,
    pub key: &'a str,
    pub sip_call_id: &'a str,
    pub caller_number: Option<&'a str>,
    pub caller_name: Option<&'a str>,
}

/// Only a completed, non-empty WAV becomes a message. Its actual samples determine the duration.
///
/// A saved message changes what the mailbox holds, so every phone watching its extension is told
/// ([`message_waiting`]). That is the whole point of the light: it comes on when the message lands, not
/// when someone opens the page.
pub async fn save(
    database: &Database,
    notifier: Option<&Notifier>,
    recording: &Recording<'_>,
    bytes: &[u8],
) -> Result<u64> {
    let (audio, info) = wav::normalise(bytes).map_err(|error| Error::Invalid(error.to_string()))?;
    if info.duration_ms == 0 {
        return Err(Error::Invalid(
            "the recording contains no message".to_owned(),
        ));
    }
    let duration = i64::try_from(info.duration_ms)
        .map_err(|_| Error::Invalid("recording too long".to_owned()))?;
    let connection = database.get().await?;
    // The message and, when its mailbox emails new messages, its place in the email outbox, in one
    // statement: a stored message is one that will be emailed, and nothing here waits on a mail server.
    // The worker in [`crate::voicemail_email`] sends it later.
    let row = connection.query_one(
        "WITH inserted AS (
             INSERT INTO voicemail_messages (tenant_id, mailbox_id, recording_key, sip_call_id, caller_number, caller_name, duration_ms, audio)
             SELECT tenant_id, id, $3, $4, $5, $6, $7, $8 FROM mailboxes
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid
             ON CONFLICT (recording_key) DO NOTHING
             RETURNING id, tenant_id, mailbox_id
         ), queued AS (
             INSERT INTO voicemail_email_outbox (message_id, tenant_id)
             SELECT inserted.id, inserted.tenant_id FROM inserted
             JOIN mailboxes ON mailboxes.tenant_id = inserted.tenant_id AND mailboxes.id = inserted.mailbox_id
             WHERE mailboxes.email_delivery <> 'off'
             RETURNING message_id
         )
         SELECT (SELECT count(*) FROM inserted), (SELECT count(*) FROM queued)",
        &[&recording.tenant.as_str(), &recording.mailbox.as_str(), &recording.key,
          &recording.sip_call_id, &recording.caller_number, &recording.caller_name, &duration, &audio],
    ).await?;
    let inserted: i64 = row.get(0);
    let queued: i64 = row.get(1);
    if queued > 0 {
        tracing::debug!(
            tenant = %recording.tenant.as_str(),
            mailbox = %recording.mailbox.as_str(),
            "a new voicemail message is queued to be emailed"
        );
    }
    if inserted == 0 && connection.query_opt(
        "SELECT 1 FROM voicemail_messages WHERE tenant_id = $1::text::uuid AND mailbox_id = $2::text::uuid AND recording_key = $3",
        &[&recording.tenant.as_str(), &recording.mailbox.as_str(), &recording.key],
    ).await?.is_none() {
        return Err(Error::NotFound("mailbox"));
    }
    if inserted > 0 {
        message_waiting::mailbox_changed(database, notifier, recording.tenant, recording.mailbox)
            .await;
    }
    Ok(info.duration_ms)
}

fn check(mailbox: &MailboxId, message: Option<&str>) -> Result<()> {
    if !is_uuid(mailbox.as_str()) || message.is_some_and(|id| !is_uuid(id)) {
        return Err(Error::NotFound("voicemail message"));
    }
    Ok(())
}

/// The messages in a mailbox `viewer` may see, newest first. A mailbox they may not see is not found,
/// exactly as one that does not exist, so the answer tells a member nothing about anybody else's.
pub async fn list(
    database: &Database,
    viewer: &Viewer,
    mailbox: &MailboxId,
) -> Result<Vec<Message>> {
    check(mailbox, None)?;
    let tenant = viewer.tenant();
    let connection = database.get().await?;
    if connection
        .query_opt(
            &format!(
                "SELECT 1 FROM mailboxes WHERE {} AND mailboxes.id = $3::text::uuid",
                visible_mailbox(1, 2)
            ),
            &[&tenant.as_str(), &viewer.member(), &mailbox.as_str()],
        )
        .await?
        .is_none()
    {
        return Err(Error::NotFound("mailbox"));
    }
    let (heard_days, unheard_days) = retention::voicemail_days(&*connection, tenant).await?;
    // The same hold the sweep honours: a message that came in on a call under legal hold does not expire.
    let rows = connection
        .query(
            &format!(
                "SELECT id::text, caller_number, caller_name,
         to_char(received_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"'), duration_ms, heard,
         CASE WHEN {HELD} THEN NULL
              WHEN heard THEN to_char((COALESCE(heard_at, received_at) + $3::int * interval '1 day') AT TIME ZONE 'UTC',
                                      'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')
              ELSE to_char((received_at + $4::int * interval '1 day') AT TIME ZONE 'UTC',
                           'YYYY-MM-DD\"T\"HH24:MI:SS.MS\"Z\"')
         END
         FROM voicemail_messages WHERE tenant_id = $1::text::uuid AND mailbox_id = $2::text::uuid
         ORDER BY received_at DESC, id DESC LIMIT 200"
            ),
            &[&tenant.as_str(), &mailbox.as_str(), &heard_days, &unheard_days],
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
            heard: row.get(5),
            expires_at: row.get(6),
        })
        .collect())
}

/// The message's audio, which handing over marks as heard: playing it back or downloading it is what
/// hearing a message is, and it is what turns the mailbox extension's message-waiting light out
/// ([`message_waiting`]). One statement, so the mark cannot be lost between reading and setting. The
/// phones are then told what the mailbox holds, whether or not this message was the last unheard one:
/// what they are sent is the summary itself, so a second identical one costs a NOTIFY and no more.
///
/// Only in a mailbox `viewer` may see: any other is not found, exactly as a message that does not exist.
pub async fn audio(
    database: &Database,
    notifier: Option<&Notifier>,
    viewer: &Viewer,
    mailbox: &MailboxId,
    message: &str,
) -> Result<Vec<u8>> {
    check(mailbox, Some(message))?;
    let tenant = viewer.tenant();
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            &format!(
                "UPDATE voicemail_messages SET heard = true,
                     heard_at = CASE WHEN heard THEN heard_at ELSE now() END
                 WHERE tenant_id = $1::text::uuid AND mailbox_id = $3::text::uuid AND id = $4::text::uuid
                   AND mailbox_id IN (SELECT mailboxes.id FROM mailboxes WHERE {})
                 RETURNING audio",
                visible_mailbox(1, 2)
            ),
            &[&tenant.as_str(), &viewer.member(), &mailbox.as_str(), &message],
        )
        .await?
        .ok_or(Error::NotFound("voicemail message"))?;
    drop(connection);
    message_waiting::mailbox_changed(database, notifier, tenant, mailbox).await;
    Ok(row.get(0))
}

/// Delete a message, and tell the phones what the mailbox holds now: deleting the last unheard message
/// is what puts the light out for someone who cleared their inbox without listening.
///
/// Only in a mailbox `viewer` may see: any other is not found, exactly as a message that does not exist.
pub async fn delete(
    database: &Database,
    notifier: Option<&Notifier>,
    viewer: &Viewer,
    mailbox: &MailboxId,
    message: &str,
) -> Result<()> {
    check(mailbox, Some(message))?;
    let tenant = viewer.tenant();
    let connection = database.get().await?;
    let deleted = connection
        .execute(
            &format!(
                "DELETE FROM voicemail_messages
                 WHERE tenant_id = $1::text::uuid AND mailbox_id = $3::text::uuid AND id = $4::text::uuid
                   AND mailbox_id IN (SELECT mailboxes.id FROM mailboxes WHERE {})",
                visible_mailbox(1, 2)
            ),
            &[&tenant.as_str(), &viewer.member(), &mailbox.as_str(), &message],
        )
        .await?;
    if deleted == 0 {
        return Err(Error::NotFound("voicemail message"));
    }
    drop(connection);
    message_waiting::mailbox_changed(database, notifier, tenant, mailbox).await;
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
