//! Emailing a new voicemail message to the people its mailbox belongs to.
//!
//! **Who.** A mailbox of an extension's own goes to whoever holds the extension; a shared one to its
//! members. Nobody else: an administrator reads every mailbox in the web UI, but is not mailed every
//! message in the organisation. A personal mailbox nobody holds has nobody to mail, which is ordinary.
//!
//! **When.** [`crate::voicemail::save`] queues the message in the outbox in the same statement that stores
//! it, when its mailbox emails new messages. Nothing on the call's path talks to a mail server: the
//! [`Outbox`] worker takes queued messages up in the background, so a mail server that is slow or down
//! never delays or fails the call or the save. A stored message is one that will be emailed, whatever
//! happens to the process afterwards, since the queue is a table and not a task in memory.
//!
//! **How often.** A server that refuses for a while (a 4xx, a connection that fails, a timeout) is tried
//! again later, backing off, up to [`Policy::most_attempts`] times; then the message is given up with an
//! error in the log. A message with nothing to send (no recipient, no mail server, the setting turned off
//! since) is settled at once, with the reason in the log, and never retried. Every settled message leaves
//! the outbox, so it drains to empty.
//!
//! **What.** Who called, when (in the organisation's time zone), for how long, which mailbox, and a link
//! to the Voicemail page on the organisation's hostname. With `attach` the recording goes too, as
//! `audio/wav`, unless it is larger than [`Policy::attachment_limit`]: then the email says so and links to
//! it instead. The audio is never put in the body. There is no transcript yet.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use tokio::sync::Notify;
use tokio_postgres::GenericClient;

use crate::TenantId;
use crate::db::Database;
use crate::error::Result;
use crate::hostnames::{self, PublicAddress};
use crate::mail::{self, Attachment, MailError, Message};
use crate::mailboxes::EmailDelivery;
use crate::seal::MasterKey;

/// How often the worker looks at the outbox when nothing wakes it: the backstop for a retry coming due
/// and for a message queued by another instance.
const POLL_EVERY: Duration = Duration::from_secs(30);
/// The most messages one pass takes up, so a long backlog does not hold the worker in one pass forever.
const PASS_LIMIT: usize = 200;
/// The longest caller name put in a subject or a body, in characters.
const MAX_CALLER_NAME: usize = 64;
/// The longest reason kept in the outbox for an attempt that did not finish, in characters.
const MAX_REASON: usize = 1000;

/// How the outbox is worked.
#[derive(Debug, Clone, Copy)]
pub struct Policy {
    /// How long after a first failed attempt the next one is made. It doubles with every attempt after,
    /// up to [`Policy::longest_wait`].
    pub first_retry: Duration,
    /// The longest wait between two attempts.
    pub longest_wait: Duration,
    /// How many attempts a message gets before it is given up.
    pub most_attempts: i32,
    /// How long a message taken up is kept from every other worker. A worker that dies mid-send leaves
    /// the message to be taken up again when this runs out.
    pub lease: Duration,
    /// The largest recording attached. A larger one is linked to instead.
    pub attachment_limit: usize,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            first_retry: Duration::from_secs(60),
            longest_wait: Duration::from_secs(3600),
            // 1 + 2 + 4 + 8 + 16 + 32 minutes and then an hour: about two hours of a server being down.
            most_attempts: 8,
            // Longer than a send can take to every member of a large shared mailbox.
            lease: Duration::from_secs(15 * 60),
            attachment_limit: 10 * 1024 * 1024,
        }
    }
}

impl Policy {
    /// How long to wait after the `attempts`th attempt failed.
    fn wait_after(&self, attempts: i32) -> Duration {
        let doublings = u32::try_from(attempts.saturating_sub(1).clamp(0, 30)).unwrap_or(0);
        self.first_retry
            .saturating_mul(2u32.saturating_pow(doublings))
            .min(self.longest_wait)
    }
}

/// Wakes the worker when a message has been queued, so it is emailed now rather than at the next poll.
/// Waking is only about promptness: a message queued with nobody to wake is still sent at the next poll.
#[derive(Debug, Clone, Default)]
pub struct Wake(Arc<Notify>);

