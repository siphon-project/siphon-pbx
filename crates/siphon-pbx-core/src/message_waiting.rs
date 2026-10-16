//! Message-waiting indication (RFC 3842): what a phone subscribed to its own mailbox is told, and how
//! it is told again when that changes.
//!
//! A desk phone subscribes to the `message-summary` event package for its own address-of-record, and
//! the notifier answers with an `application/simple-message-summary` body carrying the counts.
//! siphon-sip owns the subscription dialogs and the NOTIFYs; everything else is here, because this is
//! where the mailboxes are:
//!
//! - how many of a mailbox's messages are unheard, for the mailbox the extension owns
//!   (`mailboxes.extension_number`): a phone is told about its own mailbox and no other, because the body
//!   names its own account, so ownership is the light and there is no second column to disagree with it;
//! - the body itself, so there is one implementation of RFC 3842 for the first NOTIFY and every later
//!   one, and siphon-sip's script never has to know what a message summary looks like;
//! - which dialogs are subscribed to which extension, stored rather than held in the script: a dialog
//!   is identified by an id siphon-sip hands out, and [`subscribe_state`] gives a script no way to ask
//!   which dialogs it holds, so the index from an extension to its subscriptions lives here.
//!
//! A change pushes: [`mailbox_changed`] is called wherever a mailbox's messages change, renders the new
//! summary and sends it to each subscribed dialog through siphon-sip's script, which performs the
//! NOTIFY. A dialog siphon-sip no longer holds answers `404`, and the subscription is dropped — which
//! is what makes a siphon-sip restart come right by itself: its dialogs are gone, the phones
//! re-subscribe, and the rows they left behind are cleared by the first push that names them.
//!
//! [`subscribe_state`]: https://siphon-sip.org/reference/proxy/#proxysubscribe_state

use std::net::SocketAddr;
use std::time::Duration;

use siphon_pbx_flow::ids::MailboxId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_postgres::Row;

use crate::TenantId;
use crate::db::Database;
use crate::error::Result;
use crate::is_uuid;

/// The body type RFC 3842 defines for the `message-summary` package.
pub const CONTENT_TYPE: &str = "application/simple-message-summary";

/// The event package a phone subscribes to for it.
pub const EVENT: &str = "message-summary";

/// How long a push to siphon-sip's script may take, connect and answer together. It is a loopback hop
/// in the same network namespace; a slow one is a broken one, and the caller is a phone hanging up or an
/// administrator deleting a message.
const PUSH_TIMEOUT: Duration = Duration::from_secs(2);

/// What one mailbox holds, as its extension's phone is told it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    /// The account the summary is about: the subscribing extension's own address-of-record.
    pub account: String,
    /// Messages whose audio has not been played back yet.
    pub new_messages: u32,
    /// Messages already played back.
    pub old_messages: u32,
}

impl Summary {
    /// The RFC 3842 §3 body, as the NOTIFY carries it.
    ///
    /// `Messages-Waiting` follows the new count alone: a mailbox with nothing unheard turns the light
    /// off however many old messages it keeps. The urgent counts are `(0/0)` because a mailbox here has
    /// no notion of an urgent message, which is a truthful zero rather than an omission.
    pub fn body(&self) -> String {
        let waiting = if self.new_messages > 0 { "yes" } else { "no" };
        format!(
            "Messages-Waiting: {waiting}\r\n\
             Message-Account: {}\r\n\
             Voice-Message: {}/{} (0/0)\r\n",
            self.account, self.new_messages, self.old_messages
        )
    }
}

/// A count Postgres reports. A mailbox cannot hold four billion messages, so the saturating conversion
/// never bites; it is there so a count can never panic its way out of a subscription.
fn count(row: &Row, index: usize) -> u32 {
    u32::try_from(row.get::<_, i64>(index)).unwrap_or(u32::MAX)
}