impl Wake {
    /// Say a message was queued.
    pub fn wake(&self) {
        self.0.notify_one();
    }
}

/// What one pass over the outbox did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Pass {
    /// How many times a message was taken up, a retry in the same pass included.
    pub taken_up: usize,
    /// How many emails were handed to the mail server.
    pub sent: usize,
}

/// The worker that sends what the outbox holds.
#[derive(Clone)]
pub struct Outbox {
    database: Database,
    key: Option<Arc<MasterKey>>,
    public_address: PublicAddress,
    policy: Policy,
}

/// A queued message as a worker takes it up.
struct Taken {
    message: String,
    tenant: TenantId,
    attempts: i32,
    handled: Vec<String>,
}

/// Everything an email about a message says, read once per attempt.
struct Details {
    delivery: EmailDelivery,
    mailbox_name: String,
    caller_number: Option<String>,
    caller_name: Option<String>,
    received_at: SystemTime,
    duration_ms: i64,
    time_zone: String,
    /// Only read when it is to be attached.
    audio: Option<Vec<u8>>,
    recipients: Vec<String>,
}

/// How one attempt at a message ended.
enum Attempt {
    /// Nothing is left to do for it.
    Settled,
    /// Something failed that may not fail next time.
    Retry(String),
}

impl Outbox {
    pub fn new(
        database: Database,
        key: Option<Arc<MasterKey>>,
        public_address: PublicAddress,
        policy: Policy,
    ) -> Self {
        Self {
            database,
            key,
            public_address,
            policy,
        }
    }

    /// Work the outbox until the process ends: a pass now, for whatever an earlier run left queued, then
    /// one whenever `wake` says a message was queued and at least every 30 seconds.
    pub async fn run(self, wake: Wake) {
        loop {
            if let Err(error) = self.deliver_due().await {
                tracing::warn!(%error, "the voicemail email outbox could not be worked; trying again shortly");
            }
            tokio::select! {
                () = wake.0.notified() => {}
                () = tokio::time::sleep(POLL_EVERY) => {}
            }
        }
    }

    /// Take up every message that is due, one at a time, and send it.
    pub async fn deliver_due(&self) -> Result<Pass> {
        let mut pass = Pass::default();
        while pass.taken_up < PASS_LIMIT {
            let Some(taken) = self.take_next().await? else {
                break;
            };
            pass.taken_up += 1;
            let attempt = self.attempt(&taken, &mut pass).await;
            self.finish(&taken, attempt).await?;
        }
        Ok(pass)
    }

    /// The next message due, taken from every other worker for the length of the lease.
    async fn take_next(&self) -> Result<Option<Taken>> {
        let connection = self.database.get().await?;
        let lease = self.policy.lease.as_secs_f64();
        let row = connection
            .query_opt(
                "UPDATE voicemail_email_outbox
                 SET attempts = attempts + 1, next_attempt_at = now() + make_interval(secs => $1)
                 WHERE message_id = (
                     SELECT message_id FROM voicemail_email_outbox
                     WHERE next_attempt_at <= now()
                     ORDER BY next_attempt_at, message_id
                     LIMIT 1
                     FOR UPDATE SKIP LOCKED
                 )
                 RETURNING message_id::text, tenant_id::text, attempts, handled_recipients",
                &[&lease],
            )
            .await?;
        Ok(row.map(|row| Taken {
            message: row.get(0),
            tenant: TenantId::new(row.get::<_, String>(1)),
            attempts: row.get(2),
            handled: row.get(3),
        }))
    }

    /// Settle a message, or put it back for later.
    async fn finish(&self, taken: &Taken, attempt: Attempt) -> Result<()> {
        let connection = self.database.get().await?;
        match attempt {
            Attempt::Retry(reason) if taken.attempts < self.policy.most_attempts => {
                let wait = self.policy.wait_after(taken.attempts);
                tracing::warn!(
                    tenant = %taken.tenant.as_str(),
                    message = %taken.message,
                    attempts = taken.attempts,
                    retry_in_secs = wait.as_secs(),
                    reason = %reason,
                    "a voicemail email was not sent; it will be tried again"
                );
                let reason: String = reason.chars().take(MAX_REASON).collect();
                connection
                    .execute(
                        "UPDATE voicemail_email_outbox
                         SET next_attempt_at = now() + make_interval(secs => $2), last_error = $3
                         WHERE message_id = $1::text::uuid",
                        &[&taken.message, &wait.as_secs_f64(), &reason],
                    )
                    .await?;
            }
            Attempt::Retry(reason) => {
                tracing::error!(
                    tenant = %taken.tenant.as_str(),
                    message = %taken.message,
                    attempts = taken.attempts,
                    reason = %reason,
                    "a voicemail email was given up after its last attempt; the message itself is kept and can be heard in the web UI"
                );
                remove(&*connection, &taken.message).await?;
            }
            Attempt::Settled => remove(&*connection, &taken.message).await?,
        }
        Ok(())
    }

    /// One attempt at a message: read what it says and who it goes to, and send it to everybody it has
    /// not been sent to yet.
    async fn attempt(&self, taken: &Taken, pass: &mut Pass) -> Attempt {
        let details = match self.details(taken).await {
            Ok(Some(details)) => details,
            // Deleted since it was taken up: gone with its message, so there is nothing to send.
            Ok(None) => return Attempt::Settled,
            Err(error) => return Attempt::Retry(format!("the message could not be read: {error}")),
        };
        if details.delivery == EmailDelivery::Off {
            tracing::info!(
                tenant = %taken.tenant.as_str(),
                message = %taken.message,
                mailbox = %details.mailbox_name,
                "a voicemail email was not sent: the mailbox stopped emailing new messages after this one was left"
            );
            return Attempt::Settled;
        }
        if details.recipients.is_empty() {
            tracing::info!(
                tenant = %taken.tenant.as_str(),
                message = %taken.message,
                mailbox = %details.mailbox_name,
                "a voicemail email has nobody to go to: the mailbox's extension is held by nobody, or a shared mailbox has no members"
            );
            return Attempt::Settled;
        }
        let transport = match mail::resolve(
            &self.database,
            self.key.as_deref(),
            Some(&taken.tenant),
        )
        .await
        {
            Ok(transport) => transport,
            Err(MailError::NotConfigured) => {
                tracing::warn!(
                    tenant = %taken.tenant.as_str(),
                    message = %taken.message,
                    mailbox = %details.mailbox_name,
                    "a voicemail email was not sent: neither the organisation nor the instance has a mail server set up. It is not retried; set one up under Settings for the next message"
                );
                return Attempt::Settled;
            }
            Err(error) => return Attempt::Retry(error.to_string()),
        };
        let email = compose(
            &details,
            self.link(&taken.tenant).await,
            self.policy.attachment_limit,
        );
        let mut failure = None;
        for recipient in &details.recipients {
            if taken
                .handled
                .iter()
                .any(|handled| handled.eq_ignore_ascii_case(recipient))
            {
                continue;
            }
            let message = Message {
                to: recipient.clone(),
                ..email.clone()
            };
            match mail::send(&transport, &message).await {
                Ok(()) => {
                    pass.sent += 1;
                    tracing::info!(
                        tenant = %taken.tenant.as_str(),
                        message = %taken.message,
                        mailbox = %details.mailbox_name,
                        attached = message.attachment.is_some(),
                        "a voicemail message was emailed"
                    );
                    if let Err(error) = self.handled(&taken.message, recipient).await {
                        // The mail went; only the note that it went did not. A retry would send it again,
                        // so say so rather than pretend it cannot happen.
                        tracing::error!(
                            %error,
                            tenant = %taken.tenant.as_str(),
                            message = %taken.message,
                            "a voicemail email was sent but could not be recorded as sent; a retry may send it twice"
                        );
                    }
                }
                // The message itself cannot be one: an address that is not an address. Sending it again
                // changes nothing, so this recipient is done with.
                Err(MailError::Message(reason)) => {
                    tracing::warn!(
                        tenant = %taken.tenant.as_str(),
                        message = %taken.message,
                        mailbox = %details.mailbox_name,
                        reason = %reason,
                        "a voicemail email could not be made for one recipient and is not retried"
                    );
                    if let Err(error) = self.handled(&taken.message, recipient).await {
                        tracing::warn!(%error, message = %taken.message, "could not record a refused recipient");
                    }
                }
                Err(error) => failure = Some(error.to_string()),
            }
        }
        match failure {
            Some(reason) => Attempt::Retry(reason),
            None => Attempt::Settled,
        }
    }