/// The summary for the mailbox that lights `number`'s indicator, in the organisation's `realm`.
///
/// `None` when the extension owns no mailbox — an administrator took it away: there is then nothing to
/// tell the phone, and the subscription is refused rather than accepted with a count of zero it would
/// never see change.
pub async fn summary(
    database: &Database,
    tenant: &TenantId,
    number: &str,
    realm: &str,
) -> Result<Option<Summary>> {
    let connection = database.get().await?;
    let row = connection
        .query_opt(
            "SELECT count(message.id) FILTER (WHERE NOT message.heard),
                    count(message.id) FILTER (WHERE message.heard)
             FROM mailboxes AS mailbox
             LEFT JOIN voicemail_messages AS message
               ON message.tenant_id = mailbox.tenant_id AND message.mailbox_id = mailbox.id
             WHERE mailbox.tenant_id = $1::text::uuid AND mailbox.extension_number = $2
             GROUP BY mailbox.id",
            &[&tenant.as_str(), &number],
        )
        .await?;
    Ok(row.map(|row| Summary {
        account: format!("sip:{number}@{realm}"),
        new_messages: count(&row, 0),
        old_messages: count(&row, 1),
    }))
}

/// Whether `dialog` is an identifier siphon-sip could have handed out: it becomes part of a URL, so
/// nothing else is accepted.
fn usable_dialog(dialog: &str) -> bool {
    !dialog.is_empty()
        && dialog.len() <= 128
        && dialog
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

/// Remember that `dialog` is subscribed to `number`'s summary, for `expires_secs` more seconds.
/// Refreshing the same dialog extends it rather than adding a second one.
pub async fn subscribed(
    database: &Database,
    tenant: &TenantId,
    number: &str,
    realm: &str,
    dialog: &str,
    expires_secs: i32,
) -> Result<bool> {
    if !usable_dialog(dialog) || expires_secs <= 0 {
        return Ok(false);
    }
    let connection = database.get().await?;
    connection
        .execute(
            "INSERT INTO message_waiting_subscriptions
               (dialog_id, tenant_id, number, realm, expires_at)
             VALUES ($1, $2::text::uuid, $3, $4, now() + $5 * interval '1 second')
             ON CONFLICT (dialog_id) DO UPDATE
               SET tenant_id = excluded.tenant_id, number = excluded.number,
                   realm = excluded.realm, expires_at = excluded.expires_at",
            &[
                &dialog,
                &tenant.as_str(),
                &number,
                &realm,
                &f64::from(expires_secs),
            ],
        )
        .await?;
    Ok(true)
}

/// Forget a subscription: the phone unsubscribed, it lapsed, or siphon-sip no longer holds the dialog.
pub async fn ended(database: &Database, dialog: &str) -> Result<()> {
    if !usable_dialog(dialog) {
        return Ok(());
    }
    let connection = database.get().await?;
    connection
        .execute(
            "DELETE FROM message_waiting_subscriptions WHERE dialog_id = $1",
            &[&dialog],
        )
        .await?;
    Ok(())
}

/// The dialogs subscribed to `number`'s summary, lapsed ones cleared on the way. Cleared on a read
/// rather than by a sweep: a subscription that ran out is one siphon-sip has already ended by itself,
/// and this is the moment its row would otherwise be used.
pub async fn watchers(database: &Database, tenant: &TenantId, number: &str) -> Result<Vec<String>> {
    Ok(watching(database, tenant, number)
        .await?
        .into_iter()
        .map(|(dialog, _realm)| dialog)
        .collect())
}

/// [`watchers`] with the realm each subscription was accepted in, which is the account its summary
/// names. Read per subscription rather than from the organisation's SIP domain, because a phone reached
/// through an IMS core subscribes in its IMS domain, and an organisation served only that way has no SIP
/// domain at all.
pub async fn watching(
    database: &Database,
    tenant: &TenantId,
    number: &str,
) -> Result<Vec<(String, String)>> {
    let connection = database.get().await?;
    connection
        .execute(
            "DELETE FROM message_waiting_subscriptions WHERE expires_at <= now()",
            &[],
        )
        .await?;
    let rows = connection
        .query(
            "SELECT dialog_id, realm FROM message_waiting_subscriptions
             WHERE tenant_id = $1::text::uuid AND number = $2 ORDER BY created_at",
            &[&tenant.as_str(), &number],
        )
        .await?;
    Ok(rows.iter().map(|row| (row.get(0), row.get(1))).collect())
}

/// Where siphon-sip's script serves the route that performs a NOTIFY, and the shared token it requires.
///
/// Plain HTTP/1.1 to an address and port, hand-written rather than brought in: it is one POST to
/// loopback in the same network namespace, it resolves no names and speaks no TLS, and the same
/// reasoning as `siphon-pbx probe` applies. The token is the one the script itself presents in the other
/// direction, so the two halves of this hop share one secret.
#[derive(Debug, Clone)]
pub struct Notifier {
    address: SocketAddr,
    token: String,
}

/// What became of a push whose answer the caller has to act on.
///
/// The public counterpart of the private `PushError`, for the busy-lamp push, whose caller is in another crate
/// and has to drop a subscription siphon-sip says is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pushed {
    /// The script sent the NOTIFY.
    Sent,
    /// siphon-sip does not hold that dialog any more, so the subscription is over and the index entry
    /// should go with it. Not an error: a phone that stopped refreshing reaches this every time.
    Gone,
    /// The hop itself failed, or the script refused. Worth a log and nothing else — the subscription is
    /// still live and its next refresh carries the current state anyway.
    Failed(String),
}