    /// Note that `recipient` is done with, so a retry skips them.
    async fn handled(&self, message: &str, recipient: &str) -> Result<()> {
        let connection = self.database.get().await?;
        connection
            .execute(
                "UPDATE voicemail_email_outbox
                 SET handled_recipients = array_append(handled_recipients, $2)
                 WHERE message_id = $1::text::uuid",
                &[&message, &recipient],
            )
            .await?;
        Ok(())
    }

    /// The Voicemail page on the organisation's first hostname, or none while it has no hostname.
    async fn link(&self, tenant: &TenantId) -> Option<String> {
        match hostnames::list(&self.database, tenant).await {
            Ok(names) => names
                .first()
                .map(|host| self.public_address.link(host, "/voicemail")),
            Err(error) => {
                tracing::warn!(%error, tenant = %tenant.as_str(), "could not read the organisation's hostname for a voicemail email's link");
                None
            }
        }
    }

    /// What an email about `taken` says and who it goes to, or none when the message is gone.
    async fn details(&self, taken: &Taken) -> Result<Option<Details>> {
        let connection = self.database.get().await?;
        let Some(row) = connection
            .query_opt(
                "SELECT mailboxes.email_delivery, mailboxes.name, mailboxes.id::text,
                        mailboxes.extension_number IS NOT NULL,
                        voicemail_messages.caller_number, voicemail_messages.caller_name,
                        voicemail_messages.received_at, voicemail_messages.duration_ms,
                        tenants.time_zone,
                        CASE WHEN mailboxes.email_delivery = 'attach' THEN voicemail_messages.audio END
                 FROM voicemail_messages
                 JOIN mailboxes ON mailboxes.tenant_id = voicemail_messages.tenant_id
                     AND mailboxes.id = voicemail_messages.mailbox_id
                 JOIN tenants ON tenants.id = voicemail_messages.tenant_id
                 WHERE voicemail_messages.id = $1::text::uuid
                   AND voicemail_messages.tenant_id = $2::text::uuid",
                &[&taken.message, &taken.tenant.as_str()],
            )
            .await?
        else {
            return Ok(None);
        };
        let mailbox: String = row.get(2);
        let personal: bool = row.get(3);
        Ok(Some(Details {
            delivery: EmailDelivery::from_stored(row.get(0))?,
            mailbox_name: row.get(1),
            caller_number: row.get(4),
            caller_name: row.get(5),
            received_at: row.get(6),
            duration_ms: row.get(7),
            time_zone: row.get(8),
            audio: row.get(9),
            recipients: recipients(&*connection, &taken.tenant, &mailbox, personal).await?,
        }))
    }
}

/// Take a settled message out of the outbox.
async fn remove(client: &impl GenericClient, message: &str) -> Result<()> {
    client
        .execute(
            "DELETE FROM voicemail_email_outbox WHERE message_id = $1::text::uuid",
            &[&message],
        )
        .await?;
    Ok(())
}

/// Who a mailbox's new messages are emailed to: the holder of the extension a personal mailbox belongs
/// to, or the members of a shared one. Each address once, whatever its case.
async fn recipients(
    client: &impl GenericClient,
    tenant: &TenantId,
    mailbox: &str,
    personal: bool,
) -> Result<Vec<String>> {
    let rows = if personal {
        client
            .query(
                "SELECT users.email FROM mailboxes
                 JOIN extensions ON extensions.tenant_id = mailboxes.tenant_id
                     AND extensions.number = mailboxes.extension_number
                 JOIN users ON users.tenant_id = extensions.tenant_id AND users.id = extensions.user_id
                 WHERE mailboxes.tenant_id = $1::text::uuid AND mailboxes.id = $2::text::uuid
                 ORDER BY users.email",
                &[&tenant.as_str(), &mailbox],
            )
            .await?
    } else {
        client
            .query(
                "SELECT users.email FROM mailbox_members
                 JOIN users ON users.tenant_id = mailbox_members.tenant_id
                     AND users.id = mailbox_members.user_id
                 WHERE mailbox_members.tenant_id = $1::text::uuid
                   AND mailbox_members.mailbox_id = $2::text::uuid
                 ORDER BY users.email",
                &[&tenant.as_str(), &mailbox],
            )
            .await?
    };
    let mut addresses: Vec<String> = Vec::with_capacity(rows.len());
    for row in rows {
        let address: String = row.get(0);
        let address = address.trim().to_owned();
        if !addresses
            .iter()
            .any(|known| known.eq_ignore_ascii_case(&address))
        {
            addresses.push(address);
        }
    }
    Ok(addresses)
}

/// How many messages are still to be emailed.
pub async fn pending(database: &Database) -> Result<i64> {
    let connection = database.get().await?;
    Ok(connection
        .query_one("SELECT count(*) FROM voicemail_email_outbox", &[])
        .await?
        .get(0))
}

/// A caller's name as it may go in a subject: no control characters, which a SIP display name can carry
/// and a header must not, and no longer than [`MAX_CALLER_NAME`].
fn cleaned(text: &str) -> String {
    let words: String = text
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    words
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(MAX_CALLER_NAME)
        .collect()
}

/// Who left the message, as a line says it: the name and the number, whichever are known.
fn caller(name: Option<&str>, number: Option<&str>) -> String {
    let name = name.map(cleaned).filter(|name| !name.is_empty());
    let number = number.map(cleaned).filter(|number| !number.is_empty());
    match (name, number) {
        (Some(name), Some(number)) if name != number => format!("{name} ({number})"),
        (Some(name), _) => name,
        (None, Some(number)) => number,
        (None, None) => "an unknown caller".to_owned(),
    }
}