/// Why a push did not reach the dialog.
#[derive(Debug)]
enum PushError {
    /// siphon-sip does not hold that dialog any more, so the subscription is over.
    Gone,
    /// The hop itself failed, or the script refused.
    Failed(String),
}

impl Notifier {
    /// A notifier for `url` (`http://<ip>:<port>`), presenting `token`.
    pub fn new(url: &str, token: &str) -> std::result::Result<Self, String> {
        let authority = url
            .strip_prefix("http://")
            .ok_or_else(|| format!("{url} is not an http:// URL"))?
            .trim_end_matches('/');
        let address = authority.parse::<SocketAddr>().map_err(|_| {
            format!("{url} must name an IP address and a port; no name is resolved for it")
        })?;
        Ok(Self {
            address,
            token: token.to_owned(),
        })
    }

    /// Ask siphon-sip's script to send this body as a NOTIFY on `dialog`.
    async fn push(&self, dialog: &str, body: &str) -> std::result::Result<(), PushError> {
        let payload = serde_json::json!({ "body": body, "content_type": CONTENT_TYPE }).to_string();
        let request = format!(
            "POST /message-waiting/{dialog} HTTP/1.1\r\n\
             Host: {}\r\n\
             Authorization: Bearer {}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{payload}",
            self.address,
            self.token,
            payload.len()
        );
        let status = tokio::time::timeout(PUSH_TIMEOUT, self.exchange(request))
            .await
            .map_err(|_| PushError::Failed(format!("no answer within {PUSH_TIMEOUT:?}")))?
            .map_err(|error| PushError::Failed(error.to_string()))?;
        match status {
            200..=299 => Ok(()),
            // The script answers 404 for a dialog siphon-sip does not hold: the subscription is over,
            // whether the phone went away or siphon-sip restarted.
            404 | 410 => Err(PushError::Gone),
            other => Err(PushError::Failed(format!("answered {other}"))),
        }
    }

    /// Ask siphon-sip's script to send a dialog-info document as a NOTIFY on `dialog`.
    ///
    /// The busy-lamp half of the same hop. It lives beside the message-waiting push because the hop is
    /// one thing — one address, one shared token, one hand-written POST — and splitting it would mean two
    /// copies of the transport below. The route and the body type differ because they are different event
    /// packages; everything else is shared.
    ///
    /// Public, unlike its sibling, because what acts on the answer is the control adapter in another
    /// crate: a dialog siphon-sip no longer holds has to be dropped from the index, and only the caller
    /// knows which extension it was watching.
    pub async fn notify_dialog_state(&self, dialog: &str, body: &str) -> Pushed {
        let payload = serde_json::json!({
            "body": body,
            "content_type": crate::dialog_info::CONTENT_TYPE,
        })
        .to_string();
        let request = format!(
            "POST /dialog-state/{dialog} HTTP/1.1\r\n\
             Host: {}\r\n\
             Authorization: Bearer {}\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\r\n{payload}",
            self.address,
            self.token,
            payload.len()
        );
        match tokio::time::timeout(PUSH_TIMEOUT, self.exchange(request)).await {
            Err(_) => Pushed::Failed(format!("no answer within {PUSH_TIMEOUT:?}")),
            Ok(Err(error)) => Pushed::Failed(error.to_string()),
            Ok(Ok(status)) => match status {
                200..=299 => Pushed::Sent,
                // The script answers 404 for a dialog siphon-sip does not hold: the subscription is
                // over, whether the phone went away or siphon-sip restarted.
                404 | 410 => Pushed::Gone,
                other => Pushed::Failed(format!("answered {other}")),
            },
        }
    }

    /// Send one request and read the status code of the answer.
    async fn exchange(&self, request: String) -> std::io::Result<u16> {
        let mut stream = TcpStream::connect(self.address).await?;
        // One write, so the request leaves as one segment (see `siphon-pbx probe`).
        stream.write_all(request.as_bytes()).await?;
        stream.flush().await?;
        let mut head = [0u8; 15];
        let mut read = 0;
        while read < head.len() {
            let count = stream.read(&mut head[read..]).await?;
            if count == 0 {
                break;
            }
            read += count;
        }
        let head = String::from_utf8_lossy(&head[..read]);
        let code = head
            .split(' ')
            .nth(1)
            .and_then(|code| code.parse::<u16>().ok())
            .ok_or_else(|| {
                std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("no status line in {head:?}"),
                )
            })?;
        Ok(code)
    }
}

/// Tell every phone subscribed to this mailbox's extension what it now holds.
///
/// Called wherever a mailbox's messages change — a message saved, played back or deleted — so the light
/// on the desk follows the mailbox rather than a poll. Nothing about it can fail the change that caused
/// it: a push that does not arrive is logged, and the phone's next subscription refresh carries the
/// current summary anyway.
pub async fn mailbox_changed(
    database: &Database,
    notifier: Option<&Notifier>,
    tenant: &TenantId,
    mailbox: &MailboxId,
) {
    let Some(notifier) = notifier else {
        // No telephony stack, so no subscriptions either: the script needs the same shared token to
        // record one.
        return;
    };
    match lit_extension(database, tenant, mailbox).await {
        Ok(Some(number)) => notify_watchers(database, notifier, tenant, &number).await,
        Ok(None) => {}
        Err(error) => {
            tracing::warn!(%error, organisation = %tenant, mailbox = mailbox.as_str(),
                "the extension a changed mailbox belongs to could not be read, so no phone was told");
        }
    }
}

/// The extension a mailbox belongs to, whose phone its light is, if it belongs to one: a mailbox a team
/// shares lights nothing, because no phone can subscribe to a shared mailbox's account.
async fn lit_extension(
    database: &Database,
    tenant: &TenantId,
    mailbox: &MailboxId,
) -> Result<Option<String>> {
    if !is_uuid(mailbox.as_str()) {
        return Ok(None);
    }
    let connection = database.get().await?;
    Ok(connection
        .query_opt(
            "SELECT extension_number FROM mailboxes
             WHERE tenant_id = $1::text::uuid AND id = $2::text::uuid",
            &[&tenant.as_str(), &mailbox.as_str()],
        )
        .await?
        .and_then(|row| row.get(0)))
}