/// A length as minutes and seconds, or hours, minutes and seconds.
fn length(duration_ms: i64) -> String {
    let seconds = (duration_ms.max(0) + 500) / 1000;
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// When the message was left, on the organisation's clock, with the zone named.
fn received(at: SystemTime, time_zone: &str) -> String {
    let Ok(instant) = jiff::Timestamp::try_from(at) else {
        return "at an unreadable time".to_owned();
    };
    match jiff::tz::TimeZone::get(time_zone) {
        Ok(zone) => format!(
            "{} ({time_zone})",
            instant.to_zoned(zone).strftime("%Y-%m-%d %H:%M")
        ),
        Err(_) => format!("{} (UTC)", instant.strftime("%Y-%m-%d %H:%M")),
    }
}

/// The email about a message, with no recipient yet: the same for everybody it goes to.
fn compose(details: &Details, link: Option<String>, attachment_limit: usize) -> Message {
    let from = caller(
        details.caller_name.as_deref(),
        details.caller_number.as_deref(),
    );
    let length = length(details.duration_ms);
    let mut text = format!(
        "{from} left a new message in {mailbox}.\r\n\r\nFrom: {from}\r\nReceived: {received}\r\nLength: {length}\r\nMailbox: {mailbox}\r\n",
        mailbox = cleaned(&details.mailbox_name),
        received = received(details.received_at, &details.time_zone),
    );
    let mut attachment = None;
    if details.delivery == EmailDelivery::Attach {
        match &details.audio {
            Some(audio) if audio.len() <= attachment_limit => {
                text.push_str("\r\nThe recording is attached.\r\n");
                attachment = Some(Attachment {
                    filename: "voicemail.wav".to_owned(),
                    content_type: "audio/wav".to_owned(),
                    bytes: audio.clone(),
                });
            }
            Some(audio) => text.push_str(&format!(
                "\r\nThe recording is too large to attach ({:.1} MB, the limit is {:.1} MB). Listen to it on the Voicemail page.\r\n",
                megabytes(audio.len()),
                megabytes(attachment_limit),
            )),
            None => {}
        }
    }
    match link {
        Some(link) => text.push_str(&format!(
            "\r\nListen to it on the Voicemail page: {link}\r\n"
        )),
        None => text.push_str("\r\nListen to it on the Voicemail page of the PBX.\r\n"),
    }
    Message {
        to: String::new(),
        subject: format!("New voicemail from {from} ({length})"),
        text,
        attachment,
    }
}

fn megabytes(bytes: usize) -> f64 {
    // Exact enough for a sentence: no recording is anywhere near 2^52 bytes.
    #[allow(clippy::cast_precision_loss)]
    let bytes = bytes as f64;
    bytes / (1024.0 * 1024.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn details(delivery: EmailDelivery, audio: Option<Vec<u8>>) -> Details {
        Details {
            delivery,
            mailbox_name: "Sam Carter (202)".to_owned(),
            caller_number: Some("+15550142".to_owned()),
            caller_name: Some("Robin\r\nBcc: someone@example.com".to_owned()),
            received_at: SystemTime::from(
                "2026-09-29T12:05:00Z"
                    .parse::<jiff::Timestamp>()
                    .expect("instant"),
            ),
            duration_ms: 42_400,
            time_zone: "Europe/Amsterdam".to_owned(),
            audio,
            recipients: vec![],
        }
    }

    #[test]
    fn a_caller_name_cannot_break_out_of_the_subject() {
        let email = compose(&details(EmailDelivery::Notify, None), None, 100);
        assert_eq!(
            email.subject,
            "New voicemail from Robin Bcc: someone@example.com (+15550142) (0:42)"
        );
        assert!(!email.subject.chars().any(char::is_control));
    }

    #[test]
    fn the_time_is_on_the_organisations_clock_and_the_length_is_rounded() {
        let email = compose(
            &details(EmailDelivery::Notify, None),
            Some("https://office.example.com/voicemail".to_owned()),
            100,
        );
        assert!(
            email
                .text
                .contains("Received: 2026-09-29 14:05 (Europe/Amsterdam)"),
            "{}",
            email.text
        );
        assert!(email.text.contains("Length: 0:42"), "{}", email.text);
        assert!(email.text.contains("https://office.example.com/voicemail"));
        assert_eq!(length(3_725_000), "1:02:05");
        assert_eq!(length(0), "0:00");
    }

    #[test]
    fn a_recording_is_attached_only_when_asked_and_only_when_it_fits() {
        let audio = vec![7u8; 64];
        let attached = compose(
            &details(EmailDelivery::Attach, Some(audio.clone())),
            None,
            64,
        );
        assert_eq!(
            attached.attachment.as_ref().map(|file| &file.bytes),
            Some(&audio)
        );
        assert!(attached.text.contains("attached"));
        // One byte over: announced, not attached. The same recording fits above, so the limit is what
        // refuses it.
        let too_large = compose(&details(EmailDelivery::Attach, Some(audio)), None, 63);
        assert_eq!(too_large.attachment, None);
        assert!(
            too_large.text.contains("too large to attach"),
            "{}",
            too_large.text
        );
        let notify = compose(&details(EmailDelivery::Notify, None), None, 64);
        assert_eq!(notify.attachment, None);
    }

    #[test]
    fn the_wait_between_attempts_doubles_up_to_the_longest() {
        let policy = Policy::default();
        assert_eq!(policy.wait_after(1), Duration::from_secs(60));
        assert_eq!(policy.wait_after(2), Duration::from_secs(120));
        assert_eq!(policy.wait_after(6), Duration::from_secs(1920));
        assert_eq!(policy.wait_after(7), Duration::from_secs(3600));
        assert_eq!(policy.wait_after(40), Duration::from_secs(3600));
    }

    #[test]
    fn an_unknown_caller_is_named_as_one() {
        assert_eq!(caller(None, None), "an unknown caller");
        assert_eq!(caller(Some("  "), Some("201")), "201");
        assert_eq!(caller(Some("201"), Some("201")), "201");
    }
}