/// Push the extension's current summary to each of its subscribed dialogs.
async fn notify_watchers(
    database: &Database,
    notifier: &Notifier,
    tenant: &TenantId,
    number: &str,
) {
    let dialogs = match watching(database, tenant, number).await {
        Ok(dialogs) if dialogs.is_empty() => return,
        Ok(dialogs) => dialogs,
        Err(error) => {
            tracing::warn!(%error, organisation = %tenant, number,
                "the phones subscribed to a changed mailbox could not be read");
            return;
        }
    };
    // One body per realm the subscriptions were accepted in: the account a summary names is the
    // subscriber's own, which is the organisation's SIP domain for a phone registered here and its IMS
    // domain for one reached through an IMS core.
    let mut bodies: Vec<(String, String)> = Vec::new();
    for (dialog, realm) in dialogs {
        let body = match bodies.iter().find(|(known, _)| *known == realm) {
            Some((_, body)) => body.clone(),
            None => match summary(database, tenant, number, &realm).await {
                Ok(Some(summary)) => {
                    let body = summary.body();
                    bodies.push((realm.clone(), body.clone()));
                    body
                }
                Ok(None) => return, // No mailbox lights it any more.
                Err(error) => {
                    tracing::warn!(%error, organisation = %tenant, number, "a message summary could not be read");
                    return;
                }
            },
        };
        match notifier.push(&dialog, &body).await {
            Ok(()) => {
                tracing::debug!(organisation = %tenant, number, dialog, "message summary sent")
            }
            Err(PushError::Gone) => {
                tracing::debug!(organisation = %tenant, number, dialog,
                    "a subscription siphon-sip no longer holds was dropped");
                if let Err(error) = ended(database, &dialog).await {
                    tracing::warn!(%error, dialog, "dropping a subscription failed");
                }
            }
            Err(PushError::Failed(reason)) => {
                tracing::warn!(organisation = %tenant, number, dialog, %reason,
                    "a message summary could not be sent; the phone learns it on its next refresh");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    fn summary(new_messages: u32, old_messages: u32) -> Summary {
        Summary {
            account: "sip:201@example.com".to_owned(),
            new_messages,
            old_messages,
        }
    }

    #[test]
    fn an_unheard_message_puts_the_light_on_and_is_counted_before_the_heard_ones() {
        // The shape of RFC 3842 §4's own example, with its lines in its order.
        assert_eq!(
            summary(4, 8).body(),
            "Messages-Waiting: yes\r\n\
             Message-Account: sip:201@example.com\r\n\
             Voice-Message: 4/8 (0/0)\r\n"
        );
    }

    #[test]
    fn a_mailbox_with_nothing_unheard_puts_the_light_out_however_many_it_keeps() {
        assert!(
            summary(0, 12)
                .body()
                .starts_with("Messages-Waiting: no\r\n")
        );
        assert!(
            summary(0, 12)
                .body()
                .contains("Voice-Message: 0/12 (0/0)\r\n")
        );
        assert!(summary(0, 0).body().starts_with("Messages-Waiting: no\r\n"));
    }

    #[test]
    fn every_line_of_the_body_ends_in_crlf_as_the_grammar_requires() {
        let body = summary(1, 2).body();
        assert!(body.ends_with("\r\n"), "{body:?}");
        for line in body.split_inclusive("\r\n") {
            assert!(line.ends_with("\r\n"), "{line:?}");
            assert!(!line.trim_end().contains('\r'), "{line:?}");
            assert!(line.contains(": "), "{line:?}");
        }
        assert_eq!(body.split_inclusive("\r\n").count(), 3);
    }

    #[test]
    fn a_dialog_identifier_that_could_not_be_part_of_a_url_is_refused() {
        for usable in ["7f3a9c", "dialog-1", "a_b-2", &"a".repeat(128)] {
            assert!(usable_dialog(usable), "{usable}");
        }
        for refused in [
            "",
            "../etc/passwd",
            "a b",
            "a/b",
            "a?b",
            "a%2f",
            &"a".repeat(129),
        ] {
            assert!(!usable_dialog(refused), "{refused}");
        }
    }

    #[test]
    fn a_notifier_needs_an_address_and_a_port_and_resolves_no_names() {
        assert!(Notifier::new("http://127.0.0.1:8090", "t0ken").is_ok());
        assert!(Notifier::new("http://127.0.0.1:8090/", "t0ken").is_ok());
        for refused in [
            "https://127.0.0.1:8090",
            "http://siphon-sip:8090",
            "http://127.0.0.1",
            "127.0.0.1:8090",
        ] {
            assert!(Notifier::new(refused, "t0ken").is_err(), "{refused}");
        }
    }

    /// A listener that answers `status_line` and hands back what it was sent.
    async fn serving(
        status_line: &'static str,
    ) -> (SocketAddr, tokio::sync::oneshot::Receiver<String>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a test listener");
        let address = listener.local_addr().expect("its address");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("a connection");
            let mut request = Vec::new();
            let mut chunk = [0u8; 512];
            // Read the head and the whole body: closing with part of it unread resets the connection,
            // and the reset can beat the answer to the client.
            loop {
                let count = stream.read(&mut chunk).await.expect("a read");
                if count == 0 {
                    break;
                }
                request.extend_from_slice(&chunk[..count]);
                let text = String::from_utf8_lossy(&request);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("Content-Length: "))
                        .and_then(|value| value.trim().parse().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        break;
                    }
                }
            }
            let answer = format!("{status_line}\r\nContent-Length: 0\r\n\r\n");
            stream
                .write_all(answer.as_bytes())
                .await
                .expect("an answer");
            let _ = sender.send(String::from_utf8_lossy(&request).into_owned());
        });
        (address, receiver)
    }

    #[tokio::test]
    async fn a_push_carries_the_token_the_dialog_and_the_body_as_json() {
        let (address, sent) = serving("HTTP/1.1 200 OK").await;
        let notifier = Notifier::new(&format!("http://{address}"), "t0ken").expect("a notifier");
        notifier
            .push("7f3a9c", "Messages-Waiting: yes\r\n")
            .await
            .expect("the push arrives");
        let request = sent.await.expect("what the script was sent");
        assert!(
            request.starts_with("POST /message-waiting/7f3a9c HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(
            request.contains("\r\nAuthorization: Bearer t0ken\r\n"),
            "{request}"
        );
        assert!(
            request.contains("\r\nContent-Type: application/json\r\n"),
            "{request}"
        );
        let body = request.split_once("\r\n\r\n").expect("a body").1;
        let payload: serde_json::Value = serde_json::from_str(body).expect("json");
        assert_eq!(payload["body"], "Messages-Waiting: yes\r\n");
        assert_eq!(payload["content_type"], CONTENT_TYPE);
    }

    #[tokio::test]
    async fn a_dialog_siphon_sip_does_not_hold_is_reported_as_gone_and_anything_else_as_failed() {
        for (status_line, gone) in [
            ("HTTP/1.1 404 Not Found", true),
            ("HTTP/1.1 410 Gone", true),
            ("HTTP/1.1 401 Unauthorized", false),
            ("HTTP/1.1 502 Bad Gateway", false),
        ] {
            let (address, _sent) = serving(status_line).await;
            let notifier =
                Notifier::new(&format!("http://{address}"), "t0ken").expect("a notifier");
            match notifier.push("7f3a9c", "body").await {
                Err(PushError::Gone) => assert!(gone, "{status_line}"),
                Err(PushError::Failed(_)) => assert!(!gone, "{status_line}"),
                Ok(()) => panic!("{status_line} is not a success"),
            }
        }
    }

    #[tokio::test]
    async fn nothing_listening_is_a_failure_and_not_a_lost_subscription() {
        let closed = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a port")
            .local_addr()
            .expect("its address");
        let notifier = Notifier::new(&format!("http://{closed}"), "t0ken").expect("a notifier");
        assert!(matches!(
            notifier.push("7f3a9c", "body").await,
            Err(PushError::Failed(_))
        ));
    }
}
